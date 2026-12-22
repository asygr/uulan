//! 熄屏 on the Windows host: this PC's monitors show nothing (their outputs are turned off, the way
//! Win+P's 仅第二屏幕 does it) while the session streams a virtual monitor the size of the viewer's
//! screen instead (vdisplay.rs: needs the system service, which installs its driver). The
//! monitors go into standby with no signal; the privacy screen stays up underneath in case one
//! comes back on its own. Ending it puts the layout back as it was.
//!
//! A host that dies with it on leaves that to the next system host: vdisplay::cleanup takes down
//! the virtual monitor, and `recover` asks Windows for the layout it keeps for the real monitors.

use super::displays::{self, Display, Target};
use super::log;
use super::vdisplay::{self, Spec};
use anyhow::{anyhow, bail, Result};
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::POINTL;
use windows::Win32::Graphics::Gdi::{DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID};

#[derive(Clone)]
pub struct Layout {
    pub paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

/// The display paths and their modes: `QDC_ONLY_ACTIVE_PATHS`, or `QDC_ALL_PATHS` for every
/// monitor that could be on.
pub fn query(which: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Layout> {
    unsafe {
        for _ in 0..3 {
            let (mut np, mut nm) = (0u32, 0u32);
            GetDisplayConfigBufferSizes(which, &mut np, &mut nm).ok()?;
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let r = QueryDisplayConfig(which, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
            // The layout changed between the two calls: again.
            if r == windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            r.ok()?;
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok(Layout { paths, modes });
        }
        bail!("QueryDisplayConfig: the layout keeps changing")
    }
}

pub fn apply(l: Option<&Layout>, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<()> {
    let r = unsafe { SetDisplayConfig(l.map(|l| &l.paths[..]), l.map(|l| &l.modes[..]), flags) };
    if r != 0 {
        bail!("SetDisplayConfig: error {r}");
    }
    Ok(())
}

/// Waits up to `d` for `done` to hold for the monitors DXGI lists.
fn wait_for(d: Duration, done: impl Fn(&[Display]) -> bool) -> Option<Vec<Display>> {
    let end = Instant::now() + d;
    loop {
        let all = displays::all();
        if done(&all) {
            return Some(all);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One more monitor on the desktop, beside those that are on (Windows' own "extend" would also turn
/// on what is off on purpose). One that shows the same as another gets a picture of its own.
pub fn add(target: Target) -> Result<()> {
    super::desktop::follow();
    let mut l = query(QDC_ALL_PATHS)?;
    let source = |p: &DISPLAYCONFIG_PATH_INFO| (p.sourceInfo.adapterId.HighPart, p.sourceInfo.adapterId.LowPart, p.sourceInfo.id);
    let on = |p: &DISPLAYCONFIG_PATH_INFO| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0;
    let all = std::mem::take(&mut l.paths);
    l.paths = all.iter().filter(|p| on(p) && displays::target_of(p) != target).copied().collect();
    let free = all.iter().find(|p| {
        displays::target_of(p) == target && p.targetInfo.targetAvailable.as_bool() && !l.paths.iter().any(|q| source(q) == source(p))
    });
    let mut p = *free.ok_or_else(|| anyhow!("显卡没有空着的输出给它"))?;
    p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
    p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    l.paths.push(p);
    apply(Some(&l), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES)
}

/// Turns every monitor but `target` off, which is then at the desktop's origin. Returns how many,
/// and the layout before.
pub fn only(target: Target) -> Result<(usize, Layout)> {
    let before = query(QDC_ONLY_ACTIVE_PATHS)?;
    let mut off = before.clone();
    let mut kept = 0;
    for p in off.paths.iter_mut() {
        if displays::target_of(p) == target {
            kept += 1;
            let i = unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize;
            if let Some(m) = off.modes.get_mut(i).filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) {
                m.Anonymous.sourceMode.position = POINTL { x: 0, y: 0 };
            }
        } else {
            p.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
            p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        }
    }
    if kept == 0 {
        bail!("虚拟显示器没有出现在显示布局里");
    }
    let others = off.paths.len() - kept;
    if others > 0 {
        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
        if let Err(e) = apply(Some(&off), flags) {
            // Some drivers want the active paths only.
            log(format!("displays off: {e:#}; trying with the virtual monitor's path alone"));
            off.paths.retain(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0);
            apply(Some(&off), flags).map_err(|e| anyhow!("关不掉实体显示器：{e:#}"))?;
        }
    }
    Ok((others, before))
}

/// The real monitors are dark while this lives.
pub struct Dark {
    /// The layout to put back (the real monitors, with the virtual one beside them).
    saved: Option<Layout>,
    /// Plugged in, but not on the desktop when it began: they stay off after it, too.
    off: Vec<Target>,
    /// The virtual monitor, and what it was asked to be.
    hold: Option<vdisplay::Hold>,
    pub spec: Spec,
    /// When a monitor that came on by itself went off again, in the last minute.
    again: Vec<Instant>,
    /// Since when they can't be kept off.
    failing: Option<Instant>,
}

/// How often in a minute monitors that come on by themselves are turned off again, and how long
/// that may fail, before giving up.
const AGAIN: usize = 6;
const FAILING: Duration = Duration::from_secs(3);

impl Dark {
    /// Turns the real monitors' outputs off, leaving the virtual one (at `spec`) on its own.
    /// Returns it, as Windows lists it once it is the only one.
    pub fn start(spec: Spec) -> Result<(Dark, Display)> {
        // The system host: the display layout is set from the input desktop.
        super::desktop::follow();
        let hold = vdisplay::acquire(spec)?;
        let target = hold.target;
        let mut dark = Dark { saved: None, off: displays::left_out(), hold: Some(hold), spec, again: Vec::new(), failing: None };
        let (real, saved) = only(target)?;
        if real > 0 {
            dark.saved = Some(saved);
            log(format!("displays off: {real} other monitor(s), streaming the virtual monitor"));
        }
        let all = wait_for(Duration::from_secs(5), |all| all.iter().all(|d| d.target == target) && !all.is_empty())
            .ok_or_else(|| anyhow!("实体显示器 5 秒内没有关掉"))?;
        let v = all.into_iter().next().ok_or_else(|| anyhow!("虚拟显示器不见了"))?;
        Ok((dark, v))
    }

    /// The virtual monitor, if it is still there.
    pub fn monitor(&self) -> Option<Display> {
        super::desktop::follow();
        let target = self.hold.as_ref()?.target;
        displays::all().into_iter().find(|d| d.target == target && !d.gone)
    }

    /// Looked at about once a second: a monitor that came on by itself (plugged in, or woken up)
    /// goes off again. An error: the virtual one is gone, or they don't stay off.
    pub fn keep(&mut self) -> Result<()> {
        let (Some(h), Some(on)) = (&self.hold, displays::active()) else { return Ok(()) };
        let there = on.iter().any(|m| m.target == h.target && !m.gone);
        if there && on.iter().all(|m| m.target == h.target) {
            self.failing = None;
            return Ok(());
        }
        let now = Instant::now();
        let off = if there {
            self.again.retain(|t| now - *t < Duration::from_secs(60));
            if self.again.len() >= AGAIN {
                bail!("对方的显示器自己又亮了，关不住");
            }
            self.again.push(now);
            only(h.target)
        } else {
            Err(anyhow!("虚拟显示器不见了"))
        };
        match off {
            Ok((n, before)) => {
                log(format!("displays off: {n} monitor(s) came on by themselves, off again"));
                self.saved.get_or_insert(before);
                self.failing = None;
            }
            Err(e) if now - *self.failing.get_or_insert(now) >= FAILING => return Err(e),
            Err(e) => log(format!("displays off: {e:#}")),
        }
        Ok(())
    }

    /// The real monitors back on (and the virtual one gone, or as it was): the monitor to stream
    /// again, the one the session is for (`home`) if it is back, else the main one. No real one came
    /// back: the virtual one stays, held by what comes with it.
    pub fn end(mut self, home: Option<&Display>) -> (Option<Display>, Option<vdisplay::Hold>) {
        let was_dark = self.saved.is_some();
        let gone = self.hold.as_ref().filter(|h| h.is_last()).map(|h| h.target);
        if !self.lights() {
            return (None, self.hold.take());
        }
        self.let_go();
        let all = if was_dark {
            wait_for(Duration::from_secs(3), |all| !all.iter().any(|d| Some(d.target) == gone) && all.iter().any(|d| !d.virt))
                .unwrap_or_else(displays::all)
        } else {
            displays::all()
        };
        let back = home.and_then(|h| all.iter().find(|d| d.is(h)).cloned());
        (back.or_else(|| displays::choose(&all, home.map_or(0, |h| h.id))), None)
    }

    /// The real monitors' outputs back on. False: none came on.
    fn lights(&mut self) -> bool {
        let Some(l) = self.saved.take() else { return true };
        super::desktop::follow();
        let virt = self.hold.as_ref().map(|h| h.target);
        let real_on = || displays::active().is_some_and(|m| m.iter().any(|m| m.real(virt)));
        if !real_on() && displays::left_out().is_empty() {
            log("displays back: none is plugged in any more");
            return false;
        }
        let r = apply(Some(&l), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES)
            .inspect_err(|e| log(format!("displays back: {e:#}; using the layout Windows keeps")))
            .or_else(|_| apply(None, SDC_APPLY | SDC_USE_DATABASE_CURRENT))
            .inspect_err(|e| log(format!("displays back: {e:#}; extending")))
            .or_else(|_| apply(None, SDC_APPLY | SDC_TOPOLOGY_EXTEND));
        if let Err(e) = r {
            log(format!("displays back: {e:#} (Win+P brings them back)"));
            return false;
        }
        // One was plugged in meanwhile, which that layout doesn't know.
        if displays::left_out().iter().any(|t| !self.off.contains(t)) {
            log("displays back: with one more than before");
            restore_kept();
        }
        // Before the virtual monitor goes: there must always be one left.
        let back = wait_for(Duration::from_secs(5), |_| real_on()).is_some();
        log(if back { "displays back on" } else { "displays back: no real monitor after 5 s" });
        back
    }

    fn let_go(&mut self) {
        if let Some(h) = self.hold.take() {
            h.release_now();
        }
    }
}

impl Drop for Dark {
    fn drop(&mut self) {
        self.lights();
        self.let_go();
    }
}

/// The system host starting after one that may have died with 熄屏 on (vdisplay::cleanup just took
/// down the virtual monitor it left): if no real monitor is on, Windows' own layout for them.
pub fn recover() {
    if wait_for(Duration::from_secs(3), |all| all.iter().any(|d| !d.virt)).is_some() {
        return;
    }
    log("displays: no real one is on");
    restore_kept();
}

/// The layout Windows keeps for the monitors that are connected; all of them if it keeps none.
pub fn restore_kept() {
    super::desktop::follow();
    let r = apply(None, SDC_APPLY | SDC_USE_DATABASE_CURRENT)
        .or_else(|_| apply(None, SDC_APPLY | SDC_TOPOLOGY_EXTEND));
    log(match r {
        Ok(()) => "displays: put Windows' layout back".into(),
        Err(e) => format!("displays: {e:#}"),
    });
}
