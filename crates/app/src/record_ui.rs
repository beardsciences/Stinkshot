//! Recording and scrolling HUDs (docs/design/Recording.dc.html, Pin.dc.html):
//! - `Countdown`: the spinning logo (the About loop, one turn per 3 s) squashing on each second with the digit on it, centered on the region (a plain 3-2-1 disc until the logo frames exist); the shell polls `finished()`;
//!   Esc cancels (pushes `Command::RecordCancel`).
//! - `RecordFrame`: dashed red border around the region, click-through, excluded from capture.
//! - `RecordHud`: bar under (or above, if no room) the region: red dot, elapsed, pause/resume,
//!   mic, system audio, webcam, clicks/keys toggles, Stop. Excluded from capture. Toggle
//!   changes are read by the shell each frame via `take_toggle_changes`.
//! - `TrimWindow` (`trim.rs`): what is kept of the recording, and Save GIF / Save MP4 / Discard.
//! - `ScrollHud`: "Stitching frame N", W x H, progress, Cancel / Stop here.
//!
//! Countdown, RecordFrame and ScrollHud-free areas rely on transparent windows: the shell's
//! `App::clear_color` must be fully transparent for these viewports. All of them are put on
//! screen only once frames are on them (`Surface::reveal_when_painted`): shown earlier, a
//! window is a white box until DWM picks up its first present. Where the GPU gives windows
//! no transparency at all (`gpu::transparent_windows`), the countdown is an opaque disc in a
//! window cut to its shape and the recording frame a hollow window.

use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, Key, Layout, Rect, Sense, Shape, Stroke, StrokeKind, Ui,
    UiBuilder, pos2, vec2,
};
use stinkshot_core::PxRect;
use stinkshot_platform::Hwnd;
use stinkshot_record::Status;

use crate::l10n::tr;
use crate::state::{Command, Shared, Surface, SurfaceStatus};
use crate::theme::{self, Icon};
use crate::toast::ui_common as uc;

mod keep;
mod trim;

pub use trim::TrimWindow;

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

    /// Switch the Microphone toggle back off (opening it mid-recording failed).
    pub fn set_mic_off(&mut self) {
        self.toggles.mic = false;
    }

    /// Some(new) if the user changed a toggle since the last call.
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
        // Only what is meant to be recorded counts.
        let lost = self.status.as_ref().and_then(|s| {
            if s.mic_lost && self.toggles.mic {
                Some(tr!("shell.hud.mic_lost"))
            } else if s.system_audio_lost && self.toggles.system {
                Some(tr!("shell.hud.system_lost"))
            } else {
                None
            }
        });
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
            let (text, col): (String, Color32) = match (&error, lost) {
                // The shell logs the details and explains them in a toast as it stops.
                (Some(_), _) => (tr!("shell.hud.problem").to_string(), p.danger),
                (None, Some(lost)) => (lost.to_string(), p.danger),
                (None, None) if dropped == 1 => (
                    tr!("shell.hud.dropped_one", summary = summary),
                    p.text_secondary,
                ),
                (None, None) if dropped > 0 => (
                    tr!("shell.hud.dropped", summary = summary, n = dropped),
                    p.text_secondary,
                ),
                (None, None) => (summary, p.text_secondary),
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
