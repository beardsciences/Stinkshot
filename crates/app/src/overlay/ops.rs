//! Editing operations: tools, colors (per-tool memory, recent colors, eyedropper),
//! undo/redo, shape creation and deletion, copy / paste / duplicate, z-order, the arrow and
//! text options, the inline text editing lifecycle, accepting a region, and finishing
//! (flatten + command push).

use stinkshot_core::annotate::ArrowHead;

use super::*;

/// Option buttons on the context bar of a selected arrow or text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeOpt {
    TextSmaller,
    TextLarger,
    Bold(bool),
    Pill(bool),
    Cover(bool),
    Double(bool),
    Head(ArrowHead),
    Straighten,
    /// Replace a freehand highlighter stroke with the box it covers.
    ToBox,
}

/// Does a new region open the Editor Window at once? Only with Open Editor Window Right
/// Away, and not for the starting box of a keyboard selection, which waits for Enter.
pub(super) fn opens_right_away(after: stinkshot_core::config::AfterRegion, keyboard: bool) -> bool {
    after == stinkshot_core::config::AfterRegion::Instant && !keyboard
}

impl Overlay {
    /// Switch to Select without `set_tool`'s side effects (the selection stays), giving the
    /// editor color back if Redact had taken it over.
    pub(super) fn back_to_select(&mut self) {
        self.tool = Tool::Select;
        if let Some(c) = self.color_before_redact.take() {
            self.color = c;
        }
    }

    pub(super) fn set_tool(&mut self, t: Tool) {
        self.commit_text();
        if t != Tool::Select {
            self.combine_regions();
        }
        let was = self.tool;
        self.tool = if t == self.tool && t != Tool::Select {
            Tool::Select
        } else {
            t
        };
        // Redact's color is its own: the editor color comes back for every other tool,
        // styled or not, so black never becomes their default.
        if was != Tool::Redact && self.tool == Tool::Redact {
            self.color_before_redact = Some(self.color);
        } else if self.tool != Tool::Redact
            && let Some(c) = self.color_before_redact.take()
        {
            self.color = c;
        }
        self.magnifier_source = None;
        self.magnifier_cursor = None;
        self.picking = false;
        self.cutting = false;
        if self.tool != Tool::Select {
            self.selected.clear();
        }
        if self.tool.has_style() {
            let (c, w) = self
                .tool_styles
                .get(&self.tool)
                .copied()
                .unwrap_or_else(|| default_tool_style(self.tool, self.color, self.width));
            self.color = c;
            self.width = w;
        }
        self.popup = None;
    }

    /// The user picked a tool (button or key): like `set_tool`, and the result is the tool
    /// the next capture starts with.
    pub(super) fn pick_tool(&mut self, t: Tool) {
        self.set_tool(t);
        if self.tool.remembered() {
            self.last_tool = self.tool;
        }
        // The choice comes first.
        if self.tool == Tool::Stamp {
            self.popup = Some(Popup::Stamp);
        }
    }

    /// Make `t` the active tool (never toggles it off like a second click does).
    pub(super) fn start_with_tool(&mut self, t: Tool) {
        if self.tool == t {
            return;
        }
        self.tool = Tool::Select;
        self.set_tool(t);
    }

    /// The tool a newly selected region starts with: the last one picked, except while
    /// adding regions (tools combine them) or for a keyboard starting box, which the arrow
    /// keys still move and size.
    pub(super) fn region_tool(&self, keyboard: bool) -> Tool {
        if keyboard || self.adding_region || self.add_regions || !self.extra_regions.is_empty() {
            Tool::Select
        } else {
            self.last_tool
        }
    }

    pub(super) fn persist_last_tool(&self, shared: &mut Shared) {
        let key = match self.last_tool {
            Tool::Select => String::new(),
            t => t.config_key().to_string(),
        };
        if shared.config.editor.last_tool != key {
            shared.config.editor.last_tool = key;
            shared.config_dirty = true;
        }
    }

    /// Remember `color` / `width` for the active drawing tool.
    fn remember_tool_style(&mut self) {
        if self.tool.has_style() {
            self.tool_styles.insert(self.tool, (self.color, self.width));
        }
    }

    /// Apply a color: the selected shapes take it, the active tool remembers it, and it goes
    /// to the front of the recent colors.
    pub(super) fn set_color(&mut self, c: [u8; 4]) {
        self.color = [c[0], c[1], c[2], 255];
        self.prefs_dirty = true;
        push_recent(&mut self.recent, self.color);
        self.remember_tool_style();
        let targets = self.option_targets();
        if !targets.is_empty() {
            let pre = self.doc.clone();
            for id in targets {
                if let Some(s) = self.doc.get_mut(id) {
                    shapes::recolor(s, self.color);
                }
            }
            if self.edit.is_none() && self.doc != pre {
                self.undo.push(&pre);
            }
        }
    }

    pub(super) fn set_width(&mut self, w: f32) {
        self.width = w.clamp(1.0, 64.0);
        self.prefs_dirty = true;
        self.remember_tool_style();
        if self.selected.is_empty() {
            return;
        }
        let pre = self.doc.clone();
        for id in self.selected.clone() {
            if let Some(s) = self.doc.get_mut(id)
                && shapes::has_stroke(&s.kind)
            {
                shapes::set_stroke(s, self.width);
            }
        }
        if self.edit.is_none() && self.doc != pre {
            self.undo.push(&pre);
        }
    }

    /// `[` / `]`: grow or shrink the selected shapes, or the default stroke width.
    pub(super) fn bump_size(&mut self, delta: f32) {
        // With nothing selected that has a size of its own, the keys size the pen.
        let sized = |id: &ShapeId| {
            self.doc
                .get(*id)
                .is_some_and(|s| shapes::has_own_size(&s.kind))
        };
        if !self.selected.iter().any(sized) {
            self.width = (self.width + delta).clamp(1.0, 64.0);
            self.remember_tool_style();
        } else {
            let pre = self.doc.clone();
            for id in self.selected.clone() {
                if let Some(s) = self.doc.get_mut(id) {
                    shapes::adjust_size(s, delta);
                    if shapes::has_stroke(&s.kind) {
                        self.width = shapes::display_width(s);
                    }
                }
            }
            if self.doc != pre {
                self.push_run(RunKind::Size, &pre);
            }
        }
        self.prefs_dirty = true;
    }

    fn after_history_change(&mut self) {
        self.sync_doc_size();
        let doc = &self.doc;
        self.selected.retain(|id| doc.get(*id).is_some());
        self.live.clear();
        self.live_release_pending = false;
    }

    pub(super) fn do_undo(&mut self) {
        // Several regions: there are no shapes, and one brought back from history would be
        // dropped without a word when the regions combine (`combine_regions`).
        if self.edit.is_some() || !self.extra_regions.is_empty() {
            return;
        }
        if let Some((doc, picture)) = self.undo.undo(&self.doc, self.picture()) {
            self.go_to(doc, picture);
        }
    }

    pub(super) fn do_redo(&mut self) {
        if self.edit.is_some() || !self.extra_regions.is_empty() {
            return;
        }
        if let Some((doc, picture)) = self.undo.redo(&self.doc, self.picture()) {
            self.go_to(doc, picture);
        }
    }

    fn go_to(&mut self, doc: Doc, picture: Option<stinkshot_core::picture::Picture>) {
        self.doc = doc;
        if let Some(p) = picture {
            self.show_picture(p);
        }
        self.after_history_change();
    }

    pub(super) fn delete_selected(&mut self) {
        let ids = std::mem::take(&mut self.selected);
        if ids.is_empty() {
            return;
        }
        let pre = self.doc.clone();
        let mut steps = false;
        for id in ids {
            if let Some(removed) = self.doc.remove(id) {
                steps |= matches!(removed.kind, ShapeKind::Step { .. });
            }
        }
        if steps {
            self.doc.renumber_steps();
        }
        if self.doc != pre {
            self.undo.push(&pre);
        }
    }

    // ---------------------------------------------------------------- copies and order

    /// Ctrl+C with shapes selected: copy them inside the editor (the image is not copied).
    pub(super) fn copy_shapes(&mut self) {
        self.clipboard = shapes::collect(&self.doc, &self.selected);
        self.pastes = 0;
        self.clipboard_seq = stinkshot_platform::clipboard::sequence();
        let n = self.clipboard.len();
        self.flash_notice(&if n == 1 {
            tr!("overlay.notice.copied_shape", key = keys::PASTE.label)
        } else {
            tr!(
                "overlay.notice.copied_shapes",
                n = n,
                key = keys::PASTE.label
            )
        });
    }

    /// Add `src` again, `steps` copy offsets down and to the right, and select the copies.
    fn add_offset_copies(&mut self, src: Vec<Shape>, steps: u32, ppp: f32) {
        if src.is_empty() {
            return;
        }
        let measure = self.measurer();
        let k = self.pt_to_img(COPY_OFFSET_PT, ppp) * steps as f32;
        let group = src
            .iter()
            .map(|s| shapes::bounds(s, &measure))
            .reduce(shapes::union)
            .unwrap_or_default();
        let (w, h) = self.image_size();
        let off = shapes::paste_offset(group, (k, k), w, h);
        let pre = self.doc.clone();
        let ids = shapes::add_copies(&mut self.doc, &src, off);
        // A copied cover text sits on other pixels than its original.
        self.resample_covers(&ids);
        self.undo.push(&pre);
        self.selected = ids;
        if self.tool != Tool::Select {
            self.back_to_select();
        }
    }

    /// Ctrl+V: paste shapes copied with Ctrl+C; each paste lands one step further.
    /// Ctrl+V: the shapes copied here, or a picture copied since (from any app) as an image
    /// shape.
    pub(super) fn paste_shapes(&mut self, ppp: f32) {
        let fresh = self.clipboard.is_empty()
            || stinkshot_platform::clipboard::sequence() != self.clipboard_seq;
        if fresh && let Some(img) = stinkshot_platform::clipboard::get_image() {
            self.paste_image(img);
            return;
        }
        if self.clipboard.is_empty() {
            return;
        }
        // Several regions become one picture first, as for a drawing tool: combining
        // later starts a new document and would drop what was pasted (`paste_image` does
        // the same).
        self.combine_regions();
        self.pastes += 1;
        self.add_offset_copies(self.clipboard.clone(), self.pastes, ppp);
    }

    /// Add `img` as a picture shape centred on the image (each further one a step down and
    /// to the right), scaled down to fit 80% of it.
    pub(super) fn paste_image(&mut self, img: stinkshot_core::Rgba) {
        if img.width == 0 || img.height == 0 {
            return;
        }
        // A picture is stored at most this big (bigger ones fail to load back), so a huge one
        // is scaled down instead of dropped.
        let max = stinkshot_core::annotate::MAX_PICTURE_SIDE;
        let img = img.thumbnail(max, max);
        // Settle what is in progress first: an empty text being typed is removed by
        // restoring the document from before it, and a gesture holds a snapshot too;
        // either would take the new picture with it.
        self.abort_drag();
        self.commit_text();
        self.combine_regions();
        let (w, h) = self.image_size();
        let (iw, ih) = (img.width as f32, img.height as f32);
        let k = (w * 0.8 / iw).min(h * 0.8 / ih).min(1.0);
        let (pw, ph) = ((iw * k).max(1.0), (ih * k).max(1.0));
        let n = self
            .doc
            .shapes
            .iter()
            .filter(|s| matches!(s.kind, ShapeKind::Image { .. }))
            .count();
        let step = (n % 8) as f32 * 32.0;
        let x = ((w - pw) / 2.0 + step).min(w - pw).max(0.0).round();
        let y = ((h - ph) / 2.0 + step).min(h - ph).max(0.0).round();
        let rect = RectF::new(x, y, pw, ph);
        let style = Style {
            width: 0.0,
            shadow: false,
            ..Style::default()
        };
        let image = stinkshot_core::annotate::CursorImage::new(img);
        self.create_shape(ShapeKind::Image { rect, image }, style);
        self.set_tool(Tool::Select);
    }

    /// Ctrl+D: duplicate the selected shapes next to the originals.
    pub(super) fn duplicate_selected(&mut self, ppp: f32) {
        let src = shapes::collect(&self.doc, &self.selected);
        self.add_offset_copies(src, 1, ppp);
    }

    /// Ctrl+] / Ctrl+[ (one step), with Shift to the front / back.
    pub(super) fn reorder(&mut self, how: i32) {
        if self.selected.is_empty() {
            return;
        }
        let pre = self.doc.clone();
        let ids = self.selected.clone();
        let changed = match how {
            1 => shapes::bring_forward(&mut self.doc, &ids),
            -1 => shapes::send_backward(&mut self.doc, &ids),
            2 => shapes::bring_to_front(&mut self.doc, &ids),
            -2 => shapes::send_to_back(&mut self.doc, &ids),
            _ => false,
        };
        if changed {
            self.undo.push(&pre);
        }
    }

    // ---------------------------------------------------------------- options

    /// Shapes the context bar and color changes act on: the text being typed, else the
    /// selection.
    fn option_targets(&self) -> Vec<ShapeId> {
        match &self.edit {
            Some(e) => vec![e.id],
            None => self.selected.clone(),
        }
    }

    pub(super) fn apply_shape_opt(&mut self, opt: ShapeOpt) {
        let targets = self.option_targets();
        let pre = self.doc.clone();
        if let ShapeOpt::Cover(on) = opt {
            for id in &targets {
                self.set_cover_on(*id, on);
            }
            self.options.text_cover = on;
            if on {
                self.options.text_pill = false;
            }
            if let Some(e) = self.edit.as_mut() {
                e.blink_from = Instant::now();
            } else if self.doc != pre {
                self.undo.push(&pre);
            }
            return;
        }
        for id in &targets {
            let Some(s) = self.doc.get_mut(*id) else {
                continue;
            };
            match opt {
                ShapeOpt::TextSmaller | ShapeOpt::TextLarger => {
                    shapes::bump_text_size(&mut s.kind, opt == ShapeOpt::TextLarger);
                    if let ShapeKind::Text { size, .. } = s.kind {
                        self.font_size = size.clamp(8.0, 200.0);
                        self.prefs_dirty = true;
                    }
                }
                ShapeOpt::Bold(on) => {
                    shapes::set_bold(&mut s.kind, on);
                    self.options.text_bold = on;
                }
                ShapeOpt::Pill(on) => {
                    shapes::set_pill(s, on);
                    self.options.text_pill = on;
                    if on {
                        self.options.text_cover = false;
                    }
                }
                ShapeOpt::Cover(_) => {}
                ShapeOpt::Double(on) => {
                    shapes::set_arrow_double(&mut s.kind, on);
                    self.options.arrow_double = on;
                }
                ShapeOpt::Head(h) => {
                    shapes::set_arrow_head(&mut s.kind, h);
                    self.options.arrow_head = h;
                }
                ShapeOpt::Straighten => shapes::straighten(&mut s.kind),
                ShapeOpt::ToBox => {
                    if let Some(k) = shapes::highlighter_to_box(s) {
                        s.kind = k;
                    }
                }
            }
        }
        if let Some(e) = self.edit.as_mut() {
            e.blink_from = Instant::now();
        } else if self.doc != pre {
            self.undo.push(&pre);
        }
    }

    /// Highlighter Freehand / Box mode (toolbar). Sticky and saved in the config.
    pub(super) fn set_highlight_box(&mut self, on: bool) {
        if self.options.highlight_box != on {
            self.options.highlight_box = on;
            self.prefs_dirty = true;
        }
    }

    /// Ctrl+B: toggle bold on the text being typed or the selected text.
    pub(super) fn toggle_bold(&mut self) {
        let on = self
            .option_targets()
            .first()
            .and_then(|id| self.doc.get(*id))
            .map(|s| matches!(s.kind, ShapeKind::Text { bold: true, .. }));
        match on {
            Some(b) => self.apply_shape_opt(ShapeOpt::Bold(!b)),
            None => self.options.text_bold = !self.options.text_bold,
        }
    }

    /// I or the toolbar button: pick a color from the captured image.
    pub(super) fn toggle_eyedropper(&mut self) {
        self.commit_text();
        self.picking = !self.picking;
        self.cutting = false;
        self.popup = None;
    }

    // ---------------------------------------------------------------- creation

    /// Add a shape, record undo, select it.
    pub(super) fn create_shape(&mut self, kind: ShapeKind, style: Style) -> ShapeId {
        let pre = self.doc.clone();
        let id = self.doc.add(kind, style);
        self.undo.push(&pre);
        self.select_only(id);
        id
    }

    /// Add a textual shape and start typing on it. The undo snapshot is taken when the edit
    /// commits (so an abandoned empty shape leaves no history entry).
    pub(super) fn create_textual(&mut self, kind: ShapeKind, style: Style) {
        let pre = self.doc.clone();
        let cover = self.options.text_cover && matches!(kind, ShapeKind::Text { .. });
        let id = self.doc.add(kind, style);
        if cover {
            self.set_cover_on(id, true);
        }
        self.select_only(id);
        self.begin_edit(id, true, pre);
    }

    /// Cover on: sample the picture under text `id` for its background and ink. Off: plain
    /// text again.
    pub(super) fn set_cover_on(&mut self, id: ShapeId, on: bool) {
        let colors = if on {
            let measure = self.measurer();
            let Some(r) = self
                .doc
                .get(id)
                .and_then(|s| shapes::cover_probe(s, &measure))
            else {
                return;
            };
            let img = self.content_image();
            Some(shapes::cover_colors(&img, r))
        } else {
            None
        };
        if let Some(s) = self.doc.get_mut(id) {
            shapes::set_cover(s, colors);
        }
    }

    /// Sample the colors again for the cover texts among `ids` (they moved, or are new
    /// copies somewhere else).
    pub(super) fn resample_covers(&mut self, ids: &[ShapeId]) {
        for id in ids {
            let cover = self
                .doc
                .get(*id)
                .is_some_and(|s| matches!(s.kind, ShapeKind::Text { cover: true, .. }));
            if cover {
                self.set_cover_on(*id, true);
            }
        }
    }

    pub(super) fn begin_edit(&mut self, id: ShapeId, is_new: bool, pre: Doc) {
        let buffer = self
            .doc
            .get(id)
            .and_then(|s| shapes::text_of(&s.kind))
            .unwrap_or("")
            .to_string();
        self.live = vec![id];
        self.live_release_pending = false;
        self.picking = false;
        self.edit = Some(EditState {
            id,
            is_new,
            pre,
            caret: Caret::at(buffer.len()),
            buffer,
            blink_from: Instant::now(),
            patch: None,
            selecting: false,
            history: Default::default(),
            preedit: String::new(),
        });
    }

    /// Finish inline text editing, keeping the text (empty text deletes the shape).
    pub(super) fn commit_text(&mut self) {
        let Some(mut e) = self.edit.take() else {
            return;
        };
        // An unfinished IME composition is dropped (the shape showed it, the buffer did not).
        self.settled_text = if e.preedit.is_empty() {
            e.patch.take()
        } else {
            None
        };
        let empty = e.buffer.trim().is_empty();
        if self.doc.get(e.id).is_some() {
            if empty {
                self.doc.remove(e.id);
                self.selected.retain(|id| *id != e.id);
                if !e.is_new {
                    self.undo.push(&e.pre);
                }
                if e.is_new {
                    // Nothing was ever committed for this shape.
                    self.doc = e.pre;
                }
            } else {
                if let Some(s) = self.doc.get_mut(e.id) {
                    shapes::set_text(&mut s.kind, &e.buffer);
                }
                if self.doc != e.pre {
                    self.undo.push(&e.pre);
                }
            }
        }
        self.release_live();
    }

    pub(super) fn release_live(&mut self) {
        if !self.live.is_empty() {
            self.live_release_pending = true;
        }
    }

    /// Byte offset in the text being typed nearest to image point `p`.
    pub(super) fn caret_at(&self, p: PtF) -> Option<usize> {
        let e = self.edit.as_ref()?;
        if !e.preedit.is_empty() {
            // The shape shows the IME composition, which is not in the buffer.
            return None;
        }
        let shape = self.doc.get(e.id)?;
        let (size, bold, lines) = stinkshot_core::annotate::text_layout(&self.fonts, &shape.kind)?;
        let first = lines.first()?;
        let lh = size * stinkshot_core::fonts::LINE_HEIGHT;
        let row = (((p.y - first.origin.y) / lh).floor().max(0.0) as usize).min(lines.len() - 1);
        let line = &lines[row];
        let text = &e.buffer;
        let mut best = (line.range.start, f32::INFINITY);
        let mut i = line.range.start;
        loop {
            let x = line.origin.x
                + self
                    .fonts
                    .line_width(&text[line.range.start..i], size, bold);
            let d = (x - p.x).abs();
            if d < best.1 {
                best = (i, d);
            }
            if i >= line.range.end {
                break;
            }
            i += text[i..].chars().next().map_or(1, |c| c.len_utf8());
        }
        Some(best.0)
    }

    // ---------------------------------------------------------------- capture modes

    /// The mode strip's state, or None when it does not show: only before a region is
    /// selected, on the screen (not in the editor or the color picker).
    pub(super) fn mode_strip(&self, shared: &Shared) -> Option<ui::ModeStrip> {
        let shows = match self.kind {
            Kind::Capture => !self.windowed,
            Kind::Select(p) => p != RegionPurpose::PickColor,
            Kind::Annotate => false,
        };
        if !shows || self.sel.is_some() || self.help_open || self.finishing.is_some() {
            return None;
        }
        let h = &shared.config.hotkeys;
        Some(ui::ModeStrip {
            active: self.capture_mode(),
            ocr: shared.ocr.is_some(),
            tips: ui::CaptureMode::ALL
                .iter()
                .map(|m| m.tip(m.hotkey(h)))
                .collect(),
        })
    }

    pub(super) fn capture_mode(&self) -> ui::CaptureMode {
        use ui::CaptureMode as M;
        match self.kind {
            Kind::Select(RegionPurpose::Scrolling) => M::Scrolling,
            Kind::Select(RegionPurpose::Record) => M::Record,
            Kind::Select(RegionPurpose::Ocr) => M::CopyText,
            _ if self.ocr_mode => M::CopyText,
            _ if self.window_only => M::Window,
            _ if self.freehand => M::Freehand,
            _ => M::Region,
        }
    }

    /// Switch what selecting a region does, in place (the frozen screen stays).
    pub(super) fn set_mode(&mut self, m: ui::CaptureMode, shared: &mut Shared) {
        use ui::CaptureMode as M;
        if self.sel.is_some() || matches!(self.kind, Kind::Annotate) {
            return;
        }
        // Copy Text opened from its hotkey already reads the region; keep that.
        if m == M::CopyText && matches!(self.kind, Kind::Select(RegionPurpose::Ocr)) {
            return;
        }
        self.window_only = m == M::Window;
        self.freehand = m == M::Freehand;
        self.ocr_mode = m == M::CopyText;
        self.hover = None;
        self.snap_sig = None;
        self.snap_req = None;
        self.drag = Drag::None;
        self.kind = match m {
            M::Scrolling => Kind::Select(RegionPurpose::Scrolling),
            M::Record => Kind::Select(RegionPurpose::Record),
            M::Region | M::Freehand | M::Window | M::FullScreen | M::CopyText => Kind::Capture,
        };
        if m == M::FullScreen {
            // The whole monitor under the pointer (where it was before it went to the strip).
            let p = self
                .last_pointer
                .map(|(x, y)| (x as i32, y as i32))
                .unwrap_or(self.cursor_local);
            let (mon, _) = self.monitor_at(p);
            self.accept_region(mon, shared);
        }
    }

    /// Record This Area and Scroll Capture This Area apply: the screen overlay with one region. Several
    /// regions combine into a picture laid out off screen, which cannot be recorded or
    /// scrolled.
    pub(super) fn region_actions(&self) -> bool {
        matches!(self.kind, Kind::Capture)
            && !self.windowed
            && self.annotate_meta.is_none()
            && self.extra_regions.is_empty()
    }

    /// Action bar: hand the selected region to scrolling capture or recording, as if it had
    /// been picked in that mode. Annotations are not part of either.
    pub(super) fn region_to(&mut self, purpose: RegionPurpose, shared: &mut Shared) {
        self.popup = None;
        if !self.region_actions() || self.finishing.is_some() {
            return;
        }
        self.commit_text();
        let Some(sel) = self.sel else { return };
        if !self.discard_confirmed(Discard::Region(purpose)) {
            return;
        }
        self.persist_prefs(shared);
        self.persist_beautify(shared);
        self.finish_region(shared, purpose, sel);
    }

    // ---------------------------------------------------------------- accepting / finishing

    pub(super) fn accept_region(&mut self, r: PxRect, shared: &mut Shared) {
        self.accept_region_from(r, shared, false);
    }

    /// `keyboard`: the region is the starting box of a keyboard-only selection (arrow
    /// keys with nothing selected), which is still to be moved and sized.
    pub(super) fn accept_region_from(&mut self, r: PxRect, shared: &mut Shared, keyboard: bool) {
        let r = selection::clamp_rect(r, self.local_bounds());
        if let Kind::Select(purpose) = self.kind {
            self.finish_region(shared, purpose, r);
            return;
        }
        let adding = self.adding_region;
        let tool = self.region_tool(keyboard);
        // Copy Text from the mode strip: the region is read right away (a keyboard starting
        // box waits for Enter).
        if self.ocr_mode && !keyboard && matches!(self.kind, Kind::Capture) {
            self.set_sel(r);
            self.drag = Drag::None;
            self.pending_finish = Some(FinishAction::CopyText);
            return;
        }
        self.set_sel(r);
        self.adding_region = false;
        self.set_tool(Tool::Select);
        if !adding {
            self.start_with_tool(tool);
        }
        self.drag = Drag::None;
        // Open Editor Window Right Away: unfreeze as soon as the region exists (a region
        // added with Shift waits for Enter, so several can be combined first, and so does
        // one started with the arrow keys, which is only a starting box).
        if opens_right_away(self.after_region, keyboard)
            && matches!(self.kind, Kind::Capture)
            && !self.windowed
            && !adding
            && self.extra_regions.is_empty()
        {
            self.open_in_window(shared);
        }
    }

    fn persist_prefs(&mut self, shared: &mut Shared) {
        let ed = &mut shared.config.editor;
        let mut dirty = false;
        if self.prefs_dirty {
            // Redact's color (black unless changed) is its own, not the editor color the
            // other tools start with; its remembered style keeps it.
            let hex = to_hex_color(self.color_before_redact.unwrap_or(self.color));
            if ed.color != hex {
                ed.color = hex;
                dirty = true;
            }
            if (ed.stroke_width - self.width).abs() > 0.01 {
                ed.stroke_width = self.width;
                dirty = true;
            }
            if (ed.font_size - self.font_size).abs() > 0.01 {
                ed.font_size = self.font_size;
                dirty = true;
            }
            if ed.stamp != self.stamp {
                ed.stamp = self.stamp.clone();
                dirty = true;
            }
            if ed.highlighter_box != self.options.highlight_box {
                ed.highlighter_box = self.options.highlight_box;
                dirty = true;
            }
        }
        let recent: Vec<String> = self.recent.iter().map(|c| to_hex_color(*c)).collect();
        if ed.recent_colors != recent {
            ed.recent_colors = recent;
            dirty = true;
        }
        let styles = self.tool_style_config();
        if ed.tool_styles != styles {
            ed.tool_styles = styles;
            dirty = true;
        }
        if dirty {
            shared.config_dirty = true;
        }
        self.persist_last_tool(shared);
    }

    fn remember_region(&self, shared: &mut Shared, virtual_rect: PxRect) {
        shared.config.capture.last_region = Some(virtual_rect);
        shared.config_dirty = true;
    }

    fn finish_region(&mut self, shared: &mut Shared, purpose: RegionPurpose, local: PxRect) {
        let rect = hover::local_to_virtual(local, self.bounds);
        let source = self.source_info(local);
        self.remember_region(shared, rect);
        shared.outbox.push(Command::RegionChosen {
            purpose,
            rect,
            source,
        });
        self.closed = true;
    }

    /// Everything drawn so far, ready to leave this editor: the selected area, its picture
    /// and the annotations on it.
    pub(super) fn take_output(&mut self) -> Option<(PxRect, Arc<Rgba>, Doc)> {
        self.commit_text();
        self.place_pending_cursor();
        self.combine_regions();
        let sel = self.sel?;
        let base = self.ensure_base();
        let mut doc = self.doc.clone();
        doc.base_width = base.width;
        doc.base_height = base.height;
        Self::drop_offscreen_cursors(&mut doc);
        Some((sel, base, doc))
    }

    /// The unsaved annotations of this editor as a capture of their own, for an exit that
    /// cannot ask (the Windows session ends, a restart after a failure). None when there are
    /// none, or when they were handed out already and nothing changed since. The editor stays
    /// open: Windows may still call its shutdown off.
    pub fn keep_unsaved(&mut self) -> Option<Unsaved> {
        self.commit_text();
        if self.closed || !self.has_unsaved_edits() {
            return None;
        }
        if self.kept.as_ref().is_some_and(|k| self.shows(k)) {
            return None;
        }
        let (sel, base, doc) = self.take_output()?;
        let (mode, source) = match &self.annotate_meta {
            Some((mode, _, source)) => (*mode, source.clone()),
            None => ("region", self.source_info(sel)),
        };
        self.kept = Some(self.shown());
        Some(Unsaved {
            base,
            doc,
            fonts: self.fonts.clone(),
            mode,
            source,
        })
    }

    pub(super) fn finish(&mut self, ctx: &Context, shared: &mut Shared, action: FinishAction) {
        if self.finishing.is_some() || self.closed {
            return;
        }
        let Some((sel, base, doc)) = self.take_output() else {
            return;
        };
        let rect = self.output_rect(sel);

        // Beautify frames image exports (never Copy Text), on the worker below.
        let frame = (self.beautify.enabled && action != FinishAction::CopyText)
            .then(|| self.beautify.clone());
        let ready: Option<Rgba> = if doc.shapes.is_empty() {
            Some((*base).clone())
        } else if self.render_ok
            && let Some(flat) = self
                .renderer
                .as_ref()
                .and_then(|r| r.image_for(&base, &doc))
            && flat.width == base.width
            && flat.height == base.height
        {
            // The worker's image is exactly the flattened output when it shows this document.
            Some(flat)
        } else {
            None
        };
        let ready = match (ready, &frame) {
            (Some(flat), None) => {
                self.complete(shared, action, base, doc, (flat, None), rect);
                return;
            }
            (r, _) => r,
        };
        let (tx, rx) = channel();
        let (b, d, fonts, ctx2) = (base.clone(), doc.clone(), self.fonts.clone(), ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("overlay-finish".into())
            .spawn(move || {
                let flat = match ready {
                    Some(f) => Some(f),
                    None => render::flatten(&b, &d, &fonts),
                };
                let r = match (flat, frame) {
                    (Some(f), Some(fr)) => {
                        Some((stinkshot_core::beautify::apply(&f, &fr), Some(f)))
                    }
                    (f, _) => f.map(|f| (f, None)),
                };
                let _ = tx.send(r);
                ctx2.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.finishing = Some(Finishing {
                    rx,
                    action,
                    base,
                    doc,
                    rect,
                })
            }
            Err(e) => {
                log::error!("overlay finish thread: {e}");
                shared.outbox.push(Command::Notify {
                    title: tr!("overlay.error.finish_title").into(),
                    body: tr!("overlay.error.finish_body").into(),
                    error: true,
                })
            }
        }
    }

    /// Virtual-desktop rect a finish reports: the selection on the screen, or in an Editor
    /// Window the original region (moved and sized by the crop) when there is one.
    fn output_rect(&self, sel: PxRect) -> PxRect {
        match self.fixed_rect {
            Some(r) => PxRect::new(
                r.x + self.crop.x,
                r.y + self.crop.y,
                self.crop.w,
                self.crop.h,
            ),
            None => hover::local_to_virtual(sel, self.bounds),
        }
    }

    /// Edit in Window (button, or Enter with After Selecting a Region = Open Editor
    /// Window): hand the picture and its annotations to an Editor Window and close, which
    /// unfreezes the screen.
    pub(super) fn open_in_window(&mut self, shared: &mut Shared) {
        if self.finishing.is_some() || self.closed || self.windowed {
            return;
        }
        let Some((sel, base, doc)) = self.take_output() else {
            return;
        };
        let (mode, editing, source, rect) = match &self.annotate_meta {
            Some((m, e, s)) => (*m, *e, s.clone(), None),
            None => {
                let rect = hover::local_to_virtual(sel, self.bounds);
                self.remember_region(shared, rect);
                let mut source = self.source_info(sel);
                // The measure tool's logical px readout, as on the frozen screen.
                let c = (sel.x + sel.w / 2, sel.y + sel.h / 2);
                source.scale = Some(self.monitor_at(c).1);
                ("region", None, source, Some(rect))
            }
        };
        self.persist_prefs(shared);
        self.persist_beautify(shared);
        shared
            .outbox
            .push(Command::OpenEditor(Box::new(crate::state::EditorRequest {
                base: (*base).clone(),
                doc,
                mode,
                editing,
                source,
                name: None,
                rect,
                undo: std::mem::take(&mut self.undo),
            })));
        self.closed = true;
    }

    pub(super) fn poll_finish(&mut self, ctx: &Context, shared: &mut Shared) {
        let Some(f) = &self.finishing else { return };
        match f.rx.try_recv() {
            Ok(Some(out)) => {
                if let Some(f) = self.finishing.take() {
                    self.complete(shared, f.action, f.base, f.doc, out, f.rect);
                }
            }
            Ok(None) | Err(TryRecvError::Disconnected) => {
                self.finishing = None;
                shared.outbox.push(Command::Notify {
                    title: tr!("overlay.error.render_title").into(),
                    body: tr!("overlay.error.render_body").into(),
                    error: true,
                });
            }
            Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(16)),
        }
    }

    fn complete(
        &mut self,
        shared: &mut Shared,
        action: FinishAction,
        base: Arc<Rgba>,
        doc: Doc,
        (flat, unframed): (Rgba, Option<Rgba>),
        rect: PxRect,
    ) {
        self.persist_prefs(shared);
        self.persist_beautify(shared);
        let changed = self.changed();
        let sel = self.sel.unwrap_or_default();
        let (mode, editing, source) = match &self.annotate_meta {
            Some((m, e, s)) => (*m, *e, s.clone()),
            None => ("region", None, self.source_info(sel)),
        };
        if self.annotate_meta.is_none() {
            self.remember_region(shared, rect);
        }
        shared
            .outbox
            .push(Command::CaptureDone(Box::new(CaptureOutput {
                base: (*base).clone(),
                doc,
                flattened: flat,
                unframed,
                rect,
                action,
                source,
                mode,
                editing,
                changed,
            })));
        if !super::window_host::stays_open(self.windowed, action, editing, changed) {
            self.closed = true;
        } else if action == FinishAction::Save {
            // Counts as saved from here on; `save_failed` takes that back.
            self.mark_clean();
        }
    }

    // ---------------------------------------------------------------- toolbar actions

    /// Toolbar grip: drag undocks and moves the whole toolbar, double click docks it again.
    /// The undocked spot is remembered for the next overlays of this session.
    fn grip(&mut self, ctx: &Context, ev: GripEvent) {
        let ppp = ctx.pixels_per_point();
        let px = |p: Pos2| (p.x * ppp, p.y * ppp);
        match ev {
            GripEvent::Start(p) => {
                // Start from where the bar is drawn (docked, undocked, or a remembered spot
                // that is ignored on this monitor). Nothing undocks until the pointer moves:
                // egui also starts a drag on a long press that never moves.
                let start_origin = self.bar_drawn_at.or(self.bar_origin).unwrap_or_default();
                self.grip_drag = Some(toolbar::GripDrag::new(px(p), start_origin));
                self.popup = None;
            }
            GripEvent::Move(p) => {
                if let Some(d) = self.grip_drag.as_mut()
                    && d.track(px(p), toolbar::UNDOCK_THRESHOLD_PX)
                {
                    self.bar_origin = Some(d.target(px(p)));
                    self.bar_from_memory = false;
                }
            }
            GripEvent::End => {
                let moved = self.grip_drag.take().is_some_and(|d| d.moved);
                // Store the clamped spot, not the raw pointer target, so the next drag
                // starts from where the bar really is.
                if moved && let (Some(origin), Some(sel)) = (self.bar_origin, self.sel) {
                    let (at, _, _) = self.undocked_bars(origin, ppp, self.canvas_rect_screen(sel));
                    self.bar_origin = Some(at);
                    // An Editor Window's spot is its own, not the screen overlay's.
                    if !self.windowed {
                        toolbar::remember(Some(toolbar::to_virtual(at, self.bounds)));
                    }
                }
            }
            GripEvent::Redock => {
                self.grip_drag = None;
                self.bar_origin = None;
                self.bar_from_memory = false;
                if !self.windowed {
                    toolbar::remember(None);
                }
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn apply_actions(
        &mut self,
        ctx: &Context,
        shared: &mut Shared,
        actions: Vec<UiAction>,
    ) {
        for a in actions {
            match a {
                UiAction::Tool(t) => self.pick_tool(t),
                UiAction::Finish(f) => self.finish(ctx, shared, f),
                UiAction::Cancel => self.cancel_clicked(shared),
                UiAction::Color(c) => {
                    self.set_color(c);
                    self.popup = None;
                }
                UiAction::Width(w) => {
                    self.set_width(w);
                    self.popup = None;
                }
                UiAction::Eyedropper => self.toggle_eyedropper(),
                UiAction::Shape(o) => self.apply_shape_opt(o),
                UiAction::HighlightBox(on) => self.set_highlight_box(on),
                UiAction::ZoomFit => self.set_view(View::IDENTITY),
                UiAction::EditInWindow => self.open_in_window(shared),
                UiAction::ToggleAddRegions => {
                    self.add_regions = !self.add_regions;
                    if self.add_regions {
                        self.flash_notice(tr!("overlay.notice.add_regions_hint"));
                    }
                }
                UiAction::Ratio(r) => {
                    // The size chip ends typing (a resize may move the region origin).
                    self.commit_text();
                    self.aspect = r;
                    if let (Some(rr), Some(sel)) = (r, self.sel)
                        && self.sel_editable()
                    {
                        let new = selection::apply_ratio(sel, rr, self.sel_bounds());
                        self.set_sel(new);
                    }
                }
                UiAction::OpenExact => {
                    // The Exact field takes the keyboard: typing on the image ends.
                    self.commit_text();
                    if let Some(sel) = self.sel {
                        self.exact_text = format!("{} x {}", sel.w, sel.h);
                    }
                    self.exact_open = true;
                    self.exact_just_opened = true;
                }
                UiAction::ExactSize(w, h) => {
                    self.commit_text();
                    if let Some(sel) = self.sel {
                        let new = selection::apply_exact_size(sel, w, h, self.sel_bounds());
                        self.set_sel(new);
                        self.aspect = None;
                    }
                    self.exact_open = false;
                }
                UiAction::CloseExact => self.exact_open = false,
                UiAction::Mode(m) => self.set_mode(m, shared),
                UiAction::RegionTo(p) => self.region_to(p, shared),
                UiAction::TogglePopup(p) => {
                    self.picking = false;
                    self.cutting = false;
                    self.popup = if self.popup == Some(p) { None } else { Some(p) };
                }
                UiAction::Grip(ev) => self.grip(ctx, ev),
                UiAction::FindSensitive => {
                    self.scan = None;
                    if self.beautify_open {
                        self.close_beautify(shared);
                    }
                    self.toggle_smart_redact(ctx, shared)
                }
                UiAction::Smart(a) => self.apply_smart_action(shared, a),
                UiAction::ToggleScan => self.toggle_scan(ctx, shared),
                UiAction::Scan(a) => self.apply_scan_action(a),
                UiAction::ToggleBeautify => self.toggle_beautify(shared),
                UiAction::Beautify(a) => self.apply_beautify_action(shared, a),
                UiAction::Picker(a) => self.apply_picker_action(shared, a),
                UiAction::Stamp(s) => {
                    self.stamp = s;
                    self.prefs_dirty = true;
                    ctx.request_repaint();
                }
                UiAction::Picture(a) => {
                    self.apply_picture_action(a);
                    ctx.request_repaint();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stinkshot_core::config::AfterRegion;

    #[test]
    fn keyboard_started_region_waits_for_enter() {
        assert!(opens_right_away(AfterRegion::Instant, false));
        assert!(!opens_right_away(AfterRegion::Instant, true));
        assert!(!opens_right_away(AfterRegion::Window, false));
        assert!(!opens_right_away(AfterRegion::Annotate, false));
    }
}
