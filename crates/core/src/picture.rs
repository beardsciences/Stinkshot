//! Changes to the whole picture under the annotations: rotate, flip, resize and cutting out
//! a strip. The annotations move with it and stay editable.

use std::sync::Arc;

use crate::annotate::{CursorImage, Doc, Shape, ShapeKind, Style, shape_bounds};
use crate::fonts::Fonts;
use crate::geom::{PtF, PxRect, RectF};
use crate::image::Rgba;

/// Largest side `PictureEdit::Resize` makes.
pub const MAX_RESIZE_SIDE: u32 = 16384;
/// Most pixels it makes (480 MB).
pub const MAX_RESIZE_PIXELS: u64 = 120_000_000;

/// A picture and the part of it that shows. Annotations have their origin at the crop's
/// top-left.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub image: Arc<Rgba>,
    pub crop: PxRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Rows go: a strip from the left edge to the right one.
    Rows,
    /// Columns go: a strip from top to bottom.
    Columns,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PictureEdit {
    /// A quarter turn counterclockwise.
    RotateLeft,
    /// A quarter turn clockwise.
    RotateRight,
    FlipHorizontal,
    FlipVertical,
    /// New size of the part that shows.
    Resize {
        w: u32,
        h: u32,
    },
    /// Take out the rows or columns `from..to` of the part that shows and close the gap.
    CutOut {
        axis: Axis,
        from: i32,
        to: i32,
    },
}

impl PictureEdit {
    /// The changed picture, or None when there is nothing to change.
    pub fn apply(&self, pic: &Picture) -> Option<Picture> {
        let (img, c) = (&pic.image, pic.crop);
        let (w, h) = (img.width as i32, img.height as i32);
        if c.is_empty() || img.bounds().intersect(&c) != Some(c) {
            return None;
        }
        let (image, crop) = match *self {
            PictureEdit::RotateLeft => (
                img.rotated_left(),
                PxRect::new(c.y, w - c.right(), c.h, c.w),
            ),
            PictureEdit::RotateRight => (
                img.rotated_right(),
                PxRect::new(h - c.bottom(), c.x, c.h, c.w),
            ),
            PictureEdit::FlipHorizontal => (
                img.flipped_horizontal(),
                PxRect::new(w - c.right(), c.y, c.w, c.h),
            ),
            PictureEdit::FlipVertical => (
                img.flipped_vertical(),
                PxRect::new(c.x, h - c.bottom(), c.w, c.h),
            ),
            PictureEdit::Resize { w: nw, h: nh } => {
                let (nw, nh) = (nw.clamp(1, MAX_RESIZE_SIDE), nh.clamp(1, MAX_RESIZE_SIDE));
                if (nw as i32, nh as i32) == (c.w, c.h) || nw as u64 * nh as u64 > MAX_RESIZE_PIXELS
                {
                    return None;
                }
                // What the crop hides is scaled too, unless that makes it huge.
                let whole = |side: i32, old: i32, new: u32| {
                    ((side as f64 * new as f64 / old as f64).round() as u32).max(new)
                };
                let (tw, th) = (whole(w, c.w, nw), whole(h, c.h, nh));
                if tw > MAX_RESIZE_SIDE
                    || th > MAX_RESIZE_SIDE
                    || tw as u64 * th as u64 > MAX_RESIZE_PIXELS
                {
                    (
                        img.crop(c).resized(nw, nh),
                        PxRect::new(0, 0, nw as i32, nh as i32),
                    )
                } else {
                    let at = |v: i32, old: i32, new: u32, total: u32| {
                        ((v as f64 * new as f64 / old as f64).round() as i32)
                            .min((total - new) as i32)
                    };
                    (
                        img.resized(tw, th),
                        PxRect::new(
                            at(c.x, c.w, nw, tw),
                            at(c.y, c.h, nh, th),
                            nw as i32,
                            nh as i32,
                        ),
                    )
                }
            }
            PictureEdit::CutOut { axis, from, to } => {
                let len = if axis == Axis::Rows { c.h } else { c.w };
                let (from, to) = (from.max(0), to.min(len));
                // Something goes, and something stays.
                if to <= from || to - from >= len {
                    return None;
                }
                match axis {
                    Axis::Rows => (
                        img.without_rows((c.y + from) as u32, (c.y + to) as u32),
                        PxRect::new(c.x, c.y, c.w, c.h - (to - from)),
                    ),
                    Axis::Columns => (
                        img.without_columns((c.x + from) as u32, (c.x + to) as u32),
                        PxRect::new(c.x, c.y, c.w - (to - from), c.h),
                    ),
                }
            }
        };
        Some(Picture {
            image: Arc::new(image),
            crop,
        })
    }

    /// Move the annotations of a picture whose visible part was `crop` along with it. Text
    /// stays upright. What lies in a strip that is cut out goes with it.
    pub fn map_doc(&self, doc: &mut Doc, crop: PxRect, fonts: &Fonts) {
        let mut shapes = Vec::with_capacity(doc.shapes.len());
        for s in std::mem::take(&mut doc.shapes) {
            if self.quarter_turn()
                && let Some(cover) = self.cover_box(&s, crop, fonts)
            {
                let id = doc.next_id;
                doc.next_id += 1;
                shapes.push(Shape { id, ..cover });
            }
            shapes.extend(self.map_shape(s, crop, fonts));
        }
        doc.shapes = shapes;
        doc.baked = std::mem::take(&mut doc.baked)
            .into_iter()
            .filter_map(|s| self.map_shape(s, crop, fonts))
            .collect();
        let size = match *self {
            PictureEdit::RotateLeft | PictureEdit::RotateRight => (crop.h, crop.w),
            PictureEdit::FlipHorizontal | PictureEdit::FlipVertical => (crop.w, crop.h),
            PictureEdit::Resize { w, h } => (w as i32, h as i32),
            PictureEdit::CutOut { axis, from, to } => {
                let gone = to - from;
                match axis {
                    Axis::Rows => (crop.w, crop.h - gone),
                    Axis::Columns => (crop.w - gone, crop.h),
                }
            }
        };
        doc.base_width = size.0.max(1) as u32;
        doc.base_height = size.1.max(1) as u32;
    }

    fn quarter_turn(&self) -> bool {
        matches!(self, PictureEdit::RotateLeft | PictureEdit::RotateRight)
    }

    /// Covering text stays upright in a quarter turn, so its box no longer lies on the words
    /// it hides: a solid box in its color does.
    fn cover_box(&self, s: &Shape, crop: PxRect, fonts: &Fonts) -> Option<Shape> {
        let ShapeKind::Text {
            background: Some(color),
            cover: true,
            ..
        } = &s.kind
        else {
            return None;
        };
        Some(Shape {
            id: 0,
            kind: ShapeKind::Redact {
                rect: self.rect(shape_bounds(s, fonts), crop)?,
            },
            style: Style {
                color: *color,
                ..s.style.clone()
            },
        })
    }

    /// One shape on the changed picture, None when it went with a strip.
    fn map_shape(&self, mut s: Shape, crop: PxRect, fonts: &Fonts) -> Option<Shape> {
        let bounds = shape_bounds(&s, fonts);
        let k = self.size_factor(crop);
        let turned = self.quarter_turn();
        if self.swallows(&s, bounds) {
            return None;
        }
        match &mut s.kind {
            ShapeKind::Arrow { from, to, ctrl, .. } => {
                *from = self.point(*from, crop);
                *to = self.point(*to, crop);
                if let Some(c) = ctrl {
                    *c = self.point(*c, crop);
                }
            }
            ShapeKind::Line { from, to } => {
                *from = self.point(*from, crop);
                *to = self.point(*to, crop);
            }
            ShapeKind::Pen { points } | ShapeKind::Highlighter { points } => {
                for p in points {
                    *p = self.point(*p, crop);
                }
            }
            ShapeKind::Rect {
                rect,
                corner_radius,
            } => {
                *rect = self.rect(*rect, crop)?;
                *corner_radius *= k;
            }
            ShapeKind::Ellipse { rect }
            | ShapeKind::HighlightBox { rect }
            | ShapeKind::Spotlight { rect, .. } => *rect = self.rect(*rect, crop)?,
            ShapeKind::Redact { rect } | ShapeKind::Erase { rect } => {
                *rect = outward(self.rect(*rect, crop)?)
            }
            ShapeKind::Blur { rect, radius } => {
                *rect = outward(self.rect(*rect, crop)?);
                *radius = (*radius * k).max(1.0);
            }
            ShapeKind::Pixelate { rect, block } => {
                *rect = outward(self.rect(*rect, crop)?);
                *block = ((*block as f32 * k).round() as u32).max(2);
            }
            ShapeKind::Text {
                pos, size, width, ..
            } => {
                if matches!(self, PictureEdit::Resize { .. }) {
                    *pos = self.point(*pos, crop);
                    *size *= k;
                    if let Some(w) = width {
                        *w *= k;
                    }
                } else {
                    let c = bounds.center();
                    let to = self.point(c, crop);
                    pos.x += to.x - c.x;
                    pos.y += to.y - c.y;
                }
            }
            ShapeKind::Step { center, radius, .. } => {
                *center = self.point(*center, crop);
                *radius *= k;
            }
            ShapeKind::Callout {
                rect, tail, size, ..
            } => {
                *rect = if matches!(self, PictureEdit::Resize { .. }) {
                    self.rect(*rect, crop)?
                } else {
                    // Its text stays upright, so the bubble keeps its shape.
                    self.move_box(*rect, crop, false)
                };
                *tail = self.point(*tail, crop);
                *size *= k;
            }
            ShapeKind::Magnifier { source, dest, .. } => {
                *source = self.rect(*source, crop)?;
                *dest = if matches!(self, PictureEdit::Resize { .. }) {
                    self.rect(*dest, crop)?
                } else {
                    self.move_box(*dest, crop, turned)
                };
            }
            ShapeKind::Cursor { rect, image } | ShapeKind::Image { rect, image } => {
                if let Some(changed) = self.map_pixels(image, *rect) {
                    *image = changed;
                }
                *rect = self.rect(*rect, crop)?;
            }
        }
        // A cover's color and 0 (no stroke) stay as they are.
        if k != 1.0 && s.style.width > 0.0 {
            s.style.width = (s.style.width * k).max(1.0);
        }
        Some(s)
    }

    /// How much sizes that are not positions (strokes, text) change.
    fn size_factor(&self, crop: PxRect) -> f32 {
        match *self {
            PictureEdit::Resize { w, h } => {
                ((w as f32 / crop.w as f32) * (h as f32 / crop.h as f32)).sqrt()
            }
            _ => 1.0,
        }
    }

    fn point(&self, p: PtF, crop: PxRect) -> PtF {
        let (w, h) = (crop.w as f32, crop.h as f32);
        match *self {
            PictureEdit::RotateLeft => PtF::new(p.y, w - p.x),
            PictureEdit::RotateRight => PtF::new(h - p.y, p.x),
            PictureEdit::FlipHorizontal => PtF::new(w - p.x, p.y),
            PictureEdit::FlipVertical => PtF::new(p.x, h - p.y),
            PictureEdit::Resize { w: nw, h: nh } => {
                PtF::new(p.x * nw as f32 / w, p.y * nh as f32 / h)
            }
            PictureEdit::CutOut { axis, from, to } => {
                let (from, to) = (from as f32, to as f32);
                let close = |v: f32| {
                    if v <= from {
                        v
                    } else {
                        (v - to).max(0.0) + from
                    }
                };
                match axis {
                    Axis::Rows => PtF::new(p.x, close(p.y)),
                    Axis::Columns => PtF::new(close(p.x), p.y),
                }
            }
        }
    }

    /// The mapped rectangle; None when a strip took all of it.
    fn rect(&self, r: RectF, crop: PxRect) -> Option<RectF> {
        let a = self.point(PtF::new(r.x, r.y), crop);
        let b = self.point(PtF::new(r.x + r.w, r.y + r.h), crop);
        let out = RectF::from_points(a, b);
        let gone = matches!(self, PictureEdit::CutOut { .. })
            && (out.w < 0.5 && r.w.abs() >= 0.5 || out.h < 0.5 && r.h.abs() >= 0.5);
        (!gone).then_some(out)
    }

    /// A box that keeps its size (`turned`: with the sides swapped) at its mapped centre.
    fn move_box(&self, r: RectF, crop: PxRect, turned: bool) -> RectF {
        let c = self.point(r.center(), crop);
        let (w, h) = if turned { (r.h, r.w) } else { (r.w, r.h) };
        RectF::new(c.x - w / 2.0, c.y - h / 2.0, w, h)
    }

    /// The strip that is cut out holds the whole shape (for text and steps: its centre).
    fn swallows(&self, s: &Shape, bounds: RectF) -> bool {
        let PictureEdit::CutOut { axis, from, to } = *self else {
            return false;
        };
        let (from, to) = (from as f32, to as f32);
        let along = |p: PtF| if axis == Axis::Rows { p.y } else { p.x };
        let inside = |p: PtF| (from..=to).contains(&along(p));
        match &s.kind {
            ShapeKind::Arrow { from, to, ctrl, .. } => {
                inside(*from) && inside(*to) && ctrl.is_none_or(inside)
            }
            ShapeKind::Line { from, to } => inside(*from) && inside(*to),
            ShapeKind::Pen { points } | ShapeKind::Highlighter { points } => {
                points.iter().copied().all(inside)
            }
            ShapeKind::Text { .. } | ShapeKind::Step { .. } => inside(bounds.center()),
            ShapeKind::Callout { rect, tail, .. } => inside(rect.center()) && inside(*tail),
            // `rect` finds these out.
            _ => false,
        }
    }

    /// The pixels of a pasted picture (or the pointer) lying at `rect`; None: as they are.
    fn map_pixels(&self, image: &CursorImage, rect: RectF) -> Option<CursorImage> {
        let img = image.rgba();
        let out = match *self {
            PictureEdit::RotateLeft => img.rotated_left(),
            PictureEdit::RotateRight => img.rotated_right(),
            PictureEdit::FlipHorizontal => img.flipped_horizontal(),
            PictureEdit::FlipVertical => img.flipped_vertical(),
            PictureEdit::Resize { .. } => return None,
            PictureEdit::CutOut { axis, from, to } => {
                let (at, len, px) = match axis {
                    Axis::Rows => (rect.y, rect.h, img.height),
                    Axis::Columns => (rect.x, rect.w, img.width),
                };
                if len <= 0.0 {
                    return None;
                }
                let to_px = |v: i32| {
                    (((v as f32 - at) / len * px as f32).round()).clamp(0.0, px as f32) as u32
                };
                let (a, b) = (to_px(from), to_px(to));
                if b <= a || b - a >= px {
                    return None;
                }
                match axis {
                    Axis::Rows => img.without_rows(a, b),
                    Axis::Columns => img.without_columns(a, b),
                }
            }
        };
        Some(CursorImage::new(out))
    }
}

/// `r` grown to whole pixels, so an area that hides something never gets smaller.
/// The part of `img` inside the closed line through `points`, cropped to it, with smooth
/// edges and nothing (not even hidden colors) outside. Also where it was in `img`; None when
/// the line has no area there.
pub fn cut_shape(img: &Rgba, points: &[PtF]) -> Option<(Rgba, PxRect)> {
    use tiny_skia::{FillRule, Mask, PathBuilder, Transform};
    let (first, rest) = points.split_first()?;
    let mut line = PathBuilder::new();
    line.move_to(first.x, first.y);
    for p in rest {
        line.line_to(p.x, p.y);
    }
    line.close();
    let line = line.finish()?;
    let b = line.bounds();
    let r = outward(RectF::new(b.x(), b.y(), b.width(), b.height()))
        .to_px()
        .intersect(&img.bounds())
        .filter(|r| !r.is_empty())?;
    let mut mask = Mask::new(r.w as u32, r.h as u32)?;
    mask.fill_path(
        &line,
        FillRule::Winding,
        true,
        Transform::from_translate(-r.x as f32, -r.y as f32),
    );
    let mut out = img.crop(r);
    for (px, m) in out.data.as_chunks_mut::<4>().0.iter_mut().zip(mask.data()) {
        match m {
            0 => *px = [0; 4],
            255 => {}
            m => px[3] = (px[3] as u32 * *m as u32 / 255) as u8,
        }
    }
    Some((out, r))
}

fn outward(r: RectF) -> RectF {
    // A hair of tolerance: 12.0001 is 12.
    let (x0, y0) = ((r.x + 0.001).floor(), (r.y + 0.001).floor());
    let (x1, y1) = ((r.x + r.w - 0.001).ceil(), (r.y + r.h - 0.001).ceil());
    RectF::new(x0, y0, x1 - x0, y1 - y0)
}

impl Rgba {
    /// `f(x, y)` names the source pixel of every pixel of a `w` x `h` picture.
    fn remap(&self, w: u32, h: u32, f: impl Fn(usize, usize) -> usize) -> Rgba {
        let src = self.data.as_chunks::<4>().0;
        let mut out = Rgba::new(w, h);
        let dst = out.data.as_chunks_mut::<4>().0;
        let (w, h) = (w as usize, h as usize);
        // Small tiles: a quarter turn walks the source down its columns.
        const TILE: usize = 32;
        for ty in (0..h).step_by(TILE) {
            for tx in (0..w).step_by(TILE) {
                for y in ty..(ty + TILE).min(h) {
                    for x in tx..(tx + TILE).min(w) {
                        dst[y * w + x] = src[f(x, y)];
                    }
                }
            }
        }
        out
    }

    /// A quarter turn clockwise.
    pub fn rotated_right(&self) -> Rgba {
        let (w, h) = (self.width as usize, self.height as usize);
        self.remap(self.height, self.width, |x, y| (h - 1 - x) * w + y)
    }

    /// A quarter turn counterclockwise.
    pub fn rotated_left(&self) -> Rgba {
        let w = self.width as usize;
        self.remap(self.height, self.width, |x, y| x * w + (w - 1 - y))
    }

    pub fn flipped_horizontal(&self) -> Rgba {
        let w = self.width as usize;
        self.remap(self.width, self.height, |x, y| y * w + (w - 1 - x))
    }

    pub fn flipped_vertical(&self) -> Rgba {
        let stride = self.width as usize * 4;
        let mut data = Vec::with_capacity(self.data.len());
        if stride > 0 {
            for row in self.data.chunks_exact(stride).rev() {
                data.extend_from_slice(row);
            }
        }
        Rgba {
            width: self.width,
            height: self.height,
            data,
        }
    }

    /// The picture without the rows `from..to`.
    pub fn without_rows(&self, from: u32, to: u32) -> Rgba {
        let to = to.min(self.height);
        let from = from.min(to);
        let stride = self.width as usize * 4;
        let mut data = Vec::with_capacity(self.data.len());
        data.extend_from_slice(&self.data[..from as usize * stride]);
        data.extend_from_slice(&self.data[to as usize * stride..]);
        Rgba {
            width: self.width,
            height: self.height - (to - from),
            data,
        }
    }

    /// The picture without the columns `from..to`.
    pub fn without_columns(&self, from: u32, to: u32) -> Rgba {
        let to = to.min(self.width);
        let from = from.min(to);
        let stride = self.width as usize * 4;
        let mut data = Vec::with_capacity(self.data.len());
        if stride > 0 {
            for row in self.data.chunks_exact(stride) {
                data.extend_from_slice(&row[..from as usize * 4]);
                data.extend_from_slice(&row[to as usize * 4..]);
            }
        }
        Rgba {
            width: self.width - (to - from),
            height: self.height,
            data,
        }
    }

    /// The picture at another size, larger ones included.
    pub fn resized(&self, w: u32, h: u32) -> Rgba {
        use ::image::imageops::{FilterType, resize};
        if (w, h) == (self.width, self.height) {
            return self.clone();
        }
        if w == 0 || h == 0 || self.width == 0 || self.height == 0 {
            return Rgba::new(w, h);
        }
        // Premultiplied, so transparent pixels do not bleed their color.
        let has_alpha = self.data.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
        let mut data = self.data.clone();
        if has_alpha {
            crate::image::premultiply(&mut data);
        }
        let Some(buf) = ::image::RgbaImage::from_raw(self.width, self.height, data) else {
            return Rgba::new(w, h);
        };
        let filter = if w <= self.width && h <= self.height {
            FilterType::Lanczos3
        } else {
            FilterType::CatmullRom
        };
        let mut data = resize(&buf, w, h, filter).into_raw();
        if has_alpha {
            crate::image::unpremultiply(&mut data);
        }
        Rgba {
            width: w,
            height: h,
            data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_keeps_only_what_is_inside_it() {
        let mut img = Rgba::new(60, 50);
        for px in img.data.as_chunks_mut::<4>().0 {
            *px = [200, 100, 50, 255];
        }
        // A triangle that also leaves the picture on the left.
        let tri = [(-10.0, 10.0), (30.0, 10.0), (30.0, 40.0)].map(|(x, y)| PtF::new(x, y));
        let (out, r) = cut_shape(&img, &tri).unwrap();
        assert_eq!(r, PxRect::new(0, 10, 30, 30));
        assert_eq!((out.width, out.height), (30, 30));
        let px = out.data.as_chunks::<4>().0;
        assert_eq!(px[2 * 30 + 25], [200, 100, 50, 255]);
        // Outside: no alpha and no color either.
        assert_eq!(px[28 * 30 + 2], [0; 4]);
        // The slanted edge is smooth.
        assert!(px.iter().any(|p| p[3] > 0 && p[3] < 255));

        // No area: a point, a straight line, nothing, or a shape off the picture.
        let line = [PtF::new(5.0, 5.0), PtF::new(5.0, 5.0)];
        assert!(cut_shape(&img, &line).is_none());
        assert!(cut_shape(&img, &[]).is_none());
        let away = tri.map(|p| PtF::new(p.x + 500.0, p.y));
        assert!(cut_shape(&img, &away).is_none());
    }
    use crate::annotate::render as flatten;

    const ALL: [PictureEdit; 6] = [
        PictureEdit::RotateLeft,
        PictureEdit::RotateRight,
        PictureEdit::FlipHorizontal,
        PictureEdit::FlipVertical,
        PictureEdit::CutOut {
            axis: Axis::Rows,
            from: 20,
            to: 33,
        },
        PictureEdit::CutOut {
            axis: Axis::Columns,
            from: 40,
            to: 51,
        },
    ];

    fn fonts() -> &'static Fonts {
        static FONTS: std::sync::OnceLock<Fonts> = std::sync::OnceLock::new();
        FONTS.get_or_init(|| Fonts::load_system().expect("fonts"))
    }

    /// Every pixel its own color.
    fn gradient(w: u32, h: u32) -> Rgba {
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set_pixel(x, y, [x as u8, y as u8, (x * y % 251) as u8, 255]);
            }
        }
        img
    }

    fn whole(img: Rgba) -> Picture {
        Picture {
            crop: img.bounds(),
            image: Arc::new(img),
        }
    }

    #[test]
    fn pixels_go_where_they_belong() {
        let img = gradient(5, 3);
        let r = img.rotated_right();
        assert_eq!((r.width, r.height), (3, 5));
        // The top-left corner goes to the top right.
        assert_eq!(r.pixel(2, 0), img.pixel(0, 0));
        assert_eq!(r.pixel(0, 4), img.pixel(4, 2));
        assert_eq!(r.rotated_left(), img);
        assert_eq!(
            img.rotated_left().rotated_left(),
            img.rotated_right().rotated_right()
        );
        assert_eq!(img.flipped_horizontal().pixel(0, 1), img.pixel(4, 1));
        assert_eq!(img.flipped_vertical().pixel(3, 0), img.pixel(3, 2));
        assert_eq!(
            img.flipped_horizontal().flipped_vertical(),
            img.rotated_left().rotated_left()
        );
        let cut = img.without_rows(1, 2);
        assert_eq!((cut.width, cut.height), (5, 2));
        assert_eq!(cut.pixel(4, 1), img.pixel(4, 2));
        let cut = img.without_columns(0, 3);
        assert_eq!((cut.width, cut.height), (2, 3));
        assert_eq!(cut.pixel(0, 2), img.pixel(3, 2));
    }

    #[test]
    fn a_crop_shows_the_same_part() {
        let img = gradient(90, 60);
        let pic = Picture {
            image: Arc::new(img),
            crop: PxRect::new(7, 5, 70, 45),
        };
        let shown = |p: &Picture| p.image.crop(p.crop);
        for edit in ALL {
            let got = edit.apply(&pic).expect("changes");
            let alone = edit.apply(&whole(shown(&pic))).expect("changes");
            assert_eq!(shown(&got), shown(&alone), "{edit:?}");
        }
        let half = PictureEdit::Resize { w: 35, h: 20 };
        let got = half.apply(&pic).expect("changes");
        assert_eq!((got.crop.w, got.crop.h), (35, 20));
        assert_eq!(got.image.bounds().intersect(&got.crop), Some(got.crop));
    }

    /// Drawing and then changing the picture gives what changing it and then drawing gives.
    #[test]
    fn annotations_move_with_the_picture() {
        let base = gradient(120, 80);
        let mut doc = Doc::new(120, 80);
        let plain = Style {
            shadow: false,
            width: 0.0,
            ..Style::default()
        };
        doc.add(
            ShapeKind::Redact {
                rect: RectF::new(10.0, 12.0, 60.0, 14.0),
            },
            plain.clone(),
        );
        let mut picture = Rgba::filled(30, 20, [255, 0, 0, 255]);
        for y in 0..20 {
            picture.set_pixel(0, y, [0, 0, 255, 255]);
            picture.set_pixel(1, y, [0, 0, 255, 255]);
        }
        doc.add(
            ShapeKind::Image {
                rect: RectF::new(35.0, 28.0, 30.0, 20.0),
                image: CursorImage::new(picture),
            },
            plain.clone(),
        );
        // In both strips' way, and gone with neither.
        doc.add(
            ShapeKind::HighlightBox {
                rect: RectF::new(80.0, 40.0, 20.0, 30.0),
            },
            plain,
        );
        let pic = whole(base);
        for edit in ALL {
            let drawn = whole(flatten(&pic.image, &doc, fonts()));
            let want = edit.apply(&drawn).expect("changes").image;
            let mut moved = doc.clone();
            edit.map_doc(&mut moved, pic.crop, fonts());
            let got = edit.apply(&pic).expect("changes").image;
            assert_eq!(
                (moved.base_width, moved.base_height),
                (got.width, got.height)
            );
            let got = flatten(&got, &moved, fonts());
            let off = got
                .data
                .iter()
                .zip(&want.data)
                .filter(|(a, b)| a.abs_diff(**b) > 2)
                .count();
            assert_eq!(off, 0, "{edit:?}");
        }
    }

    #[test]
    fn a_strip_takes_what_lies_in_it() {
        let mut doc = Doc::new(200, 200);
        let line = |y: f32| ShapeKind::Line {
            from: PtF::new(10.0, y),
            to: PtF::new(150.0, y),
        };
        doc.add(line(20.0), Style::default());
        doc.add(line(60.0), Style::default());
        doc.add(line(120.0), Style::default());
        doc.add(
            ShapeKind::Redact {
                rect: RectF::new(0.0, 52.0, 20.0, 20.0),
            },
            Style::default(),
        );
        let cut = PictureEdit::CutOut {
            axis: Axis::Rows,
            from: 50,
            to: 100,
        };
        cut.map_doc(&mut doc, PxRect::new(0, 0, 200, 200), fonts());
        let ys: Vec<f32> = doc
            .shapes
            .iter()
            .filter_map(|s| match s.kind {
                ShapeKind::Line { from, .. } => Some(from.y),
                _ => None,
            })
            .collect();
        assert_eq!(ys, vec![20.0, 70.0]);
        assert_eq!(doc.shapes.len(), 2, "the box went with its strip");
        assert_eq!(doc.base_height, 150);

        let pic = whole(gradient(40, 40));
        let all = PictureEdit::CutOut {
            axis: Axis::Columns,
            from: -5,
            to: 60,
        };
        assert!(all.apply(&pic).is_none(), "something has to stay");
    }

    /// Text typed over words keeps hiding them when the picture turns under it.
    #[test]
    fn covered_words_stay_covered_when_turned() {
        let mut base = Rgba::filled(200, 100, [255; 4]);
        for y in 42..52 {
            for x in 32..70 {
                base.set_pixel(x, y, [255, 0, 0, 255]);
            }
        }
        let mut doc = Doc::new(200, 100);
        doc.add(
            ShapeKind::Text {
                pos: PtF::new(30.0, 38.0),
                text: "covered".into(),
                size: 16.0,
                background: Some([255; 4]),
                bold: false,
                width: None,
                cover: true,
            },
            Style {
                color: [0, 0, 0, 255],
                shadow: false,
                ..Style::default()
            },
        );
        let red = |img: &Rgba| {
            let px = img.data.as_chunks::<4>().0;
            px.iter().filter(|p| p[0] > 200 && p[1] < 80).count()
        };
        let pic = whole(base);
        assert_eq!(red(&flatten(&pic.image, &doc, fonts())), 0);
        for edit in ALL {
            let mut moved = doc.clone();
            edit.map_doc(&mut moved, pic.crop, fonts());
            let img = edit.apply(&pic).expect("changes").image;
            assert_eq!(red(&flatten(&img, &moved, fonts())), 0, "{edit:?}");
        }
    }

    #[test]
    fn resizing_scales_strokes_and_text() {
        let mut doc = Doc::new(200, 100);
        doc.add(
            ShapeKind::Text {
                pos: PtF::new(40.0, 20.0),
                text: "x".into(),
                size: 20.0,
                background: None,
                bold: false,
                width: Some(80.0),
                cover: false,
            },
            Style {
                width: 6.0,
                ..Style::default()
            },
        );
        doc.add(
            ShapeKind::Blur {
                rect: RectF::new(11.0, 11.0, 21.0, 21.0),
                radius: 8.0,
            },
            Style::default(),
        );
        let half = PictureEdit::Resize { w: 100, h: 50 };
        half.map_doc(&mut doc, PxRect::new(0, 0, 200, 100), fonts());
        let ShapeKind::Text {
            pos, size, width, ..
        } = &doc.shapes[0].kind
        else {
            panic!("text stays text");
        };
        assert_eq!(
            (pos.x, pos.y, *size, *width),
            (20.0, 10.0, 10.0, Some(40.0))
        );
        assert_eq!(doc.shapes[0].style.width, 3.0);
        // 5.5..16 grows to whole pixels: nothing at its edge shows.
        let ShapeKind::Blur { rect, radius } = doc.shapes[1].kind else {
            panic!("blur stays blur");
        };
        assert_eq!((rect.x, rect.w, radius), (5.0, 11.0, 4.0));

        let img = Rgba::filled(64, 64, [10, 200, 30, 255]);
        assert_eq!(
            img.resized(100, 30),
            Rgba::filled(100, 30, [10, 200, 30, 255])
        );
        assert!(
            PictureEdit::Resize { w: 64, h: 64 }
                .apply(&whole(img))
                .is_none()
        );
    }
}
