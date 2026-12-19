//! A virtual monitor for a PC with none: its monitor went into deep standby and dropped off, or is
//! unplugged, and there is nothing to capture. (The Mac host's twin: VirtualScreen.swift.)
//!
//! Windows can't make one by itself. This drives the Virtual Display Driver
//! (github.com/VirtualDrivers/Virtual-Display-Driver, MIT, an IddCx driver signed by SignPath
//! Foundation), which the setup program puts in uulan's folder (vdd) and --install-service
//! installs on a device of our own, ROOT\UULANVDD\NNNN, left disabled. When a session finds no
//! monitor, the driver's settings get the viewer's screen as the first (preferred) mode and the
//! device is enabled: its monitor shows up like a plugged-in one. 15 s after the last session
//! using it, the device is disabled again. The driver reads its settings when the device starts,
//! so a different size is a disable and enable.
//!
//! Enabling a device takes administrator rights: the system service's host has them, the app's
//! own host goes without.

use super::displays;
use super::log;
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, HWND};
use windows::Win32::System::Registry::*;

/// The driver's hardware ID (its INF).
const HWID: &str = r"Root\MttVDD";
/// Our device: ROOT\UULANVDD\NNNN.
const DEVICE: &str = "UULANVDD";
const REG_KEY: &str = r"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
/// Where the setup program puts the driver package (MttVDD.inf / .dll / .cat).
const FILES: [&str; 3] = ["MttVDD.inf", "MttVDD.dll", "MttVDD.cat"];
/// How long the monitor stays after the last session (a reconnect keeps it, and the windows on it).
const LINGER: Duration = Duration::from_secs(15);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// vdd next to the installed exe: the driver package, and its settings (the driver's host reads them
/// as LOCAL SERVICE, so not in the SYSTEM-only %ProgramData%\uulan).
pub fn dir() -> PathBuf {
    super::service::installed_exe().parent().unwrap().join("vdd")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Spec {
    /// The viewer's screen in pixels, whatever stream size it asked for; without one (older
    /// viewers), the requested stream size, else 1920x1080. Supports 60 / 120 / 144 Hz. Its scale is
    /// not used: Windows picks that itself (`edid`).
    pub fn new(screen: Option<(u16, u16, u16)>, req: (u32, u32), fps: u32) -> Spec {
        let (mut w, mut h) = match screen {
            Some((w, h, _)) if w > 0 && h > 0 => (w as u32, h as u32),
            _ if req.0 >= 640 && req.1 >= 480 => req,
            _ => (1920, 1080),
        };
        let fit = (7680.0 / w as f64).min(4320.0 / h as f64).min(1.0);
        w = ((w as f64 * fit) as u32).max(640) & !1;
        h = ((h as f64 * fit) as u32).max(480) & !1;
        let hz = if fps > 120 { 144 } else if fps > 60 { 120 } else { 60 };
        Spec { width: w, height: h, hz }
    }
}

/// The driver's own EDID ("VDD by MTT", EDID MTT 1337), the rest of its 256 bytes zeros.
#[rustfmt::skip]
const EDID: [u8; 160] = [
    0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x36, 0x94, 0x37, 0x13, 0xe7, 0x1e, 0xe7, 0x1e,
    0x1c, 0x22, 0x01, 0x03, 0x80, 0x32, 0x1f, 0x78, 0x07, 0xee, 0x95, 0xa3, 0x54, 0x4c, 0x99, 0x26,
    0x0f, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c,
    0x45, 0x00, 0x63, 0xc8, 0x10, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0xfd, 0x00, 0x17, 0xf0, 0x0f,
    0xff, 0x37, 0x00, 0x0a, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xfc,
    0x00, 0x56, 0x44, 0x44, 0x20, 0x62, 0x79, 0x20, 0x4d, 0x54, 0x54, 0x0a, 0x20, 0x20, 0x01, 0xc2,
    0x02, 0x03, 0x20, 0x40, 0xe6, 0x06, 0x0d, 0x01, 0xa2, 0xa2, 0x10, 0xe3, 0x05, 0xd8, 0x00, 0x67,
    0xd8, 0x5d, 0xc4, 0x01, 0x6e, 0x80, 0x00, 0x68, 0x03, 0x0c, 0x00, 0x00, 0x00, 0x30, 0x00, 0x0b,
];

/// What the monitor says about itself: the driver's EDID, but as big as an ordinary desktop monitor
/// (27" at 16:9; wider ones as high). Windows picks the display scaling by that, 150 % for 4K and
/// 100 % for 1440 lines, and keeps what the user changes it to. The driver's own says 355 x 200 mm,
/// a 16" laptop: 250 % for 4K.
fn edid(s: Spec) -> [u8; 256] {
    let (w, h) = ((336 * s.width / s.height).min(4095), 336u32);
    let mut e = [0; 256];
    e[..EDID.len()].copy_from_slice(&EDID);
    // In cm, then in mm in the detailed timing.
    (e[21], e[22]) = ((w / 10).min(255) as u8, (h / 10) as u8);
    (e[66], e[67], e[68]) = (w as u8, h as u8, ((w >> 8) << 4 | h >> 8) as u8);
    for block in e.chunks_mut(128) {
        block[127] = block[..127].iter().fold(0u8, |sum, b| sum.wrapping_sub(*b));
    }
    e
}

/// vdd_settings.xml with `s` as the only size: first at `s.hz` (the preferred mode Windows picks
/// for a new monitor), then 120 Hz (if higher) and 60 Hz as fallbacks.
fn settings_xml(s: Spec) -> String {
    let mut rates = vec![s.hz];
    for r in [120u32, 60] {
        if !rates.contains(&r) {
            rates.push(r);
        }
    }
    let mut modes = String::new();
    for hz in rates {
        modes += &format!(
            "    <resolution><width>{}</width><height>{}</height><refresh_rate>{}</refresh_rate></resolution>\n",
            s.width, s.height, hz
        );
    }
    format!(
        "<?xml version='1.0' encoding='utf-8'?>
<!-- Written by uulan for its virtual monitor (client/src/host/vdisplay.rs): each session rewrites it. -->
<vdd_settings>
  <monitors><count>1</count></monitors>
  <gpu><friendlyname>default</friendlyname></gpu>
  <resolutions>
{modes}  </resolutions>
  <logging><SendLogsThroughPipe>false</SendLogsThroughPipe><logging>false</logging><debuglogging>false</debuglogging></logging>
  <colour><SDR10bit>false</SDR10bit><HDRPlus>false</HDRPlus><ColourFormat>RGB</ColourFormat></colour>
  <cursor><HardwareCursor>true</HardwareCursor><CursorMaxX>128</CursorMaxX><CursorMaxY>128</CursorMaxY><AlphaCursorSupport>true</AlphaCursorSupport><XorCursorSupportLevel>2</XorCursorSupportLevel></cursor>
  <edid><CustomEdid>true</CustomEdid><CustomDisplayId>false</CustomDisplayId><PreventSpoof>false</PreventSpoof><EdidCeaOverride>false</EdidCeaOverride></edid>
  <iddcx><D3D12SwapChain>true</D3D12SwapChain><VirtualI2c>false</VirtualI2c><StaticDesktopReencodeFrameCount>0</StaticDesktopReencodeFrameCount></iddcx>
</vdd_settings>
"
    )
}

fn write_settings(s: Spec) -> Result<()> {
    for (name, data) in [("user_edid.bin", &edid(s)[..]), ("vdd_settings.xml", settings_xml(s).as_bytes())] {
        let path = dir().join(name);
        let tmp = dir().join(format!("{name}.tmp"));
        std::fs::write(&tmp, data).with_context(|| format!("写入 {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("写入 {}", path.display()))?;
    }
    Ok(())
}

// ---- devices ------------------------------------------------------------------------

/// A device information set (destroyed on drop).
struct DevSet(HDEVINFO);

impl Drop for DevSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

struct Found {
    ours: Option<SP_DEVINFO_DATA>,
    /// Another program's device with this driver (we'd share its settings: leave it alone).
    foreign: bool,
}

unsafe fn instance_id(set: &DevSet, d: &SP_DEVINFO_DATA) -> String {
    let mut buf = [0u16; 512];
    let mut n = 0u32;
    if SetupDiGetDeviceInstanceIdW(set.0, d, Some(&mut buf), Some(&mut n)).is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
}

unsafe fn hardware_ids(set: &DevSet, d: &SP_DEVINFO_DATA) -> Vec<String> {
    let mut buf = [0u8; 1024];
    if SetupDiGetDeviceRegistryPropertyW(set.0, d, SPDRP_HARDWAREID, None, Some(&mut buf), None).is_err() {
        return Vec::new();
    }
    let w: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    w.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// The display-class devices with the driver's hardware ID, present or not.
unsafe fn find() -> Result<(DevSet, Found)> {
    let set = DevSet(SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), HWND::default(), SETUP_DI_GET_CLASS_DEVS_FLAGS(0))?);
    let mut found = Found { ours: None, foreign: false };
    for i in 0.. {
        let mut d = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        if let Err(e) = SetupDiEnumDeviceInfo(set.0, i, &mut d) {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            continue;
        }
        if !hardware_ids(&set, &d).iter().any(|h| h.eq_ignore_ascii_case(HWID)) {
            continue;
        }
        let id = instance_id(&set, &d).to_ascii_uppercase();
        if id.starts_with(&format!(r"ROOT\{DEVICE}\")) {
            found.ours = Some(d);
        } else {
            found.foreign = true;
        }
    }
    Ok((set, found))
}

unsafe fn set_state(set: &DevSet, d: &SP_DEVINFO_DATA, enable: bool) -> Result<()> {
    let p = SP_PROPCHANGE_PARAMS {
        ClassInstallHeader: SP_CLASSINSTALL_HEADER {
            cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
            InstallFunction: DIF_PROPERTYCHANGE,
        },
        StateChange: if enable { DICS_ENABLE } else { DICS_DISABLE },
        Scope: DICS_FLAG_GLOBAL,
        HwProfile: 0,
    };
    SetupDiSetClassInstallParamsW(set.0, Some(d), Some(&p.ClassInstallHeader), std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32)?;
    SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set.0, Some(d))
        .with_context(|| if enable { "启用虚拟显示器" } else { "停用虚拟显示器" })?;
    Ok(())
}

/// Started, i.e. not disabled (and driver installed).
unsafe fn enabled(d: &SP_DEVINFO_DATA) -> bool {
    let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
    CM_Get_DevNode_Status(&mut status, &mut problem, d.DevInst, 0) == CR_SUCCESS && status.0 & DN_STARTED.0 != 0
}

// ---- install ------------------------------------------------------------------------

fn read_vddpath() -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(wide(REG_KEY).as_ptr()), 0, KEY_READ, &mut key).ok().ok()?;
        let mut buf = [0u16; 520];
        let mut len = (buf.len() * 2) as u32;
        let r = RegQueryValueExW(key, PCWSTR(wide("VDDPATH").as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len));
        let _ = RegCloseKey(key);
        r.ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
    }
}

fn same_dir(a: &str, b: &Path) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.display().to_string().trim_end_matches('\\'))
}

fn set_vddpath(path: Option<&Path>) -> Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(wide(REG_KEY).as_ptr()), 0, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, None, &mut key, None)
            .ok()?;
        let name = wide("VDDPATH");
        let r = match path {
            Some(p) => {
                let v = wide(&p.display().to_string());
                RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2)))
            }
            None => RegDeleteValueW(key, PCWSTR(name.as_ptr())),
        };
        let _ = RegCloseKey(key);
        r.ok()?;
        Ok(())
    }
}

/// HKLM\Software\uulan: the driver package's name in the driver store (oemNN.inf), for uninstall.
const VDD_INF: &str = "VddInf";
/// There too: why the driver could not be installed, for 本机 and the viewer.
const VDD_ERROR: &str = "VddError";

fn remember(name: &str, text: Option<&str>) {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_LOCAL_MACHINE, windows::core::w!(r"Software\uulan"), 0, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, None, &mut key, None).is_err() {
            return;
        }
        let name = wide(name);
        let name = PCWSTR(name.as_ptr());
        let _ = match text {
            Some(t) => {
                let v = wide(t);
                RegSetValueExW(key, name, 0, REG_SZ, Some(std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2)))
            }
            None => RegDeleteValueW(key, name),
        };
        let _ = RegCloseKey(key);
    }
}

fn remembered(name: &str) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, windows::core::w!(r"Software\uulan"), 0, KEY_READ, &mut key).ok().ok()?;
        let mut buf = [0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let name = wide(name);
        let r = RegQueryValueExW(key, PCWSTR(name.as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len));
        let _ = RegCloseKey(key);
        r.ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])).filter(|s| !s.is_empty())
    }
}

/// How `install` went.
pub fn remember_install(r: &Result<()>) {
    let why = r.as_ref().err().map(|e| format!("{e:#}").chars().take(300).collect::<String>());
    remember(VDD_ERROR, why.as_deref());
}

/// Why there is no device to show a monitor with.
fn missing(found: &Found) -> Option<String> {
    if found.foreign {
        return Some("电脑上已经有别的程序装的 Virtual Display Driver，uulan 不去动它；要用的话先卸载那一个，再重新安装".into());
    }
    if found.ours.is_some() {
        return None;
    }
    Some(match remembered(VDD_ERROR) {
        _ if super::service::state().is_none() => "没有装 uulan 系统服务，虚拟显示器驱动随它一起装".into(),
        Some(e) => format!("虚拟显示器驱动没有装上：{e}"),
        None => "虚拟显示器驱动没有装上".into(),
    })
}

/// Device Manager's code for what is wrong with our device, if anything (disabled is how it should be).
unsafe fn problem_code(d: &SP_DEVINFO_DATA) -> Option<u32> {
    let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
    let known = CM_Get_DevNode_Status(&mut status, &mut problem, d.DevInst, 0) == CR_SUCCESS;
    (known && status.0 & DN_HAS_PROBLEM.0 != 0 && problem != CM_PROB_DISABLED).then_some(problem.0)
}

/// Why 熄屏, 超级屏 and sessions without a monitor won't work on this PC, as far as can be told
/// without trying (also without administrator rights).
pub fn problem() -> Option<String> {
    unsafe {
        let (_set, found) = find().ok()?;
        missing(&found).or_else(|| {
            let code = problem_code(found.ours.as_ref()?)?;
            Some(format!("虚拟显示器驱动有问题（设备管理器里的代码 {code}）"))
        })
    }
}

/// --install-service, as administrator: the driver package from `src` (next to the exe being
/// installed) into vdd next to the installed exe, into the driver store (where Windows asks whether
/// to trust its publisher, unless it already does), and onto our device, which is then disabled
/// until a session needs it. `previous`: the vdd folder of the copy the service ran so far (uulan
/// moved): the driver's settings may point there, and that is ours too.
pub fn install(src: &Path, previous: Option<&Path>) -> Result<()> {
    let dst = dir();
    if !FILES.iter().all(|f| src.join(f).exists() || dst.join(f).exists()) {
        bail!("安装包里没有虚拟显示器驱动（{}）", src.display());
    }
    std::fs::create_dir_all(&dst)?;
    if src.canonicalize().ok() != dst.canonicalize().ok() {
        for f in FILES {
            if src.join(f).exists() {
                std::fs::copy(src.join(f), dst.join(f)).with_context(|| format!("复制 {f}"))?;
            }
        }
    }
    unsafe {
        let (_set, found) = find()?;
        if found.foreign {
            bail!("这台电脑已经装了别的程序的 Virtual Display Driver，uulan 不去动它");
        }
    }
    if let Some(p) = read_vddpath().filter(|p| !same_dir(p, &dst) && !previous.is_some_and(|o| same_dir(p, o))) {
        bail!("Virtual Display Driver 的设置目录已经指向 {p}（别的程序装的），uulan 不去动它");
    }
    set_vddpath(Some(&dst))?;
    write_settings(Spec { width: 1920, height: 1080, hz: 60 })?;
    let inf = dst.join("MttVDD.inf");
    let inf_w = wide(&inf.display().to_string());
    unsafe {
        // Into the driver store (the publisher prompt, if any, is here).
        let mut oem = [0u16; 260];
        let mut comp = PWSTR::null();
        SetupCopyOEMInfW(PCWSTR(inf_w.as_ptr()), PCWSTR::null(), SPOST_PATH, SP_COPY_STYLE(0), Some(&mut oem), None, Some(&mut comp))
            .context("把虚拟显示器驱动放进驱动库（没有信任它的发布者？）")?;
        if !comp.is_null() {
            remember(VDD_INF, Some(&comp.to_string().unwrap_or_default()));
        }
        let (set, found) = find()?;
        let created = found.ours.is_none();
        if created {
            let list = DevSet(SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), HWND::default())?);
            let mut d = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            SetupDiCreateDeviceInfoW(
                list.0,
                PCWSTR(wide(DEVICE).as_ptr()),
                &GUID_DEVCLASS_DISPLAY,
                PCWSTR(wide("uulan 虚拟显示器").as_ptr()),
                HWND::default(),
                DICD_GENERATE_ID,
                Some(&mut d),
            )?;
            let ids: Vec<u8> = wide(HWID).into_iter().chain(Some(0)).flat_map(|c| c.to_le_bytes()).collect();
            SetupDiSetDeviceRegistryPropertyW(list.0, &mut d, SPDRP_HARDWAREID, Some(&ids))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, Some(&d)).context("创建虚拟显示器设备")?;
        }
        drop(set);
        let mut reboot = windows::Win32::Foundation::BOOL(0);
        if let Err(e) = UpdateDriverForPlugAndPlayDevicesW(HWND::default(), PCWSTR(wide(HWID).as_ptr()), PCWSTR(inf_w.as_ptr()), UPDATEDRIVERFORPLUGANDPLAYDEVICES_FLAGS(0), Some(&mut reboot)) {
            // ERROR_NO_MORE_ITEMS: the device already has this driver.
            if e.code() != ERROR_NO_MORE_ITEMS.to_hresult() {
                if created {
                    let _ = remove_device();
                }
                return Err(anyhow!(e).context("给虚拟显示器设备装驱动"));
            }
        }
        // Not until a session needs it.
        let (set, found) = find()?;
        let d = found.ours.ok_or_else(|| anyhow!("虚拟显示器设备没有建好"))?;
        set_state(&set, &d, false)?;
    }
    Ok(())
}

unsafe fn remove_device() -> Result<()> {
    let (set, found) = find()?;
    let Some(d) = found.ours else { return Ok(()) };
    let p = SP_REMOVEDEVICE_PARAMS {
        ClassInstallHeader: SP_CLASSINSTALL_HEADER {
            cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
            InstallFunction: DIF_REMOVE,
        },
        Scope: DI_REMOVEDEVICE_GLOBAL,
        HwProfile: 0,
    };
    SetupDiSetClassInstallParamsW(set.0, Some(&d), Some(&p.ClassInstallHeader), std::mem::size_of::<SP_REMOVEDEVICE_PARAMS>() as u32)?;
    SetupDiCallClassInstaller(DIF_REMOVE, set.0, Some(&d))?;
    Ok(())
}

/// --uninstall-service: our device, the driver package (unless another device uses it) and the
/// settings path.
pub fn uninstall(previous: Option<&Path>) {
    unsafe {
        if let Err(e) = remove_device() {
            crate::setup::log_line(true, &format!("虚拟显示器设备没有删掉：{e:#}"));
        }
        let foreign = find().map(|(_, f)| f.foreign).unwrap_or(true);
        if !foreign {
            if let Some(inf) = remembered(VDD_INF) {
                let _ = SetupUninstallOEMInfW(PCWSTR(wide(&inf).as_ptr()), 0, None);
            }
        }
    }
    remember(VDD_INF, None);
    remember(VDD_ERROR, None);
    if read_vddpath().is_some_and(|p| same_dir(&p, &dir()) || previous.is_some_and(|o| same_dir(&p, o))) {
        let _ = set_vddpath(None);
    }
}

// ---- sessions -----------------------------------------------------------------------

/// UULAN_VIRTUAL_DISPLAY=always: sessions stream the virtual monitor even with real ones
/// around (it extends the desktop). For testing it, and the multi-monitor work it's meant for.
pub fn forced() -> bool {
    std::env::var("UULAN_VIRTUAL_DISPLAY").is_ok_and(|v| v == "always")
}

struct State {
    users: usize,
    /// What the enabled device shows (None: disabled, as far as we know).
    shown: Option<Spec>,
    /// Bumped by every acquire and release: a pending disable only runs if it's still current.
    gen: u64,
}

static STATE: Mutex<State> = Mutex::new(State { users: 0, shown: None, gen: 0 });

/// Held by a session streaming the virtual monitor; dropping it lets the monitor go (after
/// LINGER, unless another session takes it).
pub struct Hold(());

impl Drop for Hold {
    fn drop(&mut self) {
        let mut st = STATE.lock().unwrap();
        st.users = st.users.saturating_sub(1);
        if st.users > 0 {
            return;
        }
        st.gen += 1;
        let gen = st.gen;
        drop(st);
        let _ = std::thread::Builder::new().name("vdisplay-linger".into()).spawn(move || {
            std::thread::sleep(LINGER);
            let mut st = STATE.lock().unwrap();
            if st.gen != gen || st.users > 0 {
                return;
            }
            st.shown = None;
            match unsafe { disable() } {
                Ok(()) => log("virtual monitor removed (no session)"),
                Err(e) => log(format!("virtual monitor: {e:#}")),
            }
        });
    }
}

impl Hold {
    /// Lets the monitor go right away instead of after LINGER (熄屏 ending: the real monitors are
    /// back, and the pointer shouldn't wander off onto a screen nobody sees).
    pub fn release_now(self) {
        std::mem::forget(self);
        let mut st = STATE.lock().unwrap();
        st.users = st.users.saturating_sub(1);
        if st.users > 0 {
            return;
        }
        st.gen += 1;
        st.shown = None;
        match unsafe { disable() } {
            Ok(()) => log("virtual monitor removed"),
            Err(e) => log(format!("virtual monitor: {e:#}")),
        }
    }
}

unsafe fn disable() -> Result<()> {
    let (set, found) = find()?;
    match found.ours {
        Some(d) if enabled(&d) => set_state(&set, &d, false),
        _ => Ok(()),
    }
}

/// --setup-stop: disables our virtual monitor if a running/crashed host left it enabled so the
/// installer can safely replace MttVDD.dll, and restores real monitors if none are on.
pub fn disable_for_setup() {
    if let Ok((set, found)) = unsafe { find() } {
        if let Some(d) = found.ours.filter(|d| unsafe { enabled(d) }) {
            if unsafe { set_state(&set, &d, false) }.is_ok() {
                super::display_off::recover();
            }
        }
    }
}

/// The system host starting: no session holds the monitor (a host before it may have left it on).
pub fn cleanup() {
    let mut st = STATE.lock().unwrap();
    st.gen += 1;
    st.shown = None;
    if let Ok((set, found)) = unsafe { find() } {
        if let Some(d) = found.ours.filter(|d| unsafe { enabled(d) }) {
            match unsafe { set_state(&set, &d, false) } {
                Ok(()) => {
                    log("virtual monitor: left on by an earlier host, removed");
                    // That host may have died with 熄屏 on (the real monitors' outputs off).
                    super::display_off::recover();
                }
                Err(e) => log(format!("virtual monitor: {e:#}")),
            }
        }
    }
}

/// For a session starting with no monitor: the virtual one shown at `spec` (or as it is, while
/// another session uses it), once Windows lists it. Held until the Hold is dropped.
pub fn acquire(spec: Spec) -> Result<Hold> {
    let mut st = STATE.lock().unwrap();
    st.gen += 1;
    unsafe {
        let (set, found) = find()?;
        if let Some(why) = missing(&found) {
            let fix = !found.foreign && super::service::state().is_some();
            bail!("{why}{}", if fix { "；在那台电脑的 uulan「本机」页点「重新安装」" } else { "" });
        }
        let d = found.ours.ok_or_else(|| anyhow!("虚拟显示器驱动没有装上"))?;
        let on = enabled(&d);
        if on && (st.users > 0 || st.shown == Some(spec)) {
            st.users += 1;
            return Ok(Hold(()));
        }
        write_settings(spec)?;
        if on {
            set_state(&set, &d, false)?;
        }
        set_state(&set, &d, true)?;
    }
    st.users += 1;
    st.shown = Some(spec);
    let hold = Hold(());
    drop(st);
    // Windows lists the monitor a moment after the driver starts.
    let end = Instant::now() + Duration::from_secs(10);
    let m = loop {
        if let Some(m) = displays::all().into_iter().find(|m| m.virt) {
            break m;
        }
        if Instant::now() >= end {
            let code = unsafe { find().ok().and_then(|(_set, f)| problem_code(f.ours.as_ref()?)) };
            hold.release_now();
            bail!("虚拟显示器 10 秒内没有出现{}", code.map_or(String::new(), |c| format!("，设备管理器里的代码 {c}")));
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    // Windows starts it at the EDID's preferred 1920x1080@60, not at the driver's first mode.
    // Check refresh rate as well as resolution (a 1080p viewer asking for 120/144 Hz needs set_mode too).
    let mut note = String::new();
    let cur = current_mode(&m.device).unwrap_or((m.width(), m.height(), 0));
    if cur != (spec.width, spec.height, spec.hz) {
        note = match set_mode(&m.device, spec) {
            Ok(hz) => {
                // Until DXGI has the new size.
                let end = Instant::now() + Duration::from_secs(3);
                while Instant::now() < end
                    && !displays::all().iter().any(|d| d.virt && (d.width(), d.height()) == (spec.width, spec.height))
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                format!(", set to {}x{} @{hz}Hz", spec.width, spec.height)
            }
            Err(e) => format!(", stays {}x{} @{}Hz: {e:#}", cur.0, cur.1, cur.2),
        };
    }
    log(format!("virtual monitor {} on (wanted {}x{} @{}Hz){note}", m.device, spec.width, spec.height, spec.hz));
    Ok(hold)
}

fn current_mode(device: &str) -> Option<(u32, u32, u32)> {
    use windows::Win32::Graphics::Gdi::*;
    let name = wide(device);
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() }
        .then_some((dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency))
}

/// Switches monitor `device` (\\.\DISPLAYn) to `s`, trying s.hz then 120 Hz then 60 Hz. Returns the rate.
fn set_mode(device: &str, s: Spec) -> Result<u32> {
    use windows::Win32::Graphics::Gdi::*;
    super::desktop::follow();
    let name = wide(device);
    let mut rates = vec![s.hz];
    for r in [120u32, 60] {
        if !rates.contains(&r) {
            rates.push(r);
        }
    }
    let mut last = DISP_CHANGE_SUCCESSFUL;
    for hz in rates {
        let dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY,
            dmPelsWidth: s.width,
            dmPelsHeight: s.height,
            dmDisplayFrequency: hz,
            ..Default::default()
        };
        last = unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&dm), HWND::default(), CDS_UPDATEREGISTRY | CDS_GLOBAL, None) };
        if last == DISP_CHANGE_SUCCESSFUL {
            return Ok(hz);
        }
    }
    bail!("ChangeDisplaySettingsEx {}", last.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_matches_screen_req_and_refresh() {
        // The viewer's screen, also when it asked for a smaller stream.
        for req in [(0, 0), (2560, 1440)] {
            let s = Spec::new(Some((3840, 2160, 200)), req, 144);
            assert_eq!(s, Spec { width: 3840, height: 2160, hz: 144 });
        }
        // A Mac whose 4K screen "looks like 2304 x 1296".
        let s = Spec::new(Some((4608, 2592, 200)), (3840, 2160), 60);
        assert_eq!(s, Spec { width: 4608, height: 2592, hz: 60 });
        // An older viewer doesn't say.
        let s = Spec::new(None, (2560, 1440), 120);
        assert_eq!(s, Spec { width: 2560, height: 1440, hz: 120 });
        // 1080p viewer asking for 60 fps.
        let s = Spec::new(Some((1920, 1080, 100)), (2560, 1440), 60);
        assert_eq!(s, Spec { width: 1920, height: 1080, hz: 60 });
    }

    #[test]
    fn the_edid_is_a_desktop_monitors() {
        let mm = |e: &[u8; 256]| (e[66] as u32 | (e[68] as u32 >> 4) << 8, e[67] as u32 | (e[68] as u32 & 15) << 8);
        for (w, h, want) in [(3840, 2160, (597, 336)), (2560, 1440, (597, 336)), (5120, 1440, (1194, 336)), (1178, 2556, (154, 336))] {
            let e = edid(Spec { width: w, height: h, hz: 60 });
            assert_eq!(mm(&e), want, "{w}x{h}");
            assert_eq!((e[21] as u32, e[22] as u32), (want.0 / 10, 33));
            // Still the monitor displays::virtual_target knows (MTT 1337), and valid.
            assert_eq!(e[..12], EDID[..12]);
            assert!(e.chunks(128).all(|b| b.iter().fold(0u8, |s, x| s.wrapping_add(*x)) == 0));
        }
    }
}
