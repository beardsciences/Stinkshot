//! Shared look for the overlay's floating panels (Codes and Text, Beautify, the color
//! picker): flyout frame, header with a close button, text chips for small choices.

use egui::{Color32, Frame, Margin, Pos2, RichText, Sense, Vec2};

use crate::l10n::tr;
use crate::theme::{self, Palette};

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
