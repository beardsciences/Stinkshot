//! Beautify panel (F): padding, background (solid, gradient, blurred capture), rounded
//! corners, shadow and canvas aspect for sharing. A small live preview shows the result; the
//! frame is applied to the flattened image when copying, saving or pinning (never to Copy
//! Text), on the finishing worker. Settings are remembered in `[editor.beautify]`.

use egui::{Align2, Area, RichText};
use stinkshot_core::beautify::{self, Aspect, BackgroundKind, Beautify};
use stinkshot_core::config::parse_hex_color;

use super::panels;
use super::*;
use crate::theme::Palette;

/// Preview size limit, egui points (also px of the source thumbnail).
const PREVIEW_W: u32 = 296;
const PREVIEW_H: u32 = 170;
const PANEL_W: f32 = 320.0;
/// Side of a background swatch.
const SWATCH: f32 = 26.0;

#[derive(Clone, Debug, PartialEq)]
pub enum BeautifyAction {
    Set(Beautify),
    Close,
}

/// Source thumbnail of the capture and the preview built from it.
pub struct Preview {
    /// Base the thumbnail came from, and the doc it showed (None = unannotated base).
    base: Arc<Rgba>,
    doc: Option<Doc>,
    thumb: Rgba,
    /// Thumbnail px per capture px.
    k: f32,
    /// Size of the capture the frame is for (the fit is judged at full size).
    full: (u32, u32),
    shown: Option<(Beautify, egui::TextureHandle)>,
}

/// One line under the Aspect chips when the frame does not fully fit (`beautify::fit`).
pub fn fit_note(fit: beautify::Fit, aspect: Aspect) -> Option<String> {
    match fit {
        beautify::Fit::Full => None,
        beautify::Fit::PaddingOnly => Some(tr!(
            "overlay.beautify.padding_only",
            aspect = aspect_label(aspect)
        )),
        beautify::Fit::Unframed => Some(tr!("overlay.beautify.unframed").to_string()),
    }
}

/// Aspect chip text; only "Free" is a word.
fn aspect_label(a: Aspect) -> &'static str {
    match a {
        Aspect::Free => tr!("overlay.beautify.aspect_free"),
        _ => a.label(),
    }
}

/// The panel's result: changing any control (not just the Apply on Export toggle) turns
/// applying on, so no control is ever inert.
pub fn auto_apply(before: &Beautify, mut after: Beautify) -> Beautify {
    let same_controls = Beautify {
        enabled: before.enabled,
        ..after.clone()
    } == *before;
    if !same_controls {
        after.enabled = true;
    }
    after
}

/// The settings scaled to a thumbnail (padding and corners shrink with it).
pub fn scaled(b: &Beautify, k: f32) -> Beautify {
    Beautify {
        padding: (b.padding as f32 * k).round() as u32,
        corner_radius: b.corner_radius * k,
        ..b.clone()
    }
}

impl Overlay {
    pub(super) fn toggle_beautify(&mut self, shared: &mut Shared) {
        if self.beautify_open {
            self.close_beautify(shared);
            return;
        }
        if !self.annotating() || self.sel.is_none() {
            return;
        }
        self.commit_text();
        self.popup = None;
        self.smart = None;
        self.scan = None;
        self.beautify_open = true;
        // Opening the panel means framing: Apply on Export turns on for this capture (its
        // toggle turns it off).
        if !self.beautify.enabled {
            self.beautify.enabled = true;
            self.beautify_auto_on = true;
        }
    }

    pub(super) fn close_beautify(&mut self, shared: &mut Shared) {
        self.beautify_open = false;
        self.beautify_preview = None;
        self.persist_beautify(shared);
    }

    /// Remember the choices for later captures. A frame that is only on because the panel was
    /// opened is for this capture alone.
    pub(super) fn persist_beautify(&self, shared: &mut Shared) {
        let mut b = self.beautify.clone();
        b.enabled &= !self.beautify_auto_on;
        if shared.config.editor.beautify != b {
            shared.config.editor.beautify = b;
            shared.config_dirty = true;
        }
    }

    pub(super) fn apply_beautify_action(&mut self, shared: &mut Shared, a: BeautifyAction) {
        match a {
            BeautifyAction::Set(b) => {
                self.beautify = b;
                self.beautify_auto_on = false;
            }
            BeautifyAction::Close => self.close_beautify(shared),
        }
    }

    /// Keep the preview in step with the capture (annotations included once the render
    /// worker has them) and the settings. Cheap when nothing changed.
    pub(super) fn update_beautify_preview(&mut self, ctx: &Context) {
        if !self.beautify_open {
            return;
        }
        // The base is otherwise made only when something needs it (an annotation, measure,
        // scan): without this the preview stayed blank on an unannotated capture.
        let base = self.ensure_base();
        let busy = !matches!(self.drag, Drag::None | Drag::Ignore);
        let stale_base = self
            .beautify_preview
            .as_ref()
            .is_none_or(|p| !Arc::ptr_eq(&p.base, &base));
        let stale_doc = self.beautify_preview.as_ref().is_some_and(|p| {
            p.doc.as_ref() != Some(&self.doc) && !(self.doc.shapes.is_empty() && p.doc.is_none())
        });
        if stale_base || (stale_doc && !busy) {
            let annotated = if self.doc.shapes.is_empty() {
                None
            } else {
                self.renderer
                    .as_ref()
                    .and_then(|r| r.image_for(&base, &self.doc))
            };
            // Keep the old thumbnail until the render of the new doc is ready.
            if stale_base || annotated.is_some() || self.doc.shapes.is_empty() {
                let doc = annotated.as_ref().map(|_| self.doc.clone());
                let src = annotated.as_ref().unwrap_or(&base);
                let thumb = beautify::preview_thumbnail(src, PREVIEW_W, PREVIEW_H);
                let k = thumb.width as f32 / src.width.max(1) as f32;
                self.beautify_preview = Some(Preview {
                    base: base.clone(),
                    doc,
                    thumb,
                    k,
                    full: (src.width, src.height),
                    shown: None,
                });
            }
        }
        let b = self.beautify.clone();
        if let Some(p) = self.beautify_preview.as_mut()
            && p.shown.as_ref().is_none_or(|(s, _)| *s != b)
        {
            // The thumbnail shows what the export gets: the fit is judged at full size.
            let mut at_thumb = scaled(&b, p.k);
            match beautify::fit(p.full.0, p.full.1, &b) {
                beautify::Fit::Full => {}
                beautify::Fit::PaddingOnly => at_thumb.aspect = Aspect::Free,
                beautify::Fit::Unframed => {
                    at_thumb.aspect = Aspect::Free;
                    at_thumb.padding = 0;
                    at_thumb.shadow = false;
                }
            }
            let img = beautify::apply(&p.thumb, &at_thumb);
            // Fit the framed thumbnail back into the preview box.
            let img = beautify::preview_thumbnail(&img, PREVIEW_W, PREVIEW_H);
            let ci = egui::ColorImage::from_rgba_unmultiplied(
                [img.width as usize, img.height as usize],
                &img.data,
            );
            let tex = ctx.load_texture("beautify-preview", ci, egui::TextureOptions::LINEAR);
            p.shown = Some((b, tex));
        }
    }

    /// The panel's note about the frame not fitting, for the current capture and settings.
    pub(super) fn beautify_note(&self) -> Option<String> {
        let (w, h) = self.beautify_preview.as_ref()?.full;
        fit_note(beautify::fit(w, h, &self.beautify), self.beautify.aspect)
    }

    pub(super) fn beautify_texture(&self) -> Option<egui::TextureHandle> {
        self.beautify_preview
            .as_ref()
            .and_then(|p| p.shown.as_ref().map(|(_, t)| t.clone()))
    }
}

fn panel_id() -> egui::Id {
    egui::Id::unique("stinkshot-ov-beautify")
}

/// The panel's height as last drawn: it depends on the background kind, the language and the
/// Text size setting.
pub fn panel_height(ctx: &Context) -> f32 {
    ctx.memory(|m| m.area_rect(panel_id()))
        .map_or(560.0, |r| r.height())
}

fn swatch(ui: &mut egui::Ui, a: [u8; 4], b: [u8; 4], selected: bool, tip: &str) -> bool {
    let (dark, accent) = theme::current(ui.ctx());
    let (r, resp) = theme::widgets::swatch_button(ui, Vec2::splat(SWATCH), tip, Some(selected));
    let inner = r.shrink(3.0);
    if a == b {
        ui.painter().rect_filled(inner, 5.0, paint::color32(a));
    } else {
        // Diagonal gradient: a mesh with the two colors on opposite corners.
        let mut mesh = egui::Mesh::default();
        let (ca, cb) = (paint::color32(a), paint::color32(b));
        let mid = ca.lerp_to_gamma(cb, 0.5);
        mesh.colored_vertex(inner.left_top(), ca);
        mesh.colored_vertex(inner.right_top(), mid);
        mesh.colored_vertex(inner.right_bottom(), cb);
        mesh.colored_vertex(inner.left_bottom(), mid);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        ui.painter().add(egui::Shape::mesh(mesh));
    }
    let stroke = if selected {
        egui::Stroke::new(2.0, accent)
    } else {
        egui::Stroke::new(1.0, theme::control_stroke(dark))
    };
    ui.painter()
        .rect_stroke(inner, 5.0, stroke, egui::StrokeKind::Outside);
    resp.on_hover_text(tip).clicked()
}

fn hex4(s: &str) -> [u8; 4] {
    parse_hex_color(s)
        .map(|c| [c[0], c[1], c[2], 255])
        .unwrap_or([255, 255, 255, 255])
}

#[allow(clippy::too_many_arguments)]
pub fn panel(
    ctx: &Context,
    screen: egui::Rect,
    pos: Pos2,
    pivot: Align2,
    b: &Beautify,
    preview: Option<&egui::TextureHandle>,
    note: Option<&str>,
    pal: &Palette,
    out: &mut Vec<BeautifyAction>,
) {
    let mut v = b.clone();
    Area::new(panel_id())
        .order(Order::Foreground)
        .fixed_pos(pos)
        .pivot(pivot)
        .constrain_to(screen)
        .show(ctx, |ui| {
            let frame = panels::panel_frame(pal);
            let margins = frame.total_margin().sum().y;
            frame.show(ui, |ui| {
                ui.set_width(PANEL_W);
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 7.0);
                if panels::header(ui, tr!("overlay.beautify.title"), pal) {
                    out.push(BeautifyAction::Close);
                }
                // Scrolls on a screen (or in an Editor Window) shorter than the panel. The
                // minimum says so too: an `Area` offers only the height it had last time.
                let room = (screen.height() - margins - ui.min_rect().height() - 7.0).max(80.0);
                egui::ScrollArea::vertical()
                    .max_height(room)
                    .min_scrolled_height(room)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(tr!("overlay.beautify.apply"))
                                    .size(crate::theme::pt(ui.ctx(), 13.0))
                                    .color(pal.text),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    theme::widgets::toggle_named(
                                        ui,
                                        &mut v.enabled,
                                        tr!("overlay.beautify.apply"),
                                    );
                                },
                            );
                        });
                        {
                            // Preview.
                            let box_size = Vec2::new(PANEL_W, PREVIEW_H as f32);
                            let (r, _) = ui.allocate_exact_size(box_size, egui::Sense::hover());
                            ui.painter().rect_filled(
                                r,
                                6.0,
                                theme::subtle_fill(theme::current(ctx).0, 1),
                            );
                            if let Some(t) = preview {
                                let s = t.size_vec2();
                                let fit = (box_size.x / s.x).min(box_size.y / s.y).min(1.0);
                                let img = egui::Rect::from_center_size(r.center(), s * fit);
                                let tint = if v.enabled {
                                    Color32::WHITE
                                } else {
                                    Color32::from_white_alpha(110)
                                };
                                ui.painter().image(
                                    t.id(),
                                    img,
                                    egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    tint,
                                );
                            }

                            panels::caption(ui, tr!("overlay.beautify.background"), pal);
                            ui.horizontal(|ui| {
                                for (kind, label) in [
                                    (BackgroundKind::Gradient, tr!("overlay.beautify.gradient")),
                                    (BackgroundKind::Solid, tr!("overlay.beautify.solid")),
                                    (BackgroundKind::Blurred, tr!("overlay.beautify.blurred")),
                                ] {
                                    if panels::chip(ui, label, v.background == kind).clicked() {
                                        v.background = kind;
                                    }
                                }
                            });
                            match v.background {
                                BackgroundKind::Gradient => {
                                    ui.horizontal(|ui| {
                                        for (a, bb) in beautify::GRADIENTS {
                                            let sel = v.gradient_from.eq_ignore_ascii_case(a)
                                                && v.gradient_to.eq_ignore_ascii_case(bb);
                                            let tip = tr!(
                                                "overlay.beautify.gradient_tip",
                                                from = a,
                                                to = bb
                                            );
                                            if swatch(ui, hex4(a), hex4(bb), sel, &tip) {
                                                v.gradient_from = a.into();
                                                v.gradient_to = bb.into();
                                            }
                                        }
                                    });
                                }
                                BackgroundKind::Solid => {
                                    ui.horizontal(|ui| {
                                        for c in beautify::SOLIDS {
                                            let sel = v.color.eq_ignore_ascii_case(c);
                                            if swatch(ui, hex4(c), hex4(c), sel, c) {
                                                v.color = c.into();
                                            }
                                        }
                                    });
                                }
                                // Keeps the swatches' room, so the controls stay under the
                                // pointer whatever is picked.
                                BackgroundKind::Blurred => {
                                    let h = ui.spacing().interact_size.y.max(SWATCH);
                                    ui.allocate_space(Vec2::new(1.0, h));
                                }
                            }

                            // A grid so both sliders and their value boxes line up whatever the
                            // label widths (they differ by language).
                            egui::Grid::new("beautify_sliders")
                                .num_columns(2)
                                .spacing(ui.spacing().item_spacing)
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(tr!("overlay.beautify.padding"))
                                            .size(crate::theme::pt(ui.ctx(), 13.0))
                                            .color(pal.text),
                                    );
                                    theme::widgets::slider(
                                        ui,
                                        &mut v.padding,
                                        0..=256,
                                        |s| s,
                                        |b| b.suffix(tr!("overlay.px_suffix")),
                                        tr!("overlay.beautify.padding"),
                                        0.0,
                                    );
                                    ui.end_row();
                                    ui.label(
                                        RichText::new(tr!("overlay.beautify.corners"))
                                            .size(crate::theme::pt(ui.ctx(), 13.0))
                                            .color(pal.text),
                                    );
                                    theme::widgets::slider(
                                        ui,
                                        &mut v.corner_radius,
                                        0.0..=48.0,
                                        |s| s.step_by(1.0),
                                        |b| b.fixed_decimals(0).suffix(tr!("overlay.px_suffix")),
                                        tr!("overlay.beautify.corners"),
                                        1.0,
                                    );
                                    ui.end_row();
                                });
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(tr!("overlay.beautify.shadow"))
                                        .size(crate::theme::pt(ui.ctx(), 13.0))
                                        .color(pal.text),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        theme::widgets::toggle_named(
                                            ui,
                                            &mut v.shadow,
                                            tr!("overlay.beautify.shadow"),
                                        );
                                    },
                                );
                            });
                            panels::caption(ui, tr!("overlay.beautify.aspect"), pal);
                            ui.horizontal(|ui| {
                                for a in Aspect::ALL {
                                    if panels::chip(ui, aspect_label(a), v.aspect == a).clicked() {
                                        v.aspect = a;
                                    }
                                }
                            });
                            if let Some(n) = note {
                                ui.label(
                                    RichText::new(n)
                                        .size(crate::theme::pt(ui.ctx(), 12.0))
                                        .color(pal.text_secondary),
                                );
                            }
                        }
                    });
            });
        });
    let v = auto_apply(b, v);
    if v != *b {
        out.push(BeautifyAction::Set(v));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_a_control_turns_apply_on() {
        let off = Beautify::default();
        assert!(!off.enabled);
        // Nothing changed: stays off.
        assert_eq!(auto_apply(&off, off.clone()), off);
        // Any control: on.
        let padded = Beautify {
            padding: 10,
            ..off.clone()
        };
        assert!(auto_apply(&off, padded).enabled);
        let square = Beautify {
            aspect: Aspect::Square,
            ..off.clone()
        };
        assert!(auto_apply(&off, square).enabled);
        // The toggle alone turns it off, and off it stays.
        let on = Beautify {
            enabled: true,
            ..off.clone()
        };
        assert!(!auto_apply(&on, off).enabled);
    }

    #[test]
    fn the_panel_is_as_tall_as_its_controls_or_the_screen() {
        let ctx = Context::default();
        crate::theme::install(
            &ctx,
            &stinkshot_core::fonts::Fonts::load_system().unwrap(),
            true,
            Color32::GREEN,
        );
        let height = |screen_h: f32, background: BackgroundKind| {
            let b = Beautify {
                background,
                ..Default::default()
            };
            let screen = egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, screen_h));
            for _ in 0..4 {
                let raw = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let mut frame = ctx.run_ui(raw, |ui| {
                    let (at, pal) = (Pos2::new(16.0, 16.0), theme::palette(true));
                    let out = &mut Vec::new();
                    let top = Align2::LEFT_TOP;
                    panel(ui.ctx(), screen, at, top, &b, None, None, pal, out);
                });
                frame.textures_delta.clear();
            }
            panel_height(&ctx)
        };
        let full = height(1000.0, BackgroundKind::Gradient);
        assert!(full > 450.0, "{full}");
        // The controls do not move when another background is picked.
        assert_eq!(height(1000.0, BackgroundKind::Solid), full);
        assert_eq!(height(1000.0, BackgroundKind::Blurred), full);
        // After a short screen it has to grow again.
        assert!(height(360.0, BackgroundKind::Gradient) <= 360.0);
        assert_eq!(height(1000.0, BackgroundKind::Gradient), full);
    }

    #[test]
    fn thumbnail_settings_scale() {
        let b = Beautify {
            padding: 100,
            corner_radius: 20.0,
            ..Default::default()
        };
        let s = scaled(&b, 0.25);
        assert_eq!(s.padding, 25);
        assert_eq!(s.corner_radius, 5.0);
        assert_eq!(s.aspect, b.aspect);
        assert_eq!(s.background, b.background);
    }
}
