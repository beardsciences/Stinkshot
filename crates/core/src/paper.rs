//! Where a picture goes on printed pages.

use std::ops::Range;

use crate::image::Rgba;

/// The printable area of a sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paper {
    /// Printer dots.
    pub w: i32,
    pub h: i32,
    pub dpi_x: f32,
    pub dpi_y: f32,
}

/// What one sheet shows: these rows of the picture, in this box (printer dots).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub rows: Range<u32>,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Screen pixels per inch of paper at full size.
const SCREEN_DPI: f32 = 96.0;
/// A picture this much too long for a page is made smaller; a longer one gets more pages.
const SHRINK: f32 = 1.5;

/// The pages of `img`: at its screen size or smaller, as wide as the paper allows, and over
/// several pages when it is long (a scrolling capture).
pub fn layout(img: &Rgba, paper: Paper) -> Vec<Page> {
    let (w, h) = (img.width as f32, img.height as f32);
    let usable = paper.w > 0 && paper.h > 0 && paper.dpi_x > 0.0 && paper.dpi_y > 0.0;
    if w < 1.0 || h < 1.0 || !usable {
        return Vec::new();
    }
    // Inches: printers can have other dots across than down.
    let (pw, ph) = (paper.w as f32 / paper.dpi_x, paper.h as f32 / paper.dpi_y);
    let mut k = (1.0 / SCREEN_DPI).min(pw / w);
    if h * k > ph && h * k <= ph * SHRINK {
        k = ph / h;
    }
    let dots = |v: f32, dpi: f32, max: i32| ((v * dpi).round() as i32).clamp(1, max);
    let dw = dots(w * k, paper.dpi_x, paper.w);
    let x = (paper.w - dw) / 2;
    if h * k <= ph * 1.0001 {
        let dh = dots(h * k, paper.dpi_y, paper.h);
        return vec![Page {
            rows: 0..img.height,
            x,
            y: (paper.h - dh) / 2,
            w: dw,
            h: dh,
        }];
    }
    let fit = ((ph / k).floor() as u32).max(1);
    let mut pages = Vec::new();
    let mut from = 0;
    while from < img.height {
        let to = if img.height - from <= fit {
            img.height
        } else {
            gap_before(img, from + fit, fit / 8)
        };
        pages.push(Page {
            rows: from..to,
            x,
            y: 0,
            w: dw,
            h: dots((to - from) as f32 * k, paper.dpi_y, paper.h),
        });
        from = to;
    }
    pages
}

/// The last row up to `reach` above `at` that is all one color: a page that ends there does
/// not cut a line of text in half. `at` itself when there is none.
fn gap_before(img: &Rgba, at: u32, reach: u32) -> u32 {
    let row = img.width as usize * 4;
    (0..reach.min(at.saturating_sub(1)))
        .map(|up| at - up)
        .find(|y| {
            let r = &img.data[*y as usize * row..(*y as usize + 1) * row];
            r.as_chunks::<4>().0.iter().all(|p| p[..] == r[..4])
        })
        .unwrap_or(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letter at 300 dpi with quarter inch margins: 8 x 10.5 inches.
    const LETTER: Paper = Paper {
        w: 2400,
        h: 3150,
        dpi_x: 300.0,
        dpi_y: 300.0,
    };

    fn stripes(w: u32, h: u32, blank_every: u32) -> Rgba {
        let mut img = Rgba::new(w, h);
        for (i, px) in img.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let ink = y % blank_every != 0 && x % 2 == 0;
            *px = if ink { [0, 0, 0, 255] } else { [255; 4] };
        }
        img
    }

    #[test]
    fn a_small_picture_keeps_its_size_and_sits_in_the_middle() {
        let p = layout(&stripes(96, 192, 9), LETTER);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].w, p[0].h), (300, 600));
        assert_eq!((p[0].x, p[0].y), (1050, 1275));
        assert_eq!(p[0].rows, 0..192);
    }

    #[test]
    fn a_wide_picture_shrinks_to_the_paper() {
        let p = layout(&stripes(3840, 2160, 9), LETTER);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].x, p[0].w, p[0].h), (0, 2400, 1350));
        // A little too tall: smaller, not a second page with a few rows.
        let p = layout(&stripes(700, 1200, 9), LETTER);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].y, p[0].h), (0, 3150));
        // Dots that are not square: the picture keeps its shape.
        let odd = Paper {
            dpi_x: 600.0,
            w: 4800,
            ..LETTER
        };
        let p = layout(&stripes(96, 96, 9), odd);
        assert_eq!((p[0].w, p[0].h), (600, 300));
    }

    #[test]
    fn a_long_picture_goes_over_pages_between_lines() {
        let img = stripes(768, 5000, 20);
        let p = layout(&img, LETTER);
        // 8 inches wide, so 1008 rows a page.
        assert_eq!(p.len(), 5);
        assert_eq!(p[0].rows.start, 0);
        assert_eq!(p[4].rows.end, 5000);
        for (a, b) in p.iter().zip(&p[1..]) {
            assert_eq!(a.rows.end, b.rows.start);
            assert_eq!(a.rows.end % 20, 0, "ends at a blank row");
            assert!(a.rows.len() <= 1008 && a.rows.len() > 880);
        }
        assert!(p.iter().all(|p| p.w == 2400 && p.y == 0 && p.h <= 3150));
        // Nothing blank anywhere: full pages.
        let mut busy = stripes(768, 3000, 20);
        for px in busy.data.as_chunks_mut::<4>().0.chunks_mut(768) {
            px[1] = [9, 9, 9, 255];
        }
        let p = layout(&busy, LETTER);
        assert_eq!(p[0].rows, 0..1008);
    }

    #[test]
    fn nothing_to_print() {
        assert!(layout(&Rgba::new(0, 0), LETTER).is_empty());
        assert!(layout(&stripes(5, 5, 9), Paper { w: 0, ..LETTER }).is_empty());
    }
}
