//! Playing recordings and GIFs inside the app: History's live cards and its player.
//!
//! `Player::open` returns at once. A worker thread opens the file, decodes frames in order,
//! scales them to fit the asked size and queues a few ahead; `poll` hands out the frame that
//! is due. The clock is the wall clock, pulled toward the sound card's position while sound
//! plays, so picture and sound stay together through a long recording. A second thread
//! feeds the sound card (videos with a sound track, when sound is asked for).
//!
//! Seeking bumps an epoch number; frames decoded for an older one are dropped. While a
//! seek is being decoded, newer seeks (dragging the scrubber) wait and only the latest goes.
//!
//! GIFs are decoded here (every OS); videos need the platform reader, and sound the platform
//! output (both Windows for now). A GIF always loops; a video loops when asked to (silent
//! previews) and otherwise stops at its end.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::audio_out::{AudioOut, RATE};
use crate::convert::{fit_within, scale_4ch};
use crate::gifdec::{self, GifFrames};
use crate::mf::ComGuard;
use crate::mfread::{Reader, VideoOut};
use crate::yuv::nv12_to_rgba;

/// How a file is played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayOptions {
    /// Frames are scaled down to fit this box, in pixels (never up). 0 = no limit.
    pub max_w: u32,
    pub max_h: u32,
    /// Play the sound track (videos).
    pub sound: bool,
    /// Start over at the end. GIFs loop either way.
    pub looping: bool,
    /// Start playing as soon as the first frame is ready (otherwise show it and wait).
    pub autoplay: bool,
    /// Start with the sound muted (`set_muted` changes it).
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayInfo {
    /// One pass through the file.
    pub duration: Duration,
    /// Picture size in the file.
    pub width: u32,
    pub height: u32,
    pub is_gif: bool,
    /// The file has a sound track (it may still play silent: no device, or sound off).
    pub has_sound: bool,
}

/// A frame to show: RGBA (straight alpha; opaque for video), top-down, tightly packed.
pub struct PlayFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Where it sits in the file.
    pub at: Duration,
}

/// Frames decoded ahead of the one on screen.
const AHEAD: usize = 3;
/// Larger gaps between the wall clock and the sound card are jumped, smaller ones eased.
const SNAP_HNS: i64 = 2_000_000;

enum VCmd {
    Seek { hns: i64, epoch: u64 },
    Size(u32, u32),
}

enum VMsg {
    Info(PlayInfo),
    Frame {
        epoch: u64,
        /// Start on the play clock (grows across loops) and length, 100 ns.
        pts: i64,
        dur: i64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// The last frame of `epoch` has been sent (not looping).
    End {
        epoch: u64,
    },
    Error(String),
}

enum ACmd {
    Play,
    Pause,
    Seek(i64),
    Gain(f32),
}

/// What the sound thread reports back.
#[derive(Default)]
struct SoundState {
    /// Position heard now (100 ns) and when that was measured.
    pos: Option<(i64, Instant)>,
    /// Sound is being played (the file has a track and a device took it).
    live: bool,
    /// Everything up to the end of the track has been heard.
    drained: bool,
}

type Waker = Arc<dyn Fn() + Send + Sync>;

struct Shown {
    epoch: u64,
    pts: i64,
    dur: i64,
}

pub struct Player {
    vtx: Sender<VCmd>,
    vrx: Receiver<VMsg>,
    atx: Option<Sender<ACmd>>,
    sound: Arc<Mutex<SoundState>>,
    stop: Arc<AtomicBool>,
    opts: PlayOptions,
    info: Option<PlayInfo>,
    error: Option<String>,
    epoch: u64,
    seek_in_flight: bool,
    pending_seek: Option<i64>,
    /// Clock: position `base` (100 ns) at `since`; `since` is None while stopped.
    base: i64,
    since: Option<Instant>,
    /// Wants to be playing (the clock waits for the first frame before it runs).
    playing: bool,
    /// The clock runs (or would, if playing): false until the first frame of the file or of
    /// a seek is in, so neither costs frames at the start.
    started: bool,
    /// Where the seek being decoded is going.
    seek_to: Option<i64>,
    next: Option<VMsg>,
    shown: Option<Shown>,
    end_epoch: Option<u64>,
    ended: bool,
    muted: bool,
}

impl Player {
    /// Start opening `path`. Never blocks: problems show up in `error`. `wake` is called
    /// from worker threads when something new is ready (a UI's repaint request).
    pub fn open(path: &Path, opts: PlayOptions, wake: impl Fn() + Send + Sync + 'static) -> Player {
        let wake: Waker = Arc::new(wake);
        let stop = Arc::new(AtomicBool::new(false));
        let (vtx, vcmd) = channel();
        let (vmsg, vrx) = sync_channel(AHEAD);
        let is_gif = gifdec::is_gif(path);
        {
            let (path, stop, wake) = (path.to_path_buf(), stop.clone(), wake.clone());
            let spawned = std::thread::Builder::new()
                .name("player-video".into())
                .spawn(move || video_thread(path, is_gif, opts, vcmd, vmsg, stop, wake));
            if let Err(e) = spawned {
                log::warn!("player: cannot start the video thread: {e}");
            }
        }
        let sound = Arc::new(Mutex::new(SoundState::default()));
        let atx = (opts.sound && !is_gif).then(|| {
            let (atx, arx) = channel();
            if opts.muted {
                let _ = atx.send(ACmd::Gain(0.0));
            }
            let (path, stop, state, wake) = (
                path.to_path_buf(),
                stop.clone(),
                sound.clone(),
                wake.clone(),
            );
            let spawned = std::thread::Builder::new()
                .name("player-sound".into())
                .spawn(move || sound_thread(path, arx, state, stop, wake));
            if let Err(e) = spawned {
                log::warn!("player: cannot start the sound thread: {e}");
            }
            atx
        });
        Player {
            vtx,
            vrx,
            atx,
            sound,
            stop,
            opts,
            info: None,
            error: None,
            epoch: 0,
            seek_in_flight: false,
            pending_seek: None,
            base: 0,
            since: None,
            playing: opts.autoplay,
            started: false,
            seek_to: None,
            next: None,
            shown: None,
            end_epoch: None,
            ended: false,
            muted: opts.muted,
        }
    }

    pub fn info(&self) -> Option<&PlayInfo> {
        self.info.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Playing (or about to, once the first frame is in).
    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Stopped at the end (not looping).
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Sound is coming out (the file has a track and a device took it).
    pub fn sound_live(&self) -> bool {
        self.sound.lock().map(|s| s.live).unwrap_or(false)
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.send_sound(ACmd::Gain(if muted { 0.0 } else { 1.0 }));
    }

    /// Frames from now on fit `w` x `h` pixels.
    pub fn set_max_size(&mut self, w: u32, h: u32) {
        if (w, h) != (self.opts.max_w, self.opts.max_h) {
            self.opts.max_w = w;
            self.opts.max_h = h;
            let _ = self.vtx.send(VCmd::Size(w, h));
        }
    }

    pub fn play(&mut self) {
        if self.ended {
            self.ended = false;
            self.seek(Duration::ZERO);
        }
        if !self.playing {
            self.playing = true;
            if self.started {
                self.since = Some(Instant::now());
                self.send_sound(ACmd::Play);
            }
        }
    }

    pub fn pause(&mut self) {
        if self.playing {
            self.base = self.clock();
            self.since = None;
            self.playing = false;
            self.send_sound(ACmd::Pause);
        }
    }

    pub fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Jump to `to` (clamped to the file). Shows the frame there even while paused.
    pub fn seek(&mut self, to: Duration) {
        let mut hns = (to.as_nanos() / 100).min(i64::MAX as u128) as i64;
        if let Some(i) = &self.info {
            let dur = (i.duration.as_nanos() / 100) as i64;
            if dur > 0 {
                hns = hns.min(dur.saturating_sub(1));
            }
        }
        self.ended = false;
        self.base = hns;
        if self.seek_in_flight {
            self.pending_seek = Some(hns);
        } else {
            self.send_seek(hns);
        }
    }

    fn send_seek(&mut self, hns: i64) {
        self.epoch += 1;
        self.seek_in_flight = true;
        self.end_epoch = None;
        self.next = None;
        // Hold the clock (and the sound) at the target until its frame is in.
        self.base = hns;
        self.since = None;
        self.started = false;
        self.seek_to = Some(hns);
        if self.playing {
            self.send_sound(ACmd::Pause);
        }
        let _ = self.vtx.send(VCmd::Seek {
            hns,
            epoch: self.epoch,
        });
        self.send_sound(ACmd::Seek(hns));
        // Unblock the decoder if it is waiting on a full queue; keep what is not a frame.
        loop {
            match self.vrx.try_recv() {
                Ok(m @ (VMsg::Info(_) | VMsg::Error(_))) => self.take(m),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    fn send_sound(&self, cmd: ACmd) {
        if let Some(a) = &self.atx {
            let _ = a.send(cmd);
        }
    }

    fn take(&mut self, m: VMsg) {
        match m {
            VMsg::Info(i) => self.info = Some(i),
            VMsg::Error(e) => self.error = Some(e),
            VMsg::End { epoch } if epoch == self.epoch => self.end_epoch = Some(epoch),
            VMsg::End { .. } => {}
            f @ VMsg::Frame { .. } => self.next = Some(f),
        }
    }

    /// Play clock in 100 ns (grows across loops).
    fn clock(&self) -> i64 {
        match self.since {
            Some(s) => self.base + (s.elapsed().as_nanos() / 100) as i64,
            None => self.base,
        }
    }

    /// Ease the clock toward the sound card's (when sound plays).
    fn follow_sound(&mut self) {
        if self.since.is_none() {
            return;
        }
        let heard = match self.sound.lock() {
            Ok(s) if s.live && !s.drained => s.pos,
            _ => None,
        };
        let Some((pos, at)) = heard else { return };
        let age = at.elapsed();
        if age > Duration::from_millis(250) {
            return;
        }
        let audio_now = pos + (age.as_nanos() / 100) as i64;
        let diff = audio_now - self.clock();
        if diff.abs() > SNAP_HNS {
            self.base += diff;
        } else {
            self.base += diff / 16;
        }
    }

    /// Where playback is in the file.
    pub fn position(&self) -> Duration {
        let mut t = self.clock().max(0);
        if let Some(i) = &self.info {
            let dur = (i.duration.as_nanos() / 100) as i64;
            if dur > 0 && (i.is_gif || self.opts.looping) {
                t %= dur;
            } else if dur > 0 {
                t = t.min(dur);
            }
        }
        Duration::from_nanos(t as u64 * 100)
    }

    /// The new frame to show, if one is due. Call on every UI frame.
    pub fn poll(&mut self) -> Option<PlayFrame> {
        self.follow_sound();
        let mut out: Option<PlayFrame> = None;
        loop {
            if self.next.is_none() {
                match self.vrx.try_recv() {
                    Ok(m) => {
                        self.take(m);
                        continue;
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
            let Some(VMsg::Frame {
                epoch, pts, dur, ..
            }) = &self.next
            else {
                break;
            };
            let (epoch, pts, dur) = (*epoch, *pts, *dur);
            if epoch != self.epoch {
                self.next = None;
                continue;
            }
            if self.seek_in_flight {
                self.seek_in_flight = false;
                if let Some(p) = self.pending_seek.take() {
                    // Show this one while the newer seek decodes.
                    if let Some(VMsg::Frame {
                        width,
                        height,
                        rgba,
                        ..
                    }) = self.next.take()
                    {
                        self.shown = Some(Shown { epoch, pts, dur });
                        out = Some(PlayFrame {
                            width,
                            height,
                            rgba,
                            at: Duration::from_nanos(pts.max(0) as u64 * 100),
                        });
                    }
                    self.send_seek(p);
                    break;
                }
            }
            if !self.started {
                // The clock starts with the first frame, so opening the file or seeking
                // costs no frames.
                self.started = true;
                self.base = self.seek_to.take().map_or(pts, |t| t.max(pts));
                if self.playing {
                    self.since = Some(Instant::now());
                    self.send_sound(ACmd::Play);
                }
            }
            let now = self.clock();
            // Due when it has started; the first frame after a seek is due at once.
            let fresh = self.shown.as_ref().is_none_or(|s| s.epoch != epoch);
            if pts > now && !fresh {
                break;
            }
            if let Some(VMsg::Frame {
                width,
                height,
                rgba,
                ..
            }) = self.next.take()
            {
                self.shown = Some(Shown { epoch, pts, dur });
                out = Some(PlayFrame {
                    width,
                    height,
                    rgba,
                    at: Duration::from_nanos(pts.max(0) as u64 * 100),
                });
            }
        }
        // Stop at the end once the last frame has had its time.
        if self.playing
            && self.next.is_none()
            && self.end_epoch == Some(self.epoch)
            && let Some(s) = &self.shown
            && s.epoch == self.epoch
            && self.clock() >= s.pts + s.dur.max(1)
        {
            self.base = s.pts + s.dur.max(1);
            self.since = None;
            self.playing = false;
            self.ended = true;
            self.send_sound(ACmd::Pause);
        }
        if let Some(f) = &mut out
            && let Some(i) = &self.info
        {
            let dur = i.duration.as_nanos() as u64 / 100;
            let t = f.at.as_nanos() as u64 / 100;
            if dur > 0 && (i.is_gif || self.opts.looping) {
                f.at = Duration::from_nanos((t % dur) * 100);
            }
        }
        out
    }

    /// How soon `poll` should run again (None: nothing is scheduled; a worker wakes the UI
    /// when something arrives).
    pub fn wake_in(&self) -> Option<Duration> {
        if !self.playing || !self.started {
            return None;
        }
        match &self.next {
            Some(VMsg::Frame { pts, .. }) => {
                let d = (*pts - self.clock()).max(0);
                Some(Duration::from_nanos(d as u64 * 100))
            }
            // Waiting on the decoder, or for the last frame's time to run out.
            _ => Some(Duration::from_millis(16)),
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------------------
// Video thread
// ---------------------------------------------------------------------------------------

/// Decodes frames in file order, scaled to the asked size.
enum Source {
    Gif {
        path: PathBuf,
        frames: Box<GifFrames>,
    },
    Video {
        rd: Reader,
        nv12: bool,
        tight: Vec<u8>,
        frame_hns: i64,
    },
}

/// One decoded frame: start and length (100 ns), size and RGBA.
type Decoded = (i64, i64, u32, u32, Vec<u8>);

impl Source {
    fn open(path: &Path, is_gif: bool) -> Result<(Source, PlayInfo)> {
        if is_gif {
            let (w, h, total) = gifdec::probe(path)?;
            if w == 0 || h == 0 {
                bail!("{} has no picture", path.display());
            }
            let frames = GifFrames::open(path)?;
            let info = PlayInfo {
                duration: Duration::from_nanos(total.max(0) as u64 * 100),
                width: w,
                height: h,
                is_gif: true,
                has_sound: false,
            };
            return Ok((
                Source::Gif {
                    path: path.to_path_buf(),
                    frames: Box::new(frames),
                },
                info,
            ));
        }
        // NV12 straight from the decoder when it offers it; RGB32 through the video
        // processor otherwise (10-bit and other formats).
        let (rd, nv12) = match Reader::open_as(path, Some(VideoOut::Nv12), false) {
            Ok(r) => (r, true),
            Err(e) => {
                log::debug!("player: NV12 decode refused ({e:#}), using RGB32");
                (Reader::open_as(path, Some(VideoOut::Bgra), false)?, false)
            }
        };
        if !rd.has_video || rd.width == 0 || rd.height == 0 {
            bail!("{} has no video stream", path.display());
        }
        let frame_hns = if rd.fps >= 1.0 {
            (1e7 / rd.fps as f64) as i64
        } else {
            333_333
        };
        let info = PlayInfo {
            duration: Duration::from_nanos(rd.duration_hns.max(0) as u64 * 100),
            width: rd.width,
            height: rd.height,
            is_gif: false,
            has_sound: rd.has_audio,
        };
        Ok((
            Source::Video {
                rd,
                nv12,
                tight: Vec::new(),
                frame_hns,
            },
            info,
        ))
    }

    /// Back to the start.
    fn rewind(&mut self) -> Result<()> {
        match self {
            Source::Gif { path, frames } => **frames = GifFrames::open(path)?,
            Source::Video { rd, .. } => rd.seek(0)?,
        }
        Ok(())
    }

    fn seek(&mut self, hns: i64) -> Result<()> {
        match self {
            // Frames build on each other: decode again from the top.
            Source::Gif { .. } => self.rewind(),
            Source::Video { rd, .. } => rd.seek(hns),
        }
    }

    /// The next frame, skipped (not scaled) when it ends at or before `skip_to`.
    fn next(&mut self, max: (u32, u32), skip_to: i64) -> Result<Option<Option<Decoded>>> {
        match self {
            Source::Gif { frames, .. } => {
                let (w, h) = (frames.width as u32, frames.height as u32);
                let Some((t, d, canvas)) = frames.next()? else {
                    return Ok(None);
                };
                if t + d <= skip_to {
                    return Ok(Some(None));
                }
                let (dw, dh) = fit_within(w, h, max.0, max.1);
                let rgba = if (dw, dh) == (w, h) {
                    canvas.to_vec()
                } else {
                    scale_4ch(canvas, w as usize, h as usize, dw as usize, dh as usize)
                };
                Ok(Some(Some((t, d, dw, dh, rgba))))
            }
            Source::Video {
                rd,
                nv12,
                tight,
                frame_hns,
            } => {
                let (w, h) = (rd.width, rd.height);
                let yuv = rd.yuv;
                let (dw, dh) = fit_within(w, h, max.0, max.1);
                if *nv12 {
                    let (ew, eh) = ((w & !1) as usize, (h & !1) as usize);
                    tight.resize(ew * eh * 3 / 2, 0);
                    let got = rd.read_video_nv12(|f| {
                        let skip = f.pts_hns + f.dur_hns.max(1) <= skip_to;
                        if !skip {
                            f.copy_to(tight, ew, eh)?;
                        }
                        Ok((f.pts_hns, f.dur_hns, skip))
                    })?;
                    let Some((pts, dur, skip)) = got else {
                        return Ok(None);
                    };
                    if skip {
                        return Ok(Some(None));
                    }
                    let dur = if dur > 0 { dur } else { *frame_hns };
                    let rgba = nv12_to_rgba(tight, ew, eh, dw as usize, dh as usize, yuv);
                    Ok(Some(Some((pts, dur, dw, dh, rgba))))
                } else {
                    let Some(f) = rd.read_video()? else {
                        return Ok(None);
                    };
                    let dur = if f.dur_hns > 0 { f.dur_hns } else { *frame_hns };
                    if f.pts_hns + dur <= skip_to {
                        return Ok(Some(None));
                    }
                    let mut px = if (dw, dh) == (w, h) {
                        f.bgra
                    } else {
                        scale_4ch(&f.bgra, w as usize, h as usize, dw as usize, dh as usize)
                    };
                    for p in px.as_chunks_mut::<4>().0 {
                        p.swap(0, 2);
                    }
                    Ok(Some(Some((f.pts_hns, dur, dw, dh, px))))
                }
            }
        }
    }
}

fn video_thread(
    path: PathBuf,
    is_gif: bool,
    opts: PlayOptions,
    cmds: Receiver<VCmd>,
    out: SyncSender<VMsg>,
    stop: Arc<AtomicBool>,
    wake: Waker,
) {
    let _com = ComGuard::new();
    let send = |m: VMsg| -> bool {
        let ok = out.send(m).is_ok();
        wake();
        ok
    };
    let (mut src, info) = match Source::open(&path, is_gif) {
        Ok(v) => v,
        Err(e) => {
            log::debug!("player: cannot open {}: {e:#}", path.display());
            send(VMsg::Error(format!("{e:#}")));
            return;
        }
    };
    let looping = info.is_gif || opts.looping;
    if !send(VMsg::Info(info)) {
        return;
    }
    let mut max = (opts.max_w, opts.max_h);
    let mut epoch = 0u64;
    let mut skip_to = i64::MIN;
    // Added to every pts: one loop's length per pass, so the clock keeps growing.
    let mut loop_base = 0i64;
    let mut last_end = 0i64;
    let mut sent_in_pass = 0usize;
    let mut idle = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let cmd = if idle {
            match cmds.recv_timeout(Duration::from_millis(200)) {
                Ok(c) => Some(c),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return,
            }
        } else {
            match cmds.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        };
        match cmd {
            Some(VCmd::Size(w, h)) => {
                max = (w, h);
                continue;
            }
            Some(VCmd::Seek { hns, epoch: g }) => {
                epoch = g;
                loop_base = 0;
                last_end = 0;
                sent_in_pass = 0;
                idle = false;
                skip_to = hns;
                if let Err(e) = src.seek(hns) {
                    log::debug!("player: seek failed: {e:#}");
                }
                continue;
            }
            None => {}
        }
        match src.next(max, skip_to) {
            Ok(Some(Some((pts, dur, w, h, rgba)))) => {
                last_end = last_end.max(pts + dur);
                sent_in_pass += 1;
                let m = VMsg::Frame {
                    epoch,
                    pts: loop_base + pts,
                    dur,
                    width: w,
                    height: h,
                    rgba,
                };
                if !send(m) {
                    return;
                }
            }
            Ok(Some(None)) => {}
            Ok(None) => {
                // A single picture (or nothing) does not need to loop.
                if looping && sent_in_pass > 1 && last_end > 0 {
                    loop_base += last_end;
                    last_end = 0;
                    sent_in_pass = 0;
                    skip_to = i64::MIN;
                    if let Err(e) = src.rewind() {
                        send(VMsg::Error(format!("{e:#}")));
                        idle = true;
                    }
                } else {
                    if !send(VMsg::End { epoch }) {
                        return;
                    }
                    idle = true;
                }
            }
            Err(e) => {
                log::debug!("player: decode failed: {e:#}");
                send(VMsg::Error(format!("{e:#}")));
                send(VMsg::End { epoch });
                idle = true;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Sound thread
// ---------------------------------------------------------------------------------------

fn sound_thread(
    path: PathBuf,
    cmds: Receiver<ACmd>,
    state: Arc<Mutex<SoundState>>,
    stop: Arc<AtomicBool>,
    wake: Waker,
) {
    let _com = ComGuard::new();
    let mut rd = match Reader::open(&path, false, true) {
        Ok(r) if r.has_audio => r,
        Ok(_) => return,
        Err(e) => {
            log::debug!("player: no sound from {}: {e:#}", path.display());
            return;
        }
    };
    let dev = match AudioOut::open() {
        Ok(d) => d,
        Err(e) => {
            log::info!("player: no playback device, playing silent: {e:#}");
            return;
        }
    };
    if let Ok(mut s) = state.lock() {
        s.live = true;
        s.pos = Some((0, Instant::now()));
    }
    wake();
    if let Err(e) = feed(&mut rd, &dev, &cmds, &state, &stop) {
        log::info!("player: sound stopped: {e:#}");
    }
    if let Ok(mut s) = state.lock() {
        s.live = false;
    }
}

fn feed(
    rd: &mut Reader,
    dev: &AudioOut,
    cmds: &Receiver<ACmd>,
    state: &Mutex<SoundState>,
    stop: &AtomicBool,
) -> Result<()> {
    let mut playing = false;
    let mut gain = 1.0f32;
    let mut base = 0i64;
    let mut written = 0u64;
    let mut pcm: Vec<i16> = Vec::new();
    let mut at = 0usize;
    let mut eos = false;
    let mut trim_to: Option<i64> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let full = dev.free()? == 0 || (eos && at >= pcm.len());
        let cmd = if full && !playing {
            match cmds.recv_timeout(Duration::from_millis(100)) {
                Ok(c) => Some(c),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return Ok(()),
            }
        } else {
            match cmds.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        };
        match cmd {
            Some(ACmd::Play) => {
                dev.start()?;
                playing = true;
            }
            Some(ACmd::Pause) => {
                dev.stop()?;
                playing = false;
            }
            Some(ACmd::Gain(g)) => gain = g,
            Some(ACmd::Seek(hns)) => {
                dev.stop()?;
                dev.reset()?;
                written = 0;
                base = hns;
                rd.seek(hns)?;
                pcm.clear();
                at = 0;
                eos = false;
                trim_to = Some(hns);
                if playing {
                    dev.start()?;
                }
            }
            None => {}
        }
        // Top up the device buffer.
        loop {
            if at >= pcm.len() {
                if eos {
                    break;
                }
                match rd.read_audio()? {
                    Some(chunk) => {
                        pcm.clear();
                        at = 0;
                        pcm.extend(
                            chunk
                                .pcm
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|b| i16::from_le_bytes([b[0], b[1]])),
                        );
                        if let Some(t) = trim_to {
                            let skip = ((t - chunk.pts_hns).max(0) as i128 * RATE as i128
                                / 10_000_000) as usize;
                            if skip * 2 >= pcm.len() {
                                pcm.clear();
                                continue;
                            }
                            at = skip * 2;
                            trim_to = None;
                        }
                    }
                    None => {
                        eos = true;
                        break;
                    }
                }
            }
            let n = dev.write(&pcm[at..], gain)?;
            if n == 0 {
                break;
            }
            at += n * 2;
            written += n as u64;
        }
        let queued = u64::from(dev.queued()?);
        let heard = written.saturating_sub(queued) as i64;
        if let Ok(mut s) = state.lock() {
            s.pos = Some((base + heard * 10_000_000 / RATE as i64, Instant::now()));
            // A track shorter than the picture must not hold the clock back at its end.
            s.drained = eos && at >= pcm.len() && queued == 0;
        }
        if playing {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x1 GIF with `n` frames of 100 ms: frame i is grey level i*30.
    fn gif(path: &Path, n: u8) {
        let file = std::fs::File::create(path).unwrap();
        let palette: Vec<u8> = (0..8u8).flat_map(|i| [i * 30, i * 30, i * 30]).collect();
        let mut e = gif::Encoder::new(file, 2, 1, &palette).unwrap();
        e.set_repeat(gif::Repeat::Infinite).unwrap();
        for i in 0..n {
            let f = gif::Frame {
                width: 2,
                height: 1,
                delay: 10,
                buffer: std::borrow::Cow::Owned(vec![i, i]),
                ..Default::default()
            };
            e.write_frame(&f).unwrap();
        }
    }

    fn opts() -> PlayOptions {
        PlayOptions {
            max_w: 0,
            max_h: 0,
            sound: false,
            looping: false,
            autoplay: true,
            muted: false,
        }
    }

    fn wait_for(p: &mut Player, what: impl Fn(&Player) -> bool) -> Vec<PlayFrame> {
        let t0 = Instant::now();
        let mut got = Vec::new();
        while !what(p) {
            if let Some(f) = p.poll() {
                got.push(f);
            }
            assert!(t0.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    #[test]
    fn a_gif_plays_in_order_and_loops() {
        let dir = std::env::temp_dir().join(format!("ss-play-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("loop.gif");
        gif(&p, 4);
        let mut pl = Player::open(&p, opts(), || {});
        // Wait until it has gone round once (4 frames of 100 ms) and come back.
        let frames = wait_for(&mut pl, |pl| pl.clock() > 5_500_000);
        let info = pl.info().unwrap().clone();
        assert!(info.is_gif);
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(info.duration, Duration::from_millis(400));
        let greys: Vec<u8> = frames.iter().map(|f| f.rgba[0]).collect();
        // Frames come in order and wrap around; none of them is late enough to skip all.
        assert!(greys.len() >= 5, "{greys:?}");
        assert_eq!(&greys[..4], &[0, 30, 60, 90]);
        assert_eq!(greys[4], 0);
        assert!(frames.iter().all(|f| f.at < Duration::from_millis(400)));
        assert!(!pl.ended());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn seeking_while_paused_shows_that_frame() {
        let dir = std::env::temp_dir().join(format!("ss-play-seek-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("seek.gif");
        gif(&p, 5);
        let mut pl = Player::open(
            &p,
            PlayOptions {
                autoplay: false,
                ..opts()
            },
            || {},
        );
        let first = wait_for(&mut pl, |pl| pl.shown.is_some());
        assert_eq!(first.last().unwrap().rgba[0], 0);
        assert!(!pl.playing());
        pl.seek(Duration::from_millis(250));
        let got = wait_for(&mut pl, |pl| {
            pl.shown.as_ref().is_some_and(|s| s.epoch == 1)
        });
        // 250 ms falls in the third frame (200-300 ms).
        assert_eq!(got.last().unwrap().rgba[0], 60);
        assert_eq!(pl.position(), Duration::from_millis(250));
        assert!(!pl.playing());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn frames_are_scaled_to_fit() {
        let dir = std::env::temp_dir().join(format!("ss-play-fit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("big.gif");
        let file = std::fs::File::create(&p).unwrap();
        let mut e = gif::Encoder::new(file, 40, 20, &[9u8, 9, 9, 200, 200, 200]).unwrap();
        for i in 0..2u8 {
            let f = gif::Frame {
                width: 40,
                height: 20,
                delay: 5,
                buffer: std::borrow::Cow::Owned(vec![i; 800]),
                ..Default::default()
            };
            e.write_frame(&f).unwrap();
        }
        drop(e);
        let mut pl = Player::open(
            &p,
            PlayOptions {
                max_w: 10,
                max_h: 10,
                ..opts()
            },
            || {},
        );
        let got = wait_for(&mut pl, |pl| pl.shown.is_some());
        let f = got.last().unwrap();
        assert_eq!((f.width, f.height), (10, 5));
        assert_eq!(f.rgba.len(), 10 * 5 * 4);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_reports_an_error() {
        let mut pl = Player::open(Path::new("Z:\\no\\such\\file.mp4"), opts(), || {});
        let t0 = Instant::now();
        while pl.error().is_none() {
            pl.poll();
            assert!(t0.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(pl.info().is_none());
    }
}

#[cfg(all(test, windows))]
mod video_tests {
    use super::*;
    use crate::convert::bgra_to_nv12;
    use crate::encoder::{Encoder, VideoParams};
    use crate::timeline::pts_hns;

    const W: u32 = 160;
    const H: u32 = 96;

    /// One second at 30 fps: frame i is a flat colour with red = i*8, plus a quiet tone.
    fn clip(path: &Path) {
        let _mf = crate::mf::MfSession::new().unwrap();
        let enc = Encoder::create(
            path,
            &VideoParams {
                width: W,
                height: H,
                fps: 30,
                bitrate_kbps: 8000,
            },
            true,
        )
        .unwrap();
        let mut nv12 = vec![0u8; (W * H * 3 / 2) as usize];
        for i in 0..30u32 {
            let bgra: Vec<u8> = (0..W * H)
                .flat_map(|_| [200 - i as u8 * 4, 100, i as u8 * 8, 255])
                .collect();
            bgra_to_nv12(&bgra, W as usize * 4, W as usize, H as usize, &mut nv12);
            let pts = pts_hns(u64::from(i), 30);
            enc.write_video(&nv12, pts, pts_hns(u64::from(i) + 1, 30) - pts)
                .unwrap();
        }
        let mut pcm = Vec::new();
        for n in 0..48_000u32 {
            let s = ((n as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 3000.0) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        for (k, chunk) in pcm.chunks(48_000 * 4 / 10).enumerate() {
            let frames = chunk.len() as i64 / 4;
            enc.write_audio(chunk, k as i64 * 1_000_000, frames * 10_000_000 / 48_000)
                .unwrap();
        }
        enc.finalize().unwrap();
    }

    fn index(f: &PlayFrame) -> u32 {
        (f.rgba[0] as f32 / 8.0).round() as u32
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ss-play-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn until(p: &mut Player, secs: u64, what: impl Fn(&Player) -> bool) -> Vec<PlayFrame> {
        let t0 = Instant::now();
        let mut got = Vec::new();
        while !what(p) {
            if let Some(f) = p.poll() {
                got.push(f);
            }
            assert!(
                t0.elapsed() < Duration::from_secs(secs),
                "timed out: {:?}",
                p.error()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    #[test]
    fn a_silent_preview_loops_scaled() {
        let d = dir("preview");
        let p = d.join("a.mp4");
        clip(&p);
        let mut pl = Player::open(
            &p,
            PlayOptions {
                max_w: 80,
                max_h: 80,
                sound: false,
                looping: true,
                autoplay: true,
                muted: false,
            },
            || {},
        );
        let got = until(&mut pl, 15, |pl| pl.clock() > 13_000_000);
        let info = pl.info().unwrap();
        assert_eq!((info.width, info.height), (W, H));
        assert!(info.has_sound && !info.is_gif);
        assert!(!pl.sound_live());
        assert!(got.iter().all(|f| (f.width, f.height) == (80, 48)));
        let idx: Vec<u32> = got.iter().map(index).collect();
        // In order, wrapping back to the start after the last frame.
        let wrap = idx.windows(2).position(|w| w[1] < w[0]).expect("no loop");
        assert!(idx[..=wrap].windows(2).all(|w| w[1] > w[0]), "{idx:?}");
        assert!(idx[wrap] >= 27 && idx[wrap + 1] <= 2, "{idx:?}");
        assert!(got.len() >= 30, "{} frames", got.len());
        // Colours survive the NV12 path: frame 0 is (0, 100, 200).
        let f0 = &got[0].rgba;
        assert!(
            (f0[1] as i32 - 100).abs() <= 4 && (f0[2] as i32 - 200).abs() <= 4,
            "{f0:?}"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_video_plays_to_its_end_and_stops() {
        let d = dir("end");
        let p = d.join("a.mp4");
        clip(&p);
        let mut pl = Player::open(
            &p,
            PlayOptions {
                max_w: 0,
                max_h: 0,
                sound: true,
                looping: false,
                autoplay: true,
                muted: true,
            },
            || {},
        );
        let t0 = Instant::now();
        let got = until(&mut pl, 15, |pl| pl.ended());
        let took = t0.elapsed();
        assert!(!pl.playing());
        let idx: Vec<u32> = got.iter().map(index).collect();
        assert_eq!(idx.last(), Some(&29), "{idx:?}");
        assert!(idx.windows(2).all(|w| w[1] > w[0]), "{idx:?}");
        let pos = pl.position();
        assert!(
            pos >= Duration::from_millis(980) && pos <= Duration::from_millis(1010),
            "{pos:?}"
        );
        // Real time: about a second (plus opening the file).
        assert!(took >= Duration::from_millis(950), "{took:?}");
        eprintln!(
            "sound live: {} ({} frames in {took:?})",
            pl.sound_live(),
            got.len()
        );
        // Playing again starts over.
        pl.play();
        let again = until(&mut pl, 15, |pl| {
            pl.shown.as_ref().is_some_and(|s| s.epoch == 1)
        });
        assert_eq!(index(again.last().unwrap()), 0);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn seeking_a_paused_video_shows_that_frame() {
        let d = dir("seekv");
        let p = d.join("a.mp4");
        clip(&p);
        let mut pl = Player::open(
            &p,
            PlayOptions {
                max_w: 0,
                max_h: 0,
                sound: true,
                looping: false,
                autoplay: false,
                muted: true,
            },
            || {},
        );
        let first = until(&mut pl, 15, |pl| pl.shown.is_some());
        assert_eq!(index(first.last().unwrap()), 0);
        // The software H.264 encoder (no GPU, as on CI) reorders frames and so starts the
        // picture one frame into the file; a hardware encoder starts it at 0. Frame numbers
        // are counted from wherever the first frame is.
        let start = pl.shown.as_ref().unwrap().pts;
        assert!((0..=2 * 333_334).contains(&start), "{start}");
        for ms in [510i64, 110, 990] {
            let target = ms * 10_000;
            let epoch = pl.epoch + 1;
            pl.seek(Duration::from_millis(ms as u64));
            let got = until(&mut pl, 15, |pl| {
                pl.shown.as_ref().is_some_and(|s| s.epoch == epoch)
            });
            // The frame on screen is the one whose time span holds the target.
            let s = pl.shown.as_ref().unwrap();
            assert!(
                s.pts <= target && target < s.pts + s.dur,
                "at {ms} ms: {}..{}",
                s.pts,
                s.pts + s.dur
            );
            let want = ((s.pts - start) as f64 * 30.0 / 1e7).round() as u32;
            assert_eq!(index(got.last().unwrap()), want, "at {ms} ms");
            assert_eq!(want, ((target - start) * 30 / 10_000_000) as u32);
            assert!(!pl.playing());
        }
        std::fs::remove_dir_all(&d).ok();
    }
}
