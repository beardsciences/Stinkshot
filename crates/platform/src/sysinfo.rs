//! System facts for diagnostics reports (`portable::sysinfo` has the types and formatting).
//! Every query is best effort: a fact Windows will not give is left empty, never an error.

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIDevice,
    IDXGIFactory1,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{Interface, PCWSTR};

pub use crate::portable::sysinfo::*;
use crate::util::{from_wide, reg_get_dword_in, reg_get_string_in, wide};

/// Implemented on this OS (the stand-in says false).
pub const SUPPORTED: bool = true;

const NT_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const CPU_KEY: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";

/// Everything a diagnostics report lists about this PC.
pub fn collect() -> SystemInfo {
    SystemInfo {
        os: os(),
        cpu: reg_get_string_in(HKEY_LOCAL_MACHINE, CPU_KEY, "ProcessorNameString")
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        ram_mb: ram_mb(),
        gpus: gpus(),
        displays: displays(),
    }
}

fn os() -> OsInfo {
    let get = |n: &str| reg_get_string_in(HKEY_LOCAL_MACHINE, NT_KEY, n).unwrap_or_default();
    let build = get("CurrentBuild");
    let mut name = get("ProductName");
    // ProductName still says "Windows 10" on Windows 11 (build 22000 and later).
    if build.parse::<u32>().is_ok_and(|b| b >= 22000) {
        name = name.replace("Windows 10", "Windows 11");
    }
    let build = match reg_get_dword_in(HKEY_LOCAL_MACHINE, NT_KEY, "UBR") {
        Some(ubr) if !build.is_empty() => format!("{build}.{ubr}"),
        _ => build,
    };
    OsInfo {
        name,
        display_version: get("DisplayVersion"),
        build,
    }
}

fn ram_mb() -> u64 {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a live local with dwLength set.
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
        m.ullTotalPhys / (1024 * 1024)
    } else {
        0
    }
}

fn gpus() -> Vec<GpuInfo> {
    let mut out = Vec::new();
    // SAFETY: plain DXGI enumeration; interfaces are released by their wrappers.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return out;
        };
        let mut i = 0;
        loop {
            let adapter = match factory.EnumAdapters1(i) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => break,
            };
            i += 1;
            let Ok(d) = adapter.GetDesc1() else {
                continue;
            };
            let driver = adapter
                .CheckInterfaceSupport(&IDXGIDevice::IID)
                .map(|v| {
                    let v = v as u64;
                    format!(
                        "{}.{}.{}.{}",
                        v >> 48,
                        (v >> 32) & 0xFFFF,
                        (v >> 16) & 0xFFFF,
                        v & 0xFFFF
                    )
                })
                .unwrap_or_default();
            out.push(GpuInfo {
                name: from_wide(&d.Description),
                vendor_id: d.VendorId,
                device_id: d.DeviceId,
                driver,
                vram_mb: d.DedicatedVideoMemory as u64 / (1024 * 1024),
                software: d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            });
        }
    }
    out
}

/// What DisplayConfig says about one active display path.
struct Target {
    /// `\\.\DISPLAY1`.
    gdi: String,
    /// Monitor model from its EDID ("LG HDR 4K").
    monitor: String,
    connection: &'static str,
}

/// `DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY` as a short name.
fn connection_name(tech: i32) -> &'static str {
    match tech {
        0 => "VGA",
        4 => "DVI",
        5 => "HDMI",
        6 | 11 | 13 => "internal",
        10 => "DisplayPort",
        15 => "Miracast",
        16 => "USB or indirect (wired)",
        17 => "indirect (virtual)",
        18 => "DisplayPort over USB-C",
        i32::MIN => "internal",
        _ => "other",
    }
}

/// Active display paths with their monitor model and connection (EnumDisplayDevices gets the
/// model wrong when several monitors are attached).
fn targets() -> Vec<Target> {
    // SAFETY: buffers are sized by GetDisplayConfigBufferSizes; every info packet carries its
    // own correct size in the header.
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
        let mut ok = false;
        // The topology can change between the two calls; retry a few times.
        for _ in 0..3 {
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS
            {
                return Vec::new();
            }
            paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                None,
            ) == ERROR_SUCCESS
            {
                ok = true;
                break;
            }
        }
        if !ok {
            return Vec::new();
        }
        paths.truncate(np as usize);
        let mut out = Vec::new();
        for p in &paths {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            let monitor = if DisplayConfigGetDeviceInfo(&mut tgt.header) == 0 {
                from_wide(&tgt.monitorFriendlyDeviceName)
            } else {
                String::new()
            };
            out.push(Target {
                gdi: from_wide(&src.viewGdiDeviceName),
                monitor,
                connection: connection_name(p.targetInfo.outputTechnology.0),
            });
        }
        out
    }
}

fn display_device(parent: Option<&str>, index: u32) -> Option<DISPLAY_DEVICEW> {
    let mut dd = DISPLAY_DEVICEW {
        cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    let name = parent.map(wide);
    let p = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    // SAFETY: `dd` is a live local with cb set; `p` is null or a NUL-terminated string.
    unsafe { EnumDisplayDevicesW(p, index, &mut dd, 0) }
        .as_bool()
        .then_some(dd)
}

/// The adapter name for a GDI device (`\\.\DISPLAY1`).
fn adapter_of(device: &str) -> String {
    (0..64)
        .map_while(|i| display_device(None, i))
        .find(|d| from_wide(&d.DeviceName).eq_ignore_ascii_case(device))
        .map(|d| from_wide(&d.DeviceString))
        .unwrap_or_default()
}

fn displays() -> Vec<DisplayInfo> {
    let targets = targets();
    crate::monitors::list()
        .into_iter()
        .map(|m| {
            let color = crate::hdr::display_for_device(&m.name);
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let w = wide(&m.name);
            // SAFETY: `dm` is a live local with dmSize set; `w` is NUL-terminated.
            let have =
                unsafe { EnumDisplaySettingsW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
                    .as_bool();
            let (refresh_hz, rotation) = if have {
                // SAFETY: display settings fill the display (not printer) union arm.
                let orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
                (dm.dmDisplayFrequency, orient * 90)
            } else {
                (0, 0)
            };
            let target = targets.iter().find(|t| t.gdi.eq_ignore_ascii_case(&m.name));
            DisplayInfo {
                monitor: target.map(|t| t.monitor.clone()).unwrap_or_default(),
                connection: target.map(|t| t.connection.to_string()).unwrap_or_default(),
                adapter: adapter_of(&m.name),
                device: m.name,
                rect: m.rect,
                scale: m.scale,
                refresh_hz,
                rotation,
                primary: m.primary,
                hdr: color.advanced_color,
                sdr_white_nits: color.sdr_white_nits,
            }
        })
        .collect()
}

/// The user's Desktop folder (follows OneDrive and folder redirection).
pub fn desktop_dir() -> Option<std::path::PathBuf> {
    // SAFETY: the returned buffer is freed with CoTaskMemFree, as the API requires.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(std::path::PathBuf::from)
    }
}
