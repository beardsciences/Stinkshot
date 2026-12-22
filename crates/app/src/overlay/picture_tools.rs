//! The Picture popup of the editor: rotate, flip, resize and cut out a strip. The work is
//! `stinkshot_core::picture`; here are the popup, the Cut Out gesture and swapping the
//! picture in the editor.

use stinkshot_core::picture::{Axis, MAX_RESIZE_PIXELS, MAX_RESIZE_SIDE, Picture, PictureEdit};

use super::*;
use crate::theme::{Icon, Palette};

#[derive(Clone, Debug, PartialEq)]
pub enum PictureAction {
    Edit(PictureEdit),
    /// Start or end cutting out strips.
    CutOut,
}

/// The Resize fields of the popup, as typed.
pub struct SizeFields {
    w: String,
    h: String,
    /// Typing one side sets the other.
    keep: bool,
    /// The size the picture has.
    of: (i32, i32),
}

fn parse_side(s: &str) -> Option<u32> {
    s.trim()
        .parse()
        .ok()
        .filter(|v| (1..=MAX_RESIZE_SIDE).contains(v))
}

/// `v` in the proportion `to` has to `from`.
fn in_proportion(v: u32, from: i32, to: i32) -> u32 {
    let r = v as f64 * to as f64 / from.max(1) as f64;
    (r.round() as u32).clamp(1, MAX_RESIZE_SIDE)
}

impl SizeFields {
    pub fn new(of: (i32, i32), keep: bool) -> Self {
        SizeFields {
            w: of.0.to_string(),
            h: of.1.to_string(),
            keep,
            of,
        }
    }

    /// The picture size these are for.
    pub fn of(&self) -> (i32, i32) {
        self.of
    }

    pub fn keep(&self) -> bool {
        self.keep
    }

    fn typed_width(&mut self) {
        if self.keep
            && let Some(w) = parse_side(&self.w)
        {
            self.h = in_proportion(w, self.of.0, self.of.1).to_string();
        }
    }

    fn typed_height(&mut self) {
        if self.keep
            && let Some(h) = parse_side(&self.h)
        {
            self.w = in_proportion(h, self.of.1, self.of.0).to_string();
        }
    }

    /// The resize the fields ask for: a size that works and is not the one there is.
    fn edit(&self) -> Option<PictureEdit> {
        let (w, h) = (parse_side(&self.w)?, parse_side(&self.h)?);
        ((w as i32, h as i32) != self.of && w as u64 * h as u64 <= MAX_RESIZE_PIXELS)
            .then_some(PictureEdit::Resize { w, h })
    }
}

/// The strip a drag from `a` to `b` marks on a `w` x `h` picture: the longer direction of
/// the drag says whether rows or columns go. (axis, from, to), None while it is empty.
pub(super) fn strip(a: PtF, b: PtF, (w, h): (f32, f32)) -> Option<(Axis, i32, i32)> {
    let (dx, dy) = ((b.x - a.x).abs(), (b.y - a.y).abs());
    let (axis, p, q, len) = if dy >= dx {
        (Axis::Rows, a.y, b.y, h)
    } else {
        (Axis::Columns, a.x, b.x, w)
    };
    let at = |v: f32| v.clamp(0.0, len).round() as i32;
    let (from, to) = (at(p.min(q)), at(p.max(q)));
    (to > from).then_some((axis, from, to))
}

/// Room the popup needs (points, inside its margins).
const POPUP: Vec2 = Vec2::new(276.0, 78.0);

/// Rotate, flip, cut out and the size, under the action bar's Picture button.
pub(super) fn popup(
    ctx: &Context,
    anchor: Rect,
    screen: Rect,
    fields: &mut SizeFields,
    cutting: bool,
    pal: &Palette,
    out: &mut Vec<UiAction>,
) {
    ui::popup_area(
        ctx,
        "stinkshot-ov-picture",
        anchor,
        screen,
        POPUP,
        pal,
        |ui| {
            ui.set_width(POPUP.x);
            ui.spacing_mut().item_spacing = Vec2::new(2.0, 6.0);
            ui.horizontal(|ui| {
                for (icon, tip, edit) in [
                    (
                        Icon::RotateLeft,
                        tr!("overlay.picture.rotate_left"),
                        PictureEdit::RotateLeft,
                    ),
                    (
                        Icon::RotateRight,
                        tr!("overlay.picture.rotate_right"),
                        PictureEdit::RotateRight,
                    ),
                    (
                        Icon::FlipHorizontal,
                        tr!("overlay.picture.flip_horizontal"),
                        PictureEdit::FlipHorizontal,
                    ),
                    (
                        Icon::FlipVertical,
                        tr!("overlay.picture.flip_vertical"),
                        PictureEdit::FlipVertical,
                    ),
                ] {
                    if theme::widgets::icon_button(ui, icon, tip, false).clicked() {
                        out.push(UiAction::Picture(PictureAction::Edit(edit)));
                    }
                }
                ui::separator(ui, pal);
                let tip = tr!("overlay.picture.cut_out");
                if theme::widgets::icon_button(ui, Icon::CutOut, tip, cutting).clicked() {
                    out.push(UiAction::Picture(PictureAction::CutOut));
                }
            });
            ui.horizontal(|ui| {
                ui.set_height(30.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add_space(4.0);
                let field = |ui: &mut egui::Ui, text: &mut String, name: &str| {
                    let r = ui.add(
                        egui::TextEdit::singleline(text)
                            .desired_width(56.0)
                            .char_limit(5)
                            .align(egui::Align2::CENTER_CENTER)
                            .font(egui::FontId::proportional(13.0)),
                    );
                    crate::a11y::name(&r, name);
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    (r.on_hover_text(name).changed(), enter)
                };
                let (w_typed, w_enter) = field(ui, &mut fields.w, tr!("overlay.picture.width"));
                ui.label(
                    egui::RichText::new("\u{d7}")
                        .size(13.0)
                        .color(pal.text_secondary),
                );
                let (h_typed, h_enter) = field(ui, &mut fields.h, tr!("overlay.picture.height"));
                if w_typed {
                    fields.typed_width();
                } else if h_typed {
                    fields.typed_height();
                }
                let keep_tip = tr!("overlay.picture.keep");
                if theme::widgets::icon_button(ui, Icon::Link, keep_tip, fields.keep).clicked() {
                    fields.keep = !fields.keep;
                    fields.typed_width();
                }
                let edit = fields.edit();
                let clicked = ui
                    .add_enabled_ui(edit.is_some(), |ui| {
                        theme::widgets::button(ui, tr!("overlay.picture.resize"))
                    })
                    .inner
                    .clicked();
                if let Some(e) = edit
                    && (clicked || w_enter || h_enter)
                {
                    out.push(UiAction::Picture(PictureAction::Edit(e)));
                }
            });
        },
    );
}

impl Overlay {
    /// The picture can be rotated, resized and so on: the editor has one of its own (the
    /// screen overlay only marks a part of the screen).
    pub(super) fn picture_tools(&self) -> bool {
        matches!(self.kind, Kind::Annotate) && self.orig.is_some() && self.finishing.is_none()
    }

    /// What the editor shows, for undo.
    pub(super) fn picture(&self) -> Option<Picture> {
        let image = self.orig.clone()?;
        matches!(self.kind, Kind::Annotate).then_some(Picture {
            image,
            crop: self.crop,
        })
    }

    pub(super) fn apply_picture_action(&mut self, a: PictureAction) {
        if !self.picture_tools() {
            return;
        }
        match a {
            PictureAction::Edit(e) => {
                self.edit_picture(e);
            }
            PictureAction::CutOut => {
                self.popup = None;
                let on = !self.cutting;
                self.set_tool(Tool::Select);
                self.selected.clear();
                self.cutting = on;
            }
        }
    }

    /// Change the whole picture; the annotations go along. One undo step.
    pub(super) fn edit_picture(&mut self, edit: PictureEdit) -> bool {
        self.commit_text();
        let Some(before) = self.picture() else {
            return false;
        };
        let Some(after) = edit.apply(&before) else {
            return false;
        };
        let pre = self.doc.clone();
        edit.map_doc(&mut self.doc, before.crop, &self.fonts);
        self.undo.push_picture(&pre, before);
        self.show_picture(after);
        true
    }

    /// Put `p` in the editor in place of the picture there. The document is the caller's.
    pub(super) fn show_picture(&mut self, p: Picture) {
        self.orig = Some(p.image);
        self.crop = p.crop;
        self.base = None;
        self.base_prep = None;
        // Uploaded before the next paint (`ensure_base_texture`).
        self.base_tex = None;
        self.clear_render_cache();
        self.view = View::IDENTITY;
        self.drag = Drag::None;
        self.ruler = None;
        self.guides.clear();
        self.hover_handle = None;
        self.magnifier_source = None;
        self.magnifier_cursor = None;
        self.move_patches.clear();
        self.settled_text = None;
        self.live.clear();
        self.live_release_pending = false;
        // Found on the picture that is gone.
        self.smart = None;
        self.scan = None;
        self.size_fields = None;
        self.refit();
        self.sync_doc_size();
    }

    /// Scale and place the picture for its size: into the window, or centred on the monitor.
    pub(super) fn refit(&mut self) {
        let Some(orig) = self.orig.clone() else {
            return;
        };
        match self.fit_area {
            Some((client, ppp, bottom)) => {
                let img = (orig.width, orig.height);
                (self.scale, self.img_origin) = window_host::fit(img, client, ppp, bottom);
            }
            None => self.place_on_monitor(&orig),
        }
        self.sel = Some(self.sel_from_crop());
    }

    /// The strip marked so far while cutting out.
    pub(super) fn marked_strip(&self) -> Option<(Axis, i32, i32)> {
        match &self.drag {
            Drag::CutOut { start, cur, .. } => strip(*start, *cur, self.image_size()),
            _ => None,
        }
    }

    /// The strip that goes: struck out, with how much it is.
    pub(super) fn paint_strip(&self, painter: &egui::Painter, m: ImgToPt, sel: Rect) {
        let Some((axis, from, to)) = self.marked_strip() else {
            return;
        };
        let (w, h) = self.image_size();
        let (a, b) = (from as f32, to as f32);
        let r = m.r(match axis {
            Axis::Rows => RectF::new(0.0, a, w, b - a),
            Axis::Columns => RectF::new(a, 0.0, b - a, h),
        });
        let red = Color32::from_rgb(0xE5, 0x48, 0x4D);
        let p = painter.with_clip_rect(painter.clip_rect().intersect(sel));
        p.rect_filled(r, 0.0, red.gamma_multiply(0.28));
        let edge = egui::Stroke::new(1.5, red);
        let edges = match axis {
            Axis::Rows => [
                [r.left_top(), r.right_top()],
                [r.left_bottom(), r.right_bottom()],
            ],
            Axis::Columns => [
                [r.left_top(), r.left_bottom()],
                [r.right_top(), r.right_bottom()],
            ],
        };
        for e in edges {
            p.line_segment(e, edge);
        }
        let font = egui::FontId::proportional(12.5);
        let text = tr!("overlay.px", n = to - from);
        let galley = painter.layout_no_wrap(text, font, Color32::WHITE);
        let shown = r.intersect(p.clip_rect());
        let plate = Rect::from_center_size(shown.center(), galley.size() + Vec2::new(16.0, 8.0));
        painter.rect_filled(plate, 6.0, Color32::from_black_alpha(205));
        painter.galley(plate.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::super::editor_tests::{redact, white};
    use super::*;

    /// An editor on a 400 x 300 picture whose left half is black.
    fn editor() -> Overlay {
        let mut img = white();
        for y in 0..300 {
            for x in 0..200 {
                img.set_pixel(x, y, [0, 0, 0, 255]);
            }
        }
        super::super::editor_tests::editor(img)
    }

    fn size(o: &Overlay) -> (i32, i32) {
        (o.crop.w, o.crop.h)
    }

    #[test]
    fn a_turn_takes_the_annotations_along_and_undoes() {
        let mut o = editor();
        o.mark_clean();
        redact(&mut o, 10.0);
        let drawn = o.doc.clone();
        let first = o.orig.clone().unwrap();
        assert!(o.edit_picture(PictureEdit::RotateRight));
        assert_eq!(size(&o), (300, 400));
        assert_eq!((o.doc.base_width, o.doc.base_height), (300, 400));
        assert_eq!(o.changed(), Changed::Crop, "the picture itself changed");
        let (sel, base, doc) = o.take_output().unwrap();
        assert!(sel.w < sel.h);
        assert_eq!((base.width, base.height), (300, 400));
        // The black half is on top now.
        assert_eq!(base.pixel(150, 20)[0], 0);
        assert_eq!(base.pixel(150, 380)[0], 255);
        assert_eq!(doc.shapes.len(), 1);

        o.do_undo();
        assert_eq!((size(&o), &o.doc), ((400, 300), &drawn));
        assert!(Arc::ptr_eq(o.orig.as_ref().unwrap(), &first));
        assert_eq!(o.changed(), Changed::Annotations);
        o.do_undo();
        assert_eq!(o.changed(), Changed::Nothing);
        assert!(!o.has_unsaved_edits());
        o.do_redo();
        o.do_redo();
        assert_eq!(size(&o), (300, 400));
        assert!(o.has_unsaved_edits());
    }

    #[test]
    fn a_plain_picture_that_was_flipped_is_unsaved_work() {
        let mut o = editor();
        assert!(!o.has_unsaved_edits());
        assert!(o.edit_picture(PictureEdit::FlipHorizontal));
        assert!(o.has_unsaved_edits());
        assert_eq!(o.changed(), Changed::Crop);
        let kept = o.keep_unsaved().unwrap();
        assert_eq!(kept.base.pixel(10, 10)[0], 255);
        assert!(o.keep_unsaved().is_none());
    }

    #[test]
    fn cropping_after_a_turn_keeps_undo_right() {
        let mut o = editor();
        redact(&mut o, 50.0);
        let drawn = o.doc.clone();
        o.edit_picture(PictureEdit::RotateLeft);
        o.set_crop(PxRect::new(20, 30, 200, 300));
        assert_eq!(size(&o), (200, 300));
        o.do_undo();
        assert_eq!((size(&o), &o.doc), ((400, 300), &drawn));
        o.do_redo();
        assert_eq!(size(&o), (200, 300));
        assert_eq!((o.crop.x, o.crop.y), (20, 30));
    }

    #[test]
    fn the_longer_way_of_the_drag_picks_rows_or_columns() {
        let s = |a: (f32, f32), b: (f32, f32)| {
            strip(PtF::new(a.0, a.1), PtF::new(b.0, b.1), (400.0, 300.0))
        };
        assert_eq!(s((10.0, 80.2), (30.0, 20.0)), Some((Axis::Rows, 20, 80)));
        assert_eq!(
            s((350.0, 80.0), (900.0, 90.0)),
            Some((Axis::Columns, 350, 400))
        );
        assert_eq!(s((10.0, 10.0), (10.0, 10.0)), None);
        assert_eq!(s((10.0, -50.0), (10.0, -5.0)), None);
    }

    #[test]
    fn size_fields_keep_the_proportions() {
        let mut f = SizeFields::new((400, 300), true);
        assert_eq!(f.edit(), None, "the size it has");
        f.w = "200".into();
        f.typed_width();
        assert_eq!(f.edit(), Some(PictureEdit::Resize { w: 200, h: 150 }));
        f.h = "30".into();
        f.typed_height();
        assert_eq!(f.edit(), Some(PictureEdit::Resize { w: 40, h: 30 }));
        f.keep = false;
        f.w = "99".into();
        f.typed_width();
        assert_eq!(f.edit(), Some(PictureEdit::Resize { w: 99, h: 30 }));
        for bad in ["", "0", "x", "-4", "99999"] {
            f.w = bad.into();
            assert_eq!(f.edit(), None, "{bad}");
        }
        (f.w, f.h) = ("16384".into(), "16384".into());
        assert_eq!(f.edit(), None, "more than fits in memory");
    }
}
