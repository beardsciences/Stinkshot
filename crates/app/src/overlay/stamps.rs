//! The Stamp tool: a click puts an emoji on the picture. The popup has the usual ones and a
//! field for any other. A stamp is an ordinary picture shape once it is placed.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use egui::{TextureHandle, TextureId};
use stinkshot_core::annotate::CursorImage;
use stinkshot_platform::emoji::EmojiPainter;
use unicode_segmentation::UnicodeSegmentation;

use super::*;
use crate::theme::Palette;

/// The popup's grid, eight in a row.
const GRID: [&str; 32] = [
    "\u{2705}",
    "\u{274c}",
    "\u{26a0}\u{fe0f}",
    "\u{2757}",
    "\u{2753}",
    "\u{2b50}",
    "\u{2764}\u{fe0f}",
    "\u{1f525}",
    "\u{1f44d}",
    "\u{1f44e}",
    "\u{1f44f}",
    "\u{1f64c}",
    "\u{1f440}",
    "\u{1f914}",
    "\u{1f602}",
    "\u{1f60d}",
    "\u{1f600}",
    "\u{1f60e}",
    "\u{1f62e}",
    "\u{1f622}",
    "\u{1f621}",
    "\u{1f389}",
    "\u{1f680}",
    "\u{1f4a1}",
    "\u{27a1}\u{fe0f}",
    "\u{2b05}\u{fe0f}",
    "\u{2b06}\u{fe0f}",
    "\u{2b07}\u{fe0f}",
    "\u{1f534}",
    "\u{1f7e2}",
    "\u{1f50d}",
    "\u{1f4cc}",
];
const PER_ROW: usize = 8;
const CELL: f32 = 36.0;
/// How large a stamp is placed on screen (points). Its handles resize it.
const PLACED_PT: f32 = 56.0;
/// Px a stamp is drawn at, with room to be made larger.
const DRAWN_PX: u32 = 320;
/// Px of the ones in the popup and under the pointer.
const SHOWN_PX: u32 = 96;

/// The stamp to start with: the one used last, if it is one.
pub(super) fn from_config(s: &str) -> String {
    last_emoji(s).unwrap_or(GRID[0]).to_string()
}

/// The last emoji in what was typed.
fn last_emoji(text: &str) -> Option<&str> {
    text.graphemes(true).rev().find(|g| {
        let keycap = g.contains('\u{20e3}');
        keycap || (g.chars().any(|c| c >= '\u{203c}') && !g.chars().any(char::is_alphanumeric))
    })
}

struct Drawn {
    text: String,
    size: u32,
    img: Option<Rgba>,
}

/// The stamp in hand, at full size.
struct InHand {
    text: String,
    image: CursorImage,
    size: (f32, f32),
    tex: TextureHandle,
}

/// Emoji pictures, drawn on a thread of their own while the tool is in use.
pub(super) struct Stamps {
    ask: Sender<(String, u32)>,
    done: Receiver<Drawn>,
    shown: HashMap<String, TextureHandle>,
    in_hand: Option<InHand>,
    /// What `in_hand` was last asked for.
    asked: String,
}

impl Stamps {
    fn start(ctx: &Context) -> Self {
        let (ask, jobs) = channel::<(String, u32)>();
        let (tx, done) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stamps".into())
            .spawn(move || {
                let painter = EmojiPainter::new()
                    .inspect_err(|e| log::warn!("stamps: {e:#}"))
                    .ok();
                while let Ok((text, size)) = jobs.recv() {
                    let img = painter.as_ref().and_then(|p| {
                        p.paint(&text, size)
                            .inspect_err(|e| log::warn!("stamp {text:?}: {e:#}"))
                            .ok()
                    });
                    if tx.send(Drawn { text, size, img }).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        if let Err(e) = spawned {
            log::error!("stamps thread: {e}");
        }
        Self {
            ask,
            done,
            shown: HashMap::new(),
            in_hand: None,
            asked: String::new(),
        }
    }

    fn take_in_hand(&mut self, text: &str) {
        if self.asked != text {
            self.asked = text.to_string();
            let _ = self.ask.send((self.asked.clone(), DRAWN_PX));
        }
    }

    fn arrived(&mut self, ctx: &Context, d: Drawn) {
        let Some(img) = d.img else { return };
        let small = img.thumbnail(SHOWN_PX, SHOWN_PX);
        let size = [small.width as usize, small.height as usize];
        let pixels = egui::ColorImage::from_rgba_unmultiplied(size, &small.data);
        let tex = ctx.load_texture("ov-stamp", pixels, egui::TextureOptions::LINEAR);
        if d.size == DRAWN_PX && d.text == self.asked {
            self.in_hand = Some(InHand {
                size: (img.width as f32, img.height as f32),
                text: d.text.clone(),
                image: CursorImage::new(img),
                tex: tex.clone(),
            });
        }
        self.shown.insert(d.text, tex);
    }

    fn poll(&mut self, ctx: &Context) {
        while let Ok(d) = self.done.try_recv() {
            self.arrived(ctx, d);
        }
    }

    /// The stamp `text`, waited for when it was picked just now. That is an instant, except for
    /// the first one on a busy PC.
    fn get(&mut self, ctx: &Context, text: &str) -> Option<&InHand> {
        self.take_in_hand(text);
        let until = Instant::now() + Duration::from_secs(2);
        while self.in_hand.as_ref().is_none_or(|h| h.text != text) {
            let left = until.saturating_duration_since(Instant::now());
            let d = self.done.recv_timeout(left).ok()?;
            let failed = d.img.is_none() && d.size == DRAWN_PX && d.text == text;
            self.arrived(ctx, d);
            if failed {
                return None;
            }
        }
        self.in_hand.as_ref()
    }

    pub(super) fn texture(&self, text: &str) -> Option<TextureId> {
        self.shown.get(text).map(|t| t.id())
    }
}

/// `tex` as large as fits `r`, in its own proportions.
pub(super) fn paint_fitted(painter: &egui::Painter, tex: TextureId, r: Rect, tint: Color32) {
    let size = painter
        .ctx()
        .tex_manager()
        .read()
        .meta(tex)
        .map_or(Vec2::splat(1.0), |m| {
            Vec2::new(m.size[0] as f32, m.size[1] as f32)
        });
    let k = (r.width() / size.x).min(r.height() / size.y);
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    painter.image(tex, Rect::from_center_size(r.center(), size * k), uv, tint);
}

/// Pick a stamp: the grid, and a field for any other emoji.
pub(super) fn popup(
    ctx: &Context,
    (anchor, screen): (Rect, Rect),
    stamps: &Stamps,
    current: &str,
    typed: &mut String,
    pal: &Palette,
    out: &mut Vec<UiAction>,
) {
    let width = PER_ROW as f32 * CELL;
    let rows = GRID.len().div_ceil(PER_ROW) as f32;
    let hint = Vec2::new(width, rows * CELL + 36.0);
    ui::popup_area(
        ctx,
        "stinkshot-ov-stamps",
        anchor,
        screen,
        hint,
        pal,
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for row in GRID.chunks(PER_ROW) {
                ui.horizontal(|ui| {
                    for text in row {
                        let on = *text == current;
                        let (r, resp) =
                            theme::widgets::swatch_button(ui, Vec2::splat(CELL), text, Some(on));
                        let (dark, accent) = theme::current(ui.ctx());
                        if on {
                            let fill = theme::accent_soft(accent, 56);
                            ui.painter().rect_filled(r, 6.0, fill);
                        } else if resp.hovered() {
                            ui.painter()
                                .rect_filled(r, 6.0, theme::subtle_fill(dark, 1));
                        }
                        if let Some(tex) = stamps.texture(text) {
                            paint_fitted(ui.painter(), tex, r.shrink(6.0), Color32::WHITE);
                        }
                        if resp.clicked() {
                            out.push(UiAction::Stamp(text.to_string()));
                            out.push(UiAction::TogglePopup(Popup::Stamp));
                        }
                    }
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                let r = ui.add(
                    egui::TextEdit::singleline(typed)
                        .desired_width(width - 24.0)
                        .hint_text(tr!("overlay.stamp.any"))
                        .font(egui::FontId::proportional(13.0)),
                );
                crate::a11y::name_from_placeholder(&r);
                if r.changed()
                    && let Some(e) = last_emoji(typed)
                {
                    out.push(UiAction::Stamp(e.to_string()));
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    out.push(UiAction::TogglePopup(Popup::Stamp));
                }
            });
        },
    );
}

impl Overlay {
    /// Each frame with the Stamp tool: have the pictures drawn, and take in finished ones.
    pub(super) fn poll_stamps(&mut self, ctx: &Context) {
        if self.tool != Tool::Stamp {
            return;
        }
        let s = self.stamps.get_or_insert_with(|| {
            let mut s = Stamps::start(ctx);
            // The one in hand first: a click can need it before the popup's are drawn.
            s.take_in_hand(&self.stamp);
            for text in GRID {
                let _ = s.ask.send((text.to_string(), SHOWN_PX));
            }
            s
        });
        s.take_in_hand(&self.stamp);
        s.poll(ctx);
    }

    /// Put the stamp in hand on the picture, centered at `at` (image px).
    pub(super) fn place_stamp(&mut self, ctx: &Context, at: PtF, ppp: f32) {
        self.poll_stamps(ctx);
        let side = self.pt_to_img(PLACED_PT, ppp);
        let hand = self.stamps.as_mut().and_then(|s| s.get(ctx, &self.stamp));
        let Some((image, (w, h))) = hand.map(|h| (h.image.clone(), h.size)) else {
            self.flash_notice(tr!("overlay.stamp.failed"));
            return;
        };
        let k = side / w.max(h).max(1.0);
        let (w, h) = ((w * k).max(1.0), (h * k).max(1.0));
        let at = self.clamp_image(at);
        let rect = RectF::new((at.x - w / 2.0).round(), (at.y - h / 2.0).round(), w, h);
        let style = Style {
            width: 0.0,
            shadow: false,
            ..Style::default()
        };
        self.create_shape(ShapeKind::Image { rect, image }, style);
    }

    /// The stamp under the pointer, where a click puts it.
    pub(super) fn paint_stamp_in_hand(&self, painter: &egui::Painter, m: ImgToPt, ppp: f32) {
        let idle = matches!(self.drag, Drag::None) && self.hover_handle.is_none();
        if self.tool != Tool::Stamp || !idle || self.popup.is_some() || self.picking {
            return;
        }
        let Some((p, h)) = self
            .last_pointer
            .zip(self.stamps.as_ref().and_then(|s| s.in_hand.as_ref()))
        else {
            return;
        };
        let at = self.to_image(p);
        if !RectF::new(0.0, 0.0, self.image_size().0, self.image_size().1).contains(at) {
            return;
        }
        let side = m.len(self.pt_to_img(PLACED_PT, ppp));
        let r = Rect::from_center_size(m.p(at), Vec2::splat(side));
        paint_fitted(painter, h.tex.id(), r, Color32::from_white_alpha(150));
    }
}

/// The popup with every stamp drawn, for renders.
#[cfg(test)]
pub(super) fn popup_drawn(ctx: &Context, at: (Rect, Rect), pal: &Palette) {
    let mut s = Stamps::start(ctx);
    let painter = EmojiPainter::new().expect("emoji");
    for text in GRID {
        let img = painter.paint(text, SHOWN_PX).ok();
        s.arrived(
            ctx,
            Drawn {
                text: text.to_string(),
                size: SHOWN_PX,
                img,
            },
        );
    }
    let mut typed = String::new();
    popup(ctx, at, &s, GRID[1], &mut typed, pal, &mut Vec::new());
    // The textures have to outlive the frame.
    std::mem::forget(s);
}

#[cfg(test)]
mod tests {
    use super::super::editor_tests::{editor, white};
    use super::*;

    #[test]
    fn the_last_emoji_typed_counts() {
        assert_eq!(last_emoji("ok \u{1f600}\u{1f680}"), Some("\u{1f680}"));
        assert_eq!(last_emoji("\u{26a0}\u{fe0f} hm"), Some("\u{26a0}\u{fe0f}"));
        assert_eq!(last_emoji("1\u{fe0f}\u{20e3}"), Some("1\u{fe0f}\u{20e3}"));
        let joined = "\u{1f469}\u{200d}\u{1f4bb}";
        assert_eq!(last_emoji(joined), Some(joined));
        for none in ["", "abc 12", "\u{e9}\u{4e2d}", "-"] {
            assert_eq!(last_emoji(none), None, "{none}");
        }
        for e in GRID {
            assert_eq!(
                last_emoji(e),
                Some(e),
                "one emoji, and it is kept as the last one"
            );
        }
        assert_eq!(from_config("nothing"), GRID[0]);
    }

    #[test]
    fn a_click_places_the_stamp_as_a_picture() {
        if !stinkshot_platform::emoji::SUPPORTED {
            return;
        }
        let ctx = Context::default();
        let mut o = editor(white());
        o.pick_tool(Tool::Stamp);
        assert_eq!(
            o.popup,
            Some(Popup::Stamp),
            "the choice opens with the tool"
        );
        o.stamp = GRID[8].to_string();
        o.place_stamp(&ctx, PtF::new(100.0, 90.0), 1.0);
        o.place_stamp(&ctx, PtF::new(300.0, 200.0), 1.0);
        let rects: Vec<RectF> = o
            .doc
            .shapes
            .iter()
            .filter_map(|s| match &s.kind {
                ShapeKind::Image { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(rects.len(), 2);
        let r = rects[0];
        assert!((r.w.max(r.h) - PLACED_PT).abs() < 1.0, "{r:?}");
        assert!(r.contains(PtF::new(100.0, 90.0)));
        assert_eq!(o.selected.len(), 1, "the new one can be moved right away");
        o.do_undo();
        assert_eq!(o.doc.shapes.len(), 1);
    }
}
