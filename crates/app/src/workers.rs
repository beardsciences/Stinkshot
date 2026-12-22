//! Background work for the shell. Everything slow (encoding, disk, OCR, recording
//! start/stop, export, scrolling capture, history maintenance, update check) runs here and
//! reports back through `WorkerMsg`; every send wakes the UI thread.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use stinkshot_core::annotate::{self, Doc};
use stinkshot_core::config::{Config, LoadProblem};
use stinkshot_core::naming::{self, NameParts};
use stinkshot_core::{PxRect, Rgba};
use stinkshot_history::{History, ItemId, ItemKind, NewItem};
use stinkshot_platform::capture::{self, Frozen};
use stinkshot_platform::ocr::OcrEngine;
use stinkshot_platform::windows_enum::WinInfo;
use stinkshot_platform::{clipboard, input, system};
use stinkshot_record::{GifOptions, MediaInfo, RecordOptions, Recorder, RecordingResult};
use stinkshot_stitch::drive::{self, DriveControl, DriveParams};
use stinkshot_stitch::{StitchOptions, Stitcher};

use crate::capture_ops;
use crate::edit_save::{self, EditResult, NotIndexed, Target, encode_save};
use crate::errors::{self, report};
use crate::filedialog;
use crate::l10n::tr;
use crate::state::{CaptureOutput, Command, FinishAction, SourceInfo};
use crate::update::{self, Release};

pub type Ocr = Option<Arc<dyn OcrEngine>>;

/// Results posted to the UI thread.
pub enum WorkerMsg {
    /// A command produced by a worker (toasts, follow-up actions).
    Cmd(Command),
    CaptureSaved(Box<CaptureSaved>),
    HistoryChanged,
    /// `delete_items` is done with these, whether they are gone or were kept.
    ItemsDeleted(Vec<ItemId>),
    /// Window capture finished; the overlay can open in Annotate mode.
    WindowCaptured {
        frozen: Frozen,
        windows: Vec<WinInfo>,
        result: Result<(Rgba, SourceInfo), String>,
    },
    /// The window-capture worker crashed before it could report.
    WindowCaptureFailed(String),
    /// Capture Selected Text: the padded on-screen rect of the selection, None when the
    /// focused app shows no selected text.
    SelectedText(Result<Option<PxRect>, String>),
    /// Image + doc loaded for the editor (re-edit); opens an Editor Window.
    OpenAnnotate {
        base: Rgba,
        doc: Doc,
        mode: &'static str,
        editing: Option<ItemId>,
        source: SourceInfo,
        /// File name for the window title.
        name: Option<String>,
        /// The edited item's file, to check it is still that item when this arrives.
        path: PathBuf,
    },
    /// A picture file was read: open it in an Editor Window, or add it to the one with the
    /// title `editor`.
    PictureLoaded {
        image: Rgba,
        file: PathBuf,
        editor: Option<String>,
    },
    /// The clipboard as a picture, for a pin of its own (no history item).
    ClipboardPin {
        image: Rgba,
        title: String,
    },
    PinReady {
        image: Rgba,
        title: String,
        item: ItemId,
        /// The item's file, to check it is still that item when this arrives.
        path: PathBuf,
    },
    /// A history picture loaded for Add to Canvas.
    CanvasPicture(Rgba),
    ScrollProgress {
        frames: usize,
        width: u32,
        height: u32,
    },
    ScrollDone {
        result: Result<Rgba, String>,
        cancelled: bool,
        partial: bool,
        /// The partial result ended on a capture error, not on a page that stopped matching.
        capture_error: bool,
        source: SourceInfo,
    },
    RecorderStarted(Result<Recorder, String>),
    RecordStopped(Result<(RecordingResult, MediaInfo), StopFailed>),
    ExportProgress(f32),
    Exported(Box<Exported>),
    UpdateChecked(Result<Option<Release>, String>),
    /// Update Now download progress, 0..=100.
    UpdateProgress(u8),
    /// Update Now download finished: the verified installer, or why it failed.
    UpdateDownloaded(Result<std::path::PathBuf, String>),
    /// The update installer ended while this copy was still running (exit code if known).
    InstallerExited(Option<i32>),
    /// `read_config`.
    ConfigRead(Box<Config>, Option<LoadProblem>),
    /// `open_history_folder`: `folder` is the setting it was opened for.
    HistoryFolderOpened {
        folder: String,
        result: Result<Arc<History>, String>,
    },
    /// The answer to `ask_quit`.
    QuitAnswer(bool),
}

pub struct CaptureSaved {
    pub item: Option<ItemId>,
    pub path: Option<PathBuf>,
    pub saved_as: Option<PathBuf>,
    /// Handed to a printer.
    pub printed: bool,
    pub width: u32,
    pub height: u32,
    pub thumb: Rgba,
    pub copied_image: bool,
    pub copied_text: Option<String>,
    pub mode: &'static str,
    pub source: SourceInfo,
    pub action: FinishAction,
    pub rect: PxRect,
    /// Kept only for `FinishAction::Pin`.
    pub pin_image: Option<Rgba>,
    /// The capture replaced the history item it was opened from.
    pub updated: bool,
    /// The history item that was being re-edited.
    pub editing: Option<ItemId>,
}

/// A recording that could not be finished, and what there is of it.
pub struct StopFailed {
    pub error: String,
    pub file: Option<PathBuf>,
}

pub struct Exported {
    pub items: Vec<(ItemId, PathBuf, ItemKind)>,
    /// Written to the History folder, but the index did not take them.
    pub unlisted: Vec<PathBuf>,
    pub thumb: Option<Rgba>,
    pub duration: Duration,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// Set when something failed (partial results may still be in `items`).
    pub error: Option<String>,
}

/// Everything a worker needs, cloned per job.
#[derive(Clone)]
pub struct Env {
    pub tx: Sender<WorkerMsg>,
    pub history: Arc<History>,
    pub ocr: Ocr,
    pub cfg: Config,
    pub bg: Sender<BgKick>,
}

impl Env {
    pub fn send(&self, msg: WorkerMsg) {
        let _ = self.tx.send(msg);
        crate::wake::wake();
    }
    pub fn notify(&self, title: &str, body: impl Into<String>, error: bool) {
        self.send(WorkerMsg::Cmd(Command::Notify {
            title: title.to_string(),
            body: body.into(),
            error,
        }));
    }
    /// About a problem with `file`: the toast has Show in Folder.
    fn notify_file(&self, title: &str, body: impl Into<String>, file: &Path) {
        self.send(WorkerMsg::Cmd(Command::NotifyFile {
            title: title.to_string(),
            body: body.into(),
            file: file.to_path_buf(),
        }));
    }
    pub fn kick_ocr(&self) {
        let _ = self.bg.send(BgKick::Ocr);
    }
}

/// False when the thread could not be started (`f` is dropped unrun).
fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name(name.to_string()).spawn(f) {
        Ok(_) => true,
        Err(e) => {
            log::error!("cannot spawn worker {name}: {e}");
            false
        }
    }
}

static JOBS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Number of worker jobs (and tracked background threads) still running. The shell waits
/// for this to reach zero on quit so recordings, exports and saves are not cut off.
pub fn jobs_in_flight() -> usize {
    JOBS_IN_FLIGHT.load(Ordering::SeqCst)
}

/// Counts one unit of in-flight work until dropped.
pub struct InFlight(());

impl InFlight {
    pub fn begin() -> InFlight {
        JOBS_IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        InFlight(())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        JOBS_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Run `f` on a worker, turning panics into an error toast instead of a dead feature. False
/// when no thread could be started (the user was told).
fn job(env: &Env, name: &'static str, f: impl FnOnce(&Env) + Send + 'static) -> bool {
    job_inner(env, name, f, None)
}

/// Like `job`, but when `f` panics `recover` supplies the terminal message the shell is
/// waiting for, so the state the job owned (scroll HUD, pending capture, recorder
/// Starting/Stopping) is released instead of staying stuck.
fn job_recovering(
    env: &Env,
    name: &'static str,
    f: impl FnOnce(&Env) + Send + 'static,
    recover: impl FnOnce() -> WorkerMsg + Send + 'static,
) {
    job_inner(env, name, f, Some(Box::new(recover)));
}

fn job_inner(
    env: &Env,
    name: &'static str,
    f: impl FnOnce(&Env) + Send + 'static,
    recover: Option<Box<dyn FnOnce() -> WorkerMsg + Send>>,
) -> bool {
    let env = env.clone();
    let in_flight = InFlight::begin();
    // Shared with this thread so a job that never starts still releases what it owned.
    let recover = Arc::new(Mutex::new(recover));
    let failed = {
        let env = env.clone();
        let recover = recover.clone();
        move || {
            let recover = recover.lock().ok().and_then(|mut r| r.take());
            if let Some(recover) = recover {
                env.send(recover());
            }
            env.notify(
                tr!("shell.internal.title"),
                tr!("shell.internal.body", hint = errors::log_hint()),
                true,
            );
        }
    };
    let on_panic = failed.clone();
    let started = spawn(name, move || {
        let _in_flight = in_flight;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&env))).is_err() {
            log::error!("worker {name} panicked");
            on_panic();
        }
    });
    if !started {
        // Out of threads or memory: without the terminal message the shell would wait for
        // this job until restart (pending window capture, scroll HUD, recorder state).
        failed();
    }
    started
}

/// Clipboard failures in words a user can act on. A busy clipboard (another app holding it
/// open, common with clipboard managers and remote desktop) is the usual cause.
pub fn clipboard_error(e: &anyhow::Error) -> String {
    log::warn!("clipboard: {e:#}");
    if errors::classify(e) == errors::Cause::ClipboardBusy {
        tr!("shell.clipboard.busy_saved").to_string()
    } else {
        tr!("shell.clipboard.refused_saved").to_string()
    }
}

/// Like `clipboard_error` for copies that can simply be retried (text, history items); other
/// failures keep their own message.
pub fn clipboard_text_error(e: &anyhow::Error) -> String {
    report("copy", e, tr!("shell.clipboard.refused"))
}

/// Marker error for "no OCR engine" inside item jobs (mapped to `shell.ocr.none.body`).
const NO_OCR_MARK: &str = "no OCR language is installed";

/// Context added to the clipboard step of item copies, so a failure there is not reported as
/// an unreadable file.
const CLIPBOARD_MARK: &str = "put it on the clipboard";

/// Copy failures of history items: the clipboard step failed (busy or refused), or the file is
/// gone / unreadable.
fn item_copy_error(e: &anyhow::Error) -> String {
    let on_clipboard = e.chain().any(|c| c.to_string() == CLIPBOARD_MARK);
    if on_clipboard || errors::classify(e) == errors::Cause::ClipboardBusy {
        clipboard_text_error(e)
    } else {
        report("copy item", e, tr!("shell.item.unreadable"))
    }
}

static LAST_SAVE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

// ------------------------------------------------------------------------------ capture

pub fn finish_capture(env: &Env, out: CaptureOutput) {
    job(env, "capture-save", move |env| {
        let CaptureOutput {
            base,
            doc,
            flattened,
            unframed,
            rect,
            action,
            source,
            mode,
            editing,
            changed,
        } = out;
        let (width, height) = (flattened.width, flattened.height);

        let target = edit_save::history_target(&env.history, action, editing, changed);
        let over = match target {
            Target::Update(id) => Some(id),
            Target::New | Target::Keep(_) => None,
        };
        // The clipboard copy runs beside the history write instead of after it, and when
        // both want a PNG they share one encode (the clipboard's PNG and the history file
        // used to be encoded separately).
        let copy_now = edit_save::copies_image(action, env.cfg.general.copy_to_clipboard);
        let png = (copy_now
            && !matches!(target, Target::Keep(_))
            && edit_save::history_saves_png(&env.history, &env.cfg, over, width, height))
        .then(|| flattened.to_png())
        .and_then(|r| r.inspect_err(|e| log::warn!("PNG encode: {e:#}")).ok());
        let (written, early_copy) = std::thread::scope(|s| {
            let copy = copy_now.then(|| {
                s.spawn(|| match png.as_deref() {
                    Some(p) => clipboard::set_image_with_png(&flattened, p),
                    None => clipboard::set_image(&flattened),
                })
            });
            let written = (!matches!(target, Target::Keep(_))).then(|| {
                edit_save::write_to_history_with(
                    &env.history,
                    &env.cfg,
                    &EditResult {
                        base: &base,
                        doc: &doc,
                        flat: &flattened,
                        unframed: unframed.as_ref(),
                        source: &source,
                        mode,
                    },
                    over,
                    png.as_deref(),
                )
            });
            let copied = copy.map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("clipboard copy panicked")))
            });
            (written, copied)
        });
        drop(png);
        let mut updated = false;
        // Set when the History folder could not be written: the pixels then go to the
        // default folder as a plain file, or failing that to the clipboard, and the user is
        // told which (below, once the outcome is known).
        let mut history_error = None;
        let (item, mut path) = match (written, target) {
            (Some(Ok(w)), _) => {
                updated = w.updated;
                crate::recompress::enqueue(&w.path, Some((env.history.clone(), w.id)));
                if w.flattened_only {
                    env.notify(
                        tr!("shell.save.flattened"),
                        tr!("shell.save.flattened.body"),
                        true,
                    );
                }
                (Some(w.id), Some(w.path))
            }
            (Some(Err(e)), _) => {
                // The file itself may be there all the same.
                let saved = e.downcast_ref::<NotIndexed>().map(|n| n.path.clone());
                history_error = Some(e);
                (None, saved)
            }
            (None, Target::Keep(id)) => match env.history.get(id) {
                Ok(Some(m)) => (Some(id), Some(m.path)),
                _ => (None, None),
            },
            (None, _) => (None, None),
        };
        drop(base);
        if history_error.is_some() && path.is_none() {
            match save_to_default_folder(&flattened, &env.cfg, &source, env.history.folder()) {
                Some(Ok(p)) => path = Some(p),
                Some(Err(e)) => log::warn!("saving capture to the default folder: {e:#}"),
                None => {}
            }
        }
        // CopyText is about the text; everything else must not lose the picture.
        let rescue_copy =
            history_error.is_some() && path.is_none() && action != FinishAction::CopyText;

        let mut copied_image = false;
        let mut copy_error = None;
        match early_copy {
            Some(Ok(())) => copied_image = true,
            Some(Err(e)) => copy_error = Some(e),
            None => {}
        }
        if rescue_copy && !copied_image {
            match clipboard::set_image(&flattened) {
                Ok(()) => copied_image = true,
                Err(e) => copy_error = Some(e),
            }
        }
        if let Some(e) = copy_error
            && !copied_image
        {
            log::error!("clipboard copy failed: {e:#}");
            if !rescue_copy {
                env.notify(tr!("shell.clipboard.failed"), clipboard_error(&e), true);
            }
        }
        if let Some(e) = &history_error {
            let kept = history_failure_outcome(path.as_deref(), copied_image);
            let body = errors::report_with(
                "saving capture to history",
                e,
                tr!("shell.save.history_failed.body"),
                &kept,
            );
            env.notify(tr!("shell.save.history_failed"), body, true);
        }

        let mut saved_as = None;
        if action == FinishAction::SaveAs {
            let stem = path
                .as_ref()
                .and_then(|p| p.file_stem())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Stinkshot".to_string());
            let start_dir = LAST_SAVE_DIR
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| env.history.folder().to_path_buf());
            let fmt = env
                .cfg
                .capture
                .format
                .for_size(flattened.width, flattened.height);
            match filedialog::save_image(&stem, fmt, Some(&start_dir)) {
                Ok(Some(target)) => match encode_save(&flattened, &target, &env.cfg) {
                    Ok(()) => {
                        crate::recompress::enqueue(&target, None);
                        if let (Some(parent), Ok(mut g)) = (target.parent(), LAST_SAVE_DIR.lock()) {
                            *g = Some(parent.to_path_buf());
                        }
                        saved_as = Some(target);
                    }
                    Err(e) => env.notify(
                        tr!("shell.save_as.failed"),
                        report("save as", &e, tr!("shell.save_as.failed.body")),
                        true,
                    ),
                },
                Ok(None) => {}
                Err(e) => env.notify(
                    tr!("shell.save_as.open_failed"),
                    report("save dialog", &e, tr!("shell.save_as.open_failed.body")),
                    true,
                ),
            }
        }

        let printed = action == FinishAction::Print && {
            let name = path.as_ref().and_then(|p| p.file_stem());
            print_now(env, &flattened, name)
        };

        let mut copied_text = None;
        if action == FinishAction::CopyText {
            match &env.ocr {
                None => {
                    let (title, body) = errors::ocr_missing();
                    env.notify(title, body, true)
                }
                Some(engine) => match engine.recognize(&flattened) {
                    Ok(r) => {
                        let text = r.text.trim().to_string();
                        if text.is_empty() {
                            env.notify(tr!("shell.ocr.no_text"), tr!("shell.ocr.nothing"), false);
                        } else {
                            match clipboard::set_text(&text) {
                                Ok(()) => copied_text = Some(text),
                                Err(e) => env.notify(
                                    tr!("shell.ocr.copy_failed"),
                                    clipboard_text_error(&e),
                                    true,
                                ),
                            }
                        }
                    }
                    Err(e) => env.notify(
                        tr!("shell.ocr.failed"),
                        report("ocr on finish", &e, tr!("shell.ocr.failed.capture")),
                        true,
                    ),
                },
            }
        }

        if env.cfg.general.play_sound {
            system::play_capture_sound();
        }

        let thumb = flattened.card_thumbnail(360, 220);
        let pin_image = (action == FinishAction::Pin).then_some(flattened);
        env.send(WorkerMsg::CaptureSaved(Box::new(CaptureSaved {
            item,
            path,
            saved_as,
            printed,
            width,
            height,
            thumb,
            copied_image,
            copied_text,
            mode,
            source,
            action,
            rect,
            pin_image,
            updated,
            editing,
        })));
        if item.is_some() {
            env.send(WorkerMsg::HistoryChanged);
            if env.cfg.history.ocr_index {
                env.kick_ocr();
            }
        }
    });
}

/// Where a capture goes when the History folder cannot be written: the default folder, as a
/// plain file (History picks it up when that folder is in use again). None when the default
/// folder is the one that just failed.
fn save_to_default_folder(
    flat: &Rgba,
    cfg: &Config,
    source: &SourceInfo,
    failed: &Path,
) -> Option<anyhow::Result<PathBuf>> {
    let dir = Config::default().history_folder();
    let same = |a: &Path, b: &Path| {
        let lower = |p: &Path| {
            p.to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_lowercase()
        };
        lower(a) == lower(b)
    };
    if same(&dir, failed) {
        return None;
    }
    Some(save_plain(flat, cfg, source, &dir))
}

/// Write `flat` into `dir` under the configured file name pattern, without indexing it.
fn save_plain(
    flat: &Rgba,
    cfg: &Config,
    source: &SourceInfo,
    dir: &Path,
) -> anyhow::Result<PathBuf> {
    let fmt = cfg.capture.format.for_size(flat.width, flat.height);
    let parts = NameParts {
        now: chrono::Local::now(),
        app: &source.app,
        title: &source.window_title,
        width: flat.width,
        height: flat.height,
    };
    let path = naming::unique_path(dir, &cfg.capture.filename_pattern, &parts, fmt.extension());
    encode_save(flat, &path, cfg)?;
    Ok(path)
}

/// Written once `keep_edits` has saved something: the next start says so (`take_kept_edits`).
const KEPT_EDITS_FILE: &str = "edits.kept";

/// Save the unsaved work of an editor that closes without asking as a new capture. Nobody may
/// be left to read a toast, so the next start tells the user.
pub fn keep_edits(env: &Env, work: crate::overlay::Unsaved) {
    job(env, "keep-edits", move |env| {
        let Some(flat) = work.flatten() else { return };
        let r = EditResult {
            base: &work.base,
            doc: &work.doc,
            flat: &flat,
            unframed: None,
            source: &work.source,
            mode: work.mode,
        };
        if let Err(e) = edit_save::write_to_history_with(&env.history, &env.cfg, &r, None, None) {
            log::error!("unsaved edits not in History: {e:#}");
            if e.downcast_ref::<NotIndexed>().is_none()
                && let Some(Err(e)) =
                    save_to_default_folder(&flat, &env.cfg, &work.source, env.history.folder())
            {
                log::error!("unsaved edits are lost: {e:#}");
                return;
            }
        }
        let dir = temp_dir(&env.history);
        let noted = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join(KEPT_EDITS_FILE), b""));
        if let Err(e) = noted {
            log::debug!("note the kept edits: {e}");
        }
    });
}

/// Whether the previous run saved edits with `keep_edits`; asks once.
pub fn take_kept_edits(history: &History) -> bool {
    std::fs::remove_file(temp_dir(history).join(KEPT_EDITS_FILE)).is_ok()
}

/// The sentence that says what became of a capture History could not take: saved to
/// `elsewhere`, copied, or not kept.
fn history_failure_outcome(elsewhere: Option<&Path>, copied: bool) -> String {
    match elsewhere.and_then(|p| p.parent()) {
        Some(dir) => tr!(
            "shell.save.history_failed.elsewhere",
            dir = dir.display().to_string()
        ),
        None if copied => tr!("shell.save.history_failed.clipboard").to_string(),
        None => tr!("shell.save.history_failed.lost").to_string(),
    }
}

pub fn capture_window(env: &Env, frozen: Frozen, windows: Vec<WinInfo>, win: WinInfo) {
    job_recovering(
        env,
        "window-capture",
        move |env| {
            let source = capture_ops::source_of(&win);
            let result =
                capture_ops::capture_window_image(&env.cfg, &win, env.cfg.capture.include_cursor)
                    .map(|img| (img, source))
                    .map_err(|e| format!("{e:#}"));
            env.send(WorkerMsg::WindowCaptured {
                frozen,
                windows,
                result,
            });
        },
        || WorkerMsg::WindowCaptureFailed("The capture task crashed.".into()),
    );
}

/// Pixels of padding around a text selection, at 100 % scale.
const SELECTION_PAD: f32 = 6.0;

/// Finds where the focused app's text selection is (UI Automation can be slow, so not on the
/// UI thread). `fallback` is searched when the focused element holds no text.
pub fn find_selected_text(env: &Env, fallback: Option<stinkshot_platform::Hwnd>, paragraph: bool) {
    job_recovering(
        env,
        "selected-text",
        move |env| {
            use stinkshot_platform::{monitors, text_selection};
            let result = text_selection::selected_text(fallback, paragraph)
                .map(|sel| {
                    let sel = sel?;
                    let first = *sel.rects.first()?;
                    let pad = (SELECTION_PAD * capture_ops::scale_at(first)).round() as i32;
                    let mons: Vec<PxRect> = monitors::list().into_iter().map(|m| m.rect).collect();
                    text_selection::capture_rect(&sel.rects, sel.element, pad, &mons)
                })
                .map_err(|e| format!("{e:#}"));
            env.send(WorkerMsg::SelectedText(result));
        },
        || WorkerMsg::SelectedText(Err("The selected-text task crashed.".into())),
    );
}

pub fn ocr_image(env: &Env, img: Rgba) {
    job(env, "ocr-region", move |env| {
        let Some(engine) = &env.ocr else {
            let (title, body) = errors::ocr_missing();
            env.notify(title, body, true);
            return;
        };
        match engine.recognize(&img) {
            Ok(r) => {
                let text = r.text.trim().to_string();
                if text.is_empty() {
                    env.notify(tr!("shell.ocr.no_text"), tr!("shell.ocr.nothing"), false);
                    return;
                }
                match clipboard::set_text(&text) {
                    Ok(()) => env.notify(tr!("shell.saved.text"), preview(&text, 140), false),
                    Err(e) => {
                        env.notify(tr!("shell.ocr.copy_failed"), clipboard_text_error(&e), true)
                    }
                }
            }
            Err(e) => env.notify(
                tr!("shell.ocr.failed"),
                report("ocr region", &e, tr!("shell.ocr.failed.selection")),
                true,
            ),
        }
    });
}

/// First `max` characters, whitespace collapsed, with an ellipsis if cut.
pub fn preview(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{}...", cut.trim_end())
    }
}

// ------------------------------------------------------------------------- scrolling

pub const SCROLL_RUN: u8 = 0;
pub const SCROLL_STOP: u8 = 1;
pub const SCROLL_CANCEL: u8 = 2;

/// Where a scrolling capture sends its wheel notches.
#[derive(Clone, Copy, Debug)]
pub enum Wheel {
    /// System input at the region's center (`input::scroll_at`): the real path.
    Input,
    /// `WM_MOUSEWHEEL` posted to this window only (soak test window, no system input).
    #[cfg(feature = "soak")]
    Post(stinkshot_platform::Hwnd),
}

impl Wheel {
    fn send(self, center: stinkshot_core::PxPoint, notches: i32) {
        match self {
            Wheel::Input => input::scroll_at(center, notches),
            #[cfg(feature = "soak")]
            Wheel::Post(hwnd) => crate::shell::soak::post_wheel(hwnd, center, notches),
        }
    }
}

pub fn scroll_capture(
    env: &Env,
    rect: PxRect,
    source: SourceInfo,
    control: Arc<AtomicU8>,
    wheel: Wheel,
) {
    job_recovering(
        env,
        "scroll-capture",
        move |env| {
            let cfg = &env.cfg.capture;
            let mut stitcher = Stitcher::new(StitchOptions {
                max_height: cfg.scroll_max_height.max(500),
                ..StitchOptions::default()
            });
            let delay = Duration::from_millis(cfg.scroll_delay_ms.clamp(30, 2000) as u64);
            let center = capture_ops::center(rect);
            let scale = capture_ops::scale_at(rect);
            let mut source = source;
            source.scale = Some(scale);

            // Let the selection overlay and HUD finish disappearing before the first frame.
            std::thread::sleep(Duration::from_millis(250));
            let outcome = drive::drive(
                &mut stitcher,
                &DriveParams {
                    from_top: cfg.scroll_from_top,
                    ..DriveParams::new(rect.h as f32 / scale, delay)
                },
                || capture::capture_rect(rect, false).map_err(|e| format!("{e:#}")),
                |notches| wheel.send(center, notches),
                || match control.load(Ordering::Relaxed) {
                    SCROLL_CANCEL => DriveControl::Cancel,
                    SCROLL_STOP => DriveControl::Stop,
                    _ => DriveControl::Run,
                },
                |stitcher, frame| {
                    env.send(WorkerMsg::ScrollProgress {
                        frames: stitcher.frames(),
                        width: frame.width,
                        height: stitcher.height(),
                    })
                },
            );
            // What a report of a short or broken capture needs.
            log::info!(
                "scrolling capture: {}x{} px, {} frames in {} steps, {} back, {} timed out{}",
                rect.w,
                stitcher.height(),
                stitcher.frames(),
                outcome.steps,
                outcome.stepped_back,
                outcome.settle_timeouts,
                match (&outcome.error, outcome.failed, outcome.cancelled) {
                    (_, _, true) => ", cancelled".to_owned(),
                    (Some(e), ..) => format!(", capture failed: {e}"),
                    (None, true, _) => ", stopped where the page no longer matched".to_owned(),
                    _ => String::new(),
                }
            );
            if outcome.cancelled {
                env.send(WorkerMsg::ScrollDone {
                    result: Err("cancelled".into()),
                    cancelled: true,
                    partial: false,
                    capture_error: false,
                    source,
                });
                return;
            }
            let (failed, error) = (outcome.failed, outcome.error);
            let frames = stitcher.frames();
            // Stop Here before the first frame (during Start From Top's rewind, or right
            // away): keep what is on screen now rather than report nothing captured.
            if frames == 0
                && error.is_none()
                && control.load(Ordering::Relaxed) == SCROLL_STOP
                && let Ok(img) = capture::capture_rect(rect, false)
            {
                env.send(WorkerMsg::ScrollDone {
                    result: Ok(img),
                    cancelled: false,
                    partial: false,
                    capture_error: false,
                    source,
                });
                return;
            }
            if frames == 0 {
                env.send(WorkerMsg::ScrollDone {
                    result: Err(error.unwrap_or_else(|| "no frames were captured".into())),
                    cancelled: false,
                    partial: false,
                    capture_error: false,
                    source,
                });
                return;
            }
            let img = stitcher.finish();
            env.send(WorkerMsg::ScrollDone {
                result: Ok(img),
                cancelled: false,
                partial: failed || error.is_some(),
                capture_error: !failed && error.is_some(),
                source,
            });
        },
        || WorkerMsg::ScrollDone {
            result: Err("The scroll capture task crashed.".into()),
            cancelled: false,
            partial: false,
            capture_error: false,
            source: SourceInfo::default(),
        },
    );
}

// -------------------------------------------------------------------------- recording

pub fn temp_recording_path(history: &History) -> anyhow::Result<PathBuf> {
    let dir = history.folder().join(".stinkshot").join("tmp");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir.join(format!(
        "Recording_{}.mp4",
        chrono::Local::now().format("%Y%m%d_%H%M%S_%3f")
    )))
}

pub fn start_recorder(env: &Env, opts: RecordOptions) {
    job_recovering(
        env,
        "recorder-start",
        move |env| {
            let r = Recorder::start(opts).map_err(|e| format!("{e:#}"));
            env.send(WorkerMsg::RecorderStarted(r));
        },
        || WorkerMsg::RecorderStarted(Err("The recorder task crashed.".into())),
    );
}

/// Open the recorder without starting it (`Recorder::prepare`), during the countdown.
/// Answers with `WorkerMsg::RecorderStarted` like `start_recorder`.
pub fn prepare_recorder(env: &Env, opts: RecordOptions) {
    job_recovering(
        env,
        "recorder-prepare",
        move |env| {
            let r = Recorder::prepare(opts).map_err(|e| format!("{e:#}"));
            env.send(WorkerMsg::RecorderStarted(r));
        },
        || WorkerMsg::RecorderStarted(Err("The recorder task crashed.".into())),
    );
}

pub fn stop_recorder(env: &Env, rec: Recorder) {
    job_recovering(
        env,
        "recorder-stop",
        move |env| {
            let r = rec
                .stop()
                .and_then(|res| Ok((stinkshot_record::probe(&res.path)?, res)))
                .map(|(info, res)| (res, info))
                .map_err(|e| StopFailed {
                    error: format!("{e:#}"),
                    file: unfinished_recording(&env.history),
                });
            env.send(WorkerMsg::RecordStopped(r));
        },
        || {
            WorkerMsg::RecordStopped(Err(StopFailed {
                error: "The recorder task crashed.".into(),
                file: None,
            }))
        },
    );
}

/// The file a recording that could not be finished leaves behind. Marked like one that
/// `recover_recordings` found, so the next start does not report it again.
fn unfinished_recording(history: &History) -> Option<PathBuf> {
    let file = leftover_recordings(history)
        .into_iter()
        .find(|f| !marker(f, UNREADABLE_EXT).exists() && stinkshot_record::probe(f).is_err())?;
    if let Err(e) = std::fs::write(marker(&file, UNREADABLE_EXT), b"") {
        log::warn!("mark the unfinished recording: {e}");
    }
    Some(file)
}

pub fn cancel_recorder(env: &Env, rec: Recorder) {
    job(env, "recorder-cancel", move |_| rec.cancel());
}

fn media_parts(info: &MediaInfo) -> (u32, u32) {
    (info.width, info.height)
}

/// Export the `keep` parts of the recording at `source` (none = everything) as MP4 and/or GIF
/// into the history folder, index the results and delete the temporary source.
pub fn export_recording(
    env: &Env,
    source: PathBuf,
    keep: Vec<Range<Duration>>,
    as_gif: bool,
    as_mp4: bool,
) {
    job(env, "recording-export", move |env| {
        let result = export_inner(env, &source, &keep, as_gif, as_mp4);
        let exported = match result {
            Ok(x) => x,
            Err(e) => {
                log::error!("export failed: {e:#}");
                Exported {
                    items: Vec::new(),
                    unlisted: Vec::new(),
                    thumb: None,
                    duration: Duration::ZERO,
                    width: 0,
                    height: 0,
                    bytes: 0,
                    error: Some(format!("{e:#}")),
                }
            }
        };
        env.send(WorkerMsg::Exported(Box::new(exported)));
        env.send(WorkerMsg::HistoryChanged);
    });
}

fn export_inner(
    env: &Env,
    source: &Path,
    keep: &[Range<Duration>],
    as_gif: bool,
    as_mp4: bool,
) -> anyhow::Result<Exported> {
    let info = stinkshot_record::probe(source).context("read the recording")?;
    // The whole of it, or as good as: saved as it is.
    let full = match keep {
        [] => true,
        [one] => {
            one.start <= Duration::from_millis(40)
                && one.end + Duration::from_millis(80) >= info.duration
        }
        _ => false,
    };
    let duration = if full {
        info.duration
    } else {
        keep.iter().map(|k| k.end.saturating_sub(k.start)).sum()
    };
    let (w, h) = media_parts(&info);
    // From the middle of the longest part.
    let mid = keep
        .iter()
        .max_by_key(|k| k.end.saturating_sub(k.start))
        .map_or(info.duration / 2, |k| (k.start + k.end) / 2);
    let thumb = stinkshot_record::frame_at(source, mid, 220).ok();
    let steps = (as_gif as u32 + as_mp4 as u32).max(1) as f32;
    let progress_for = |index: u32| {
        let tx = env.tx.clone();
        move |p: f32| {
            let _ = tx.send(WorkerMsg::ExportProgress(
                ((index as f32 + p.clamp(0.0, 1.0)) / steps).clamp(0.0, 1.0),
            ));
            crate::wake::wake();
        }
    };
    let name_for = |ext: &str| {
        let parts = NameParts {
            now: chrono::Local::now(),
            app: "",
            title: "",
            width: w,
            height: h,
        };
        naming::unique_path(
            env.history.folder(),
            &env.cfg.capture.filename_pattern,
            &parts,
            ext,
        )
    };

    let mut items = Vec::new();
    let mut error: Option<String> = None;
    let mut step = 0u32;
    let mut source_consumed = false;

    if as_gif {
        let dest = name_for("gif");
        let rec = &env.cfg.recording;
        let opts = GifOptions {
            fps: rec.gif_fps.clamp(1, 50),
            max_width: rec.gif_max_width,
            keep: keep.to_vec(),
            quality: 90,
            loop_forever: true,
        };
        let p = progress_for(step);
        match stinkshot_record::to_gif(source, &dest, &opts, &p) {
            Ok(()) => items.push((dest, ItemKind::Gif)),
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                error = Some(format!("GIF export failed: {e:#}"));
            }
        }
        step += 1;
    }
    if as_mp4 {
        let dest = name_for("mp4");
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let outcome = if full {
            let moved = move_recording(source, &dest);
            if moved.is_ok() {
                source_consumed = true;
            }
            moved.context("move recording into history")
        } else {
            let p = progress_for(step);
            stinkshot_record::trim(source, &dest, keep, &p).context("trim recording")
        };
        match outcome {
            Ok(()) => items.push((dest, ItemKind::Video)),
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                error = Some(format!("MP4 export failed: {e:#}"));
            }
        }
    }

    // Keep the raw recording if nothing could be written.
    if !items.is_empty() && !source_consumed {
        remove_recording(source);
    }

    let mut indexed = Vec::new();
    let mut unlisted = Vec::new();
    let mut bytes = 0u64;
    for (path, kind) in items {
        bytes += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let added = env.history.add(NewItem {
            path: path.clone(),
            kind: Some(kind),
            width: w,
            height: h,
            app: String::new(),
            window_title: String::new(),
            mode: "recording".into(),
        });
        let id = match added {
            Ok(id) => id,
            Err(e) => {
                log::error!("recording saved but not in the index: {e:#}");
                unlisted.push(path);
                continue;
            }
        };
        if let Some(t) = &thumb
            && let Err(e) = env.history.store_thumbnail(id, &t.card_thumbnail(320, 200))
        {
            log::debug!("store thumbnail: {e:#}");
        }
        indexed.push((id, path, kind));
    }
    if indexed.is_empty() && unlisted.is_empty() && error.is_none() {
        return Err(anyhow!("nothing was exported"));
    }
    Ok(Exported {
        items: indexed,
        unlisted,
        thumb,
        duration,
        width: w,
        height: h,
        bytes,
        error,
    })
}

/// Move a raw recording to `dest`. The Trim window's player can have it open for a moment
/// after it closes. That is waited out: a copy writes the whole file a second time.
fn move_recording(source: &Path, dest: &Path) -> std::io::Result<()> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let give_up = Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::rename(source, dest) {
            Ok(()) => return Ok(()),
            Err(e)
                if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
                    && Instant::now() < give_up =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
    // Another volume, or still open. What is left of the original goes later.
    std::fs::copy(source, dest)?;
    remove_recording(source);
    Ok(())
}

/// Save a finished raw recording into history untrimmed, as MP4.
pub fn keep_raw_recording(env: &Env, source: &Path) -> anyhow::Result<()> {
    let x = export_inner(env, source, &[], false, true)?;
    match x.error {
        Some(e) if x.items.is_empty() && x.unlisted.is_empty() => Err(anyhow!(e)),
        _ => Ok(()),
    }
}

/// `keep_raw_recording` on a worker, for an exit that leaves nobody to pick a format or trim.
/// Cut off here, the next start still finds the file (`recover_recordings`).
pub fn keep_recording(env: &Env, source: PathBuf) {
    job(env, "recording-keep", move |env| {
        if let Err(e) = keep_raw_recording(env, &source) {
            log::warn!("keeping the recording failed: {e:#}");
        }
    });
}

/// Stop a running recording for such an exit and keep it.
pub fn stop_and_keep(env: &Env, rec: Recorder) {
    job(env, "recording-stop-keep", move |env| {
        let kept = rec.stop().and_then(|r| keep_raw_recording(env, &r.path));
        if let Err(e) = kept {
            log::warn!("keeping the recording failed: {e:#}");
        }
    });
}

/// Extension of the marker written beside (and, failing all else, given to) a raw recording
/// that is finished with but could not be deleted. `leftover_recordings` never recovers one.
const DISCARDED_EXT: &str = "discarded";
/// Extension of the marker beside a raw recording that does not open. The user was told once,
/// and the marker's age says how long the file has been waiting for them.
const UNREADABLE_EXT: &str = "unreadable";

fn marker(path: &Path, ext: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

fn has_ext(p: &Path, ext: &str) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext))
}

fn temp_dir(history: &History) -> PathBuf {
    history.folder().join(".stinkshot").join("tmp")
}

fn removed(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Delete a raw recording that was discarded or has been saved. The Trim window's player
/// can hold the file open for a moment after it closes, and a file left behind
/// would come back as a "recovered" recording at the next launch: so it is marked as
/// discarded first, then the delete is retried for a few seconds on a worker.
pub fn remove_recording(path: &Path) {
    if removed(path) {
        return;
    }
    let marker = marker(path, DISCARDED_EXT);
    if let Err(e) = std::fs::write(&marker, b"") {
        log::warn!("mark {} as discarded: {e}", path.display());
    }
    let path = path.to_path_buf();
    // Counted as in-flight work so a quit waits for the retries.
    let in_flight = InFlight::begin();
    spawn("recording-remove", move || {
        let _in_flight = in_flight;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(250));
            if removed(&path) {
                let _ = std::fs::remove_file(&marker);
                return;
            }
        }
        // Still held: park it under the marker's name. If even that fails the marker stays
        // and the next launch deletes both.
        match std::fs::rename(&path, &marker) {
            Ok(()) => log::info!("raw recording parked as {}", marker.display()),
            Err(e) => log::warn!("raw recording {} not removed: {e}", path.display()),
        }
    });
}

/// Raw recordings a previous run left in the temp folder: it quit, crashed or lost the GPU
/// before they were saved. Not while this run records or exports one of its own.
pub fn leftover_recordings(history: &History) -> Vec<PathBuf> {
    leftover_in(&temp_dir(history))
}

fn leftover_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    // Finish what `remove_recording` could not: the recording a marker names, then the
    // marker (or parked file) itself.
    for marker in files.iter().filter(|p| has_ext(p, DISCARDED_EXT)) {
        if removed(&marker.with_extension("")) {
            let _ = std::fs::remove_file(marker);
        }
    }
    files
        .into_iter()
        .filter(|p| has_ext(p, "mp4") && p.exists() && !marker(p, DISCARDED_EXT).exists())
        .collect()
}

/// Save `files` (from `leftover_recordings`) into history. One that cannot be saved right now
/// (disk full) waits for the next start; one that does not open, because the PC or the app
/// went down before it was finished, stays a week for the user (`clean_temp_recordings`).
pub fn recover_recordings(env: &Env, files: Vec<PathBuf>) {
    if files.is_empty() {
        return;
    }
    job(env, "recording-recover", move |env| {
        let mut saved = 0;
        for f in &files {
            // Another copy of the app sharing this folder may still be writing it.
            if !opens_exclusively(f) {
                log::info!("leftover recording {} is in use, skipped", f.display());
                continue;
            }
            let told = marker(f, UNREADABLE_EXT);
            match keep_raw_recording(env, f) {
                Ok(()) => {
                    saved += 1;
                    let _ = std::fs::remove_file(told);
                }
                Err(e) if stinkshot_record::probe(f).is_ok() => {
                    let body = errors::report_with(
                        "saving a leftover recording",
                        &e,
                        tr!("shell.record.not_saved.body"),
                        tr!("shell.record.not_saved.tail"),
                    );
                    env.notify_file(tr!("shell.record.not_saved"), body, f);
                }
                Err(e) => {
                    log::warn!("leftover recording does not open: {e:#}");
                    if !told.exists() {
                        if let Err(e) = std::fs::write(&told, b"") {
                            log::warn!("mark the unreadable recording: {e}");
                        }
                        env.notify_file(
                            tr!("shell.record.unreadable"),
                            tr!("shell.record.unreadable.body"),
                            f,
                        );
                    }
                }
            }
        }
        if saved > 0 {
            log::info!("recovered {saved} unsaved recording(s)");
            env.notify(
                tr!("shell.record.recovered"),
                tr!("shell.record.recovered.body"),
                false,
            );
            env.send(WorkerMsg::HistoryChanged);
        }
    });
}

/// Other systems have no exclusive open: a file counts as not in use.
#[cfg(not(windows))]
fn opens_exclusively(_path: &Path) -> bool {
    true
}

#[cfg(windows)]
fn opens_exclusively(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_ok()
}

// ------------------------------------------------------------------------ history items

pub fn copy_item_image(env: &Env, id: ItemId) {
    job(env, "copy-image", move |env| {
        let run = || -> anyhow::Result<&'static str> {
            let meta = env
                .history
                .get(id)?
                .ok_or_else(|| anyhow!("item no longer exists"))?;
            match meta.kind {
                ItemKind::Image => {
                    let img = Rgba::load(&meta.path)?;
                    clipboard::set_file_and_image(&meta.path, Some(&img))
                        .context(CLIPBOARD_MARK)?;
                    Ok(tr!("shell.item.image_copied"))
                }
                _ => {
                    clipboard::set_file_and_image(&meta.path, None).context(CLIPBOARD_MARK)?;
                    Ok(tr!("shell.item.file_copied"))
                }
            }
        };
        match run() {
            Ok(title) => env.notify(title, "", false),
            Err(e) => env.notify(tr!("shell.pin.copy_failed"), item_copy_error(&e), true),
        }
    });
}

/// Several history items at once: their files go to the clipboard as a file list. Items
/// deleted in the meantime are left out.
pub fn copy_item_files(env: &Env, ids: Vec<ItemId>) {
    job(env, "copy-files", move |env| {
        let run = || -> anyhow::Result<usize> {
            let mut paths = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(meta) = env.history.get(id)?
                    && meta.path.exists()
                {
                    paths.push(meta.path);
                }
            }
            clipboard::set_files(&paths).context(CLIPBOARD_MARK)?;
            Ok(paths.len())
        };
        match run() {
            Ok(n) => env.notify(&tr!("shell.item.files_copied", n = n), "", false),
            Err(e) => env.notify(tr!("shell.pin.copy_failed"), item_copy_error(&e), true),
        }
    });
}

pub fn copy_item_text(env: &Env, id: ItemId) {
    job(env, "copy-text", move |env| {
        let run = || -> anyhow::Result<Option<String>> {
            let meta = env
                .history
                .get(id)?
                .ok_or_else(|| anyhow!("item no longer exists"))?;
            let text = match &meta.ocr_text {
                Some(t) if !t.trim().is_empty() => t.clone(),
                _ => {
                    if meta.kind != ItemKind::Image {
                        return Ok(None);
                    }
                    let engine = env.ocr.as_ref().ok_or_else(|| anyhow!(NO_OCR_MARK))?;
                    let img = Rgba::load(&meta.path)?;
                    let text = engine.recognize(&img)?.text.trim().to_string();
                    env.history.set_ocr_text(&meta, &text)?;
                    text
                }
            };
            if text.trim().is_empty() {
                return Ok(None);
            }
            clipboard::set_text(text.trim()).context(CLIPBOARD_MARK)?;
            Ok(Some(text))
        };
        match run() {
            Ok(Some(t)) => env.notify(tr!("shell.saved.text"), preview(&t, 140), false),
            Ok(None) => env.notify(tr!("shell.ocr.no_text"), tr!("shell.ocr.item_none"), false),
            Err(e) if format!("{e:#}").contains(NO_OCR_MARK) => {
                let (title, body) = errors::ocr_missing();
                env.notify(title, body, true)
            }
            Err(e) => env.notify(tr!("shell.ocr.copy_failed"), item_copy_error(&e), true),
        }
    });
}

pub fn pin_item(env: &Env, id: ItemId) {
    job(env, "pin-item", move |env| {
        let run = || -> anyhow::Result<(Rgba, String, PathBuf)> {
            let meta = env
                .history
                .get(id)?
                .ok_or_else(|| anyhow!("item no longer exists"))?;
            if meta.kind != ItemKind::Image {
                return Err(anyhow!("only images can be pinned"));
            }
            let title = meta
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok((Rgba::load(&meta.path)?, title, meta.path))
        };
        match run() {
            Ok((image, title, path)) => env.send(WorkerMsg::PinReady {
                image,
                title,
                item: id,
                path,
            }),
            Err(e) => env.notify(
                tr!("shell.item.pin_failed"),
                report("pin item", &e, tr!("shell.item.pin_failed.body")),
                true,
            ),
        }
    });
}

/// Pin what is on the clipboard: a picture, else a picture file, else text on a card.
pub fn pin_clipboard(env: &Env, fonts: Arc<stinkshot_core::fonts::Fonts>, dark: bool) {
    let scale = crate::toast::ui_common::area_under_cursor().scale;
    job(
        env,
        "pin-clipboard",
        move |env| match crate::clip_pin::from_clipboard(&fonts, scale, dark) {
            Some((image, title)) => env.send(WorkerMsg::ClipboardPin { image, title }),
            None => env.notify(
                tr!("shell.pin.clipboard_empty"),
                tr!("shell.pin.clipboard_empty.body"),
                true,
            ),
        },
    );
}

/// Ask for a printer and print `img`; says so when that fails. True when it was printed.
fn print_now(env: &Env, img: &Rgba, name: Option<&std::ffi::OsStr>) -> bool {
    let name = name.map_or("Stinkshot".into(), |n| n.to_string_lossy());
    stinkshot_platform::print::print(img, &name).unwrap_or_else(|e| {
        env.notify(
            tr!("shell.print.failed"),
            report("print", &e, tr!("shell.print.failed.body")),
            true,
        );
        false
    })
}

/// Print a history picture.
pub fn print_item(env: &Env, id: ItemId) {
    job(env, "print-item", move |env| {
        let load = || -> anyhow::Result<(Rgba, PathBuf)> {
            let meta = env
                .history
                .get(id)?
                .ok_or_else(|| anyhow!("item no longer exists"))?;
            Ok((Rgba::load(&meta.path)?, meta.path))
        };
        match load() {
            Ok((img, path)) => {
                if print_now(env, &img, path.file_stem()) {
                    env.notify(tr!("shell.saved.printed"), String::new(), false);
                }
            }
            Err(e) => env.notify(
                tr!("shell.print.failed"),
                report("print item", &e, tr!("shell.item.pin_failed.body")),
                true,
            ),
        }
    });
}

/// Read a picture file for the editor (`WorkerMsg::PictureLoaded`).
pub fn load_picture(env: &Env, file: PathBuf, editor: Option<String>) {
    job(env, "open-picture", move |env| {
        load_picture_now(env, file, editor);
    });
}

fn load_picture_now(env: &Env, file: PathBuf, editor: Option<String>) {
    match stinkshot_platform::picture::load(&file) {
        Ok(image) => env.send(WorkerMsg::PictureLoaded {
            image,
            file,
            editor,
        }),
        Err(e) => {
            log::warn!("open picture: {e:#}");
            let name = file.file_name().unwrap_or(file.as_os_str());
            env.notify(
                tr!("shell.picture.failed"),
                tr!("shell.picture.failed.body", file = name.to_string_lossy()),
                true,
            );
        }
    }
}

/// Ask for a picture file and read it.
pub fn pick_picture(env: &Env) {
    job(
        env,
        "pick-picture",
        move |env| match crate::filedialog::open_picture() {
            Ok(Some(file)) => load_picture_now(env, file, None),
            Ok(None) => {}
            Err(e) => env.notify(
                tr!("shell.picture.failed"),
                report("open dialog", &e, tr!("shell.picture.dialog_failed")),
                true,
            ),
        },
    );
}

/// Load an image item's picture (with its annotations) for Add to Canvas.
pub fn add_to_canvas(env: &Env, id: ItemId) {
    job(env, "add-to-canvas", move |env| {
        let run = || -> anyhow::Result<Rgba> {
            let meta = env
                .history
                .get(id)?
                .ok_or_else(|| anyhow!("item no longer exists"))?;
            if meta.kind != ItemKind::Image {
                return Err(anyhow!("only images can go on a canvas"));
            }
            Rgba::load(&meta.path)
        };
        match run() {
            Ok(img) => env.send(WorkerMsg::CanvasPicture(img)),
            Err(e) => env.notify(
                tr!("shell.item.canvas_failed"),
                report("add to canvas", &e, tr!("shell.item.in_use")),
                true,
            ),
        }
    });
}

pub fn edit_item(env: &Env, id: ItemId) {
    job(env, "edit-item", move |env| {
        let mut name = None;
        let mut path = PathBuf::new();
        let mut run = || -> anyhow::Result<(Rgba, Doc, SourceInfo)> {
            let meta = env
                .history
                .get(id)?
                .ok_or_else(|| anyhow!("item no longer exists"))?;
            if meta.kind != ItemKind::Image {
                return Err(anyhow!("only images can be edited"));
            }
            let source = SourceInfo {
                app: meta.app.clone(),
                window_title: meta.window_title.clone(),
                // History does not record the capture's scale: no logical px readout.
                scale: None,
            };
            name = meta
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            path = meta.path.clone();
            if let Some((base, doc)) = annotate::load_editable(&meta.path)? {
                return Ok((base, doc, source));
            }
            let img = Rgba::load(&meta.path)?;
            let doc = Doc::new(img.width, img.height);
            Ok((img, doc, source))
        };
        match run() {
            Ok((base, doc, source)) => {
                env.send(WorkerMsg::OpenAnnotate {
                    base,
                    doc,
                    mode: "region",
                    editing: Some(id),
                    source,
                    name,
                    path,
                });
            }
            Err(e) => env.notify(
                tr!("shell.item.edit_failed"),
                report("edit item", &e, tr!("shell.item.edit_failed.body")),
                true,
            ),
        }
    });
}

/// Delete history items: one Recycle Bin operation for all of them (so Windows asks at most
/// once where it cannot recycle), then one index update. `ItemsDeleted` always follows.
pub fn delete_items(env: &Env, ids: Vec<ItemId>) {
    let all = ids.clone();
    let recover = move || WorkerMsg::ItemsDeleted(all);
    let done = recover.clone();
    job_recovering(
        env,
        "delete-items",
        move |env| {
            {
                // Never between a background re-compression's check and its swap.
                let _g = crate::recompress::write_lock();
                delete_now(env, ids);
            }
            env.send(done());
        },
        recover,
    );
}

fn delete_now(env: &Env, ids: Vec<ItemId>) {
    let items: Vec<(ItemId, Option<PathBuf>)> = ids
        .into_iter()
        .map(|id| (id, env.history.get(id).ok().flatten().map(|m| m.path)))
        .collect();
    // Recycle Bin first so a mistaken delete can be undone from Explorer; the index rows
    // and the re-edit sidecars go with `History::delete_many`.
    let files: Vec<PathBuf> = items.iter().filter_map(|(_, p)| p.clone()).collect();
    let recycled = crate::sysutil::recycle(&files);
    // Whatever Windows kept (in use, or the user said No to a permanent delete) stays listed.
    let (kept, gone): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|(_, p)| p.as_ref().is_some_and(|p| p.exists()));
    if !kept.is_empty() {
        let e = recycled
            .err()
            .unwrap_or_else(|| anyhow!("{} files are still there", kept.len()));
        let why = report("recycle", &e, tr!("shell.item.in_use"));
        let body = if kept.len() == 1 {
            tr!("shell.item.recycle_failed", why = why)
        } else {
            tr!("shell.item.recycle_failed_many", n = kept.len(), why = why)
        };
        env.notify(tr!("shell.item.delete_failed"), body, true);
    }
    let gone: Vec<ItemId> = gone.into_iter().map(|(id, _)| id).collect();
    if let Err(e) = env.history.delete_many(&gone) {
        let body = report("history delete", &e, tr!("shell.item.forget_failed.body"));
        env.notify(tr!("shell.item.delete_failed"), body, true);
    }
}

/// Run a shell action on one history item off the UI thread (Explorer can take seconds).
fn with_item_job(
    env: &Env,
    name: &'static str,
    id: ItemId,
    f: impl FnOnce(&Path) -> anyhow::Result<()> + Send + 'static,
) {
    job(env, name, move |env| match env.history.get(id) {
        Ok(Some(meta)) => {
            if let Err(e) = f(&meta.path) {
                let body = report(name, &e, tr!("shell.item.open_failed.body"));
                env.notify(tr!("shell.item.open_failed"), body, true);
            }
        }
        Ok(None) => env.notify(
            tr!("shell.item.not_found"),
            tr!("shell.item.not_found.body"),
            true,
        ),
        Err(e) => {
            let body = report(name, &e, tr!("shell.history.read_failed.body"));
            env.notify(tr!("shell.history.read_failed"), body, true)
        }
    });
}

pub fn reveal_file(env: &Env, path: PathBuf) {
    job(env, "reveal-file", move |env| {
        if let Err(e) = system::reveal_in_explorer(&path) {
            let body = report("reveal file", &e, tr!("shell.item.not_found.body"));
            env.notify(tr!("shell.item.not_found"), body, true);
        }
    });
}

pub fn save_diagnostics(env: &Env) {
    job(
        env,
        "save-diagnostics",
        |env| match crate::diagnostics::save(&env.cfg) {
            Ok(path) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if let Err(e) = system::reveal_in_explorer(&path) {
                    log::debug!("show diagnostics file: {e:#}");
                }
                env.notify(
                    tr!("shell.diagnostics.saved"),
                    tr!("shell.diagnostics.saved.body", name = name),
                    false,
                );
            }
            Err(e) => {
                let body = report(
                    "saving diagnostics",
                    &e,
                    tr!("shell.diagnostics.failed.body"),
                );
                env.notify(tr!("shell.diagnostics.failed"), body, true);
            }
        },
    );
}

pub fn reveal_item(env: &Env, id: ItemId) {
    with_item_job(env, "reveal-item", id, system::reveal_in_explorer);
}

pub fn open_item(env: &Env, id: ItemId) {
    with_item_job(env, "open-item", id, system::open_path);
}

pub fn open_url(env: &Env, url: String) {
    job(env, "open-url", move |env| {
        if let Err(e) = system::open_path(Path::new(&url)) {
            let body = report("open url", &e, tr!("shell.url.failed.body"));
            env.notify(tr!("shell.url.failed"), body, true);
        }
    });
}

// ---------------------------------------------------------------- background maintenance

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgKick {
    /// Re-run the OCR indexer.
    Ocr,
    /// Rescan + retention + OCR.
    Full,
}

/// Settings the background thread reads on every pass.
#[derive(Clone)]
pub struct BgConfig {
    pub history: Arc<History>,
    pub ocr: Ocr,
    pub ocr_index: bool,
    pub keep_days: u32,
    pub max_bytes: u64,
}

impl BgConfig {
    pub fn from(cfg: &Config, history: Arc<History>, ocr: Ocr) -> Self {
        Self {
            history,
            ocr,
            ocr_index: cfg.history.ocr_index,
            keep_days: cfg.history.keep_days,
            max_bytes: (cfg.history.max_gb.max(0.0) as f64 * 1024.0 * 1024.0 * 1024.0) as u64,
        }
    }
}

/// History maintenance thread: rescan + retention on start and hourly, OCR indexing on
/// demand. Returns the kick channel; dropping it stops the thread.
pub fn start_background(cfg: Arc<Mutex<BgConfig>>, tx: Sender<WorkerMsg>) -> Sender<BgKick> {
    let (kick_tx, kick_rx): (Sender<BgKick>, Receiver<BgKick>) = channel();
    spawn("history-maintenance", move || {
        let mut kind = BgKick::Full;
        loop {
            let snapshot = cfg.lock().map(|g| g.clone()).ok();
            if let Some(c) = snapshot {
                // One unreadable file must not end retention and indexing until restart.
                let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if kind == BgKick::Full {
                        maintain(&c, &tx);
                    }
                    index_ocr(&c, &tx);
                }));
                if pass.is_err() {
                    log::error!("history maintenance pass panicked; trying again next pass");
                }
            }
            kind = match kick_rx.recv_timeout(Duration::from_secs(3600)) {
                Ok(BgKick::Full) => BgKick::Full,
                Ok(BgKick::Ocr) => {
                    // Coalesce a burst of kicks.
                    let mut k = BgKick::Ocr;
                    while let Ok(next) = kick_rx.try_recv() {
                        if next == BgKick::Full {
                            k = BgKick::Full;
                        }
                    }
                    k
                }
                Err(RecvTimeoutError::Timeout) => BgKick::Full,
                Err(RecvTimeoutError::Disconnected) => return,
            };
        }
    });
    kick_tx
}

fn post(tx: &Sender<WorkerMsg>, msg: WorkerMsg) {
    let _ = tx.send(msg);
    crate::wake::wake();
}

fn maintain(c: &BgConfig, tx: &Sender<WorkerMsg>) {
    let mut changed = false;
    match c.history.rescan() {
        Ok(found) if found.is_empty() => {}
        Ok(found) => {
            log::info!("history {found:?}");
            changed = true;
        }
        Err(e) => log::warn!("history rescan failed: {e:#}"),
    }
    if c.keep_days > 0 || c.max_bytes > 0 {
        let guard = crate::recompress::write_lock;
        match c.history.apply_retention(c.keep_days, c.max_bytes, guard) {
            Ok(n) if n > 0 => {
                log::info!("retention removed {n} items");
                changed = true;
            }
            Ok(_) => {}
            Err(e) => log::warn!("retention failed: {e:#}"),
        }
    }
    clean_temp_recordings(&c.history);
    c.history.tidy();
    if changed {
        post(tx, WorkerMsg::HistoryChanged);
    }
}

/// Temp files older than a week go. A recording goes only a week after the user was told that
/// it does not open (its marker): until then it may be the only copy.
fn clean_temp_recordings(history: &History) {
    let Ok(entries) = std::fs::read_dir(temp_dir(history)) else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - Duration::from_secs(7 * 24 * 3600);
    for e in entries.flatten() {
        let path = e.path();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| t < cutoff)
            .unwrap_or(false);
        if !old || has_ext(&path, "mp4") {
            continue;
        }
        if has_ext(&path, UNREADABLE_EXT) && !removed(&path.with_extension("")) {
            continue;
        }
        if let Err(err) = std::fs::remove_file(&path) {
            log::debug!("temp cleanup {}: {err}", path.display());
        }
    }
    // Trim and GIF temp files left beside their output by an export cut short by quit.
    let Ok(entries) = std::fs::read_dir(history.folder()) else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - Duration::from_secs(24 * 3600);
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let temp = name.starts_with('.')
            && (name.ends_with(".trim.tmp.mp4") || name.ends_with(".gif.tmp"));
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| t < cutoff)
            .unwrap_or(false);
        if temp
            && old
            && let Err(err) = std::fs::remove_file(e.path())
        {
            log::debug!("temp cleanup {}: {err}", e.path().display());
        }
    }
}

fn index_ocr(c: &BgConfig, tx: &Sender<WorkerMsg>) {
    let Some(engine) = &c.ocr else { return };
    if !c.ocr_index {
        return;
    }
    let mut done_since_post = 0;
    // Items the recognizer failed on in this pass: skipped so they cannot hold up the rest.
    let mut skipped = std::collections::HashSet::new();
    loop {
        let batch = match c.history.pending_ocr(25 + skipped.len()) {
            Ok(mut b) => {
                b.retain(|m| !skipped.contains(&m.id));
                b
            }
            Err(e) => {
                log::warn!("pending_ocr failed: {e:#}");
                return;
            }
        };
        if batch.is_empty() {
            break;
        }
        let mut stored = 0;
        for item in batch {
            // A recognizer that failed, or a file that is locked or away right now: the item
            // stays pending for a later pass. One that opens and is no image has no text.
            let read = std::fs::read(&item.path)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| match Rgba::decode(&bytes) {
                    Ok(img) => Ok(engine.recognize(&img)?.text),
                    Err(e) => {
                        log::debug!("ocr index: item {} is no image: {e:#}", item.id);
                        Ok(String::new())
                    }
                });
            let text = match read {
                Ok(text) => text,
                Err(e) => {
                    log::debug!("ocr index: item {}: {e:#}", item.id);
                    skipped.insert(item.id);
                    continue;
                }
            };
            // False when the capture was edited meanwhile: the next batch has it again.
            if c.history.set_ocr_text(&item, text.trim()).is_ok() {
                stored += 1;
                done_since_post += 1;
            }
            if done_since_post >= 10 {
                done_since_post = 0;
                post(tx, WorkerMsg::HistoryChanged);
            }
            // Stay out of the way of the UI and capture workers.
            std::thread::sleep(Duration::from_millis(25));
        }
        if stored == 0 {
            log::debug!("ocr indexer made no progress; stopping this pass");
            break;
        }
    }
    if done_since_post > 0 {
        post(tx, WorkerMsg::HistoryChanged);
    }
}

/// Check the downloaded installer once more, run it and wait for it. A successful install
/// quits this copy first, so `InstallerExited` means that it was cancelled or failed.
pub fn run_installer(tx: Sender<WorkerMsg>, path: PathBuf, inst: crate::update::Installer) {
    let tx2 = tx.clone();
    let started = spawn("update-installer", move || {
        let msg = match update::run_installer(&path, &inst) {
            Ok(mut child) => WorkerMsg::InstallerExited(child.wait().ok().and_then(|s| s.code())),
            Err(e) => WorkerMsg::UpdateDownloaded(Err(format!("{e:#}"))),
        };
        post(&tx, msg);
    });
    if !started {
        post(&tx2, WorkerMsg::UpdateDownloaded(Err(NOT_STARTED.into())));
    }
}

pub fn check_updates(tx: Sender<WorkerMsg>) {
    let tx2 = tx.clone();
    let started = spawn("update-check", move || {
        let r = update::check().map_err(|e| format!("{e:#}"));
        post(&tx, WorkerMsg::UpdateChecked(r));
    });
    if !started {
        // The shell waits for this answer before it checks again.
        post(&tx2, WorkerMsg::UpdateChecked(Err(NOT_STARTED.into())));
    }
}

/// First start of another version: remove the setup.exe the update left in `%TEMP%`. The
/// installer that started this copy may still be running from it, so try for a while.
pub fn remove_update_download() {
    spawn("update-cleanup", || {
        for _ in 0..6 {
            if update::remove_stale_download() {
                return;
            }
            std::thread::sleep(Duration::from_secs(20));
        }
    });
}

/// Error text when a worker thread could not be started.
const NOT_STARTED: &str = "the task could not be started";

/// The newest of a series of values, for whoever writes it: values that come faster than they
/// can be written replace each other, and two writers never overlap or swap places.
struct Latest<T> {
    waiting: Mutex<Option<T>>,
    writing: Mutex<()>,
}

impl<T> Latest<T> {
    const fn new() -> Self {
        Self {
            waiting: Mutex::new(None),
            writing: Mutex::new(()),
        }
    }

    /// Leave `value` for a writer. False when one is on its way that will take this value
    /// instead of the one before it.
    fn put(&self, value: T) -> bool {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting.replace(value).is_none()
    }

    fn write(&self, f: impl FnOnce(T)) {
        let _in_order = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let value = {
            let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
            waiting.take()
        };
        if let Some(value) = value {
            f(value);
        }
    }
}

/// Write the settings file, off the UI thread: a slow disk must not hold up a frame, and
/// dragging a slider changes a setting on every one of them.
pub fn save_config(env: &Env) {
    static CONFIG: Latest<Config> = Latest::new();
    let save = |env: &Env| {
        CONFIG.write(|cfg| {
            if let Err(e) = cfg.save() {
                let body = errors::report_with(
                    "saving config",
                    &e,
                    tr!("shell.config.save_failed.body"),
                    tr!("shell.config.save_failed.tail"),
                );
                env.notify(tr!("shell.config.save_failed"), body, true);
            }
        });
    };
    if CONFIG.put(env.cfg.clone()) && !job(env, "save-config", save) {
        save(env);
    }
}

/// Load the settings file again (`Config::is_unread`); a file that is still locked takes a
/// moment to say so.
pub fn read_config(tx: Sender<WorkerMsg>) {
    let read = |tx: &Sender<WorkerMsg>| {
        let (config, problem) = Config::load();
        post(tx, WorkerMsg::ConfigRead(Box::new(config), problem));
    };
    let tx2 = tx.clone();
    if !spawn("read-config", move || read(&tx)) {
        read(&tx2);
    }
}

/// Open the History folder `dir` (`folder` is the setting's text) off the UI thread: an
/// unreachable share can take many seconds to fail.
pub fn open_history_folder(tx: Sender<WorkerMsg>, folder: String, dir: PathBuf) {
    let (tx2, folder2) = (tx.clone(), folder.clone());
    let started = spawn("history-folder-open", move || {
        let result = History::open(&dir)
            .map(Arc::new)
            .map_err(|e| format!("{e:#}"));
        post(&tx, WorkerMsg::HistoryFolderOpened { folder, result });
    });
    if !started {
        post(
            &tx2,
            WorkerMsg::HistoryFolderOpened {
                folder: folder2,
                result: Err(NOT_STARTED.into()),
            },
        );
    }
}

/// Quit from the tray with unsaved Editor Window edits: ask first, on its own thread so the
/// UI, a recording and its HUD keep running behind the question.
pub fn ask_quit(tx: Sender<WorkerMsg>) {
    let tx2 = tx.clone();
    let started = spawn("quit-question", move || {
        let yes = crate::sysutil::confirm_box("Stinkshot", tr!("shell.discard.quit"));
        post(&tx, WorkerMsg::QuitAnswer(yes));
    });
    if !started {
        // Unanswered counts as No: nothing is discarded.
        post(&tx2, WorkerMsg::QuitAnswer(false));
    }
}

/// Update Now: download and verify `inst` (see `update::download_installer`).
pub fn download_update(tx: Sender<WorkerMsg>, inst: update::Installer) {
    let tx2 = tx.clone();
    let started = spawn("update-download", move || {
        let mut last = 0u8;
        let r = update::download_installer(&inst, |done, total| {
            let pct = (done.saturating_mul(100) / total.max(1)).min(100) as u8;
            if pct != last {
                last = pct;
                post(&tx, WorkerMsg::UpdateProgress(pct));
            }
        })
        .map_err(|e| format!("{e:#}"));
        post(&tx, WorkerMsg::UpdateDownloaded(r));
    });
    if !started {
        post(&tx2, WorkerMsg::UpdateDownloaded(Err(NOT_STARTED.into())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saving right after the Trim window closed: its player lets go a moment later, and the
    /// file is then moved, not copied.
    #[test]
    #[cfg(windows)]
    fn a_recording_held_for_a_moment_is_moved_once_it_is_free() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("stinkshot-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (raw, saved) = (dir.join("raw.mp4"), dir.join("saved.mp4"));
        std::fs::write(&raw, b"x").unwrap();
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&raw)
            .unwrap();
        let held = Duration::from_millis(300);
        let player = std::thread::spawn(move || {
            std::thread::sleep(held);
            drop(handle);
        });
        let t = Instant::now();
        move_recording(&raw, &saved).unwrap();
        assert!(t.elapsed() >= held, "copied while it was open");
        assert!(saved.exists() && !raw.exists());
        assert!(!marker(&raw, DISCARDED_EXT).exists());
        player.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(windows)]
    fn a_discarded_recording_held_open_does_not_come_back() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("stinkshot-discard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (kept, held, free) = (dir.join("a.mp4"), dir.join("b.mp4"), dir.join("c.mp4"));
        for p in [&kept, &held, &free] {
            std::fs::write(p, b"x").unwrap();
        }
        // Not in use: gone at once, no marker.
        remove_recording(&free);
        assert!(!free.exists() && !marker(&free, DISCARDED_EXT).exists());
        // Held without delete sharing, as the Trim window's player holds it.
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&held)
            .unwrap();
        remove_recording(&held);
        assert!(held.exists() && marker(&held, DISCARDED_EXT).exists());
        assert_eq!(leftover_in(&dir), vec![kept.clone()]);
        // Released: the retry (or the next launch's listing) removes file and marker.
        drop(handle);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while (held.exists() || marker(&held, DISCARDED_EXT).exists())
            && std::time::Instant::now() < end
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!held.exists() && !marker(&held, DISCARDED_EXT).exists());
        // A marker left by a run that was killed mid-retry is acted on at the next launch.
        std::fs::write(&held, b"x").unwrap();
        std::fs::write(marker(&held, DISCARDED_EXT), b"").unwrap();
        assert_eq!(leftover_in(&dir), vec![kept]);
        assert!(!held.exists() && !marker(&held, DISCARDED_EXT).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An `Env` on a History of its own.
    fn test_env(name: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("stinkshot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Env {
            tx: channel().0,
            history: Arc::new(History::open(&dir).unwrap()),
            ocr: None,
            cfg: Config::default(),
            bg: channel().0,
        }
    }

    /// The titles of the toasts from the jobs `start` begins, once all of them are done (each
    /// holds a sender until then).
    fn toasts(env: &Env, start: impl FnOnce(&Env)) -> Vec<String> {
        let (tx, rx) = channel();
        start(&Env { tx, ..env.clone() });
        rx.iter()
            .filter_map(|msg| match msg {
                WorkerMsg::Cmd(
                    Command::Notify { title, .. } | Command::NotifyFile { title, .. },
                ) => Some(title),
                _ => None,
            })
            .collect()
    }

    #[test]
    #[cfg(windows)]
    fn a_recording_that_does_not_open_is_reported_once_and_kept_a_week() {
        let env = test_env("unreadable");
        let tmp = temp_dir(&env.history);
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("Recording_1.recording.tmp.mp4");
        std::fs::write(&file, b"cut off").unwrap();
        for want in [vec![tr!("shell.record.unreadable").to_string()], vec![]] {
            let told = toasts(&env, |env| {
                recover_recordings(env, leftover_recordings(&env.history));
            });
            assert_eq!(told, want);
            assert!(file.exists());
        }
        let told = marker(&file, UNREADABLE_EXT);
        let age = |path: &Path, days: u64| {
            let at = std::time::SystemTime::now() - Duration::from_secs(days * 24 * 3600);
            let f = std::fs::File::options().write(true).open(path).unwrap();
            f.set_modified(at).unwrap();
        };
        // The recording is old, but the user has just been told.
        age(&file, 30);
        clean_temp_recordings(&env.history);
        assert!(file.exists() && told.exists());
        age(&told, 8);
        clean_temp_recordings(&env.history);
        assert!(!file.exists() && !told.exists());
        // One nobody was told about stays however old it is.
        std::fs::write(&file, b"not looked at yet").unwrap();
        age(&file, 30);
        clean_temp_recordings(&env.history);
        assert!(file.exists());
        let _ = std::fs::remove_dir_all(env.history.folder());
    }

    #[test]
    fn unsaved_edits_become_a_capture_of_their_own() {
        let env = test_env("kept-edits");
        let fonts = Arc::new(stinkshot_core::fonts::Fonts::load_system().unwrap());
        let work = crate::overlay::Unsaved {
            base: Arc::new(Rgba::filled(20, 10, [1, 2, 3, 255])),
            doc: Doc::new(20, 10),
            fonts,
            mode: "region",
            source: SourceInfo::default(),
        };
        // Quietly: the app is closing.
        let told = toasts(&env, |env| keep_edits(env, work));
        assert_eq!(told, Vec::<String>::new());
        let items = env.history.query(&Default::default()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!((items[0].width, items[0].height), (20, 10));
        // The next start says so, once.
        assert!(take_kept_edits(&env.history));
        assert!(!take_kept_edits(&env.history));
        let _ = std::fs::remove_dir_all(env.history.folder());
    }

    #[test]
    fn only_the_newest_of_several_values_is_written() {
        let latest = Latest::new();
        assert!(latest.put(1));
        assert!(!latest.put(2), "the writer on its way takes this one");
        let mut written = Vec::new();
        latest.write(|v| written.push(v));
        latest.write(|v| written.push(v));
        assert_eq!(written, [2]);
        assert!(latest.put(3));
    }

    #[test]
    fn a_capture_history_cannot_take_is_saved_as_a_plain_file() {
        let dir = std::env::temp_dir().join(format!("stinkshot-test-plain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let img = Rgba::filled(8, 6, [10, 20, 30, 255]);
        // The folder does not exist yet: it is created.
        let path = save_plain(&img, &Config::default(), &SourceInfo::default(), &dir).unwrap();
        assert_eq!(path.parent(), Some(dir.as_path()));
        let back = Rgba::load(&path).unwrap();
        assert_eq!((back.width, back.height), (8, 6));
        // A second one never overwrites the first.
        let second = save_plain(&img, &Config::default(), &SourceInfo::default(), &dir).unwrap();
        assert_ne!(second, path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_folder_is_not_a_fallback_for_itself() {
        let img = Rgba::filled(2, 2, [0, 0, 0, 255]);
        let default = Config::default().history_folder();
        let cfg = Config::default();
        let src = SourceInfo::default();
        assert!(save_to_default_folder(&img, &cfg, &src, &default).is_none());
        // Case and a trailing separator do not make it another folder.
        let shouted = PathBuf::from(format!("{}\\", default.display()).to_uppercase());
        assert!(save_to_default_folder(&img, &cfg, &src, &shouted).is_none());
    }

    #[test]
    fn history_failure_says_what_became_of_the_capture() {
        let saved = history_failure_outcome(Some(Path::new("C:\\Shots\\a.png")), false);
        assert!(saved.contains("C:\\Shots"), "{saved}");
        assert!(!saved.contains("a.png"));
        let copied = history_failure_outcome(None, true);
        assert!(copied.to_lowercase().contains("clipboard"), "{copied}");
        let lost = history_failure_outcome(None, false);
        assert_ne!(lost, copied);
        assert!(!lost.to_lowercase().contains("saved to"));
    }

    #[test]
    fn a_failed_job_sends_its_terminal_message_once() {
        // A thread that cannot be started takes the same path as a panicking job; only the
        // panic can be provoked here.
        let (tx, rx) = channel();
        let (bg, _bg_rx) = channel();
        let dir = std::env::temp_dir().join(format!("stinkshot-test-job-{}", std::process::id()));
        let env = Env {
            tx,
            history: Arc::new(History::open(&dir).unwrap()),
            ocr: None,
            cfg: Config::default(),
            bg,
        };
        job_recovering(
            &env,
            "test-job",
            |_| panic!("boom"),
            || WorkerMsg::WindowCaptureFailed("recovered".into()),
        );
        let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(first, WorkerMsg::WindowCaptureFailed(t) if t == "recovered"));
        let second = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(
            second,
            WorkerMsg::Cmd(Command::Notify { error: true, .. })
        ));
        drop(env);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_framed_capture_keeps_its_unframed_picture_for_re_editing() {
        let dir = std::env::temp_dir().join(format!("stinkshot-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base = Rgba::filled(40, 30, [10, 20, 30, 255]);
        let framed = stinkshot_core::beautify::apply(
            &base,
            &stinkshot_core::beautify::Beautify {
                padding: 16,
                ..Default::default()
            },
        );
        assert_ne!((framed.width, framed.height), (40, 30));
        for keep_editable in [true, false] {
            let mut cfg = Config::default();
            cfg.history.keep_editable = keep_editable;
            let path = dir.join(format!("shot-{keep_editable}.png"));
            std::fs::write(
                &path,
                framed
                    .encode(stinkshot_core::image::ImageFormat::Png, 90)
                    .unwrap(),
            )
            .unwrap();
            // No annotations, Beautify applied: the re-edit base is the original size.
            assert!(edit_save::write_sidecar(
                &cfg,
                &path,
                &base,
                &Doc::new(40, 30),
                Some(&base),
                false
            ));
            let (b, d) = annotate::load_editable(&path).unwrap().expect("sidecar");
            assert_eq!(
                (b.width, b.height),
                (40, 30),
                "keep_editable {keep_editable}"
            );
            assert!(d.shapes.is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_collapses_and_truncates() {
        assert_eq!(preview("a  b\n c", 20), "a b c");
        assert_eq!(preview("abcdefghij", 5), "abcde...");
        assert_eq!(preview("short", 5), "short");
    }
}

#[cfg(test)]
mod ux_tests {
    use super::*;

    #[test]
    fn busy_clipboard_reads_as_plain_words() {
        let e = anyhow::anyhow!("OpenClipboard failed: Access is denied. (0x80070005)");
        let m = clipboard_error(&e);
        assert!(m.starts_with("Another app is using the clipboard"));
        assert!(!m.contains("0x8007"));
        assert!(!clipboard_text_error(&e).contains("OpenClipboard"));
        // Other failures never show the raw chain.
        let other = anyhow::anyhow!("item no longer exists");
        assert!(!clipboard_text_error(&other).contains("no longer exists"));
        assert!(item_copy_error(&other).contains("moved or deleted"));
        let gone = anyhow::Error::new(std::io::Error::from_raw_os_error(2));
        assert!(!item_copy_error(&gone).contains("os error"));
        // A refused clipboard is not an unreadable file.
        let refused = anyhow::anyhow!("GlobalLock failed").context(CLIPBOARD_MARK);
        let m = item_copy_error(&refused);
        assert!(m.contains("clipboard"), "{m}");
        assert!(!m.contains("could not be read"), "{m}");
    }
}
