//! Pointer handling: hover snapping, region dragging, selection resize/move, shape
//! creation, selection (click, Shift+click, marquee), moving and resizing with smart
//! guides, zoom and pan, the eyedropper, and caret placement while typing on the image.

use stinkshot_core::annotate;
use stinkshot_core::picture::PictureEdit;

use super::selection::{handle_pos, hit_handle, px_to_f, resize_px_rect};
use super::shapes::ShapeHandle;
use super::*;

/// A Text tool drag at least this wide (screen points) draws a fixed box.
const TEXT_BOX_MIN_PT: f32 = 12.0;

fn dist2(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn round_pt(p: (f32, f32)) -> (i32, i32) {
    (p.0.round() as i32, p.1.round() as i32)
}

/// Frames in a row Windows must say that the button is up before a drag ends without its
/// release: the release may still be on its way.
const LOST_AFTER_FRAMES: u8 = 3;

/// What a press outside the selected region does with the current tool.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outside {
    NewRegion,
    /// Draw, from the nearest edge of the picture.
    Draw,
    Nothing,
}

fn handle_cursor(h: Handle8) -> CursorIcon {
    match h {
        Handle8::TopLeft | Handle8::BottomRight => CursorIcon::ResizeNwSe,
        Handle8::TopRight | Handle8::BottomLeft => CursorIcon::ResizeNeSw,
        Handle8::Top | Handle8::Bottom => CursorIcon::ResizeVertical,
        Handle8::Left | Handle8::Right => CursorIcon::ResizeHorizontal,
    }
}

/// Cursor for a shape handle: resize arrows on box handles, a grab hand on points.
fn shape_handle_cursor(h: ShapeHandle, dragging: bool) -> CursorIcon {
    match h {
        ShapeHandle::Rect(h) | ShapeHandle::Src(h) => handle_cursor(h),
        ShapeHandle::P1 | ShapeHandle::P2 | ShapeHandle::Mid | ShapeHandle::Tail => {
            if dragging {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            }
        }
    }
}

impl Overlay {
    /// A gesture is in progress, the button is up, and its release never arrived (a UAC
    /// prompt or the lock screen took the mouse). egui goes on reporting the button as held
    /// then, so in a real window Windows is asked as well.
    fn release_lost(&mut self, ctx: &Context, inp: &Input) -> bool {
        use stinkshot_platform::input;
        let held = inp.down && !inp.released && !inp.pressed;
        let up = held
            && !matches!(self.drag, Drag::None)
            && self.on_screen
            && input::SUPPORTED
            // Touch and pen drags do not hold a mouse button.
            && !ctx.input(|i| i.any_touches())
            && !input::primary_button_down();
        self.up_frames = if up {
            self.up_frames.saturating_add(1)
        } else {
            0
        };
        if up {
            ctx.request_repaint();
        }
        self.up_frames >= LOST_AFTER_FRAMES || !(inp.down || inp.released || inp.pressed)
    }

    /// Where an edge dragged to `p` goes, for a pointer that is `grab` away from the edge.
    /// The pointer stops at a monitor's first and last pixel, so there it means the monitor's
    /// edge: the last column and row could not be selected otherwise.
    pub(super) fn edge_at(&self, p: (f32, f32), grab: (f32, f32)) -> (i32, i32) {
        let at = round_pt((p.0 + grab.0, p.1 + grab.1));
        if matches!(self.kind, Kind::Annotate) || !self.view.is_identity() {
            return at;
        }
        let (x, y) = round_pt(p);
        let (m, _) = self.monitor_at((x, y));
        let axis = |v: i32, at: i32, first: i32, end: i32| {
            if v >= end - 1 {
                end
            } else if v <= first {
                first
            } else {
                at
            }
        };
        (
            axis(x, at.0, m.x, m.right()),
            axis(y, at.1, m.y, m.bottom()),
        )
    }

    /// Once something is drawn, a press outside must not pick a new region: that would pull
    /// the picture out from under the drawing.
    pub(super) fn press_outside(&self) -> Outside {
        let drawn = !self.doc.shapes.is_empty() && !self.only_untouched_cursor();
        if self.can_start_region() && !drawn {
            return Outside::NewRegion;
        }
        match self.tool {
            Tool::SelectText | Tool::Measure if self.can_start_region() => Outside::Nothing,
            // These place something where they are clicked.
            Tool::Text | Tool::Step | Tool::Stamp => Outside::Nothing,
            Tool::Magnifier if self.magnifier_source.is_some() => Outside::Nothing,
            _ => Outside::Draw,
        }
    }

    /// Rect being dragged out (canvas px) for painting, if a region drag is active.
    pub(super) fn preview_rect(&self, shift: bool) -> Option<PxRect> {
        if let Drag::Selecting {
            anchor,
            cur,
            moved: true,
            ..
        } = &self.drag
        {
            let r = selection::drag_rect(
                self.edge_at(*anchor, (0.0, 0.0)),
                self.edge_at(*cur, (0.0, 0.0)),
                self.local_bounds(),
                self.effective_aspect(shift && !self.adding_region),
            );
            return Some(r);
        }
        None
    }

    /// Marquee rectangle (image px) while rubber-band selecting.
    pub(super) fn marquee_rect(&self) -> Option<RectF> {
        match &self.drag {
            Drag::Marquee { start, cur, .. } => Some(RectF::from_points(*start, *cur)),
            _ => None,
        }
    }

    /// Render the exact pixels of the text shapes among `ids` for the move that starts now.
    fn start_move_patches(&mut self, ctx: &Context, ids: &[ShapeId]) {
        self.move_patches.clear();
        for id in ids {
            let Some(shape) = self.doc.get(*id).filter(|s| shapes::is_textual(&s.kind)) else {
                continue;
            };
            let Some((r, img)) = stinkshot_core::annotate::render_shape_patch(shape, &self.fonts)
            else {
                continue;
            };
            let ci = egui::ColorImage::from_rgba_unmultiplied(
                [img.width as usize, img.height as usize],
                &img.data,
            );
            let tex = ctx.load_texture("ov-text-move", ci, egui::TextureOptions::LINEAR);
            self.move_patches.push(MovePatch {
                shape: shape.clone(),
                rect: RectF::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32),
                tex,
            });
        }
    }

    /// The tie of the region a drag started from (`selection::SnapTie`); None with Alt.
    fn tie_for(&self, start_sel: PxRect, alt: bool) -> Option<selection::SnapTie> {
        if alt || !matches!(self.kind, Kind::Capture) {
            return None;
        }
        self.snap_ties
            .iter()
            .rev()
            .find(|t| t.region == start_sel)
            .cloned()
    }

    /// Edges and centres the dragged shapes snap to: the other shapes and the image.
    fn snap_targets(&self, exclude: &[ShapeId]) -> Vec<RectF> {
        let measure = self.measurer();
        let (w, h) = self.image_size();
        let mut v: Vec<RectF> = self
            .doc
            .shapes
            .iter()
            .filter(|s| !exclude.contains(&s.id))
            .map(|s| shapes::bounds(s, &measure))
            .collect();
        v.push(RectF::new(0.0, 0.0, w, h));
        v
    }

    pub(super) fn handle_pointer(&mut self, ctx: &Context, shared: &mut Shared, inp: &Input) {
        let ppp = ctx.pixels_per_point();
        self.snap_edges = shared.config.capture.snap_to_elements;
        if let Some(p) = inp.pos {
            self.last_pointer = Some(p);
        }
        if let Some(s) = inp.spos {
            self.last_screen = Some(s);
        }
        if self.edit.is_none() && self.exact_open && inp.pressed && !inp.over_ui {
            self.exact_open = false;
        }

        // The wheel scrolls the cheat sheet when the window is too short for all of it.
        if self.help_open && inp.wheel.y != 0.0 {
            self.help_scroll = (self.help_scroll - inp.wheel.y).clamp(0.0, self.help_scroll_max);
        }
        // Ctrl+wheel zooms around the cursor; the plain wheel scrolls a zoomed view.
        if self.sel.is_some() && !inp.over_ui && !self.help_open {
            if (inp.zoom - 1.0).abs() > 1e-4
                && let Some(s) = inp.spos
            {
                self.set_view(view::zoom_by(self.view, s, inp.zoom, self.scale));
            } else if inp.wheel != Vec2::ZERO && !self.view.is_identity() {
                let d = if inp.shift && inp.wheel.x == 0.0 {
                    (inp.wheel.y * ppp, 0.0)
                } else {
                    (inp.wheel.x * ppp, inp.wheel.y * ppp)
                };
                self.set_view(self.view.pan(d));
            }
        }

        // Middle drag pans (any tool, any time a selection exists).
        if matches!(self.drag, Drag::None)
            && inp.middle_pressed
            && self.sel.is_some()
            && !inp.over_ui
            && let Some(s) = inp.spos
        {
            self.drag = Drag::Pan {
                start: s,
                view: self.view,
            };
        }
        if let Drag::Pan { start, view } = self.drag {
            if let Some(s) = inp.spos {
                self.set_view(view.pan((s.0 - start.0, s.1 - start.1)));
            }
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            if !inp.middle_down && !inp.down {
                self.drag = Drag::None;
            }
            return;
        }

        let lost = self.release_lost(ctx, inp);
        if matches!(self.drag, Drag::Ignore) {
            if !inp.down || inp.released || lost {
                self.drag = Drag::None;
                if std::mem::take(&mut self.tray_double_pending) {
                    self.cancel(shared);
                    shared.outbox.push(Command::TrayDoubleClick);
                }
            }
            return;
        }

        // A lost button-up ends the gesture like a release, so nothing stays stuck to the
        // pointer.
        let ended;
        let inp = if lost && !matches!(self.drag, Drag::None) {
            ended = Input {
                released: true,
                ..inp.clone()
            };
            &ended
        } else {
            inp
        };

        if matches!(self.drag, Drag::None) {
            if inp.pressed && self.help_open {
                // A click closes the cheat sheet and does nothing else.
                self.help_open = false;
                self.drag = Drag::Ignore;
                return;
            }
            if inp.pressed && inp.over_ui {
                self.drag = Drag::Ignore;
                return;
            }
            // The second click of a double click on the tray icon lands here when the
            // overlay opened under the cursor in time: that means History, not a capture.
            if inp.pressed
                && self.sel.is_none()
                && let Some(p) = inp.pos
                && is_tray_double_click(
                    self.from_tray_click,
                    self.opened_at.elapsed(),
                    self.cursor_local,
                    (p.0.floor() as i32, p.1.floor() as i32),
                )
            {
                // Swallow the press and act on the release (see `tray_double_pending`).
                self.tray_double_pending = true;
                self.drag = Drag::Ignore;
                return;
            }
            if self.picker_mode() {
                // Pick Color: no regions or snapping, a click copies the pixel.
                ctx.set_cursor_icon(CursorIcon::Crosshair);
                if inp.pressed
                    && let Some(p) = inp.pos
                {
                    let c = self.sample_at(p);
                    self.pick_and_close(shared, c);
                    self.drag = Drag::Ignore;
                }
                return;
            }
            if inp.pressed {
                if let Some(p) = inp.pos {
                    self.popup = None;
                    if self.text_press(p, inp, ppp) {
                        return;
                    }
                    self.commit_text();
                    self.begin_press(ctx, shared, p, inp, ppp);
                }
            } else {
                self.hover_update(ctx, shared, inp, ppp);
                return;
            }
        }
        if !matches!(self.drag, Drag::None | Drag::Ignore) {
            self.continue_drag(ctx, shared, inp, ppp);
        }
    }

    // ---------------------------------------------------------------- hover

    fn hover_update(&mut self, ctx: &Context, shared: &mut Shared, inp: &Input, ppp: f32) {
        self.hover_handle = None;
        let Some(p) = inp.pos else { return };
        if inp.over_ui {
            return;
        }
        if self.sel.is_none() {
            if !self.draws_freehand() {
                self.update_snap(ctx, shared, p, inp);
            }
            ctx.set_cursor_icon(CursorIcon::Crosshair);
            return;
        }
        // Adding a region: highlight the window or element under the cursor (click adds it).
        let outside = self.sel.is_some_and(|s| {
            !s.contains(PxPoint {
                x: p.0.floor() as i32,
                y: p.1.floor() as i32,
            })
        });
        if self.add_armed(inp.shift)
            && outside
            && self.region_at(p).is_none()
            // With something drawn the press only says that regions come first.
            && (self.doc.shapes.is_empty() || self.only_untouched_cursor())
            && self.handle_under(p, ppp).is_none()
        {
            self.update_snap(ctx, shared, p, inp);
            ctx.set_cursor_icon(CursorIcon::Crosshair);
            return;
        }
        self.hover = None;
        if self.edit.is_some() {
            let over_text = self
                .edit
                .as_ref()
                .and_then(|e| self.doc.get(e.id))
                .is_some_and(|s| {
                    let m = self.measurer();
                    shapes::bounds(s, &m)
                        .expand(self.pt_to_img(4.0, ppp))
                        .contains(self.to_image(p))
                });
            if over_text {
                ctx.set_cursor_icon(CursorIcon::Text);
            }
            return;
        }
        if self.picking {
            ctx.set_cursor_icon(CursorIcon::Crosshair);
            return;
        }
        if inp.space && (self.pan_on_space()) {
            ctx.set_cursor_icon(CursorIcon::Grab);
            return;
        }
        if self.cutting {
            ctx.set_cursor_icon(CursorIcon::Crosshair);
            return;
        }
        if let (Some(_), true) = (self.magnifier_source, self.tool == Tool::Magnifier) {
            self.magnifier_cursor = Some(self.to_image(p));
        }
        self.hover_handle = self.handle_under(p, ppp);
        if self.select_text_active() {
            let on_word = self.select_text_hover(p);
            if !on_word {
                ctx.set_cursor_icon(CursorIcon::Default);
                return;
            }
        }
        ctx.set_cursor_icon(self.cursor_for(p, ppp));
    }

    /// Space+drag pans when the view is zoomed or in the editor; otherwise it moves the
    /// region (the long-standing capture gesture).
    fn pan_on_space(&self) -> bool {
        !self.view.is_identity() || matches!(self.kind, Kind::Annotate)
    }

    fn handle_under(&self, p: (f32, f32), ppp: f32) -> Option<HoverHandle> {
        let measure = self.measurer();
        let img = self.to_image(p);
        if self.annotating()
            && let Some(s) = self.sel_one().and_then(|id| self.doc.get(id))
            && let Some(h) =
                shapes::hit_handle(s, img, self.pt_to_img(SHAPE_HANDLE_PT, ppp), &measure)
        {
            return Some(HoverHandle::Shape(h));
        }
        let sel = self.sel?;
        if self.sel_editable()
            && self.tool == Tool::Select
            && let Some(h) = hit_handle(px_to_f(sel), p, self.pt_to_canvas(SEL_HANDLE_PT, ppp))
        {
            return Some(HoverHandle::Sel(h));
        }
        None
    }

    fn update_snap(&mut self, ctx: &Context, shared: &Shared, p: (f32, f32), inp: &Input) {
        let local = (p.0.floor() as i32, p.1.floor() as i32);
        let abs = PxPoint {
            x: local.0 + self.bounds.x,
            y: local.1 + self.bounds.y,
        };
        // Only what is visible at the point: the topmost window over the full Z-ordered
        // stack (untitled popups and our own capturable windows included), with element
        // rects clipped to the part of it no other window covers.
        let target = hover::hover_target(&self.layers, abs);
        let (mon_local, _) = self.monitor_at(local);
        let mon_abs = hover::local_to_virtual(mon_local, self.bounds);

        let mut rects: Vec<PxRect> = Vec::new();
        let mut labels: Vec<stinkshot_platform::uia::ElementLabel> = Vec::new();
        let uia = target.as_ref().and_then(|t| t.uia);
        // Window mode (mode strip) snaps to whole windows only.
        if let (Some(s), true, Some(t)) = (
            &self.snapper,
            shared.config.capture.snap_to_elements && !self.window_only,
            target.as_ref().filter(|t| t.uia.is_some()),
        ) {
            if self.snap_req != Some(abs) {
                if let Some(h) = uia {
                    s.request(h, abs);
                }
                self.snap_req = Some(abs);
            }
            if let Some(res) = s.latest() {
                // Ignore results that belong to another window than the one under the cursor.
                if hover::result_matches_window(res.rects.last(), t.frame) {
                    for (i, r) in occlusion::clip_chain(&res.rects, abs, &t.occluders) {
                        rects.push(r);
                        labels.push(res.labels.get(i).cloned().unwrap_or_default());
                    }
                }
                if res.point != abs {
                    ctx.request_repaint_after(Duration::from_millis(16));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }

        // No element chain (snapping off, our own window, UIA pending or failed): still
        // offer the window levels, so wheel-up reaches the whole window.
        if rects.is_empty()
            && let Some(t) = target.as_ref()
        {
            for r in &t.levels {
                rects.push(*r);
                labels.push(stinkshot_platform::uia::ElementLabel {
                    control: "Window",
                    name: String::new(),
                });
            }
        }

        let sig = rects.first().copied();
        if sig != self.snap_sig {
            self.snap_sig = sig;
            self.snap_level = 0;
            self.snap_wheel_used = false;
            self.snap_wheel = 0.0;
            // Scrolling capture in a browser: start at the page (its document element), so
            // one click picks the web page without the tabs, address bar or window frame.
            // Elsewhere (Electron and WebView2 apps) the innermost element stays first.
            let in_browser = uia.is_some_and(|h| {
                self.windows
                    .iter()
                    .any(|w| w.hwnd == h && hover::is_browser(&w.process))
            });
            if matches!(self.kind, Kind::Select(RegionPurpose::Scrolling))
                && in_browser
                && let Some(i) = hover::scroll_target_level(&labels)
            {
                self.snap_level = i;
            }
        }
        if inp.wheel.y != 0.0 {
            let (steps, rest) = hover::wheel_steps(self.snap_wheel, inp.wheel.y);
            self.snap_wheel = rest;
            if steps != 0 {
                self.snap_level =
                    hover::cycle_level(self.snap_level, steps, rects.len().saturating_sub(1));
                self.snap_wheel_used = true;
            }
        }
        let picked = hover::pick_snap_rect(
            &rects,
            self.snap_level,
            abs,
            target.as_ref().and_then(|t| t.levels.first().copied()),
            Some(mon_abs),
        );
        self.hover = picked.and_then(|(r, lvl)| {
            self.snap_level = lvl;
            hover::virtual_to_local(r, self.bounds)
        });
        // The chain the highlight belongs to, for tying a clicked region to it.
        self.hover_chain = hover::valid_snap_indices(&rects, abs)
            .into_iter()
            .filter_map(|i| hover::virtual_to_local(rects[i], self.bounds))
            .collect();
        // Name the highlighted element once the user starts wheel-cycling, so it is clear
        // which parent is selected.
        let valid = hover::valid_snap_indices(&rects, abs);
        self.snap_label = match (self.snap_wheel_used, valid.get(self.snap_level)) {
            (true, Some(&i)) if self.hover.is_some() => labels
                .get(i)
                .map(|l| snap_label_text(l.control, &l.name, self.snap_level, valid.len())),
            _ => None,
        };
    }

    fn cursor_for(&self, p: (f32, f32), ppp: f32) -> CursorIcon {
        let Some(sel) = self.sel else {
            return CursorIcon::Crosshair;
        };
        match self.hover_handle {
            Some(HoverHandle::Shape(h)) => return shape_handle_cursor(h, false),
            Some(HoverHandle::Sel(h)) => return handle_cursor(h),
            None => {}
        }
        let measure = self.measurer();
        let img = self.to_image(p);
        let inside = sel.contains(PxPoint {
            x: p.0.floor() as i32,
            y: p.1.floor() as i32,
        });
        match self.tool {
            Tool::Select => {
                if self.annotating()
                    && shapes::hit_test(&self.doc, img, self.pt_to_img(SHAPE_TOL_PT, ppp), &measure)
                        .is_some()
                {
                    CursorIcon::Move
                } else if inside && self.select_drag_moves_region() {
                    CursorIcon::Grab
                } else if inside || matches!(self.kind, Kind::Annotate) {
                    CursorIcon::Crosshair
                } else {
                    CursorIcon::Default
                }
            }
            Tool::Text | Tool::SelectText if inside => CursorIcon::Text,
            _ if inside || self.press_outside() != Outside::Nothing => CursorIcon::Crosshair,
            _ => CursorIcon::Default,
        }
    }

    /// With the Select tool, a drag on empty space inside the region moves the region only
    /// while nothing is drawn (the captured pointer, untouched, does not count); once shapes
    /// exist it draws a selection marquee.
    fn select_drag_moves_region(&self) -> bool {
        matches!(self.kind, Kind::Capture)
            && (self.doc.shapes.is_empty() || self.only_untouched_cursor())
    }

    // ---------------------------------------------------------------- text caret

    /// A press while typing on the image: inside the text it moves the caret (and starts a
    /// selection drag, double click selects a word). Returns true when handled.
    fn text_press(&mut self, p: (f32, f32), inp: &Input, ppp: f32) -> bool {
        let Some(e) = self.edit.as_ref() else {
            return false;
        };
        let Some(shape) = self.doc.get(e.id) else {
            return false;
        };
        let m = self.measurer();
        let img = self.to_image(p);
        if !shapes::bounds(shape, &m)
            .expand(self.pt_to_img(4.0, ppp))
            .contains(img)
        {
            return false;
        }
        let Some(i) = self.caret_at(img) else {
            return false;
        };
        if let Some(e) = self.edit.as_mut() {
            if inp.double_click {
                let r = textedit::word_at(&e.buffer, i);
                e.caret = Caret {
                    anchor: r.start,
                    cursor: r.end,
                };
            } else {
                e.caret.move_to(i, inp.shift);
            }
            e.blink_from = Instant::now();
            e.selecting = !inp.double_click;
        }
        self.drag = Drag::TextSelect;
        true
    }

    // ---------------------------------------------------------------- press

    fn begin_press(
        &mut self,
        ctx: &Context,
        _shared: &mut Shared,
        p: (f32, f32),
        inp: &Input,
        ppp: f32,
    ) {
        if self.draws_freehand() {
            self.hover = None;
            self.drag = Drag::Freehand { points: vec![p] };
            return;
        }
        let Some(sel) = self.sel else {
            self.drag = Drag::Selecting {
                anchor: p,
                start: p,
                cur: p,
                moved: false,
            };
            return;
        };
        // Space+drag pans a zoomed view (and always in the editor).
        if inp.space
            && self.pan_on_space()
            && let Some(s) = inp.spos
        {
            self.drag = Drag::Pan {
                start: s,
                view: self.view,
            };
            return;
        }
        // Eyedropper: a click picks the color under the cursor.
        if self.picking {
            let c = self.sample_picture(p);
            self.picking = false;
            self.set_color([c[0], c[1], c[2], 255]);
            self.drag = Drag::Ignore;
            return;
        }
        if self.cutting {
            let at = self.to_image(p);
            self.drag = Drag::CutOut {
                start: at,
                cur: at,
                start_screen: inp.spos.unwrap_or(p),
            };
            return;
        }
        let measure = self.measurer();
        let img = self.to_image(p);
        let handle_r = self.pt_to_img(SHAPE_HANDLE_PT, ppp);
        let tol = self.pt_to_img(SHAPE_TOL_PT, ppp);
        let local_px = PxPoint {
            x: p.0.floor() as i32,
            y: p.1.floor() as i32,
        };
        let inside = sel.contains(local_px);
        let screen = inp.spos.unwrap_or(p);

        // 1. Handles of the selected annotation.
        if self.annotating()
            && let Some(id) = self.sel_one()
        {
            let hit = self
                .doc
                .get(id)
                .and_then(|s| shapes::hit_handle(s, img, handle_r, &measure));
            if let Some(h) = hit {
                self.live = vec![id];
                self.live_release_pending = false;
                self.drag = Drag::ResizeShape {
                    id,
                    handle: h,
                    pre: self.doc.clone(),
                    start_screen: screen,
                    moved: false,
                };
                return;
            }
        }
        // 2. Selection handles.
        if self.sel_editable()
            && self.tool == Tool::Select
            && let Some(h) = hit_handle(px_to_f(sel), p, self.pt_to_canvas(SEL_HANDLE_PT, ppp))
        {
            let at = handle_pos(px_to_f(sel), h);
            self.drag = Drag::ResizeSel {
                handle: h,
                start_sel: sel,
                grab: (at.0 - p.0, at.1 - p.1),
                start_crop: self.crop,
            };
            return;
        }
        // 3. Space moves the selection (unzoomed capture).
        if inp.space && self.can_start_region() {
            self.drag = Drag::MoveSel {
                start_sel: sel,
                start: p,
            };
            return;
        }
        // 4. Multi-region: an earlier region becomes active, Shift (or the toggle) adds one.
        if !inside && self.press_regions(p, inp.shift) {
            return;
        }
        if !self.annotating() {
            self.hover = None;
            self.drag = Drag::Selecting {
                anchor: p,
                start: p,
                cur: p,
                moved: false,
            };
            return;
        }

        let start_region = |s: &mut Overlay| {
            s.hover = None;
            s.selected.clear();
            s.drag = Drag::Selecting {
                anchor: p,
                start: p,
                cur: p,
                moved: false,
            };
        };

        if !inside && self.tool != Tool::Select {
            match self.press_outside() {
                Outside::NewRegion => return start_region(self),
                Outside::Nothing => {
                    self.drag = Drag::Ignore;
                    return;
                }
                Outside::Draw => {}
            }
        }
        match self.tool {
            Tool::SelectText => {
                self.selected.clear();
                self.select_text_press(p, inp.shift);
            }
            Tool::Measure => {
                self.selected.clear();
                let a = self.ruler_point(p, inp.alt);
                self.ruler = Some((a, a));
                self.drag = Drag::Measure { a };
            }
            Tool::Select => {
                if let Some(id) = shapes::hit_test(&self.doc, img, tol, &measure) {
                    let mut toggled = false;
                    if inp.shift {
                        if let Some(i) = self.selected.iter().position(|s| *s == id) {
                            self.selected.remove(i);
                            self.drag = Drag::Ignore;
                            return;
                        }
                        self.selected.push(id);
                        toggled = true;
                    } else if !self.selected.contains(&id) {
                        self.select_only(id);
                    }
                    let ids = self.selected.clone();
                    self.drag = Drag::MoveShapes {
                        bbox: shapes::group_bounds(&self.doc, &ids, &measure),
                        ids,
                        start: img,
                        start_screen: screen,
                        applied: (0.0, 0.0),
                        pre: self.doc.clone(),
                        moved: false,
                        toggled,
                    };
                } else if inside && self.select_drag_moves_region() && !inp.shift {
                    // The pointer stays where it was on the screen: out of the document for
                    // the drag, placed again on the moved region.
                    self.take_back_cursor();
                    self.selected.clear();
                    self.drag = Drag::MoveSel {
                        start_sel: sel,
                        start: p,
                    };
                } else if inside || matches!(self.kind, Kind::Annotate) {
                    let before = self.selected.clone();
                    if !inp.shift {
                        self.selected.clear();
                    }
                    self.drag = Drag::Marquee {
                        start: img,
                        cur: img,
                        additive: inp.shift,
                        before,
                        start_screen: screen,
                    };
                } else if self.can_start_region() {
                    start_region(self);
                } else {
                    self.selected.clear();
                    self.drag = Drag::Ignore;
                }
            }
            Tool::Text => {
                let hit = shapes::hit_test(&self.doc, img, tol, &measure).filter(|id| {
                    self.doc
                        .get(*id)
                        .is_some_and(|s| shapes::is_textual(&s.kind))
                });
                if let Some(id) = hit {
                    self.select_only(id);
                    self.begin_edit(id, false, self.doc.clone());
                    if let Some(i) = self.caret_at(img)
                        && let Some(e) = self.edit.as_mut()
                    {
                        e.caret = Caret::at(i);
                    }
                    self.drag = Drag::Ignore;
                } else {
                    // Created on release: a click sizes itself, a drag draws a fixed box.
                    let a = self.clamp_image(img);
                    self.selected.clear();
                    self.drag = Drag::Draw {
                        tool: Tool::Text,
                        a,
                        cur: a,
                        points: vec![a],
                        inside: true,
                    };
                }
            }
            Tool::Step => {
                let style = shapes::style_for_tool(Tool::Step, &self.params().style);
                let n = self.doc.next_step_number();
                let radius = shapes::step_radius(self.width);
                self.create_shape(
                    ShapeKind::Step {
                        center: self.clamp_image(img),
                        n,
                        radius,
                    },
                    style,
                );
                self.drag = Drag::Ignore;
            }
            Tool::Stamp => {
                self.place_stamp(ctx, img, ppp);
                self.drag = Drag::Ignore;
            }
            Tool::Magnifier if self.magnifier_source.is_some() => {
                if let Some(src) = self.magnifier_source.take() {
                    let (dest, circular) = annotate::magnifier_inset(src, self.clamp_image(img));
                    let style = shapes::style_for_tool(Tool::Magnifier, &self.params().style);
                    self.create_shape(
                        ShapeKind::Magnifier {
                            source: src,
                            dest,
                            circular,
                        },
                        style,
                    );
                    self.magnifier_cursor = None;
                }
                self.drag = Drag::Ignore;
            }
            t => {
                let mut a = self.clamp_image(img);
                if !inp.alt && !matches!(t, Tool::Pen | Tool::Highlighter) {
                    let tol = self.pt_to_img(snap::SNAP_PT, ppp);
                    let (q, _) = snap::snap_point(a, &self.snap_targets(&[]), tol, true, true);
                    a = q;
                }
                self.selected.clear();
                self.drag = Drag::Draw {
                    tool: t,
                    a,
                    cur: a,
                    points: vec![a],
                    inside,
                };
            }
        }
    }

    // ---------------------------------------------------------------- drag

    fn continue_drag(&mut self, ctx: &Context, shared: &mut Shared, inp: &Input, ppp: f32) {
        let Some(p) = inp.pos.or(self.last_pointer) else {
            return;
        };
        let bounds = self.local_bounds();
        let snap_tol = self.pt_to_img(snap::SNAP_PT, ppp);
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        match drag {
            Drag::None | Drag::Ignore | Drag::Pan { .. } => {}
            Drag::SelectWords => {
                self.select_text_drag(p);
                ctx.set_cursor_icon(CursorIcon::Text);
                if !inp.released && inp.down {
                    self.drag = Drag::SelectWords;
                }
            }
            Drag::CutOut {
                start,
                start_screen,
                ..
            } => {
                let cur = self.to_image(p);
                ctx.set_cursor_icon(CursorIcon::Crosshair);
                self.drag = Drag::CutOut {
                    start,
                    cur,
                    start_screen,
                };
                if inp.released || !inp.down {
                    let strip = self.marked_strip();
                    self.drag = Drag::None;
                    let far = dist2(start_screen, inp.spos.unwrap_or(p)) >= CLICK_SLOP_PT * ppp;
                    if far && let Some((axis, from, to)) = strip {
                        self.edit_picture(PictureEdit::CutOut { axis, from, to });
                        ctx.request_repaint();
                    }
                }
            }
            Drag::Measure { a } => {
                let mut b = self.ruler_point(p, inp.alt);
                if inp.shift {
                    b = self.clamp_image(super::measure::constrain(a, b));
                }
                self.ruler = Some((a, b));
                ctx.set_cursor_icon(CursorIcon::Crosshair);
                if !inp.released && inp.down {
                    self.drag = Drag::Measure { a };
                }
            }
            Drag::TextSelect => {
                let img = self.to_image(p);
                if let Some(i) = self.caret_at(img)
                    && let Some(e) = self.edit.as_mut()
                    && e.selecting
                {
                    e.caret.move_to(i, true);
                    e.blink_from = Instant::now();
                }
                ctx.set_cursor_icon(CursorIcon::Text);
                if !inp.released && inp.down {
                    self.drag = Drag::TextSelect;
                } else if let Some(e) = self.edit.as_mut() {
                    e.selecting = false;
                    // egui reports a double click on the second release: select the word.
                    if inp.double_click {
                        let r = textedit::word_at(&e.buffer, e.caret.cursor);
                        e.caret = Caret {
                            anchor: r.start,
                            cursor: r.end,
                        };
                    }
                }
            }
            Drag::Freehand { points } => {
                ctx.set_cursor_icon(CursorIcon::Crosshair);
                self.continue_freehand(points, p, inp.released, shared);
            }
            Drag::Selecting {
                mut anchor,
                start,
                mut cur,
                mut moved,
            } => {
                if inp.space {
                    anchor = (anchor.0 + p.0 - cur.0, anchor.1 + p.1 - cur.1);
                }
                cur = p;
                if dist2(start, cur) >= self.pt_to_canvas(CLICK_SLOP_PT, ppp) {
                    moved = true;
                }
                if inp.released {
                    // Shift held to add a region is not the 1:1 constraint.
                    let shift = inp.shift && !self.adding_region;
                    if moved {
                        let r = selection::drag_rect(
                            self.edge_at(anchor, (0.0, 0.0)),
                            self.edge_at(cur, (0.0, 0.0)),
                            bounds,
                            self.effective_aspect(shift),
                        );
                        if r.w >= 1 && r.h >= 1 {
                            self.accept_region(r, shared);
                        }
                    } else if let Some(h) = self.hover {
                        self.accept_region(h, shared);
                        self.tie_to_hover();
                    }
                    self.cancel_add();
                } else {
                    self.drag = Drag::Selecting {
                        anchor,
                        start,
                        cur,
                        moved,
                    };
                }
            }
            Drag::MoveSel { start_sel, start } => {
                let (dx, dy) = round_pt((p.0 - start.0, p.1 - start.1));
                // Free, even for a region snapped to an element: the box goes where it is
                // dragged (leaving the element's window ends the tie on release).
                let new = selection::move_rect(start_sel, dx, dy, self.sel_bounds());
                self.set_sel(new);
                ctx.set_cursor_icon(CursorIcon::Grabbing);
                if !inp.released {
                    self.drag = Drag::MoveSel { start_sel, start };
                } else {
                    self.retie(start_sel, new);
                }
            }
            Drag::ResizeSel {
                handle,
                start_sel,
                grab,
                start_crop,
            } => {
                let at = self.edge_at(p, grab);
                let aspect = self.effective_aspect(inp.shift);
                // A region snapped to an element grows at most to its root (the window or
                // the taskbar) and its edges snap to the element chain (Alt: free).
                let tol = self.pt_to_canvas(snap::SNAP_PT, ppp).round() as i32;
                let new = match self.tie_for(start_sel, inp.alt) {
                    Some(t) => t.resize(start_sel, handle, at, self.sel_bounds(), aspect, tol),
                    None => resize_px_rect(start_sel, handle, at, self.sel_bounds(), aspect),
                };
                self.set_sel_resized(new, start_sel, start_crop);
                ctx.set_cursor_icon(handle_cursor(handle));
                if !inp.released {
                    self.drag = Drag::ResizeSel {
                        handle,
                        start_sel,
                        grab,
                        start_crop,
                    };
                } else {
                    self.retie(start_sel, new);
                }
            }
            Drag::Draw {
                tool,
                a,
                cur: _,
                mut points,
                inside,
            } => {
                let mut ip = self.clamp_image(self.to_image(p));
                let raw = ip;
                self.guides.clear();
                let freehand = matches!(tool, Tool::Pen | Tool::Highlighter);
                if freehand {
                    if points.last().is_none_or(|l| shapes::dist(*l, ip) >= 0.5) {
                        points.push(ip);
                    }
                } else if !(inp.alt || inp.shift && matches!(tool, Tool::Arrow | Tool::Line)) {
                    let (q, g) =
                        snap::snap_point(ip, &self.snap_targets(&[]), snap_tol, true, true);
                    ip = q;
                    self.guides = g;
                }
                ctx.set_cursor_icon(CursorIcon::Crosshair);
                if inp.released {
                    self.guides.clear();
                    if tool == Tool::Text {
                        // A click (by the raw pointer, not the snapped end) sizes itself.
                        let min_w = self.pt_to_img(TEXT_BOX_MIN_PT, ppp);
                        let boxed = shapes::text_box_from_drag(a, raw, min_w)
                            .and_then(|_| shapes::text_box_from_drag(a, ip, min_w));
                        self.finish_text_draw(a, boxed);
                    } else if inside || shapes::dist(a, raw) >= self.pt_to_img(CLICK_SLOP_PT, ppp) {
                        self.finish_draw(tool, a, ip, points, inp.shift);
                    }
                } else {
                    self.drag = Drag::Draw {
                        tool,
                        a,
                        cur: ip,
                        points,
                        inside,
                    };
                }
            }
            Drag::MoveShapes {
                ids,
                start,
                start_screen,
                mut applied,
                bbox,
                pre,
                mut moved,
                toggled,
            } => {
                let sp = inp.spos.unwrap_or(start_screen);
                if !moved && dist2(start_screen, sp) >= CLICK_SLOP_PT * ppp {
                    moved = true;
                    // From now on the shapes are painted live instead of baked into the render.
                    self.live.clone_from(&ids);
                    self.live_release_pending = false;
                    self.start_move_patches(ctx, &ids);
                }
                if moved {
                    let ip = self.to_image(p);
                    let mut d = (ip.x - start.x, ip.y - start.y);
                    if inp.shift {
                        d = shapes::constrain_axis(d);
                    }
                    self.guides.clear();
                    if let (Some(b), false) = (bbox, inp.alt) {
                        let moved_box = RectF::new(b.x + d.0, b.y + d.1, b.w, b.h);
                        let ((sx, sy), g) =
                            snap::snap_rect(moved_box, &self.snap_targets(&ids), snap_tol);
                        // Shift keeps the drag on one axis: only snap along it.
                        let (sx, sy) = if inp.shift {
                            if d.1 == 0.0 { (sx, 0.0) } else { (0.0, sy) }
                        } else {
                            (sx, sy)
                        };
                        d = (d.0 + sx, d.1 + sy);
                        let snapped = RectF::new(b.x + d.0, b.y + d.1, b.w, b.h);
                        self.guides = g
                            .into_iter()
                            .filter(|g| {
                                if g.vertical {
                                    sx != 0.0 || is_on(snapped, g.at, true)
                                } else {
                                    sy != 0.0 || is_on(snapped, g.at, false)
                                }
                            })
                            .collect();
                    }
                    let step = (d.0 - applied.0, d.1 - applied.1);
                    for id in &ids {
                        if let Some(s) = self.doc.get_mut(*id) {
                            shapes::translate(&mut s.kind, step.0, step.1);
                            if let Some(p) =
                                self.move_patches.iter_mut().find(|p| p.shape.id == *id)
                            {
                                p.shape = s.clone();
                                p.rect = RectF::new(
                                    p.rect.x + step.0,
                                    p.rect.y + step.1,
                                    p.rect.w,
                                    p.rect.h,
                                );
                            }
                        }
                    }
                    applied = d;
                    ctx.set_cursor_icon(CursorIcon::Grabbing);
                }
                if inp.released {
                    self.guides.clear();
                    if moved {
                        // A cover text now sits on other pixels.
                        self.resample_covers(&ids);
                    }
                    if self.doc != pre {
                        self.undo.push(&pre);
                    }
                    self.release_live();
                    if !moved && !toggled && inp.double_click {
                        let one = (ids.len() == 1).then(|| ids[0]);
                        let textual = one
                            .and_then(|id| self.doc.get(id))
                            .is_some_and(|s| shapes::is_textual(&s.kind));
                        if let (Some(id), true) = (one, textual) {
                            self.begin_edit(id, false, self.doc.clone());
                            let img = self.to_image(p);
                            if let Some(i) = self.caret_at(img)
                                && let Some(e) = self.edit.as_mut()
                            {
                                let r = textedit::word_at(&e.buffer, i);
                                e.caret = Caret {
                                    anchor: r.start,
                                    cursor: r.end,
                                };
                            }
                        }
                    }
                } else {
                    self.drag = Drag::MoveShapes {
                        ids,
                        start,
                        start_screen,
                        applied,
                        bbox,
                        pre,
                        moved,
                        toggled,
                    };
                }
            }
            Drag::ResizeShape {
                id,
                handle,
                pre,
                start_screen,
                mut moved,
            } => {
                let mut ip = self.to_image(p);
                let measure = self.measurer();
                self.guides.clear();
                // A press that stays inside the click slop leaves the shape alone.
                let sp = inp.spos.unwrap_or(start_screen);
                if !moved && dist2(start_screen, sp) >= CLICK_SLOP_PT * ppp {
                    moved = true;
                }
                // Snap the dragged point (box handles on the axes they move, line ends and
                // the callout tail on both). Shift's own constraint wins over snapping.
                if moved
                    && !(inp.alt
                        || inp.shift && matches!(handle, ShapeHandle::P1 | ShapeHandle::P2))
                {
                    let (sx, sy) = match handle {
                        ShapeHandle::Rect(h) | ShapeHandle::Src(h) => {
                            (h.h_dir() != 0, h.v_dir() != 0)
                        }
                        ShapeHandle::Mid => (false, false),
                        _ => (true, true),
                    };
                    let text = self
                        .doc
                        .get(id)
                        .is_some_and(|s| matches!(s.kind, ShapeKind::Text { .. }));
                    if (sx || sy) && !text {
                        let (q, g) =
                            snap::snap_point(ip, &self.snap_targets(&[id]), snap_tol, sx, sy);
                        ip = q;
                        self.guides = g;
                    }
                }
                // From the shape as it was at the press, so the far edge stays the anchor
                // even after the pointer crosses it.
                if moved
                    && let Some(new) =
                        shapes::drag_handle_from(&pre, id, handle, ip, inp.shift, &measure)
                    && let Some(s) = self.doc.get_mut(id)
                {
                    *s = new;
                }
                ctx.set_cursor_icon(shape_handle_cursor(handle, true));
                if inp.released {
                    self.guides.clear();
                    // Double click on the curve handle straightens the arrow.
                    if handle == ShapeHandle::Mid
                        && inp.double_click
                        && let Some(s) = self.doc.get_mut(id)
                    {
                        shapes::straighten(&mut s.kind);
                    }
                    if moved {
                        self.resample_covers(&[id]);
                    }
                    if self.doc != pre {
                        self.undo.push(&pre);
                    }
                    self.release_live();
                } else {
                    self.drag = Drag::ResizeShape {
                        id,
                        handle,
                        pre,
                        start_screen,
                        moved,
                    };
                }
            }
            Drag::Marquee {
                start,
                additive,
                before,
                start_screen,
                ..
            } => {
                let cur = self.to_image(p);
                let measure = self.measurer();
                let sp = inp.spos.unwrap_or(start_screen);
                let dragged = dist2(start_screen, sp) >= CLICK_SLOP_PT * ppp;
                let hits = if dragged {
                    shapes::shapes_in_rect(&self.doc, RectF::from_points(start, cur), &measure)
                } else {
                    Vec::new()
                };
                let mut sel = if additive { before.clone() } else { Vec::new() };
                for id in hits {
                    if !sel.contains(&id) {
                        sel.push(id);
                    }
                }
                self.selected = sel;
                ctx.set_cursor_icon(CursorIcon::Crosshair);
                if !inp.released {
                    self.drag = Drag::Marquee {
                        start,
                        cur,
                        additive,
                        before,
                        start_screen,
                    };
                }
            }
        }
    }

    /// Text tool release: a new text at the click (auto width), or in the dragged box
    /// (fixed width, wraps).
    fn finish_text_draw(&mut self, a: PtF, boxed: Option<(PtF, f32)>) {
        let (pos, w) = match boxed {
            Some((pos, w)) => (pos, Some(w)),
            None => (a, None),
        };
        let (mut kind, style) = shapes::new_text(pos, &self.params());
        if let ShapeKind::Text { width, .. } = &mut kind {
            *width = w;
        }
        self.create_textual(kind, style);
    }

    fn finish_draw(&mut self, tool: Tool, a: PtF, cur: PtF, points: Vec<PtF>, shift: bool) {
        match tool {
            Tool::Highlighter if shapes::highlight_box_mode(&self.options, shift) => {
                if let Some((kind, style)) = shapes::highlight_box_from_drag(a, cur, &self.params())
                {
                    self.create_shape(kind, style);
                }
            }
            Tool::Pen | Tool::Highlighter => {
                let pts = shapes::smooth_points(&points);
                if pts.is_empty() {
                    return;
                }
                let style = shapes::style_for_tool(tool, &self.params().style);
                let kind = if tool == Tool::Pen {
                    ShapeKind::Pen { points: pts }
                } else {
                    ShapeKind::Highlighter { points: pts }
                };
                self.create_shape(kind, style);
            }
            Tool::Magnifier => {
                let r = RectF::from_points(a, cur);
                let r = if shift {
                    let s = r.w.max(r.h);
                    RectF::new(r.x, r.y, s, s)
                } else {
                    r
                };
                if r.w >= 6.0 && r.h >= 6.0 {
                    self.magnifier_source = Some(r);
                }
            }
            t => {
                if let Some((kind, style)) =
                    shapes::shape_from_drag(t, a, cur, shift, &self.params())
                {
                    if shapes::is_textual(&kind) {
                        self.create_textual(kind, style);
                    } else {
                        self.create_shape(kind, style);
                    }
                }
            }
        }
    }
}

/// Is an edge or centre of `r` on the line at `at`?
fn is_on(r: RectF, at: f32, vertical: bool) -> bool {
    let vals = if vertical {
        [r.x, r.x + r.w / 2.0, r.x + r.w]
    } else {
        [r.y, r.y + r.h / 2.0, r.y + r.h]
    };
    vals.iter().any(|v| (v - at).abs() < 0.01)
}
