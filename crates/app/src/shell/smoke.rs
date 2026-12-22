//! `stinkshot --smoke-test` (hidden): start-up check for CI on systems without a desktop
//! session (Linux under Xvfb). Runs the real start-up path as far as is safe off Windows:
//! config, language, fonts and history from a fresh temporary profile, the wgpu device
//! (`gpu.rs`), eframe with the hidden root viewport, and the Settings window as an
//! immediate viewport like the shell shows it. After `FRAMES` frames painted in the
//! Settings window it closes and exits 0. Any failure, panic or a run longer than `TIMEOUT`
//! exits 1 with a message on stderr.
//!
//! On Windows the Settings window gets the shell's `on_created` once its window exists, and
//! the test fails unless the window is then centered on its monitor (`uc::Placement`; a
//! window without a position opens near the top left instead).
//!
//! On Windows it then shows a recording countdown (top left of the primary monitor, about a
//! second) the way the shell drives it, and fails if the window was on screen (visible and
//! not cloaked) before `REVEAL_AFTER_PRESENTS` frames were presented on it, or never came
//! on screen (`Surface::reveal_when_painted`). Nothing is captured or recorded.
//!
//! Left out on purpose: the single-instance lock, IPC, tray, hotkeys, PrintScreen takeover,
//! autostart, capture warm-up and background workers. They talk to the desktop or to another
//! instance, and on Windows they would collide with an installed copy.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use stinkshot_core::config::Config;
use stinkshot_core::fonts::Fonts;
use stinkshot_history::History;

use super::{HwndState, accent_color, resolve_theme, root_viewport, show_surface};
use crate::settings_ui::SettingsWindow;
use crate::state::{Shared, Surface, SurfaceStatus};
use crate::{logger, sysutil, theme};

/// Frames the Settings window must paint, with its native window up, before the test passes.
const FRAMES: u32 = 5;
/// Shell passes the countdown is driven for (Windows).
const COUNTDOWN_PASSES: u32 = 30;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Run the smoke test and exit the process.
pub fn run() -> ! {
    let started = Instant::now();
    sysutil::attach_parent_console();
    let dir = match isolate() {
        Ok(d) => d,
        Err(e) => fail(&format!("{e:#}")),
    };
    let _ = std::thread::Builder::new()
        .name("smoke-watchdog".into())
        .spawn(|| {
            std::thread::sleep(TIMEOUT);
            fail(&format!("timed out after {} s", TIMEOUT.as_secs()));
        });
    stinkshot_platform::dpi::init();
    stinkshot_platform::keep_mta_alive();
    logger::init();
    eprintln!("smoke: profile in {}", dir.display());
    match std::panic::catch_unwind(start) {
        Ok(Ok(frames)) => {
            eprintln!(
                "smoke: ok, {frames} Settings frames in {:.1} s",
                started.elapsed().as_secs_f32()
            );
            log::logger().flush();
            // Best effort: the open log file keeps the folder on Windows.
            let _ = std::fs::remove_dir_all(&dir);
            std::process::exit(0);
        }
        Ok(Err(e)) => fail(&format!("{e:#} (log: {})", logger::path().display())),
        Err(_) => fail(&format!("panicked (log: {})", logger::path().display())),
    }
}

fn fail(why: &str) -> ! {
    log::error!("smoke test failed: {why}");
    log::logger().flush();
    eprintln!("stinkshot: smoke test failed: {why}");
    std::process::exit(1);
}

/// Point config, log and history at a new temporary folder, under the `smoke` profile.
fn isolate() -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("stinkshot-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    // SAFETY: called from `main` before any other thread exists, so nothing reads the
    // environment concurrently. `Config::dir` and `Config::history_folder` read these first
    // on every system.
    unsafe {
        std::env::set_var("APPDATA", &dir);
        std::env::set_var("USERPROFILE", &dir);
        std::env::set_var("STINKSHOT_PROFILE", "smoke");
    }
    Ok(dir)
}

/// The start-up path; returns the number of Settings frames painted.
fn start() -> anyhow::Result<u32> {
    let gpu = crate::gpu::start();
    let (config, _) = Config::load();
    crate::l10n::apply(&config.general.language);
    let fonts = Arc::new(Fonts::load_system().context("load system fonts")?);
    let history_dir = config.history_folder();
    let history = Arc::new(
        History::open(&history_dir)
            .with_context(|| format!("open history folder {}", history_dir.display()))?,
    );
    let wgpu_options = crate::gpu::options(gpu);
    let (dark, accent) = resolve_theme(&config);
    let shared = Shared {
        config,
        config_dirty: false,
        history,
        fonts,
        ocr: None,
        deleting: Default::default(),
        outbox: Vec::new(),
        dark,
        accent,
        update: Default::default(),
        update_check_failed: false,
    };
    let options = eframe::NativeOptions {
        viewport: root_viewport(),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let frames = Arc::new(AtomicU32::new(0));
    let seen = frames.clone();
    eframe::run_native(
        "Stinkshot",
        options,
        Box::new(move |cc| {
            let rs = cc
                .wgpu_render_state
                .as_ref()
                .ok_or("eframe started without a wgpu renderer")?;
            crate::gpu::install_handlers(&rs.device);
            crate::gpu::note_render_state(&rs.instance, &rs.adapter);
            let info = rs.adapter.get_info();
            eprintln!("smoke: adapter {} ({:?})", info.name, info.backend);
            eprintln!("smoke: {}", crate::gpu::window_alpha_summary());
            theme::install(&cc.egui_ctx, &shared.fonts, dark, accent_color(accent));
            // `shell::drive` attaches screen-reader support to the countdown's window.
            crate::a11y::install(&cc.egui_ctx);
            let settings = SettingsWindow::new();
            Ok(Box::new(Smoke {
                shared,
                settings,
                frames: seen,
                settings_hwnd: None,
                placed: false,
                countdown: None,
            }))
        }),
    )
    .map_err(|e| anyhow!("eframe: {e}"))?;
    let n = frames.load(Ordering::SeqCst);
    if n < FRAMES {
        return Err(anyhow!(
            "eframe exited after {n} Settings frames, expected {FRAMES}"
        ));
    }
    Ok(n)
}

struct Smoke {
    shared: Shared,
    settings: SettingsWindow,
    frames: Arc<AtomicU32>,
    /// The Settings window once found (Windows), after `on_created` ran on it.
    settings_hwnd: Option<stinkshot_platform::Hwnd>,
    /// The Settings placement check passed (Windows).
    placed: bool,
    /// The countdown phase (Windows): the probe, its shell state and the passes so far.
    countdown: Option<(RevealProbe, HwndState, u32)>,
}

/// Wraps the countdown and watches its window: whether it was on screen before enough
/// frames were presented on it.
struct RevealProbe {
    inner: crate::record_ui::Countdown,
    hwnd: Option<stinkshot_platform::Hwnd>,
    presented: u32,
    /// Frames presented when the window was first seen on screen too early.
    early: Option<u32>,
    /// Frames presented when the window was first seen on screen.
    shown_at: Option<u32>,
}

impl RevealProbe {
    fn watch(&mut self) {
        if self.hwnd.is_none() {
            self.hwnd = sysutil::find_own_window(&self.inner.title());
        }
        if let Some(h) = self.hwnd
            && sysutil::on_screen(h)
        {
            if self.presented < u32::from(super::REVEAL_AFTER_PRESENTS) {
                self.early.get_or_insert(self.presented);
            }
            self.shown_at.get_or_insert(self.presented);
        }
    }
}

impl Surface for RevealProbe {
    fn title(&self) -> String {
        self.inner.title()
    }
    fn viewport_builder(&self, shared: &Shared) -> egui::ViewportBuilder {
        self.inner.viewport_builder(shared)
    }
    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        // Before this frame is drawn: `presented` frames are on the window so far.
        self.watch();
        self.inner.show(ctx, shared)
    }
    fn on_created(&mut self, hwnd: stinkshot_platform::Hwnd, shared: &Shared) {
        self.hwnd = Some(hwnd);
        self.inner.on_created(hwnd, shared);
    }
    fn after_paint(&mut self) {
        self.presented += 1;
        self.inner.after_paint();
    }
    fn wants_frame_now(&self) -> bool {
        self.inner.wants_frame_now()
    }
    fn reveal_when_painted(&self) -> bool {
        self.inner.reveal_when_painted()
    }
}

impl Smoke {
    /// Fails unless the Settings window is centered on the monitor it opened on.
    fn check_settings_placed(&self, h: stinkshot_platform::Hwnd) {
        let Some(r) = stinkshot_platform::window_util::get_rect(h) else {
            fail("could not read the Settings window's rect");
        };
        let want = self.settings.place.centered(r);
        if (r.x - want.x).abs() > 2 || (r.y - want.y).abs() > 2 {
            fail(&format!(
                "the Settings window opened at {},{}, not centered at {},{} (work area {:?})",
                r.x, r.y, want.x, want.y, self.settings.place.area.work
            ));
        }
        eprintln!(
            "smoke: Settings centered at {},{} ({}x{})",
            r.x, r.y, r.w, r.h
        );
    }

    /// One shell pass of the countdown phase; true when it is over and passed.
    fn countdown_pass(&mut self, ctx: &egui::Context) -> bool {
        let (probe, st, passes) = self.countdown.get_or_insert_with(|| {
            let region = stinkshot_core::PxRect::new(0, 0, 400, 300);
            let probe = RevealProbe {
                inner: crate::record_ui::Countdown::new(60, region),
                hwnd: None,
                presented: 0,
                early: None,
                shown_at: None,
            };
            (probe, HwndState::default(), 0)
        });
        if *passes >= COUNTDOWN_PASSES {
            // Already checked; eframe is closing.
            return true;
        }
        *passes += 1;
        if super::drive(ctx, &mut self.shared, probe, st, false) == SurfaceStatus::Close {
            fail("the countdown closed itself");
        }
        self.shared.outbox.clear();
        if *passes < COUNTDOWN_PASSES {
            return false;
        }
        if let Some(n) = probe.early {
            fail(&format!(
                "the countdown window was on screen after {n} presented frames"
            ));
        }
        match probe.shown_at {
            Some(n) => eprintln!(
                "smoke: countdown on screen after {n} presented frames ({} in all)",
                probe.presented
            ),
            None => fail("the countdown window never came on screen"),
        }
        true
    }
}

impl eframe::App for Smoke {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if crate::gpu::lost() {
            fail("wgpu device lost");
        }
        let title = self.settings.title();
        let id = egui::ViewportId::from_hash_of(&title);
        let builder = self
            .settings
            .viewport_builder(&self.shared)
            .with_title(title.clone())
            .with_icon(crate::app_icon::window_icon());
        let (settings, shared) = (&mut self.settings, &mut self.shared);
        // Counts only frames drawn in a native window of its own (not embedded in the root).
        let painted = ctx.show_viewport_immediate(id, builder, |ctx, class| {
            let status = show_surface(ctx, settings, shared);
            let has_window = ctx
                .input(|i| i.viewport().inner_rect)
                .is_some_and(|r| r.area() > 0.0);
            (
                status,
                has_window && class != egui::ViewportClass::EmbeddedWindow,
            )
        });
        // Nothing is acted on: no settings are saved and no commands run.
        self.shared.outbox.clear();
        self.shared.config_dirty = false;
        match painted {
            (SurfaceStatus::Close, _) => fail("the Settings window closed itself"),
            (SurfaceStatus::Open, true) => {
                let n = self.frames.fetch_add(1, Ordering::SeqCst) + 1;
                if n >= FRAMES && !cfg!(windows) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }
            (SurfaceStatus::Open, false) => {}
        }
        if cfg!(windows) && self.settings_hwnd.is_none() {
            if let Some(h) = sysutil::find_own_window(&title) {
                self.settings.on_created(h, &self.shared);
                self.settings_hwnd = Some(h);
            }
        } else if let Some(h) = self.settings_hwnd
            && !self.placed
            && self.frames.load(Ordering::SeqCst) >= FRAMES
        {
            // A few frames after `on_created`, so a later move by winit would show.
            self.check_settings_placed(h);
            self.placed = true;
        }
        if cfg!(windows)
            && self.placed
            && self.frames.load(Ordering::SeqCst) >= FRAMES
            && self.countdown_pass(&ctx)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        ctx.request_repaint();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}
