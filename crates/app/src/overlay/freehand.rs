//! Freehand capture: draw around an area of the frozen screen. What is outside the line is
//! left out (transparent), and the picture opens in the editor like a multi-region one.

use egui::{Color32, Pos2, Shape, Stroke};
use stinkshot_core::geom::PtF;
use stinkshot_core::{PxRect, Rgba, picture};

use super::ops::opens_right_away;
use super::{Drag, Kind, Overlay, Tool, hover};
use crate::state::Shared;

/// A line whose box is smaller than this (canvas px, either side) was a click.
const MIN_SIDE: i32 = 4;

/// The part of `screen` inside the line, and its place there. None for a click or a line
/// without an area.
fn cut(screen: &Rgba, points: &[(f32, f32)]) -> Option<(Rgba, PxRect)> {
    let pts: Vec<PtF> = points.iter().map(|p| PtF::new(p.0, p.1)).collect();
    picture::cut_shape(screen, &pts).filter(|(_, r)| r.w >= MIN_SIDE && r.h >= MIN_SIDE)
}

impl Overlay {
    /// The next press draws a line instead of a box.
    pub(super) fn draws_freehand(&self) -> bool {
        self.freehand && self.sel.is_none() && matches!(self.kind, Kind::Capture)
    }

    /// One frame of drawing; the area is captured on release.
    pub(super) fn continue_freehand(
        &mut self,
        mut points: Vec<(f32, f32)>,
        p: (f32, f32),
        released: bool,
        shared: &mut Shared,
    ) {
        let far = |l: &(f32, f32)| (l.0 - p.0).abs() + (l.1 - p.1).abs() >= 1.0;
        if points.last().is_none_or(far) {
            points.push(p);
        }
        if !released {
            self.drag = Drag::Freehand { points };
            return;
        }
        let Some((img, rect)) = cut(&self.frozen_image, &points) else {
            return;
        };
        let source = self.source_info(rect);
        // The pointer comes along where it is part of the area.
        let mut cursors = self.cursors_for_combine();
        cursors.retain(|(r, _, _)| {
            let (x, y) = (r.x + r.w / 2 - rect.x, r.y + r.h / 2 - rect.y);
            x >= 0
                && y >= 0
                && x < rect.w
                && y < rect.h
                && img.data[((y * rect.w + x) * 4 + 3) as usize] > 0
        });
        log::info!(
            "overlay: freehand area {:?} from {} points",
            hover::local_to_virtual(rect, self.bounds),
            points.len()
        );
        let tool = self.region_tool(false);
        self.set_tool(Tool::Select);
        self.edit_composed(img, source, cursors, &[(rect, (0, 0))]);
        self.start_with_tool(tool);
        if opens_right_away(self.after_region, false) {
            self.open_in_window(shared);
        }
    }

    /// The line so far, with the straight line that will close it.
    pub(super) fn paint_freehand(&self, painter: &egui::Painter, ppp: f32, accent: Color32) {
        let Drag::Freehand { points } = &self.drag else {
            return;
        };
        let line: Vec<Pos2> = points
            .iter()
            .map(|p| {
                let (x, y) = self.view.to_screen(*p);
                Pos2::new(x / ppp, y / ppp)
            })
            .collect();
        let (Some(first), Some(last)) = (line.first(), line.last()) else {
            return;
        };
        let closing = [*last, *first];
        // Dark under the accent color, so the line shows on any picture.
        for stroke in [
            Stroke::new(4.0, Color32::from_black_alpha(140)),
            Stroke::new(2.0, accent),
        ] {
            painter.add(Shape::line(line.clone(), stroke));
            painter.extend(Shape::dashed_line(&closing, stroke, 6.0, 5.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::editor_tests::overlay;
    use super::*;
    use crate::overlay::ui::CaptureMode;

    fn screen() -> Rgba {
        let mut s = Rgba::new(200, 160);
        s.data.fill(255);
        s
    }

    #[test]
    fn drawing_around_an_area_opens_it_in_the_editor() {
        let dir = crate::ui_tests::scratch("freehand");
        let mut sh = crate::ui_tests::shared(&dir);
        let mut o = overlay(screen());
        o.sel = None;
        o.set_mode(CaptureMode::Freehand, &mut sh);
        assert!(o.draws_freehand());
        assert_eq!(o.capture_mode(), CaptureMode::Freehand);

        // A click does nothing: the line can still be drawn.
        o.continue_freehand(vec![(20.0, 20.0)], (21.0, 20.0), true, &mut sh);
        assert!(o.draws_freehand());

        // A triangle: its corner stays, the far one outside the line is empty.
        let line = vec![(20.0, 20.0), (120.0, 20.0)];
        o.continue_freehand(line, (20.0, 100.0), true, &mut sh);
        assert!(matches!(o.kind, Kind::Annotate));
        let img = o.orig.clone().unwrap();
        assert_eq!((img.width, img.height), (100, 80));
        let at = |x: u32, y: u32| {
            let i = ((y * img.width + x) * 4) as usize;
            [
                img.data[i],
                img.data[i + 1],
                img.data[i + 2],
                img.data[i + 3],
            ]
        };
        assert_eq!(at(5, 5), [255; 4]);
        assert_eq!(at(95, 75), [0; 4]);
        assert!(
            o.combined,
            "the empty part shows as empty, not as the screen"
        );
    }

    #[test]
    fn other_modes_draw_boxes_again() {
        let dir = crate::ui_tests::scratch("freehand-modes");
        let mut sh = crate::ui_tests::shared(&dir);
        let mut o = overlay(screen());
        o.sel = None;
        o.set_mode(CaptureMode::Freehand, &mut sh);
        o.set_mode(CaptureMode::Region, &mut sh);
        assert!(!o.draws_freehand());
        assert_eq!(o.capture_mode(), CaptureMode::Region);
    }
}
