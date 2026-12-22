//! Saving an editor's result into history. Shared by every editor host (the full-screen
//! overlay and the windowed editor): a host finishes by pushing `Command::CaptureDone` with
//! a `FinishAction`, and the capture worker writes history through `write_to_history` with
//! the item `history_target` picks. Hosts map Ctrl+S / Ctrl+Shift+S with `save_shortcut`.
//!
//! Re-editing a history item (`editing: Some(id)`):
//! - `Save` (Ctrl+S) writes the edits back to that item: the image file, its re-edit sidecar
//!   (the picture under the annotations and the annotations that are still editable, so
//!   the item stays re-editable; see `write_sidecar` for what it never holds), the index
//!   row (size, bytes, OCR text reset) and the thumbnail (dropped, regenerated on demand).
//! - `SaveCopy` and `SaveAs` (file dialog) add a new history item and leave the original
//!   untouched: Save As asks for another file, so it must not replace this one, least of
//!   all when the dialog is cancelled.
//! - `Copy` and `Pin` also write changed annotations back. Unchanged, or for a file the user
//!   put in the folder, they leave the item alone; a cropped picture becomes a new item, so
//!   the part cut off is not lost.
//! - `CopyText` never writes: the text is the result.

use std::path::{Path, PathBuf};

use anyhow::Context;
use stinkshot_core::Rgba;
use stinkshot_core::annotate::{self, Doc};
use stinkshot_core::config::Config;
use stinkshot_core::naming::{self, NameParts};
use stinkshot_history::{EXTERNAL_MODE, History, ItemId, ItemKind, NewItem};

use crate::filedialog;
use crate::state::{Changed, FinishAction, SourceInfo};

/// Where a finished edit goes in History.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    New,
    /// Over the item being re-edited.
    Update(ItemId),
    /// Nothing is written: History keeps this item as it is.
    Keep(ItemId),
}

/// Where finishing with `action` puts the edit (see the module docs for the rules).
pub fn history_target(
    history: &History,
    action: FinishAction,
    editing: Option<ItemId>,
    changed: Changed,
) -> Target {
    let Some(id) = editing else {
        return Target::New;
    };
    match action {
        FinishAction::Save => Target::Update(id),
        FinishAction::SaveCopy | FinishAction::SaveAs => Target::New,
        FinishAction::CopyText => Target::Keep(id),
        FinishAction::Copy | FinishAction::Pin | FinishAction::Print | FinishAction::Quick => {
            match changed {
                Changed::Nothing => Target::Keep(id),
                Changed::Annotations if is_own(history, id) => Target::Update(id),
                Changed::Annotations | Changed::Crop => Target::New,
            }
        }
    }
}

/// Stinkshot made this item (it is not a file the user put in the folder).
fn is_own(history: &History, id: ItemId) -> bool {
    matches!(history.get(id), Ok(Some(m)) if m.mode != EXTERNAL_MODE)
}

/// Whether finishing with `action` also puts the image on the clipboard.
pub fn copies_image(action: FinishAction, copy_to_clipboard: bool) -> bool {
    match action {
        FinishAction::Copy => true,
        FinishAction::SaveAs
        | FinishAction::Save
        | FinishAction::SaveCopy
        | FinishAction::Pin
        | FinishAction::Print
        | FinishAction::Quick => copy_to_clipboard,
        FinishAction::CopyText => false,
    }
}

/// The finish action for the save shortcut: Ctrl+S saves a re-edited history item in place
/// and Ctrl+Shift+S opens Save As; for a new capture both open Save As.
pub fn save_shortcut(editing: bool, shift: bool) -> FinishAction {
    if editing && !shift {
        FinishAction::Save
    } else {
        FinishAction::SaveAs
    }
}

/// Encode `img` as the file its extension names and write it atomically.
pub fn encode_save(img: &Rgba, path: &Path, cfg: &Config) -> anyhow::Result<()> {
    encode_save_with(img, path, cfg, None)
}

/// `encode_save` that writes `png` (the same image, already encoded with `Rgba::to_png`)
/// as is when `path` is a PNG, instead of encoding it again.
pub fn encode_save_with(
    img: &Rgba,
    path: &Path,
    cfg: &Config,
    png: Option<&[u8]>,
) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let is_png = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let bytes = match png {
        Some(p) if is_png => std::borrow::Cow::Borrowed(p),
        _ => std::borrow::Cow::Owned(
            filedialog::encode_for_path(img, path, cfg.capture.jpeg_quality)
                .with_context(|| format!("encode {}", path.display()))?,
        ),
    };
    // A queued re-compression of this file must not swap in an older picture after this.
    let _g = crate::recompress::write_lock();
    stinkshot_core::image::write_atomic(path, &bytes)
        .with_context(|| format!("write {}", path.display()))
}

/// What `write_to_history` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryWrite {
    pub id: ItemId,
    pub path: PathBuf,
    /// An existing item was overwritten (otherwise a new one was added).
    pub updated: bool,
    /// The picture is saved, but its annotations could not be kept editable.
    pub flattened_only: bool,
}

/// The picture is on disk at `path`, but the index did not take it.
#[derive(Debug)]
pub struct NotIndexed {
    pub path: PathBuf,
}

impl std::fmt::Display for NotIndexed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the picture is saved but not in the index")
    }
}

/// One finished edit for `write_to_history`.
pub struct EditResult<'a> {
    /// Unannotated pixels (the original when re-editing).
    pub base: &'a Rgba,
    pub doc: &'a Doc,
    /// The exported image.
    pub flat: &'a Rgba,
    /// The export without its Beautify frame, when one was applied.
    pub unframed: Option<&'a Rgba>,
    pub source: &'a SourceInfo,
    pub mode: &'a str,
}

/// Write the flattened image (+ re-edit sidecar) into the history folder and index it.
/// `target` overwrites that item; None, or an item that no longer exists, adds a new one.
/// Background re-compression is up to the caller.
#[cfg(test)]
pub fn write_to_history(
    history: &History,
    cfg: &Config,
    r: &EditResult,
    target: Option<ItemId>,
) -> anyhow::Result<HistoryWrite> {
    write_to_history_with(history, cfg, r, target, None)
}

/// Whether `write_to_history` with `target` would save `width` x `height` as a PNG (so a
/// PNG encoded for the clipboard can be written as is).
pub fn history_saves_png(
    history: &History,
    cfg: &Config,
    target: Option<ItemId>,
    width: u32,
    height: u32,
) -> bool {
    use stinkshot_core::image::ImageFormat;
    if let Some(id) = target
        && let Ok(Some(meta)) = history.get(id)
    {
        return filedialog::format_for_path(&meta.path) == ImageFormat::Png;
    }
    cfg.capture.format.for_size(width, height) == ImageFormat::Png
}

/// `write_to_history` with `png`, the exported image already encoded by `Rgba::to_png`,
/// written as is when the history file is a PNG.
pub fn write_to_history_with(
    history: &History,
    cfg: &Config,
    r: &EditResult,
    target: Option<ItemId>,
    png: Option<&[u8]>,
) -> anyhow::Result<HistoryWrite> {
    let flat = r.flat;
    if let Some(id) = target
        && let Some(meta) = history.get(id)?
    {
        let path = meta.path;
        encode_save_with(flat, &path, cfg, png)?;
        let flattened_only = !write_sidecar(cfg, &path, r.base, r.doc, r.unframed, true);
        // Size, bytes, OCR text reset, and the cached thumbnail dropped (regenerated from
        // the new file on the next request).
        history
            .touch(id, flat.width, flat.height)
            .with_context(|| NotIndexed { path: path.clone() })?;
        return Ok(HistoryWrite {
            id,
            path,
            updated: true,
            flattened_only,
        });
    }
    // A picture too large for the chosen format (a long scrolling capture as WebP) is saved
    // as PNG instead of failing.
    let fmt = cfg.capture.format.for_size(flat.width, flat.height);
    let parts = NameParts {
        now: chrono::Local::now(),
        app: &r.source.app,
        title: &r.source.window_title,
        width: flat.width,
        height: flat.height,
    };
    let path = naming::unique_path(
        history.folder(),
        &cfg.capture.filename_pattern,
        &parts,
        fmt.extension(),
    );
    let t0 = std::time::Instant::now();
    encode_save_with(flat, &path, cfg, png)?;
    log::debug!(
        "saved {}x{} {:?} in {:.1} ms (encode + write)",
        flat.width,
        flat.height,
        fmt,
        t0.elapsed().as_secs_f64() * 1000.0
    );
    // `true`: a sidecar left under this name by a file deleted outside the app must go.
    let flattened_only = !write_sidecar(cfg, &path, r.base, r.doc, r.unframed, true);
    let id = history
        .add(NewItem {
            path: path.clone(),
            kind: Some(ItemKind::Image),
            width: flat.width,
            height: flat.height,
            app: r.source.app.clone(),
            window_title: r.source.window_title.clone(),
            mode: r.mode.to_string(),
        })
        .with_context(|| NotIndexed { path: path.clone() })?;
    Ok(HistoryWrite {
        id,
        path,
        updated: false,
        flattened_only,
    })
}

/// The re-edit sidecar. With Keep Editable Originals on and annotations present: the
/// capture with every Blur, Pixelate and Redact already applied, plus the document. What
/// the saved picture hides is not in it: a shape under a redaction (pasted picture,
/// pointer, text) is stored only as the pixels the picture shows and is no longer
/// editable, together with everything below that redaction. Annotations that nothing
/// covers are stored in clear (their text, and pasted pictures in full), and so is the
/// capture under them: an arrow or a text box over a spot does not hide it from the
/// sidecar. `annotate::save_editable` does this.
/// Otherwise, for a framed export (Beautify), the picture without the frame and no
/// annotations: it holds nothing the export does not show (redactions are already in it),
/// and a re-edit starts from it instead of framing the frame.
/// False when there was something to keep and it could not be written.
pub(crate) fn write_sidecar(
    cfg: &Config,
    path: &Path,
    base: &Rgba,
    doc: &Doc,
    unframed: Option<&Rgba>,
    drop_stale: bool,
) -> bool {
    let flat_doc;
    let keep = if cfg.history.keep_editable && !doc.shapes.is_empty() {
        Some((base, doc))
    } else if let Some(u) = unframed {
        flat_doc = Doc::new(u.width, u.height);
        Some((u, &flat_doc))
    } else {
        None
    };
    if let Some((b, d)) = keep {
        if let Err(e) = annotate::save_editable(path, b, d) {
            log::warn!("could not save an edit sidecar: {e:#}");
            return false;
        }
    } else if drop_stale && let Err(e) = annotate::delete_editable(path) {
        log::warn!("could not remove a stale edit sidecar: {e:#}");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use stinkshot_core::annotate::{ShapeKind, Style};
    use stinkshot_core::geom::RectF;
    use stinkshot_history::Query;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!(
                "stinkshot-edit-save-{tag}-{}-{}",
                std::process::id(),
                chrono::Local::now().format("%H%M%S%f")
            ));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn doc_with(n: usize) -> Doc {
        let mut d = Doc::new(8, 8);
        for i in 0..n {
            d.add(
                ShapeKind::Rect {
                    rect: RectF {
                        x: i as f32,
                        y: 1.0,
                        w: 3.0,
                        h: 3.0,
                    },
                    corner_radius: 0.0,
                },
                Style::default(),
            );
        }
        d
    }

    fn cfg() -> Config {
        let mut c = Config::default();
        c.capture.format = stinkshot_core::image::ImageFormat::Png;
        c.history.keep_editable = true;
        c
    }

    fn px(img: &Rgba) -> [u8; 4] {
        [img.data[0], img.data[1], img.data[2], img.data[3]]
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    #[test]
    fn targets_and_shortcuts() {
        let tmp = Tmp::new("targets");
        let history = History::open(&tmp.0).unwrap();
        let add = |name: &str, mode: &str| {
            let path = tmp.0.join(name);
            Rgba::filled(4, 4, RED)
                .save(&path, stinkshot_core::image::ImageFormat::Png, 90)
                .unwrap();
            history
                .add(NewItem {
                    path,
                    kind: Some(ItemKind::Image),
                    width: 4,
                    height: 4,
                    mode: mode.into(),
                    ..Default::default()
                })
                .unwrap()
        };
        let own = add("own.png", "region");
        let theirs = add("theirs.png", EXTERNAL_MODE);
        let to = |a, id, c| history_target(&history, a, id, c);
        use Changed::{Annotations, Crop, Nothing};
        // Save means this item, whatever it is.
        assert_eq!(to(FinishAction::Save, Some(own), Crop), Target::Update(own));
        assert_eq!(
            to(FinishAction::Save, Some(theirs), Annotations),
            Target::Update(theirs)
        );
        for a in [FinishAction::SaveAs, FinishAction::SaveCopy] {
            assert_eq!(to(a, Some(own), Annotations), Target::New);
        }
        for a in [FinishAction::Copy, FinishAction::Pin, FinishAction::Print] {
            assert_eq!(to(a, Some(own), Nothing), Target::Keep(own));
            assert_eq!(to(a, Some(own), Annotations), Target::Update(own));
            // The cut-off part stays in the old item, and the user's own file as it was.
            assert_eq!(to(a, Some(own), Crop), Target::New);
            assert_eq!(to(a, Some(theirs), Annotations), Target::New);
        }
        assert_eq!(
            to(FinishAction::CopyText, Some(own), Crop),
            Target::Keep(own)
        );
        assert_eq!(to(FinishAction::Copy, None, Nothing), Target::New);
        assert_eq!(save_shortcut(true, false), FinishAction::Save);
        assert_eq!(save_shortcut(true, true), FinishAction::SaveAs);
        assert_eq!(save_shortcut(false, false), FinishAction::SaveAs);
        assert_eq!(save_shortcut(false, true), FinishAction::SaveAs);
        assert!(copies_image(FinishAction::Copy, false));
        assert!(!copies_image(FinishAction::Save, false));
        assert!(copies_image(FinishAction::SaveCopy, true));
        assert!(!copies_image(FinishAction::CopyText, true));
    }

    #[test]
    fn save_writes_back_and_save_copy_adds_new_item() {
        let tmp = Tmp::new("back");
        let history = History::open(&tmp.0).unwrap();
        let cfg = cfg();
        let source = SourceInfo {
            app: "notepad".into(),
            window_title: "notes".into(),
            scale: None,
        };
        let base = Rgba::filled(8, 8, RED);

        // The first capture: a new item with a sidecar keeping the base.
        let doc1 = doc_with(1);
        let flat1 = Rgba::filled(8, 8, BLUE);
        let first = write_to_history(
            &history,
            &cfg,
            &EditResult {
                base: &base,
                doc: &doc1,
                flat: &flat1,
                unframed: None,
                source: &source,
                mode: "region",
            },
            None,
        )
        .unwrap();
        assert!(!first.updated);
        assert!(history.thumbnail(first.id, 64).unwrap().is_some());

        // Re-edit, Save: same item, same file, new pixels, original base kept.
        let doc2 = doc_with(2);
        let flat2 = Rgba::filled(10, 6, GREEN);
        let saved = write_to_history(
            &history,
            &cfg,
            &EditResult {
                base: &base,
                doc: &doc2,
                flat: &flat2,
                unframed: None,
                source: &source,
                mode: "region",
            },
            Some(first.id),
        )
        .unwrap();
        assert_eq!(
            saved,
            HistoryWrite {
                id: first.id,
                path: first.path.clone(),
                updated: true,
                flattened_only: false,
            }
        );
        assert_eq!(history.stats().unwrap().count, 1);
        let meta = history.get(first.id).unwrap().unwrap();
        assert_eq!((meta.width, meta.height), (10, 6));
        assert_eq!(meta.bytes, std::fs::metadata(&first.path).unwrap().len());
        assert_eq!(meta.mode, "region");
        assert_eq!(px(&Rgba::load(&first.path).unwrap()), GREEN);
        let (side_base, side_doc) = annotate::load_editable(&first.path).unwrap().unwrap();
        assert_eq!(px(&side_base), RED);
        assert_eq!(side_doc.shapes.len(), 2);
        // The thumbnail follows the new file.
        let thumb = history.thumbnail(first.id, 64).unwrap().unwrap();
        assert_eq!(px(&Rgba::load(&thumb).unwrap()), GREEN);

        // Save as Copy: a new item; the original stays as saved.
        let doc3 = doc_with(3);
        let flat3 = Rgba::filled(8, 8, BLUE);
        let copy = write_to_history(
            &history,
            &cfg,
            &EditResult {
                base: &base,
                doc: &doc3,
                flat: &flat3,
                unframed: None,
                source: &source,
                mode: "region",
            },
            None,
        )
        .unwrap();
        assert!(!copy.updated);
        assert_ne!(copy.id, first.id);
        assert_ne!(copy.path, first.path);
        let all = history
            .query(&Query {
                limit: 0,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(px(&Rgba::load(&first.path).unwrap()), GREEN);
        assert_eq!(
            annotate::load_editable(&first.path)
                .unwrap()
                .unwrap()
                .1
                .shapes
                .len(),
            2
        );
        let (copy_base, copy_doc) = annotate::load_editable(&copy.path).unwrap().unwrap();
        assert_eq!(px(&copy_base), RED);
        assert_eq!(copy_doc.shapes.len(), 3);
        assert_eq!(history.get(copy.id).unwrap().unwrap().app, "notepad");
    }

    #[test]
    fn saving_a_deleted_item_adds_it_again() {
        let tmp = Tmp::new("gone");
        let history = History::open(&tmp.0).unwrap();
        let base = Rgba::filled(4, 4, RED);
        let doc = Doc::new(4, 4);
        let w = write_to_history(
            &history,
            &cfg(),
            &EditResult {
                base: &base,
                doc: &doc,
                flat: &base,
                unframed: None,
                source: &SourceInfo::default(),
                mode: "region",
            },
            Some(12345),
        )
        .unwrap();
        assert!(!w.updated);
        assert!(w.path.is_file());
    }

    #[test]
    fn removing_every_annotation_drops_the_sidecar() {
        let tmp = Tmp::new("clear");
        let history = History::open(&tmp.0).unwrap();
        let cfg = cfg();
        let base = Rgba::filled(8, 8, RED);
        let r = |doc: &Doc, flat: &Rgba, target| {
            write_to_history(
                &history,
                &cfg,
                &EditResult {
                    base: &base,
                    doc,
                    flat,
                    unframed: None,
                    source: &SourceInfo::default(),
                    mode: "region",
                },
                target,
            )
            .unwrap()
        };
        let first = r(&doc_with(1), &Rgba::filled(8, 8, BLUE), None);
        assert!(annotate::load_editable(&first.path).unwrap().is_some());
        let again = r(&Doc::new(8, 8), &base, Some(first.id));
        assert!(again.updated);
        assert!(annotate::load_editable(&first.path).unwrap().is_none());
    }

    #[test]
    fn a_png_encoded_for_the_clipboard_is_written_as_is() {
        let tmp = Tmp::new("png");
        let history = History::open(&tmp.0).unwrap();
        let mut cfg = cfg();
        let flat = Rgba::filled(8, 8, BLUE);
        let png = flat.to_png().unwrap();
        let doc = Doc::new(8, 8);
        let res = EditResult {
            base: &flat,
            doc: &doc,
            flat: &flat,
            unframed: None,
            source: &SourceInfo::default(),
            mode: "region",
        };
        assert!(history_saves_png(&history, &cfg, None, 8, 8));
        let w = write_to_history_with(&history, &cfg, &res, None, Some(&png)).unwrap();
        // Byte-identical to encoding it here, so nothing changes on disk.
        assert_eq!(std::fs::read(&w.path).unwrap(), png);
        assert!(history_saves_png(&history, &cfg, Some(w.id), 8, 8));

        // A JPEG history encodes its own file and ignores the PNG.
        cfg.capture.format = stinkshot_core::image::ImageFormat::Jpeg;
        assert!(!history_saves_png(&history, &cfg, None, 8, 8));
        let j = write_to_history_with(&history, &cfg, &res, None, Some(&png)).unwrap();
        assert_eq!(
            filedialog::format_for_path(&j.path),
            stinkshot_core::image::ImageFormat::Jpeg
        );
        assert_ne!(std::fs::read(&j.path).unwrap(), png);
        assert!(!history_saves_png(&history, &cfg, Some(j.id), 8, 8));
        // Re-editing the PNG item stays PNG whatever the setting says now.
        assert!(history_saves_png(&history, &cfg, Some(w.id), 8, 8));
    }
}
