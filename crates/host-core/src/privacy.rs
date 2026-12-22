//! The session's displays, written once, on a thread of its own: the privacy screen, and the
//! picture following the displays that come and go (screens.rs). One thing at a time, as each moves
//! the picture and takes seconds, which the viewer's input must not wait for.
//!
//! Privacy screen requests are done in order, the newest only when several are waiting, each
//! answered with the state it left. The picture for the cover arrives in chunks (T_PRIVACY_IMAGE).

use crate::log;
use crate::platform::{HostSession, Privacy};
use crate::screens::{Place, Watch};
use crate::session::SessionLink;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, SendError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use uulan_core::config::{picture_kind, PRIVACY_IMAGE_MAX};
use uulan_core::proto::*;

/// A request: PRIVACY_MODE_*, or `OFF_AT_HOST`, with the viewer's screen for 熄屏 (超级屏).
type Req = (u8, Option<(u16, u16, u16)>);

/// The shortcut typed at the host (the viewer is told PRIVACY_OFF_AT_HOST).
const OFF_AT_HOST: u8 = 0x80;

/// Ends the screen after the request being done, then runs `then`; says when that is over.
type Ending = (Arc<PrivacyCtl>, Box<dyn FnOnce() + Send>, Sender<()>);

enum Msg {
    Req(Req),
    /// Something changed about the displays: look now.
    Look,
    /// The session ended while a request was being done (always the last message).
    End(Ending),
}

/// What went wrong, for the viewer's note (the sentences for when a session ends don't fit in it).
fn reason(e: &anyhow::Error) -> String {
    let parts: Vec<String> = e.chain().filter(|c| !c.is::<crate::ForViewer>()).map(|c| c.to_string()).collect();
    if parts.is_empty() { e.to_string() } else { parts.join("：") }
}

#[derive(Default)]
struct State {
    adapter: Option<Box<dyn Privacy>>,
    /// The session whose displays are looked after.
    platform: Option<Arc<dyn HostSession>>,
    covered: bool,
    /// 熄屏 is on, for this screen.
    dark: Option<Option<(u16, u16, u16)>>,
    image: Option<Vec<u8>>,
    image_rx: Option<(usize, Vec<u8>)>,
    ended: bool,
}

pub(crate) struct PrivacyCtl {
    state: Mutex<State>,
    tx: Mutex<Option<Sender<Msg>>>,
    /// The thread is doing something with the displays (maybe for seconds; holding `state` if it
    /// is a request).
    busy: AtomicBool,
    /// The session is ending: nothing is started any more.
    ending: AtomicBool,
    link: Weak<SessionLink>,
}

impl PrivacyCtl {
    /// Starts the thread. `platform`: the session, whose displays it looks after from now on.
    pub fn start(adapter: Option<Box<dyn Privacy>>, platform: Option<Arc<dyn HostSession>>, link: &Arc<SessionLink>) -> Arc<Self> {
        let (tx, rx) = channel();
        let me = Arc::new(PrivacyCtl {
            state: Mutex::new(State { adapter, platform, ..Default::default() }),
            tx: Mutex::new(Some(tx)),
            busy: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            link: Arc::downgrade(link),
        });
        let weak = Arc::downgrade(&me);
        if let Err(e) = std::thread::Builder::new().name("host-displays".into()).spawn(move || Self::run(weak, rx)) {
            log(format!("privacy screen: no thread: {e}"));
            *me.tx.lock().unwrap() = None;
        }
        me
    }

    pub fn is_dark(&self) -> bool {
        self.state.lock().unwrap().dark.is_some()
    }

    /// T_PRIVACY from the viewer.
    pub fn request(&self, mode: u8, screen: Option<(u16, u16, u16)>) {
        let tx = self.tx.lock().unwrap();
        if self.ending.load(SeqCst) {
            return;
        }
        if let Some(t) = tx.as_ref() {
            let _ = t.send(Msg::Req((mode, screen)));
        }
    }

    /// The displays changed: looks at them now rather than at the next second.
    pub fn look_now(&self) {
        if let Some(t) = self.tx.lock().unwrap().as_ref() {
            let _ = t.send(Msg::Look);
        }
    }

    fn run(weak: Weak<Self>, rx: Receiver<Msg>) {
        let mut watch = Watch::default();
        loop {
            let first = match rx.recv_timeout(watch.every()) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // The newest request only (an ending is always the last).
            let mut req = None;
            for m in first.into_iter().chain(rx.try_iter()) {
                match m {
                    Msg::Look => {}
                    Msg::Req(r) => req = Some(r),
                    Msg::End((me, then, done)) => {
                        me.finish();
                        then();
                        let _ = done.send(());
                        return;
                    }
                }
            }
            let Some(me) = weak.upgrade() else { return };
            me.busy.store(true, SeqCst);
            // Read after `busy` is set, as end() reads `busy` after setting `ending`: either this
            // sees the ending, or end() sees this busy and leaves it to us.
            let state = match req {
                _ if me.ending.load(SeqCst) => None,
                Some(req) => me.apply(req),
                None => me.look_after(&mut watch),
            };
            me.busy.store(false, SeqCst);
            if let (Some((state, why)), Some(l)) = (state, me.link.upgrade()) {
                l.send(T_PRIVACY, &[&[state], why.as_bytes()].concat());
            }
        }
    }

    /// Between requests: the displays stay dark if they should be, and the picture is on the
    /// display it belongs on. Returns the privacy screen's state if that is another one now.
    fn look_after(&self, watch: &mut Watch) -> Option<(u8, String)> {
        let platform = {
            let mut st = self.state.lock().unwrap();
            let st = &mut *st;
            if let (Some(screen), Some(p)) = (st.dark, st.adapter.as_mut()) {
                if let Err(e) = p.keep_off() {
                    log(format!("displays off: over, only the cover stays: {e:#}"));
                    st.dark = None;
                    p.displays_on();
                    return Some((PRIVACY_ON, reason(&e)));
                }
                // The picture is on the virtual display the windows were gathered on.
                if screen.is_some() || p.dark_gathers_windows() {
                    return None;
                }
            }
            st.platform.clone()?
        };
        let seen = platform.look()?;
        let to = watch.look(seen, Instant::now())?;
        let moved = platform.go_to(to);
        let link = self.link.upgrade().filter(|l| !l.stopped())?;
        let first = watch.moved(to, moved.is_ok(), Instant::now());
        match moved {
            Ok(()) => {
                log(format!("the picture is on {to:?} now ({seen:?})"));
                match (seen.on, to) {
                    // It was there all the time, only the picture stood still.
                    (None, Place::Home) => {}
                    (None, Place::Virtual) => link.notice("对方的显示器断开了，画面改用虚拟显示器"),
                    (None, Place::Other) => link.notice("正在看的显示器断开了，画面换到了对方的另一块显示器"),
                    (Some(_), _) => link.notice("对方的显示器接回来了，画面已换回去"),
                }
            }
            Err(e) => {
                log(format!("the picture can't go to {to:?} ({seen:?}): {e:#}"));
                if first && seen.on.is_none() {
                    let what = if seen.home { "对方的画面停住了" } else { "对方的显示器断开了，画面停住了" };
                    link.notice(&format!("{what}（{}），正在重试", reason(&e)));
                }
            }
        }
        None
    }

    /// The state to tell the viewer (None: the session has ended), and why the displays aren't dark
    /// if they should be.
    fn apply(self: &Arc<Self>, req: Req) -> Option<(u8, String)> {
        let mut why = String::new();
        self.apply_or(req, &mut why).map(|state| (state, why))
    }

    fn apply_or(self: &Arc<Self>, (req, screen): Req, why: &mut String) -> Option<u8> {
        let mut st = self.state.lock().unwrap();
        if st.ended {
            return None;
        }
        let st = &mut *st;
        let Some(p) = st.adapter.as_mut() else {
            return Some(if req == PRIVACY_MODE_OFF || req == OFF_AT_HOST { PRIVACY_OFF } else { PRIVACY_UNSUPPORTED });
        };
        let screen = screen.filter(|&s| s != OWN_SCREEN || !p.dark_gathers_windows());
        // Another size: the real displays come back in between (there must always be one).
        let mut was_dark = false;
        if req != PRIVACY_MODE_DISPLAYS_OFF || st.dark.is_some_and(|d| d != screen) {
            if st.dark.take().is_some() {
                p.displays_on();
                was_dark = true;
            }
        }
        if req != PRIVACY_MODE_COVER && req != PRIVACY_MODE_DISPLAYS_OFF {
            let here = req == OFF_AT_HOST;
            if st.covered || was_dark {
                p.uncover();
                st.covered = false;
                log(if here { "privacy screen off (shortcut typed here)" } else { "privacy screen off" });
            }
            return Some(if here { PRIVACY_OFF_AT_HOST } else { PRIVACY_OFF });
        }
        if !st.covered {
            let weak = Arc::downgrade(self);
            let hotkey = Box::new(move || {
                if let Some(me) = weak.upgrade() {
                    me.request(OFF_AT_HOST, None);
                }
            });
            match p.cover(st.image.clone(), hotkey) {
                Ok(how) => {
                    log(format!("privacy screen on ({how})"));
                    st.covered = true;
                }
                Err(e) => {
                    log(format!("privacy screen unavailable: {e:#}"));
                    // No displays off without the cover (it holds the shortcut to undo it).
                    return Some(PRIVACY_UNSUPPORTED);
                }
            }
        }
        if req == PRIVACY_MODE_COVER || st.dark.is_some() {
            return Some(if st.dark.is_some() { PRIVACY_DISPLAYS_OFF } else { PRIVACY_ON });
        }
        match p.displays_off(screen) {
            Ok(()) => {
                st.dark = Some(screen);
                Some(PRIVACY_DISPLAYS_OFF)
            }
            Err(e) => {
                // The cover only (the viewer says it fell back).
                log(format!("displays off unavailable: {e:#}"));
                *why = reason(&e);
                Some(PRIVACY_ON)
            }
        }
    }

    /// A T_PRIVACY_IMAGE chunk: u32 total, u32 offset, bytes (total 0: no picture).
    pub fn image_chunk(&self, r: &mut Reader) {
        let (Some(total), Some(offset)) = (r.u32(), r.u32()) else { return };
        let chunk = r.rest();
        let mut st = self.state.lock().unwrap();
        let done: Option<Option<Vec<u8>>> = if total == 0 {
            st.image_rx = None;
            Some(None)
        } else if total as u64 > PRIVACY_IMAGE_MAX || offset as usize + chunk.len() > total as usize {
            st.image_rx = None;
            None
        } else {
            if offset == 0 {
                st.image_rx = Some((total as usize, Vec::with_capacity((total as usize).min(4 << 20))));
            }
            match st.image_rx.as_mut() {
                Some((want, buf)) if *want == total as usize && buf.len() == offset as usize => {
                    buf.extend_from_slice(chunk);
                    if buf.len() < *want {
                        None
                    } else {
                        let img = st.image_rx.take().unwrap().1;
                        if picture_kind(&img).is_some() {
                            Some(Some(img))
                        } else {
                            log("privacy screen: the viewer sent a picture format this host can't show");
                            None
                        }
                    }
                }
                _ => {
                    st.image_rx = None;
                    None
                }
            }
        };
        if let Some(img) = done {
            st.image = img.clone();
            if st.covered {
                if let Some(p) = st.adapter.as_mut() {
                    p.set_image(img);
                }
            }
        }
    }

    /// The session ended: displays back on, cover down, then `then` (which lets the platform's
    /// session go: the cover and 熄屏 need it until they are down). While the thread is doing
    /// something (putting the cover up can take seconds, and on a Mac the main thread, which this
    /// may be called on), it does all this when that is done; `wait`: wait for it here (not on a
    /// thread that may be needed for it).
    pub fn end(self: &Arc<Self>, wait: bool, then: Box<dyn FnOnce() + Send>) {
        self.ending.store(true, SeqCst);
        let tx = self.tx.lock().unwrap().take();
        let mut then = then;
        if let Some(tx) = tx.filter(|_| self.busy.load(SeqCst)) {
            let (done, over) = channel();
            match tx.send(Msg::End((self.clone(), then, done))) {
                Ok(()) => {
                    if wait {
                        let _ = over.recv();
                    }
                    return;
                }
                // The thread is gone: here, then.
                Err(SendError(Msg::End((_, t, _)))) => then = t,
                Err(_) => unreachable!(),
            }
        }
        self.finish();
        then();
    }

    fn finish(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.ended {
            return;
        }
        st.ended = true;
        let (dark, covered) = (st.dark.take().is_some(), std::mem::take(&mut st.covered));
        if let Some(p) = st.adapter.as_mut() {
            if dark {
                p.displays_on();
            }
            if covered || dark {
                p.uncover();
                log("privacy screen off (session ended)");
            }
        }
        st.adapter = None;
        st.platform = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    /// Puts the cover up only when the test lets it (a Mac's cover waits for the main thread).
    struct Gated {
        gate: Receiver<()>,
        seen: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Privacy for Gated {
        fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
            self.seen.lock().unwrap().push("cover going up");
            self.gate.recv()?;
            self.seen.lock().unwrap().push("cover");
            Ok("test".into())
        }
        fn uncover(&mut self) {
            self.seen.lock().unwrap().push("uncover");
        }
        fn set_image(&mut self, _: Option<Vec<u8>>) {}
        fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
            Ok(())
        }
        fn displays_on(&mut self) {}
    }

    fn link() -> Arc<SessionLink> {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _peer = l.accept().unwrap();
        SessionLink::new(c, 1)
    }

    fn wait_for(seen: &Mutex<Vec<&'static str>>, what: &str) {
        for _ in 0..500 {
            if seen.lock().unwrap().iter().any(|s| *s == what) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no {what}: {:?}", seen.lock().unwrap());
    }

    #[test]
    fn ending_while_the_cover_goes_up_does_not_wait_where_it_may_not() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = PrivacyCtl::start(Some(Box::new(Gated { gate, seen: seen.clone() })), None, &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        // Ended on a thread the cover needs: returns at once, the rest comes after the cover.
        let s = seen.clone();
        p.end(false, Box::new(move || s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up"]);
        open.send(()).unwrap();
        wait_for(&seen, "let go");
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
        // Nothing more after the end.
        p.request(PRIVACY_MODE_COVER, None);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn ending_while_the_cover_goes_up_waits_where_it_may() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = PrivacyCtl::start(Some(Box::new(Gated { gate, seen: seen.clone() })), None, &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            open.send(()).unwrap();
        });
        let s = seen.clone();
        p.end(true, Box::new(move || s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
    }

    #[test]
    fn says_why_the_displays_stay_on() {
        struct Cover;
        impl Privacy for Cover {
            fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
                Ok("test".into())
            }
            fn uncover(&mut self) {}
            fn set_image(&mut self, _: Option<Vec<u8>>) {}
            fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
                Err(anyhow::Error::new(crate::ForViewer("对方电脑出错了".into())).context("拒绝访问").context("启用虚拟显示器"))
            }
            fn displays_on(&mut self) {}
        }
        let p = PrivacyCtl::start(Some(Box::new(Cover)), None, &link());
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, None)), Some((PRIVACY_ON, "启用虚拟显示器：拒绝访问".into())));
        assert_eq!(p.apply((PRIVACY_MODE_COVER, None)), Some((PRIVACY_ON, String::new())));
    }

    /// Where 熄屏 gathers the windows on a virtual display itself (Windows), 超级屏 of the viewer's
    /// own size is the same thing and changes nothing; elsewhere (Mac) it is another.
    #[test]
    fn super_screen_of_the_viewers_size_after_dark() {
        struct Dark {
            gathers: bool,
            seen: Arc<Mutex<Vec<Option<(u16, u16, u16)>>>>,
        }
        impl Privacy for Dark {
            fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
                Ok("test".into())
            }
            fn uncover(&mut self) {}
            fn set_image(&mut self, _: Option<Vec<u8>>) {}
            fn dark_gathers_windows(&self) -> bool {
                self.gathers
            }
            fn displays_off(&mut self, screen: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
                self.seen.lock().unwrap().push(screen);
                Ok(())
            }
            fn displays_on(&mut self) {}
        }
        let wide = (3440, 1440, 100);
        for (gathers, want) in [(true, vec![None, Some(wide)]), (false, vec![None, Some(OWN_SCREEN), Some(wide)])] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let p = PrivacyCtl::start(Some(Box::new(Dark { gathers, seen: seen.clone() })), None, &link());
            for screen in [None, Some(OWN_SCREEN), Some(wide)] {
                assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, screen)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
            }
            assert_eq!(*seen.lock().unwrap(), want);
        }
    }

    /// The displays can't stay dark (their virtual one is gone): back on, and the viewer hears it.
    #[test]
    fn displays_that_cannot_stay_off_come_back_on() {
        struct Failing {
            seen: Arc<Mutex<Vec<&'static str>>>,
            left: u32,
        }
        impl Privacy for Failing {
            fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
                Ok("test".into())
            }
            fn uncover(&mut self) {}
            fn set_image(&mut self, _: Option<Vec<u8>>) {}
            fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
                self.seen.lock().unwrap().push("off");
                Ok(())
            }
            fn keep_off(&mut self) -> anyhow::Result<()> {
                self.seen.lock().unwrap().push("look");
                self.left -= 1;
                if self.left == 0 {
                    anyhow::bail!("虚拟显示器不见了");
                }
                Ok(())
            }
            fn displays_on(&mut self) {
                self.seen.lock().unwrap().push("on");
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        // (A link kept: without it the thread's answers go nowhere.)
        let link = link();
        let p = PrivacyCtl::start(Some(Box::new(Failing { seen: seen.clone(), left: 2 })), None, &link);
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, None)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
        let mut watch = Watch::default();
        assert_eq!(p.look_after(&mut watch), None);
        assert!(p.is_dark());
        assert_eq!(p.look_after(&mut watch), Some((PRIVACY_ON, "虚拟显示器不见了".into())));
        assert!(!p.is_dark());
        // The cover stays, and nothing is looked at any more.
        assert_eq!(p.look_after(&mut watch), None);
        assert_eq!(p.apply((PRIVACY_MODE_COVER, None)), Some((PRIVACY_ON, String::new())));
        assert_eq!(*seen.lock().unwrap(), ["off", "look", "look", "on"]);
    }

    /// Looks and requests waiting together: the newest request is done, whatever comes after it.
    #[test]
    fn a_look_does_not_displace_a_request() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = PrivacyCtl::start(Some(Box::new(Gated { gate, seen: seen.clone() })), None, &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        p.look_now();
        p.request(PRIVACY_MODE_COVER, None);
        p.request(PRIVACY_MODE_OFF, None);
        p.look_now();
        open.send(()).unwrap();
        wait_for(&seen, "uncover");
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover"]);
    }

    #[test]
    fn ending_when_idle_is_done_at_once() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = PrivacyCtl::start(Some(Box::new(Gated { gate, seen: seen.clone() })), None, &link);
        open.send(()).unwrap();
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover");
        while p.busy.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let s = seen.clone();
        p.end(false, Box::new(move || s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
    }
}
