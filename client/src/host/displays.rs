//! This PC's monitors, as the DXGI outputs Desktop Duplication captures.

use crate::proto::DisplayInfo;
use std::collections::HashMap;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dxgi::*;

#[derive(Clone, Debug)]
pub struct Display {
    /// N of `\\.\DISPLAYN`: stable while the monitor stays plugged in.
    pub id: u32,
    pub name: String,
    /// GDI device name, `\\.\DISPLAYN`.
    pub device: String,
    /// Desktop coordinates in physical pixels.
    pub rect: RECT,
    pub main: bool,
    pub vendor: u32,
    pub adapter: String,
    /// A Virtual Display Driver monitor (vdisplay.rs), ours or another program's: no screen anyone
    /// looks at here.
    pub virt: bool,
    pub target: Target,
    /// The device its adapter is: `ROOT\UULANVDD\0000`, `PCI\VEN_10DE&DEV_...`.
    pub adapter_id: String,
}

/// A monitor in the display config, whichever `\\.\DISPLAYN` it is: the adapter's LUID, the target id.
pub type Target = (i64, u32);

impl Display {
    pub fn width(&self) -> u32 {
        (self.rect.right - self.rect.left).max(0) as u32
    }
    pub fn height(&self) -> u32 {
        (self.rect.bottom - self.rect.top).max(0) as u32
    }
}

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

/// Every attached output of every hardware adapter, sorted by id.
pub fn all() -> Vec<Display> {
    let mut monitors = unsafe { monitors() };
    let mut out = Vec::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        for a in 0.. {
            let Ok(ad) = f.EnumAdapters1(a) else { break };
            let Ok(desc) = ad.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            for o in 0.. {
                let Ok(output) = ad.EnumOutputs(o) else { break };
                let Ok(d) = output.GetDesc() else { continue };
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let device = wide(&d.DeviceName);
                let digits: String = device.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
                let id = digits.chars().rev().collect::<String>().parse().unwrap_or(out.len() as u32 + 1);
                let rect = d.DesktopCoordinates;
                let m = monitors.remove(&device);
                out.push(Display {
                    id,
                    name: match &m {
                        Some(m) if super::vdisplay::is_ours(&m.adapter_id) => "uulan 虚拟显示器".into(),
                        Some(m) if !m.name.is_empty() => m.name.clone(),
                        Some(m) if m.virt => "虚拟显示器".into(),
                        _ => format!("显示器 {id}"),
                    },
                    virt: m.as_ref().is_some_and(|m| m.virt),
                    target: m.as_ref().map(|m| m.target).unwrap_or_default(),
                    adapter_id: m.map(|m| m.adapter_id).unwrap_or_default(),
                    device,
                    rect,
                    main: rect.left == 0 && rect.top == 0,
                    vendor: desc.VendorId,
                    adapter: wide(&desc.Description),
                });
            }
        }
    }
    out.sort_by_key(|d| d.id);
    out
}

pub fn infos(v: &[Display]) -> Vec<DisplayInfo> {
    v.iter()
        .map(|d| DisplayInfo {
            id: d.id,
            width: d.width().min(65535) as u16,
            height: d.height().min(65535) as u16,
            main: d.main,
            name: d.name.clone(),
        })
        .collect()
}

/// The display a viewer asked for, else the main one, else the first.
pub fn choose(v: &[Display], id: u32) -> Option<Display> {
    v.iter().find(|d| d.id == id).or_else(|| v.iter().find(|d| d.main)).or(v.first()).cloned()
}

/// Finds the adapter and output of `device` (`\\.\DISPLAYN`) again (COM objects stay on the thread
/// that uses them).
pub fn open(device: &str) -> Option<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let f = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        for a in 0.. {
            let ad = f.EnumAdapters1(a).ok()?;
            for o in 0.. {
                let Ok(output) = ad.EnumOutputs(o) else { break };
                let Ok(desc) = output.GetDesc() else { continue };
                if wide(&desc.DeviceName) == device {
                    return Some((ad, windows::core::Interface::cast(&output).ok()?));
                }
            }
        }
        None
    }
}

/// What the display config says about the monitor on a `\\.\DISPLAYN`.
struct Monitor {
    /// Its model ("DELL U2723QE").
    name: String,
    target: Target,
    adapter_id: String,
    virt: bool,
}

/// EDID MTT 1337: \\?\DISPLAY#MTT1337#... (the Virtual Display Driver's own).
fn is_virtual_path(device_path: &[u16]) -> bool {
    wide(device_path).to_ascii_uppercase().contains("#MTT1337#")
}

/// `\\?\ROOT#UULANVDD#0000#{5b45201d-...}` -> `ROOT\UULANVDD\0000`.
fn instance_of(interface: &str) -> String {
    let path = interface.strip_prefix(r"\\?\").unwrap_or(interface);
    path.rsplit_once("#{").map_or(path, |p| p.0).replace('#', r"\").to_ascii_uppercase()
}

pub fn target_of(p: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO) -> Target {
    let a = p.targetInfo.adapterId;
    ((a.HighPart as i64) << 32 | a.LowPart as i64, p.targetInfo.id)
}

/// Instance ID of the device that is adapter `luid`.
unsafe fn adapter_of(luid: windows::Win32::Foundation::LUID) -> String {
    use windows::Win32::Devices::Display::*;
    let mut ad = DISPLAYCONFIG_ADAPTER_NAME::default();
    ad.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
    ad.header.size = std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32;
    ad.header.adapterId = luid;
    if DisplayConfigGetDeviceInfo(&mut ad.header) != 0 {
        return String::new();
    }
    instance_of(&wide(&ad.adapterDevicePath))
}

/// Device `adapter_id` has a monitor connected, on the desktop or not.
pub fn connected(adapter_id: &str) -> bool {
    use windows::Win32::Devices::Display::*;
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut np, &mut nm).is_err() {
            return false;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ALL_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return false;
        }
        paths.truncate(np as usize);
        let mut seen: Vec<i64> = Vec::new();
        paths.iter().filter(|p| p.targetInfo.targetAvailable.as_bool()).any(|p| {
            let adapter = target_of(p).0;
            if seen.contains(&adapter) {
                return false;
            }
            seen.push(adapter);
            adapter_of(p.targetInfo.adapterId) == adapter_id
        })
    }
}

/// `\\.\DISPLAYN` -> its monitor.
unsafe fn monitors() -> HashMap<String, Monitor> {
    use windows::Win32::Devices::Display::*;
    let mut map = HashMap::new();
    let (mut np, mut nm) = (0u32, 0u32);
    if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
        return map;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
        return map;
    }
    for p in &paths[..np as usize] {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = p.sourceInfo.adapterId;
        src.header.id = p.sourceInfo.id;
        if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
            continue;
        }
        let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        tgt.header.adapterId = p.targetInfo.adapterId;
        tgt.header.id = p.targetInfo.id;
        if DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
            continue;
        }
        let adapter_id = adapter_of(p.targetInfo.adapterId);
        let virt = super::vdisplay::is_driver_of(&adapter_id) || is_virtual_path(&tgt.monitorDevicePath);
        let m = Monitor { name: wide(&tgt.monitorFriendlyDeviceName), target: target_of(p), adapter_id, virt };
        map.insert(wide(&src.viewGdiDeviceName), m);
    }
    map
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_of_an_adapter_path() {
        let path = r"\\?\Root#UulanVDD#0000#{5b45201d-f2f2-4f3b-85bb-30ff1f953599}";
        assert_eq!(super::instance_of(path), r"ROOT\UULANVDD\0000");
        assert_eq!(super::instance_of(r"\\?\PCI#VEN_10DE&DEV_2684#4&1#{5b45201d}"), r"PCI\VEN_10DE&DEV_2684\4&1");
    }
}
