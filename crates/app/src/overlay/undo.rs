//! Snapshot undo/redo stack. Each entry is a full `Doc` clone: annotation docs are small
//! (dozens of shapes), so snapshots are simpler and more robust than operation logs. A step
//! that replaced the picture (rotate, resize, cut out) keeps the other picture too.

use std::sync::Arc;

use stinkshot_core::annotate::Doc;
use stinkshot_core::picture::Picture;

const MAX_DEPTH: usize = 200;
/// Most memory the pictures kept for undo may take. The newest one always stays.
const MAX_PICTURE_BYTES: usize = 512 << 20;

#[derive(Debug)]
struct Entry {
    doc: Doc,
    /// The picture `doc` belongs to, when going to this entry changes the picture.
    picture: Option<Picture>,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    past: Vec<Entry>,
    future: Vec<Entry>,
    /// Counts every change to the stack (see `generation`).
    generation: u64,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `before` (the state prior to a mutation). Clears the redo branch. Consecutive
    /// identical snapshots are collapsed.
    pub fn push(&mut self, before: &Doc) {
        // Not one that brings back another picture: that is a step of its own.
        if self
            .past
            .last()
            .is_some_and(|e| e.picture.is_none() && e.doc == *before)
        {
            return;
        }
        self.record(Entry {
            doc: before.clone(),
            picture: None,
        });
    }

    /// Like `push`, for a change that replaces `picture` itself.
    pub fn push_picture(&mut self, before: &Doc, picture: Picture) {
        // The step that led here changed nothing (`push` was called for it all the same).
        if self
            .past
            .last()
            .is_some_and(|e| e.picture.is_none() && e.doc == *before)
        {
            self.past.pop();
        }
        self.record(Entry {
            doc: before.clone(),
            picture: Some(picture),
        });
        while self.picture_bytes() > MAX_PICTURE_BYTES {
            let mut kept = (0..self.past.len()).filter(|&i| self.past[i].picture.is_some());
            let (Some(oldest), Some(_)) = (kept.next(), kept.next()) else {
                break;
            };
            self.past.drain(..=oldest);
        }
    }

    fn record(&mut self, e: Entry) {
        self.past.push(e);
        if self.past.len() > MAX_DEPTH {
            self.past.remove(0);
        }
        self.future.clear();
        self.generation += 1;
    }

    fn picture_bytes(&self) -> usize {
        let mut seen = Vec::new();
        let pictures = self.past.iter().chain(&self.future);
        for p in pictures.filter_map(|e| e.picture.as_ref()) {
            if !seen.iter().any(|s| Arc::ptr_eq(s, &p.image)) {
                seen.push(p.image.clone());
            }
        }
        seen.iter().map(|i| i.data.len()).sum()
    }

    /// Changes whenever an entry is pushed, undone or redone: equal values mean the stack
    /// was not touched in between (arrow-key nudges use it to share one entry).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }
    #[cfg(test)]
    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.past.clear();
        self.future.clear();
    }

    /// Undo: returns the document to restore, and the picture when that changes too,
    /// remembering `current` (and `picture`, what the editor shows now) for redo.
    pub fn undo(
        &mut self,
        current: &Doc,
        picture: Option<Picture>,
    ) -> Option<(Doc, Option<Picture>)> {
        let prev = self.past.pop()?;
        self.future.push(Entry {
            doc: current.clone(),
            picture: picture.filter(|_| prev.picture.is_some()),
        });
        self.generation += 1;
        Some((prev.doc, prev.picture))
    }

    pub fn redo(
        &mut self,
        current: &Doc,
        picture: Option<Picture>,
    ) -> Option<(Doc, Option<Picture>)> {
        let next = self.future.pop()?;
        self.past.push(Entry {
            doc: current.clone(),
            picture: picture.filter(|_| next.picture.is_some()),
        });
        self.generation += 1;
        Some((next.doc, next.picture))
    }

    /// Apply `f` to every stored snapshot of the picture that shows now (used when the
    /// selection origin moves so that history stays in the same coordinate space as the live
    /// document). Those of another picture come back with their own crop.
    pub fn map_docs(&mut self, mut f: impl FnMut(&mut Doc)) {
        for side in [&mut self.past, &mut self.future] {
            for e in side.iter_mut().rev().take_while(|e| e.picture.is_none()) {
                f(&mut e.doc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stinkshot_core::RectF;
    use stinkshot_core::annotate::{ShapeKind, Style};

    fn add(doc: &mut Doc, x: f32) {
        doc.add(
            ShapeKind::Redact {
                rect: RectF::new(x, 0.0, 5.0, 5.0),
            },
            Style::default(),
        );
    }

    #[test]
    fn undo_redo_round_trip() {
        let mut doc = Doc::new(100, 100);
        let mut st = UndoStack::new();
        assert!(!st.can_undo());
        st.push(&doc);
        add(&mut doc, 1.0);
        st.push(&doc);
        add(&mut doc, 2.0);
        assert_eq!(doc.shapes.len(), 2);

        doc = st.undo(&doc, None).unwrap().0;
        assert_eq!(doc.shapes.len(), 1);
        doc = st.undo(&doc, None).unwrap().0;
        assert_eq!(doc.shapes.len(), 0);
        assert!(st.undo(&doc, None).is_none());

        doc = st.redo(&doc, None).unwrap().0;
        assert_eq!(doc.shapes.len(), 1);
        doc = st.redo(&doc, None).unwrap().0;
        assert_eq!(doc.shapes.len(), 2);
        assert!(st.redo(&doc, None).is_none());
    }

    #[test]
    fn new_edit_clears_redo() {
        let mut doc = Doc::new(100, 100);
        let mut st = UndoStack::new();
        st.push(&doc);
        add(&mut doc, 1.0);
        doc = st.undo(&doc, None).unwrap().0;
        assert!(st.can_redo());
        st.push(&doc);
        add(&mut doc, 9.0);
        assert!(!st.can_redo());
    }

    #[test]
    fn map_docs_touches_history() {
        let mut doc = Doc::new(100, 100);
        let mut st = UndoStack::new();
        add(&mut doc, 1.0);
        st.push(&doc);
        add(&mut doc, 2.0);
        st.map_docs(|d| d.base_width = 7);
        let prev = st.undo(&doc, None).unwrap().0;
        assert_eq!(prev.base_width, 7);
    }

    #[test]
    fn identical_snapshots_collapse_and_depth_is_bounded() {
        let doc = Doc::new(10, 10);
        let mut st = UndoStack::new();
        st.push(&doc);
        st.push(&doc);
        assert_eq!(st.past.len(), 1);
        let mut d = doc.clone();
        for i in 0..(MAX_DEPTH + 20) {
            st.push(&d);
            add(&mut d, i as f32);
        }
        assert_eq!(st.past.len(), MAX_DEPTH);
        st.clear();
        assert!(!st.can_undo() && !st.can_redo());
    }
    fn picture(side: u32) -> Picture {
        Picture {
            image: Arc::new(stinkshot_core::Rgba::new(side, side)),
            crop: stinkshot_core::PxRect::new(0, 0, side as i32, side as i32),
        }
    }

    #[test]
    fn a_replaced_picture_comes_back_and_goes_again() {
        let (a, b) = (picture(10), picture(20));
        let mut doc = Doc::new(10, 10);
        let mut st = UndoStack::new();
        st.push(&doc);
        add(&mut doc, 1.0);
        st.push_picture(&doc, a.clone());
        // Nothing moved, but it is another picture: undo must not skip a step.
        st.push(&doc);
        add(&mut doc, 2.0);

        // The crop of the new picture moves: only its own snapshots follow.
        st.map_docs(|d| d.base_width = 7);
        let (d, p) = st.undo(&doc, Some(b.clone())).unwrap();
        assert_eq!((d.shapes.len(), d.base_width, p), (1, 7, None));
        let (d, p) = st.undo(&d, Some(b.clone())).unwrap();
        assert_eq!((d.shapes.len(), d.base_width), (1, 10));
        assert_eq!(p, Some(a.clone()));
        let (d, p) = st.redo(&d, Some(a.clone())).unwrap();
        assert_eq!((d.shapes.len(), d.base_width), (1, 7));
        assert_eq!(p, Some(b.clone()));
        // And back once more.
        assert_eq!(st.undo(&d, Some(b)).unwrap().1, Some(a));
    }

    #[test]
    fn old_pictures_make_room() {
        let mut st = UndoStack::new();
        let doc = Doc::new(10, 10);
        // 144 MB each: three fit.
        for i in 0..5 {
            let mut d = doc.clone();
            add(&mut d, i as f32);
            st.push_picture(&d, picture(6000));
        }
        assert_eq!(st.past.len(), 3);
        // The same picture twice counts once.
        let p = picture(6000);
        let mut st = UndoStack::new();
        for i in 0..5 {
            let mut d = doc.clone();
            add(&mut d, i as f32);
            st.push_picture(&d, p.clone());
        }
        assert_eq!(st.past.len(), 5);
        // One that is too big on its own stays.
        let mut st = UndoStack::new();
        st.push(&doc);
        st.push_picture(&doc, picture(12000));
        assert_eq!(st.past.len(), 1);
    }
}
