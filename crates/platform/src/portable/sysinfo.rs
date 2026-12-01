//! System facts for a diagnostics report: OS, CPU, memory, GPUs and displays. Plain data and
//! the text formatting live here (tested everywhere); the queries are per OS.
//!
//! Privacy: nothing here names the user, the PC or a window. Monitor names are the model
//! strings Windows reports ("DELL U2720Q", "Generic PnP Monitor").

use stinkshot_core::geom::PxRect;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OsInfo {
    /// "Windows 11 Home".
    pub name: String,
    /// "24H2".
    pub display_version: String,
    /// "26100.2605".
    pub build: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    /// "32.0.16.2101", or empty when the driver did not say.
    pub driver: String,
    pub vram_mb: u64,
    /// WARP / Basic Render Driver.
    pub software: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayInfo {
    /// `\\.\DISPLAY1`.
    pub device: String,
    /// Monitor model, if Windows knows it.
    pub monitor: String,
    /// The adapter driving it, as Windows names it ("AMD Radeon RX 7800 XT",
    /// "DisplayLink USB Device").
    pub adapter: String,
    /// How it is connected: "HDMI", "DisplayPort", "internal", "USB or indirect (wired)".
    pub connection: String,
    pub rect: PxRect,
    pub scale: f32,
    pub refresh_hz: u32,
    /// 0, 90, 180 or 270.
    pub rotation: u32,
    pub primary: bool,
    pub hdr: bool,
    pub sdr_white_nits: f32,
}

impl DisplayInfo {
    /// Driven by a USB graphics adapter (DisplayLink and similar). Those displays get their
    /// picture by capturing the screen, so windows kept out of captures show black there.
    pub fn usb_display(&self) -> bool {
        let a = self.adapter.to_ascii_lowercase();
        a.contains("displaylink") || a.contains("usb") || self.connection.contains("indirect")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    pub os: OsInfo,
    pub cpu: String,
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub displays: Vec<DisplayInfo>,
}

fn vendor(id: u32) -> &'static str {
    match id {
        0x1002 | 0x1022 => "AMD",
        0x10DE => "NVIDIA",
        0x8086 => "Intel",
        0x1414 => "Microsoft",
        0x17CB | 0x5143 => "Qualcomm",
        _ => "other",
    }
}

impl SystemInfo {
    /// The report section, one fact per line.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let os = &self.os;
        s.push_str(&format!(
            "OS: {} {} (build {})\n",
            or_unknown(&os.name),
            os.display_version,
            or_unknown(&os.build)
        ));
        s.push_str(&format!("CPU: {}\n", or_unknown(&self.cpu)));
        s.push_str(&format!("Memory: {} MB\n", self.ram_mb));
        s.push_str(&format!("GPUs: {}\n", self.gpus.len()));
        for (i, g) in self.gpus.iter().enumerate() {
            s.push_str(&format!(
                "  [{i}] {} ({} {:04X}:{:04X}), driver {}, {} MB{}\n",
                or_unknown(&g.name),
                vendor(g.vendor_id),
                g.vendor_id,
                g.device_id,
                or_unknown(&g.driver),
                g.vram_mb,
                if g.software { ", software" } else { "" }
            ));
        }
        s.push_str(&format!("Displays: {}\n", self.displays.len()));
        for d in &self.displays {
            let r = d.rect;
            s.push_str(&format!(
                "  {}{}: {}x{} at ({}, {}), {}% scale, {} Hz{}, {}{}\n",
                d.device,
                if d.primary { " (primary)" } else { "" },
                r.w,
                r.h,
                r.x,
                r.y,
                (d.scale * 100.0).round() as i32,
                d.refresh_hz,
                if d.rotation != 0 {
                    format!(", rotated {}", d.rotation)
                } else {
                    String::new()
                },
                if d.hdr {
                    format!("HDR (SDR white {} nits)", d.sdr_white_nits.round() as i32)
                } else {
                    "SDR".to_string()
                },
                if d.usb_display() { ", USB display" } else { "" }
            ));
            s.push_str(&format!(
                "      monitor {}, {}, adapter {}\n",
                or_unknown(&d.monitor),
                or_unknown(&d.connection),
                or_unknown(&d.adapter)
            ));
        }
        s
    }
}

fn or_unknown(s: &str) -> &str {
    if s.trim().is_empty() { "unknown" } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_lists_gpus_and_displays() {
        let info = SystemInfo {
            os: OsInfo {
                name: "Windows 11 Home".into(),
                display_version: "24H2".into(),
                build: "26100.2605".into(),
            },
            cpu: "AMD Ryzen 5 5600X".into(),
            ram_mb: 32768,
            gpus: vec![GpuInfo {
                name: "AMD Radeon RX 6700 XT".into(),
                vendor_id: 0x1002,
                device_id: 0x73DF,
                driver: "32.0.12011.1036".into(),
                vram_mb: 12272,
                software: false,
            }],
            displays: vec![
                DisplayInfo {
                    device: "\\\\.\\DISPLAY1".into(),
                    monitor: "DELL U2720Q".into(),
                    adapter: "AMD Radeon RX 6700 XT".into(),
                    connection: "DisplayPort".into(),
                    rect: PxRect::new(0, 0, 3840, 2160),
                    scale: 1.5,
                    refresh_hz: 60,
                    rotation: 0,
                    primary: true,
                    hdr: true,
                    sdr_white_nits: 240.0,
                },
                DisplayInfo {
                    device: "\\\\.\\DISPLAY3".into(),
                    monitor: String::new(),
                    adapter: "DisplayLink USB Device".into(),
                    connection: "USB or indirect (wired)".into(),
                    rect: PxRect::new(-1920, 0, 1920, 1080),
                    scale: 1.0,
                    refresh_hz: 60,
                    rotation: 90,
                    primary: false,
                    hdr: false,
                    sdr_white_nits: 80.0,
                },
            ],
        };
        let t = info.to_text();
        assert!(t.contains("OS: Windows 11 Home 24H2 (build 26100.2605)"));
        assert!(t.contains("[0] AMD Radeon RX 6700 XT (AMD 1002:73DF), driver 32.0.12011.1036"));
        assert!(t.contains(
            "DISPLAY1 (primary): 3840x2160 at (0, 0), 150% scale, 60 Hz, HDR (SDR white 240 nits)"
        ));
        assert!(
            t.contains("1920x1080 at (-1920, 0), 100% scale, 60 Hz, rotated 90, SDR, USB display")
        );
        assert!(
            t.contains("monitor unknown, USB or indirect (wired), adapter DisplayLink USB Device")
        );
    }

    #[test]
    fn usb_adapters_are_flagged() {
        let d = |a: &str| DisplayInfo {
            adapter: a.into(),
            ..Default::default()
        };
        assert!(d("DisplayLink USB Device").usb_display());
        assert!(d("Fresco Logic USB Display").usb_display());
        assert!(!d("NVIDIA GeForce RTX 3060 Ti").usb_display());
        let indirect = DisplayInfo {
            adapter: "Some Dock".into(),
            connection: "USB or indirect (wired)".into(),
            ..Default::default()
        };
        assert!(indirect.usb_display());
    }
}
