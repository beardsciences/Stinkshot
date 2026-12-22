//! The live recorder: owns the capture/encode/audio worker threads.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use stinkshot_platform::input::{InputEvent, InputHook, MouseButton, PasswordFocus};

use crate::audio::{self, Source};
use crate::capture::{Capturer, CursorDraw, CursorTracker, DisplayLost};
use crate::compose::{Area, Composer};
use crate::dsp::{OUT_RATE, SourceQueue, mix, to_pcm16};
use crate::encoder::{Encoder, VideoParams};
use crate::mf::{AudioPriority, MfGuard, MfSession, TimerResolution, sleep_until};
use crate::overlay::{
    Button, OverlayFonts, OverlayState, WebcamFrame, draw_webcam_bubble, ui_scale, webcam_area,
    webcam_origin,
};
use crate::portable::recorder::{bubble_diameter, panic_text};
use crate::timeline::{FrameScheduler, Timeline, pts_hns};
use crate::webcam::Webcam;
use crate::{RecordOptions, RecordingResult, Status};

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

/// Audio may run this far ahead of the output clock before the oldest data is discarded.
const MAX_AUDIO_LEAD_FRAMES: usize = (OUT_RATE as usize) / 10;
/// What the video thread reports once capture and encoder are up: the shared encoder, its
/// display name, the capture backend name and the frame rate in use (or an error message).
type InitResult = Result<Opened, String>;

/// What the video thread opened.
struct Opened {
    enc: Arc<Mutex<Encoder>>,
    encoder_name: String,
    backend: &'static str,
    /// Of the video. Smaller than the region when that is too large for every encoder.
    size: (u32, u32),
    fps: u32,
}

const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a recording waits for its display to come back after a display change.
const DISPLAY_RETRY_FOR: Duration = Duration::from_secs(10);
const DISPLAY_RETRY_EVERY: Duration = Duration::from_millis(500);
/// Free space below which a recording is stopped: finalizing still has to write the index.
const DISK_RESERVE_BYTES: u64 = 300 * 1024 * 1024;
const DISK_CHECK_EVERY: Duration = Duration::from_secs(3);
/// Most audio handed to the encoder in one sample (one second of output frames).
const MAX_AUDIO_WRITE_FRAMES: usize = OUT_RATE as usize;
/// How long before a frame is due its picture is copied for reading (`Capturer::precopy`):
/// enough for the GPU to finish a 4K copy, short enough to keep the picture current.
const PRECOPY_LEAD: Duration = Duration::from_millis(4);
/// A precopy up to this old is used at the deadline (later changes go to the next frame).
const PRECOPY_MAX_AGE: Duration = Duration::from_millis(12);
/// After `begin`, a monitor that delivers no new picture for this long keeps the one it
/// had: the screen is static (WGC sends nothing until something changes), so that picture
/// is current. A change (such as the countdown window closing) arrives well within it.
const SETTLE_AFTER_BEGIN: Duration = Duration::from_millis(100);

struct Shared {
    stop: AtomicBool,
    /// `Recorder::begin` was called: the recording clock runs.
    begun: AtomicBool,
    /// Ends the audio capture threads, after the mixer has taken their last sound.
    audio_stop: Arc<AtomicBool>,
    /// The microphone, or the device that system audio plays on, is gone: silence is
    /// recorded for it until it is back.
    mic_lost: Arc<AtomicBool>,
    sys_lost: Arc<AtomicBool>,
    paused: AtomicBool,
    mic_muted: AtomicBool,
    sys_muted: AtomicBool,
    webcam_visible: AtomicBool,
    clicks: AtomicBool,
    keys: AtomicBool,
    frames: AtomicU64,
    dropped: AtomicU64,
    /// The output volume is nearly full (see `DISK_RESERVE_BYTES`).
    low_disk: AtomicBool,
    error: Mutex<Option<String>>,
    timeline: Mutex<Timeline>,
    /// Microphone switched on mid-recording (`Recorder::start_mic`); the mixer picks it up.
    late_mic: Mutex<Option<Arc<Mutex<SourceQueue>>>>,
}

impl Shared {
    /// Start capturing `source` into a queue of its own.
    fn open_audio(&self, source: Source) -> Result<(JoinHandle<()>, Arc<Mutex<SourceQueue>>)> {
        let lost = match source {
            Source::Loopback => &self.sys_lost,
            Source::Microphone(_) => &self.mic_lost,
        };
        let q = Arc::new(Mutex::new(SourceQueue::default()));
        audio::spawn(source, q.clone(), self.audio_stop.clone(), lost.clone()).map(|h| (h, q))
    }

    fn set_error(&self, msg: String) {
        log::error!("recording error: {msg}");
        // A panicking worker may have poisoned the lock; the message still has to land.
        self.error
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert(msg);
    }

    /// Feed the clock-gap detection (`Timeline::observe`) from a worker loop.
    fn observe_clock(&self, now: Instant) {
        if let Ok(mut t) = self.timeline.lock()
            && let Some(gap) = t.observe(now)
        {
            log::warn!(
                "recording clock jumped {:.1} s (sleep or a stall); left out of the recording",
                gap.as_secs_f64()
            );
        }
    }

    fn elapsed(&self) -> Duration {
        match self.timeline.lock() {
            Ok(t) => t.elapsed_at(Instant::now()),
            Err(_) => Duration::ZERO,
        }
    }
}

pub struct Recorder {
    shared: Arc<Shared>,
    /// Taken (finalized and released) when the recording ends, before the file is moved or
    /// deleted: the sink writer holds the file open.
    enc: Option<Arc<Mutex<Encoder>>>,
    video: Option<JoinHandle<()>>,
    mixer: Option<JoinHandle<()>>,
    captures: Vec<JoinHandle<()>>,
    webcam: Option<Webcam>,
    temp_path: PathBuf,
    final_path: PathBuf,
    width: u32,
    height: u32,
    encoder_name: String,
    capture_backend: &'static str,
    /// Frame rate in use: the requested one, or `MAX_SOFTWARE_FPS` without hardware encoding.
    fps: u32,
    final_elapsed: Option<Duration>,
    finished: bool,
    /// A microphone is being captured (opened at start or by `start_mic`).
    mic_open: bool,
    /// Keeps Media Foundation alive until the encoder has been finalized and dropped.
    _mf: MfGuard,
}

fn temp_sibling(output: &Path) -> PathBuf {
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "recording".into());
    output.with_file_name(format!("{stem}.recording.tmp.mp4"))
}

/// Joins a device-opening thread of `Recorder::prepare`.
fn joined<T>(h: std::thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    h.join()
        .unwrap_or_else(|p| Err(anyhow!("device setup panicked: {}", panic_text(&*p))))
}

impl Recorder {
    /// Open everything and start recording now (`prepare` + `begin`).
    pub fn start(opts: crate::RecordOptions) -> Result<Recorder> {
        let rec = Self::prepare(opts)?;
        rec.begin();
        Ok(rec)
    }

    /// Open the devices, the encoder and the screen capture without starting the
    /// recording: nothing is written until `begin`. The app calls this when its countdown
    /// starts, so the recording begins the moment the countdown ends. `cancel` (or drop)
    /// before `begin` deletes the empty file.
    pub fn prepare(opts: crate::RecordOptions) -> Result<Recorder> {
        let _timer = TimerResolution::new();
        let mf_guard = MfGuard::new()?;
        let width = (opts.region.w.max(0) as u32) & !1;
        let height = (opts.region.h.max(0) as u32) & !1;
        if width < crate::MIN_RECORD_SIDE as u32 || height < crate::MIN_RECORD_SIDE as u32 {
            bail!(
                "recording region is too small ({}x{})",
                opts.region.w,
                opts.region.h
            );
        }
        let mut region = opts.region;
        region.w = width as i32;
        region.h = height as i32;
        let fps = opts.fps.clamp(1, 120);
        if let Some(parent) = opts.output.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let temp_path = temp_sibling(&opts.output);
        let _ = std::fs::remove_file(&temp_path);

        let want_audio = opts.system_audio || opts.microphone;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            begun: AtomicBool::new(false),
            audio_stop: Arc::default(),
            mic_lost: Arc::default(),
            sys_lost: Arc::default(),
            paused: AtomicBool::new(false),
            mic_muted: AtomicBool::new(false),
            sys_muted: AtomicBool::new(false),
            webcam_visible: AtomicBool::new(true),
            clicks: AtomicBool::new(opts.show_clicks),
            keys: AtomicBool::new(opts.show_keys),
            frames: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            low_disk: AtomicBool::new(false),
            error: Mutex::new(None),
            // Stands still until `begin`.
            timeline: Mutex::new(Timeline::pending(Instant::now())),
            late_mic: Mutex::new(None),
        });

        let mut guard = StartGuard {
            shared: shared.clone(),
            captures: Vec::new(),
            video: None,
            temp: temp_path.clone(),
            armed: true,
        };
        let webcam_latest: Arc<Mutex<Option<WebcamFrame>>> = Arc::new(Mutex::new(None));

        // Video thread first (encoder and screen capture are the slowest part); it owns
        // capture + encoder creation so COM objects live on one MTA thread. The audio
        // sources and the webcam open meanwhile, below.
        let (init_tx, init_rx) = mpsc::channel::<InitResult>();
        guard.video = Some({
            let shared = shared.clone();
            let opts = opts.clone();
            let temp = temp_path.clone();
            let webcam_latest = webcam_latest.clone();
            std::thread::Builder::new()
                .name("record-video".into())
                .spawn(move || {
                    // A panic here would otherwise end the thread silently and leave the
                    // recording running with no picture; reported, the shell stops it.
                    let run = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        video_thread(
                            shared.clone(),
                            opts,
                            region,
                            fps,
                            temp,
                            want_audio,
                            webcam_latest,
                            init_tx,
                        );
                    }));
                    if let Err(p) = run {
                        shared.set_error(format!("video thread panicked: {}", panic_text(&*p)));
                    }
                })
                .context("spawn video thread")?
        });

        // Audio sources and the webcam, each on its own thread (each waits for its device
        // to open). A requested device that cannot be opened fails the recording.
        let audio = &shared;
        let (sys, mic, cam) = std::thread::scope(|s| {
            let sys = opts
                .system_audio
                .then(|| s.spawn(move || audio.open_audio(Source::Loopback)));
            let mic = opts.microphone.then(|| {
                let device = opts.mic_device.clone();
                s.spawn(move || audio.open_audio(Source::Microphone(device)))
            });
            let cam = opts.webcam.as_ref().map(|w| {
                let latest = webcam_latest.clone();
                s.spawn(move || Webcam::start(w.device.as_deref(), latest))
            });
            (sys.map(joined), mic.map(joined), cam.map(joined))
        });
        let mut failure: Option<anyhow::Error> = None;
        let mut take_audio = |r: Option<Result<_>>, what: &str| match r {
            Some(Ok((h, q))) => {
                guard.captures.push(h);
                Some(q)
            }
            Some(Err(e)) => {
                if failure.is_none() {
                    failure = Some(anyhow::Error::context(e, what.to_string()));
                }
                None
            }
            None => None,
        };
        let sys_q = take_audio(sys, "system audio capture");
        let mic_q = take_audio(mic, "microphone capture");
        let webcam = match cam {
            Some(Ok(c)) => Some(c),
            Some(Err(e)) => {
                if failure.is_none() {
                    failure = Some(e.context("webcam"));
                }
                None
            }
            None => None,
        };
        if let Some(e) = failure {
            // The guard stops and joins every worker and removes the temp file.
            drop(webcam);
            return Err(e);
        }

        let Opened {
            enc,
            encoder_name,
            backend: capture_backend,
            size: (width, height),
            fps,
        } = match init_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(v)) => v,
            // The guard stops and joins every worker and removes the temp file.
            Ok(Err(e)) => return Err(anyhow!(e)),
            Err(_) => bail!("recording initialisation timed out"),
        };

        let mic_open = mic_q.is_some();
        let mixer = if want_audio {
            let shared = shared.clone();
            let enc = enc.clone();
            Some(
                std::thread::Builder::new()
                    .name("record-audio-mix".into())
                    .spawn(move || {
                        let run = std::panic::catch_unwind(AssertUnwindSafe(|| {
                            mixer_thread(shared.clone(), enc, sys_q, mic_q)
                        }));
                        if let Err(p) = run {
                            shared.set_error(format!("audio mixer panicked: {}", panic_text(&*p)));
                        }
                    })
                    .context("spawn mixer thread")?,
            )
        } else {
            None
        };

        // Everything is running: ownership passes to the recorder.
        guard.armed = false;
        let captures = std::mem::take(&mut guard.captures);
        let video = guard.video.take();
        log::info!(
            "recording ready: {width}x{height} @ {fps} fps, encoder {encoder_name}, capture {capture_backend}"
        );
        Ok(Recorder {
            shared,
            enc: Some(enc),
            video,
            mixer,
            captures,
            webcam,
            temp_path,
            final_path: opts.output,
            width,
            height,
            encoder_name,
            capture_backend,
            fps,
            final_elapsed: None,
            finished: false,
            mic_open,
            _mf: mf_guard,
        })
    }

    /// Which screen capture backend is in use ("Windows Graphics Capture" or the
    /// "DXGI Desktop Duplication" fallback).
    pub fn capture_backend(&self) -> &'static str {
        self.capture_backend
    }

    /// Frame rate of the recording: the requested one, or 60 when a higher one needed a
    /// hardware encoder that was not available.
    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// Start the recording clock (after `prepare`; later calls do nothing). The first frame
    /// is a picture the screen capture delivered after this call (or, for a monitor whose
    /// screen does not change, its current one).
    pub fn begin(&self) {
        if self.shared.begun.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut t) = self.shared.timeline.lock() {
            *t = Timeline::new(Instant::now());
        }
        // After the timeline: the workers treat the recording as paused until they see it.
        self.shared.begun.store(true, Ordering::Release);
        log::info!("recording started");
    }

    pub fn pause(&self) {
        if !self.shared.begun.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut t) = self.shared.timeline.lock() {
            t.pause(Instant::now());
        }
        self.shared.paused.store(true, Ordering::Relaxed);
    }

    pub fn resume(&self) {
        if !self.shared.begun.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut t) = self.shared.timeline.lock() {
            t.resume(Instant::now());
        }
        self.shared.paused.store(false, Ordering::Relaxed);
    }

    pub fn status(&self) -> Status {
        Status {
            elapsed: self.final_elapsed.unwrap_or_else(|| self.shared.elapsed()),
            paused: self.shared.paused.load(Ordering::Relaxed),
            frames: self.shared.frames.load(Ordering::Relaxed),
            dropped: self.shared.dropped.load(Ordering::Relaxed),
            mic_lost: self.shared.mic_lost.load(Ordering::Relaxed),
            system_audio_lost: self.shared.sys_lost.load(Ordering::Relaxed),
            error: self.shared.error.lock().ok().and_then(|e| e.clone()),
        }
    }

    /// Whether `start_mic` can add a microphone now: the recording has an audio track (system
    /// audio or a microphone was on at start) and no microphone is open yet.
    pub fn can_add_mic(&self) -> bool {
        self.mixer.is_some() && !self.mic_open && !self.finished
    }

    /// Whether a microphone is being recorded.
    pub fn mic_open(&self) -> bool {
        self.mic_open
    }

    /// Open the microphone mid-recording and mix it in from now on. Needs an audio track
    /// (see `can_add_mic`); a no-op when a microphone is already open.
    pub fn start_mic(&mut self, device: Option<String>) -> Result<()> {
        if self.mic_open {
            return Ok(());
        }
        if self.mixer.is_none() || self.finished {
            bail!("this recording has no audio track");
        }
        let (h, q) = self
            .shared
            .open_audio(Source::Microphone(device))
            .context("microphone capture")?;
        self.captures.push(h);
        if let Ok(mut slot) = self.shared.late_mic.lock() {
            *slot = Some(q);
        }
        self.shared.mic_muted.store(false, Ordering::Relaxed);
        self.mic_open = true;
        log::info!("microphone added mid-recording");
        Ok(())
    }

    /// The output volume is nearly full; the caller should stop the recording now, while
    /// there is still room to finalize the file.
    pub fn low_disk(&self) -> bool {
        self.shared.low_disk.load(Ordering::Relaxed)
    }

    pub fn set_mic_muted(&self, muted: bool) {
        self.shared.mic_muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_system_muted(&self, muted: bool) {
        self.shared.sys_muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_webcam_visible(&self, visible: bool) {
        self.shared.webcam_visible.store(visible, Ordering::Relaxed);
    }

    pub fn set_overlays(&self, clicks: bool, keys: bool) {
        self.shared.clicks.store(clicks, Ordering::Relaxed);
        self.shared.keys.store(keys, Ordering::Relaxed);
    }

    fn teardown(&mut self) {
        if self.final_elapsed.is_none() {
            // Freeze the timeline so every worker agrees on the final duration.
            let now = Instant::now();
            self.shared.observe_clock(now);
            if let Ok(mut t) = self.shared.timeline.lock() {
                let e = t.elapsed_at(now);
                t.pause(now);
                self.final_elapsed = Some(e);
            }
        }
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.video.take() {
            let _ = h.join();
        }
        if let Some(h) = self.mixer.take() {
            let _ = h.join();
        }
        self.shared.audio_stop.store(true, Ordering::Relaxed);
        for h in self.captures.drain(..) {
            let _ = h.join();
        }
        self.webcam = None;
        // A WGC retry skipped at start runs now, in the background, for the next recording.
        crate::capture::run_wgc_probe_if_due();
    }

    /// Finalize the encoder and release it (and with it the file). The workers are joined
    /// by then, so this is the last reference.
    fn finalize_encoder(&mut self) -> Result<()> {
        let Some(enc) = self.enc.take() else {
            return Ok(());
        };
        // A worker that panicked while writing poisons the lock; what was written is still
        // worth finalizing.
        let r = enc.lock().unwrap_or_else(|p| p.into_inner()).finalize();
        drop(enc);
        r
    }

    /// Finalize the file. Blocks until the writer flushes (call from a worker thread).
    pub fn stop(mut self) -> Result<RecordingResult> {
        self.teardown();
        self.finished = true;
        let frames = self.shared.frames.load(Ordering::Relaxed);
        let err = self.shared.error.lock().ok().and_then(|e| e.clone());
        let fin = self.finalize_encoder();
        if frames == 0 {
            let _ = std::fs::remove_file(&self.temp_path);
            return Err(anyhow!(
                err.unwrap_or_else(|| "no video frames were captured".into())
            ));
        }
        if let Err(e) = fin {
            // Kept: without its index the file does not play, but the data is all there for
            // a repair tool, and deleting it would make a full disk cost the whole recording.
            log::error!(
                "recording not finalized; the unfinished file is kept at {}",
                self.temp_path.display()
            );
            return Err(e.context(format!(
                "could not finalize the recording{}",
                err.map(|m| format!(" ({m})")).unwrap_or_default()
            )));
        }
        if let Some(m) = &err {
            log::warn!("recording finished after an error: {m}");
        }
        if self.final_path.exists() {
            let _ = std::fs::remove_file(&self.final_path);
        }
        std::fs::rename(&self.temp_path, &self.final_path)
            .with_context(|| format!("cannot move recording to {}", self.final_path.display()))?;
        Ok(RecordingResult {
            path: self.final_path.clone(),
            duration: self.final_elapsed.unwrap_or_default(),
            width: self.width,
            height: self.height,
            encoder: self.encoder_name.clone(),
        })
    }

    /// Abort and delete the partial file.
    pub fn cancel(mut self) {
        self.abort();
    }

    fn abort(&mut self) {
        self.teardown();
        self.finished = true;
        let _ = self.finalize_encoder();
        if let Err(e) = std::fs::remove_file(&self.temp_path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!(
                "could not delete the cancelled recording {}: {e}",
                self.temp_path.display()
            );
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if !self.finished {
            self.abort();
        }
    }
}

/// Joins a thread that may be stuck in an OS call; false when it did not finish in time.
fn join_bounded(h: JoinHandle<()>, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while !h.is_finished() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = h.join();
    true
}

/// Owns everything `Recorder::start` has spawned until the recorder exists, so every early
/// return stops and joins the workers (releasing devices) and removes the temp file.
struct StartGuard {
    shared: Arc<Shared>,
    captures: Vec<JoinHandle<()>>,
    video: Option<JoinHandle<()>>,
    temp: PathBuf,
    armed: bool,
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.audio_stop.store(true, Ordering::Relaxed);
        let video_done = match self.video.take() {
            Some(v) => {
                let done = join_bounded(v, Duration::from_secs(10));
                if !done {
                    log::warn!("recording start failed while the video thread was still busy");
                }
                done
            }
            None => true,
        };
        for h in self.captures.drain(..) {
            let _ = h.join();
        }
        if video_done {
            let _ = std::fs::remove_file(&self.temp);
        }
        // Otherwise the video thread removes the temp file itself once it notices nobody
        // is waiting for it (see `video_thread`).
    }
}

#[allow(clippy::too_many_arguments)]
fn video_thread(
    shared: Arc<Shared>,
    opts: RecordOptions,
    region: stinkshot_core::PxRect,
    fps: u32,
    temp: PathBuf,
    want_audio: bool,
    webcam_latest: Arc<Mutex<Option<WebcamFrame>>>,
    init_tx: mpsc::Sender<InitResult>,
) {
    let _timer = TimerResolution::new();
    // Every capture call (duplication, frame acquisition, cursor position) runs on this
    // thread; Desktop Duplication refuses DPI-unaware callers on scaled displays, and a
    // duplication made from an aware thread delivers no frames to an unaware one. The app is
    // aware through its manifest; tools and test binaries are not.
    let _dpi = stinkshot_platform::dpi::ThreadPerMonitorAware::new();
    let session = match MfSession::new() {
        Ok(s) => s,
        Err(e) => {
            let _ = init_tx.send(Err(format!("{e:#}")));
            return;
        }
    };
    // The encoder first: it decides the frame rate the capture runs at.
    let init = (|| -> Result<(Capturer, Arc<Mutex<Encoder>>, u32)> {
        let vp = VideoParams {
            width: region.w as u32,
            height: region.h as u32,
            fps,
            bitrate_kbps: opts.bitrate_kbps,
        };
        let enc = Encoder::create_fitting(&temp, &vp, want_audio)?;
        let fps = enc.fps;
        let cap = match Capturer::new(region, opts.include_cursor, fps) {
            Ok(c) => c,
            Err(e) => {
                drop(enc);
                let _ = std::fs::remove_file(&temp);
                return Err(e);
            }
        };
        Ok((cap, Arc::new(Mutex::new(enc)), fps))
    })();
    let (mut cap, enc, fps) = match init {
        Ok(v) => v,
        Err(e) => {
            let _ = init_tx.send(Err(format!("{e:#}")));
            return;
        }
    };
    log::info!("capture backend: {}", cap.backend_name);
    let (encoder_name, size) = enc
        .lock()
        .map(|e| (e.encoder_name.clone(), e.size))
        .unwrap_or_default();
    // The recording clock starts with `Recorder::begin`.
    if init_tx
        .send(Ok(Opened {
            enc: enc.clone(),
            encoder_name,
            backend: cap.backend_name,
            size,
            fps,
        }))
        .is_err()
    {
        // `Recorder::start` gave up (timed out) while we were still initialising: nobody
        // will finalize this file.
        drop(cap);
        if let Ok(e) = enc.lock() {
            let _ = e.finalize();
        }
        drop(enc);
        let _ = std::fs::remove_file(&temp);
        return;
    }

    // Until this thread exits: no idle sleep or display-off in the middle of a recording.
    let _awake = KeepAwake::new();
    let out_dir = temp.parent().unwrap_or(Path::new("."));
    if let Err(e) = video_loop(
        &shared,
        &opts,
        region,
        size,
        fps,
        &mut cap,
        &enc,
        &webcam_latest,
        out_dir,
    ) {
        shared.set_error(format!("{e:#}"));
    }
    drop(cap);
    drop(session);
}

/// Holds the system and the display awake for the calling thread's lifetime. The request
/// belongs to the thread that made it, so it is made and cleared on the video thread.
struct KeepAwake;

impl KeepAwake {
    fn new() -> Self {
        use windows::Win32::System::Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        }
        KeepAwake
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        use windows::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

/// `DISK_RESERVE_BYTES`, or in a test build (`stinkshot_core::devhooks`)
/// `STINKSHOT_TEST_DISK_RESERVE_MB`, so a test can make a real volume count as nearly full.
fn disk_reserve() -> u64 {
    stinkshot_core::devhooks::var("STINKSHOT_TEST_DISK_RESERVE_MB")
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(DISK_RESERVE_BYTES, |mb| mb << 20)
}

/// Bytes the current user may still write on the volume holding `dir`.
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            windows::core::PCWSTR(wide.as_ptr()),
            Some(&mut free),
            None,
            None,
        )
        .ok()?;
    }
    Some(free)
}

#[allow(clippy::too_many_arguments)]
fn video_loop(
    shared: &Arc<Shared>,
    opts: &RecordOptions,
    region: stinkshot_core::PxRect,
    video: (u32, u32),
    fps: u32,
    cap: &mut Capturer,
    enc: &Arc<Mutex<Encoder>>,
    webcam_latest: &Arc<Mutex<Option<WebcamFrame>>>,
    out_dir: &Path,
) -> Result<()> {
    let (w, h) = (region.w as usize, region.h as usize);
    let mut sched = FrameScheduler::new(fps);
    let mut overlay = OverlayState::new();
    let fonts = OverlayFonts::load();
    if fonts.is_none() {
        log::warn!("no UI font found; key chips will not be drawn");
    }
    let mut composer = Composer::new(w, h, (video.0 as usize, video.1 as usize))?;
    let mut areas: Vec<Area> = Vec::new();
    // A frame was written (so `repeat_video` has something to repeat).
    let mut have_picture = false;
    // What the last written frame shows: the canvas generation it was converted from (None:
    // convert again, e.g. after a new capturer), whether click/key/webcam overlays were drawn
    // on it (it must be redrawn clean once they end), and where the pointer was drawn.
    // Comparing generations replaces a "new picture" flag: a picture that arrives at a poll
    // with no frame due (between deadlines, or while paused) is still converted at the next
    // deadline, so a single screen update (one typed character) is never lost and a resume
    // never shows the picture from before the pause.
    let mut shown_gen: Option<u64> = None;
    let mut shown_live = false;
    let mut shown_cursor: Option<CursorDraw> = None;
    let mut cursor = CursorTracker::new();
    // The frame deadline that HDR pictures were last converted for.
    let mut converted_for: Option<Duration> = None;
    let (ev_tx, ev_rx) = mpsc::channel();
    let mut hook: Option<InputHook> = None;
    let mut hook_failed = false;
    // Show Key Presses stays blank while a password field has focus.
    let mut password_focus: Option<PasswordFocus> = None;
    let mut password_focus_failed = false;
    let accent = opts.accent;
    let webcam_enabled = opts.webcam.clone();
    let mut start_wall = Instant::now();
    let mut was_paused = false;
    let mut disk_checked = Instant::now();
    let disk_reserve = disk_reserve();
    // `Recorder::begin` has been seen (until then nothing is written).
    let mut begun = false;

    while !shared.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        shared.observe_clock(now);
        if now.duration_since(disk_checked) >= DISK_CHECK_EVERY {
            disk_checked = now;
            // An unreadable volume (None) is left to the write errors.
            if let Some(free) = free_space(out_dir)
                && free < disk_reserve
                && !shared.low_disk.swap(true, Ordering::Relaxed)
            {
                log::warn!(
                    "recording: only {} MB free on the output volume",
                    free >> 20
                );
            }
        }
        let clicks = shared.clicks.load(Ordering::Relaxed);
        let keys = shared.keys.load(Ordering::Relaxed);

        // Input hook only exists while an overlay that needs it is enabled.
        if (clicks || keys) && hook.is_none() && !hook_failed {
            match std::panic::catch_unwind(AssertUnwindSafe(|| InputHook::install(ev_tx.clone()))) {
                Ok(Ok(h)) => hook = Some(h),
                Ok(Err(e)) => {
                    log::warn!("input hook unavailable: {e:#}");
                    hook_failed = true;
                }
                Err(_) => {
                    log::warn!("input hook unavailable (not implemented)");
                    hook_failed = true;
                }
            }
        } else if !clicks && !keys && hook.is_some() {
            hook = None;
            overlay.clear();
        }
        if keys && password_focus.is_none() && !password_focus_failed {
            match std::panic::catch_unwind(PasswordFocus::start) {
                Ok(Ok(w)) => password_focus = Some(w),
                Ok(Err(e)) => {
                    log::warn!("password focus watch unavailable: {e:#}");
                    password_focus_failed = true;
                }
                Err(_) => {
                    log::warn!("password focus watch unavailable (not implemented)");
                    password_focus_failed = true;
                }
            }
        } else if !keys {
            password_focus = None;
        }
        let in_password = password_focus.as_ref().is_some_and(|w| w.is_password());

        if !begun && shared.begun.load(Ordering::Acquire) {
            // The recording proper starts: the first frame must be captured from now on
            // (not, say, the countdown window that was on screen until just before).
            begun = true;
            cap.restart_frames();
            start_wall = now;
            shown_gen = None;
        }
        let (elapsed, paused) = match shared.timeline.lock() {
            Ok(t) => (t.elapsed_at(now), t.is_paused() || !begun),
            Err(_) => bail!("timeline lock poisoned"),
        };
        if paused != was_paused {
            if paused {
                overlay.release_all(elapsed);
            }
            was_paused = paused;
        }
        while let Ok((t, ev)) = ev_rx.try_recv() {
            if paused {
                continue;
            }
            let at = shared
                .timeline
                .lock()
                .map(|tl| tl.elapsed_at(t))
                .unwrap_or(elapsed);
            match ev {
                InputEvent::MouseDown { pos, button } if clicks => overlay.mouse_down(
                    (pos.x - region.x) as f32,
                    (pos.y - region.y) as f32,
                    map_button(button),
                    at,
                ),
                InputEvent::MouseUp { pos, button } if clicks => overlay.mouse_up(
                    (pos.x - region.x) as f32,
                    (pos.y - region.y) as f32,
                    map_button(button),
                    at,
                ),
                InputEvent::KeyDown { label, vk } if keys && !in_password => {
                    overlay.key_down(vk, &label, at)
                }
                InputEvent::KeyUp { vk } if keys => overlay.key_up(vk, at),
                _ => {}
            }
        }
        overlay.prune(elapsed);

        let next = sched.next_deadline();
        let convert = !paused
            && next.saturating_sub(elapsed) <= PRECOPY_LEAD
            && converted_for.replace(next) != Some(next);
        let stats = match cap.poll(convert) {
            Ok(s) => s,
            // The display changed under the capture (resolution, arrangement, a monitor
            // going to sleep). Hold the last picture and capture the same region again.
            Err(e) if e.is::<DisplayLost>() => {
                log::warn!("recording: the display changed, restarting the screen capture");
                cap.release_displays();
                match reopen_capturer(shared, region, opts.include_cursor, fps) {
                    Some(new) => {
                        log::info!("recording: screen capture restarted ({})", new.backend_name);
                        *cap = new;
                        start_wall = Instant::now();
                        // Generations restart with the new capturer.
                        shown_gen = None;
                        shown_cursor = None;
                        continue;
                    }
                    None if shared.stop.load(Ordering::Relaxed) => break,
                    None => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        shared
            .dropped
            .fetch_add(stats.dropped as u64, Ordering::Relaxed);

        let since_start = now.duration_since(start_wall);
        // Every monitor delivered a picture since the start (since `begin` once begun); or
        // the screen is static and what the capture holds is current; or, after a second,
        // whatever there is (a monitor that never delivers must not hold up the rest).
        let ready = cap.all_fresh()
            || (begun && since_start >= SETTLE_AFTER_BEGIN && cap.has_all_frames())
            || (cap.has_any_frame() && since_start > Duration::from_secs(1));
        if !ready && begun && since_start > FIRST_FRAME_TIMEOUT {
            bail!("the screen capture delivered no frames");
        }

        let show_webcam = webcam_enabled.is_some() && shared.webcam_visible.load(Ordering::Relaxed);
        let mut deadline_wall = now + Duration::from_millis(10);
        if ready && !paused {
            let due = sched.due(elapsed);
            if !due.is_empty() {
                let pointer = if cap.needs_cursor_overlay() {
                    cursor.current(cap.region(), w, h)
                } else {
                    None
                };
                let bubble = match (&webcam_enabled, webcam_latest.lock()) {
                    (Some(wc), Ok(cam)) if show_webcam && cam.is_some() => {
                        let d = bubble_diameter(wc.diameter, w, h);
                        let margin = (24.0 * ui_scale(h as u32)) as i32;
                        let (x, y) = webcam_origin(wc.corner, d as i32, w as i32, h as i32, margin);
                        Some((cam, x, y, d))
                    }
                    _ => None,
                };
                let live = bubble.is_some() || overlay.is_active(elapsed, clicks, keys);
                let fresh = shown_gen != Some(cap.latest_gen());
                let pts = pts_hns(due.start, fps);
                let dur = pts_hns(due.start + 1, fps) - pts;
                let mut wrote = false;
                if fresh || live || shown_live || pointer != shown_cursor {
                    // The picture on the screen, or the last one again with new drawings.
                    let picture = if fresh {
                        cap.read(PRECOPY_MAX_AGE)
                    } else {
                        cap.read_shown()
                    };
                    let mapped = match picture {
                        Ok(m) => m,
                        // The capture device is gone: the next poll reports it too and
                        // takes the restart path above. These frames are skipped.
                        Err(e) if e.is::<DisplayLost>() => continue,
                        Err(e) => return Err(e),
                    };
                    let (src, stride) = (mapped.bytes(h), mapped.stride);
                    areas.clear();
                    areas.extend(pointer.map(|p| p.rect).filter(|r| r.2 > 0 && r.3 > 0));
                    overlay.areas(&mut areas, elapsed, clicks, keys, fonts.as_ref(), w, h);
                    if let Some((_, x, y, d)) = &bubble {
                        areas.extend(webcam_area(*x, *y, *d, w, h));
                    }
                    composer.draw(src, stride, &areas, |canvas| {
                        if let Some(p) = &pointer {
                            cursor.draw(p, canvas.data_mut(), w);
                        }
                        overlay.render(canvas, elapsed, accent, clicks, keys, fonts.as_ref());
                        if let Some((cam, x, y, d)) = &bubble
                            && let Some(cam) = cam.as_ref()
                        {
                            draw_webcam_bubble(canvas, cam, *x, *y, *d, ui_scale(h as u32));
                        }
                    });
                    drop(bubble);
                    enc.lock()
                        .map_err(|_| anyhow!("encoder lock poisoned"))?
                        .write_video_with(pts, dur, |dst, prev| {
                            composer.write(src, stride, prev.filter(|_| !fresh), dst);
                            Ok(())
                        })?;
                    shown_gen = Some(mapped.generation);
                    shown_live = live;
                    shown_cursor = pointer;
                    wrote = true;
                }
                let guard = enc.lock().map_err(|_| anyhow!("encoder lock poisoned"))?;
                if wrote {
                    have_picture = true;
                    shared.frames.fetch_add(1, Ordering::Relaxed);
                }
                // Nothing new, or frames the loop was late for: the last frame again.
                for idx in due.start + wrote as u64..due.end {
                    let pts = pts_hns(idx, fps);
                    if guard.repeat_video(pts, pts_hns(idx + 1, fps) - pts)? {
                        shared.frames.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            let ahead = sched.next_deadline().saturating_sub(elapsed);
            if ahead <= PRECOPY_LEAD {
                // Copy the newest picture now so it can be read at the deadline without
                // waiting for the GPU.
                cap.precopy();
                deadline_wall = now + ahead;
            } else {
                deadline_wall = now + ahead - PRECOPY_LEAD;
            }
        }
        sleep_until(deadline_wall.min(Instant::now() + Duration::from_millis(10)));
    }

    // Final pad so the video is as long as the recording (static tail).
    if have_picture {
        let elapsed = shared
            .timeline
            .lock()
            .map(|t| t.elapsed_at(Instant::now()))
            .unwrap_or_default();
        let due = sched.due(elapsed);
        if !due.is_empty() {
            let guard = enc.lock().map_err(|_| anyhow!("encoder lock poisoned"))?;
            for idx in due {
                let pts = pts_hns(idx, fps);
                if guard.repeat_video(pts, pts_hns(idx + 1, fps) - pts)? {
                    shared.frames.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    Ok(())
}

/// Build a new capturer for `region` after the display changed, trying for a short while:
/// right after a mode change the outputs are often not ready yet.
fn reopen_capturer(
    shared: &Shared,
    region: stinkshot_core::PxRect,
    include_cursor: bool,
    fps: u32,
) -> Option<Capturer> {
    let deadline = Instant::now() + DISPLAY_RETRY_FOR;
    while Instant::now() < deadline && !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(DISPLAY_RETRY_EVERY);
        // Waiting here is recording time (held picture), not a clock gap.
        shared.observe_clock(Instant::now());
        let new = Capturer::new(region, include_cursor, fps);
        shared.observe_clock(Instant::now());
        match new {
            Ok(c) => return Some(c),
            Err(e) => log::debug!("recording: screen capture not back yet: {e:#}"),
        }
    }
    None
}

fn map_button(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

fn mixer_thread(
    shared: Arc<Shared>,
    enc: Arc<Mutex<Encoder>>,
    sys_q: Option<Arc<Mutex<SourceQueue>>>,
    mic_q: Option<Arc<Mutex<SourceQueue>>>,
) {
    let _timer = TimerResolution::new();
    let _priority = AudioPriority::new();
    for q in [&sys_q, &mic_q].into_iter().flatten() {
        if let Ok(mut q) = q.lock() {
            q.clear();
        }
    }
    let mut emitted: u64 = 0; // output frames written so far
    let mut buf_sys = Vec::new();
    let mut buf_mic = Vec::new();
    let mut mixed = Vec::new();
    let mut pcm = Vec::new();
    loop {
        let stopping = shared.stop.load(Ordering::Relaxed);
        // A microphone switched on mid-recording joins here (starts empty, so silence
        // until its first packets arrive).
        let late = if mic_q.is_none() {
            shared.late_mic.lock().ok().and_then(|g| g.clone())
        } else {
            None
        };
        let mic_now = mic_q.clone().or(late);
        let now = Instant::now();
        shared.observe_clock(now);
        let (elapsed, paused) = match shared.timeline.lock() {
            Ok(t) => (t.elapsed_at(now), t.is_paused()),
            Err(_) => return,
        };
        if paused && !stopping {
            // drop audio captured while paused so resume starts clean
            for q in [&sys_q, &mic_now].into_iter().flatten() {
                if let Ok(mut q) = q.lock() {
                    q.clear();
                }
            }
        } else {
            let target = (elapsed.as_secs_f64() * OUT_RATE as f64) as u64;
            let mut required = target.saturating_sub(emitted);
            if required >= 960 || (stopping && required > 0) {
                // One second per sample at most: a clock jump must not turn into one
                // enormous buffer (or overflow the sample's 32-bit byte length).
                while required > 0 {
                    let n = required.min(MAX_AUDIO_WRITE_FRAMES as u64) as usize;
                    let pull =
                        |q: &Option<Arc<Mutex<SourceQueue>>>, muted: bool, out: &mut Vec<f32>| {
                            out.clear();
                            if let Some(q) = q
                                && let Ok(mut q) = q.lock()
                            {
                                q.pull(n, MAX_AUDIO_LEAD_FRAMES, out);
                                if muted {
                                    out.iter_mut().for_each(|s| *s = 0.0);
                                }
                            }
                        };
                    pull(
                        &sys_q,
                        shared.sys_muted.load(Ordering::Relaxed),
                        &mut buf_sys,
                    );
                    pull(
                        &mic_now,
                        shared.mic_muted.load(Ordering::Relaxed),
                        &mut buf_mic,
                    );
                    mixed.clear();
                    mixed.resize(n * 2, 0.0);
                    mix(&mut mixed, &[&buf_sys, &buf_mic]);
                    pcm.clear();
                    to_pcm16(&mixed, &mut pcm);
                    let pts = (emitted as u128 * 10_000_000 / OUT_RATE as u128) as i64;
                    let dur = (n as u128 * 10_000_000 / OUT_RATE as u128) as i64;
                    let res = match enc.lock() {
                        Ok(e) => e.write_audio(&pcm, pts, dur),
                        Err(_) => return,
                    };
                    if let Err(e) = res {
                        shared.set_error(format!("audio write failed: {e:#}"));
                        return;
                    }
                    emitted += n as u64;
                    required -= n as u64;
                }
            }
        }
        if stopping {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_reads_the_temp_volume() {
        assert!(free_space(&std::env::temp_dir()).is_some_and(|b| b > 0));
    }
}
