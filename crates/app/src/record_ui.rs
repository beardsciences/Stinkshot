//! Recording and scrolling HUDs (docs/design/Recording.dc.html, Pin.dc.html):
//! - `Countdown`: the spinning logo (the About loop, one turn per 3 s) squashing on each second with the digit on it, centered on the region (a plain 3-2-1 disc until the logo frames exist); the shell polls `finished()`;
//!   Esc cancels (pushes `Command::RecordCancel`).
//! - `RecordFrame`: dashed red border around the region, click-through, excluded from capture.
//! - `RecordHud`: bar under (or above, if no room) the region: red dot, elapsed, pause/resume,
//!   mic, system audio, webcam, clicks/keys toggles, Stop. Excluded from capture. Toggle
//!   changes are read by the shell each frame via `take_toggle_changes`.
//! - `TrimWindow`: filmstrip (record::thumbnails), draggable in/out handles, preview frame,
//!   Discard / Save GIF / Save MP4 -> `Command::TrimDone`. Recordings are format-neutral
//!   until here: the format saved last (`recording.last_format`, MP4 at first) is the
//!   primary button and what Enter saves. Discard pushes
//!   `Command::RecordCancel` (documented semantics: the shell deletes the untrimmed source
//!   recording and closes the window), after an in-window confirmation. Closing the window
//!   (X or Esc) asks: Save Untrimmed (the whole recording in the format saved last, via
//!   `TrimDone`), Discard, or Keep Editing.
//! - `ScrollHud`: "Stitching frame N", W x H, progress, Cancel / Stop here.
//!
//! Countdown, RecordFrame and ScrollHud-free areas rely on transparent windows: the shell's
//! `App::clear_color` must be fully transparent for these viewports. All of them are put on
//! screen only once frames are on them (`Surface::reveal_when_painted`): shown earlier, a
//! window is a white box until DWM picks up its first present. Where the GPU gives windows
//! no transparency at all (`gpu::transparent_windows`), the countdown is an opaque disc in a
//! window cut to its shape and the recording frame a hollow window.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, Key, Layout, Rect, Sense, Shape, Stroke, StrokeKind, Ui,
    UiBuilder, pos2, vec2,
};
use stinkshot_core::PxRect;
use stinkshot_platform::Hwnd;
use stinkshot_record::{MediaInfo, Status};

use crate::l10n::tr;
use crate::state::{Command, Shared, Surface, SurfaceStatus};
use crate::theme::{self, Icon};
use crate::toast::ui_common as uc;

fn place<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
        add,
    )
    .inner
}

// ---------------------------------------------------------------------------------------
// Pure logic
// ---------------------------------------------------------------------------------------

/// The digit to show: seconds left, rounded up (3 for the first second of a 3 s countdown).
pub fn countdown_number(total_secs: u32, elapsed: Duration) -> u32 {
    let left = Duration::from_secs(total_secs as u64).saturating_sub(elapsed);
    let n = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    n as u32
}

/// 0..1 progress through the current countdown second (for the pulse ring).
pub fn countdown_phase(elapsed: Duration) -> f32 {
    elapsed.subsec_nanos() as f32 / 1_000_000_000.0
}

/// Squash of the countdown orb at `phase` (0..1) of a second: 0 at rest, 1 fully squashed.
/// It squashes in the first 0.12 s of each second, then springs back with an elastic
/// overshoot (negative values stretch it a little).
pub fn countdown_squash(phase: f32) -> f32 {
    if phase < 0.12 {
        phase / 0.12
    } else {
        1.0 - ease_out_elastic(((phase - 0.12) / 0.7).clamp(0.0, 1.0))
    }
}

fn ease_out_elastic(t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let c4 = std::f32::consts::TAU / 3.0;
    2f32.powf(-10.0 * t) * ((t * 10.0 - 0.75) * c4).sin() + 1.0
}

fn ease_out_back(t: f32) -> f32 {
    let (c1, t) = (1.70158, t.clamp(0.0, 1.0) - 1.0);
    1.0 + (c1 + 1.0) * t * t * t + c1 * t * t
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Scroll HUD progress bar: stitched height against the configured maximum.
pub fn scroll_progress(height: u32, max_height: u32) -> f32 {
    if max_height == 0 {
        0.0
    } else {
        (height as f32 / max_height as f32).clamp(0.0, 1.0)
    }
}

/// Number of filmstrip thumbnails that fill a strip without distortion.
pub fn filmstrip_count(strip_w: f32, strip_h: f32, aspect: f32) -> usize {
    let cell_w = (strip_h * aspect.max(0.2)).max(8.0);
    ((strip_w / cell_w).ceil() as usize).clamp(3, 24)
}

pub fn x_to_secs(x: f32, left: f32, width: f32, dur: f64) -> f64 {
    if width <= 0.0 {
        0.0
    } else {
        (((x - left) / width).clamp(0.0, 1.0) as f64) * dur
    }
}

pub fn secs_to_x(t: f64, left: f32, width: f32, dur: f64) -> f32 {
    if dur <= 0.0 {
        left
    } else {
        left + ((t / dur).clamp(0.0, 1.0) as f32) * width
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    In,
    Out,
    Playhead,
}

/// Smallest kept span.
pub fn min_keep(dur: f64) -> f64 {
    (dur / 2.0).min(0.2)
}

/// Move a handle to `t` seconds, keeping `0 <= start <= end <= dur` and the minimum span.
/// Returns the new (start, end).
pub fn drag_handle(handle: Handle, t: f64, start: f64, end: f64, dur: f64) -> (f64, f64) {
    let gap = min_keep(dur);
    match handle {
        Handle::In => ((t.clamp(0.0, (end - gap).max(0.0))), end),
        Handle::Out => (start, t.clamp((start + gap).min(dur), dur)),
        Handle::Playhead => (start, end),
    }
}

/// Time shown in the preview frame for the current interaction.
pub fn preview_time(active: Handle, start: f64, end: f64, playhead: f64, dur: f64) -> f64 {
    match active {
        Handle::In => start,
        // The last decodable frame is slightly before the end timestamp.
        Handle::Out => (end - 0.05).clamp(0.0, dur),
        Handle::Playhead => playhead.clamp(start, end),
    }
}

fn secs(d: f64) -> Duration {
    Duration::from_secs_f64(d.max(0.0))
}

// ---------------------------------------------------------------------------------------
// Countdown
// ---------------------------------------------------------------------------------------

const COUNTDOWN_WIN: f32 = 220.0;
pub(crate) const COUNTDOWN_R: f32 = 80.0;

pub struct Countdown {
    seconds: u32,
    start: Instant,
    rect: PxRect,
    scale: f32,
    esc_was_down: bool,
    /// Sent when Esc cancels the countdown.
    cancel: fn() -> Command,
    /// Window title: the recording and Region After Delay countdowns are separate windows.
    title: &'static str,
    /// The GPU gives windows no transparency (`gpu::transparent_windows`): an opaque disc
    /// and hint in a window cut to their shape (`opaque_fallback`).
    opaque: bool,
    hwnd: Option<Hwnd>,
    /// The disc and hint pill the window region was last cut to (window px).
    shaped: Option<(PxRect, PxRect)>,
}

impl Countdown {
    pub fn new(seconds: u32, region: PxRect) -> Self {
        let area = uc::area_of_rect(region);
        let side = uc::px(COUNTDOWN_WIN, area.scale);
        let cx = region.x + region.w / 2;
        let cy = region.y + region.h / 2;
        let rect = uc::clamp_into(
            PxRect::new(cx - side / 2, cy - side / 2, side, side),
            area.work,
        );
        Self {
            seconds,
            start: Instant::now(),
            rect,
            scale: area.scale,
            // The Esc that confirmed the region may still be held: only a fresh press counts.
            esc_was_down: uc::async_key_down(uc::VK_ESCAPE),
            cancel: || Command::RecordCancel,
            title: "StinkShot.Countdown",
            opaque: !crate::gpu::transparent_windows(),
            hwnd: None,
            shaped: None,
        }
    }

    /// Region After Delay: in the bottom-right corner of the monitor's work area, clear of
    /// the menus and tooltips being set up in the middle of the screen.
    pub fn delayed_capture(seconds: u32, area: uc::MonArea) -> Self {
        let side = uc::px(COUNTDOWN_WIN, area.scale);
        let margin = uc::px(16.0, area.scale);
        let rect = uc::clamp_into(
            PxRect::new(
                area.work.right() - side - margin,
                area.work.bottom() - side - margin,
                side,
                side,
            ),
            area.work,
        );
        Self {
            seconds,
            start: Instant::now(),
            rect,
            scale: area.scale,
            esc_was_down: uc::async_key_down(uc::VK_ESCAPE),
            cancel: || Command::DelayCancel,
            title: "StinkShot.DelayCountdown",
            opaque: !crate::gpu::transparent_windows(),
            hwnd: None,
            shaped: None,
        }
    }

    pub fn finished(&self) -> bool {
        self.start.elapsed() >= Duration::from_secs(self.seconds as u64)
    }

    /// Offscreen renders: draw the opaque fallback whatever this GPU can do.
    #[cfg(test)]
    pub fn with_opaque(mut self, opaque: bool) -> Self {
        self.opaque = opaque;
        self
    }
}

impl Surface for Countdown {
    fn title(&self) -> String {
        self.title.into()
    }

    fn reveal_when_painted(&self) -> bool {
        true
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(vec2(
                uc::pts(self.rect.w, self.scale),
                uc::pts(self.rect.h, self.scale),
            ))
            .with_position(pos2(
                uc::pts(self.rect.x, self.scale),
                uc::pts(self.rect.y, self.scale),
            ))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_mouse_passthrough(true)
            .with_drag_and_drop(false)
    }

    fn on_created(&mut self, hwnd: Hwnd, _shared: &Shared) {
        uc::apply_hud_style(hwnd, self.rect, true, true);
        stinkshot_platform::window_util::set_no_frame(hwnd);
        self.hwnd = Some(hwnd);
        if self.opaque {
            log::info!(
                "countdown: opaque disc in a shaped window (window alpha: {})",
                crate::gpu::window_alpha_summary()
            );
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        // Esc works without focus: the window never takes it from the app being recorded.
        let esc_down = uc::async_key_down(uc::VK_ESCAPE);
        let esc = (esc_down && !self.esc_was_down) || ctx.input(|i| i.key_pressed(Key::Escape));
        self.esc_was_down = esc_down;
        if esc {
            shared.outbox.push((self.cancel)());
            return SurfaceStatus::Close;
        }
        if self.finished() {
            return SurfaceStatus::Close;
        }
        ctx.request_repaint();

        let elapsed = self.start.elapsed();
        let n = countdown_number(self.seconds, elapsed);
        let phase = countdown_phase(elapsed);
        let accent = uc::accent(shared);
        if self.opaque {
            self.opaque_fallback(ctx, n, accent);
            return SurfaceStatus::Open;
        }
        // The logo, turning once every 3 s and squashing on each second (docs/notes/logo.md).
        let secs = elapsed.as_secs_f64();
        let orb = crate::logo_anim::orb_at(ctx, ORB_START + secs / ORB_TURN_S);
        if let Some(tex) = orb {
            uc::root_ui(ctx, Color32::TRANSPARENT, |ui, rect| {
                let center = pos2(rect.center().x, rect.top() + 100.0);
                let painter = ui.painter();
                let moving = crate::logo_anim::animations_on();
                let (k, enter) = if moving {
                    let t = elapsed.as_secs_f32();
                    (
                        countdown_squash(phase),
                        if t < 0.25 {
                            ease_out_back(t / 0.25)
                        } else {
                            1.0
                        },
                    )
                } else {
                    (0.0, 1.0)
                };
                let view = crate::logo_anim::VIEW;
                let size = vec2(view * (1.0 + 0.16 * k), view * (1.0 - 0.14 * k)) * enter;
                let orb_rect = Rect::from_center_size(center + vec2(0.0, view * 0.06 * k), size);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(tex, orb_rect, uv, Color32::WHITE);
                // A short pop of the digit as each second starts.
                let pulse = if moving {
                    1.0 + 0.1 * (1.0 - ease_out_cubic(phase / 0.35))
                } else {
                    1.0
                };
                let font = theme::semibold_exact(64.0 * enter * pulse);
                let at = center + vec2(0.0, 4.0);
                for (off, alpha) in [(vec2(0.0, 3.0), 70u8), (vec2(0.0, 1.5), 90)] {
                    painter.text(
                        at + off,
                        Align2::CENTER_CENTER,
                        n.to_string(),
                        font.clone(),
                        Color32::from_black_alpha(alpha),
                    );
                }
                painter.text(
                    at,
                    Align2::CENTER_CENTER,
                    n.to_string(),
                    font,
                    Color32::WHITE,
                );
                cancel_hint(ui, rect);
            });
            return SurfaceStatus::Open;
        }
        // No logo frames yet (first start, still rendering): the plain disc.
        uc::root_ui(ctx, Color32::TRANSPARENT, |ui, rect| {
            let center = pos2(rect.center().x, rect.top() + 100.0);
            let painter = ui.painter();
            // Pulse ring expanding each second.
            let t = phase;
            painter.circle_stroke(
                center,
                COUNTDOWN_R + 4.0 + 18.0 * t,
                Stroke::new(2.0, uc::with_alpha(accent, ((1.0 - t) * 110.0) as u8)),
            );
            painter.circle_filled(
                center,
                COUNTDOWN_R,
                Color32::from_rgba_unmultiplied(20, 20, 20, 191),
            );
            painter.circle_stroke(center, COUNTDOWN_R - 1.5, Stroke::new(3.0, accent));
            painter.text(
                center,
                Align2::CENTER_CENTER,
                n.to_string(),
                theme::semibold_exact(84.0),
                Color32::WHITE,
            );
            cancel_hint(ui, rect);
        });
        SurfaceStatus::Open
    }
}

/// Where the countdown's logo loop starts (the About page's still pose) and how long one
/// turn takes.
const ORB_START: f64 = 6.0 / crate::logo_anim::FRAMES as f64;
const ORB_TURN_S: f64 = 3.0;

impl Countdown {
    /// Where windows cannot be transparent: an opaque disc with the digit and the hint pill,
    /// the window cut to exactly those shapes, so nothing around them covers the screen.
    fn opaque_fallback(&mut self, ctx: &egui::Context, n: u32, accent: Color32) {
        let mut shapes = None;
        uc::root_ui(ctx, Color32::TRANSPARENT, |ui, rect| {
            let center = pos2(rect.center().x, rect.top() + 100.0);
            let painter = ui.painter();
            painter.circle_filled(center, COUNTDOWN_R, Color32::from_gray(20));
            painter.circle_stroke(center, COUNTDOWN_R - 1.5, Stroke::new(3.0, accent));
            painter.text(
                center,
                Align2::CENTER_CENTER,
                n.to_string(),
                theme::semibold_exact(84.0),
                Color32::WHITE,
            );
            let pill = cancel_hint(ui, rect);
            shapes = Some((
                Rect::from_center_size(center, vec2(2.0 * COUNTDOWN_R, 2.0 * COUNTDOWN_R)),
                pill,
            ));
        });
        let (Some(hwnd), Some((disc, pill))) = (self.hwnd, shapes) else {
            return;
        };
        let (disc, pill) = (px_rect_of(disc, self.scale), px_rect_of(pill, self.scale));
        if self.shaped != Some((disc, pill)) {
            self.shaped = Some((disc, pill));
            stinkshot_platform::window_util::set_shape_region(hwnd, disc, pill, pill.h / 2);
        }
    }
}

/// A rect in window points as window px (outward to whole pixels).
fn px_rect_of(r: Rect, scale: f32) -> PxRect {
    let (x0, y0) = ((r.min.x * scale).floor(), (r.min.y * scale).floor());
    let (x1, y1) = ((r.max.x * scale).ceil(), (r.max.y * scale).ceil());
    PxRect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32)
}

/// "Esc to Cancel" on a dark pill at the bottom of the countdown window, readable over any
/// content. Returns the pill.
fn cancel_hint(ui: &Ui, rect: Rect) -> Rect {
    let painter = ui.painter();
    let text = tr!("shell.countdown.cancel");
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        uc::font_exact(12.0),
        Color32::from_gray(233),
    );
    let pill = Rect::from_center_size(
        pos2(rect.center().x, rect.bottom() - 14.0),
        galley.size() + vec2(18.0, 8.0),
    );
    painter.rect_filled(pill, pill.height() / 2.0, Color32::from_black_alpha(170));
    painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
    pill
}

// ---------------------------------------------------------------------------------------
// RecordFrame
// ---------------------------------------------------------------------------------------

const FRAME_MARGIN: f32 = 4.0;

pub struct RecordFrame {
    scale: f32,
    rect: PxRect,
}

impl RecordFrame {
    pub fn new(region: PxRect) -> Self {
        let scale = uc::area_of_rect(region).scale;
        let m = uc::px(FRAME_MARGIN, scale);
        let rect = PxRect::new(
            region.x - m,
            region.y - m,
            region.w + 2 * m,
            region.h + 2 * m,
        );
        Self { scale, rect }
    }
}

impl Surface for RecordFrame {
    fn title(&self) -> String {
        "StinkShot.RecordFrame".into()
    }

    fn reveal_when_painted(&self) -> bool {
        true
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(vec2(
                uc::pts(self.rect.w, self.scale),
                uc::pts(self.rect.h, self.scale),
            ))
            .with_position(pos2(
                uc::pts(self.rect.x, self.scale),
                uc::pts(self.rect.y, self.scale),
            ))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_mouse_passthrough(true)
            .with_drag_and_drop(false)
    }

    fn on_created(&mut self, hwnd: Hwnd, _shared: &Shared) {
        uc::apply_hud_style(hwnd, self.rect, true, true);
        stinkshot_platform::window_util::exclude_from_capture_always(hwnd);
        // Only the border band is window: where the GPU gives the window no transparency
        // (seen as a solid white box over the recorded area), the middle stays clear.
        stinkshot_platform::window_util::set_hollow_region(hwnd, uc::px(FRAME_MARGIN, self.scale));
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        let p = uc::pal(shared);
        uc::root_ui(ctx, Color32::TRANSPARENT, |ui, rect| {
            // The window is the region plus a small margin, so the dashed line hugs the
            // outside of the captured pixels.
            let r = rect.shrink(FRAME_MARGIN / 2.0);
            let pts = [
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
                r.left_top(),
            ];
            let shapes = Shape::dashed_line(&pts, Stroke::new(2.0, p.danger), 8.0, 6.0);
            ui.painter().extend(shapes);
        });
        SurfaceStatus::Open
    }
}

// ---------------------------------------------------------------------------------------
// RecordHud
// ---------------------------------------------------------------------------------------

/// Live toggles the HUD exposes; the shell applies changes to the Recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HudToggles {
    pub mic: bool,
    pub system: bool,
    pub webcam: bool,
    pub overlays: bool,
}

/// Tooltip for a HUD toggle; a source that was not opened says where to turn it on.
fn hud_toggle_tip(name: &str, on: bool, available: bool) -> String {
    if !available {
        tr!("shell.hud.off_in_settings", name = name)
    } else {
        if on {
            tr!("shell.hud.on", name = name)
        } else {
            tr!("shell.hud.off", name = name)
        }
    }
}

pub(crate) const HUD_W: f32 = 352.0;
pub(crate) const HUD_H: f32 = 72.0;
const HUD_PAD: f32 = 5.0;
const HUD_BTN: f32 = 34.0;
const HUD_GAP: f32 = 4.0;

pub struct RecordHud {
    summary: String,
    toggles: HudToggles,
    /// Sources the recorder can use. A source that was off in Settings cannot be switched on
    /// mid-recording (except the microphone when there is an audio track), so its toggle is
    /// disabled instead of pretending.
    available: HudToggles,
    /// Display form of the record hotkey ("Ctrl+Shift+R"), shown on the Stop tooltip.
    stop_key: String,
    changed: bool,
    status: Option<Status>,
    scale: f32,
    rect: PxRect,
}

impl RecordHud {
    /// `summary` e.g. "MP4 · 60 FPS · Mic + System".
    pub fn new(region: PxRect, summary: String, toggles: HudToggles) -> Self {
        let area = uc::area_of_rect(region);
        let size = (uc::px(HUD_W, area.scale), uc::px(HUD_H, area.scale));
        let rect = uc::hud_rect(region, size, area.work, uc::px(10.0, area.scale));
        Self {
            summary,
            toggles,
            available: HudToggles {
                mic: true,
                system: true,
                webcam: true,
                overlays: true,
            },
            stop_key: String::new(),
            changed: false,
            status: None,
            scale: area.scale,
            rect,
        }
    }

    /// Which toggles can do anything (see `available`) and the hotkey that stops recording.
    pub fn set_context(&mut self, available: HudToggles, stop_key: String) {
        self.available = available;
        self.stop_key = stop_key;
    }

    pub fn update_status(&mut self, status: Status) {
        self.status = Some(status);
    }

    /// Some(new) if the user changed a toggle since the last call.
    /// Switch the Microphone toggle back off (opening it mid-recording failed).
    pub fn set_mic_off(&mut self) {
        self.toggles.mic = false;
    }

    pub fn take_toggle_changes(&mut self) -> Option<HudToggles> {
        if std::mem::take(&mut self.changed) {
            Some(self.toggles)
        } else {
            None
        }
    }
}

impl Surface for RecordHud {
    fn title(&self) -> String {
        "StinkShot.RecordHud".into()
    }

    fn reveal_when_painted(&self) -> bool {
        true
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(vec2(HUD_W, HUD_H))
            .with_position(pos2(
                uc::pts(self.rect.x, self.scale),
                uc::pts(self.rect.y, self.scale),
            ))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_drag_and_drop(false)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        uc::apply_hud_style(hwnd, self.rect, true, true);
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let paused = self.status.as_ref().is_some_and(|s| s.paused);
        let elapsed = self.status.as_ref().map(|s| s.elapsed).unwrap_or_default();
        let error = self.status.as_ref().and_then(|s| s.error.clone());
        let dropped = self.status.as_ref().map(|s| s.dropped).unwrap_or(0);
        let time = ctx.input(|i| i.time);
        // The pulsing dot needs about 10 frames a second. Every frame here repaints every
        // open surface (the recording frame too), so without animations the dot holds still
        // and the clock follows the shell's 200 ms status updates instead.
        let pulse = !paused && crate::logo_anim::animations_on();
        if pulse {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut toggles = self.toggles;
        let available = self.available;
        let stop_tip = if self.stop_key.is_empty() {
            tr!("shell.hud.stop_trim").to_string()
        } else {
            tr!("shell.hud.stop_trim_key", key = self.stop_key)
        };
        let mut outbox: Vec<Command> = Vec::new();
        let summary = self.summary.clone();

        uc::root_ui(ctx, p.flyout, |ui, rect| {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(10),
                Stroke::new(1.0, p.stroke),
                StrokeKind::Inside,
            );
            // Drag anywhere on the bar background to move it out of the way.
            let bg = ui.interact(rect, ui.scope_id().with("hud_bg"), Sense::click_and_drag());
            if bg.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            let row = Rect::from_min_size(
                rect.min + vec2(HUD_PAD, HUD_PAD),
                vec2(rect.width() - 2.0 * HUD_PAD, HUD_BTN),
            );
            let mid_y = row.center().y;
            let mut x = row.left();

            // Record dot + elapsed.
            let blink = if paused {
                0.35
            } else if pulse {
                0.55 + 0.45 * ((time * 3.0).sin() as f32 * 0.5 + 0.5)
            } else {
                1.0
            };
            ui.painter().circle_filled(
                pos2(x + 11.0, mid_y),
                5.0,
                if paused {
                    p.text_tertiary
                } else {
                    uc::with_alpha(p.danger, (blink * 255.0) as u8)
                },
            );
            x += 22.0;
            let galley = ui.painter().layout_no_wrap(
                uc::fmt_clock(elapsed),
                uc::font_exact(14.0),
                if paused { p.text_secondary } else { p.text },
            );
            let tw = galley.size().x.max(40.0);
            ui.painter()
                .galley(pos2(x, mid_y - galley.size().y / 2.0), galley, p.text);
            x += tw + 10.0;

            let btn = |x: f32| Rect::from_min_size(pos2(x, row.top()), vec2(HUD_BTN, HUD_BTN));

            // Pause / resume.
            let r = btn(x);
            let (icon, tip) = if paused {
                (Icon::Play, tr!("shell.hud.resume"))
            } else {
                (Icon::Pause, tr!("shell.hud.pause"))
            };
            if place(ui, r, |ui| {
                theme::widgets::icon_button(ui, icon, tip, false)
            })
            .clicked()
            {
                outbox.push(if paused {
                    Command::RecordResume
                } else {
                    Command::RecordPause
                });
            }
            x += HUD_BTN + HUD_GAP;

            // Toggles.
            let items: [(Icon, &str, bool, &mut bool); 4] = [
                (
                    Icon::Mic,
                    tr!("shell.hud.microphone"),
                    available.mic,
                    &mut toggles.mic,
                ),
                (
                    Icon::Speaker,
                    tr!("shell.hud.system_audio"),
                    available.system,
                    &mut toggles.system,
                ),
                (
                    Icon::Webcam,
                    tr!("shell.hud.webcam"),
                    available.webcam,
                    &mut toggles.webcam,
                ),
                (
                    Icon::Clicks,
                    tr!("shell.hud.show_input"),
                    available.overlays,
                    &mut toggles.overlays,
                ),
            ];
            for (icon, name, can, on) in items {
                let r = btn(x);
                let tip = hud_toggle_tip(name, *on, can);
                let resp = place(ui, r, |ui| {
                    ui.add_enabled_ui(can, |ui| theme::widgets::icon_button(ui, icon, &tip, *on))
                        .inner
                });
                let resp = if can {
                    resp
                } else {
                    resp.on_disabled_hover_text(&tip)
                };
                if !*on {
                    let c = r.center();
                    ui.painter().line_segment(
                        [c + vec2(-7.0, 7.0), c + vec2(7.0, -7.0)],
                        Stroke::new(1.8, p.text_tertiary),
                    );
                }
                if resp.clicked() {
                    *on = !*on;
                }
                x += HUD_BTN + HUD_GAP;
            }

            // Stop.
            let stop =
                Rect::from_min_max(pos2(x + 2.0, row.top()), pos2(row.right(), row.bottom()));
            if uc::rect_button(
                ui,
                "stop",
                stop,
                tr!("shell.hud.stop"),
                uc::BtnKind::Danger,
                true,
                p,
                accent,
            )
            .on_hover_text(&stop_tip)
            .clicked()
            {
                outbox.push(Command::RecordStop);
            }

            // Summary / error line.
            let line_y = row.bottom() + 8.0;
            let (text, col): (String, Color32) = match &error {
                // The shell logs the details and explains them in a toast as it stops.
                Some(_) => (tr!("shell.hud.problem").to_string(), p.danger),
                None if dropped == 1 => (
                    tr!("shell.hud.dropped_one", summary = summary),
                    p.text_secondary,
                ),
                None if dropped > 0 => (
                    tr!("shell.hud.dropped", summary = summary, n = dropped),
                    p.text_secondary,
                ),
                None => (summary, p.text_secondary),
            };
            let full_line = text.clone();
            let mut job = egui::text::LayoutJob::single_section(
                text,
                egui::TextFormat::simple(uc::font_exact(12.0), col),
            );
            job.wrap = egui::text::TextWrapping {
                max_width: row.width() - 6.0,
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('\u{2026}'),
            };
            let g = ui.painter().layout_job(job);
            let line = Rect::from_min_size(pos2(row.left() + 6.0, line_y), g.size());
            let elided = g.elided;
            ui.painter().galley(line.min, g, col);
            if elided {
                ui.interact(line, ui.scope_id().with("hud_line"), Sense::hover())
                    .on_hover_text(full_line);
            }
        });

        if toggles != self.toggles {
            self.toggles = toggles;
            self.changed = true;
        }
        shared.outbox.extend(outbox);
        SurfaceStatus::Open
    }
}

// ---------------------------------------------------------------------------------------
// TrimWindow
// ---------------------------------------------------------------------------------------

const TRIM_W: f32 = 560.0;
const TRIM_H: f32 = 600.0;
const TRIM_MIN: egui::Vec2 = egui::vec2(460.0, 490.0);
const TRIM_MARGIN: f32 = 20.0;
const STRIP_H: f32 = 56.0;
const HANDLE_W: f32 = 8.0;

/// In-window question shown over the Trim window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimPrompt {
    /// The Discard button: confirm deleting the recording.
    Discard,
    /// The window's close button or Esc: save as is, discard, or keep editing.
    Close,
}

/// What a prompt's buttons do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptChoice {
    KeepEditing,
    Discard,
    SaveUntrimmed,
}

/// Buttons a prompt offers, left to right (the last one is the primary button).
pub fn prompt_choices(p: TrimPrompt) -> &'static [PromptChoice] {
    match p {
        TrimPrompt::Discard => &[PromptChoice::KeepEditing, PromptChoice::Discard],
        TrimPrompt::Close => &[
            PromptChoice::KeepEditing,
            PromptChoice::Discard,
            PromptChoice::SaveUntrimmed,
        ],
    }
}

/// Prompt title and body. `gif`: Save Untrimmed saves a GIF (the format saved last).
pub fn prompt_text(p: TrimPrompt, gif: bool) -> (&'static str, String) {
    let fmt = if gif { "GIF" } else { "MP4" };
    match p {
        TrimPrompt::Discard => (
            tr!("shell.trim.discard_prompt"),
            tr!("shell.trim.discard_prompt.body").to_string(),
        ),
        TrimPrompt::Close => (
            tr!("shell.trim.save_prompt"),
            tr!("shell.trim.save_prompt.body", fmt = fmt),
        ),
    }
}

/// The `TrimDone` that saves the whole recording as a GIF (`gif`) or MP4.
pub fn untrimmed_done(dur_secs: f64, gif: bool) -> Command {
    Command::TrimDone {
        start: Duration::ZERO,
        end: secs(dur_secs),
        as_gif: gif,
        as_mp4: !gif,
    }
}

/// The Trim window's primary format: the one saved last.
pub fn prefers_gif(shared: &Shared) -> bool {
    shared.config.recording.last_format == stinkshot_core::config::VideoFormat::Gif
}

pub struct TrimWindow {
    /// Take the foreground when created (not when a capture is open in front).
    pub(crate) steal_focus: bool,
    source: PathBuf,
    info: MediaInfo,
    dur: f64,
    start: f64,
    end: f64,
    playhead: f64,
    active: Handle,
    dragging: Option<Handle>,
    thumb_rx: Option<Receiver<Vec<stinkshot_core::Rgba>>>,
    thumbs: Vec<egui::TextureHandle>,
    preview_tx: Option<Sender<Duration>>,
    preview_rx: Option<Receiver<stinkshot_core::Rgba>>,
    preview: Option<egui::TextureHandle>,
    preview_dims: (f32, f32),
    wanted: Duration,
    requested: Option<Duration>,
    throttle: uc::Throttle,
    workers_started: bool,
    progress: Option<f32>,
    submitted: bool,
    prompt: Option<TrimPrompt>,
    place: uc::Placement,
    /// Previewing the kept part: when play started and the playhead then.
    playing: Option<(Instant, f64)>,
    /// Focus ids of In, Playhead (the strip) and Out from the last frame, for Tab.
    focus_ids: Option<[egui::Id; 3]>,
    /// Focus id of the play button, which sits before In in Tab order.
    play_id: Option<egui::Id>,
}

/// Where Tab moves focus among In (0), Playhead (1) and Out (2). `at` is the focused one,
/// `any_focus` whether anything else has focus. None leaves it to egui: Tab past Out goes on
/// to the buttons. (The play button's two edges are handled by the caller.)
pub fn trim_tab_target(at: Option<usize>, any_focus: bool, back: bool) -> Option<usize> {
    match (at, back) {
        (None, false) if !any_focus => Some(0),
        (Some(i), false) if i < 2 => Some(i + 1),
        (Some(i), true) if i > 0 => Some(i - 1),
        _ => None,
    }
}

/// I / O: the In or Out point jumps to the playhead (keeping the minimum span).
pub fn mark_at_playhead(
    handle: Handle,
    playhead: f64,
    start: f64,
    end: f64,
    dur: f64,
) -> (f64, f64) {
    drag_handle(handle, playhead, start, end, dur)
}

/// The key hint under the filmstrip: (key, what it does).
fn trim_hint() -> [(&'static str, &'static str); 5] {
    [
        ("I", tr!("shell.trim.hint.in")),
        ("O", tr!("shell.trim.hint.out")),
        (tr!("shell.trim.hint.arrows"), tr!("shell.trim.hint.move")),
        (
            tr!("shell.trim.hint.shift_arrows"),
            tr!("shell.trim.hint.second"),
        ),
        (tr!("shell.trim.hint.space"), tr!("shell.trim.hint.play")),
    ]
}

/// A centered "label" with the logo spinner in front, for the trim window's waits.
fn wait_label(painter: &egui::Painter, center: egui::Pos2, text: &str, col: Color32) {
    let g = painter.layout_no_wrap(text.to_string(), uc::font(12.0), col);
    let (spin, gap) = (16.0, 8.0);
    let w = spin + gap + g.size().x;
    let left = center.x - w / 2.0;
    let spun = crate::logo_anim::paint_spinner(
        painter,
        Rect::from_center_size(pos2(left + spin / 2.0, center.y), vec2(spin, spin)),
    );
    let x = if spun {
        left + spin + gap
    } else {
        center.x - g.size().x / 2.0
    };
    painter.galley(pos2(x, center.y - g.size().y / 2.0), g, col);
}

/// Playhead while previewing: `from` plus the time since play started, looping inside
/// `start..end`.
pub fn play_position(from: f64, elapsed: f64, start: f64, end: f64) -> f64 {
    let len = (end - start).max(0.05);
    let t = (from - start).clamp(0.0, len) + elapsed.max(0.0);
    start + t % len
}

impl TrimWindow {
    pub fn new(source: PathBuf, info: MediaInfo) -> Self {
        let dur = info.duration.as_secs_f64().max(0.1);
        Self {
            steal_focus: true,
            source,
            info,
            dur,
            start: 0.0,
            end: dur,
            playhead: 0.0,
            active: Handle::Playhead,
            dragging: None,
            thumb_rx: None,
            thumbs: Vec::new(),
            preview_tx: None,
            preview_rx: None,
            preview: None,
            preview_dims: (16.0, 9.0),
            wanted: Duration::ZERO,
            requested: None,
            throttle: uc::Throttle::new(Duration::from_millis(66)),
            workers_started: false,
            progress: None,
            submitted: false,
            prompt: None,
            place: uc::Placement::under_cursor(),
            playing: None,
            focus_ids: None,
            play_id: None,
        }
    }

    /// The filmstrip and the first preview frame have loaded (the demo harness waits for
    /// them before it records the window).
    #[cfg(test)]
    pub fn loaded(&self) -> bool {
        !self.thumbs.is_empty() && self.preview.is_some()
    }

    /// Shell reports export progress (0..1) while a TrimDone job runs; None = idle.
    pub fn set_progress(&mut self, p: Option<f32>) {
        if self.progress.is_some() && p.is_none() {
            // Job finished (or failed): allow another save if the shell keeps the window.
            self.submitted = false;
        }
        self.progress = p.map(|v| v.clamp(0.0, 1.0));
    }

    fn start_workers(&mut self, ctx: &egui::Context) {
        self.workers_started = true;
        let aspect = if self.info.height > 0 {
            self.info.width as f32 / self.info.height as f32
        } else {
            16.0 / 9.0
        };
        self.preview_dims = (
            self.info.width.max(1) as f32,
            self.info.height.max(1) as f32,
        );
        let count = filmstrip_count(TRIM_W - 2.0 * TRIM_MARGIN, STRIP_H, aspect);

        let (ttx, trx) = channel();
        let src = self.source.clone();
        let c = ctx.clone();
        if uc::spawn_worker("trim-filmstrip", move || {
            match stinkshot_record::thumbnails(&src, count, (STRIP_H * 2.0) as u32) {
                Ok(v) => {
                    let _ = ttx.send(v);
                }
                Err(e) => log::warn!("filmstrip failed: {e:#}"),
            }
            c.request_repaint();
        }) {
            self.thumb_rx = Some(trx);
        }

        let (ptx, prx_in) = channel::<Duration>();
        let (ftx, frx) = channel();
        let src = self.source.clone();
        let c = ctx.clone();
        if uc::spawn_worker("trim-preview", move || {
            // Latest request wins: drain whatever queued up while the last decode ran.
            while let Ok(mut at) = prx_in.recv() {
                while let Ok(newer) = prx_in.try_recv() {
                    at = newer;
                }
                match stinkshot_record::frame_at(&src, at, 540) {
                    Ok(img) => {
                        if ftx.send(img).is_err() {
                            break;
                        }
                        c.request_repaint();
                    }
                    Err(e) => log::debug!("preview frame at {at:?} failed: {e:#}"),
                }
            }
        }) {
            self.preview_tx = Some(ptx);
            self.preview_rx = Some(frx);
            self.wanted = Duration::ZERO;
            self.requested = None;
        }
    }

    fn pump_workers(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.thumb_rx {
            match rx.try_recv() {
                Ok(v) => {
                    self.thumbs = v
                        .iter()
                        .enumerate()
                        .filter(|(_, img)| img.width > 0 && img.height > 0)
                        .map(|(i, img)| {
                            ctx.load_texture(
                                format!("trim_thumb_{i}"),
                                uc::rgba_to_color_image(img),
                                egui::TextureOptions::LINEAR,
                            )
                        })
                        .collect();
                    self.thumb_rx = None;
                }
                Err(TryRecvError::Disconnected) => self.thumb_rx = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.preview_rx {
            // Keep only the newest decoded frame.
            let mut latest = None;
            while let Ok(img) = rx.try_recv() {
                latest = Some(img);
            }
            if let Some(img) = latest
                && img.width > 0
                && img.height > 0
            {
                self.preview_dims = (img.width as f32, img.height as f32);
                let ci = uc::rgba_to_color_image(&img);
                match &mut self.preview {
                    Some(t) => t.set(ci, egui::TextureOptions::LINEAR),
                    None => {
                        self.preview =
                            Some(ctx.load_texture("trim_preview", ci, egui::TextureOptions::LINEAR))
                    }
                }
            }
        }
        // Throttled, latest-wins preview requests (trailing edge included).
        if let Some(tx) = &self.preview_tx
            && self.requested != Some(self.wanted)
        {
            if self.throttle.ready(Instant::now()) {
                if tx.send(self.wanted).is_ok() {
                    self.requested = Some(self.wanted);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(70));
            }
        }
    }

    fn toggle_play(&mut self) {
        self.playing = match self.playing {
            Some(_) => None,
            None => {
                // From the playhead, or from the start when it sits at the end.
                let from = if self.playhead >= self.end - 0.05 {
                    self.start
                } else {
                    self.playhead.clamp(self.start, self.end)
                };
                Some((Instant::now(), from))
            }
        };
    }

    fn save(&mut self, shared: &mut Shared, gif: bool) {
        shared.outbox.push(Command::TrimDone {
            start: secs(self.start),
            end: secs(self.end),
            as_gif: gif,
            as_mp4: !gif,
        });
        self.submitted = true;
    }
}

impl Surface for TrimWindow {
    fn title(&self) -> String {
        "Stinkshot Trim".into()
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        let size = self.place.fit(vec2(TRIM_W, TRIM_H), TRIM_MIN);
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(size)
            .with_min_inner_size(TRIM_MIN)
            .with_position(self.place.open_pos(size))
            .with_resizable(true)
            // Shown without activation behind an open capture (winit SW_SHOWNOACTIVATE).
            .with_active(self.steal_focus)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        // Moved, not resized: `set_rect` takes the outer size, which would take the title bar
        // out of the client area.
        self.place.center(hwnd);
        if self.steal_focus {
            stinkshot_platform::window_util::force_foreground(hwnd);
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        if !self.workers_started {
            self.start_workers(ctx);
        }
        self.pump_workers(ctx);

        let p = uc::pal(shared);
        let accent = uc::accent(shared);

        // Closing the window never loses the recording silently: ask what to do. While an
        // export runs, the shell closes the window when it is done.
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !self.submitted && self.prompt.is_none() {
                self.prompt = Some(TrimPrompt::Close);
            }
        }

        // Tab walks In, Playhead and Out (Shift+Tab back) with a focus ring on each.
        if self.prompt.is_none()
            && let Some(ids) = self.focus_ids
        {
            let (tab, back, arrows) = ctx.input(|i| {
                (
                    i.key_pressed(Key::Tab),
                    i.modifiers.shift,
                    i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowRight),
                )
            });
            let focused = ctx.memory(|m| m.focused());
            let at = focused.and_then(|f| ids.iter().position(|i| *i == f));
            // The play button is drawn before the strip, so egui alone would go from it to
            // the playhead and skip In, and Shift+Tab from In would never reach it.
            let on_play = focused.is_some() && focused == self.play_id;
            let edge = if tab && on_play && !back {
                Some(ids[0])
            } else if tab && at == Some(0) && back {
                self.play_id
            } else {
                None
            };
            if let Some(to) = edge {
                ctx.memory_mut(|m| {
                    m.move_focus(egui::FocusDirection::None);
                    m.request_focus(to);
                });
            } else if tab && let Some(t) = trim_tab_target(at, focused.is_some(), back) {
                ctx.memory_mut(|m| {
                    m.move_focus(egui::FocusDirection::None);
                    m.request_focus(ids[t]);
                });
            } else if arrows && (focused.is_none() || at.is_some()) {
                // The arrows move the active handle; they must not move focus as well.
                ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            }
        }

        // Keyboard.
        if self.prompt.is_none() && !ctx.text_edit_focused() {
            let (esc, enter, left, right, shift, space, key_in, key_out) = ctx.input(|i| {
                (
                    i.key_pressed(Key::Escape),
                    i.key_pressed(Key::Enter),
                    i.key_pressed(Key::ArrowLeft),
                    i.key_pressed(Key::ArrowRight),
                    i.modifiers.shift,
                    i.key_pressed(Key::Space),
                    i.key_pressed(Key::I),
                    i.key_pressed(Key::O),
                )
            });
            // A focused button takes Space and Enter as its own click (egui), so the window's
            // Play and Save shortcuts apply only with nothing or a strip handle focused.
            let focused = ctx.memory(|m| m.focused());
            let on_button =
                focused.is_some_and(|f| !self.focus_ids.is_some_and(|ids| ids.contains(&f)));
            let (space, enter) = (space && !on_button, enter && !on_button);
            // Arrows walk between focused buttons.
            let (left, right) = (left && !on_button, right && !on_button);
            if space {
                self.toggle_play();
            }
            if (key_in || key_out) && !self.submitted {
                self.playing = None;
                let h = if key_in { Handle::In } else { Handle::Out };
                (self.start, self.end) =
                    mark_at_playhead(h, self.playhead, self.start, self.end, self.dur);
                self.playhead = self.playhead.clamp(self.start, self.end);
            }
            if esc && !self.submitted {
                self.prompt = Some(TrimPrompt::Close);
            }
            if enter && !self.submitted && self.progress.is_none() {
                let gif = prefers_gif(shared);
                self.save(shared, gif);
            }
            let step = if shift { 1.0 } else { 0.1 };
            let delta = match (left, right) {
                (true, false) => -step,
                (false, true) => step,
                _ => 0.0,
            };
            if delta != 0.0 {
                self.playing = None;
                match self.active {
                    Handle::In => {
                        (self.start, self.end) = drag_handle(
                            Handle::In,
                            self.start + delta,
                            self.start,
                            self.end,
                            self.dur,
                        )
                    }
                    Handle::Out => {
                        (self.start, self.end) = drag_handle(
                            Handle::Out,
                            self.end + delta,
                            self.start,
                            self.end,
                            self.dur,
                        )
                    }
                    Handle::Playhead => {
                        self.playhead = (self.playhead + delta).clamp(self.start, self.end)
                    }
                }
            }
        }

        let busy = self.submitted || self.progress.is_some();
        if busy {
            self.playing = None;
        }
        if let Some((t0, from)) = self.playing {
            self.playhead = play_position(from, t0.elapsed().as_secs_f64(), self.start, self.end);
            self.active = Handle::Playhead;
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        let playing = self.playing.is_some();
        let mut toggle_play = false;
        let mut save_gif = false;
        let mut save_mp4 = false;
        let mut ask_discard = false;
        let file_name = self
            .source
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let dur = self.dur;
        let (mut start, mut end, mut playhead, mut active) =
            (self.start, self.end, self.playhead, self.active);
        let mut dragging = self.dragging;
        let preview_tex = self.preview.as_ref().map(|t| t.id());
        let preview_dims = self.preview_dims;
        let thumbs: Vec<(egui::TextureId, [usize; 2])> =
            self.thumbs.iter().map(|t| (t.id(), t.size())).collect();
        let progress = self.progress;
        let prefer_gif = prefers_gif(shared);
        let time = ctx.input(|i| i.time);
        if busy {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        let mut focus_ids = self.focus_ids;
        let mut play_id = self.play_id;

        uc::root_ui(ctx, p.bg, |ui, rect| {
            let inner = rect.shrink(TRIM_MARGIN);
            let painter = ui.painter().clone();

            // Title.
            painter.text(
                inner.left_top() + vec2(0.0, 2.0),
                Align2::LEFT_TOP,
                tr!("shell.trim.title"),
                theme::semibold(14.0),
                p.text,
            );
            painter.text(
                inner.right_top() + vec2(0.0, 3.0),
                Align2::RIGHT_TOP,
                format!("{} \u{b7} {}", file_name, uc::fmt_clock(secs(dur))),
                uc::font(12.0),
                p.text_tertiary,
            );

            // Bottom stack, measured from the bottom edge.
            let buttons = Rect::from_min_size(
                pos2(inner.left(), inner.bottom() - 34.0),
                vec2(inner.width(), 34.0),
            );
            let status_row = Rect::from_min_size(
                pos2(inner.left(), buttons.top() - 10.0 - 18.0),
                vec2(inner.width(), 18.0),
            );
            let hint_row = Rect::from_min_size(
                pos2(inner.left(), status_row.top() - 6.0 - 16.0),
                vec2(inner.width(), 16.0),
            );
            let labels = Rect::from_min_size(
                pos2(inner.left(), hint_row.top() - 4.0 - 16.0),
                vec2(inner.width(), 16.0),
            );
            let strip = Rect::from_min_size(
                pos2(inner.left(), labels.top() - 8.0 - STRIP_H),
                vec2(inner.width(), STRIP_H),
            );
            let preview_area = Rect::from_min_max(
                pos2(inner.left(), inner.top() + 28.0),
                pos2(inner.right(), strip.top() - 14.0),
            );

            // Preview.
            painter.rect_filled(
                preview_area,
                CornerRadius::same(8),
                Color32::from_rgb(0x14, 0x14, 0x14),
            );
            if let Some(id) = preview_tex {
                let r = uc::contain_rect(preview_area.shrink(1.0), preview_dims.0, preview_dims.1);
                painter.image(
                    id,
                    r,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                wait_label(
                    &painter,
                    preview_area.center(),
                    tr!("shell.trim.loading"),
                    // The preview well is always near-black, so use the dark theme's grey
                    // (the light theme's grey would fall below 4.5:1 here).
                    theme::DARK.text_tertiary,
                );
            }
            painter.rect_stroke(
                preview_area,
                CornerRadius::same(8),
                Stroke::new(1.0, p.stroke),
                StrokeKind::Inside,
            );
            let shown = preview_time(active, start, end, playhead, dur);
            let tag = uc::fmt_tenths(secs(shown));
            let tg = painter.layout_no_wrap(tag, uc::font(12.0), Color32::WHITE);
            let tr = Rect::from_min_size(
                preview_area.left_bottom() + vec2(8.0, -8.0 - tg.size().y - 6.0),
                tg.size() + vec2(12.0, 6.0),
            );
            painter.rect_filled(
                tr,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(0, 0, 0, 170),
            );
            painter.galley(tr.min + vec2(6.0, 3.0), tg, Color32::WHITE);

            // Play / pause the kept part (Space).
            let pb = Rect::from_center_size(
                preview_area.right_bottom() + vec2(-8.0 - 18.0, -8.0 - 18.0),
                vec2(36.0, 36.0),
            );
            let presp = ui.interact(pb, ui.scope_id().with("trim_play"), Sense::click());
            play_id = Some(presp.id);
            let tip = if playing {
                tr!("shell.trim.pause")
            } else {
                tr!("shell.trim.play")
            };
            presp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
            crate::a11y::focus_ring(&presp);
            painter.circle_filled(
                pb.center(),
                18.0,
                Color32::from_rgba_unmultiplied(0, 0, 0, if presp.hovered() { 220 } else { 170 }),
            );
            theme::widgets::paint_icon(
                &painter,
                Rect::from_center_size(pb.center(), vec2(18.0, 18.0)),
                if playing { Icon::Pause } else { Icon::Play },
                Color32::WHITE,
            );
            if presp.on_hover_text(tip).clicked() && !busy {
                toggle_play = true;
            }

            // Filmstrip.
            painter.rect_filled(
                strip,
                CornerRadius::same(6),
                Color32::from_rgb(0x1e, 0x1e, 0x1e),
            );
            if !thumbs.is_empty() {
                let n = thumbs.len() as f32;
                let cell_w = strip.width() / n;
                for (i, (id, size)) in thumbs.iter().enumerate() {
                    let cell = Rect::from_min_size(
                        pos2(strip.left() + i as f32 * cell_w, strip.top()),
                        vec2(cell_w - 1.0, strip.height()),
                    );
                    let (u0, v0, u1, v1) = uc::cover_uv(
                        (size[0] as f32, size[1] as f32),
                        cell.width(),
                        cell.height(),
                    );
                    painter.image(
                        *id,
                        cell,
                        Rect::from_min_max(pos2(u0, v0), pos2(u1, v1)),
                        Color32::WHITE,
                    );
                }
            } else {
                // The strip is always dark grey: the dark theme's grey reads on it.
                wait_label(
                    &painter,
                    strip.center(),
                    tr!("shell.trim.reading"),
                    theme::DARK.text_tertiary,
                );
            }
            let xs = secs_to_x(start, strip.left(), strip.width(), dur);
            let xe = secs_to_x(end, strip.left(), strip.width(), dur);
            let dim = Color32::from_rgba_unmultiplied(0, 0, 0, 153);
            painter.rect_filled(
                Rect::from_min_max(strip.left_top(), pos2(xs, strip.bottom())),
                CornerRadius::ZERO,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(xe, strip.top()), strip.right_bottom()),
                CornerRadius::ZERO,
                dim,
            );
            // Selection top/bottom rails.
            painter.rect_filled(
                Rect::from_min_max(pos2(xs, strip.top()), pos2(xe, strip.top() + 2.0)),
                CornerRadius::ZERO,
                accent,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(xs, strip.bottom() - 2.0), pos2(xe, strip.bottom())),
                CornerRadius::ZERO,
                accent,
            );

            // Playhead.
            let px = secs_to_x(playhead.clamp(start, end), strip.left(), strip.width(), dur);
            painter.line_segment(
                [pos2(px, strip.top() - 3.0), pos2(px, strip.bottom() + 3.0)],
                Stroke::new(2.0, Color32::WHITE),
            );
            // The ends stick out past the frames: in the text color so they show on a
            // light window too.
            for (a, b) in [
                (strip.top() - 3.0, strip.top()),
                (strip.bottom(), strip.bottom() + 3.0),
            ] {
                painter.line_segment([pos2(px, a), pos2(px, b)], Stroke::new(2.0, p.text));
            }

            // Interaction: strip scrub, then handles on top.
            let scrub = ui.interact(
                strip,
                ui.scope_id().with("trim_scrub"),
                Sense::click_and_drag(),
            );
            if (scrub.clicked() || scrub.dragged())
                && dragging.is_none()
                && let Some(pos) = scrub.interact_pointer_pos()
            {
                playhead = x_to_secs(pos.x, strip.left(), strip.width(), dur).clamp(start, end);
                active = Handle::Playhead;
            }
            // Keyboard focus on the strip is the playhead's: the arrows move it, and the ring
            // goes around the playhead rather than the whole strip.
            scrub.widget_info(|| {
                egui::WidgetInfo::slider(true, playhead, tr!("shell.trim.playhead"))
            });
            if scrub.has_focus() {
                active = Handle::Playhead;
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        scrub.id,
                        egui::EventFilter {
                            horizontal_arrows: true,
                            ..Default::default()
                        },
                    )
                });
                let (dark, _) = theme::current(ui.ctx());
                painter.rect_stroke(
                    Rect::from_center_size(
                        pos2(px, strip.center().y),
                        vec2(10.0, strip.height() + 10.0),
                    ),
                    CornerRadius::same(4),
                    Stroke::new(2.0, theme::palette(dark).text),
                    StrokeKind::Outside,
                );
            }
            let mut ids = [scrub.id; 3];
            for (handle, x) in [(Handle::In, xs), (Handle::Out, xe)] {
                let hr = Rect::from_center_size(
                    pos2(x, strip.center().y),
                    vec2(HANDLE_W, strip.height()),
                );
                let hit = hr.expand2(vec2(6.0, 0.0));
                let resp = ui.interact(
                    hit,
                    ui.scope_id().with(("trim_handle", handle as u8)),
                    Sense::drag(),
                );
                ids[if handle == Handle::In { 0 } else { 2 }] = resp.id;
                // Keyboard: Tab focuses a handle and the arrows then move it (the arrow keys
                // act on `self.active`), instead of moving focus on.
                if resp.has_focus() {
                    active = handle;
                    ui.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            resp.id,
                            egui::EventFilter {
                                horizontal_arrows: true,
                                ..Default::default()
                            },
                        )
                    });
                }
                let at = if handle == Handle::In { start } else { end };
                let name = if handle == Handle::In {
                    tr!("shell.trim.start")
                } else {
                    tr!("shell.trim.end")
                };
                resp.widget_info(|| egui::WidgetInfo::slider(true, at, name));
                crate::a11y::focus_ring(&resp);
                let lit = resp.hovered() || resp.dragged();
                painter.rect_filled(
                    hr,
                    CornerRadius::same(3),
                    if lit {
                        accent.lerp_to_gamma(Color32::WHITE, 0.25)
                    } else {
                        accent
                    },
                );
                // Grip notch.
                painter.line_segment(
                    [
                        pos2(x, strip.center().y - 7.0),
                        pos2(x, strip.center().y + 7.0),
                    ],
                    Stroke::new(1.5, p.on_accent),
                );
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if resp.drag_started() {
                    dragging = Some(handle);
                    active = handle;
                }
                if resp.dragged()
                    && let Some(pos) = resp.interact_pointer_pos()
                {
                    let t = x_to_secs(pos.x, strip.left(), strip.width(), dur);
                    (start, end) = drag_handle(handle, t, start, end, dur);
                    playhead = playhead.clamp(start, end);
                }
                if resp.drag_stopped() {
                    dragging = None;
                }
            }

            focus_ids = Some(ids);

            // Key hint: keys in the secondary grey, what they do in the tertiary one.
            {
                let mut job = egui::text::LayoutJob::default();
                for (i, (k, what)) in trim_hint().iter().enumerate() {
                    if i > 0 {
                        job.append(
                            "  \u{b7}  ",
                            0.0,
                            egui::TextFormat::simple(uc::font(11.0), p.text_tertiary),
                        );
                    }
                    job.append(
                        k,
                        0.0,
                        egui::TextFormat::simple(theme::semibold(11.0), p.text_secondary),
                    );
                    job.append(
                        what,
                        4.0,
                        egui::TextFormat::simple(uc::font(11.0), p.text_tertiary),
                    );
                }
                job.wrap = egui::text::TextWrapping {
                    max_width: hint_row.width(),
                    max_rows: 1,
                    break_anywhere: true,
                    overflow_character: Some('\u{2026}'),
                };
                let g = painter.layout_job(job);
                let x = hint_row.center().x - g.size().x / 2.0;
                painter.galley(
                    pos2(x, hint_row.center().y - g.size().y / 2.0),
                    g,
                    p.text_tertiary,
                );
            }

            // Time labels.
            painter.text(
                labels.left_center(),
                Align2::LEFT_CENTER,
                uc::fmt_tenths(secs(start)),
                uc::font(12.0),
                p.text_tertiary,
            );
            painter.text(
                labels.center(),
                Align2::CENTER_CENTER,
                tr!("shell.trim.keep", t = uc::fmt_tenths(secs(end - start))),
                uc::font(12.0),
                p.text_secondary,
            );
            painter.text(
                labels.right_center(),
                Align2::RIGHT_CENTER,
                uc::fmt_tenths(secs(end)),
                uc::font(12.0),
                p.text_tertiary,
            );

            // Status / progress row, with the logo spinner in front while saving.
            let status_row = if busy {
                let spin = Rect::from_center_size(
                    status_row.left_center() + vec2(9.0, 0.0),
                    vec2(18.0, 18.0),
                );
                if crate::logo_anim::paint_spinner(&painter, spin) {
                    Rect::from_min_max(status_row.min + vec2(26.0, 0.0), status_row.max)
                } else {
                    status_row
                }
            } else {
                status_row
            };
            if let Some(pr) = progress {
                let bar = Rect::from_min_size(
                    status_row.left_center() + vec2(0.0, -2.0),
                    vec2(status_row.width() - 64.0, 4.0),
                );
                painter.rect_filled(
                    bar,
                    CornerRadius::same(2),
                    Color32::from_rgb(0x3a, 0x3a, 0x3a),
                );
                painter.rect_filled(
                    Rect::from_min_size(bar.min, vec2(bar.width() * pr, 4.0)),
                    CornerRadius::same(2),
                    accent,
                );
                painter.text(
                    status_row.right_center(),
                    Align2::RIGHT_CENTER,
                    format!("{}%", (pr * 100.0).round() as i32),
                    uc::font(12.0),
                    p.text_secondary,
                );
            } else if busy {
                // Waiting for the first progress report: indeterminate sweep.
                let bar = Rect::from_min_size(
                    status_row.left_center() + vec2(0.0, -2.0),
                    vec2(status_row.width(), 4.0),
                );
                painter.rect_filled(
                    bar,
                    CornerRadius::same(2),
                    Color32::from_rgb(0x3a, 0x3a, 0x3a),
                );
                let t = ((time * 0.8) % 1.0) as f32;
                let w = bar.width() * 0.25;
                let x0 = bar.left() + (bar.width() + w) * t - w;
                let seg = Rect::from_min_max(
                    pos2(x0.max(bar.left()), bar.top()),
                    pos2((x0 + w).min(bar.right()), bar.bottom()),
                );
                if seg.width() > 0.0 {
                    painter.rect_filled(seg, CornerRadius::same(2), accent);
                }
            } else if end - start > 30.0 {
                painter.text(
                    status_row.left_center(),
                    Align2::LEFT_CENTER,
                    tr!("shell.trim.gif_warning"),
                    uc::font(12.0),
                    p.text_tertiary,
                );
            }

            // Buttons.
            let w = (buttons.width() - 12.0) / 3.0;
            let cell = |i: f32| {
                Rect::from_min_size(
                    pos2(buttons.left() + i * (w + 6.0), buttons.top()),
                    vec2(w, 34.0),
                )
            };
            let (gif_kind, mp4_kind) = if prefer_gif {
                (uc::BtnKind::Accent, uc::BtnKind::Neutral)
            } else {
                (uc::BtnKind::Neutral, uc::BtnKind::Accent)
            };
            if uc::rect_button(
                ui,
                "discard",
                cell(0.0),
                tr!("shell.trim.discard"),
                uc::BtnKind::Neutral,
                !busy,
                p,
                accent,
            )
            .clicked()
            {
                ask_discard = true;
            }
            if uc::rect_button(
                ui,
                "gif",
                cell(1.0),
                tr!("shell.trim.save_gif"),
                gif_kind,
                !busy,
                p,
                accent,
            )
            .clicked()
            {
                save_gif = true;
            }
            if uc::rect_button(
                ui,
                "mp4",
                cell(2.0),
                tr!("shell.trim.save_mp4"),
                mp4_kind,
                !busy,
                p,
                accent,
            )
            .clicked()
            {
                save_mp4 = true;
            }
        });

        if self.playing.is_some() && (dragging.is_some() || (playhead - self.playhead).abs() > 1e-9)
        {
            self.playing = None;
        }
        self.start = start;
        self.end = end;
        self.playhead = playhead;
        if toggle_play {
            self.toggle_play();
        }
        self.active = active;
        self.dragging = dragging;
        self.focus_ids = focus_ids;
        self.play_id = play_id;
        self.wanted = secs(preview_time(
            self.active,
            self.start,
            self.end,
            self.playhead,
            self.dur,
        ));

        if ask_discard {
            self.prompt = Some(TrimPrompt::Discard);
        }
        if save_gif {
            self.save(shared, true);
        }
        if save_mp4 {
            self.save(shared, false);
        }

        let mut status = SurfaceStatus::Open;
        if let Some(prompt) = self.prompt {
            let (title, body) = prompt_text(prompt, prefers_gif(shared));
            let choices = prompt_choices(prompt);
            let n = choices.len() as f32;
            let btn_w = 132.0;
            let modal = egui::Modal::new(egui::Id::unique("trim_prompt")).show(ctx, |ui| {
                ui.set_width(btn_w * n + 8.0 * (n - 1.0));
                ui.label(
                    egui::RichText::new(title)
                        .font(theme::semibold(15.0))
                        .color(p.text),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(body)
                        .size(crate::theme::pt(ui.ctx(), 12.0))
                        .color(p.text_secondary),
                );
                ui.add_space(14.0);
                let mut picked = None;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (i, choice) in choices.iter().enumerate() {
                        let (label, kind) = match choice {
                            PromptChoice::KeepEditing => {
                                (tr!("shell.trim.keep_editing"), uc::BtnKind::Neutral)
                            }
                            PromptChoice::Discard if prompt == TrimPrompt::Discard => {
                                (tr!("shell.trim.discard"), uc::BtnKind::Danger)
                            }
                            PromptChoice::Discard => {
                                (tr!("shell.trim.discard"), uc::BtnKind::Neutral)
                            }
                            PromptChoice::SaveUntrimmed => {
                                (tr!("shell.trim.save_untrimmed"), uc::BtnKind::Accent)
                            }
                        };
                        let (r, _) = ui.allocate_exact_size(vec2(btn_w, 34.0), Sense::hover());
                        if uc::rect_button(ui, ("trim_prompt", i), r, label, kind, true, p, accent)
                            .clicked()
                        {
                            picked = Some(*choice);
                        }
                    }
                });
                picked
            });
            let picked = modal.inner;
            match picked {
                Some(PromptChoice::Discard) if prompt == TrimPrompt::Close => {
                    // Discard from the close prompt still goes through the usual confirm.
                    self.prompt = Some(TrimPrompt::Discard);
                }
                Some(PromptChoice::Discard) => {
                    // RecordCancel semantics here: the shell drops the untrimmed recording.
                    shared.outbox.push(Command::RecordCancel);
                    status = SurfaceStatus::Close;
                }
                Some(PromptChoice::SaveUntrimmed) => {
                    self.prompt = None;
                    if self.progress.is_none() {
                        let gif = prefers_gif(shared);
                        shared.outbox.push(untrimmed_done(self.dur, gif));
                        self.submitted = true;
                    }
                }
                Some(PromptChoice::KeepEditing) => self.prompt = None,
                None if modal.should_close() => self.prompt = None,
                None => {}
            }
        }
        status
    }
}

// ---------------------------------------------------------------------------------------
// ScrollHud
// ---------------------------------------------------------------------------------------

const SCROLL_W: f32 = 300.0;
const SCROLL_H: f32 = 98.0;

pub struct ScrollHud {
    frames: usize,
    width: u32,
    height: u32,
    scale: f32,
    rect: PxRect,
    esc_was_down: bool,
}

impl ScrollHud {
    pub fn new(region: PxRect) -> Self {
        let area = uc::area_of_rect(region);
        let size = (uc::px(SCROLL_W, area.scale), uc::px(SCROLL_H, area.scale));
        let rect = uc::hud_rect(region, size, area.work, uc::px(10.0, area.scale));
        Self {
            frames: 0,
            width: 0,
            height: 0,
            scale: area.scale,
            rect,
            esc_was_down: uc::async_key_down(uc::VK_ESCAPE),
        }
    }

    pub fn update(&mut self, frames: usize, width: u32, height: u32) {
        self.frames = frames;
        self.width = width;
        self.height = height;
    }
}

impl Surface for ScrollHud {
    fn title(&self) -> String {
        "StinkShot.ScrollHud".into()
    }

    fn reveal_when_painted(&self) -> bool {
        true
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(vec2(SCROLL_W, SCROLL_H))
            .with_position(pos2(
                uc::pts(self.rect.x, self.scale),
                uc::pts(self.rect.y, self.scale),
            ))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_drag_and_drop(false)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        uc::apply_hud_style(hwnd, self.rect, true, true);
        stinkshot_platform::window_util::exclude_from_capture_always(hwnd);
        // A solid panel: no hollow region (that is the recording frame's, which surrounds
        // the recorded area; here it would leave only a 4 px outline of the panel).
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let max_h = shared.config.capture.scroll_max_height;
        let progress = scroll_progress(self.height, max_h);
        let (frames, width, height) = (self.frames, self.width, self.height);
        let mut cancel = false;
        let mut stop = false;

        // Esc cancels even though this window never takes focus.
        let esc_down = uc::async_key_down(uc::VK_ESCAPE);
        if esc_down && !self.esc_was_down {
            cancel = true;
        }
        self.esc_was_down = esc_down;
        ctx.request_repaint_after(Duration::from_millis(100));

        uc::root_ui(ctx, p.flyout, |ui, rect| {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(10),
                Stroke::new(1.0, p.stroke),
                StrokeKind::Inside,
            );
            let inner = rect.shrink(12.0);
            let painter = ui.painter().clone();
            let spin = Rect::from_min_size(inner.left_top() + vec2(0.0, -1.0), vec2(18.0, 18.0));
            let text_x = if crate::logo_anim::paint_spinner(&painter, spin) {
                24.0
            } else {
                0.0
            };
            painter.text(
                inner.left_top() + vec2(text_x, 0.0),
                Align2::LEFT_TOP,
                tr!("shell.scroll.stitching", n = frames),
                uc::font_exact(13.0),
                p.text,
            );
            painter.text(
                inner.right_top(),
                Align2::RIGHT_TOP,
                uc::fmt_dims(width, height),
                uc::font_exact(13.0),
                p.text_tertiary,
            );
            let bar = Rect::from_min_size(
                pos2(inner.left(), inner.top() + 28.0),
                vec2(inner.width(), 4.0),
            );
            painter.rect_filled(
                bar,
                CornerRadius::same(2),
                Color32::from_rgb(0x3a, 0x3a, 0x3a),
            );
            painter.rect_filled(
                Rect::from_min_size(bar.min, vec2(bar.width() * progress, 4.0)),
                CornerRadius::same(2),
                accent,
            );
            let row_top = inner.bottom() - 32.0;
            let w = (inner.width() - 6.0) / 2.0;
            let b1 = Rect::from_min_size(pos2(inner.left(), row_top), vec2(w, 32.0));
            let b2 = Rect::from_min_size(pos2(inner.left() + w + 6.0, row_top), vec2(w, 32.0));
            if uc::rect_button(
                ui,
                "scroll_cancel",
                b1,
                tr!("shell.scroll.cancel"),
                uc::BtnKind::Neutral,
                true,
                p,
                accent,
            )
            .clicked()
            {
                cancel = true;
            }
            if uc::rect_button(
                ui,
                "scroll_stop",
                b2,
                tr!("shell.scroll.stop_here"),
                uc::BtnKind::Accent,
                true,
                p,
                accent,
            )
            .clicked()
            {
                stop = true;
            }
        });

        if cancel {
            shared.outbox.push(Command::ScrollCancel);
            return SurfaceStatus::Close;
        }
        if stop {
            shared.outbox.push(Command::ScrollStop);
            return SurfaceStatus::Close;
        }
        SurfaceStatus::Open
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn hud_toggle_tips() {
        assert_eq!(hud_toggle_tip("Microphone", true, true), "Microphone On");
        assert_eq!(hud_toggle_tip("Webcam", false, true), "Webcam Off");
        assert!(hud_toggle_tip("Microphone", false, false).contains("Settings > Recording"));
    }
    use super::*;

    #[test]
    fn trim_tab_walks_in_playhead_out() {
        // Nothing focused: Tab starts at In.
        assert_eq!(trim_tab_target(None, false, false), Some(0));
        assert_eq!(trim_tab_target(Some(0), true, false), Some(1));
        assert_eq!(trim_tab_target(Some(1), true, false), Some(2));
        // Past Out, egui moves on to the buttons.
        assert_eq!(trim_tab_target(Some(2), true, false), None);
        assert_eq!(trim_tab_target(Some(2), true, true), Some(1));
        assert_eq!(trim_tab_target(Some(1), true, true), Some(0));
        assert_eq!(trim_tab_target(Some(0), true, true), None);
        // A button has focus: plain egui order.
        assert_eq!(trim_tab_target(None, true, false), None);
    }

    #[test]
    fn i_and_o_mark_the_playhead() {
        assert_eq!(
            mark_at_playhead(Handle::In, 2.0, 0.0, 10.0, 10.0),
            (2.0, 10.0)
        );
        assert_eq!(
            mark_at_playhead(Handle::Out, 7.5, 2.0, 10.0, 10.0),
            (2.0, 7.5)
        );
        // Never closer than the minimum span.
        let (s, e) = mark_at_playhead(Handle::Out, 2.0, 2.0, 10.0, 10.0);
        assert_eq!(s, 2.0);
        assert!((e - (2.0 + min_keep(10.0))).abs() < 1e-9);
    }

    #[test]
    fn trim_hint_names_every_key() {
        let keys: Vec<&str> = trim_hint().iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["I", "O", "Arrows", "Shift+Arrows", "Space"]);
        assert_eq!(trim_hint()[3].1, "1 s");
    }

    #[test]
    fn countdown_digits() {
        let d = |ms| Duration::from_millis(ms);
        assert_eq!(countdown_number(3, d(0)), 3);
        assert_eq!(countdown_number(3, d(999)), 3);
        assert_eq!(countdown_number(3, d(1000)), 2);
        assert_eq!(countdown_number(3, d(2500)), 1);
        assert_eq!(countdown_number(3, d(3000)), 0);
        assert_eq!(countdown_number(3, d(9000)), 0);
        assert_eq!(countdown_number(0, d(0)), 0);
    }

    #[test]
    fn countdown_squash_hits_rest_and_peak() {
        assert_eq!(countdown_squash(0.0), 0.0);
        assert!((countdown_squash(0.12) - 1.0).abs() < 1e-3);
        assert!(countdown_squash(0.82).abs() < 1e-3);
        assert!(countdown_squash(0.99).abs() < 1e-3);
    }

    #[test]
    fn countdown_phase_wraps_each_second() {
        assert!((countdown_phase(Duration::from_millis(250)) - 0.25).abs() < 1e-3);
        assert!((countdown_phase(Duration::from_millis(1750)) - 0.75).abs() < 1e-3);
    }

    #[test]
    fn scroll_progress_clamps() {
        assert_eq!(scroll_progress(0, 30000), 0.0);
        assert!((scroll_progress(15000, 30000) - 0.5).abs() < 1e-6);
        assert_eq!(scroll_progress(40000, 30000), 1.0);
        assert_eq!(scroll_progress(100, 0), 0.0);
    }

    #[test]
    fn filmstrip_fills_the_strip() {
        // 520 px strip, 56 px tall, 16:9 -> ~100 px cells -> 6 thumbnails.
        assert_eq!(filmstrip_count(520.0, 56.0, 16.0 / 9.0), 6);
        assert_eq!(filmstrip_count(10.0, 56.0, 1.0), 3);
        assert_eq!(filmstrip_count(5000.0, 10.0, 1.0), 24);
    }

    #[test]
    fn time_x_mapping_roundtrips() {
        let (left, w, dur) = (20.0, 500.0, 38.3);
        assert_eq!(secs_to_x(0.0, left, w, dur), 20.0);
        assert_eq!(secs_to_x(dur, left, w, dur), 520.0);
        let t = x_to_secs(secs_to_x(12.5, left, w, dur), left, w, dur);
        assert!((t - 12.5).abs() < 1e-3);
        assert_eq!(x_to_secs(-100.0, left, w, dur), 0.0);
        assert_eq!(x_to_secs(9999.0, left, w, dur), dur);
        assert_eq!(x_to_secs(10.0, left, 0.0, dur), 0.0);
    }

    #[test]
    fn delay_countdown_sits_in_the_corner_and_cancels_the_delay() {
        let area = uc::MonArea {
            work: PxRect::new(1920, 0, 2560, 1400),
            scale: 1.5,
        };
        let c = Countdown::delayed_capture(5, area);
        let (side, margin) = (uc::px(COUNTDOWN_WIN, 1.5), uc::px(16.0, 1.5));
        assert_eq!(
            c.rect,
            PxRect::new(
                1920 + 2560 - side - margin,
                1400 - side - margin,
                side,
                side
            )
        );
        assert!(matches!((c.cancel)(), Command::DelayCancel));
        assert!(!c.finished());
        let r = Countdown::new(3, PxRect::new(0, 0, 800, 600));
        assert!(matches!((r.cancel)(), Command::RecordCancel));
    }

    #[test]
    fn handles_cannot_cross_or_leave_the_clip() {
        let dur = 10.0;
        // In handle stops short of the out handle by the minimum span.
        let (s, e) = drag_handle(Handle::In, 9.9, 1.0, 5.0, dur);
        assert!((s - 4.8).abs() < 1e-9 && e == 5.0);
        // Out handle stops past the in handle.
        let (s, e) = drag_handle(Handle::Out, 0.0, 2.0, 5.0, dur);
        assert_eq!(s, 2.0);
        assert!((e - 2.2).abs() < 1e-9);
        // Clamped to the clip bounds.
        assert_eq!(drag_handle(Handle::In, -3.0, 1.0, 5.0, dur), (0.0, 5.0));
        assert_eq!(drag_handle(Handle::Out, 99.0, 1.0, 5.0, dur), (1.0, 10.0));
        // Playhead drag leaves the range alone.
        assert_eq!(
            drag_handle(Handle::Playhead, 3.0, 1.0, 5.0, dur),
            (1.0, 5.0)
        );
    }

    #[test]
    fn tiny_clips_still_have_a_valid_span() {
        assert!((min_keep(0.3) - 0.15).abs() < 1e-9);
        let (s, e) = drag_handle(Handle::In, 0.3, 0.0, 0.3, 0.3);
        assert!(s <= e - 0.15 + 1e-9);
    }

    #[test]
    fn preview_follows_the_active_handle() {
        assert_eq!(preview_time(Handle::In, 3.2, 38.3, 10.0, 40.0), 3.2);
        assert!((preview_time(Handle::Out, 3.2, 38.3, 10.0, 40.0) - 38.25).abs() < 1e-9);
        assert_eq!(preview_time(Handle::Playhead, 3.2, 38.3, 1.0, 40.0), 3.2);
        assert_eq!(preview_time(Handle::Playhead, 3.2, 38.3, 20.0, 40.0), 20.0);
    }

    #[test]
    fn closing_the_trim_window_offers_save_untrimmed() {
        assert_eq!(
            prompt_choices(TrimPrompt::Close),
            &[
                PromptChoice::KeepEditing,
                PromptChoice::Discard,
                PromptChoice::SaveUntrimmed
            ]
        );
        assert!(!prompt_choices(TrimPrompt::Discard).contains(&PromptChoice::SaveUntrimmed));
        assert!(prompt_text(TrimPrompt::Close, true).1.contains("GIF"));
        assert!(prompt_text(TrimPrompt::Close, false).1.contains("MP4"));
        match untrimmed_done(12.5, true) {
            Command::TrimDone {
                start,
                end,
                as_gif,
                as_mp4,
            } => {
                assert_eq!(start, Duration::ZERO);
                assert_eq!(end, Duration::from_secs_f64(12.5));
                assert!(as_gif && !as_mp4);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            untrimmed_done(3.0, false),
            Command::TrimDone {
                as_gif: false,
                as_mp4: true,
                ..
            }
        ));
    }

    #[test]
    fn toggle_changes_are_reported_once() {
        let t = HudToggles {
            mic: true,
            system: true,
            webcam: false,
            overlays: true,
        };
        let mut hud = RecordHud {
            summary: String::new(),
            toggles: t,
            available: t,
            stop_key: String::new(),
            changed: false,
            status: None,
            scale: 1.0,
            rect: PxRect::new(0, 0, 1, 1),
        };
        assert_eq!(hud.take_toggle_changes(), None);
        hud.toggles.mic = false;
        hud.changed = true;
        let got = hud.take_toggle_changes();
        assert_eq!(got.map(|g| g.mic), Some(false));
        assert_eq!(hud.take_toggle_changes(), None);
    }
}

#[cfg(test)]
mod play_tests {
    use super::play_position;

    #[test]
    fn preview_loops_inside_the_kept_part() {
        assert!((play_position(2.0, 0.5, 2.0, 5.0) - 2.5).abs() < 1e-9);
        // Past the out point it wraps to the in point.
        assert!((play_position(4.0, 1.5, 2.0, 5.0) - 2.5).abs() < 1e-9);
        // A playhead outside the kept part starts from its edge.
        assert!((play_position(0.0, 0.0, 2.0, 5.0) - 2.0).abs() < 1e-9);
    }
}
