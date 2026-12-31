//! Between two computers also over IPv6, with new sockets: iroh tries that, too, but only from its one
//! port and the address that the system takes. No router changes ports there, so nothing has to be
//! guessed: each says where its sockets are, and both send at once, which opens the firewalls of both.

use super::{is_name, new_name, next, packet, say, some, Here, Pair, Search, Token, ANSWER, ASK, IROH, THIS};
use crate::{card, notes};
use anyhow::Result;
use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::{interval, sleep, timeout, MissedTickBehavior};

/// The first byte of an offer.
const OFFER: u8 = 7;
/// Addresses of an end, at most.
const MAX: usize = 4;
/// The second one is for what got lost in the first: other ports are no better there.
const ATTEMPTS: u8 = 2;
/// The viewer asks for so long; the host answers a bit longer, as they don't begin at the same moment.
const WINDOW: Duration = Duration::from_millis(1800);
const LONGER: Duration = Duration::from_millis(450);
/// Older versions, phones and web pages make no offer.
const EXCHANGE: Duration = Duration::from_secs(3);

/// An address of the internet: without 6to4, what is set apart in 2001::/23 and the two blocks for examples.
fn usable(ip: IpAddr) -> bool {
    let IpAddr::V6(ip) = ip else { return false };
    let [a, b, ..] = ip.segments();
    let apart = a == 0x2002 || (a == 0x2001 && (b < 0x0200 || b == 0xdb8)) || (a == 0x3fff && b < 0x1000);
    (a & 0xe000 == 0x2000 && !apart) || (cfg!(test) && ip.is_loopback())
}

#[derive(Debug, PartialEq)]
struct Offer {
    /// What this end's sockets are to be asked with.
    token: Token,
    /// What this end is going to know the other by.
    name: SocketAddr,
    /// Where they are. None: this end has no IPv6, so the other needn't wait for it.
    at: Vec<SocketAddr>,
}

impl Offer {
    /// u8 7, u8 round, 12 bytes token, u8 count, the name (IPv4, u16 port, big-endian), then so many
    /// addresses (IPv6, u16 port). More may follow one day.
    fn message(&self, round: u8) -> Vec<u8> {
        let mut m = [&[OFFER, round], &self.token[..], &[self.at.len() as u8]].concat();
        for a in std::iter::once(&self.name).chain(&self.at) {
            match a.ip() {
                IpAddr::V4(ip) => m.extend(ip.octets()),
                IpAddr::V6(ip) => m.extend(ip.octets()),
            }
            m.extend(a.port().to_be_bytes());
        }
        m
    }

    fn read(m: &[u8], round: u8) -> Option<Offer> {
        let (&[OFFER, this], rest) = m.split_first_chunk()? else { return None };
        let (&token, rest) = rest.split_first_chunk()?;
        let (&[n, a, b, c, d, p, q], rest) = rest.split_first_chunk()?;
        let name = SocketAddr::from(([a, b, c, d], u16::from_be_bytes([p, q])));
        let one = |b: &[u8]| {
            let (&ip, port) = b.split_first_chunk::<16>()?;
            let port = u16::from_be_bytes(port.try_into().ok()?);
            Some(SocketAddr::new(Ipv6Addr::from(ip).into(), port)).filter(|a| usable(a.ip()) && port >= 1024)
        };
        let at = rest.get(..18 * n as usize)?.chunks_exact(18).map(one).collect::<Option<Vec<_>>>()?;
        (this == round && is_name(&name) && at.len() <= MAX).then_some(Offer { token, name, at })
    }
}

/// Both ends ask from all sockets, again and again. The viewer takes the first pair on which it gets an
/// answer; the host, the one that the viewer says, if it has answered there.
async fn probe(socks: &[UdpSocket], mine: &Token, other: &Offer, viewer: bool, heard: &mut bool) -> (usize, SocketAddr) {
    let mut tick = interval(Duration::from_millis(180));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut answered = HashSet::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let ask = packet(ASK, Some(&other.token));
                for s in socks {
                    for &to in &other.at {
                        let _ = s.send_to(&ask, to).await;
                    }
                }
            }
            (i, from, what) = next(socks, mine) => {
                if !other.at.contains(&from) {
                    continue;
                }
                *heard = true;
                match what {
                    ASK if !viewer => {
                        answered.insert((i, from));
                        let _ = socks[i].send_to(&packet(ANSWER, Some(&other.token)), from).await;
                    }
                    ANSWER if viewer => {
                        let _ = socks[i].send_to(&packet(THIS, Some(&other.token)), from).await;
                        return (i, from);
                    }
                    THIS if !viewer && answered.contains(&(i, from)) => return (i, from),
                    _ => {}
                }
            }
        }
    }
}

impl Search<'_> {
    /// `sources`: this end's addresses.
    pub(super) async fn over_six(&self, main: &Arc<netwatch::UdpSocket>, sources: fn() -> Vec<IpAddr>) {
        for round in 0..ATTEMPTS {
            match self.once_over_six(main, sources, round).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => return self.notes.add(format!("UDP6 round {round}: {e:#}")),
            }
        }
    }

    /// Whether there is any use in trying again.
    async fn once_over_six(&self, main: &Arc<netwatch::UdpSocket>, sources: fn() -> Vec<IpAddr>, round: u8) -> Result<bool> {
        let notes = self.notes;
        let sources = tokio::task::spawn_blocking(sources).await?;
        let mut socks: Vec<_> = sources.into_iter().filter(|ip| usable(*ip)).filter_map(|ip| card::at(ip).ok()).take(MAX).collect();
        let at = socks.iter().map(UdpSocket::local_addr).collect::<io::Result<_>>()?;
        let mine = Offer { token: some()?, name: new_name()?, at };
        say(self.c, &mine.message(round)).await?;
        if mine.at.is_empty() {
            notes.add("UDP6: no address here");
            return Ok(false);
        }
        let Ok(other) = timeout(EXCHANGE, self.hears.that(|m| Offer::read(m, round))).await else {
            notes.add(format!("UDP6 round {round}: the other end offers nothing"));
            return Ok(false);
        };
        let other = other?;
        let (here, there) = (notes::some(&mine.at), notes::some(&other.at));
        notes.add(format!("UDP6 round {round}: {here} here, {there} there"));
        if other.at.is_empty() {
            return Ok(false);
        }
        let (began, mut heard) = (Instant::now(), false);
        let within = if self.viewer { WINDOW } else { WINDOW + LONGER };
        let met = timeout(within, probe(&socks, &mine.token, &other, self.viewer, &mut heard)).await;
        let ms = began.elapsed().as_millis();
        let Ok((i, real)) = met else {
            let what = if heard { "heard the other end, but no pair" } else { "heard nothing" };
            notes.add(format!("UDP6 round {round}: {what}, {ms} ms"));
            return Ok(true);
        };
        notes.add(format!("UDP6 round {round}: met {real} after {ms} ms"));
        let s = netwatch::UdpSocket::from_std(socks.swap_remove(i).into_std()?)?;
        drop(socks);
        let pair = Arc::new(Pair { s, real, name: mine.name });
        let here = Here::new(self.ep, other.name).await;
        self.put(main, pair.clone(), mine.name, real, here, format!("over UDP6, round {round}"));
        let used = Instant::now() + IROH;
        // (The first one may have got lost, and the host still be waiting for it.)
        for _ in 0..if self.viewer { 8 } else { 0 } {
            sleep(Duration::from_millis(50)).await;
            pair.say(&packet(THIS, Some(&other.token)));
        }
        sleep(used.saturating_duration_since(Instant::now())).await;
        notes.add(format!("UDP6 round {round}: iroh didn't use that"));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{read_name, real, Hears, Hole, Told};
    use super::*;
    use crate::notes::Notes;
    use crate::{endpoint, outside, runtime, EndpointAddr, Meet, SecretKey, Straight, TransportAddr, SESSION};
    use iroh::endpoint::Connection;
    use iroh::Endpoint;
    use std::future::Future;
    use std::sync::Mutex;

    #[test]
    fn what_is_offered() {
        let at = |n: usize| (1..=n).map(|n| format!("[2408:1::{n}]:53000").parse().unwrap()).collect::<Vec<SocketAddr>>();
        let offer = |at| Offer { token: [9; 12], name: new_name().unwrap(), at };
        for n in 0..=MAX {
            let o = offer(at(n));
            let m = o.message(1);
            assert_eq!(Offer::read(&[&m[..], b"more"].concat(), 1).as_ref(), Some(&o));
            assert!(Offer::read(&m, 0).is_none() && (0..m.len()).all(|n| Offer::read(&m[..n], 1).is_none()));
            // (Nothing else that is said is taken for it, nor it for something else.)
            assert!(Told::read(&m).is_none() && read_name(&m, 1).is_none());
        }
        assert!(Offer::read(&offer(at(MAX + 1)).message(1), 1).is_none());
        let named = Offer { name: "203.0.113.5:2000".parse().unwrap(), ..offer(at(1)) };
        assert!(Offer::read(&named.message(1), 1).is_none());
        // Nobody is sent to somewhere at home, or to a service.
        for no in ["[::]:53000", "[fe80::1]:53000", "[fd00::2]:53000", "[ff02::1]:53000", "[::ffff:127.0.0.1]:53000", "[2001:db8::2]:53000", "[2002:7f00:1::1]:53000", "[3fff::1]:53000", "[2408:1::1]:443"] {
            assert!(Offer::read(&offer(vec![no.parse().unwrap()]).message(1), 1).is_none(), "{no}");
        }
    }

    async fn local() -> UdpSocket {
        UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap()
    }

    fn offer(s: &[UdpSocket]) -> Offer {
        Offer {
            name: new_name().unwrap(),
            token: some().unwrap(),
            at: s.iter().map(|s| s.local_addr().unwrap()).collect(),
        }
    }

    #[tokio::test]
    async fn rejects_wrong_source_wrong_token_and_one_way_traffic() {
        let viewer = [local().await];
        let host = [local().await];
        let (v, h) = (offer(&viewer), offer(&host));
        let other = local().await;
        other.send_to(&packet(ANSWER, Some(&v.token)), v.at[0]).await.unwrap();
        host[0].send_to(&packet(ANSWER, Some(&[0; 12])), v.at[0]).await.unwrap();
        host[0].send_to(&packet(ASK, Some(&v.token)), v.at[0]).await.unwrap();
        let mut heard = false;
        assert!(timeout(Duration::from_millis(300), probe(&viewer, &v.token, &h, true, &mut heard)).await.is_err());
        assert!(heard);
    }

    #[test]
    fn quic_over_the_selected_ipv6_sockets() {
        runtime().block_on(async {
            timeout(Duration::from_secs(10), async {
                let mut viewer = vec![local().await, local().await];
                let mut host = vec![local().await];
                let (v, h) = (offer(&viewer), offer(&host));
                // Simulate a stale first address by replacing its socket.
                viewer[0] = local().await;
                let (mut vh, mut hh) = (false, false);
                let ((i, there), (j, back)) = tokio::join!(
                    probe(&viewer, &v.token, &h, true, &mut vh),
                    probe(&host, &h.token, &v, false, &mut hh),
                );
                assert_eq!((i, j, there, back), (1, 0, h.at[0], v.at[1]));
                // (Neither chooses a way: iroh would soon take the one inside this computer.)
                let a = endpoint(SecretKey::generate(), &Meet::Nowhere, Straight::None, false).await.unwrap();
                let b = endpoint(SecretKey::generate(), &Meet::Nowhere, Straight::None, true).await.unwrap();
                let attach = |ep: &Endpoint, socket: UdpSocket, name, real| {
                    let main = ep.bound_sockets().into_iter().find(|a| a.is_ipv4()).and_then(netwatch::socket_on).unwrap();
                    let s = netwatch::UdpSocket::from_std(socket.into_std().unwrap()).unwrap();
                    main.set_detour(name, Arc::new(Pair { s, real, name }));
                };
                attach(&a, viewer.swap_remove(i), v.name, there);
                attach(&b, host.swap_remove(j), h.name, back);
                // Give the viewer only the detour. No relay and no other address.
                let to = EndpointAddr::new(b.id()).with_ip_addr(v.name);
                let (client, server) = tokio::join!(a.connect(to, SESSION), async { b.accept().await.unwrap().await });
                let (client, server) = (client.unwrap(), server.unwrap());
                assert_eq!(named(&client), Some(v.name));
                say(&client, b"via UDP6").await.unwrap();
                let mut rx = server.accept_uni().await.unwrap();
                assert_eq!(rx.read_to_end(64).await.unwrap(), b"via UDP6");
                client.close(0u32.into(), b"done");
            }).await.expect("IPv6 loopback or QUIC handoff timed out");
        });
    }

    /// Two that are connected; the viewer first. (Neither chooses a way: iroh would close all others.)
    async fn connected() -> [(Endpoint, Connection); 2] {
        let a = endpoint(SecretKey::generate(), &Meet::Nowhere, Straight::None, false).await.unwrap();
        let b = endpoint(SecretKey::generate(), &Meet::Nowhere, Straight::None, true).await.unwrap();
        let (c, s) = tokio::join!(a.connect(b.addr(), SESSION), async { b.accept().await.unwrap().await });
        [(a, c.unwrap()), (b, s.unwrap())]
    }

    /// One end's part, until `done`, or all was tried. What it noted, and the pairs found.
    async fn end((ep, c): &(Endpoint, Connection), viewer: bool, sources: fn() -> Vec<IpAddr>, done: impl Future<Output = ()>) -> (String, Vec<Arc<Hole>>) {
        let (hears, notes, holes) = (Hears::new(c), Notes::new(), Mutex::default());
        let search = Search { ep, c, viewer, hears: &hears, notes: &notes, holes: &holes };
        let main = ep.bound_sockets().into_iter().find(|a| a.is_ipv4()).and_then(netwatch::socket_on).unwrap();
        tokio::select! {
            () = search.over_six(&main, sources) => {}
            () = done => {}
        }
        (notes.all(), holes.into_inner().unwrap())
    }

    /// iroh has a way to a name: that is the pair.
    fn named(c: &Connection) -> Option<SocketAddr> {
        c.paths().iter().find_map(|p| match p.remote_addr() {
            TransportAddr::Ip(a) => Some(SocketAddr::new(a.ip().to_canonical(), a.port())).filter(is_name),
            _ => None,
        })
    }

    fn here() -> Vec<IpAddr> {
        vec![Ipv6Addr::LOCALHOST.into()]
    }

    #[test]
    fn iroh_takes_the_way_found() {
        runtime().block_on(async {
            let both = connected().await;
            let used = || async {
                while !both.iter().all(|(_, c)| named(c).is_some()) {
                    sleep(Duration::from_millis(5)).await;
                }
            };
            let ((v, _v), (h, _h)) = tokio::join!(end(&both[0], true, here, used()), end(&both[1], false, here, used()));
            for (_, c) in &both {
                let name = named(c).unwrap_or_else(|| panic!("{v}{h}"));
                // By its name it would look far away.
                assert!(outside(name.ip()) && !outside(real(name).ip()));
            }
        });
    }

    #[test]
    fn an_end_without_ipv6_says_so() {
        runtime().block_on(async {
            let (both, began) = (connected().await, Instant::now());
            let never = std::future::pending;
            let ((v, _), (h, _)) = tokio::join!(end(&both[0], true, Vec::new, never()), end(&both[1], false, here, never()));
            assert!(began.elapsed() < EXCHANGE / 2 && v.contains("no address here") && h.contains("none there"), "{v}{h}");
        });
    }
}
