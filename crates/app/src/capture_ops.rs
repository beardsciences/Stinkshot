//! Capture helpers shared by the shell, its workers and the headless CLI.

use anyhow::Context;
use stinkshot_core::annotate::{self, CursorImage, Doc, ShapeId};
use stinkshot_core::beautify::{self, Beautify};
use stinkshot_core::config::Config;
use stinkshot_core::frame::{self, WindowFx};
use stinkshot_core::{PtF, PxPoint, PxRect, Rgba};
use stinkshot_platform::capture::{self, Frozen, WindowCaptureOpts};
use stinkshot_platform::windows_enum::WinInfo;
use stinkshot_platform::{monitors, windows_enum};

use crate::state::SourceInfo;

pub fn source_of(win: &WinInfo) -> SourceInfo {
    SourceInfo {
        app: win.process.clone(),
        window_title: win.title.clone(),
        scale: monitors::at_point(center(win.rect)).map(|m| m.scale),
    }
}

pub fn center(rect: PxRect) -> PxPoint {
    PxPoint {
        x: rect.x + rect.w / 2,
        y: rect.y + rect.h / 2,
    }
}

/// Monitor scale at the centre of `rect` (1.0 if unknown).
pub fn scale_at(rect: PxRect) -> f32 {
    monitors::at_point(center(rect))
        .map(|m| m.scale)
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0)
}

/// The window's own Windows 11 corners for a window capture, or None (maximized, or turned
/// off in the config file).
pub fn window_fx(cfg: &Config, win: &WinInfo) -> Option<WindowFx> {
    if !cfg.capture.window_rounded_corners || win.maximized {
        return None;
    }
    Some(WindowFx {
        corner_radius: 8.0 * scale_at(win.rect),
        shadow: false,
        shadow_blur: 0.0,
        shadow_opacity: 0.0,
        padding: 0,
        background: None,
    })
}

/// Beautify Window Captures: the editor's Beautify frame, applied whether or not the
/// editor's Apply on Export is on. None when the setting is off.
pub fn window_beautify(cfg: &Config) -> Option<Beautify> {
    cfg.capture.beautify_window.then(|| Beautify {
        enabled: true,
        ..cfg.editor.beautify.clone()
    })
}

/// WGC capture of `win` with the configured window effects applied.
pub fn capture_window_image(cfg: &Config, win: &WinInfo, cursor: bool) -> anyhow::Result<Rgba> {
    let img = capture::capture_window(
        win.hwnd,
        &WindowCaptureOpts {
            include_cursor: cursor,
        },
    )
    // The handle, never the title: a title can name a document or a site, and debug logs end
    // up in diagnostics reports.
    .inspect_err(|_| log::debug!("capture of window {:#x} failed", win.hwnd))
    .context("capture window")?;
    let img = match window_fx(cfg, win) {
        Some(fx) => frame::apply_window_fx(&img, &fx),
        None => img,
    };
    Ok(match window_beautify(cfg) {
        Some(b) => beautify::apply(&img, &b),
        None => img,
    })
}

/// The window a "capture the current window" request means: the foreground window when it
/// is a real capture target, otherwise the topmost visible window. After a tray menu click
/// the foreground is usually the tray host or the taskbar, which are never targets.
pub fn target_window() -> Option<WinInfo> {
    target_from(&windows_enum::visible_windows())
}

/// `target_window` over an existing Z-ordered snapshot of `visible_windows()` (which
/// already excludes this process and cloaked windows).
pub fn target_from(windows: &[WinInfo]) -> Option<WinInfo> {
    let usable = |w: &&WinInfo| w.process != "taskbar";
    if let Some(fg) = windows_enum::foreground()
        && let Some(w) = windows.iter().filter(usable).find(|w| w.hwnd == fg.hwnd)
    {
        return Some(w.clone());
    }
    windows.iter().find(usable).cloned()
}

/// Pixels of `rect` (virtual-desktop coords) out of a frozen desktop snapshot.
/// Whether `rect` lies wholly on the monitors (non-overlapping rects, virtual coords). A
/// remembered region partly off them would crop to a sliver, or to the black gaps of the
/// virtual desktop's bounding box.
pub fn on_monitors(rect: PxRect, monitors: &[PxRect]) -> bool {
    let covered: i64 = monitors
        .iter()
        .filter_map(|m| m.intersect(&rect))
        .map(|r| r.area())
        .sum();
    rect.area() > 0 && covered >= rect.area()
}

pub fn crop_frozen(frozen: &Frozen, rect: PxRect) -> Rgba {
    frozen
        .image
        .crop(rect.translate(-frozen.bounds.x, -frozen.bounds.y))
}

/// Cursor as Object: put the pointer from `frozen` into `doc`, whose image is the `rect`
/// (virtual coords) part of the snapshot, when it was kept out of the pixels and shows there.
/// Returns the new shape's id.
pub fn add_cursor_object(doc: &mut Doc, frozen: &Frozen, rect: PxRect) -> Option<ShapeId> {
    let c = frozen
        .cursor_shot
        .as_ref()
        .filter(|_| !frozen.cursor_drawn)?;
    c.rect().intersect(&rect)?;
    let pos = PtF::new(
        (c.top_left.x - rect.x) as f32,
        (c.top_left.y - rect.y) as f32,
    );
    let (kind, style) = annotate::cursor_shape(pos, CursorImage::new(c.image.clone()));
    Some(doc.add(kind, style))
}

/// Full rect of the monitor containing `p`, or the whole snapshot if unknown.
pub fn monitor_rect_at(p: PxPoint, fallback: PxRect) -> PxRect {
    monitors::at_point(p).map(|m| m.rect).unwrap_or(fallback)
}

/// Topmost window containing the centre of `rect`, as a source description.
pub fn source_for_rect(windows: &[WinInfo], rect: PxRect) -> SourceInfo {
    let mut s = windows_enum::window_at(windows, center(rect))
        .map(source_of)
        .unwrap_or_default();
    s.scale = monitors::at_point(center(rect)).map(|m| m.scale);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_must_be_wholly_on_monitors() {
        // Two side-by-side 1920x1080 monitors, the second one lower by 200 px.
        let mons = [
            PxRect::new(0, 0, 1920, 1080),
            PxRect::new(1920, 200, 1920, 1080),
        ];
        assert!(on_monitors(PxRect::new(100, 100, 400, 300), &mons));
        // Spanning both monitors, inside each.
        assert!(on_monitors(PxRect::new(1800, 300, 400, 300), &mons));
        // Into the gap above the second monitor.
        assert!(!on_monitors(PxRect::new(1800, 50, 400, 300), &mons));
        // The second monitor was unplugged.
        assert!(!on_monitors(PxRect::new(1800, 300, 400, 300), &mons[..1]));
        assert!(!on_monitors(PxRect::new(0, 0, 0, 0), &mons));
    }
}
