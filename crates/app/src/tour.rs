//! First-run tour: three short, skippable steps (hotkeys and the tray, privacy and where
//! captures go, things to try).
//! The shell opens it once, on a plain launch while `general.tour_seen` is false; closing it
//! any way (Done, Skip, Esc, the close box) sets the flag. Settings > About > Show Tour opens it
//! again.

use std::time::Duration;

use egui::{CornerRadius, RichText, UiBuilder, pos2, vec2};
use stinkshot_core::config::Config;
use stinkshot_platform::Hwnd;

use crate::actions::Action;
use crate::l10n::{lookup, tr};
use crate::state::{Command, Shared, Surface, SurfaceStatus};
use crate::theme::{self, Icon, widgets};
use crate::toast::ui_common as uc;

/// Which global hotkeys the first step lists (the rest are in Help).
const STEP_ACTIONS: [Action; 4] = [
    Action::Region,
    Action::Window,
    Action::Fullscreen,
    Action::Record,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Hotkeys,
    Privacy,
    Try,
}

const STEPS: [Step; 3] = [Step::Hotkeys, Step::Privacy, Step::Try];

impl Step {
    fn icon(self) -> Icon {
        match self {
            Step::Hotkeys => Icon::Rect,
            Step::Privacy => Icon::Shield,
            Step::Try => Icon::Clicks,
        }
    }
    fn title(self) -> &'static str {
        match self {
            Step::Hotkeys => tr!("shell.tour.hotkeys.title"),
            Step::Privacy => tr!("shell.tour.privacy.title"),
            Step::Try => tr!("shell.tour.try.title"),
        }
    }
}

/// A hotkey for display, or "Not Set".
fn key_or_unset(binding: &str) -> String {
    let k = crate::hotkeys::display(binding);
    if k.is_empty() {
        tr!("shell.hotkey.not_set").to_string()
    } else {
        k
    }
}

/// The step body for this config.
fn body(step: Step, cfg: &Config) -> String {
    match step {
        Step::Hotkeys => {
            let key = crate::hotkeys::display(&cfg.hotkeys.region);
            if key.is_empty() {
                tr!("shell.tour.hotkeys.body_unset").into()
            } else {
                tr!("shell.tour.hotkeys.body", key = key)
            }
        }
        // The title and the rows say it all.
        Step::Privacy | Step::Try => String::new(),
    }
}

/// Extra (key, label) rows under the body: the main hotkeys and tray clicks, the privacy
/// facts with the captures folder, or things to try with their keys.
fn detail_rows(step: Step, cfg: &Config) -> Vec<(String, String)> {
    let pair = |k: &'static str, v: &'static str| (lookup(k).to_string(), lookup(v).to_string());
    match step {
        Step::Hotkeys => STEP_ACTIONS
            .iter()
            .map(|a| (key_or_unset(a.hotkey(&cfg.hotkeys)), a.label().to_string()))
            .chain([
                pair("shell.tour.tray.dbl", "settings.help.tray.dbl.what"),
                pair("shell.tour.tray.right", "settings.help.tray.right.what"),
            ])
            .collect(),
        Step::Privacy => vec![
            (
                tr!("shell.tour.privacy.captures").to_string(),
                cfg.history_folder().display().to_string(),
            ),
            pair(
                "shell.tour.privacy.updates",
                "shell.tour.privacy.updates.what",
            ),
        ],
        Step::Try => {
            let history_key = if cfg.hotkeys.open_history.is_empty() {
                tr!("shell.tour.tray.dbl").to_string()
            } else {
                key_or_unset(&cfg.hotkeys.open_history)
            };
            vec![
                (
                    tr!("shell.tour.try.wheel").to_string(),
                    tr!("shell.tour.try.pick").to_string(),
                ),
                (
                    key_or_unset(&cfg.hotkeys.scrolling),
                    tr!("shell.tour.try.scroll").to_string(),
                ),
                (
                    crate::overlay::keys::FIND_SENSITIVE.label.to_string(),
                    tr!("shell.tour.try.sensitive").to_string(),
                ),
                (history_key, tr!("shell.tour.try.history").to_string()),
            ]
        }
    }
}

/// The tour logo's entrance at `t` seconds: (scale, squash). Pops in with an overshoot over
/// 0.45 s, then one squash that springs back.
fn logo_entrance(t: f32) -> (f32, f32) {
    let ease_out_back = |x: f32| {
        let (c, x) = (1.70158, x.clamp(0.0, 1.0) - 1.0);
        1.0 + (c + 1.0) * x * x * x + c * x * x
    };
    let scale = ease_out_back(t / 0.45);
    let p = ((t - 0.45) / 0.9).clamp(0.0, 1.0);
    let k = if t < 0.45 {
        0.0
    } else if p < 0.12 {
        p / 0.12
    } else {
        let q = (p - 0.12) / 0.88;
        let e = if q >= 1.0 {
            1.0
        } else {
            2f32.powf(-10.0 * q) * ((q * 10.0 - 0.75) * std::f32::consts::TAU / 3.0).sin() + 1.0
        };
        1.0 - e
    };
    (scale, k)
}

/// Client size of the tour window at 100% Text size, in points.
const TOUR_SIZE: egui::Vec2 = vec2(560.0, 450.0);

/// The tour window's size on `place`: larger with the Windows Text size, never larger than
/// the screen (the text scrolls then).
fn tour_size(place: &uc::Placement, text_scale: f32) -> egui::Vec2 {
    let grow = (text_scale - 1.0).max(0.0);
    place.fit(TOUR_SIZE + vec2(260.0, 300.0) * grow, TOUR_SIZE * 0.8)
}

pub struct TourWindow {
    step: usize,
    done: bool,
    /// First frame shown: the logo's bounce-in on the first step.
    shown: Option<std::time::Instant>,
    place: uc::Placement,
}

impl TourWindow {
    pub fn new() -> Self {
        Self {
            step: 0,
            done: false,
            shown: None,
            place: uc::Placement::under_cursor(),
        }
    }

    /// Opened on step `step` (0-based), for offscreen renders.
    #[cfg(test)]
    pub fn at_step(step: usize) -> Self {
        Self {
            step: step.min(STEPS.len() - 1),
            done: false,
            shown: None,
            place: uc::Placement::under_cursor(),
        }
    }

    #[cfg(test)]
    pub fn size(&self) -> egui::Vec2 {
        tour_size(&self.place, theme::text_scale_now())
    }
}

impl Surface for TourWindow {
    fn title(&self) -> String {
        tr!("shell.tour.window_title").into()
    }

    /// The title is translated: a language change renames the window, not replaces it.
    fn viewport_key(&self) -> String {
        "StinkShot.Tour".into()
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        let size = tour_size(&self.place, theme::text_scale_now());
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(size)
            .with_position(self.place.open_pos(size))
            .with_resizable(false)
            .with_maximize_button(false)
            .with_minimize_button(false)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        self.place.center(hwnd);
        stinkshot_platform::window_util::force_foreground(hwnd);
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let step = STEPS[self.step.min(STEPS.len() - 1)];
        let last = self.step + 1 >= STEPS.len();
        let mut close = ctx.input(|i| i.viewport().close_requested())
            || ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let (mut next, mut back, mut help, mut try_capture) = (false, false, false, false);
        // Enter is the accent button: Next, and Try a Capture on the last step (where the
        // right arrow has nowhere to go).
        // (A button with keyboard focus takes Enter itself.)
        let free = ctx.memory(|m| m.focused().is_none());
        let enter = free && ctx.input(|i| i.key_pressed(egui::Key::Enter));
        // The arrows too: with a button focused they walk between the buttons.
        let right = free && ctx.input(|i| i.key_pressed(egui::Key::ArrowRight));
        let left = free && ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft));
        if !last && (enter || right) {
            next = true;
        }
        if last && enter {
            try_capture = true;
        }
        if left {
            back = true;
        }

        // The bounce starts once the logo is ready (a cold cache renders it first).
        let logo_ready = self.step == 0 && crate::logo_anim::orb_at(ctx, 0.0).is_some();
        let shown = if logo_ready {
            *self.shown.get_or_insert_with(std::time::Instant::now)
        } else {
            std::time::Instant::now()
        };
        uc::root_ui(ctx, p.bg, |ui, rect| {
            let area = rect.shrink2(vec2(32.0, 28.0));
            // Step dots, top right.
            for i in 0..STEPS.len() {
                let c = pos2(
                    area.right() - (STEPS.len() - 1 - i) as f32 * 14.0 - 4.0,
                    area.top() + 10.0,
                );
                let col = if i == self.step {
                    accent
                } else {
                    p.text_tertiary.gamma_multiply(0.55)
                };
                ui.painter().circle_filled(c, 4.0, col);
            }
            // First step: the logo bounces in where the step icon goes, then turns slowly.
            let t = shown.elapsed().as_secs_f32();
            let orb = (self.step == 0)
                .then(|| {
                    crate::logo_anim::orb_at(
                        ui.ctx(),
                        6.0 / crate::logo_anim::FRAMES as f64 + t as f64 / 12.0,
                    )
                })
                .flatten();
            if let Some(tex) = orb {
                let (scale, k) = if crate::logo_anim::animations_on() {
                    logo_entrance(t)
                } else {
                    (1.0, 0.0)
                };
                let side = 64.0 * scale;
                let c = area.min + vec2(18.0, 16.0 + 3.0 * k);
                ui.painter().image(
                    tex,
                    egui::Rect::from_center_size(
                        c,
                        vec2(side * (1.0 + 0.16 * k), side * (1.0 - 0.14 * k)),
                    ),
                    egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
                if crate::logo_anim::animations_on() {
                    // The bounce at full rate, then half: the slow turn looks the same.
                    let ms = if t < 1.5 { 16 } else { 33 };
                    crate::logo_anim::request_frame(ui.ctx(), Duration::from_millis(ms));
                }
            } else {
                widgets::paint_icon(
                    ui.painter(),
                    egui::Rect::from_min_size(area.min, vec2(36.0, 36.0)),
                    step.icon(),
                    accent,
                );
            }
            let bar = egui::Rect::from_min_max(pos2(area.left(), area.bottom() - 34.0), area.max);
            let content = egui::Rect::from_min_max(
                area.min + vec2(0.0, 52.0),
                pos2(area.right(), bar.top() - 8.0),
            );
            ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(self.step)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        ui.label(
                            RichText::new(step.title())
                                .font(theme::semibold(22.0))
                                .color(p.text),
                        );
                        let body = body(step, &shared.config);
                        if !body.is_empty() {
                            ui.label(
                                RichText::new(body)
                                    .size(crate::theme::pt(ui.ctx(), 14.0))
                                    .color(p.text_secondary),
                            );
                        }
                        let rows = detail_rows(step, &shared.config);
                        if !rows.is_empty() {
                            ui.add_space(4.0);
                            egui::Frame::new()
                                .fill(p.card)
                                .stroke(egui::Stroke::new(1.0, p.stroke))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(16, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    // Rows sized to the text, not to a button: the first step's six
                                    // rows otherwise crowd the buttons below.
                                    ui.spacing_mut().interact_size.y = 24.0;
                                    // The key column fits the widest key (translations run longer),
                                    // at least 150, and measured over every step so the names line up across steps.
                                    let key_w = STEPS
                                        .iter()
                                        .flat_map(|s| detail_rows(*s, &shared.config))
                                        .map(|(k, _)| {
                                            ui.fonts_mut(|f| {
                                                f.layout_no_wrap(
                                                    k.clone(),
                                                    theme::semibold(13.0),
                                                    p.text,
                                                )
                                                .size()
                                                .x
                                            })
                                        })
                                        .fold(150.0_f32, f32::max)
                                        .min(240.0 * theme::text_scale_now().max(1.0))
                                        + 12.0;
                                    for (k, v) in &rows {
                                        ui.horizontal(|ui| {
                                            if v.is_empty() {
                                                ui.label(
                                                    RichText::new(k)
                                                        .size(crate::theme::pt(ui.ctx(), 13.0))
                                                        .color(p.text),
                                                );
                                            } else {
                                                // A real label (screen readers read the key).
                                                ui.allocate_ui_with_layout(
                                                    vec2(key_w, 20.0),
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.set_min_width(key_w);
                                                        ui.label(
                                                            RichText::new(k)
                                                                .font(theme::semibold(13.0))
                                                                .color(p.text),
                                                        );
                                                    },
                                                );
                                                // Wraps inside the card (a long folder path).
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(v)
                                                            .size(crate::theme::pt(ui.ctx(), 13.0))
                                                            .color(p.text_secondary),
                                                    )
                                                    .wrap(),
                                                );
                                            }
                                        });
                                    }
                                });
                        }
                    });
            });

            // Buttons, bottom row.
            ui.scope_builder(UiBuilder::new().max_rect(bar), |ui| {
                ui.horizontal_centered(|ui| {
                    if !last && widgets::button(ui, tr!("shell.tour.skip")).clicked() {
                        close = true;
                    }
                    if last && widgets::button(ui, tr!("shell.tour.open_help")).clicked() {
                        help = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // The last step offers a first capture as its main action (Enter);
                        // Done just closes.
                        if last {
                            if widgets::accent_button(ui, tr!("shell.tour.try_capture")).clicked() {
                                try_capture = true;
                            }
                            if widgets::button(ui, tr!("shell.tour.done")).clicked() {
                                next = true;
                            }
                        } else if widgets::accent_button(ui, tr!("shell.tour.next")).clicked() {
                            next = true;
                        }
                        if self.step > 0 && widgets::button(ui, tr!("shell.tour.back")).clicked() {
                            back = true;
                        }
                    });
                });
            });
        });

        // Screen readers hear each step as it opens.
        crate::a11y::live_status(ctx, || {
            let mut lines = vec![step.title().to_string(), body(step, &shared.config)];
            lines.retain(|l| !l.is_empty());
            for (k, v) in detail_rows(step, &shared.config) {
                lines.push(format!("{k}: {v}"));
            }
            lines.join(". ")
        });

        if back && self.step > 0 {
            self.step -= 1;
        } else if next {
            if last {
                close = true;
            } else {
                self.step += 1;
            }
        }
        if help {
            shared
                .outbox
                .push(Command::OpenSettingsAt(crate::settings_ui::Section::Help));
            close = true;
        }
        if try_capture {
            shared.outbox.push(Command::CaptureRegion);
            close = true;
        }
        if close && !self.done {
            self.done = true;
            if !shared.config.general.tour_seen {
                shared.config.general.tour_seen = true;
                shared.config_dirty = true;
            }
        }
        // Keep the dots and hover states fresh without spinning.
        ctx.request_repaint_after(Duration::from_secs(1));
        if close {
            SurfaceStatus::Close
        } else {
            SurfaceStatus::Open
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_steps_with_the_privacy_promise() {
        assert_eq!(STEPS.len(), 3);
        assert!(
            STEPS
                .iter()
                .any(|s| s.title() == "Your Captures Never Leave Your PC")
        );
    }

    #[test]
    fn hotkey_step_names_the_region_key_or_says_how_to_set_one() {
        let mut cfg = Config::default();
        cfg.hotkeys.region = "PrintScreen".into();
        assert!(body(Step::Hotkeys, &cfg).contains("Press Print Screen"));
        cfg.hotkeys.region.clear();
        assert_eq!(
            body(Step::Hotkeys, &cfg),
            tr!("shell.tour.hotkeys.body_unset")
        );
        let rows = detail_rows(Step::Hotkeys, &cfg);
        // The main hotkeys, then the tray's double- and right-click.
        assert_eq!(rows.len(), STEP_ACTIONS.len() + 2);
        assert_eq!(rows[4].1, tr!("settings.help.tray.dbl.what"));
        assert_eq!(
            rows[0],
            (
                tr!("shell.hotkey.not_set").into(),
                Action::Region.label().into()
            )
        );
    }

    #[test]
    fn privacy_step_shows_the_captures_folder() {
        let cfg = Config::default();
        let rows = detail_rows(Step::Privacy, &cfg);
        // Only the captures folder and the update check.
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, cfg.history_folder().display().to_string());
        assert_eq!(rows[1].0, tr!("shell.tour.privacy.updates"));
    }

    #[test]
    fn things_to_try_use_the_live_keys() {
        let mut cfg = Config::default();
        let rows = detail_rows(Step::Try, &cfg);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].0, "Ctrl+Alt+S");
        assert_eq!(rows[2].0, "Ctrl+R");
        assert_eq!(rows[3].0, tr!("shell.tour.tray.dbl"));
        cfg.hotkeys.scrolling.clear();
        cfg.hotkeys.open_history = "Control+Alt+KeyH".into();
        let rows = detail_rows(Step::Try, &cfg);
        assert_eq!(rows[1].0, tr!("shell.hotkey.not_set"));
        assert_eq!(rows[3].0, "Ctrl+Alt+H");
    }

    #[test]
    fn bodies_are_short() {
        let cfg = Config::default();
        for s in STEPS {
            assert!(body(s, &cfg).len() <= 70, "{s:?}");
        }
    }

    #[test]
    fn tour_is_unseen_by_default() {
        assert!(!Config::default().general.tour_seen);
    }
}
