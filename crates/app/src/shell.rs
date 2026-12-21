//! The shell: owns `Shared`, every open `Surface`, the tray, hotkeys, IPC, the active
//! recorder / scrolling job, and background workers (OCR indexing of history, retention,
//! update check). Implements `eframe::App` on the hidden root viewport and shows each
//! surface with `ctx.show_viewport_immediate` every frame, finding each new window's HWND
//! by title and calling `Surface::on_created` once.
//!
//! Command handling (see `state::Command`):
//! - Capture*: freeze screen (`capture::freeze_all`), snapshot windows, open `Overlay`.
//!   CaptureWindow: capture foreground window via WGC + `frame::apply_window_fx` and open
//!   the overlay in Annotate mode. CaptureFullscreen: monitor under cursor, Annotate mode.
//! - CaptureDone: render is already flattened; per FinishAction copy to clipboard / Save As
//!   (native dialog) / pin / OCR-copy; always save into history (`naming::unique_path`,
//!   `annotate::save_editable` if keep_editable), add to index, show toast, queue OCR.
//!   Store `config.capture.last_region`.
//! - RegionChosen(Scrolling): run the scroll loop on a worker (`input::scroll_at`,
//!   `capture::capture_rect`, `Stitcher`), show `ScrollHud`, then Annotate the result.
//! - RegionChosen(Record*): Countdown with `Recorder::prepare` on a worker meanwhile ->
//!   countdown closed -> `Recorder::begin` + RecordFrame + RecordHud (no countdown:
//!   `Recorder::start`) ->
//!   on stop, TrimWindow -> TrimDone -> `record::trim` / `record::to_gif` on a worker ->
//!   history + toast.
//! - RegionChosen(Ocr): OCR the region on a worker, copy text, toast with preview.
//! - Requests to repaint: workers call `ctx.request_repaint()` after posting results.
//!
//! Root window: the root viewport is a 1x1 transparent, click-through, taskbar-less tool
//! window parked at (-32000,-32000). It is technically "visible" to the OS so winit/eframe
//! deliver ordinary redraws with no hidden-window throttling (a truly hidden root would
//! wake at most every 100 ms, which would add that latency to every hotkey press), but it
//! can never be seen or reached. It keeps the event loop alive while no surface is open.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use egui::Color32;
use stinkshot_core::annotate::Doc;
use stinkshot_core::config::{Config, VideoFormat, parse_hex_color};
use stinkshot_core::fonts::Fonts;
use stinkshot_core::{PxRect, Rgba};
use stinkshot_history::{History, ItemId, ItemKind};
use stinkshot_platform::capture::{self, Frozen};
use stinkshot_platform::ocr::{OcrEngine, WindowsOcr};
use stinkshot_platform::quick_overlay::{self, QuickOverlay};
use stinkshot_platform::system::{self, InstanceGuard};
use stinkshot_platform::{Hwnd, window_util, windows_enum};
use stinkshot_record::{Corner, RecordOptions, Recorder, WebcamOptions};

use crate::capture_ops;
use crate::cli::{self, CliAction};
use crate::errors::{self, report, report_str, report_str_with, report_with};
use crate::history_ui::HistoryWindow;
use crate::hotkeys::Hotkeys;
use crate::l10n::tr;
use crate::overlay::{EditorWindow, Overlay};
use crate::pin::{Pin, PinOpts};
use crate::record_ui::{Countdown, HudToggles, RecordFrame, RecordHud, ScrollHud, TrimWindow};
use crate::settings_ui::SettingsWindow;
use crate::state::{
    CaptureOutput, Command, FinishAction, OverlayMode, OverlayRequest, RegionPurpose, Shared,
    SourceInfo, Surface, SurfaceStatus,
};
use crate::theme;
use crate::toast::{Toast, ToastKind};
use crate::tray::Tray;
use crate::update::Release;
use crate::workers::{
    self, AfterDiscard, BgConfig, BgKick, Env, SCROLL_CANCEL, SCROLL_RUN, SCROLL_STOP, WorkerMsg,
};
use crate::{logger, sysutil, timing, wake};

pub(crate) mod smoke;
#[cfg(feature = "soak")]
pub(crate) mod soak;

const ROOT_TITLE: &str = "StinkShot.Root";
const MAX_TOASTS: usize = 6;
/// Longest edge of the picture that rides under the pointer during a drag out, in pixels.
const DRAG_IMAGE_MAX: u32 = 220;
/// How long Quit waits for recordings, exports and saves in flight before closing anyway.
/// Shortest Scrolling Capture region, in logical px (see `region_chosen`).
const SCROLL_MIN_HEIGHT_PT: f32 = 160.0;
const QUIT_GRACE: Duration = Duration::from_secs(30);
/// How long after a tray click a double click may still cancel the overlay it opened.
const TRAY_DOUBLE_CLICK_GRACE: Duration = Duration::from_millis(900);
/// How long after startup (or after a capture or recording) the About logo's loop may be
/// rendered into its disk cache.
const LOGO_PREWARM_DELAY: Duration = Duration::from_secs(30);

/// The system display scale (the primary monitor's at sign-in), for work done before any
/// window is on screen.
#[cfg(windows)]
fn system_scale() -> f32 {
    // SAFETY: no arguments; returns the system DPI.
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// Not known off Windows yet: 1.
#[cfg(not(windows))]
fn system_scale() -> f32 {
    1.0
}

/// After a double click is handled, tray single clicks are ignored this long: the button-up of
/// the second click can still reach the tray icon once the overlay under it is gone.
const TRAY_CLICK_QUIET: Duration = Duration::from_millis(700);
/// How long the capture session keeps its shadow textures after the last capture.
const SHADOW_IDLE: Duration = Duration::from_secs(30);
/// Hand the working set back after this long with nothing open (`trim_when_idle`).
/// `STINKSHOT_TRIM_IDLE_SECS` overrides it (0 turns trimming off) in test builds, for
/// measurements (`stinkshot_core::devhooks`).
const TRIM_IDLE: Duration = Duration::from_secs(60);
/// How long a restart after a GPU device loss waits for jobs in flight (`wait_for_jobs`).
const GPU_RESTART_GRACE: Duration = Duration::from_secs(15);
/// How long the end of the Windows session (shutdown, restart, sign-out) waits for a
/// recording to be finalized and for saves in flight.
const END_SESSION_GRACE: Duration = Duration::from_secs(15);
/// How long it waits for the UI thread to take the request up before going by job count.
const END_SESSION_UI_WAIT: Duration = Duration::from_secs(3);
/// How often an unavailable custom History folder is tried again.
const HISTORY_RETRY_EVERY: Duration = Duration::from_secs(60);

const END_IDLE: u8 = 0;
/// Windows asked to end the session; the UI thread has not acted on it yet.
const END_REQUESTED: u8 = 1;
/// The UI thread stopped the recording (its finalizing is now a job in flight).
const END_HANDLED: u8 = 2;
/// End-of-session hand-over between the session watcher thread and the UI thread.
static END_SESSION: AtomicU8 = AtomicU8::new(END_IDLE);
/// A recording is starting, running or stopping (kept current by the UI thread).
static RECORDING_LIVE: AtomicBool = AtomicBool::new(false);

/// Runs on the session watcher's thread when Windows ends the session
/// (`system::set_end_session_handler`). The process dies without `quit`, so the exit work
/// that must not be lost happens here: PrintScreen goes back to Windows (start-up takes it
/// over again), and a recording is stopped so its file is finalized.
fn on_end_session(phase: system::EndSessionPhase) -> bool {
    use system::EndSessionPhase as Phase;
    match phase {
        Phase::Query => {
            let busy = RECORDING_LIVE.load(Ordering::SeqCst) || workers::jobs_in_flight() > 0;
            END_SESSION.store(END_REQUESTED, Ordering::SeqCst);
            wake::wake();
            if busy {
                // Windows waits while the reason stands; lift it as soon as the work is done.
                let _ = std::thread::Builder::new()
                    .name("end-session-wait".into())
                    .spawn(|| {
                        end_session_wait();
                        system::end_session_work_done();
                    });
            }
            busy
        }
        Phase::End => {
            log::info!("Windows is ending the session");
            if system::PRINTSCREEN_SUPPORTED
                && let Err(e) = system::take_over_printscreen(false)
            {
                log::warn!("could not restore PrintScreen setting: {e:#}");
            }
            // No query came first (forced shutdown): ask the UI thread now.
            if END_SESSION
                .compare_exchange(END_IDLE, END_REQUESTED, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                wake::wake();
            }
            end_session_wait();
            log::logger().flush();
            false
        }
        Phase::Cancelled => {
            END_SESSION.store(END_IDLE, Ordering::SeqCst);
            false
        }
    }
}

/// Block until the UI thread has stopped the recording and jobs in flight (its finalizing,
/// saves, exports) are done, or `END_SESSION_GRACE` has passed.
fn end_session_wait() {
    let start = Instant::now();
    while END_SESSION.load(Ordering::SeqCst) == END_REQUESTED
        && start.elapsed() < END_SESSION_UI_WAIT
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    loop {
        let busy = workers::jobs_in_flight();
        if busy == 0 {
            return;
        }
        if start.elapsed() >= END_SESSION_GRACE {
            log::warn!("session ending with {busy} job(s) still running");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// End the process after a failure the UI could not survive. When no new instance took
/// over, say so: the tray icon is gone and nothing else would tell the user.
fn exit_after_failure(relaunched: bool) -> ! {
    log::logger().flush();
    if relaunched {
        std::process::exit(0);
    }
    let log = logger::path().display().to_string();
    sysutil::fatal_box("Stinkshot", &tr!("shell.crash.body", log = log));
    std::process::exit(1);
}

/// Block until worker jobs in flight (saves, exports, a recording's stop) have finished or
/// `max` has passed. For exits that bypass `quit` (the GPU-loss restart).
fn wait_for_jobs(max: Duration) {
    let deadline = Instant::now() + max;
    loop {
        let busy = workers::jobs_in_flight();
        if busy == 0 {
            return;
        }
        if Instant::now() >= deadline {
            log::warn!("restarting with {busy} job(s) still running");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---------------------------------------------------------------------------- entry

pub fn run() -> anyhow::Result<()> {
    timing::mark_start();
    let pre_main = timing::since_process_creation_ms();
    if std::env::args().len() > 1 {
        sysutil::attach_parent_console();
    }
    stinkshot_platform::dpi::init();
    // Before any worker touches WinRT: cached factories must never outlive the MTA.
    stinkshot_platform::keep_mta_alive();
    logger::init();
    timing::point(format_args!(
        "logger ready (process created {pre_main:.1} ms before main)"
    ));

    let (initial, forward_args) = match cli::parse() {
        CliAction::Headless(job) => {
            if let Err(e) = cli::run_headless(job) {
                log::error!("headless job failed: {e:#}");
                eprintln!("stinkshot: {e:#}");
                std::process::exit(1);
            }
            return Ok(());
        }
        CliAction::RunApp {
            initial,
            forward_args,
        } => (initial, forward_args),
        CliAction::QuitRunning => return quit_running(),
    };

    // A restart after a GPU device loss waits for the old process to let go of the mutex.
    crate::gpu::wait_for_predecessor();
    let Some(guard) = system::acquire_single_instance() else {
        timing::point(format_args!("another instance holds the mutex; forwarding"));
        if forward_args.is_empty() {
            return Ok(());
        }
        for attempt in 0..30 {
            if system::send_to_running_instance(&forward_args) {
                timing::point(format_args!(
                    "forwarded to the running instance (attempt {attempt})"
                ));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        log::error!("another instance owns the mutex but did not answer IPC");
        eprintln!("stinkshot: another instance is running but did not respond");
        std::process::exit(1);
    };

    // A plain launch (not `--tray`, no subcommand) that started a fresh instance: the user
    // clicked the exe and would otherwise see nothing at all.
    timing::point(format_args!("single-instance mutex acquired"));
    // This process owns the profile from here on, and with it the log file's rotation.
    logger::allow_rotation();
    // No crash or hang dumps (screen pixels) to Windows Error Reporting.
    sysutil::exclude_from_error_reporting();
    // Answer forwarded commands from now on: a launch right after this one must not wait for
    // fonts, history, OCR and wgpu (about 1 s, more on a cold start) and give up after its 3 s
    // of retries. Commands queue in the channel until the shell's first frame drains them.
    let ipc_rx = start_ipc();
    // The GPU device (driver load, about 0.5 s) is made on a worker while the tray, hotkeys,
    // fonts and history come up on this thread.
    let gpu = crate::gpu::start();
    // The first freeze would otherwise create the DXGI duplication session itself (device,
    // duplication and a GDI seed per output: 0.3 to 2 s). Do it now, beside eframe start-up.
    let _ = std::thread::Builder::new()
        .name("capture-warmup".into())
        .spawn(|| {
            capture::warm_up();
            timing::point(format_args!("capture session warmed up"));
        });
    start_capture_rewarm();
    let welcome = initial.is_none() && !forward_args.is_empty();
    match run_app(initial, welcome, guard, ipc_rx, gpu) {
        Ok(()) => Ok(()),
        Err(e) => {
            log::error!("fatal: {e:#}");
            let why = errors::explain(&e, tr!("shell.start.retry"));
            sysutil::fatal_box("Stinkshot", &tr!("shell.start.failed", why = why));
            Err(e)
        }
    }
}

/// `stinkshot quit`: ask the instance of this profile to exit, then wait until its mutex is
/// free (it finishes recordings and saves first, up to `QUIT_GRACE`). Exit code 0 when no
/// instance is left, 1 when it did not answer or did not exit. The installer runs this before
/// replacing or removing the exe, so a quit restores PrintScreen like a normal exit does.
fn quit_running() -> anyhow::Result<()> {
    if let Some(guard) = system::acquire_single_instance() {
        drop(guard);
        return Ok(());
    }
    let process = sysutil::running_instance();
    let args = vec!["quit".to_string()];
    if !(0..30).any(|_| {
        system::send_to_running_instance(&args) || {
            std::thread::sleep(Duration::from_millis(100));
            false
        }
    }) {
        eprintln!("stinkshot: the running instance did not respond");
        std::process::exit(1);
    }
    let deadline = Instant::now() + QUIT_GRACE + Duration::from_secs(5);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(guard) = system::acquire_single_instance() {
            drop(guard);
            // The mutex goes before the process has unloaded (GPU and COM teardown), and the
            // exe stays locked until it has.
            let left = deadline.saturating_duration_since(Instant::now());
            if process.as_ref().is_some_and(|p| !p.wait(left)) {
                break;
            }
            log::info!("quit: the running instance exited");
            return Ok(());
        }
    }
    eprintln!("stinkshot: the running instance did not exit");
    std::process::exit(1);
}

/// Warm the capture session up again after events that invalidate it (unlock, display change,
/// resume), and retry hotkeys that failed to register on unlock and resume. Without the
/// warm-up the first PrtSc after any of them pays the cold session build (about 0.8 s) that
/// the start-up warm-up removed. Bursts (a display change fires several
/// messages, resume is followed by unlock) are coalesced, and the warm-up waits a moment so
/// the desktop has settled.
fn start_capture_rewarm() {
    const SETTLE: Duration = Duration::from_millis(1500);
    let _ = std::thread::Builder::new()
        .name("capture-rewarm".into())
        .spawn(move || {
            // Created here so start-up does not wait for the watcher window.
            let (tx, rx) = channel::<system::SessionEvent>();
            system::set_end_session_handler(tr!("shell.end_session.reason"), on_end_session);
            if let Err(e) = system::start_session_watcher(tx) {
                let level = errors::log_level(&e, log::Level::Warn);
                log::log!(level, "capture re-warm-up unavailable: {e:#}");
                return;
            }
            while let Ok(first) = rx.recv() {
                // Handled in `on_end_session`; nothing to warm up for.
                if first == system::SessionEvent::EndSession {
                    continue;
                }
                // A program that held one of our hotkeys may have quit meanwhile.
                if matches!(
                    first,
                    system::SessionEvent::Unlock | system::SessionEvent::Resume
                ) {
                    crate::hotkeys::request_retry();
                }
                std::thread::sleep(SETTLE);
                // Anything that arrived meanwhile is covered by this warm-up.
                while rx.try_recv().is_ok() {}
                log::debug!("capture re-warm-up after {first:?}");
                // A failed warm-up must not end the watcher: hotkey retries depend on it.
                if std::panic::catch_unwind(capture::warm_up).is_err() {
                    log::error!("capture re-warm-up panicked");
                }
            }
        });
}

/// Start the IPC listener (message-only window on its own thread) and a bridge that wakes the
/// UI once it exists. Before the shell registers its context `wake()` is a no-op; the shell
/// drains anything queued on its first frame.
fn start_ipc() -> Receiver<Vec<String>> {
    let (ipc_tx, ipc_inner_rx) = channel::<Vec<String>>();
    let (ipc_fwd_tx, ipc_rx) = channel::<Vec<String>>();
    match system::start_ipc_listener(ipc_tx) {
        Ok(()) => {
            let bridge = std::thread::Builder::new()
                .name("ipc-bridge".into())
                .spawn(move || {
                    while let Ok(args) = ipc_inner_rx.recv() {
                        timing::point(format_args!("ipc: received {args:?}"));
                        if ipc_fwd_tx.send(args).is_err() {
                            break;
                        }
                        wake::wake();
                    }
                });
            if let Err(e) = bridge {
                log::error!("IPC bridge failed to start: {e}");
            }
        }
        Err(e) => {
            let level = errors::log_level(&e, log::Level::Error);
            log::log!(level, "IPC listener failed: {e:#}");
        }
    }
    timing::point(format_args!("ipc listener ready"));
    ipc_rx
}

/// A screen frozen while the app was still starting (`prefreeze_while_gpu_starts`).
struct EarlyFreeze {
    at: Instant,
    frozen: Frozen,
    windows: Vec<windows_enum::WinInfo>,
    /// The frozen screen already on display while eframe starts (region, scrolling, OCR).
    quick: Option<QuickOverlay>,
}

/// How long an early freeze stays usable for the command it was taken for.
const EARLY_FREEZE_MAX_AGE: Duration = Duration::from_secs(3);
/// The quick overlay never stays longer than this, even if the region overlay never shows.
const QUICK_OVERLAY_MAX: Duration = Duration::from_secs(10);

/// Commands whose handler starts with `Shell::freeze`.
fn freezes_first(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::CaptureRegion
            | Command::CaptureScrolling
            | Command::OcrRegion
            | Command::PickColor
            | Command::CaptureWindow
    )
}

/// Commands that open the region overlay on the frozen screen.
fn opens_region_overlay(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::CaptureRegion | Command::CaptureScrolling | Command::OcrRegion
    )
}

/// Whether a freeze draws the pointer into its pixels: per Include Mouse Cursor, except for
/// the editor when Cursor as Object keeps the pointer as a movable object instead.
fn freeze_draws_cursor(editor: bool, cap: &stinkshot_core::config::Capture) -> bool {
    cap.include_cursor && !(editor && cap.cursor_object)
}

/// Freeze the screen for `cmd` while the app is still starting, and for the region overlay
/// put the frozen screen on display at once (`quick_overlay`).
fn early_freeze_for(
    cmd: &Command,
    cap: &stinkshot_core::config::Capture,
    accent: [u8; 3],
) -> Option<EarlyFreeze> {
    let windows = windows_enum::visible_windows();
    let editor = matches!(cmd, Command::CaptureRegion);
    let frozen = match capture::freeze_all(freeze_draws_cursor(editor, cap)) {
        Ok(f) => f,
        Err(e) => {
            log::debug!("early freeze failed: {e:#}");
            return None;
        }
    };
    timing::point(format_args!("early freeze done (GPU still starting)"));
    let quick = opens_region_overlay(cmd)
        .then(|| {
            let rects = windows.iter().map(|w| w.rect).collect();
            quick_overlay::show(&frozen.image, frozen.bounds, rects, accent)
        })
        .and_then(|r| r.map_err(|e| log::warn!("quick overlay: {e:#}")).ok());
    if quick.is_some() {
        timing::point(format_args!("quick overlay shown"));
    }
    Some(EarlyFreeze {
        at: Instant::now(),
        frozen,
        windows,
        quick,
    })
}

/// While the GPU device is still being made the main thread only waits for it. When the
/// launch's own command (`initial`, e.g. `stinkshot region`) or a command forwarded meanwhile
/// starts with a freeze, freeze the screen now: the overlay then opens as soon as eframe is up
/// instead of freezing after it. For the region overlay the frozen screen goes on display at
/// once in a GDI window (`quick_overlay`), which takes the first input until the overlay
/// replaces it. Only the first such command gets the early freeze.
fn prefreeze_while_gpu_starts(
    initial: Option<&Command>,
    ipc_rx: &Receiver<Vec<String>>,
    gpu: Option<&std::thread::JoinHandle<Option<eframe::egui_wgpu::WgpuSetupExisting>>>,
    cap: &stinkshot_core::config::Capture,
    accent: [u8; 3],
) -> (Vec<Vec<String>>, Option<EarlyFreeze>) {
    let mut queued = Vec::new();
    let mut early = None;
    let Some(gpu) = gpu else {
        return (queued, early);
    };
    if let Some(cmd) = initial.filter(|c| freezes_first(c))
        && !gpu.is_finished()
    {
        early = early_freeze_for(cmd, cap, accent);
    }
    while !gpu.is_finished() {
        match ipc_rx.recv_timeout(Duration::from_millis(5)) {
            Ok(args) => {
                // A launch command that freezes owns the early freeze even if that failed: a
                // forwarded one must not take it and leave the launch command unfrozen first.
                let taken = early.is_some() || initial.is_some_and(freezes_first);
                if !taken && let Some(cmd) = cli::command_from_args(&args).filter(freezes_first) {
                    early = early_freeze_for(&cmd, cap, accent);
                }
                queued.push(args);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    (queued, early)
}

struct Boot {
    ipc_rx: Receiver<Vec<String>>,
    /// Forwarded commands taken off `ipc_rx` before eframe started, in order.
    early_args: Vec<Vec<String>>,
    early_freeze: Option<EarlyFreeze>,
    config: Config,
    fonts: Arc<Fonts>,
    history: Arc<History>,
    ocr: Option<Arc<dyn OcrEngine>>,
    initial: Option<Command>,
    welcome: bool,
    guard: InstanceGuard,
    tray: Option<Tray>,
    hotkeys: Hotkeys,
    hotkey_errors: Vec<String>,
    /// The History Folder setting that could not be opened at start-up (the default folder
    /// is in use until it can be).
    history_fallback: Option<String>,
}

/// Body of the tr!("shell.welcome.title") toast shown when the user starts the app by hand.
fn welcome_body(region_hotkey: &str) -> String {
    let key = crate::hotkeys::display(region_hotkey);
    if key.is_empty() {
        tr!("shell.welcome.no_key").into()
    } else {
        tr!("shell.welcome.key", key = key)
    }
}

fn run_app(
    initial: Option<Command>,
    welcome: bool,
    guard: InstanceGuard,
    ipc_rx: Receiver<Vec<String>>,
    gpu: Option<std::thread::JoinHandle<Option<eframe::egui_wgpu::WgpuSetupExisting>>>,
) -> anyhow::Result<()> {
    let first_run = !Config::path().exists();
    let mut config = Config::load();
    if first_run && !config.general.start_with_windows && system::autostart_enabled() {
        // The installer's Start With Windows task wrote the Run value before any config
        // existed. Keep that choice instead of deleting the value below.
        config.general.start_with_windows = true;
        if let Err(e) = config.save() {
            log::warn!("could not save config: {e:#}");
        }
    }
    crate::l10n::apply(&config.general.language);
    apply_detailed_logging(config.general.detailed_logging_until);
    timing::point(format_args!("config loaded"));

    // OCR engine creation touches COM; do it on a scratch thread so the UI thread's apartment
    // stays the one winit sets up. Joined after the GPU device.
    let ocr_init = std::thread::Builder::new()
        .name("ocr-init".into())
        .spawn(|| WindowsOcr::new().map(|o| Arc::new(o) as Arc<dyn OcrEngine>))
        .ok();

    // Tray icon and global hotkeys before anything slow: the icon is what tells the user
    // Stinkshot is up, and both only need the config. Their hidden windows live on this thread,
    // so their messages (a click, a hotkey) wait in its queue until the event loop runs and
    // are handled on the first frame, like IPC commands.
    let tray = match Tray::new(&config) {
        Ok(t) => Some(t),
        Err(e) => {
            let level = errors::log_level(&e, log::Level::Error);
            log::log!(level, "tray icon failed: {e:#}");
            None
        }
    };
    timing::point(format_args!("tray created"));
    let (hotkeys, hotkey_errors) = Hotkeys::new(&config.hotkeys);
    timing::point(format_args!("hotkeys registered"));

    let fonts = Arc::new(Fonts::load_system().context("load system fonts")?);
    timing::point(format_args!("fonts loaded"));
    let mut history_dir = config.history_folder();
    let mut history_fallback = None;
    let history = match History::open(&history_dir) {
        Ok(h) => h,
        // A custom folder on a drive or share that is not there right now must not keep the
        // app from starting: use the default folder for this run and say so.
        Err(e) if !config.history.folder.trim().is_empty() => {
            log::error!(
                "history folder {} could not be opened, using the default: {e:#}",
                history_dir.display()
            );
            // The setting stays as it is (clearing it here would be saved with the next
            // settings change and lose it for good): the default folder is a stand-in for
            // this run only, and the configured one is tried again while the app runs.
            history_fallback = Some(config.history.folder.clone());
            history_dir = Config::default().history_folder();
            History::open(&history_dir)
                .with_context(|| format!("open history folder {}", history_dir.display()))?
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("open history folder {}", history_dir.display()));
        }
    };
    let history = Arc::new(history);
    timing::point(format_args!("history opened"));
    crate::recompress::clean_up(&history_dir);

    let accent = resolve_theme(&config).1;
    let (early_args, early_freeze) = prefreeze_while_gpu_starts(
        initial.as_ref(),
        &ipc_rx,
        gpu.as_ref(),
        &config.capture,
        [accent[0], accent[1], accent[2]],
    );
    let wgpu_options = crate::gpu::options(gpu);
    timing::point(format_args!("gpu device joined"));
    let ocr: Option<Arc<dyn OcrEngine>> =
        ocr_init.and_then(|h| h.join().ok()).and_then(|r| match r {
            Ok(o) => Some(o),
            Err(e) => {
                let level = errors::log_level(&e, log::Level::Warn);
                log::log!(level, "OCR unavailable: {e:#}");
                None
            }
        });
    timing::point(format_args!("OCR engine ready"));

    let boot = Boot {
        ipc_rx,
        early_args,
        early_freeze,
        config,
        fonts,
        history,
        ocr,
        initial,
        welcome,
        guard,
        tray,
        hotkeys,
        hotkey_errors,
        history_fallback,
    };
    let options = eframe::NativeOptions {
        viewport: root_viewport(),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        // `clipboard_in` / `clipboard_out` do this with the app's own clipboard code.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    // A device loss inside a paint ends in a panic in egui-wgpu (`gpu.rs`). winit hands panics
    // back out of its event loop, so it lands here: start a fresh instance instead of dying.
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eframe::run_native(
            "Stinkshot",
            options,
            Box::new(move |cc| {
                Ok(Box::new(
                    Shell::new(cc, boot).map_err(|e| format!("{e:#}"))?,
                ))
            }),
        )
    }));
    match run {
        Ok(r) => r.map_err(|e| anyhow!("{e}")),
        Err(payload) if crate::gpu::lost() || crate::gpu::is_device_panic(payload.as_ref()) => {
            // The shell is gone (dropped while unwinding; `Drop for Shell` kept a recording),
            // but saves and exports run on worker threads: let them finish first.
            wait_for_jobs(GPU_RESTART_GRACE);
            exit_after_failure(crate::gpu::relaunch("GPU device loss"));
        }
        Err(_) => {
            // Any other panic on the UI thread (the panic hook logged it). Unwinding dropped
            // the shell: the tray icon is gone and `Drop for Hotkeys` handed PrintScreen
            // back. Start over rather than vanish, with the same cap on quick restarts.
            log::error!("the UI thread panicked; restarting");
            if system::PRINTSCREEN_SUPPORTED
                && let Err(e) = system::take_over_printscreen(false)
            {
                log::warn!("could not restore PrintScreen setting: {e:#}");
            }
            wait_for_jobs(GPU_RESTART_GRACE);
            exit_after_failure(crate::gpu::relaunch("an internal error"));
        }
    }
}

fn root_viewport() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title(ROOT_TITLE)
        .with_inner_size([1.0, 1.0])
        .with_position([-32000.0, -32000.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_taskbar(false)
        .with_active(false)
        .with_resizable(false)
        .with_mouse_passthrough(true)
        // eframe stamps the root icon onto the first active window; without one it uses
        // the egui logo.
        .with_icon(crate::app_icon::window_icon())
}

// ------------------------------------------------------------------------ surfaces

#[derive(Default)]
struct HwndState {
    created: bool,
    tries: u32,
    /// The window and the DPI its native icon was picked for (re-applied on DPI change).
    icon: Option<(stinkshot_platform::Hwnd, u32)>,
    /// UI Automation provider for screen readers (`a11y.rs`).
    a11y: Option<crate::a11y::Attached>,
    /// Shown but still cloaked (`Surface::reveal_when_painted`).
    reveal: Option<Reveal>,
    /// The theme its title bar was styled for (`on_created`), to follow a theme change.
    dark: Option<bool>,
}

/// A window shown cloaked, waiting for its first frames to be on screen.
struct Reveal {
    hwnd: stinkshot_platform::Hwnd,
    /// Frames painted on it since it was shown.
    painted: u8,
    /// DWM's composed-frame count when `painted` reached `REVEAL_AFTER_PRESENTS`.
    composed_at: Option<u64>,
}

/// Frames painted on a cloaked window before it may be uncloaked. The overlay measured a
/// white frame in 3 of 6 opens when uncloaked after the first present, none in 16 after
/// the second (overlay `prepare_window`). One more covers a frame egui-wgpu skipped
/// without presenting (a surface still being configured reports Outdated).
const REVEAL_AFTER_PRESENTS: u8 = 3;

/// Compositions DWM must finish after that before uncloaking, so the presented frames have
/// replaced the white it fills a new window with (Firefox bug 1824053, Chromium's
/// cloak-then-uncloak fix). Waited for without blocking.
const REVEAL_AFTER_COMPOSITIONS: u64 = 1;

/// Painted frames after which a window is uncloaked regardless (DWM not reporting
/// compositions, displays idle): never leave it invisible.
const REVEAL_GIVE_UP_FRAMES: u8 = 30;

/// Region After Delay: wait between closing the countdown and freezing the screen, so
/// the countdown window is gone even when Hide Stinkshot From Captures is off.
const DELAY_CLOSE_GAP: Duration = Duration::from_millis(150);

struct Slot<T> {
    s: T,
    st: HwndState,
}

impl<T> Slot<T> {
    fn new(s: T) -> Self {
        Self {
            s,
            st: HwndState::default(),
        }
    }
}

struct ToastSlot {
    slot: Slot<Toast>,
    index: usize,
    /// The history item its buttons act on (dropped when the History folder changes or
    /// the item is deleted).
    item: Option<ItemId>,
    /// An update offer (dropped when Check for Updates is turned off).
    update: bool,
}

/// Ctrl+C / Ctrl+X / Ctrl+V as egui's clipboard events, with the text read from the system
/// clipboard. egui-winit's own translation only reaches the system clipboard with its
/// `clipboard` feature (arboard); without it a paste is dropped. Ctrl+V with no text on the
/// clipboard stays a key press (the editor pastes shapes on it).
fn clipboard_in(ctx: &egui::Context) {
    use egui::{Event, Key};
    ctx.input_mut(|i| {
        for ev in &mut i.events {
            let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = ev
            else {
                continue;
            };
            if !modifiers.command || modifiers.alt {
                continue;
            }
            match key {
                Key::C => *ev = Event::Copy,
                Key::X => *ev = Event::Cut,
                Key::V => {
                    let text = stinkshot_platform::clipboard::get_text()
                        .map(|t| t.replace("\r\n", "\n"))
                        .filter(|t| !t.is_empty());
                    if let Some(text) = text {
                        *ev = Event::Paste(text);
                    }
                }
                _ => {}
            }
        }
    });
}

/// Text that egui widgets copied this frame goes to the system clipboard.
fn clipboard_out(ctx: &egui::Context) {
    let copied: Vec<String> = ctx.output(|o| {
        o.commands
            .iter()
            .filter_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    });
    if let Some(text) = copied.last()
        && let Err(e) = stinkshot_platform::clipboard::set_text(text)
    {
        log::warn!("copy text: {e:#}");
    }
}

/// One frame of a surface, with the clipboard wired to its text fields.
fn show_surface(ctx: &egui::Context, surf: &mut dyn Surface, shared: &mut Shared) -> SurfaceStatus {
    clipboard_in(ctx);
    let status = surf.show(ctx, shared);
    clipboard_out(ctx);
    status
}

/// Show one surface as an immediate viewport; resolve its HWND once.
fn drive(
    ctx: &egui::Context,
    shared: &mut Shared,
    surf: &mut dyn Surface,
    st: &mut HwndState,
    focus: bool,
) -> SurfaceStatus {
    let title = surf.title();
    let id = egui::ViewportId::from_hash_of(surf.viewport_key());
    // Created hidden and shown cloaked by `adopt` (see `Surface::reveal_when_painted`).
    // Only where the window can be found by title: otherwise it would never be shown.
    let reveal = surf.reveal_when_painted() && window_util::SUPPORTED;
    let mut builder = surf
        .viewport_builder(shared)
        .with_title(title.clone())
        .with_icon(crate::app_icon::window_icon());
    if reveal {
        // The same every frame, so egui never sends a Visible command of its own.
        builder = builder.with_visible(false);
    }
    let mut status = ctx.show_viewport_immediate(id, builder.clone(), |ctx, _class| {
        // The (hidden) window exists before the first frame's UI runs: style and show it
        // cloaked now, so this frame is the first one presented on it.
        if reveal {
            adopt(ctx, id, &title, surf, shared, st, focus, true);
        }
        show_surface(ctx, surf, shared)
    });
    // The frame is presented by now (immediate viewports paint inside the call).
    surf.after_paint();
    reveal_tick(&title, st);
    if let Some((hwnd, dpi)) = &mut st.icon {
        crate::app_icon::refresh_native(*hwnd, dpi);
        // Theme changed while open: egui repaints in the new colors, the title bar and
        // Mica tint follow here.
        if st.dark.is_some_and(|d| d != shared.dark) {
            window_util::set_dark_mode(*hwnd, shared.dark);
            st.dark = Some(shared.dark);
        }
    }
    adopt(ctx, id, &title, surf, shared, st, focus, reveal);
    let mut extra = 0;
    while status == SurfaceStatus::Open
        && extra < 3
        && (surf.wants_frame_now() || st.reveal.is_some())
    {
        extra += 1;
        status = ctx.show_viewport_immediate(id, builder.clone(), |ctx, _class| {
            show_surface(ctx, surf, shared)
        });
        surf.after_paint();
        reveal_tick(&title, st);
    }
    if st.reveal.is_some() {
        ctx.request_repaint();
    }
    status
}

/// Find the surface's window by title (once) and hand it to `on_created`. With `reveal`
/// the window was created hidden: it is styled while still hidden (so the tool-window
/// restyle does not hide and re-show it), then shown cloaked; `reveal_tick` uncloaks it.
#[allow(clippy::too_many_arguments)]
fn adopt(
    ctx: &egui::Context,
    id: egui::ViewportId,
    title: &str,
    surf: &mut dyn Surface,
    shared: &Shared,
    st: &mut HwndState,
    focus: bool,
    reveal: bool,
) {
    if st.created || st.tries >= 90 {
        return;
    }
    st.tries += 1;
    let Some(hwnd) = sysutil::find_own_window(title) else {
        if st.tries >= 90 && reveal {
            // Never found: show it plainly rather than never.
            log::warn!("{title}: window not found; shown without waiting for a frame");
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Visible(true));
        }
        ctx.request_repaint();
        return;
    };
    timing::point(format_args!(
        "{title}: window created ({} frames)",
        st.tries
    ));
    st.created = true;
    st.icon = Some((hwnd, crate::app_icon::apply_native(hwnd)));
    st.a11y = crate::a11y::attach(ctx, id, hwnd);
    surf.on_created(hwnd, shared);
    st.dark = Some(shared.dark);
    if reveal {
        sysutil::set_cloaked(hwnd, true);
        sysutil::show_window_no_activate(hwnd);
        st.reveal = Some(Reveal {
            hwnd,
            painted: 0,
            composed_at: None,
        });
    }
    if focus {
        window_util::force_foreground(hwnd);
    }
}

/// After each painted frame: uncloak a revealing window once `REVEAL_AFTER_PRESENTS` frames
/// are painted on it and DWM has composed since (or after `REVEAL_GIVE_UP_FRAMES`).
fn reveal_tick(title: &str, st: &mut HwndState) {
    let Some(r) = &mut st.reveal else {
        return;
    };
    r.painted = r.painted.saturating_add(1);
    if r.painted < REVEAL_AFTER_PRESENTS {
        return;
    }
    let composed = sysutil::dwm_composed_frames();
    let ready = match (r.composed_at, composed) {
        // DWM will not say: the painted frames are all there is to go on.
        (_, None) => true,
        (None, Some(now)) => {
            r.composed_at = Some(now);
            false
        }
        (Some(at), Some(now)) => now.saturating_sub(at) >= REVEAL_AFTER_COMPOSITIONS,
    };
    if !ready && r.painted < REVEAL_GIVE_UP_FRAMES {
        return;
    }
    let (hwnd, painted) = (r.hwnd, r.painted);
    st.reveal = None;
    sysutil::set_cloaked(hwnd, false);
    log::info!(
        "{title}: shown after {painted} frames{}; window alpha: {}",
        if ready {
            ""
        } else {
            " (gave up waiting for DWM)"
        },
        crate::gpu::window_alpha_summary()
    );
}

/// Returns true if the surface closed this frame.
fn drive_opt<T: Surface>(
    ctx: &egui::Context,
    shared: &mut Shared,
    slot: &mut Option<Slot<T>>,
    focus: bool,
) -> bool {
    let Some(sl) = slot else { return false };
    if drive(ctx, shared, &mut sl.s, &mut sl.st, focus) == SurfaceStatus::Close {
        *slot = None;
        return true;
    }
    false
}

// ---------------------------------------------------------------------------- state

#[derive(Clone)]
struct PendingRecord {
    rect: PxRect,
}

/// The recorder opened during the countdown (`Recorder::prepare`).
enum Prep {
    /// Still opening on a worker.
    Waiting,
    Ready(Box<Recorder>),
}

enum Rec {
    Idle,
    /// The countdown shows while the recorder opens its devices; it begins recording when the
    /// countdown has closed (`begin_at`).
    Countdown {
        pending: PendingRecord,
        prep: Prep,
        /// Set when the countdown window has closed: recording begins at this time.
        begin_at: Option<Instant>,
    },
    /// Recorder is being created on a worker.
    Starting {
        pending: PendingRecord,
        cancel: bool,
    },
    Active {
        rec: Box<Recorder>,
    },
    /// `stop()` is running on a worker.
    Stopping,
    Trim {
        source: PathBuf,
        done_issued: bool,
    },
}

struct ScrollFlow {
    control: Arc<AtomicU8>,
}

struct Shell {
    ctx: egui::Context,
    shared: Shared,
    applied: Config,
    tray: Option<Tray>,
    hotkeys: Hotkeys,
    hotkey_errors: Vec<String>,
    ipc_rx: Receiver<Vec<String>>,
    worker_tx: Sender<WorkerMsg>,
    worker_rx: Receiver<WorkerMsg>,
    bg_cfg: Arc<Mutex<BgConfig>>,
    bg_kick: Sender<BgKick>,
    pending: VecDeque<Command>,
    next_id: u64,

    overlay: Option<Slot<Overlay>>,
    history_win: Option<Slot<HistoryWindow>>,
    settings: Option<Slot<SettingsWindow>>,
    tour: Option<Slot<crate::tour::TourWindow>>,
    countdown: Option<Slot<Countdown>>,
    /// Region After Delay: its countdown, then the moment the overlay opens (a short gap
    /// after the countdown window closes, so it is gone from the frozen screen).
    delay: Option<Slot<Countdown>>,
    delay_fire_at: Option<Instant>,
    record_frame: Option<Slot<RecordFrame>>,
    record_hud: Option<Slot<RecordHud>>,
    trim: Option<Slot<TrimWindow>>,
    scroll_hud: Option<Slot<ScrollHud>>,
    toasts: Vec<ToastSlot>,
    pins: Vec<Slot<Pin>>,
    /// Editor Windows (`overlay::EditorWindow`), at most one per history item.
    editors: Vec<Slot<EditorWindow>>,

    /// Snapshot behind an OCR region selection (so the text comes from what the user saw).
    freeze_cache: Option<Frozen>,
    /// A finished capture waiting for the overlay slot to free up (opened by
    /// `open_queued_annotate`, never dropped).
    queued_annotate: Option<OverlayMode>,
    window_capture_pending: bool,
    /// The overlay was opened by a tray click at this time (double-click detection).
    tray_overlay_at: Option<Instant>,
    /// Tray single clicks are ignored until then (`TRAY_CLICK_QUIET`).
    tray_click_quiet_until: Option<Instant>,
    /// Hint-bar notice for the next overlay that opens.
    next_overlay_notice: Option<&'static str>,
    next_overlay_tray: bool,
    rec: Rec,
    exporting: bool,
    /// The one format the running export was asked for; becomes `recording.last_format`
    /// only once something was saved.
    export_format: Option<VideoFormat>,
    trim_closed_by_user: bool,
    scroll: Option<ScrollFlow>,

    resolved_theme: (bool, [u8; 4]),
    /// Windows contrast theme and Text size the theme was last installed with.
    a11y_prefs: crate::a11y::Prefs,
    last_theme_check: Instant,
    update_release: Option<Release>,
    /// Update Now is downloading or the installer was started: ignore further clicks.
    update_installing: bool,
    /// `stinkshot update` is waiting for its check to install what it finds.
    install_after_check: bool,
    update_inflight: bool,
    /// The check in flight was asked for by the user (Check Now): always report the outcome.
    update_forced: bool,
    update_retry_at: Instant,
    /// The History Folder setting that cannot be opened right now: `shared.history` is the
    /// default folder meanwhile, and the configured one is retried (`retry_history_folder`).
    history_fallback: Option<String>,
    history_retry_at: Instant,
    history_retry_inflight: bool,
    /// The queued `Command::Quit` came over IPC (`stinkshot quit`): nobody to ask.
    forwarded_quit: bool,
    /// The question about unsaved Editor Window edits is on screen (`ask_discard`).
    discard_asking: bool,
    last_housekeeping: Instant,
    /// Since when nothing has been open or running (`trim_when_idle`), and whether the
    /// working set was trimmed in this quiet spell.
    quiet_since: Instant,
    trimmed: bool,
    /// Counts root frames while nothing is open and logs runaway repaints.
    idle_watch: crate::idle_watch::IdleWatch,
    /// When to render the About logo's loop into its disk cache if it has no copy (once,
    /// a while after startup, so the first visit to the About page is instant).
    logo_prewarm_at: Option<Instant>,
    root_setup_tries: u32,
    first_frame_seen: bool,
    needs_repaint: bool,
    quitting: bool,
    /// Set by `quit()`; the window closes when in-flight jobs finish or this passes.
    quit_deadline: Option<Instant>,
    /// Diagnostics (`STINKSHOT_TEST_GPU_LOSS`): the device, and the overlay number whose paint
    /// destroys it.
    test_gpu_loss: Option<(eframe::wgpu::Device, u32)>,
    overlays_opened: u32,
    /// Screen frozen during start-up for the first capture command (`freeze` uses it once).
    early_freeze: Option<EarlyFreeze>,
    /// The start-up freeze's GDI window, shown until the region overlay is up
    /// (`settle_quick_overlay`).
    quick_overlay: Option<(QuickOverlay, Instant)>,
    #[cfg(feature = "soak")]
    soak: soak::SoakState,
    _guard: InstanceGuard,
}

fn resolve_theme(cfg: &Config) -> (bool, [u8; 4]) {
    let dark = match cfg.general.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => system::system_dark_mode(),
    };
    let accent = if cfg.general.accent.trim().is_empty() {
        system::system_accent()
    } else {
        parse_hex_color(&cfg.general.accent)
    }
    .unwrap_or([0x7f, 0xd3, 0x6a, 0xff]);
    (dark, accent)
}

fn accent_color(a: [u8; 4]) -> Color32 {
    Color32::from_rgb(a[0], a[1], a[2])
}

/// Body of the toast for a saved recording: "00:42 · 1600 × 1000 · 5.0 MB", in the same
/// formats as the recording bar and History.
fn recording_body(duration: Duration, width: u32, height: u32, bytes: u64) -> String {
    use crate::toast::ui_common as uc;
    format!(
        "{} \u{b7} {} \u{b7} {}",
        uc::fmt_clock(duration),
        uc::fmt_dims(width, height),
        uc::fmt_bytes(bytes)
    )
}

/// Capture frame rate of a recording. Every recording is captured as MP4 at the video frame
/// rate, whatever it is saved as: a GIF is sampled down to `gif_fps` on export.
fn record_fps(rc: &stinkshot_core::config::Recording) -> u32 {
    rc.fps.clamp(5, 120)
}

/// HUD summary line: frame rate and audio sources. No format: MP4 or GIF is picked when
/// saving.
fn record_summary(rc: &stinkshot_core::config::Recording, fps: u32) -> String {
    let audio = match (rc.microphone, rc.system_audio) {
        (true, true) => tr!("shell.hud.mic_system"),
        (true, false) => tr!("shell.hud.mic"),
        (false, true) => tr!("shell.hud.system_audio"),
        (false, false) => tr!("shell.hud.no_audio"),
    };
    tr!("shell.hud.summary", fps = fps, audio = audio)
}

/// Title of the toast for a finished capture, by what actually happened to it. None when
/// it was neither saved nor copied: "Saved to History" must never be shown for that.
fn capture_title(s: &workers::CaptureSaved) -> Option<String> {
    Some(if let Some(p) = &s.saved_as {
        tr!(
            "shell.saved.as",
            name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        )
    } else if s.action == FinishAction::SaveCopy && s.item.is_some() {
        tr!("shell.saved.copy").to_string()
    } else if s.editing {
        tr!("shell.saved.updated").to_string()
    } else if s.action == FinishAction::Pin {
        tr!("shell.saved.pinned").to_string()
    } else if s.copied_image {
        tr!("shell.saved.copied").to_string()
    } else if s.item.is_some() {
        tr!("shell.saved.history").to_string()
    } else if s.path.is_some() {
        // History could not take it; it went to the default folder as a plain file.
        tr!("shell.saved.default_folder").to_string()
    } else {
        return None;
    })
}

impl Shell {
    fn new(cc: &eframe::CreationContext<'_>, boot: Boot) -> anyhow::Result<Shell> {
        timing::point(format_args!("eframe up (wgpu initialized), Shell::new"));
        let ctx = cc.egui_ctx.clone();
        wake::set_context(ctx.clone());
        crate::a11y::install(&ctx);

        let Boot {
            ipc_rx,
            early_args,
            early_freeze,
            config,
            fonts,
            history,
            ocr,
            initial,
            welcome,
            guard,
            tray,
            hotkeys,
            hotkey_errors,
            history_fallback,
        } = boot;
        let resolved_theme = resolve_theme(&config);
        theme::install(
            &ctx,
            &fonts,
            resolved_theme.0,
            accent_color(resolved_theme.1),
        );
        timing::point(format_args!("theme installed"));

        let (worker_tx, worker_rx) = channel();
        let bg_cfg = Arc::new(Mutex::new(BgConfig::from(
            &config,
            history.clone(),
            ocr.clone(),
        )));
        let bg_kick = workers::start_background(bg_cfg.clone(), worker_tx.clone());
        // Listed now, before this run can record anything of its own.
        let leftover_recordings = workers::leftover_recordings(&history);

        let mut shell = Shell {
            ctx,
            shared: Shared {
                config: config.clone(),
                config_dirty: false,
                history,
                fonts,
                ocr,
                outbox: Vec::new(),
                dark: resolved_theme.0,
                accent: resolved_theme.1,
                update: Default::default(),
                update_check_failed: false,
            },
            applied: config,
            tray,
            hotkeys,
            hotkey_errors,
            ipc_rx,
            worker_tx,
            worker_rx,
            bg_cfg,
            bg_kick,
            pending: VecDeque::new(),
            next_id: 1,
            overlay: None,
            history_win: None,
            settings: None,
            tour: None,
            countdown: None,
            delay: None,
            delay_fire_at: None,
            record_frame: None,
            record_hud: None,
            trim: None,
            scroll_hud: None,
            toasts: Vec::new(),
            pins: Vec::new(),
            editors: Vec::new(),
            freeze_cache: None,
            queued_annotate: None,
            window_capture_pending: false,
            tray_overlay_at: None,
            tray_click_quiet_until: None,
            next_overlay_notice: None,
            next_overlay_tray: false,
            rec: Rec::Idle,
            exporting: false,
            export_format: None,
            trim_closed_by_user: false,
            scroll: None,
            resolved_theme,
            a11y_prefs: crate::a11y::prefs(),
            last_theme_check: Instant::now(),
            update_release: None,
            update_installing: false,
            install_after_check: false,
            update_inflight: false,
            update_forced: false,
            update_retry_at: Instant::now(),
            history_fallback: history_fallback.clone(),
            history_retry_at: Instant::now() + HISTORY_RETRY_EVERY,
            history_retry_inflight: false,
            forwarded_quit: false,
            discard_asking: false,
            last_housekeeping: Instant::now(),
            quiet_since: Instant::now(),
            trimmed: false,
            idle_watch: crate::idle_watch::IdleWatch::new(Instant::now()),
            logo_prewarm_at: Some(Instant::now() + LOGO_PREWARM_DELAY),
            root_setup_tries: 0,
            first_frame_seen: false,
            needs_repaint: false,
            quitting: false,
            quit_deadline: None,
            test_gpu_loss: None,
            overlays_opened: 0,
            early_freeze,
            quick_overlay: None,
            #[cfg(feature = "soak")]
            soak: Default::default(),
            _guard: guard,
        };
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            crate::gpu::install_handlers(&rs.device);
            crate::gpu::note_render_state(&rs.instance, &rs.adapter);
            shell.test_gpu_loss =
                crate::gpu::test_loss_plan(&rs.device).map(|n| (rs.device.clone(), n));
        }

        // The launch's own command first: it came before anything forwarded, and when it
        // freezes, the start-up freeze was taken for it.
        let launched_with_command = initial.is_some();
        if let Some(cmd) = initial {
            shell.pending.push_back(cmd);
        }
        for args in early_args {
            shell.queue_forwarded(&args);
        }
        shell.apply_autostart();
        window_util::set_hide_from_capture(shell.shared.config.general.hide_from_captures);
        stinkshot_platform::clipboard::set_allow_history(
            shell.shared.config.privacy.clipboard_history,
        );
        workers::recover_recordings(&shell.env(), leftover_recordings);
        if !shell.hotkey_errors.is_empty() {
            let body = shell.hotkey_errors.join("\n");
            shell.pending.push_back(Command::Notify {
                title: tr!("shell.hotkeys.inactive").into(),
                body,
                error: true,
            });
        }
        if history_fallback.is_some() {
            let dir = shell.shared.config.history_folder().display().to_string();
            shell.pending.push_back(Command::Notify {
                title: tr!("shell.history_dir.fallback").into(),
                body: tr!("shell.history_dir.fallback.body", dir = dir),
                error: true,
            });
        }
        if shell.tray.is_none() {
            shell.pending.push_back(Command::Notify {
                title: tr!("shell.tray.unavailable").into(),
                body: tr!("shell.tray.unavailable.body").into(),
                error: true,
            });
        }
        if shell.shared.ocr.is_none() {
            log::info!("no OCR language installed; OCR features will report that");
        }
        // The tour says the same on the first run, so the toast waits until it was seen.
        if !launched_with_command && welcome && shell.shared.config.general.tour_seen {
            let body = welcome_body(&shell.shared.config.hotkeys.region);
            shell.notify(tr!("shell.welcome.title"), body, false);
        }
        // First run: the short tour, once (it sets `general.tour_seen` when closed). Only on a
        // plain launch: not over a capture the launch asked for, and not from `--tray`
        // (autostart, silent upgrades, scripts), which stays silent.
        if welcome && !shell.shared.config.general.tour_seen {
            shell.pending.push_back(Command::OpenTour);
        }
        // Also after `--tray`: a silent upgrade from Update Now relaunches that way.
        shell.note_version();
        shell.maybe_check_updates(false);
        shell.ctx.request_repaint();
        timing::point(format_args!("Shell::new done"));
        Ok(shell)
    }

    // --------------------------------------------------------------- helpers

    fn env(&self) -> Env {
        Env {
            tx: self.worker_tx.clone(),
            history: self.shared.history.clone(),
            ocr: self.shared.ocr.clone(),
            cfg: self.shared.config.clone(),
            bg: self.bg_kick.clone(),
        }
    }

    fn touch(&mut self) {
        self.needs_repaint = true;
    }

    /// Drag history items' files out of one of our windows. Only queues the drag: it starts
    /// once this frame is done (see `stinkshot_platform::drag`), and the app keeps drawing.
    fn drag_items(&mut self, hwnd: stinkshot_platform::Hwnd, ids: &[ItemId]) {
        let history = &self.shared.history;
        let paths: Vec<PathBuf> = ids
            .iter()
            .filter_map(|id| history.get(*id).ok().flatten())
            .map(|meta| meta.path)
            .filter(|p| p.exists())
            .collect();
        if paths.is_empty() {
            log::warn!("drag out: none of the {} file(s) exist", ids.len());
            return;
        }
        // The first item's stored thumbnail rides under the pointer.
        let image = ids
            .first()
            .and_then(|id| history.cached_thumbnail(*id))
            .and_then(|p| Rgba::load(&p).ok())
            .map(|img| img.thumbnail(DRAG_IMAGE_MAX, DRAG_IMAGE_MAX));
        if let Err(e) = stinkshot_platform::drag::start_drag(hwnd, paths, image) {
            log::warn!("drag out failed: {e:#}");
        }
    }

    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn notify(&mut self, title: &str, body: impl Into<String>, error: bool) {
        self.pending.push_back(Command::Notify {
            title: title.to_string(),
            body: body.into(),
            error,
        });
    }

    fn push_toast(&mut self, kind: ToastKind) {
        if self.toasts.len() >= MAX_TOASTS {
            self.toasts.remove(0);
        }
        // The lowest free slot on this monitor: toasts on another one stack on their own.
        let area = crate::toast::ui_common::area_under_cursor();
        let mut index = 0;
        while self
            .toasts
            .iter()
            .any(|t| t.index == index && t.slot.s.area().work == area.work)
        {
            index += 1;
        }
        let id = self.new_id();
        let item = match &kind {
            ToastKind::Capture { item, .. } | ToastKind::Recording { item, .. } => *item,
            _ => None,
        };
        let update = matches!(kind, ToastKind::Update { .. });
        self.toasts.push(ToastSlot {
            slot: Slot::new(Toast::on(kind, id, index, area)),
            index,
            item,
            update,
        });
        self.touch();
    }

    /// A command forwarded by another `stinkshot` process.
    fn queue_forwarded(&mut self, args: &[String]) {
        match cli::command_from_args(args) {
            Some(cmd) => {
                if matches!(cmd, Command::Quit) {
                    self.forwarded_quit = true;
                }
                self.pending.push_back(cmd);
            }
            None => log::debug!("ignored forwarded args {args:?}"),
        }
    }

    fn unsaved_editors(&self) -> bool {
        self.editors.iter().any(|e| e.s.has_unsaved_edits())
    }

    /// Before something that closes every Editor Window (Quit, Update Now): when one has
    /// unsaved edits, ask first. True when the question is up; `then` runs on Yes
    /// (`WorkerMsg::DiscardAnswer`).
    fn ask_discard(&mut self, then: AfterDiscard) -> bool {
        if !self.unsaved_editors() {
            return false;
        }
        if !self.discard_asking {
            self.discard_asking = true;
            let message = match then {
                AfterDiscard::Quit => tr!("shell.discard.quit"),
                AfterDiscard::InstallUpdate => tr!("shell.discard.update"),
            };
            workers::ask_discard(self.worker_tx.clone(), then, message.to_string());
        }
        true
    }

    /// Quit from the tray (`interactive`) or from `stinkshot quit` (the installer, scripts),
    /// which cannot wait for an answer.
    fn request_quit(&mut self, interactive: bool) {
        if self.quitting {
            return;
        }
        if interactive {
            if self.ask_discard(AfterDiscard::Quit) {
                return;
            }
        } else if self.unsaved_editors() {
            log::warn!("quit from the command line: unsaved Editor Window edits are discarded");
        }
        self.quit();
    }

    /// The History folder in use changed: ids held by open windows belong to the old
    /// folder's index, and the same id can be another item in the new one. Editor Windows
    /// keep their picture and save it as a new item; pins keep theirs without item actions;
    /// toasts with item buttons close.
    fn forget_history_items(&mut self) {
        for e in &mut self.editors {
            e.s.forget_item();
        }
        for p in &mut self.pins {
            p.s.forget_item();
        }
        self.toasts.retain(|t| t.item.is_none());
        self.touch();
    }

    /// Switch to another opened History folder.
    fn use_history(&mut self, history: Arc<History>) {
        self.shared.history = history;
        self.forget_history_items();
        if let Ok(mut g) = self.bg_cfg.lock() {
            *g = BgConfig::from(
                &self.shared.config,
                self.shared.history.clone(),
                self.shared.ocr.clone(),
            );
        }
        let _ = self.bg_kick.send(BgKick::Full);
        self.invalidate_history();
    }

    /// The outcome of a retry of the unavailable History folder (`history` is None when it
    /// still cannot be opened): switch back to it once it is there.
    fn history_folder_retried(&mut self, folder: String, history: Option<Arc<History>>) {
        self.history_retry_inflight = false;
        self.history_retry_at = Instant::now() + HISTORY_RETRY_EVERY;
        // The setting may have changed while the retry ran, and a recording keeps its
        // files in the folder it started in: the next retry switches.
        let current = self.history_fallback.as_deref() == Some(folder.as_str())
            && self.shared.config.history.folder == folder;
        let Some(history) = history else { return };
        if !current || self.quitting || !matches!(self.rec, Rec::Idle) || self.exporting {
            return;
        }
        log::info!("the configured history folder is available again; switching to it");
        self.history_fallback = None;
        let dir = history.folder().display().to_string();
        self.use_history(history);
        self.notify(
            tr!("shell.history_dir.back"),
            tr!("shell.history_dir.back.body", dir = dir),
            false,
        );
    }

    /// Windows is ending the session (`on_end_session`): stop a recording now so its file
    /// is finalized and kept, like Quit does, but stay up in case the shutdown is cancelled.
    fn end_session_begin(&mut self) {
        match &self.rec {
            Rec::Active { .. } => {
                if let Rec::Active { rec, .. } = std::mem::replace(&mut self.rec, Rec::Idle) {
                    log::info!("session ending: finishing the recording");
                    self.record_frame = None;
                    self.record_hud = None;
                    // Counted before the hand-over below, so `end_session_wait` sees it.
                    let in_flight = workers::InFlight::begin();
                    let env = self.env();
                    std::thread::spawn(move || {
                        let _in_flight = in_flight;
                        match rec.stop() {
                            Ok(res) => {
                                // Cut off here, the next start still finds the finished file.
                                if let Err(e) = workers::keep_raw_recording(&env, &res.path) {
                                    log::warn!("keeping the recording failed: {e:#}");
                                }
                            }
                            Err(e) => log::warn!("stop at session end failed: {e:#}"),
                        }
                    });
                    self.touch();
                }
            }
            // Not recording yet: do not start under the shutdown.
            Rec::Countdown { .. } | Rec::Starting { .. } => self.record_cancel(),
            _ => {}
        }
        let _ = END_SESSION.compare_exchange(
            END_REQUESTED,
            END_HANDLED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    fn add_pin(&mut self, image: Rgba, title: String, item: Option<ItemId>, at: Option<PxRect>) {
        let id = self.new_id();
        let pins = &self.shared.config.pins;
        let opts = PinOpts {
            task_view: pins.show_in_task_view,
            always_toolbar: pins.always_show_toolbar,
        };
        self.pins
            .push(Slot::new(Pin::new(image, title, item, at, id, opts)));
        self.touch();
    }

    fn focus_window(title: &str) {
        if let Some(h) = sysutil::find_own_window(title) {
            window_util::force_foreground(h);
        }
    }

    /// Title of the Editor Window editing history item `id`, if one is open.
    fn editor_title(&self, id: ItemId) -> Option<String> {
        self.editors
            .iter()
            .find(|e| e.s.item() == Some(id))
            .map(|e| e.s.title())
    }

    /// Open a capture in a new Editor Window (or focus the one already editing that item).
    /// No screen freeze: the window is a normal one beside the others.
    fn open_editor(&mut self, req: crate::state::EditorRequest) {
        if let Some(id) = req.editing
            && let Some(t) = self.editor_title(id)
        {
            Self::focus_window(&t);
            return;
        }
        let taken: Vec<String> = self.editors.iter().map(|e| e.s.title()).collect();
        let title = crate::overlay::window_title(req.name.as_deref(), &taken);
        self.editors
            .push(Slot::new(EditorWindow::new(req, title, &self.shared)));
        self.touch();
    }

    /// Add to Canvas: onto the newest open canvas, else a new white canvas with room
    /// around the picture (an Editor Window; finishing saves it as a new capture).
    fn add_to_canvas(&mut self, img: Rgba) {
        if let Some(e) = self.editors.iter_mut().rev().find(|e| e.s.is_canvas()) {
            e.s.add_picture(img);
            let t = e.s.title();
            Self::focus_window(&t);
            self.touch();
            return;
        }
        const MARGIN: u32 = 64;
        // Canvas and picture both stay within what a stored picture may be.
        let max = stinkshot_core::annotate::MAX_PICTURE_SIDE - 2 * MARGIN;
        let img = img.thumbnail(max, max);
        if img.width == 0 {
            return;
        }
        let w = (img.width + 2 * MARGIN).max(1920);
        let h = (img.height + 2 * MARGIN).max(1080);
        let base = Rgba::filled(w, h, [255, 255, 255, 255]);
        let mut doc = Doc::new(w, h);
        let rect = stinkshot_core::RectF::new(
            ((w - img.width) / 2) as f32,
            ((h - img.height) / 2) as f32,
            img.width as f32,
            img.height as f32,
        );
        let image = stinkshot_core::annotate::CursorImage::new(img);
        doc.add(
            stinkshot_core::annotate::ShapeKind::Image { rect, image },
            stinkshot_core::annotate::Style {
                width: 0.0,
                shadow: false,
                ..Default::default()
            },
        );
        self.open_editor(crate::state::EditorRequest {
            base,
            doc,
            mode: "canvas",
            editing: None,
            source: SourceInfo::default(),
            name: Some(tr!("shell.canvas.name").to_string()),
            rect: None,
        });
    }

    fn apply_autostart(&self) {
        // The setting is hidden where autostart is not supported yet: nothing to apply.
        if !system::AUTOSTART_SUPPORTED {
            return;
        }
        let enabled = self.shared.config.general.start_with_windows;
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                log::warn!("cannot resolve exe path for autostart: {e}");
                return;
            }
        };
        let result = if enabled {
            system::set_autostart(true, &exe)
        } else if system::autostart_enabled() {
            system::set_autostart(false, &exe)
        } else {
            Ok(())
        };
        if let Err(e) = result {
            log::warn!("autostart update failed: {e:#}");
        }
    }

    /// A recording is counting down, starting, running or finalizing. In the Trim window and
    /// during its export, captures work again; only a new recording waits. (Not while
    /// finalizing: the Trim window would open over the capture and take its keys.)
    fn recording_live(&self) -> bool {
        matches!(
            self.rec,
            Rec::Countdown { .. } | Rec::Starting { .. } | Rec::Active { .. } | Rec::Stopping
        )
    }

    // ----------------------------------------------------------- command routing

    fn handle(&mut self, cmd: Command) {
        if matches!(
            cmd,
            Command::CaptureRegion
                | Command::CaptureWindow
                | Command::CaptureFullscreen
                | Command::CaptureScrolling
                | Command::OcrRegion
                | Command::RepeatLastRegion
        ) {
            timing::point(format_args!("dispatch {cmd:?}"));
        }
        match cmd {
            Command::CaptureRegion => self.begin_overlay(OverlayMode::Capture),
            Command::CaptureRegionDelayed { secs } => self.start_delay(secs),
            Command::DelayCancel => {
                self.delay = None;
                self.delay_fire_at = None;
            }
            Command::CaptureWindow => self.capture_window(),
            Command::CaptureFullscreen => self.capture_fullscreen(),
            Command::CaptureScrolling => {
                if !self.region_hotkey(RegionPurpose::Scrolling) {
                    self.begin_overlay(OverlayMode::SelectRegion(RegionPurpose::Scrolling))
                }
            }
            Command::OcrRegion => {
                if self.shared.ocr.is_none() {
                    let (title, body) = errors::ocr_missing();
                    self.notify(title, body, true);
                } else {
                    self.begin_overlay(OverlayMode::SelectRegion(RegionPurpose::Ocr));
                }
            }
            Command::RepeatLastRegion => self.repeat_last_region(),
            Command::CaptureSelectedText { paragraph } => self.capture_selected_text(paragraph),
            Command::PickColor => {
                self.begin_overlay(OverlayMode::SelectRegion(RegionPurpose::PickColor))
            }
            Command::Record => self.record_command(),
            Command::OpenHistory => self.open_history(),
            Command::OpenSettings => self.open_settings(None),
            Command::OpenSettingsAt(section) => self.open_settings(Some(section)),
            Command::OpenTour => self.open_tour(),
            Command::SaveDiagnostics => self.save_diagnostics(),
            Command::RetryHotkeys => {
                self.hotkeys.retry_now();
                self.tick_hotkeys(true);
            }
            Command::EditItem(id) => {
                // Already open: bring that window up instead of loading it again.
                if let Some(t) = self.editor_title(id) {
                    Self::focus_window(&t);
                } else {
                    workers::edit_item(&self.env(), id)
                }
            }
            Command::OpenEditor(req) => self.open_editor(*req),
            Command::AddToCanvas(id) => workers::add_to_canvas(&self.env(), id),
            Command::PinItem(id) => workers::pin_item(&self.env(), id),
            Command::CaptureDone(out) => self.capture_done(*out),
            Command::RegionChosen {
                purpose,
                rect,
                source,
            } => self.region_chosen(purpose, rect, source),
            Command::Cancelled => {
                self.freeze_cache = None;
            }
            Command::RecordPause => {
                if let Rec::Active { rec, .. } = &self.rec {
                    rec.pause();
                }
            }
            Command::RecordResume => {
                if let Rec::Active { rec, .. } = &self.rec {
                    rec.resume();
                }
            }
            Command::RecordStop => self.record_stop(),
            Command::RecordCancel => self.record_cancel(),
            Command::TrimDone {
                start,
                end,
                as_gif,
                as_mp4,
            } => self.trim_done(start, end, as_gif, as_mp4),
            Command::ScrollStop => {
                if let Some(s) = &self.scroll {
                    s.control.store(SCROLL_STOP, Ordering::Relaxed);
                }
            }
            Command::ScrollCancel => {
                if let Some(s) = &self.scroll {
                    s.control.store(SCROLL_CANCEL, Ordering::Relaxed);
                }
            }
            Command::CopyItemImage(id) => workers::copy_item_image(&self.env(), id),
            Command::CopyItemFiles(ids) => workers::copy_item_files(&self.env(), ids),
            Command::DragItems { hwnd, ids } => self.drag_items(hwnd, &ids),
            Command::CopyItemText(id) => workers::copy_item_text(&self.env(), id),
            Command::RevealItem(id) => workers::reveal_item(&self.env(), id),
            Command::OpenItem(id) => workers::open_item(&self.env(), id),
            Command::PlayItem(id) => {
                self.open_history();
                if let Some(h) = &mut self.history_win {
                    h.s.play(id);
                }
            }
            Command::DeleteItem(id) => workers::delete_item(&self.env(), id),
            Command::StarItem(id, starred) => {
                if let Err(e) = self.shared.history.set_starred(id, starred) {
                    let body = report("set starred", &e, tr!("shell.star.failed.body"));
                    self.notify(tr!("shell.star.failed"), body, true);
                }
                self.invalidate_history();
            }
            Command::Notify { title, body, error } => {
                self.push_toast(ToastKind::Message { title, body, error })
            }
            Command::CheckForUpdates => self.maybe_check_updates(true),
            Command::InstallUpdate => self.install_update(),
            Command::Quit => {
                let forwarded = std::mem::take(&mut self.forwarded_quit);
                self.request_quit(!forwarded);
            }
            Command::UpdateNow if crate::update::store_build() => {
                self.notify(
                    tr!("shell.update.store"),
                    tr!("shell.update.store.body"),
                    false,
                );
            }
            Command::UpdateNow => {
                if self.update_release.is_some() {
                    self.install_update();
                } else if self.shared.config.privacy.check_for_updates {
                    self.install_after_check = true;
                    self.maybe_check_updates(true);
                } else {
                    self.maybe_check_updates(true);
                }
            }
            Command::OpenReleasePage => {
                let url = self
                    .update_release
                    .as_ref()
                    .map(|r| r.url.clone())
                    .unwrap_or_else(|| crate::update::DEFAULT_PAGE.to_string());
                self.pending.push_back(Command::OpenUrl(url));
            }
            Command::TrayClick
                if self
                    .tray_click_quiet_until
                    .is_some_and(|t| Instant::now() < t) =>
            {
                log::debug!("tray click ignored: end of a double click");
            }
            Command::TrayClick => {
                let had_overlay = self.overlay.is_some();
                self.next_overlay_tray = true;
                self.begin_overlay(OverlayMode::Capture);
                self.next_overlay_tray = false;
                if !had_overlay && self.overlay.is_some() {
                    self.tray_overlay_at = Some(Instant::now());
                }
            }
            Command::TrayDoubleClick => self.tray_double_click(),
            #[cfg(feature = "soak")]
            Command::Soak(args) => self.soak(args),
            Command::OpenUrl(url) => {
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    log::warn!("refusing to open non-web URL");
                } else {
                    workers::open_url(&self.env(), url);
                }
            }
        }
    }

    fn invalidate_history(&mut self) {
        if let Some(h) = &mut self.history_win {
            h.s.invalidate();
        }
        // An item deleted (from History or elsewhere) unlinks the windows showing it, so a
        // later save adds a new item instead of writing to a dead id.
        let history = self.shared.history.clone();
        let gone = |id: Option<ItemId>| id.is_some_and(|id| matches!(history.get(id), Ok(None)));
        for e in &mut self.editors {
            if gone(e.s.item()) {
                e.s.forget_item();
            }
        }
        for p in &mut self.pins {
            if gone(p.s.item()) {
                p.s.forget_item();
            }
        }
        self.toasts.retain(|t| !gone(t.item));
        self.touch();
    }

    fn capture_blocked(&mut self) -> bool {
        if self.quitting {
            return true;
        }
        if self.overlay.is_some() || self.window_capture_pending || self.scroll.is_some() {
            return true;
        }
        if self.recording_live() {
            self.notify(
                tr!("shell.busy.recording"),
                tr!("shell.busy.recording.capture"),
                false,
            );
            return true;
        }
        false
    }

    /// Why the editor cannot open right now, if it cannot.
    fn annotate_block_reason(&self) -> Option<&'static str> {
        if self.overlay.is_some() {
            Some(tr!("shell.busy.capture_open"))
        } else if self.scroll.is_some() || self.window_capture_pending {
            Some(tr!("shell.busy.capture"))
        } else if self.recording_live() {
            Some(tr!("shell.busy.recording.edit"))
        } else {
            None
        }
    }

    /// Opens a capture that finished while the overlay slot was taken.
    fn open_queued_annotate(&mut self) {
        if self.queued_annotate.is_none() || self.annotate_block_reason().is_some() {
            return;
        }
        let Some(mode) = self.queued_annotate.take() else {
            return;
        };
        self.open_annotate(mode);
    }

    /// Open a finished capture for annotating: over the frozen screen, or in an Editor
    /// Window when the screen cannot be frozen right now. The capture itself is fine and
    /// must not be dropped over that.
    fn open_annotate(&mut self, mode: OverlayMode) {
        match self.freeze_quiet(false) {
            Ok((frozen, windows)) => self.open_overlay(mode, frozen, windows),
            Err(e) => {
                log::warn!("freeze for the editor failed, using an Editor Window: {e:#}");
                if let OverlayMode::Annotate {
                    base,
                    doc,
                    mode,
                    editing,
                    source,
                } = mode
                {
                    self.open_editor(crate::state::EditorRequest {
                        base,
                        doc,
                        mode,
                        editing,
                        source,
                        name: None,
                        rect: None,
                    });
                }
            }
        }
    }

    fn freeze(&mut self) -> Option<(Frozen, Vec<stinkshot_platform::windows_enum::WinInfo>)> {
        self.freeze_for(false)
    }

    /// `freeze` for a capture that opens in the editor (`editor`), where Cursor as Object
    /// keeps the pointer out of the pixels.
    fn freeze_for(
        &mut self,
        editor: bool,
    ) -> Option<(Frozen, Vec<stinkshot_platform::windows_enum::WinInfo>)> {
        match self.freeze_quiet(editor) {
            Ok(f) => Some(f),
            Err(e) => {
                let body = report("freeze_all", &e, tr!("shell.capture.no_image.body"));
                self.notify(tr!("shell.capture.screen_failed"), body, true);
                None
            }
        }
    }

    /// `freeze_for` without the error toast, for callers with something else to fall back on.
    fn freeze_quiet(
        &mut self,
        editor: bool,
    ) -> anyhow::Result<(Frozen, Vec<stinkshot_platform::windows_enum::WinInfo>)> {
        if let Some(e) = self.early_freeze.take()
            && e.at.elapsed() < EARLY_FREEZE_MAX_AGE
        {
            timing::point(format_args!("freeze: using the start-up freeze"));
            self.quick_overlay = e.quick.map(|q| (q, Instant::now()));
            return Ok((e.frozen, e.windows));
        }
        let t0 = Instant::now();
        let windows = windows_enum::visible_windows();
        let t1 = Instant::now();
        let res = capture::freeze_all(freeze_draws_cursor(editor, &self.shared.config.capture));
        timing::point(format_args!(
            "freeze done: windows {:.1} ms, freeze_all {:.1} ms",
            (t1 - t0).as_secs_f64() * 1000.0,
            t1.elapsed().as_secs_f64() * 1000.0
        ));
        res.map(|f| (f, windows))
    }

    fn open_overlay(
        &mut self,
        mode: OverlayMode,
        frozen: Frozen,
        windows: Vec<stinkshot_platform::windows_enum::WinInfo>,
    ) {
        // Occlusion stack for hover snapping, taken right after the freeze (same frame).
        let layers = if matches!(mode, OverlayMode::Annotate { .. }) {
            Vec::new()
        } else {
            windows_enum::layers()
        };
        let req = OverlayRequest {
            mode,
            frozen,
            windows,
            layers,
            notice: self.next_overlay_notice.take(),
            from_tray_click: std::mem::take(&mut self.next_overlay_tray),
        };
        self.tray_overlay_at = None;
        self.overlay = Some(Slot::new(Overlay::new(req, &self.shared)));
        timing::point(format_args!("overlay constructed (layers + Overlay::new)"));
        self.overlays_opened += 1;
        if let Some((device, n)) = &self.test_gpu_loss
            && *n == self.overlays_opened
        {
            // The overlay paints later in this pass, on the destroyed device.
            log::warn!("test: destroying the GPU device before overlay {n} paints");
            device.destroy();
        }
        self.touch();
    }

    fn begin_overlay(&mut self, mode: OverlayMode) {
        if self.capture_blocked() {
            return;
        }
        let editor = matches!(mode, OverlayMode::Capture);
        let Some((frozen, windows)) = self.freeze_for(editor) else {
            return;
        };
        self.freeze_cache =
            matches!(mode, OverlayMode::SelectRegion(RegionPurpose::Ocr)).then(|| frozen.clone());
        self.open_overlay(mode, frozen, windows);
    }

    fn capture_window(&mut self) {
        if self.capture_blocked() {
            return;
        }
        let Some(win) = capture_ops::target_window() else {
            self.notify(
                tr!("shell.capture.no_window"),
                tr!("shell.capture.no_window.body"),
                true,
            );
            return;
        };
        let Some((frozen, windows)) = self.freeze() else {
            return;
        };
        self.window_capture_pending = true;
        workers::capture_window(&self.env(), frozen, windows, win);
    }

    fn capture_fullscreen(&mut self) {
        if self.capture_blocked() {
            return;
        }
        if !self.shared.config.capture.open_editor_after_capture {
            self.capture_fullscreen_quick();
            return;
        }
        let Some((frozen, windows)) = self.freeze_for(true) else {
            return;
        };
        let mut source = capture_ops::target_from(&windows)
            .map(|w| capture_ops::source_of(&w))
            .unwrap_or_default();
        let mon = capture_ops::monitor_rect_at(frozen.cursor, frozen.bounds);
        source.scale = Some(capture_ops::scale_at(mon));
        let base = capture_ops::crop_frozen(&frozen, mon);
        if base.width == 0 || base.height == 0 {
            self.notify(
                tr!("shell.capture.screen_failed"),
                tr!("shell.capture.no_monitor.body"),
                true,
            );
            return;
        }
        let mut doc = Doc::new(base.width, base.height);
        if self.shared.config.capture.cursor_object {
            capture_ops::add_cursor_object(&mut doc, &frozen, mon);
        }
        self.open_overlay(
            OverlayMode::Annotate {
                base,
                doc,
                mode: "fullscreen",
                editing: None,
                source,
            },
            frozen,
            windows,
        );
    }

    /// Full-screen capture with the editor off: no overlay needs the whole desktop, so only
    /// the monitor under the cursor is read back.
    fn capture_fullscreen_quick(&mut self) {
        let t0 = Instant::now();
        let windows = windows_enum::visible_windows();
        let cursor = stinkshot_platform::input::cursor_pos();
        let mon =
            capture_ops::monitor_rect_at(cursor, stinkshot_platform::monitors::virtual_bounds());
        let res = capture::freeze_rect(mon, self.shared.config.capture.include_cursor);
        timing::point(format_args!(
            "freeze done: monitor {}x{} in {:.1} ms",
            mon.w,
            mon.h,
            t0.elapsed().as_secs_f64() * 1000.0
        ));
        let base = match res {
            Ok(img) => img,
            Err(e) => {
                let body = report("freeze_rect", &e, tr!("shell.capture.no_image.body"));
                self.notify(tr!("shell.capture.screen_failed"), body, true);
                return;
            }
        };
        let source = capture_ops::target_from(&windows)
            .map(|w| capture_ops::source_of(&w))
            .unwrap_or_default();
        self.finish_quick(base, mon, source, "fullscreen");
    }

    fn repeat_last_region(&mut self) {
        if self.capture_blocked() {
            return;
        }
        let Some(rect) = self.shared.config.capture.last_region else {
            // No toast over the frozen screen: the overlay says it inline.
            self.next_overlay_notice = Some(tr!("shell.notice.no_last_region"));
            self.begin_overlay(OverlayMode::Capture);
            self.next_overlay_notice = None;
            return;
        };
        let Some((frozen, windows)) = self.freeze() else {
            return;
        };
        let img = capture_ops::crop_frozen(&frozen, rect);
        let monitors: Vec<stinkshot_core::PxRect> = stinkshot_platform::monitors::list()
            .iter()
            .map(|m| m.rect)
            .collect();
        // Also when only part of it is gone (a monitor was unplugged or moved since).
        let off = !monitors.is_empty() && !capture_ops::on_monitors(rect, &monitors);
        if img.width == 0 || img.height == 0 || off {
            self.next_overlay_notice = Some(tr!("shell.notice.last_region_off_screen"));
            self.open_overlay(OverlayMode::Capture, frozen, windows);
            return;
        }
        let source = capture_ops::source_for_rect(&windows, rect);
        let doc = Doc::new(img.width, img.height);
        let out = CaptureOutput {
            base: img.clone(),
            doc,
            flattened: img,
            unframed: None,
            rect,
            action: FinishAction::Copy,
            source,
            mode: "region",
            editing: None,
        };
        self.capture_done(out);
    }

    /// Capture Selected Text: a worker asks UI Automation where the selection is, then
    /// `capture_text_rect` takes that area. Nothing is sent to the app and its selection and
    /// the clipboard stay as they are.
    fn capture_selected_text(&mut self, paragraph: bool) {
        if self.capture_blocked() {
            return;
        }
        // After a tray click the focus is gone from the app: search its window instead.
        let fallback = capture_ops::target_window().map(|w| w.hwnd);
        self.window_capture_pending = true;
        workers::find_selected_text(&self.env(), fallback, paragraph);
    }

    /// Captures the selection's rect like a region: into the editor when Open Editor After
    /// Capture is on, otherwise finished right away.
    fn capture_text_rect(&mut self, rect: PxRect) {
        if self.capture_blocked() {
            return;
        }
        if self.shared.config.capture.open_editor_after_capture {
            let Some((frozen, windows)) = self.freeze() else {
                return;
            };
            let base = capture_ops::crop_frozen(&frozen, rect);
            if base.width == 0 || base.height == 0 {
                self.notify(
                    tr!("shell.selected_text.none"),
                    tr!("shell.selected_text.none.body"),
                    false,
                );
                return;
            }
            let source = capture_ops::source_for_rect(&windows, rect);
            let doc = Doc::new(base.width, base.height);
            self.open_overlay(
                OverlayMode::Annotate {
                    base,
                    doc,
                    mode: "text",
                    editing: None,
                    source,
                },
                frozen,
                windows,
            );
            return;
        }
        let windows = windows_enum::visible_windows();
        let base = match capture::freeze_rect(rect, self.shared.config.capture.include_cursor) {
            Ok(img) if img.width > 0 && img.height > 0 => img,
            Ok(_) => {
                self.notify(
                    tr!("shell.selected_text.none"),
                    tr!("shell.selected_text.none.body"),
                    false,
                );
                return;
            }
            Err(e) => {
                let body = report("freeze_rect", &e, tr!("shell.capture.no_image.body"));
                self.notify(tr!("shell.capture.screen_failed"), body, true);
                return;
            }
        };
        let source = capture_ops::source_for_rect(&windows, rect);
        self.finish_quick(base, rect, source, "text");
    }

    fn capture_done(&mut self, out: CaptureOutput) {
        self.freeze_cache = None;
        if out.mode == "region" && out.editing.is_none() {
            self.shared.config.capture.last_region = Some(out.rect);
            self.shared.config_dirty = true;
        }
        workers::finish_capture(&self.env(), out);
    }

    /// Window / full-screen capture with the editor off: finish it like an overlay Enter
    /// would, but with the clipboard per config. The toast's Edit reopens it.
    fn finish_quick(&mut self, base: Rgba, rect: PxRect, source: SourceInfo, mode: &'static str) {
        let doc = Doc::new(base.width, base.height);
        let out = CaptureOutput {
            // Nothing is drawn on a quick capture, so the unannotated base is never read (it
            // only feeds the re-edit sidecar, which needs shapes): skip a full-size copy.
            base: Rgba::new(0, 0),
            flattened: base,
            unframed: None,
            doc,
            rect,
            action: FinishAction::Quick,
            source,
            mode,
            editing: None,
        };
        self.capture_done(out);
    }

    /// Tray double click: History. The first click of the pair already opened the region
    /// overlay; drop it if nothing was selected yet (the overlay itself handles a second
    /// click that lands on it instead of on the tray icon).
    fn tray_double_click(&mut self) {
        let fresh = self
            .tray_overlay_at
            .is_some_and(|t| t.elapsed() < TRAY_DOUBLE_CLICK_GRACE);
        if fresh && self.overlay.as_ref().is_some_and(|o| o.s.is_untouched()) {
            self.overlay = None;
            self.freeze_cache = None;
            self.touch();
        }
        self.tray_overlay_at = None;
        self.tray_click_quiet_until = Some(Instant::now() + TRAY_CLICK_QUIET);
        self.open_history();
    }

    fn open_history(&mut self) {
        if self.history_win.is_some() {
            Self::focus_window("Stinkshot History");
            return;
        }
        self.history_win = Some(Slot::new(HistoryWindow::new(&self.shared)));
        self.touch();
    }

    fn save_diagnostics(&mut self) {
        match crate::diagnostics::save(&self.shared.config) {
            Ok(path) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if let Err(e) = stinkshot_platform::system::reveal_in_explorer(&path) {
                    log::debug!("show diagnostics file: {e:#}");
                }
                self.notify(
                    tr!("shell.diagnostics.saved"),
                    tr!("shell.diagnostics.saved.body").replace("{name}", &name),
                    false,
                );
            }
            Err(e) => {
                let body = report(
                    "saving diagnostics",
                    &e,
                    tr!("shell.diagnostics.failed.body"),
                );
                self.notify(tr!("shell.diagnostics.failed"), body, true);
            }
        }
    }

    fn open_tour(&mut self) {
        if let Some(t) = &self.tour {
            // By its window handle: the title is translated.
            if let Some((h, _)) = t.st.icon {
                window_util::force_foreground(h);
            }
            return;
        }
        self.tour = Some(Slot::new(crate::tour::TourWindow::new()));
        self.touch();
    }

    fn open_settings(&mut self, section: Option<crate::settings_ui::Section>) {
        if let Some(s) = &mut self.settings {
            if let Some(sec) = section {
                s.s.show_section(sec);
                self.touch();
            }
            Self::focus_window("Stinkshot Settings");
            return;
        }
        // A key another program held may be free by now: check before showing it as taken.
        self.hotkeys.retry_now();
        self.tick_hotkeys(false);
        let mut w = SettingsWindow::new(&self.shared);
        w.set_hotkey_errors(self.hotkey_errors.clone());
        w.set_snip_status(self.hotkeys.snip_status());
        if let Some(sec) = section {
            w.show_section(sec);
        }
        self.settings = Some(Slot::new(w));
        self.touch();
    }

    /// The wgpu device is gone (`gpu.rs`): no surface can paint again, and egui-wgpu panics
    /// on the next mesh upload. Hand over to a fresh instance before this frame paints.
    fn restart_after_gpu_loss(&mut self) -> ! {
        if let Rec::Active { .. } = &self.rec
            && let Rec::Active { rec, .. } = std::mem::replace(&mut self.rec, Rec::Idle)
            && let Err(e) = rec.stop()
        {
            // The recorder does not use wgpu; finish its file so the recording is kept.
            log::warn!("stop before restart failed: {e:#}");
        }
        self.hotkeys.shutdown();
        self.tray = None;
        // Saves, exports and a recording's stop worker must not be cut off by the exit.
        wait_for_jobs(GPU_RESTART_GRACE);
        exit_after_failure(crate::gpu::relaunch("GPU device loss"));
    }

    fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        log::info!("quitting");
        match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Active { rec, .. } => {
                // The frame and HUD go now: the file can take seconds to finish, and a frozen
                // HUD with a dead Stop button would look like a hung recording.
                self.record_frame = None;
                self.record_hud = None;
                // Finish the file and save it to history untrimmed, so a recording in
                // progress is not lost. The window closes only once this (and every other
                // tracked job) is done, see `finish_quit`. If it does not get that far, the
                // next start picks the file up (`workers::recover_recordings`).
                let in_flight = workers::InFlight::begin();
                let env = self.env();
                std::thread::spawn(move || {
                    let _in_flight = in_flight;
                    match rec.stop() {
                        Ok(res) => {
                            if let Err(e) = workers::keep_raw_recording(&env, &res.path) {
                                log::warn!("keeping the recording on quit failed: {e:#}");
                            }
                        }
                        Err(e) => log::warn!("stop on quit failed: {e:#}"),
                    }
                });
            }
            // Still in the Trim window with no choice made: keep it untrimmed.
            Rec::Trim {
                source,
                done_issued: false,
                ..
            } if !self.exporting => {
                let in_flight = workers::InFlight::begin();
                let env = self.env();
                std::thread::spawn(move || {
                    let _in_flight = in_flight;
                    if let Err(e) = workers::keep_raw_recording(&env, &source) {
                        log::warn!("keeping the recording on quit failed: {e:#}");
                    }
                });
            }
            // A recording that has not begun must not begin under the exit.
            Rec::Countdown { pending, prep, .. } => {
                self.countdown = None;
                match prep {
                    Prep::Ready(rec) => workers::cancel_recorder(&self.env(), *rec),
                    // Cancelled when it arrives (`recorder_started`).
                    Prep::Waiting => {
                        self.rec = Rec::Starting {
                            pending,
                            cancel: true,
                        }
                    }
                }
            }
            Rec::Starting { pending, .. } => {
                self.rec = Rec::Starting {
                    pending,
                    cancel: true,
                }
            }
            other => self.rec = other,
        }
        if let Some(s) = &self.scroll {
            s.control.store(SCROLL_CANCEL, Ordering::Relaxed);
        }
        self.hotkeys.shutdown();
        self.tray = None;
        self.quit_deadline = Some(Instant::now() + QUIT_GRACE);
        self.ctx.request_repaint();
    }

    /// Closes the app once recordings, exports and saves in flight have finished (or the
    /// grace period ran out), so the process does not exit under them.
    fn finish_quit(&mut self) {
        let Some(deadline) = self.quit_deadline else {
            return;
        };
        let busy = workers::jobs_in_flight();
        if busy == 0 || Instant::now() >= deadline {
            if busy > 0 {
                log::warn!("quitting with {busy} job(s) still running");
            }
            self.quit_deadline = None;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    // ------------------------------------------------------- region follow-ups

    /// Wheel sink for a scrolling capture starting now (`soak` builds can redirect it).
    #[cfg(not(feature = "soak"))]
    fn next_wheel(&mut self) -> workers::Wheel {
        workers::Wheel::Input
    }

    fn region_chosen(&mut self, purpose: RegionPurpose, rect: PxRect, source: SourceInfo) {
        match purpose {
            // The picker copies inside the overlay and never chooses a region.
            RegionPurpose::PickColor => {}
            RegionPurpose::Ocr => {
                let cached = self.freeze_cache.take();
                match cached {
                    Some(f) => {
                        let img = capture_ops::crop_frozen(&f, rect);
                        if img.width == 0 || img.height == 0 {
                            self.notify(tr!("shell.ocr.no_text"), tr!("shell.ocr.empty"), false);
                        } else {
                            workers::ocr_image(&self.env(), img);
                        }
                    }
                    None => self.notify(
                        tr!("shell.selection.lost"),
                        tr!("shell.selection.lost.body"),
                        true,
                    ),
                }
            }
            RegionPurpose::Scrolling => {
                // One wheel notch scrolls about 100-120 logical px and frames must overlap
                // to be matched, so a shorter band can never stitch past its first frame.
                let scale = stinkshot_platform::monitors::list()
                    .iter()
                    .find(|m| {
                        m.rect.contains(stinkshot_core::PxPoint {
                            x: rect.x + rect.w / 2,
                            y: rect.y + rect.h / 2,
                        })
                    })
                    .map_or(1.0, |m| m.scale.max(0.1));
                if rect.w < 16 || (rect.h as f32) < SCROLL_MIN_HEIGHT_PT * scale {
                    self.notify(
                        tr!("shell.selection.too_small"),
                        tr!("shell.selection.too_small.scroll"),
                        false,
                    );
                    return;
                }
                let control = Arc::new(AtomicU8::new(SCROLL_RUN));
                self.scroll = Some(ScrollFlow {
                    control: control.clone(),
                });
                self.scroll_hud = Some(Slot::new(ScrollHud::new(rect)));
                workers::scroll_capture(&self.env(), rect, source, control, self.next_wheel());
                self.touch();
            }
            RegionPurpose::Record => {
                // Captures work while the last recording finalizes or sits in Trim (see
                // `recording_live`), but a new recording would replace it unsaved.
                if !matches!(self.rec, Rec::Idle) {
                    self.notify(
                        tr!("shell.busy.recording"),
                        tr!("shell.busy.recording.record"),
                        false,
                    );
                    return;
                }
                let min = stinkshot_record::MIN_RECORD_SIDE;
                if rect.w < min || rect.h < min {
                    self.notify(
                        tr!("shell.selection.too_small"),
                        tr!("shell.selection.too_small.record"),
                        false,
                    );
                    return;
                }
                let pending = PendingRecord { rect };
                let secs = self.shared.config.recording.countdown_seconds;
                if secs > 0 {
                    // The recorder opens its devices while the countdown runs and begins
                    // the moment the countdown window is gone.
                    let Some(opts) = self.record_options(&pending) else {
                        return;
                    };
                    self.countdown = Some(Slot::new(Countdown::new(secs, rect)));
                    self.rec = Rec::Countdown {
                        pending,
                        prep: Prep::Waiting,
                        begin_at: None,
                    };
                    workers::prepare_recorder(&self.env(), opts);
                    self.touch();
                } else {
                    self.begin_recording(pending);
                }
            }
        }
    }

    // ------------------------------------------------------------------ recording

    /// The Record or Scrolling command while the capture overlay has a region selected:
    /// that region is recorded or scroll-captured, like the action bar's buttons.
    fn region_hotkey(&mut self, purpose: RegionPurpose) -> bool {
        let taken = self
            .overlay
            .as_mut()
            .is_some_and(|o| o.s.region_hotkey(purpose));
        if taken {
            self.touch();
        }
        taken
    }

    /// Hotkey/CLI/tray "record": start selecting, or stop/cancel the running one.
    fn record_command(&mut self) {
        match &self.rec {
            Rec::Idle => {
                if self.region_hotkey(RegionPurpose::Record)
                    || self.overlay.is_some()
                    || self.window_capture_pending
                    || self.scroll.is_some()
                {
                    return;
                }
                self.begin_overlay(OverlayMode::SelectRegion(RegionPurpose::Record));
            }
            Rec::Countdown { .. } => self.record_cancel(),
            Rec::Active { .. } => self.record_stop(),
            _ => self.notify(
                tr!("shell.busy.recording"),
                tr!("shell.busy.recording.record"),
                false,
            ),
        }
    }

    /// Start recording right away (no countdown).
    fn begin_recording(&mut self, pending: PendingRecord) {
        let Some(opts) = self.record_options(&pending) else {
            return;
        };
        self.rec = Rec::Starting {
            pending,
            cancel: false,
        };
        workers::start_recorder(&self.env(), opts);
    }

    /// Recorder options for `pending` from the settings; None (after telling the user) when
    /// there is nowhere to write the recording.
    fn record_options(&mut self, pending: &PendingRecord) -> Option<RecordOptions> {
        let rc = self.shared.config.recording.clone();
        let output = match workers::temp_recording_path(&self.shared.history) {
            Ok(p) => p,
            Err(e) => {
                let body = report(
                    "temp recording path",
                    &e,
                    tr!("shell.record.temp_failed.body"),
                );
                self.notify(tr!("shell.record.start_failed"), body, true);
                self.rec = Rec::Idle;
                return None;
            }
        };
        Some(RecordOptions {
            region: pending.rect,
            output,
            fps: record_fps(&rc),
            bitrate_kbps: rc.bitrate_kbps.max(500),
            system_audio: rc.system_audio,
            microphone: rc.microphone,
            mic_device: (!rc.mic_device.is_empty()).then(|| rc.mic_device.clone()),
            webcam: rc.webcam.then(|| WebcamOptions {
                device: (!rc.webcam_device.is_empty()).then(|| rc.webcam_device.clone()),
                diameter: rc.webcam_diameter.clamp(64, 480),
                corner: Corner::BottomRight,
            }),
            show_clicks: rc.show_clicks,
            show_keys: rc.show_keys,
            include_cursor: self.shared.config.capture.include_cursor,
            accent: self.shared.accent,
        })
    }

    fn record_summary(&self, fps: u32) -> String {
        record_summary(&self.shared.config.recording, fps)
    }

    fn record_stop(&mut self) {
        if !matches!(self.rec, Rec::Active { .. }) {
            return;
        }
        if let Rec::Active { rec, .. } = std::mem::replace(&mut self.rec, Rec::Idle) {
            self.record_frame = None;
            self.record_hud = None;
            self.rec = Rec::Stopping;
            workers::stop_recorder(&self.env(), *rec);
            self.touch();
        }
    }

    fn record_cancel(&mut self) {
        match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Countdown { pending, prep, .. } => {
                self.countdown = None;
                match prep {
                    // Nothing was written yet: cancelling deletes the empty file.
                    Prep::Ready(rec) => workers::cancel_recorder(&self.env(), *rec),
                    // Still opening: cancelled when it arrives (`recorder_started`).
                    Prep::Waiting => {
                        self.rec = Rec::Starting {
                            pending,
                            cancel: true,
                        }
                    }
                }
                self.touch();
            }
            Rec::Starting { pending, .. } => {
                self.rec = Rec::Starting {
                    pending,
                    cancel: true,
                };
            }
            Rec::Active { rec, .. } => {
                self.record_frame = None;
                self.record_hud = None;
                workers::cancel_recorder(&self.env(), *rec);
                self.touch();
            }
            Rec::Trim { source, .. } => {
                // The Trim window's Discard: drop the raw recording. The window goes first so
                // its preview readers start letting go of the file.
                self.trim = None;
                workers::remove_recording(&source);
                self.touch();
            }
            other => self.rec = other,
        }
    }

    fn trim_done(&mut self, start: Duration, end: Duration, as_gif: bool, as_mp4: bool) {
        let Rec::Trim {
            source,
            done_issued,
        } = &mut self.rec
        else {
            return;
        };
        let source = source.clone();
        *done_issued = true;
        if !as_gif && !as_mp4 {
            self.rec = Rec::Idle;
            self.trim = None;
            workers::remove_recording(&source);
            self.touch();
            return;
        }
        // One format picked: once saved, it is the Trim window's primary choice next time.
        self.export_format = (as_gif != as_mp4).then_some(if as_gif {
            VideoFormat::Gif
        } else {
            VideoFormat::Mp4
        });
        self.exporting = true;
        if let Some(t) = &mut self.trim {
            t.s.set_progress(Some(0.0));
        }
        workers::export_recording(&self.env(), source, start, end, as_gif, as_mp4);
    }

    /// After an export that wrote nothing: put the trim window back in its idle state (reopening
    /// it if the user had closed it) so the raw recording can be saved again. False when the
    /// raw file is gone or cannot be read.
    fn keep_trim_for_retry(&mut self) -> bool {
        let Rec::Trim {
            source,
            done_issued,
        } = &mut self.rec
        else {
            return false;
        };
        if !source.exists() {
            return false;
        }
        *done_issued = false;
        if let Some(t) = &mut self.trim {
            t.s.set_progress(None);
            return true;
        }
        match stinkshot_record::probe(source) {
            Ok(info) => {
                self.trim = Some(Slot::new(TrimWindow::new(source.clone(), info)));
                true
            }
            Err(e) => {
                log::warn!("reopen trim window for {}: {e:#}", source.display());
                false
            }
        }
    }

    /// Region After Delay: start (or restart) the countdown.
    fn start_delay(&mut self, secs: Option<u32>) {
        // Refused now, like the other captures, not after a countdown that ends in nothing.
        if self.capture_blocked() {
            return;
        }
        let secs = secs
            .unwrap_or(self.shared.config.capture.delay_seconds)
            .clamp(1, 30);
        // A freeze taken at start-up shows the screen before the wait: never use it.
        self.early_freeze = None;
        self.delay = Some(Slot::new(Countdown::delayed_capture(
            secs,
            crate::toast::ui_common::area_under_cursor(),
        )));
        self.delay_fire_at = None;
        self.touch();
    }

    /// Region After Delay: close the countdown when it ends, then open the overlay.
    fn tick_delay(&mut self) {
        if self.delay.as_ref().is_some_and(|d| d.s.finished()) {
            self.delay = None;
            self.delay_fire_at = Some(Instant::now() + DELAY_CLOSE_GAP);
            self.touch();
        }
        match self.delay_fire_at {
            Some(at) if Instant::now() >= at => {
                self.delay_fire_at = None;
                self.begin_overlay(OverlayMode::Capture);
            }
            Some(at) => wake::wake_after(at.saturating_duration_since(Instant::now())),
            None if self.delay.is_some() => wake::wake_after(Duration::from_millis(100)),
            None => {}
        }
    }

    fn tick_recording(&mut self) {
        self.tick_delay();
        // Countdown -> close it -> begin.
        if let Rec::Countdown { begin_at, .. } = &mut self.rec
            && begin_at.is_none()
        {
            let done = self
                .countdown
                .as_ref()
                .map(|c| c.s.finished())
                .unwrap_or(true);
            if done {
                self.countdown = None;
                // A countdown hidden from captures cannot be in the recording; otherwise
                // give its window time to leave the screen (the recorder then waits for a
                // picture captured after `begin`).
                let gap = if self.shared.config.general.hide_from_captures {
                    Duration::ZERO
                } else {
                    DELAY_CLOSE_GAP
                };
                *begin_at = Some(Instant::now() + gap);
                self.touch();
            } else {
                wake::wake_after(Duration::from_millis(100));
            }
        }
        if let Rec::Countdown {
            begin_at: Some(at), ..
        } = &self.rec
        {
            let at = *at;
            if Instant::now() < at {
                wake::wake_after(at.saturating_duration_since(Instant::now()));
            } else if let Rec::Countdown { pending, prep, .. } =
                std::mem::replace(&mut self.rec, Rec::Idle)
            {
                match prep {
                    Prep::Ready(rec) => self.activate_recording(*rec, pending),
                    // Still opening: it begins when it arrives (`recorder_started`).
                    Prep::Waiting => {
                        self.rec = Rec::Starting {
                            pending,
                            cancel: false,
                        }
                    }
                }
            }
        }
        // Live recorder: status, toggles.
        let mut stop_with_error: Option<String> = None;
        let mut mic_failed: Option<String> = None;
        let mut disk_low = false;
        if let Rec::Active { rec, .. } = &mut self.rec {
            let status = rec.status();
            if let Some(err) = status.error.clone() {
                stop_with_error = Some(err);
            } else {
                disk_low = rec.low_disk();
            }
            if let Some(hud) = &mut self.record_hud {
                hud.s.update_status(status);
                if let Some(t) = hud.s.take_toggle_changes() {
                    if t.mic && !rec.mic_open() {
                        let rc = &self.shared.config.recording;
                        let dev = (!rc.mic_device.is_empty()).then(|| rc.mic_device.clone());
                        if let Err(e) = rec.start_mic(dev) {
                            log::warn!("microphone mid-recording: {e:#}");
                            hud.s.set_mic_off();
                            mic_failed = Some(format!("{e:#}"));
                        }
                    }
                    rec.set_mic_muted(!t.mic);
                    rec.set_system_muted(!t.system);
                    rec.set_webcam_visible(t.webcam);
                    // The HUD's one switch covers the overlays Settings turned on; with none
                    // turned on there, it shows both.
                    let rc = &self.shared.config.recording;
                    let any = rc.show_clicks || rc.show_keys;
                    rec.set_overlays(
                        t.overlays && (rc.show_clicks || !any),
                        t.overlays && (rc.show_keys || !any),
                    );
                }
            }
            wake::wake_after(Duration::from_millis(200));
        }
        if let Some(err) = mic_failed {
            let body = report_str("microphone", &err, tr!("shell.record.mic_failed.body"));
            self.notify(tr!("shell.record.mic_failed"), body, true);
        }
        if let Some(err) = stop_with_error {
            let body = report_str_with(
                "recorder reported an error",
                &err,
                tr!("shell.record.problem.body"),
                tr!("shell.record.problem.tail"),
            );
            self.notify(tr!("shell.record.problem"), body, true);
            self.record_stop();
        }
        // Stop while there is still room to finish the file.
        if disk_low {
            log::warn!("recording stopped: the output disk is almost full");
            self.notify(
                tr!("shell.record.disk_low"),
                tr!("shell.record.disk_low.body"),
                true,
            );
            self.record_stop();
        }
        // Trim window closed without a choice: keep the untrimmed recording.
        if self.trim_closed_by_user {
            self.trim_closed_by_user = false;
            if let Rec::Trim {
                source,
                done_issued: false,
            } = &self.rec
                && !self.exporting
            {
                let source = source.clone();
                // The format saved last (MP4 until a GIF is saved).
                let gif = self.shared.config.recording.last_format == VideoFormat::Gif;
                self.exporting = true;
                workers::export_recording(
                    &self.env(),
                    source,
                    Duration::ZERO,
                    Duration::ZERO,
                    gif,
                    !gif,
                );
            }
        }
    }

    // ------------------------------------------------------------------- workers

    fn handle_worker_msg(&mut self, msg: WorkerMsg) {
        match msg {
            WorkerMsg::Cmd(cmd) => self.pending.push_back(cmd),
            WorkerMsg::HistoryChanged => self.invalidate_history(),
            WorkerMsg::CaptureSaved(saved) => self.capture_saved(*saved),
            WorkerMsg::WindowCaptured {
                frozen,
                windows,
                result,
            } => {
                self.window_capture_pending = false;
                match result {
                    Ok((base, source)) if !self.shared.config.capture.open_editor_after_capture => {
                        let rect = PxRect::new(0, 0, base.width as i32, base.height as i32);
                        self.finish_quick(base, rect, source, "window");
                    }
                    Ok((base, source)) => {
                        let doc = Doc::new(base.width, base.height);
                        let mode = OverlayMode::Annotate {
                            base,
                            doc,
                            mode: "window",
                            editing: None,
                            source,
                        };
                        if self.overlay.is_some() || self.recording_live() {
                            self.queued_annotate = Some(mode);
                        } else {
                            self.open_overlay(mode, frozen, windows);
                        }
                    }
                    Err(e) => {
                        let body =
                            report_str("window capture", &e, tr!("shell.error.window_capture"));
                        self.notify(tr!("shell.capture.window_failed"), body, true)
                    }
                }
            }
            WorkerMsg::SelectedText(result) => {
                self.window_capture_pending = false;
                match result {
                    Ok(Some(rect)) => self.capture_text_rect(rect),
                    Ok(None) => self.notify(
                        tr!("shell.selected_text.none"),
                        tr!("shell.selected_text.none.body"),
                        false,
                    ),
                    Err(e) if stinkshot_platform::is_unsupported_text(&e) => {
                        let body = report_str("selected text", &e, "");
                        self.notify(tr!("shell.unsupported"), body, true);
                    }
                    Err(e) => {
                        log::warn!("selected text: {e}");
                        self.notify(
                            tr!("shell.selected_text.none"),
                            tr!("shell.selected_text.none.body"),
                            false,
                        );
                    }
                }
            }
            WorkerMsg::WindowCaptureFailed(e) => {
                self.window_capture_pending = false;
                let body = report_str("window capture", &e, tr!("shell.error.window_capture"));
                self.notify(tr!("shell.capture.window_failed"), body, true);
            }
            WorkerMsg::OpenAnnotate {
                base,
                doc,
                mode,
                editing,
                source,
                name,
                path,
            } => {
                let editing = editing.filter(|_| self.in_history(&path));
                // Re-edits open in an Editor Window: nothing freezes, so this works during
                // a recording or a scroll capture and beside an open overlay (#5).
                self.open_editor(crate::state::EditorRequest {
                    base,
                    doc,
                    mode,
                    editing,
                    source,
                    name,
                    rect: None,
                });
            }
            WorkerMsg::CanvasPicture(img) => self.add_to_canvas(img),
            WorkerMsg::PinReady {
                image,
                title,
                item,
                path,
            } => {
                let item = self.in_history(&path).then_some(item);
                self.add_pin(image, title, item, None)
            }
            WorkerMsg::ScrollProgress {
                frames,
                width,
                height,
            } => {
                if let Some(h) = &mut self.scroll_hud {
                    h.s.update(frames, width, height);
                }
                self.touch();
            }
            WorkerMsg::ScrollDone {
                result,
                cancelled,
                partial,
                capture_error,
                source,
            } => {
                self.scroll = None;
                self.scroll_hud = None;
                self.touch();
                #[cfg(feature = "soak")]
                let quick = std::mem::take(&mut self.soak.quick_scroll);
                #[cfg(not(feature = "soak"))]
                let quick = false;
                if cancelled {
                    return;
                }
                match result {
                    Ok(img) if quick => {
                        let rect = PxRect::new(0, 0, img.width as i32, img.height as i32);
                        self.finish_quick(img, rect, source, "scrolling");
                    }
                    Ok(img) => {
                        if partial {
                            let body = if capture_error {
                                tr!("shell.scroll.stopped.error")
                            } else {
                                tr!("shell.scroll.stopped.body")
                            };
                            self.notify(tr!("shell.scroll.stopped"), body, false);
                        }
                        let doc = Doc::new(img.width, img.height);
                        let mode = OverlayMode::Annotate {
                            base: img,
                            doc,
                            mode: "scrolling",
                            editing: None,
                            source,
                        };
                        if self.overlay.is_some() || self.recording_live() {
                            self.queued_annotate = Some(mode);
                        } else {
                            self.open_annotate(mode);
                        }
                    }
                    Err(e) => {
                        let body =
                            report_str("scrolling capture", &e, tr!("shell.scroll.failed.body"));
                        self.notify(tr!("shell.scroll.failed"), body, true)
                    }
                }
            }
            WorkerMsg::RecorderStarted(result) => self.recorder_started(result),
            WorkerMsg::RecordStopped(result) => {
                match (std::mem::replace(&mut self.rec, Rec::Idle), result) {
                    (Rec::Stopping, Ok((res, info))) => {
                        log::info!(
                            "recording stopped: {} ({:?}, {})",
                            res.path.display(),
                            res.duration,
                            res.encoder
                        );
                        self.trim = Some(Slot::new(TrimWindow::new(res.path.clone(), info)));
                        self.rec = Rec::Trim {
                            source: res.path,
                            done_issued: false,
                        };
                        self.touch();
                    }
                    (_, Err(e)) => {
                        let body =
                            report_str("recorder stop", &e, tr!("shell.record.finish_failed.body"));
                        self.notify(tr!("shell.record.finish_failed"), body, true)
                    }
                    (other, Ok(_)) => self.rec = other,
                }
            }
            WorkerMsg::ExportProgress(p) => {
                if let Some(t) = &mut self.trim {
                    t.s.set_progress(Some(p));
                }
                self.touch();
            }
            WorkerMsg::Exported(x) => self.exported(*x),
            WorkerMsg::UpdateChecked(result) => self.update_checked(result),
            WorkerMsg::UpdateProgress(percent) => {
                if let crate::state::UpdateState::Downloading { percent: p, .. } =
                    &mut self.shared.update
                {
                    *p = percent;
                }
            }
            WorkerMsg::UpdateDownloaded(result) => self.update_downloaded(result),
            WorkerMsg::InstallerExited(code) => self.installer_exited(code),
            WorkerMsg::HistoryFolderRetried { folder, history } => {
                self.history_folder_retried(folder, history)
            }
            WorkerMsg::DiscardAnswer { then, yes } => {
                self.discard_asking = false;
                if yes {
                    match then {
                        AfterDiscard::Quit => self.quit(),
                        AfterDiscard::InstallUpdate => self.install_update_confirmed(true),
                    }
                }
            }
        }
    }

    fn recorder_started(&mut self, result: Result<Recorder, String>) {
        let (pending, cancel) = match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Starting { pending, cancel } => (pending, cancel),
            // Opened during the countdown: it begins once the countdown has closed.
            Rec::Countdown {
                pending,
                prep: Prep::Waiting,
                begin_at,
            } => {
                match result {
                    Ok(rec) => {
                        self.rec = Rec::Countdown {
                            pending,
                            prep: Prep::Ready(Box::new(rec)),
                            begin_at,
                        };
                        // `tick_recording` may be waiting for it already.
                        self.touch();
                    }
                    Err(e) => {
                        // No point counting down to a recording that cannot start.
                        self.countdown = None;
                        let body =
                            report_str("recorder start", &e, tr!("shell.record.start_failed.body"));
                        self.notify(tr!("shell.record.start_failed"), body, true);
                        self.touch();
                    }
                }
                return;
            }
            other => {
                self.rec = other;
                if let Ok(rec) = result {
                    workers::cancel_recorder(&self.env(), rec);
                }
                return;
            }
        };
        match result {
            Ok(rec) if cancel => workers::cancel_recorder(&self.env(), rec),
            Ok(rec) => self.activate_recording(rec, pending),
            Err(e) => {
                let body = report_str("recorder start", &e, tr!("shell.record.start_failed.body"));
                if !cancel {
                    self.notify(tr!("shell.record.start_failed"), body, true);
                }
            }
        }
    }

    /// Begin recording with `rec` (a no-op for one that began already) and show the frame
    /// and HUD.
    fn activate_recording(&mut self, rec: Recorder, pending: PendingRecord) {
        rec.begin();
        let rc = &self.shared.config.recording;
        let toggles = HudToggles {
            mic: rc.microphone,
            system: rc.system_audio,
            webcam: rc.webcam,
            overlays: rc.show_clicks || rc.show_keys,
        };
        let summary = self.record_summary(rec.fps());
        let wanted_fps = rc.fps;
        if rec.fps() < wanted_fps {
            self.notify(
                tr!("shell.record.at_60"),
                tr!("shell.record.needs_hw", fps = wanted_fps),
                false,
            );
        }
        let stop_key = crate::hotkeys::display(&self.shared.config.hotkeys.record);
        self.record_frame = Some(Slot::new(RecordFrame::new(pending.rect)));
        let mut hud = RecordHud::new(pending.rect, summary, toggles);
        // Sources off at start were never opened; the HUD must not offer them. The
        // microphone is the exception: with an audio track it can join mid-recording.
        let available = HudToggles {
            overlays: true,
            mic: toggles.mic || rec.can_add_mic(),
            ..toggles
        };
        hud.set_context(available, stop_key);
        self.record_hud = Some(Slot::new(hud));
        self.rec = Rec::Active { rec: Box::new(rec) };
        self.touch();
    }

    fn exported(&mut self, x: workers::Exported) {
        self.exporting = false;
        self.touch();
        let format = self.export_format.take();
        if let Some(format) = format.filter(|_| !x.items.is_empty()) {
            let rc = &mut self.shared.config.recording;
            if rc.last_format != format {
                rc.last_format = format;
                self.shared.config_dirty = true;
            }
        }
        // Nothing written: the raw recording is still on disk, so keep (or reopen) the trim
        // window and let Save be retried rather than strand the file.
        if let Some(err) = &x.error
            && x.items.is_empty()
            && self.keep_trim_for_retry()
        {
            let body = report_str_with(
                "export",
                err,
                tr!("shell.export.failed.body"),
                tr!("shell.export.failed.tail"),
            );
            self.notify(tr!("shell.export.failed"), body, true);
            return;
        }
        self.trim = None;
        self.rec = Rec::Idle;
        if let Some(err) = &x.error {
            let body = if x.items.is_empty() {
                report_str("export", err, tr!("shell.export.failed.body"))
            } else {
                report_str_with(
                    "export",
                    err,
                    tr!("shell.export.partial.body"),
                    tr!("shell.export.partial.tail"),
                )
            };
            self.notify(tr!("shell.export.failed"), body, true);
        }
        if !x.items.is_empty()
            && let Some(t) = &mut self.tray
        {
            t.flash_capture();
        }
        let Some((id, path, kind)) = x.items.first().cloned() else {
            return;
        };
        if !self.shared.config.general.show_toast {
            return;
        }
        let gif_only = x.items.iter().all(|(_, _, k)| *k == ItemKind::Gif);
        let title = if x.items.len() > 1 {
            tr!("shell.saved.mp4_gif").to_string()
        } else if gif_only {
            tr!("shell.saved.gif").to_string()
        } else {
            tr!("shell.saved.recording").to_string()
        };
        let body = recording_body(x.duration, x.width, x.height, x.bytes);
        let _ = kind;
        let item = self.in_history(&path).then_some(id);
        self.push_toast(ToastKind::Recording {
            thumb: x.thumb.map(|t| t.thumbnail(360, 220)),
            title,
            body,
            item,
        });
    }

    /// Whether the item whose file is `path` belongs to the History in use: a job that
    /// finished after a History folder change holds an id from the old folder. (The folder,
    /// not the exact path: a background recompress may rename the file. Items sit directly
    /// in it, so a new folder that contains the old one does not match.)
    fn in_history(&self, path: &std::path::Path) -> bool {
        self.shared.history.owns(path)
    }

    fn capture_saved(&mut self, mut s: workers::CaptureSaved) {
        if s.item.is_some() && !s.path.as_deref().is_some_and(|p| self.in_history(p)) {
            s.item = None;
            s.editing = false;
        }
        if let Some(t) = &mut self.tray {
            t.flash_capture();
        }
        if s.action == FinishAction::Pin
            && let Some(img) = s.pin_image.take()
        {
            let title = s
                .path
                .as_ref()
                .and_then(|p| p.file_stem())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| tr!("shell.pin.default_title").into());
            self.add_pin(img, title, s.item, Some(s.rect));
        }
        if !self.shared.config.general.show_toast {
            return;
        }
        let detail = if !s.source.app.is_empty() {
            s.source.app.clone()
        } else {
            s.mode.to_string()
        };
        let (title, body) = if let Some(text) = &s.copied_text {
            (
                tr!("shell.saved.text").to_string(),
                workers::preview(text, 120),
            )
        } else if s.action == FinishAction::CopyText {
            return; // the worker already explained why nothing was copied
        } else {
            let Some(title) = capture_title(&s) else {
                return; // nothing was kept; the worker's error toast says so
            };
            (
                title,
                format!("{} \u{d7} {} \u{b7} {}", s.width, s.height, detail),
            )
        };
        self.push_toast(ToastKind::Capture {
            thumb: s.thumb,
            title,
            body,
            item: s.item,
            can_edit: s.item.is_some(),
        });
    }

    // -------------------------------------------------------------------- updates

    fn maybe_check_updates(&mut self, force: bool) {
        if crate::update::store_build() {
            return;
        }
        if !self.shared.config.privacy.check_for_updates {
            if force {
                self.notify(tr!("shell.update.off"), tr!("shell.update.off.body"), false);
            }
            return;
        }
        if self.update_inflight || (!force && Instant::now() < self.update_retry_at) {
            return;
        }
        let due = match self.shared.config.privacy.last_update_check {
            Some(t) => chrono::Utc::now().signed_duration_since(t) >= chrono::Duration::hours(24),
            None => true,
        };
        if !due && !force {
            return;
        }
        self.update_inflight = true;
        self.update_forced = force;
        workers::check_updates(self.worker_tx.clone());
    }

    fn update_checked(&mut self, result: Result<Option<Release>, String>) {
        self.update_inflight = false;
        let forced = std::mem::take(&mut self.update_forced);
        let install = std::mem::take(&mut self.install_after_check);
        // Check for Updates was turned off while this check ran: drop its answer.
        if !self.shared.config.privacy.check_for_updates {
            return;
        }
        match result {
            Ok(release) => {
                self.shared.update_check_failed = false;
                self.shared.config.privacy.last_update_check = Some(chrono::Utc::now());
                self.shared.config_dirty = true;
                if let Some(r) = release {
                    let first = self
                        .update_release
                        .as_ref()
                        .map(|u| u.tag != r.tag)
                        .unwrap_or(true);
                    let self_update = r.installer.is_some() && crate::update::can_self_update();
                    if (first || forced) && !self.update_installing && !install {
                        self.push_toast(ToastKind::Update {
                            title: tr!("shell.update.available", tag = r.tag),
                            body: if self_update {
                                tr!("shell.update.available.install").to_string()
                            } else {
                                tr!("shell.update.available.body").to_string()
                            },
                            self_update,
                        });
                    }
                    if let Some(t) = &mut self.tray {
                        t.set_update(Some(&r));
                    }
                    if !self.update_installing {
                        self.shared.update = crate::state::UpdateState::Available {
                            tag: r.tag.clone(),
                            self_update,
                        };
                    }
                    self.update_release = Some(r);
                    if install {
                        self.install_update();
                    }
                } else if forced {
                    self.notify(
                        tr!("shell.update.current"),
                        tr!("shell.update.current.body", v = env!("CARGO_PKG_VERSION")),
                        false,
                    );
                }
            }
            Err(e) => {
                let body = if e.starts_with(crate::update::UNTRUSTED) {
                    log::warn!("update check: {e}");
                    tr!("shell.update.untrusted").to_string()
                } else if e.starts_with(crate::update::UNSIGNED) {
                    log::info!("update check: {e}");
                    tr!("shell.update.unsigned").to_string()
                } else {
                    errors::report_network_str("update check", &e, tr!("shell.update.no_answer"))
                };
                if forced {
                    self.notify(tr!("shell.update.failed"), body, true);
                }
                self.shared.update_check_failed = true;
                self.update_retry_at = Instant::now() + Duration::from_secs(3600);
            }
        }
    }

    /// First start of a newer version: say so once, and remember this version. A config
    /// from before 0.1.3 has no `last_version`; one that finished the tour was used by an
    /// older version, so that counts as an update too.
    fn note_version(&mut self) {
        let current = env!("CARGO_PKG_VERSION");
        let g = &self.shared.config.general;
        if g.last_version == current {
            return;
        }
        let updated = if g.last_version.is_empty() {
            g.tour_seen
        } else {
            crate::update::is_newer(current, &g.last_version)
        };
        self.shared.config.general.last_version = current.to_string();
        self.shared.config_dirty = true;
        // The setup.exe that installed this version is still in %TEMP%.
        workers::remove_update_download();
        if updated && self.shared.config.general.show_toast {
            self.push_toast(ToastKind::Updated {
                title: tr!("shell.update.updated", v = current),
                body: String::new(),
            });
        }
    }

    /// Update Now: download, verify and run the installer, or open the release page when
    /// this copy cannot update itself (portable, dev build, no installer listed).
    fn install_update(&mut self) {
        self.install_update_confirmed(false);
    }

    /// `install_update`; `discard_ok`: the user already agreed to lose unsaved Editor
    /// Window edits (the installer closes this copy without asking).
    fn install_update_confirmed(&mut self, discard_ok: bool) {
        if crate::update::store_build() {
            return;
        }
        let Some(r) = self.update_release.clone() else {
            return;
        };
        if self.update_installing {
            return;
        }
        let inst = match &r.installer {
            Some(i) if crate::update::can_self_update() => i.clone(),
            _ => {
                self.pending.push_back(Command::OpenUrl(r.url.clone()));
                return;
            }
        };
        if !discard_ok && self.ask_discard(AfterDiscard::InstallUpdate) {
            return;
        }
        log::info!("update: downloading {} ({} bytes)", inst.name, inst.size);
        self.update_installing = true;
        self.shared.update = crate::state::UpdateState::Downloading {
            tag: r.tag.clone(),
            percent: 0,
        };
        self.notify(
            &tr!("shell.update.downloading", tag = r.tag),
            tr!("shell.update.downloading.body"),
            false,
        );
        workers::download_update(self.worker_tx.clone(), inst);
    }

    fn update_downloaded(&mut self, result: Result<PathBuf, String>) {
        let Some(r) = self.update_release.clone() else {
            self.update_installing = false;
            return;
        };
        let started = result.and_then(|path| {
            let Some(inst) = r.installer.as_ref() else {
                return Err("the release lists no installer".to_string());
            };
            crate::update::run_installer(&path, inst)
                .map(|child| {
                    workers::watch_installer(self.worker_tx.clone(), child);
                    path
                })
                .map_err(|e| format!("{e:#}"))
        });
        match started {
            Ok(path) => {
                log::info!("update: started installer {}", path.display());
                self.shared.update = crate::state::UpdateState::Installing { tag: r.tag };
                // The installer asks this copy to quit (`stinkshot quit`) and starts the new
                // version afterwards; nothing else to do here.
            }
            Err(e) => {
                self.update_installing = false;
                let self_update = r.installer.is_some();
                self.shared.update = crate::state::UpdateState::Available {
                    tag: r.tag.clone(),
                    self_update,
                };
                let why = if e.starts_with(crate::update::UNTRUSTED) {
                    log::warn!("update: {e}");
                    tr!("shell.update.install_untrusted").to_string()
                } else {
                    errors::report_network_str(
                        "update download",
                        &e,
                        tr!("shell.update.install_failed.body"),
                    )
                };
                self.notify(
                    tr!("shell.update.install_failed"),
                    format!("{why} {}", tr!("shell.update.opening_page")),
                    true,
                );
                self.pending.push_back(Command::OpenUrl(r.url));
            }
        }
    }

    /// The installer ended and this copy is still running: it was cancelled or failed before
    /// it asked us to quit. Offer the update again instead of showing Installing forever.
    fn installer_exited(&mut self, code: Option<i32>) {
        if !self.update_installing {
            return;
        }
        log::warn!("update: the installer exited with {code:?} without replacing this copy");
        self.update_installing = false;
        if let Some(r) = self.update_release.clone() {
            self.shared.update = crate::state::UpdateState::Available {
                tag: r.tag,
                self_update: r.installer.is_some(),
            };
        }
        self.notify(
            tr!("shell.update.install_failed"),
            tr!("shell.update.install_stopped"),
            true,
        );
    }

    // ------------------------------------------------------------- config apply

    fn apply_config(&mut self) {
        if !self.shared.config_dirty {
            return;
        }
        self.shared.config_dirty = false;
        let new = self.shared.config.clone();
        if let Err(e) = new.save() {
            let body = report_with(
                "saving config",
                &e,
                tr!("shell.config.save_failed.body"),
                tr!("shell.config.save_failed.tail"),
            );
            self.notify(tr!("shell.config.save_failed"), body, true);
        }
        let old = std::mem::replace(&mut self.applied, new.clone());

        if old.general.theme != new.general.theme || old.general.accent != new.general.accent {
            self.refresh_theme(true);
        }
        if old.general.start_with_windows != new.general.start_with_windows {
            self.apply_autostart();
        }
        if old.general.detailed_logging_until != new.general.detailed_logging_until {
            apply_detailed_logging(new.general.detailed_logging_until);
            if new.general.detailed_logging_until.is_none() {
                log::info!("detailed logging off");
            }
        }
        window_util::set_hide_from_capture(new.general.hide_from_captures);
        stinkshot_platform::clipboard::set_allow_history(new.privacy.clipboard_history);
        if old.hotkeys != new.hotkeys {
            self.hotkey_errors = self.hotkeys.reload(&new.hotkeys);
            if let Some(s) = &mut self.settings {
                s.s.set_hotkey_errors(self.hotkey_errors.clone());
                s.s.set_snip_status(self.hotkeys.snip_status());
            }
            if let Some(t) = &mut self.tray {
                t.update_labels(&new);
            }
        } else if (old.general.accent != new.general.accent
            || old.general.language != new.general.language
            || old.privacy.check_for_updates != new.privacy.check_for_updates)
            && let Some(t) = &mut self.tray
        {
            t.update_labels(&new);
        }
        if old.history.folder != new.history.folder {
            let dir = new.history_folder();
            match History::open(&dir) {
                Ok(h) => {
                    self.shared.history = Arc::new(h);
                    // The user picked a folder that opens: no stand-in any more.
                    self.history_fallback = None;
                    self.forget_history_items();
                    let _ = self.bg_kick.send(BgKick::Full);
                    self.invalidate_history();
                    // Said once, when it happens, instead of under the setting for good.
                    let old_dir = old.history_folder();
                    self.notify(
                        tr!("shell.history_dir.changed"),
                        tr!("shell.history_dir.changed.body", dir = old_dir.display()),
                        false,
                    );
                }
                Err(e) => {
                    let body = report_with(
                        &format!("open history folder {}", dir.display()),
                        &e,
                        tr!("shell.history_dir.failed.body"),
                        tr!("shell.history_dir.failed.tail"),
                    );
                    self.notify(tr!("shell.history_dir.failed"), body, true);
                    self.shared.config.history.folder = old.history.folder.clone();
                    self.applied.history.folder = old.history.folder.clone();
                    self.shared.config_dirty = true;
                }
            }
        }
        if let Ok(mut g) = self.bg_cfg.lock() {
            *g = BgConfig::from(&new, self.shared.history.clone(), self.shared.ocr.clone());
        }
        if old.history.ocr_index != new.history.ocr_index
            || old.history.keep_days != new.history.keep_days
            || old.history.max_gb != new.history.max_gb
        {
            let _ = self.bg_kick.send(BgKick::Full);
        }
        if !old.privacy.check_for_updates && new.privacy.check_for_updates {
            self.maybe_check_updates(false);
        }
        // Off: drop the offer everywhere, unless Update Now is already under way (it
        // finishes; the release is still needed to run the installer).
        if old.privacy.check_for_updates
            && !new.privacy.check_for_updates
            && !self.update_installing
        {
            self.update_release = None;
            self.shared.update = crate::state::UpdateState::None;
            self.toasts.retain(|t| !t.update);
            if let Some(t) = &mut self.tray {
                t.set_update(None);
            }
        }
    }

    fn refresh_theme(&mut self, force: bool) {
        let resolved = resolve_theme(&self.shared.config);
        // Contrast theme or Text size changed in Windows settings (`theme::install` reads them).
        let a11y = crate::a11y::prefs();
        if force || resolved != self.resolved_theme || a11y != self.a11y_prefs {
            self.resolved_theme = resolved;
            self.a11y_prefs = a11y;
            theme::install(
                &self.ctx,
                &self.shared.fonts,
                resolved.0,
                accent_color(resolved.1),
            );
            self.touch();
        }
        self.shared.dark = resolved.0;
        self.shared.accent = resolved.1;
    }

    // ----------------------------------------------------------------- frame steps

    fn setup_root_window(&mut self) {
        if self.root_setup_tries >= 200 {
            return;
        }
        self.root_setup_tries += 1;
        if let Some(h) = sysutil::find_own_window(ROOT_TITLE) {
            let h: Hwnd = h;
            window_util::set_tool_window(h, true);
            window_util::exclude_from_capture(h, true);
            self.root_setup_tries = 200;
        }
    }

    fn poll_inputs(&mut self) {
        let recording = matches!(self.rec, Rec::Active { .. });
        RECORDING_LIVE.store(
            matches!(
                self.rec,
                Rec::Starting { .. } | Rec::Active { .. } | Rec::Stopping
            ),
            Ordering::SeqCst,
        );
        if let Some(t) = &mut self.tray {
            t.set_recording(recording);
            self.pending.extend(t.poll());
        }
        self.pending.extend(self.hotkeys.poll());
        self.tick_hotkeys(false);
        while let Ok(args) = self.ipc_rx.try_recv() {
            timing::point(format_args!("ipc: command taken by the shell"));
            self.queue_forwarded(&args);
        }
        while let Ok(msg) = self.worker_rx.try_recv() {
            self.handle_worker_msg(msg);
        }
    }

    /// Retry hotkeys that failed to register when due (`Hotkeys::tick`), pass changed
    /// problem texts to Settings, and wake up for the next retry. `checked`: Check Again was
    /// clicked, so Settings reports the outcome.
    fn tick_hotkeys(&mut self, checked: bool) {
        if self.hotkeys.tick() {
            self.hotkey_errors = self.hotkeys.errors();
            if let Some(s) = &mut self.settings {
                s.s.set_hotkey_errors(self.hotkey_errors.clone());
            }
            self.touch();
        }
        if checked && let Some(s) = &mut self.settings {
            s.s.hotkeys_checked();
            self.touch();
        }
        if let Some(wait) = self.hotkeys.next_retry_in() {
            self.ctx
                .request_repaint_after(wait.max(Duration::from_millis(100)));
        }
    }

    fn process_pending(&mut self) {
        let mut guard = 0;
        while let Some(cmd) = self.pending.pop_front() {
            self.handle(cmd);
            guard += 1;
            if guard > 200 {
                log::error!(
                    "command loop did not settle; dropping {} commands",
                    self.pending.len()
                );
                self.pending.clear();
                break;
            }
        }
    }

    fn housekeeping(&mut self) {
        // Detailed Logging ends by itself in the logger; this clears the setting so Settings
        // shows it off and the next start does not turn it back on.
        if self.shared.config.general.detailed_logging_until.is_some()
            && !crate::logger::detailed_active(
                self.shared.config.general.detailed_logging_until,
                crate::logger::now_unix(),
            )
        {
            self.shared.config.general.detailed_logging_until = None;
            self.shared.config_dirty = true;
        }
        // Every few seconds, not every frame: it reads the registry and, for the Windows
        // accent, activates a WinRT object. Also with a fixed theme: the accent, the contrast
        // theme and the text size can still follow Windows.
        if self.last_theme_check.elapsed() >= Duration::from_secs(3) {
            self.last_theme_check = Instant::now();
            self.refresh_theme(false);
        }
        if let Some(folder) = &self.history_fallback
            && !self.history_retry_inflight
            && Instant::now() >= self.history_retry_at
            && !self.quitting
        {
            self.history_retry_inflight = true;
            workers::retry_history_folder(
                self.worker_tx.clone(),
                folder.clone(),
                self.shared.config.history_folder(),
            );
        }
        if self.last_housekeeping.elapsed() >= Duration::from_secs(3600) {
            self.last_housekeeping = Instant::now();
            self.maybe_check_updates(false);
        }
        if let Some(at) = self.logo_prewarm_at {
            let now = Instant::now();
            if now < at {
                self.ctx.request_repaint_after(at - now);
            } else if self.overlay.is_some() || !matches!(self.rec, Rec::Idle) {
                // Never compete with a capture or a recording; try again later.
                self.logo_prewarm_at = Some(now + LOGO_PREWARM_DELAY);
                self.ctx.request_repaint_after(LOGO_PREWARM_DELAY);
            } else {
                self.logo_prewarm_at = None;
                crate::logo_anim::prewarm_cache(&self.ctx, system_scale());
            }
        }
        // The capture session's shadow textures are dropped after a quiet spell
        // (`release_idle_shadows`); come back when the next one is due.
        let next = if self.overlay.is_some() {
            SHADOW_IDLE
        } else {
            capture::release_idle_shadows(SHADOW_IDLE)
        };
        let next = next.min(self.trim_when_idle());
        self.ctx
            .request_repaint_after(next.clamp(Duration::from_secs(1), Duration::from_secs(60)));
    }

    /// After `TRIM_IDLE` with no window, recording or job, give the working set back to
    /// Windows once (`system::trim_working_set`): Task Manager's memory figure drops from about
    /// 120 MB to a few MB and the RAM is free for other programs; the next capture faults
    /// the pages back in (measured cost in docs/notes/app-shell.md, "Idle memory"). Private
    /// bytes do not change. Returns how long until the next check is due.
    fn trim_when_idle(&mut self) -> Duration {
        if self.busy() {
            self.quiet_since = Instant::now();
            self.trimmed = false;
            return Duration::from_secs(60);
        }
        static AFTER: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
        let after = *AFTER.get_or_init(|| {
            stinkshot_core::devhooks::var("STINKSHOT_TRIM_IDLE_SECS")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map_or(TRIM_IDLE, Duration::from_secs)
        });
        if self.trimmed || after.is_zero() {
            return Duration::from_secs(60);
        }
        let quiet = self.quiet_since.elapsed();
        if quiet < after {
            return after - quiet;
        }
        system::trim_working_set();
        self.trimmed = true;
        timing::point(format_args!(
            "working set trimmed after {} s idle",
            quiet.as_secs()
        ));
        Duration::from_secs(60)
    }

    /// Feed `IdleWatch` one root frame; it logs when idle frames run far above the
    /// housekeeping rate.
    fn watch_idle_frames(&mut self, ctx: &egui::Context) {
        // Pins are not "busy" for the trim (they stay open for hours) but repaint while
        // dragged.
        let busy = self.busy()
            || !self.pins.is_empty()
            || !self.pending.is_empty()
            || self.quick_overlay.is_some()
            || self.quitting;
        let causes = if busy {
            Vec::new()
        } else {
            ctx.repaint_causes()
                .into_iter()
                .map(|c| format!("{}:{} {}", c.file, c.line, c.reason))
                .collect()
        };
        if let Some(report) = self.idle_watch.frame(Instant::now(), busy, causes) {
            log::info!("{report}");
        }
    }

    /// A window, recording or background job is active.
    fn busy(&self) -> bool {
        self.overlay.is_some()
            || self.history_win.is_some()
            || self.settings.is_some()
            || self.tour.is_some()
            || self.countdown.is_some()
            || self.delay.is_some()
            || self.delay_fire_at.is_some()
            || self.record_frame.is_some()
            || self.record_hud.is_some()
            || self.trim.is_some()
            || self.scroll_hud.is_some()
            || !self.toasts.is_empty()
            || !self.editors.is_empty()
            || !matches!(self.rec, Rec::Idle)
            || workers::jobs_in_flight() > 0
    }

    fn show_all(&mut self, ctx: &egui::Context) {
        let shared = &mut self.shared;
        let mut closed = false;
        closed |= drive_opt(ctx, shared, &mut self.overlay, true);
        closed |= drive_opt(ctx, shared, &mut self.history_win, true);
        closed |= drive_opt(ctx, shared, &mut self.settings, true);
        closed |= drive_opt(ctx, shared, &mut self.tour, true);
        closed |= drive_opt(ctx, shared, &mut self.countdown, false);
        closed |= drive_opt(ctx, shared, &mut self.delay, false);
        closed |= drive_opt(ctx, shared, &mut self.record_frame, false);
        closed |= drive_opt(ctx, shared, &mut self.record_hud, false);
        closed |= drive_opt(ctx, shared, &mut self.scroll_hud, false);
        // A Trim window reopened for a retry while a capture is open stays behind it.
        let trim_focus = self.overlay.is_none() && self.scroll.is_none();
        if let Some(t) = &mut self.trim
            && !t.st.created
        {
            // Decided once, when the window is created (`with_active`, `on_created`).
            t.s.steal_focus = trim_focus;
        }
        if drive_opt(ctx, shared, &mut self.trim, trim_focus) {
            self.trim_closed_by_user = true;
            closed = true;
        }
        let before = self.toasts.len();
        self.toasts.retain_mut(|t| {
            drive(ctx, shared, &mut t.slot.s, &mut t.slot.st, false) == SurfaceStatus::Open
        });
        closed |= self.toasts.len() != before;
        let before = self.pins.len();
        self.pins
            .retain_mut(|p| drive(ctx, shared, &mut p.s, &mut p.st, false) == SurfaceStatus::Open);
        closed |= self.pins.len() != before;
        let before = self.editors.len();
        self.editors
            .retain_mut(|e| drive(ctx, shared, &mut e.s, &mut e.st, false) == SurfaceStatus::Open);
        closed |= self.editors.len() != before;
        if closed {
            timing::point(format_args!("surface closed"));
            // One more pass so egui destroys the windows of surfaces that just closed.
            self.touch();
        }
    }

    /// Hand over from the start-up quick overlay to the region overlay once that one is
    /// visible (or close it when no overlay came, or after `QUICK_OVERLAY_MAX`). Esc in the
    /// quick overlay cancels at once.
    fn settle_quick_overlay(&mut self) {
        if self
            .early_freeze
            .as_ref()
            .is_some_and(|e| e.at.elapsed() >= EARLY_FREEZE_MAX_AGE)
        {
            self.early_freeze = None;
        }
        let Some((quick, since)) = &self.quick_overlay else {
            return;
        };
        let inp = quick.input();
        let timed_out = since.elapsed() >= QUICK_OVERLAY_MAX;
        let handoff = match &mut self.overlay {
            Some(o) if inp.cancelled || o.s.revealed() => {
                o.s.take_quick_input(inp, &mut self.shared);
                true
            }
            Some(_) => timed_out,
            None => true,
        };
        if handoff {
            timing::point(format_args!("quick overlay handed over"));
            self.quick_overlay = None;
        } else {
            self.needs_repaint = true;
        }
    }

    /// While a Settings hotkey field waits for a key press, global hotkeys must be released
    /// (also covers the window closing mid-capture).
    fn sync_hotkey_capture(&mut self) {
        let capturing = self
            .settings
            .as_ref()
            .is_some_and(|s| s.s.is_capturing_hotkey());
        if capturing != self.hotkeys.is_suspended() {
            self.hotkeys.set_suspended(capturing);
        }
    }

    fn drain_outbox(&mut self) {
        if !self.shared.outbox.is_empty() {
            self.pending.extend(self.shared.outbox.drain(..));
        }
    }
}

impl Drop for Shell {
    /// A panic out of the event loop (a GPU device loss inside a paint ends this way, see
    /// `run_app`) drops the shell while unwinding. Dropping an active `Recorder` aborts it
    /// and deletes the file; finish it instead so the recording is kept. Normal exits stop
    /// recordings in `quit`.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        if let Rec::Active { .. } = &self.rec
            && let Rec::Active { rec, .. } = std::mem::replace(&mut self.rec, Rec::Idle)
        {
            match rec.stop() {
                Ok(r) => log::warn!("recording kept after a panic: {}", r.path.display()),
                Err(e) => log::warn!("stop after a panic failed: {e:#}"),
            }
        }
    }
}

impl eframe::App for Shell {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if crate::gpu::lost() {
            self.restart_after_gpu_loss();
        }
        if !self.first_frame_seen {
            self.first_frame_seen = true;
            timing::point(format_args!("first frame"));
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if END_SESSION.load(Ordering::SeqCst) == END_REQUESTED {
            self.end_session_begin();
        }
        self.poll_inputs();
        self.process_pending();
        self.tick_recording();
        self.process_pending();
        self.apply_config();
        self.housekeeping();
        self.settle_quick_overlay();
        self.watch_idle_frames(ctx);
        #[cfg(feature = "soak")]
        self.soak_write_state();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.show_all(&ctx);
        // The overlay may have been uncloaked in this pass: close the quick overlay now, not a
        // frame later.
        self.settle_quick_overlay();
        // After the surfaces: restyling the root hides and re-shows it, which costs about
        // 150 ms on the first frame and would delay an overlay requested at launch.
        self.setup_root_window();
        self.sync_hotkey_capture();
        self.open_queued_annotate();
        self.finish_quit();
        self.drain_outbox();
        self.process_pending();
        self.tick_recording();
        self.process_pending();
        self.apply_config();
        if self.needs_repaint || !self.pending.is_empty() {
            self.needs_repaint = false;
            ctx.request_repaint();
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn on_exit(&mut self) {
        self.hotkeys.shutdown();
        self.tray = None;
        log::info!("Stinkshot exited");
    }
}

/// Set the logger to the Detailed Logging setting. When it is on, the log gets the PC facts
/// (OS, GPUs, displays) right away, so a log sent on its own still says what it came from.
fn apply_detailed_logging(until: Option<i64>) {
    let on = crate::logger::detailed_active(until, crate::logger::now_unix());
    crate::logger::set_detailed_until(until);
    if on {
        let until_text = until
            .and_then(|u| chrono::DateTime::from_timestamp(u, 0))
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        log::info!(
            "detailed logging on until {until_text}; Stinkshot {}{}
{}",
            env!("CARGO_PKG_VERSION"),
            if crate::update::store_build() {
                " (Store)"
            } else {
                ""
            },
            stinkshot_platform::sysinfo::collect().to_text().trim_end()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_toast_body() {
        assert_eq!(
            recording_body(Duration::from_secs(42), 1600, 1000, 5 * 1024 * 1024),
            "00:42 \u{b7} 1600 \u{d7} 1000 \u{b7} 5.0 MB"
        );
    }

    #[test]
    fn hud_summary_names_no_format() {
        let rc = stinkshot_core::config::Recording::default();
        let s = record_summary(&rc, rc.fps);
        assert!(!s.contains("MP4") && !s.contains("GIF") && !s.contains("H.264"));
        assert!(s.contains(&format!("{} FPS", rc.fps)));
        assert!(s.contains("System Audio"));
        // The rate in use, not the setting, when 120 FPS fell back to 60.
        assert!(record_summary(&rc, 60).contains("60 FPS"));
    }

    #[test]
    fn recordings_capture_at_the_video_rate() {
        let mut rc = stinkshot_core::config::Recording {
            fps: 60,
            gif_fps: 10,
            ..Default::default()
        };
        // The GIF rate is applied at export, not while recording.
        assert_eq!(record_fps(&rc), 60);
        rc.fps = 500;
        assert_eq!(record_fps(&rc), 120);
        rc.fps = 1;
        assert_eq!(record_fps(&rc), 5);
    }

    fn saved(item: Option<ItemId>, path: Option<&str>, copied: bool) -> workers::CaptureSaved {
        workers::CaptureSaved {
            item,
            path: path.map(PathBuf::from),
            saved_as: None,
            width: 10,
            height: 10,
            thumb: Rgba::new(1, 1),
            copied_image: copied,
            copied_text: None,
            mode: "region",
            source: SourceInfo::default(),
            action: FinishAction::Quick,
            rect: PxRect::new(0, 0, 10, 10),
            pin_image: None,
            editing: false,
        }
    }

    #[test]
    fn saved_to_history_is_only_claimed_when_it_was() {
        let history = tr!("shell.saved.history");
        assert_eq!(
            capture_title(&saved(Some(1), Some("C:\\h\\a.png"), false)).as_deref(),
            Some(history)
        );
        // History failed, the default folder took it.
        let elsewhere = capture_title(&saved(None, Some("C:\\d\\a.png"), false)).unwrap();
        assert_ne!(elsewhere, history);
        // History failed, only the clipboard has it.
        assert_eq!(
            capture_title(&saved(None, None, true)).as_deref(),
            Some(tr!("shell.saved.copied"))
        );
        // Nothing kept: no "saved" toast at all.
        assert_eq!(capture_title(&saved(None, None, false)), None);
    }

    #[test]
    fn welcome_names_the_region_hotkey() {
        assert!(welcome_body("PrintScreen").contains("Press Print Screen"));
        let none = welcome_body("");
        assert!(!none.contains("Press"));
        assert!(none.contains("tray icon"));
    }
}
