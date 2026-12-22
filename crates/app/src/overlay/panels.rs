//! Shared look for the overlay's floating panels (Codes and Text, Beautify, the color
//! picker): flyout frame, header with a close button, text chips for small choices.

use egui::{Align2, Color32, Frame, Margin, Pos2, Rect, RichText, Sense, Vec2};

use crate::l10n::tr;
use crate::theme::{self, Palette};

/// Where a panel of `size` opened from the action bar goes, as a position and its pivot. Under
/// the bar, right edges aligned; where that would cover the selection or run off the monitor,
/// beside them; with no room there either, over what is behind it.
pub fn spot(screen: Rect, sel: Rect, tool: Rect, act: Rect, size: Vec2) -> (Pos2, Align2) {
    const GAP: f32 = 8.0;
    let inner = screen.shrink(GAP);
    let right = act.right().max(inner.left() + size.x).min(inner.right());
    let under = act.bottom() + GAP;
    let below = (Pos2::new(right, under), Align2::RIGHT_TOP);
    // Beside everything: level with the bar, reaching away from it along the selection.
    let taken = sel.union(tool).union(act);
    let (level, away) = if act.center().y > sel.center().y {
        let y = act.bottom().min(inner.bottom()).max(inner.top() + size.y);
        (y, egui::Align::Max)
    } else {
        let y = act.top().min(inner.bottom() - size.y).max(inner.top());
        (y, egui::Align::Min)
    };
    let spots = [
        below,
        (Pos2::new(sel.right() + GAP, under), Align2::LEFT_TOP),
        (Pos2::new(sel.left() - GAP, under), Align2::RIGHT_TOP),
        (
            Pos2::new(taken.right() + GAP, level),
            Align2([egui::Align::Min, away]),
        ),
        (
            Pos2::new(taken.left() - GAP, level),
            Align2([egui::Align::Max, away]),
        ),
    ];
    let free = |(pos, pivot): &(Pos2, Align2)| {
        let r = pivot.anchor_size(*pos, size);
        inner.expand(0.5).contains_rect(r) && [sel, tool, act].iter().all(|o| !o.intersects(r))
    };
    if let Some(s) = spots.into_iter().find(free) {
        s
    } else if under + size.y <= screen.bottom() {
        below
    } else {
        (Pos2::new(right, act.top() - GAP), Align2::RIGHT_BOTTOM)
    }
}

pub fn panel_frame(pal: &Palette) -> Frame {
    Frame::NONE
        .fill(pal.flyout.gamma_multiply(0.97))
        .stroke(egui::Stroke::new(1.0, pal.stroke))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(12, 10))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(115),
        })
}

/// Title on the left, a close glyph on the right. True when close was clicked.
pub fn header(ui: &mut egui::Ui, title: &str, pal: &Palette) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title)
                .font(theme::semibold(13.0))
                .color(pal.text),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = close_button(ui, pal);
        });
    });
    close
}

/// The 22 px close glyph of a panel header. True when clicked.
pub fn close_button(ui: &mut egui::Ui, pal: &Palette) -> bool {
    let (r, resp, hover) =
        theme::widgets::small_button(ui, Vec2::splat(22.0), tr!("overlay.close"), None);
    theme::widgets::paint_icon(
        ui.painter(),
        r.shrink(4.0),
        theme::Icon::Close,
        pal.text_secondary.lerp_to_gamma(pal.text, hover),
    );
    resp.on_hover_text(tr!("overlay.close")).clicked()
}

/// Open Windows Settings > Time & language > Language & region, where OCR languages are
/// added. Off the UI thread; a failure is only logged.
pub fn open_language_settings() {
    let spawned = std::thread::Builder::new()
        .name("open-language-settings".into())
        .spawn(|| {
            let uri = std::path::Path::new("ms-settings:regionlanguage");
            if let Err(e) = stinkshot_platform::system::open_path(uri) {
                log::warn!("open language settings: {e:#}");
            }
        });
    if let Err(e) = spawned {
        log::warn!("open language settings: {e}");
    }
}

/// A text link ("Add Language"): accent text, underlined on hover. True when clicked.
pub fn link(ui: &mut egui::Ui, text: &str) -> bool {
    let (dark, accent) = theme::current(ui.ctx());
    let ink = theme::accent_fg(accent, dark);
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(crate::theme::pt(ui.ctx(), 12.5)),
        ink,
    );
    let (r, resp, _) =
        theme::widgets::small_button(ui, galley.size() + Vec2::new(0.0, 4.0), text, None);
    let top = Pos2::new(r.left(), r.center().y - galley.size().y / 2.0);
    if resp.hovered() {
        let y = top.y + galley.size().y;
        ui.painter().line_segment(
            [Pos2::new(r.left(), y), Pos2::new(r.right(), y)],
            egui::Stroke::new(1.0, ink),
        );
    }
    ui.painter().galley(top, galley, ink);
    resp.clicked()
}

/// A small selectable text chip (segmented choices).
pub fn chip(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let (dark, accent) = theme::current(ui.ctx());
    let pal = theme::palette(dark);
    let font = egui::FontId::proportional(crate::theme::pt(ui.ctx(), 12.5));
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, pal.text);
    let size = Vec2::new(galley.size().x + 18.0, 26.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, selected, label)
    });
    let bg = if selected {
        theme::accent_soft(accent, 70)
    } else if resp.hovered() {
        theme::subtle_fill(dark, 1)
    } else {
        theme::subtle_fill(dark, 1).gamma_multiply(0.5)
    };
    ui.painter().rect_filled(r, 6.0, bg);
    if selected {
        ui.painter().rect_stroke(
            r,
            6.0,
            egui::Stroke::new(1.0, theme::accent_soft(accent, 150)),
            egui::StrokeKind::Inside,
        );
    }
    let ink = if !ui.is_enabled() {
        pal.text_tertiary
    } else if selected {
        theme::accent_fg(accent, dark)
    } else {
        pal.text
    };
    ui.painter()
        .galley(r.center() - galley.size() / 2.0, galley, ink);
    if resp.hovered() && ui.is_enabled() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Section caption (sentence case is not used: these are labels).
pub fn caption(ui: &mut egui::Ui, text: &str, pal: &Palette) {
    ui.label(
        RichText::new(text)
            .size(crate::theme::pt(ui.ctx(), 12.0))
            .color(pal.text_secondary),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        min: Pos2::ZERO,
        max: Pos2::new(1280.0, 800.0),
    };

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
    }

    fn placed(sel: Rect, tool: Rect, act: Rect, size: Vec2) -> Rect {
        let (pos, pivot) = spot(SCREEN, sel, tool, act, size);
        let r = pivot.anchor_size(pos, size);
        assert!(SCREEN.contains_rect(r), "{r:?} is off the monitor");
        r
    }

    #[test]
    fn a_panel_opens_under_the_bar_when_there_is_room() {
        let (sel, tool) = (
            rect(500.0, 50.0, 400.0, 200.0),
            rect(500.0, 258.0, 600.0, 40.0),
        );
        let act = rect(500.0, 306.0, 400.0, 40.0);
        let r = placed(sel, tool, act, Vec2::new(350.0, 400.0));
        assert_eq!((r.right(), r.top()), (act.right(), act.bottom() + 8.0));
    }

    #[test]
    fn a_tall_panel_goes_beside_the_capture() {
        let size = Vec2::new(350.0, 546.0);
        let wide = |x: f32| {
            let sel = rect(x, 40.0, 690.0, 434.0);
            let tool = rect(x, 482.0, 840.0, 45.0);
            let act = rect(x, 535.0, 520.0, 45.0);
            (sel, tool, act, placed(sel, tool, act, size))
        };
        for (sel, tool, act, r) in [wide(46.0), wide(430.0)] {
            assert!(
                !r.intersects(sel) && !r.intersects(tool) && !r.intersects(act),
                "{r:?}"
            );
            assert_eq!(r.bottom(), act.bottom());
        }
    }

    #[test]
    fn a_bar_above_the_capture_does_not_put_the_panel_over_it() {
        let (sel, tool) = (
            rect(100.0, 480.0, 430.0, 215.0),
            rect(100.0, 380.0, 840.0, 45.0),
        );
        let act = rect(100.0, 430.0, 520.0, 45.0);
        let r = placed(sel, tool, act, Vec2::new(330.0, 188.0));
        assert!(!r.intersects(sel) && !r.intersects(tool), "{r:?}");
        assert_eq!(
            r.left_top(),
            Pos2::new(sel.right() + 8.0, act.bottom() + 8.0)
        );
    }

    #[test]
    fn a_capture_of_the_whole_monitor_is_covered_as_little_as_before() {
        let act = rect(700.0, 747.0, 520.0, 45.0);
        let tool = rect(380.0, 694.0, 840.0, 45.0);
        let r = placed(SCREEN, tool, act, Vec2::new(350.0, 546.0));
        assert_eq!((r.right(), r.bottom()), (act.right(), act.top() - 8.0));
    }
}
