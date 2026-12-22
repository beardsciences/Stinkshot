//! Every way out: Quit, the end of the Windows session, and starting over after a failure.

use super::*;

/// How long Quit waits for recordings, exports and saves in flight before closing anyway.
pub(super) const QUIT_GRACE: Duration = Duration::from_secs(30);
/// How long a restart after a GPU device loss waits for jobs in flight (`wait_for_jobs`).
pub(super) const GPU_RESTART_GRACE: Duration = Duration::from_secs(15);
/// How long the end of the Windows session (shutdown, restart, sign-out) waits for a
/// recording to be finalized, unsaved edits to be kept and saves in flight.
const END_SESSION_GRACE: Duration = Duration::from_secs(15);
/// How long it waits for the UI thread to take the request up before going by job count.
const END_SESSION_UI_WAIT: Duration = Duration::from_secs(3);
const END_IDLE: u8 = 0;
/// Windows asked to end the session; the UI thread has not acted on it yet.
pub(super) const END_REQUESTED: u8 = 1;
/// The UI thread has handed its work over: finishing the recording and keeping unsaved edits
/// are jobs in flight now.
const END_HANDLED: u8 = 2;
/// End-of-session hand-over between the session watcher thread and the UI thread.
pub(super) static END_SESSION: AtomicU8 = AtomicU8::new(END_IDLE);
/// A recording is starting, running or stopping, or an editor has unsaved edits (kept current
/// by the UI thread).
pub(super) static WORK_AT_RISK: AtomicBool = AtomicBool::new(false);

/// Runs on the session watcher's thread when Windows ends the session
/// (`system::set_end_session_handler`). The process dies without `quit`, so the exit work
/// that must not be lost happens here: PrintScreen goes back to Windows (start-up takes it
/// over again), a recording is stopped so its file is finalized, and unsaved edits are saved.
pub(super) fn on_end_session(phase: system::EndSessionPhase) -> bool {
    use system::EndSessionPhase as Phase;
    match phase {
        Phase::Query => {
            let busy = WORK_AT_RISK.load(Ordering::SeqCst) || workers::jobs_in_flight() > 0;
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

/// Block until the UI thread has handed its work over and jobs in flight (a recording's
/// finalizing, saves, exports) are done, or `END_SESSION_GRACE` has passed.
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
pub(super) fn exit_after_failure(relaunched: bool) -> ! {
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
pub(super) fn wait_for_jobs(max: Duration) {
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

/// `stinkshot quit`: ask the instance of this profile to exit, then wait until its mutex is
/// free (it finishes recordings and saves first, up to `QUIT_GRACE`). Exit code 0 when no
/// instance is left, 1 when it did not answer or did not exit. The installer runs this before
/// replacing or removing the exe, so a quit restores PrintScreen like a normal exit does.
pub(super) fn quit_running() -> anyhow::Result<()> {
    if let Some(guard) = system::acquire_single_instance() {
        drop(guard);
        return Ok(());
    }
    let process = sysutil::running_instance();
    let args = vec!["quit".to_string()];
    if !(0..30).any(|_| {
        // One that is closing already needs no second request.
        system::send_to_running_instance(&args) != Forwarded::NoAnswer || {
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

impl Shell {
    fn unsaved_editors(&self) -> bool {
        self.editors.iter().any(|e| e.s.has_unsaved_edits())
    }

    /// Anything drawn that closing now would lose, on the frozen screen too.
    pub(super) fn unsaved_edits(&self) -> bool {
        self.unsaved_editors()
            || self
                .overlay
                .as_ref()
                .is_some_and(|o| o.s.has_unsaved_edits())
    }

    /// Save unsaved edits as new captures, for an exit that cannot ask. The editors stay as
    /// they are: Windows may still call its shutdown off.
    fn keep_edits(&mut self) {
        let env = self.env();
        // An editor that panicked (this also runs while unwinding) must not cost the others.
        let keep = |take: &mut dyn FnMut() -> Option<crate::overlay::Unsaved>| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(take)) {
                Ok(Some(work)) => workers::keep_edits(&env, work),
                Ok(None) => {}
                Err(_) => log::error!("an editor could not hand over its unsaved edits"),
            }
        };
        for e in &mut self.editors {
            keep(&mut || e.s.keep_unsaved());
        }
        if let Some(o) = &mut self.overlay {
            keep(&mut || o.s.keep_unsaved());
        }
    }

    /// Quit from the tray (`interactive`: with unsaved edits it asks first, and the answer
    /// comes back as `WorkerMsg::QuitAnswer`) or from `stinkshot quit` (the installer,
    /// scripts), which cannot wait for an answer: the edits are saved as new captures.
    pub(super) fn request_quit(&mut self, interactive: bool) {
        if self.quitting {
            return;
        }
        if !interactive {
            self.keep_edits();
        } else if self.unsaved_editors() {
            if !self.quit_asking {
                self.quit_asking = true;
                workers::ask_quit(self.worker_tx.clone());
            }
            return;
        }
        self.quit();
    }

    /// Windows is ending the session (`on_end_session`): stop a recording now so its file
    /// is finalized and kept, like Quit does, and save unsaved edits, but stay up in case the
    /// shutdown is cancelled. A recording waiting in the Trim window needs nothing: its file
    /// is finished, and the next start saves it (`recover_leftovers`).
    pub(super) fn end_session_begin(&mut self) {
        match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Active { rec } => {
                log::info!("session ending: finishing the recording");
                self.record_frame = None;
                self.record_hud = None;
                // A job in flight before the hand-over below, so `end_session_wait` sees it.
                workers::stop_and_keep(&self.env(), *rec);
                self.touch();
            }
            // Not recording yet: do not start under the shutdown.
            rec @ (Rec::Countdown { .. } | Rec::Starting { .. }) => {
                self.rec = rec;
                self.record_cancel();
            }
            rec => self.rec = rec,
        }
        self.keep_edits();
        let _ = END_SESSION.compare_exchange(
            END_REQUESTED,
            END_HANDLED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    /// The wgpu device is gone (`gpu.rs`): no surface can paint again, and egui-wgpu panics
    /// on the next mesh upload. Hand over to a fresh instance before this frame paints.
    pub(super) fn restart_after_gpu_loss(&mut self) -> ! {
        if let Rec::Active { .. } = &self.rec
            && let Rec::Active { rec, .. } = std::mem::replace(&mut self.rec, Rec::Idle)
            && let Err(e) = rec.stop()
        {
            // The recorder does not use wgpu; finish its file so the recording is kept.
            log::warn!("stop before restart failed: {e:#}");
        }
        self.keep_edits();
        self.hotkeys.shutdown();
        self.tray = None;
        // Saves, exports and a recording's stop worker must not be cut off by the exit.
        wait_for_jobs(GPU_RESTART_GRACE);
        exit_after_failure(crate::gpu::relaunch("GPU device loss"));
    }

    pub(super) fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        system::refuse_forwarded();
        log::info!("quitting");
        match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Active { rec, .. } => {
                // The frame and HUD go now: the file can take seconds to finish, and a frozen
                // HUD with a dead Stop button would look like a hung recording.
                self.record_frame = None;
                self.record_hud = None;
                // Finish the file and save it to history untrimmed, so a recording in
                // progress is not lost. The window closes only once this (and every other
                // tracked job) is done, see `finish_quit`.
                workers::stop_and_keep(&self.env(), *rec);
            }
            // Still in the Trim window with no choice made: keep it untrimmed.
            Rec::Trim {
                source,
                done_issued: false,
            } if !self.exporting => {
                // Its player has the file open.
                self.trim = None;
                workers::keep_recording(&self.env(), source);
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
        // A window capture that waited for its turn in the editor.
        if let Some(OverlayMode::Annotate {
            base,
            mode,
            editing: None,
            source,
            ..
        }) = self.queued_annotate.take()
        {
            let rect = PxRect::new(0, 0, base.width as i32, base.height as i32);
            self.finish_quick(base, rect, source, mode);
        }
        self.hotkeys.shutdown();
        self.tray = None;
        self.quit_deadline = Some(Instant::now() + QUIT_GRACE);
        self.ctx.request_repaint();
    }

    /// Closes the app once recordings, exports and saves in flight have finished (or the
    /// grace period ran out), so the process does not exit under them.
    pub(super) fn finish_quit(&mut self) {
        let Some(deadline) = self.quit_deadline else {
            return;
        };
        let busy = workers::jobs_in_flight();
        if (busy == 0 && self.jobs_done) || Instant::now() >= deadline {
            if busy > 0 {
                log::warn!("quitting with {busy} job(s) still running");
            }
            self.quit_deadline = None;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

impl Drop for Shell {
    /// A panic out of the event loop (a GPU device loss inside a paint ends this way, see
    /// `run_app`) drops the shell while unwinding. Dropping an active `Recorder` aborts it
    /// and deletes the file; finish it instead so the recording is kept, and save unsaved
    /// edits (`run_app` waits for those jobs). Normal exits do this in `quit`.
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
        self.keep_edits();
    }
}
