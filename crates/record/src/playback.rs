//! Playing recordings and GIFs inside the app: History's live cards and its player.
//!
//! `Player::open` returns at once. A worker thread opens the file, decodes frames in order,
//! scales them to fit the asked size and queues a few ahead; `poll` hands out the frame that
//! is due. The clock is the wall clock, pulled toward the sound card's position while sound
//! plays, so picture and sound stay together through a long recording. It starts when the
//! first frame is in and the sound card has begun to play. The decoder reads the clock too:
//! frames that are already late are passed over instead of converted, so a big recording
//! that decodes slowly skips pictures and does not fall behind its sound. A second thread
//! feeds the sound card (videos with a sound track, when sound is asked for).
//!
//! Seeking bumps an epoch number; frames decoded for an older one are dropped. While a
//! seek is being decoded, newer seeks (dragging the scrubber) wait and only the latest goes.
//! A place a little further on is read to; anywhere else the decoder starts over from the key
//! frame before it. A still picture has one frame decoded after it, not a full queue.
//!
//! GIFs are decoded here (every OS); videos need the platform reader, and sound the platform
//! output (both Windows for now). A GIF always loops; a video loops when asked to (silent
//! previews) and otherwise stops at its end.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};

use crate::audio_out::{AudioOut, RATE};
use crate::convert::{fit_within, scale_4ch};
use crate::frames::{FrameReader, RawFrame};
use crate::gifdec::{self, GifFrames};
use crate::mf::{AudioPriority, ComGuard, duration_to_hns, hns_to_duration};
use crate::mfread::Reader;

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
/// Larger gaps between the clock and the sound card are jumped, smaller ones eased (100 ns).
const SNAP_HNS: i64 = 2_000_000;
/// The picture waits this long for the sound card to start (Bluetooth takes its time).
const SOUND_WAIT: Duration = Duration::from_millis(700);
/// The sound is moved to the picture at most this often.
const SOUND_MOVE_EVERY: Duration = Duration::from_secs(3);
/// How often to check that Windows still plays on the device the sound goes to.
const CHECK_DEVICE_EVERY: Duration = Duration::from_secs(1);
/// Late frames passed over in a row before one is shown anyway.
const MAX_LATE: u32 = 8;
/// Further behind than this (the window was hidden) the decoder jumps to the clock instead
/// of reading its way there (100 ns).
const FAR_BEHIND_HNS: i64 = 30_000_000;
/// Play this close to the end starts over (100 ns).
const NEAR_END_HNS: i64 = 500_000;
/// A seek at most this far ahead reads its way there (100 ns). Recordings have a key frame
/// every 2 s, so starting over from one costs about a second of pictures.
const READ_ON_HNS: i64 = 10_000_000;

enum VCmd {
    /// `ahead`: playing goes on from there, so read ahead.
    Seek {
        hns: i64,
        epoch: u64,
        ahead: bool,
    },
    /// Playing starts from a still picture: read ahead.
    Ahead,
    Size(u32, u32),
}

/// A decoded frame, ready to show.
struct Decoded {
    /// Start in the file and length, 100 ns.
    pts: i64,
    dur: i64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

enum VMsg {
    Info(PlayInfo),
    /// `pts` is on the play clock, which grows across loops.
    Frame {
        epoch: u64,
        frame: Decoded,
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
    Seek { hns: i64, epoch: u64 },
    Gain(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SoundStage {
    #[default]
    Opening,
    /// Sound is played (the file has a track and a device took it).
    Live,
    /// No track, no device, or it failed: the video plays silent.
    Off,
}

/// What the sound thread reports back.
#[derive(Default)]
struct SoundState {
    stage: SoundStage,
    /// The last `ACmd::Seek` it has carried out.
    epoch: u64,
    /// Position heard now (100 ns) and when that was measured.
    pos: Option<(i64, Instant)>,
    /// The device has played something since the last `ACmd::Play`.
    moving: bool,
    /// Everything up to the end of the track has been heard.
    drained: bool,
}

type Waker = Arc<dyn Fn() + Send + Sync>;

/// The play clock: 100 ns since the start of the file, growing across loops. The decoder
/// has a copy (`ClockView`) to tell which frames are late.
struct Clock {
    base: i64,
    since: Option<Instant>,
    view: Arc<ClockView>,
}

/// The clock as the decoder sees it.
struct ClockView {
    t0: Instant,
    /// When, in 100 ns after `t0`, the clock was at 0. `STOPPED` while it stands still.
    zero: AtomicI64,
}

const STOPPED: i64 = i64::MAX;

impl ClockView {
    fn now(&self) -> Option<i64> {
        let zero = self.zero.load(Ordering::Relaxed);
        (zero != STOPPED).then(|| duration_to_hns(self.t0.elapsed()) - zero)
    }
}

impl Clock {
    fn new() -> Clock {
        Clock {
            base: 0,
            since: None,
            view: Arc::new(ClockView {
                t0: Instant::now(),
                zero: AtomicI64::new(STOPPED),
            }),
        }
    }

    fn now(&self) -> i64 {
        self.base + self.since.map_or(0, |s| duration_to_hns(s.elapsed()))
    }

    fn running(&self) -> bool {
        self.since.is_some()
    }

    fn run(&mut self) {
        self.since = Some(Instant::now());
        self.publish();
    }

    /// Stop at `hns`.
    fn hold(&mut self, hns: i64) {
        self.base = hns;
        self.since = None;
        self.publish();
    }

    fn shift(&mut self, by: i64) {
        self.base += by;
        self.publish();
    }

    fn publish(&self) {
        let zero = match self.since {
            Some(s) => duration_to_hns(s.saturating_duration_since(self.view.t0)) - self.base,
            None => STOPPED,
        };
        self.view.zero.store(zero, Ordering::Relaxed);
    }
}

/// What the picture is waiting for. The clock stands still meanwhile.
#[derive(Clone, Copy, Debug)]
enum Wait {
    Nothing,
    /// The first frame of the file.
    First,
    /// The frame at `to`. A newer seek (`then`) goes when that is in, so dragging the
    /// scrubber shows pictures on the way.
    Seek {
        to: i64,
        then: Option<i64>,
    },
}

struct Shown {
    epoch: u64,
    pts: i64,
    dur: i64,
    width: u32,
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
    clock: Clock,
    /// Wants to be playing (the clock may still wait for a frame or for the sound card).
    playing: bool,
    wait: Wait,
    /// `Play` went to the sound thread at this time; the clock runs when it is heard.
    starting: Option<Instant>,
    /// Counts seeks: frames of an older one are dropped.
    epoch: u64,
    /// The same for the sound, which is also moved on its own.
    sound_epoch: u64,
    sound_moved: Option<Instant>,
    next: Option<Decoded>,
    shown: Option<Shown>,
    /// The decoder has sent the last frame of this epoch.
    all_sent: bool,
    ended: bool,
    muted: bool,
    /// The size a paused picture was last made again for.
    sharpened: (u32, u32),
}

impl Player {
    /// Start opening `path`. Never blocks: problems show up in `error`. `wake` is called
    /// from worker threads when something new is ready (a UI's repaint request).
    pub fn open(path: &Path, opts: PlayOptions, wake: impl Fn() + Send + Sync + 'static) -> Player {
        let wake: Waker = Arc::new(wake);
        let stop = Arc::new(AtomicBool::new(false));
        let clock = Clock::new();
        let (vtx, vcmd) = channel();
        let (vmsg, vrx) = sync_channel(AHEAD);
        let is_gif = gifdec::is_gif(path);
        let video = VideoThread {
            path: path.to_path_buf(),
            is_gif,
            opts,
            cmds: vcmd,
            out: vmsg,
            stop: stop.clone(),
            wake: wake.clone(),
            clock: clock.view.clone(),
        };
        let spawned = std::thread::Builder::new()
            .name("player-video".into())
            .spawn(move || video.run());
        if let Err(e) = spawned {
            log::warn!("player: cannot start the video thread: {e}");
        }
        let sound = Arc::new(Mutex::new(SoundState::default()));
        let atx = (opts.sound && !is_gif).then(|| {
            let (atx, arx) = channel();
            if opts.muted {
                let _ = atx.send(ACmd::Gain(0.0));
            }
            let (path, stop, state) = (path.to_path_buf(), stop.clone(), sound.clone());
            let spawned = std::thread::Builder::new()
                .name("player-sound".into())
                .spawn(move || {
                    set_stage(&state, SoundStage::Opening);
                    sound_thread(&path, &arx, &state, &stop, &wake);
                    set_stage(&state, SoundStage::Off);
                    wake();
                });
            if let Err(e) = spawned {
                log::warn!("player: cannot start the sound thread: {e}");
                set_stage(&sound, SoundStage::Off);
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
            clock,
            playing: opts.autoplay,
            wait: Wait::First,
            starting: None,
            epoch: 0,
            sound_epoch: 0,
            sound_moved: None,
            next: None,
            shown: None,
            all_sent: false,
            ended: false,
            muted: opts.muted,
            sharpened: (0, 0),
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
        self.sound.lock().is_ok_and(|s| s.stage == SoundStage::Live)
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
        // A paused picture was made for a smaller size: get it again, once.
        if self.playing || !matches!(self.wait, Wait::Nothing) || self.sharpened == (w, h) {
            return;
        }
        if let (Some(s), Some(i)) = (&self.shown, &self.info)
            && fit_within(i.width, i.height, w, h).0 > s.width
        {
            self.sharpened = (w, h);
            self.send_seek(self.clock.now());
        }
    }

    pub fn play(&mut self) {
        if self.playing {
            return;
        }
        if self.at_end(NEAR_END_HNS) {
            self.seek(Duration::ZERO);
        }
        self.ended = false;
        self.playing = true;
        self.run_clock();
    }

    pub fn pause(&mut self) {
        if self.playing {
            self.playing = false;
            self.starting = None;
            self.clock.hold(self.clock.now());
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
        let mut hns = duration_to_hns(to);
        if let Some(d) = self.length() {
            hns = hns.min(d - 1);
        }
        self.ended = false;
        if let Wait::Seek { then, .. } = &mut self.wait {
            *then = Some(hns);
            self.clock.hold(hns);
        } else {
            self.send_seek(hns);
        }
    }

    fn send_seek(&mut self, hns: i64) {
        self.epoch += 1;
        self.wait = Wait::Seek {
            to: hns,
            then: None,
        };
        self.all_sent = false;
        self.next = None;
        self.starting = None;
        self.clock.hold(hns);
        if self.playing {
            self.send_sound(ACmd::Pause);
        }
        let _ = self.vtx.send(VCmd::Seek {
            hns,
            epoch: self.epoch,
            ahead: self.playing,
        });
        self.move_sound(hns);
        // Unblock the decoder if it is waiting on a full queue: `take` passes over what is left
        // of the last seek. The answer to this one may be in already, and it stays.
        while self.next.is_none()
            && let Ok(m) = self.vrx.try_recv()
        {
            self.take(m);
        }
    }

    fn move_sound(&mut self, hns: i64) {
        self.sound_epoch += 1;
        self.send_sound(ACmd::Seek {
            hns,
            epoch: self.sound_epoch,
        });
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
            VMsg::End { epoch } => self.all_sent |= epoch == self.epoch,
            VMsg::Frame { epoch, frame } if epoch == self.epoch => self.next = Some(frame),
            VMsg::Frame { .. } => {}
        }
    }

    /// One pass through the file, 100 ns, once it is known.
    fn length(&self) -> Option<i64> {
        let d = duration_to_hns(self.info.as_ref()?.duration);
        (d > 0).then_some(d)
    }

    fn loops(&self) -> bool {
        self.opts.looping || self.info.as_ref().is_some_and(|i| i.is_gif)
    }

    /// Let the clock run once playing is asked for and nothing is missing. The sound card
    /// takes a moment to start, a Bluetooth headset much longer: the picture waits for it.
    fn run_clock(&mut self) {
        if !self.playing || self.clock.running() || !matches!(self.wait, Wait::Nothing) {
            return;
        }
        let since = match self.starting {
            Some(t) => t,
            None => {
                self.send_sound(ACmd::Play);
                let _ = self.vtx.send(VCmd::Ahead);
                *self.starting.insert(Instant::now())
            }
        };
        if self.sound_is_starting() && since.elapsed() < SOUND_WAIT {
            return;
        }
        self.starting = None;
        self.clock.run();
    }

    fn sound_is_starting(&self) -> bool {
        self.atx.is_some()
            && self.sound.lock().is_ok_and(|s| match s.stage {
                SoundStage::Opening => true,
                SoundStage::Live => s.epoch != self.sound_epoch || !(s.moving || s.drained),
                SoundStage::Off => false,
            })
    }

    /// Ease the clock toward the sound card's (when sound plays).
    fn follow_sound(&mut self) {
        if !self.clock.running() {
            return;
        }
        let heard = match self.sound.lock() {
            Ok(s)
                if s.stage == SoundStage::Live
                    && s.epoch == self.sound_epoch
                    && s.moving
                    && !s.drained =>
            {
                s.pos
            }
            _ => None,
        };
        let Some((pos, at)) = heard else { return };
        let age = at.elapsed();
        if age > Duration::from_millis(250) {
            return;
        }
        let now = self.clock.now();
        let diff = pos + duration_to_hns(age) - now;
        if diff.abs() <= SNAP_HNS {
            self.clock.shift(diff / 16);
        } else if diff < 0
            && self
                .sound_moved
                .is_none_or(|t| t.elapsed() > SOUND_MOVE_EVERY)
        {
            // The sound began late: it skips ahead, the picture does not go back.
            self.sound_moved = Some(Instant::now());
            self.move_sound(now);
        } else {
            self.clock.shift(diff);
        }
    }

    /// Where playback is in the file.
    pub fn position(&self) -> Duration {
        let t = self.clock.now().max(0);
        hns_to_duration(match self.length() {
            Some(d) if self.loops() => t % d,
            Some(d) => t.min(d),
            None => t,
        })
    }

    /// The new frame to show, if one is due. Call on every UI frame.
    pub fn poll(&mut self) -> Option<PlayFrame> {
        self.follow_sound();
        let mut out = None;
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
            let Some(pts) = self.next.as_ref().map(|f| f.pts) else {
                break;
            };
            match self.wait {
                Wait::Seek {
                    then: Some(newer), ..
                } => {
                    out = self.show_next();
                    self.send_seek(newer);
                    break;
                }
                Wait::Seek { to, then: None } => self.clock.hold(to.max(pts)),
                Wait::First => self.clock.hold(pts),
                Wait::Nothing => {}
            }
            self.wait = Wait::Nothing;
            // Due when it has started; the first frame after a seek is due at once.
            let fresh = self.shown.as_ref().is_none_or(|s| s.epoch != self.epoch);
            if pts > self.clock.now() && !fresh {
                break;
            }
            out = self.show_next();
        }
        if self.all_sent && self.next.is_none() {
            // A seek that no frame answers (the file could not be read there).
            if let Wait::Seek { then, .. } = self.wait {
                self.wait = Wait::Nothing;
                if let Some(newer) = then {
                    self.send_seek(newer);
                }
            }
        }
        self.run_clock();
        // Stop at the end once the last frame has had its time.
        if self.clock.running() && self.at_end(0) {
            self.clock.hold(self.clock.now());
            self.playing = false;
            self.ended = true;
            self.send_sound(ACmd::Pause);
        }
        out
    }

    fn show_next(&mut self) -> Option<PlayFrame> {
        let f = self.next.take()?;
        self.shown = Some(Shown {
            epoch: self.epoch,
            pts: f.pts,
            dur: f.dur,
            width: f.width,
        });
        let at = match self.length() {
            Some(d) if self.loops() => f.pts.max(0) % d,
            _ => f.pts,
        };
        Some(PlayFrame {
            width: f.width,
            height: f.height,
            rgba: f.rgba,
            at: hns_to_duration(at),
        })
    }

    /// The last frame is on screen and, `slack` (100 ns) from now, has had its time. Sound
    /// may go on for a moment after it.
    fn at_end(&self, slack: i64) -> bool {
        if self.ended {
            return true;
        }
        let Some(s) = self.shown.as_ref().filter(|s| s.epoch == self.epoch) else {
            return false;
        };
        if !self.all_sent || self.next.is_some() {
            return false;
        }
        let picture = s.pts + s.dur.max(1);
        let sound = self.length().filter(|_| self.sound_live()).unwrap_or(0);
        self.clock.now() + slack >= picture.max(sound)
    }

    /// How soon `poll` should run again (None: nothing is scheduled; a worker wakes the UI
    /// when something arrives).
    pub fn wake_in(&self) -> Option<Duration> {
        if !self.playing || !matches!(self.wait, Wait::Nothing) {
            return None;
        }
        match &self.next {
            Some(f) if self.clock.running() => {
                Some(hns_to_duration((f.pts - self.clock.now()).max(0)))
            }
            // Waiting on the sound card, the decoder, or for the last frame's time to run out.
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
        frames: Box<FrameReader>,
        raw: RawFrame,
    },
}

enum Step {
    Frame(Decoded),
    /// Not converted: over before it could be shown.
    Skipped {
        start: i64,
        end: i64,
    },
    End,
}

impl Source {
    fn open(path: &Path, is_gif: bool) -> Result<(Source, PlayInfo)> {
        if is_gif {
            let (width, height, total) = gifdec::probe(path)?;
            if width == 0 || height == 0 {
                bail!("{} has no picture", path.display());
            }
            let frames = Box::new(GifFrames::open(path)?);
            let info = PlayInfo {
                duration: hns_to_duration(total),
                width,
                height,
                is_gif: true,
                has_sound: false,
            };
            let path = path.to_path_buf();
            return Ok((Source::Gif { path, frames }, info));
        }
        let frames = Box::new(FrameReader::open(path)?);
        let (width, height) = frames.size();
        let info = PlayInfo {
            duration: hns_to_duration(frames.duration_hns()),
            width,
            height,
            is_gif: false,
            has_sound: frames.has_audio(),
        };
        let raw = RawFrame::default();
        Ok((Source::Video { frames, raw }, info))
    }

    /// Go on from `hns` or a frame before it.
    fn seek(&mut self, hns: i64) -> Result<()> {
        match self {
            // Frames build on each other: decode again from the top.
            Source::Gif { path, frames } => **frames = GifFrames::open(path)?,
            Source::Video { frames, .. } => frames.seek(hns)?,
        }
        Ok(())
    }

    /// The next frame; its picture is only made when it ends after `skip_to`.
    fn next(&mut self, max: (u32, u32), skip_to: i64) -> Result<Step> {
        match self {
            Source::Gif { frames, .. } => {
                let (w, h) = (frames.width as u32, frames.height as u32);
                let Some((pts, dur, canvas)) = frames.next()? else {
                    return Ok(Step::End);
                };
                let (start, end) = (pts, pts + dur);
                if end <= skip_to {
                    return Ok(Step::Skipped { start, end });
                }
                let (width, height) = fit_within(w, h, max.0, max.1);
                let rgba = if (width, height) == (w, h) {
                    canvas.to_vec()
                } else {
                    scale_4ch(
                        canvas,
                        w as usize,
                        h as usize,
                        width as usize,
                        height as usize,
                    )
                };
                Ok(Step::Frame(Decoded {
                    pts,
                    dur,
                    width,
                    height,
                    rgba,
                }))
            }
            Source::Video { frames, raw } => {
                Ok(match frames.read(raw, |_, end| end > skip_to)? {
                    None => Step::End,
                    Some(false) => Step::Skipped {
                        start: raw.start,
                        end: raw.end,
                    },
                    Some(true) => {
                        let (w, h) = frames.size();
                        let (width, height) = fit_within(w, h, max.0, max.1);
                        Step::Frame(Decoded {
                            pts: raw.start,
                            dur: raw.end - raw.start,
                            width,
                            height,
                            rgba: frames.rgba(raw, width, height),
                        })
                    }
                })
            }
        }
    }
}

struct VideoThread {
    path: PathBuf,
    is_gif: bool,
    opts: PlayOptions,
    cmds: Receiver<VCmd>,
    out: SyncSender<VMsg>,
    stop: Arc<AtomicBool>,
    wake: Waker,
    clock: Arc<ClockView>,
}

impl VideoThread {
    /// False when the player is gone.
    fn send(&self, m: VMsg) -> bool {
        let ok = self.out.send(m).is_ok();
        (self.wake)();
        ok
    }

    /// The next command, if there is one; `idle` waits a while for it. None: the player is
    /// gone.
    fn command(&self, idle: bool) -> Option<Option<VCmd>> {
        use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        if idle {
            match self.cmds.recv_timeout(Duration::from_millis(200)) {
                Ok(c) => Some(Some(c)),
                Err(Timeout) => Some(None),
                Err(Disconnected) => None,
            }
        } else {
            match self.cmds.try_recv() {
                Ok(c) => Some(Some(c)),
                Err(TryRecvError::Empty) => Some(None),
                Err(TryRecvError::Disconnected) => None,
            }
        }
    }

    fn run(self) {
        let _com = ComGuard::new();
        let (mut src, info) = match Source::open(&self.path, self.is_gif) {
            Ok(v) => v,
            Err(e) => {
                log::debug!("player: cannot open the file: {e:#}");
                self.send(VMsg::Error(format!("{e:#}")));
                return;
            }
        };
        let is_gif = info.is_gif;
        let looping = is_gif || self.opts.looping;
        let length = duration_to_hns(info.duration);
        if !self.send(VMsg::Info(info)) {
            return;
        }
        let mut max = (self.opts.max_w, self.opts.max_h);
        let mut epoch = 0u64;
        // Frames that end by then are not shown (a seek starts at the key frame before it).
        let mut skip_to = i64::MIN;
        // Added to every pts: one loop's length per pass, so the clock keeps growing.
        let mut loop_base = 0i64;
        // How far this pass has been read.
        let mut read_to = 0i64;
        let mut frames = 0usize;
        // Start of the last frame read, and the same when `epoch` has not shown it.
        let mut last: Option<i64> = None;
        let mut skipped: Option<i64> = None;
        // Late frames passed over in a row.
        let mut late = 0u32;
        let mut jumped = i64::MIN;
        // Fill the queue. A still picture needs one frame after it, to tell the end.
        let mut ahead = self.opts.autoplay;
        let mut sent = 0usize;
        // Nothing more to read (or it could not be read).
        let mut done = false;
        loop {
            let idle = done || (!ahead && sent > 1);
            match self.command(idle) {
                None => return,
                Some(Some(VCmd::Size(w, h))) => {
                    max = (w, h);
                    continue;
                }
                Some(Some(VCmd::Ahead)) => {
                    ahead = true;
                    continue;
                }
                Some(Some(VCmd::Seek {
                    hns,
                    epoch: g,
                    ahead: a,
                })) => {
                    epoch = g;
                    ahead = a;
                    sent = 0;
                    // A GIF starts over from its first frame: reading on is never slower.
                    let near = is_gif || hns.saturating_sub(read_to) <= READ_ON_HNS;
                    if !done && hns >= read_to && near {
                        skipped = last;
                    } else {
                        if let Err(e) = src.seek(hns) {
                            log::debug!("player: seek failed: {e:#}");
                        }
                        read_to = hns;
                        last = None;
                        skipped = None;
                    }
                    loop_base = 0;
                    skip_to = hns;
                    late = 0;
                    jumped = i64::MIN;
                    done = false;
                    continue;
                }
                Some(None) if idle => continue,
                Some(None) => {}
            }
            let now = self.clock.now();
            if let Some(t) = now
                && t - loop_base - read_to > FAR_BEHIND_HNS
                && t.saturating_sub(jumped) > FAR_BEHIND_HNS
            {
                let passes = if looping && length > 0 {
                    (t - loop_base) / length
                } else {
                    0
                };
                // Within one pass a GIF is quicker to read on than to start again.
                if passes > 0 || !is_gif {
                    jumped = t;
                    loop_base += passes * length;
                    if src.seek(t - loop_base).is_ok() {
                        read_to = t - loop_base;
                        last = None;
                    }
                }
            }
            // Behind the clock, a frame whose time is over is not worth converting. One gets
            // through now and then, so the picture still moves when nothing is on time.
            let due = now
                .filter(|_| late < MAX_LATE)
                .map_or(i64::MIN, |t| t - loop_base);
            match src.next(max, skip_to.max(due)) {
                Ok(Step::Frame(mut frame)) => {
                    read_to = read_to.max(frame.pts + frame.dur);
                    frames += 1;
                    sent += 1;
                    last = Some(frame.pts);
                    skipped = None;
                    late = 0;
                    frame.pts += loop_base;
                    if !self.send(VMsg::Frame { epoch, frame }) {
                        return;
                    }
                }
                Ok(Step::Skipped { start, end }) => {
                    read_to = read_to.max(end);
                    frames += 1;
                    last = Some(start);
                    skipped = last;
                    late += u32::from(end > skip_to);
                }
                // A single picture (or nothing) does not need to loop.
                Ok(Step::End) if looping && frames > 1 && read_to > 0 => {
                    loop_base += read_to;
                    read_to = 0;
                    last = None;
                    skipped = None;
                    skip_to = i64::MIN;
                    if let Err(e) = src.seek(0) {
                        self.send(VMsg::Error(format!("{e:#}")));
                        done = true;
                    }
                }
                Ok(Step::End) => {
                    // The last frame was passed over: too late, or the seek went past it
                    // (sound can go on after the picture). It is what stays on screen.
                    if let Some(start) = skipped.take()
                        && src.seek(start).is_ok()
                    {
                        skip_to = start;
                        late = MAX_LATE;
                        continue;
                    }
                    if !self.send(VMsg::End { epoch }) {
                        return;
                    }
                    done = true;
                }
                Err(e) => {
                    log::debug!("player: decode failed: {e:#}");
                    self.send(VMsg::Error(format!("{e:#}")));
                    self.send(VMsg::End { epoch });
                    done = true;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Sound thread
// ---------------------------------------------------------------------------------------

fn set_stage(state: &Mutex<SoundState>, stage: SoundStage) {
    if let Ok(mut s) = state.lock() {
        s.stage = stage;
        s.moving = false;
    }
}

fn sound_thread(
    path: &Path,
    cmds: &Receiver<ACmd>,
    state: &Mutex<SoundState>,
    stop: &AtomicBool,
    wake: &Waker,
) {
    let _com = ComGuard::new();
    let _priority = AudioPriority::new();
    let mut rd = match Reader::open(path, false, true) {
        Ok(r) if r.has_audio => r,
        Ok(_) => return,
        Err(e) => {
            log::debug!("player: no sound from the file: {e:#}");
            return;
        }
    };
    let mut track = Track::new();
    // Headphones plugged in or pulled out: on to the device Windows plays on then. One that
    // fails again and again is given up.
    let mut failures = 0;
    while failures < 4 {
        let opened = Instant::now();
        let dev = match AudioOut::open() {
            Ok(d) => d,
            Err(e) => {
                log::info!("player: no playback device, playing silent: {e:#}");
                return;
            }
        };
        set_stage(state, SoundStage::Live);
        wake();
        match track.feed(&mut rd, &dev, cmds, state, stop) {
            Ok(()) => return,
            Err(e) => log::info!("player: opening the sound again: {e:#}"),
        }
        failures = if opened.elapsed() > Duration::from_secs(5) {
            0
        } else {
            failures + 1
        };
        set_stage(state, SoundStage::Opening);
        std::thread::sleep(Duration::from_millis(200));
        if rd.seek(track.heard).is_err() {
            return;
        }
        track.restart(track.heard);
    }
}

/// Where the sound thread is in the track.
struct Track {
    playing: bool,
    gain: f32,
    /// Position of the first sample written since the last seek (100 ns), and the stereo
    /// frames written since.
    base: i64,
    written: u64,
    /// Position heard last (100 ns).
    heard: i64,
    /// `heard` at the last `Play`.
    from: i64,
    /// Decoded and not yet written: `pcm[at..]`.
    pcm: Vec<i16>,
    at: usize,
    eos: bool,
    /// Drop what comes before this (a seek lands a little early).
    trim_to: Option<i64>,
}

impl Track {
    fn new() -> Track {
        Track {
            playing: false,
            gain: 1.0,
            base: 0,
            written: 0,
            heard: 0,
            from: 0,
            pcm: Vec::new(),
            at: 0,
            eos: false,
            trim_to: None,
        }
    }

    fn restart(&mut self, hns: i64) {
        self.base = hns;
        self.written = 0;
        self.heard = hns;
        self.from = hns;
        self.pcm.clear();
        self.at = 0;
        self.eos = false;
        self.trim_to = Some(hns);
    }

    /// Decode and play until the player is gone (Ok) or the device fails.
    fn feed(
        &mut self,
        rd: &mut Reader,
        dev: &AudioOut,
        cmds: &Receiver<ACmd>,
        state: &Mutex<SoundState>,
        stop: &AtomicBool,
    ) -> Result<()> {
        use std::sync::mpsc::RecvTimeoutError;
        // After a change of device it goes on by itself.
        let mut start = self.playing;
        let mut checked = Instant::now();
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if checked.elapsed() >= CHECK_DEVICE_EVERY {
                checked = Instant::now();
                ensure!(!dev.moved(), "Windows plays on another device now");
            }
            let full = dev.free()? == 0 || (self.eos && self.at >= self.pcm.len());
            let cmd = if full && !self.playing {
                match cmds.recv_timeout(Duration::from_millis(100)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return Ok(()),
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
                    self.playing = true;
                    self.from = self.heard;
                    start = true;
                }
                Some(ACmd::Pause) => {
                    dev.stop()?;
                    self.playing = false;
                    start = false;
                    if let Ok(mut s) = state.lock() {
                        s.moving = false;
                    }
                }
                Some(ACmd::Gain(g)) => self.gain = g,
                Some(ACmd::Seek { hns, epoch }) => {
                    dev.stop()?;
                    dev.reset()?;
                    rd.seek(hns)?;
                    self.restart(hns);
                    start = self.playing;
                    if let Ok(mut s) = state.lock() {
                        s.epoch = epoch;
                        s.moving = false;
                        s.drained = false;
                    }
                }
                None => {}
            }
            self.top_up(rd, dev)?;
            // Started with sound in the buffer: an empty one plays a gap first.
            if std::mem::take(&mut start) {
                dev.start()?;
            }
            let queued = u64::from(dev.queued()?);
            let heard = self.written.saturating_sub(queued) as i64;
            self.heard = self.base + heard * 10_000_000 / i64::from(RATE);
            if let Ok(mut s) = state.lock() {
                s.pos = Some((self.heard, Instant::now()));
                s.moving |= self.playing && self.heard > self.from;
                // A track shorter than the picture must not hold the clock back at its end.
                s.drained = self.eos && self.at >= self.pcm.len() && queued == 0;
            }
            if self.playing {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Fill the device buffer.
    fn top_up(&mut self, rd: &mut Reader, dev: &AudioOut) -> Result<()> {
        loop {
            if self.at >= self.pcm.len() {
                if self.eos {
                    return Ok(());
                }
                let Some(chunk) = rd.read_audio()? else {
                    self.eos = true;
                    return Ok(());
                };
                self.at = 0;
                self.pcm.clear();
                let samples = chunk.pcm.as_chunks::<2>().0;
                self.pcm
                    .extend(samples.iter().map(|b| i16::from_le_bytes(*b)));
                if let Some(t) = self.trim_to {
                    let early = (t - chunk.pts_hns).max(0) as i128;
                    let skip = (early * i128::from(RATE) / 10_000_000) as usize * 2;
                    if skip >= self.pcm.len() {
                        self.pcm.clear();
                        continue;
                    }
                    self.at = skip;
                    self.trim_to = None;
                }
            }
            let n = dev.write(&self.pcm[self.at..], self.gain)?;
            if n == 0 {
                return Ok(());
            }
            self.at += n * 2;
            self.written += n as u64;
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

    /// Whether every frame is on time depends on what else the PC does: three tries.
    pub(super) fn smoothly(mut play: impl FnMut() -> Result<(), String>) {
        let failed: Vec<String> = (0..3).map_while(|_| play().err()).collect();
        assert!(failed.len() < 3, "{failed:#?}");
    }

    #[test]
    fn a_gif_plays_in_order_and_loops() {
        let dir = std::env::temp_dir().join(format!("ss-play-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("loop.gif");
        gif(&p, 4);
        smoothly(|| {
            let mut pl = Player::open(&p, opts(), || {});
            // Once around (4 frames of 100 ms) and into the second round.
            let frames = wait_for(&mut pl, |pl| pl.clock.now() > 5_500_000);
            let info = pl.info().unwrap();
            assert!(info.is_gif && !pl.ended());
            assert_eq!((info.width, info.height), (2, 1));
            assert_eq!(info.duration, Duration::from_millis(400));
            // Every picture is the one of its time, however many are passed over.
            for f in &frames {
                assert_eq!(u128::from(f.rgba[0]) / 30, f.at.as_millis() / 100);
            }
            let greys: Vec<u8> = frames.iter().map(|f| f.rgba[0]).collect();
            if greys.starts_with(&[0, 30, 60, 90, 0]) {
                Ok(())
            } else {
                Err(format!("{greys:?}"))
            }
        });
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

    /// The decoder can answer a seek before `seek` returns (a busy PC). Its first picture is
    /// the one to show: losing it showed the next one, and losing both froze the player.
    #[test]
    fn an_answer_that_is_quicker_than_the_seek_counts() {
        let dir = std::env::temp_dir().join(format!("ss-play-quick-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("quick.gif");
        gif(&p, 5);
        let paused = PlayOptions {
            autoplay: false,
            ..opts()
        };
        let mut pl = Player::open(&p, paused, || {});
        wait_for(&mut pl, |pl| pl.shown.is_some());
        // From here on the test is the decoder.
        let (decoder, vrx) = sync_channel(AHEAD);
        pl.vrx = vrx;
        let frame = |epoch: u64, i: i64| VMsg::Frame {
            epoch,
            frame: Decoded {
                pts: i * 1_000_000,
                dur: 1_000_000,
                width: 1,
                height: 1,
                rgba: vec![i as u8; 4],
            },
        };
        let (old, new) = (pl.epoch, pl.epoch + 1);
        for m in [frame(old, 1), frame(new, 2), frame(new, 3)] {
            decoder.try_send(m).unwrap();
        }
        pl.seek(Duration::from_millis(250));
        assert_eq!(pl.poll().map(|f| f.rgba[0]), Some(2));
        assert!(pl.poll().is_none(), "paused: the next picture waits");
        assert_eq!(pl.position(), Duration::from_millis(250));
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

    /// What the decoder sends for a GIF of `n` frames while the clock is `ahead` of it.
    fn decoded_behind(n: u8, ahead: i64, take: usize) -> Vec<i64> {
        let dir = std::env::temp_dir().join(format!("ss-play-late-{n}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("late.gif");
        gif(&p, n);
        let mut clock = Clock::new();
        clock.hold(ahead);
        clock.run();
        let (cmds, rx) = channel();
        let (out, got) = sync_channel(AHEAD);
        let video = VideoThread {
            path: p,
            is_gif: true,
            opts: opts(),
            cmds: rx,
            out,
            stop: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(|| {}),
            clock: clock.view.clone(),
        };
        let worker = std::thread::spawn(move || video.run());
        let pts = got
            .iter()
            .filter_map(|m| match m {
                VMsg::Frame { frame, .. } => Some(frame.pts),
                _ => None,
            })
            .take(take)
            .collect();
        drop((got, cmds));
        worker.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
        pts
    }

    #[test]
    fn late_frames_are_passed_over() {
        // 100 ms a frame, and playback is already 1 s into the file: one of the late frames
        // is shown on the way (frame 8), then those that are due.
        let pts = decoded_behind(30, 10_000_000, 4);
        assert_eq!(pts[0], 8_000_000);
        assert!(pts[1] >= 10_000_000, "{pts:?}");
        assert!(pts.windows(2).all(|w| w[0] < w[1]), "{pts:?}");
    }

    #[test]
    fn far_behind_a_loop_jumps_to_the_clock() {
        // An hour hidden: the 0.4 s loop does not play 9000 passes to catch up.
        let hour = 36_000_000_000;
        let pts = decoded_behind(4, hour, 3);
        assert!(pts.iter().all(|t| *t >= hour - 4_000_000), "{pts:?}");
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
    use super::tests::smoothly;
    use super::*;
    use crate::testing::{Clip, Tone};

    const W: u32 = 160;
    const H: u32 = 96;

    /// One second at 30 fps: frame i is a flat colour with red = i*8, plus a quiet tone.
    fn clip(path: &Path) {
        clip_with_sound(path, 48_000);
    }

    /// The same picture with a tone of `samples` (48000 a second).
    fn clip_with_sound(path: &Path, samples: u32) {
        let clip = Clip {
            width: W,
            height: H,
            fps: 30,
            frames: 30,
            sound: Some(Tone {
                samples,
                loudness: 3000,
            }),
        };
        clip.write(path, |i| {
            [200 - i as u8 * 4, 100, i as u8 * 8, 255].repeat((W * H) as usize)
        })
        .unwrap();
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
                "timed out: {}",
                state(p)
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    /// Everything a player waits for, for the message when it waits too long.
    fn state(p: &Player) -> String {
        let shown = p.shown.as_ref().map(|s| (s.epoch, s.pts, s.dur));
        let sound = p.sound.lock().unwrap();
        format!(
            "error {:?}, epoch {}, shown {shown:?}, next {:?}, all sent {}, {:?}, playing {}, \
             clock {} running {}, sound epoch {} {:?} {:?} moving {} drained {}",
            p.error,
            p.epoch,
            p.next.as_ref().map(|f| f.pts),
            p.all_sent,
            p.wait,
            p.playing,
            p.clock.now(),
            p.clock.running(),
            p.sound_epoch,
            (sound.epoch, sound.stage),
            sound.pos.map(|(at, when)| (at, when.elapsed())),
            sound.moving,
            sound.drained,
        )
    }

    /// Frame `i`'s colour (RGB) in `rgba`'s first pixel.
    fn assert_colour(rgba: &[u8], i: i32) {
        for (got, want) in rgba.iter().zip([i * 8, 100, 200 - i * 4]) {
            assert!((i32::from(*got) - want).abs() <= 4, "{:?}", &rgba[..3]);
        }
    }

    fn paused(max: u32) -> PlayOptions {
        PlayOptions {
            max_w: max,
            max_h: max,
            sound: true,
            looping: false,
            autoplay: false,
            muted: true,
        }
    }

    /// The sound of a recording often ends a little after its picture. A seek into that
    /// tail shows the last frame, and the player goes on working.
    #[test]
    fn seeking_past_the_picture_shows_the_last_frame() {
        let d = dir("tail");
        let p = d.join("a.mp4");
        clip_with_sound(&p, 72_000);
        let mut pl = Player::open(&p, paused(0), || {});
        until(&mut pl, 15, |pl| pl.shown.is_some());
        let len = pl.info().unwrap().duration;
        assert!(len >= Duration::from_millis(1400), "{len:?}");
        for to in [len, Duration::from_millis(1200)] {
            pl.seek(to);
            let got = until(&mut pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
            assert_eq!(index(got.last().unwrap()), 29, "at {to:?}");
            assert!(pl.position() + Duration::from_millis(1) >= to.min(len));
        }
        // Back into the picture, with more seeks than are answered.
        for ms in [900, 700, 300] {
            pl.seek(Duration::from_millis(ms));
        }
        let got = until(&mut pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
        assert!((8..=9).contains(&index(got.last().unwrap())));
        // Playing from the tail reaches the end.
        pl.seek(Duration::from_millis(1300));
        pl.play();
        until(&mut pl, 15, |pl| pl.ended());
        assert!(!pl.playing());
        std::fs::remove_dir_all(&d).ok();
    }

    /// CPU time of this process, ms: unlike the clock on the wall, it means the same on a busy
    /// PC.
    fn cpu_ms() -> f64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut t = [FILETIME::default(); 4];
        let [made, gone, kernel, user] = &mut t;
        unsafe { GetProcessTimes(GetCurrentProcess(), made, gone, kernel, user).unwrap() };
        let of = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        (of(t[2]) + of(t[3])) as f64 / 10_000.0
    }

    /// What a new place in the Trim window costs: a file opened for every picture (as it was
    /// done before Dec 21 2026) and a player that stays open.
    /// `cargo test --release -p stinkshot-record --lib bench_scrub -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn bench_scrub() {
        let d = dir("scrub");
        let p = d.join("a.mp4");
        let clip = Clip {
            width: 2560,
            height: 1440,
            fps: 60,
            frames: 600,
            sound: None,
        };
        // A bright band moves down over stripes.
        clip.write(&p, |i| {
            let at = i as usize * 2 % 1400;
            let row = |y: usize| {
                let bright = (at..at + 40).contains(&y);
                if bright { 220 } else { (y * 7 % 97) as u8 + 40 }
            };
            (0..1440).flat_map(|y| [row(y); 2560 * 4]).collect()
        })
        .unwrap();
        let report = |what: &str, places: &[u64], go: &mut dyn FnMut(Duration)| {
            let (t, cpu) = (Instant::now(), cpu_ms());
            for ms in places {
                go(Duration::from_millis(*ms));
            }
            let n = places.len() as f64;
            println!(
                "{what:<34} CPU {:6.1} ms, clock {:6.1} ms per picture",
                (cpu_ms() - cpu) / n,
                t.elapsed().as_secs_f64() * 1000.0 / n
            );
        };
        let anywhere: Vec<u64> = (0..15u64).map(|i| i * 7919 % 9_900).collect();
        let forward: Vec<u64> = (1..40).map(|i| i * 100).collect();
        let back: Vec<u64> = forward.iter().rev().copied().collect();
        report("file opened, anywhere", &anywhere, &mut |at| {
            crate::media::frame_at(&p, at, 540).unwrap();
        });
        report(
            "file opened, 0.1 s steps forward",
            &forward[..15],
            &mut |at| {
                crate::media::frame_at(&p, at, 540).unwrap();
            },
        );
        let mut pl = Player::open(&p, paused(960), || {});
        until(&mut pl, 60, |pl| pl.shown.is_some());
        let mut go = |at: Duration| {
            pl.seek(at);
            until(&mut pl, 60, |pl| matches!(pl.wait, Wait::Nothing));
        };
        report("player, anywhere", &anywhere, &mut go);
        go(Duration::ZERO);
        report("player, 0.1 s steps forward", &forward, &mut go);
        report("player, 0.1 s steps back", &back[..15], &mut go);
        report("one picture of a filmstrip of 10", &[0; 10], &mut {
            let mut strip = None;
            let p = &p;
            move |_| {
                strip.get_or_insert_with(|| crate::thumbnails(p, 10, 112).unwrap());
            }
        });
        std::fs::remove_dir_all(&d).ok();
    }

    /// Every picture of a filmstrip comes from its own part of the file: in a long file, in a
    /// short one, and in one with more pictures asked for than it has.
    #[test]
    fn a_filmstrip_has_a_picture_from_every_part() {
        let d = dir("strip");
        for (frames, count) in [(450u32, 5usize), (60, 6), (4, 9)] {
            let p = d.join(format!("{frames}.mp4"));
            let clip = Clip {
                width: W,
                height: H,
                fps: 30,
                frames,
                sound: None,
            };
            // Brightness says how far into the clip a picture is.
            let level = |i: u32| (30 + i * 200 / frames) as u8;
            clip.write(&p, |i| {
                [level(i), level(i), level(i), 255].repeat((W * H) as usize)
            })
            .unwrap();
            let strip = crate::thumbnails(&p, count, 48).unwrap();
            assert_eq!(strip.len(), count);
            let mut before = 0;
            for (i, t) in strip.iter().enumerate() {
                assert_eq!(t.height, 48);
                let (from, to) = (i * 200 / count, (i + 1) * 200 / count);
                let at = i32::from(t.data[0]) - 30;
                // A frame of slack, one more as software encoders start the picture a frame
                // late, and what the encoder rounds away.
                let slack = 2 * 200 / frames as i32 + 5;
                assert!(
                    at >= from as i32 - slack && at <= to as i32 + slack,
                    "picture {i} of {count} is from {at}, not {from}..{to} ({frames} frames)"
                );
                assert!(at >= before - 5, "picture {i} goes back ({frames} frames)");
                before = at;
            }
        }
        std::fs::remove_dir_all(&d).ok();
    }

    /// Small steps forward read on instead of starting over from a key frame: every one shows
    /// the frame at its place, also at and past the end, and playing goes on from there.
    #[test]
    fn stepping_forward_shows_the_frame_at_each_place() {
        let d = dir("steps");
        let p = d.join("a.mp4");
        clip_with_sound(&p, 72_000);
        let mut pl = Player::open(&p, paused(0), || {});
        until(&mut pl, 15, |pl| pl.shown.is_some());
        let step = |pl: &mut Player, ms: u64| {
            pl.seek(Duration::from_millis(ms));
            let got = until(pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
            let f = got
                .last()
                .unwrap_or_else(|| panic!("no picture at {ms} ms"));
            assert!(f.at <= Duration::from_millis(ms), "{:?} for {ms} ms", f.at);
            index(f)
        };
        let mut before = 0;
        for ms in (50..1000).step_by(70) {
            let i = step(&mut pl, ms);
            // The software encoder starts the picture one frame into the file.
            let want = ms as u32 * 30 / 1000;
            assert!(i == want || i + 1 == want, "frame {i} at {ms} ms");
            assert!(i >= before);
            before = i;
        }
        // On past the picture, twice (the sound goes on), and back.
        assert_eq!(step(&mut pl, 1200), 29);
        assert_eq!(step(&mut pl, 1300), 29);
        assert!((14..=15).contains(&step(&mut pl, 510)));
        // From the last frame but one: that frame and the last are known, then the end.
        step(&mut pl, 960);
        pl.play();
        let rest = until(&mut pl, 15, |pl| pl.ended());
        assert_eq!(index(rest.last().unwrap()), 29);
        std::fs::remove_dir_all(&d).ok();
    }

    /// A still picture has one frame decoded after it; playing fills the queue again and
    /// shows every frame.
    #[test]
    fn a_still_picture_does_not_read_ahead_until_play() {
        let d = dir("still");
        let p = d.join("a.mp4");
        clip(&p);
        let mut pl = Player::open(&p, paused(40), || {});
        until(&mut pl, 15, |pl| pl.shown.is_some());
        pl.seek(Duration::from_millis(300));
        until(&mut pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
        std::thread::sleep(Duration::from_millis(300));
        let waiting = usize::from(pl.next.is_some()) + pl.vrx.try_iter().count();
        assert!(
            waiting <= 1,
            "{waiting} frames read ahead of a still picture"
        );
        smoothly(|| {
            pl.seek(Duration::from_millis(300));
            until(&mut pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
            pl.play();
            let rest = until(&mut pl, 15, |pl| pl.ended());
            assert_eq!(index(rest.last().unwrap()), 29);
            if rest.len() >= 15 {
                Ok(())
            } else {
                Err(format!("only {} frames were shown", rest.len()))
            }
        });
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_paused_picture_is_made_again_for_a_larger_size() {
        let d = dir("sharp");
        let p = d.join("a.mp4");
        clip(&p);
        let mut pl = Player::open(&p, paused(40), || {});
        until(&mut pl, 15, |pl| pl.shown.is_some());
        pl.seek(Duration::from_millis(500));
        let small = until(&mut pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
        let small = small.last().unwrap();
        assert_eq!(small.width, 40);
        pl.set_max_size(80, 80);
        let large = until(&mut pl, 15, |pl| matches!(pl.wait, Wait::Nothing));
        let large = large.last().unwrap();
        assert_eq!((large.width, large.at), (80, small.at));
        // Asked for on every UI frame: nothing more happens.
        let epoch = pl.epoch;
        pl.set_max_size(80, 80);
        pl.set_max_size(60, 60);
        assert_eq!(pl.epoch, epoch);
        std::fs::remove_dir_all(&d).ok();
    }

    /// A saved recording without its middle: the kept parts follow each other, picture and
    /// sound, as MP4 and as GIF.
    #[test]
    fn the_middle_can_be_cut_out() {
        let d = dir("cut");
        let p = d.join("a.mp4");
        clip_with_sound(&p, 48_000);
        let mut raw = crate::frames::RawFrame::default();
        let mut rd = FrameReader::open(&p).unwrap();
        rd.read(&mut raw, |_, _| false).unwrap();
        // A software-encoded file starts a frame late.
        let late = Duration::from_nanos(raw.start as u64 * 100);
        let frame = |i: u64| late + Duration::from_nanos(i * 1_000_000_000 / 30);
        let half = Duration::from_millis(5);
        // Frames 0 to 8 and 20 to 28.
        let keep = vec![
            frame(0) + half..frame(9) - half,
            frame(20) + half..frame(29) - half,
        ];
        let length: Duration = keep.iter().map(|r| r.end - r.start).sum();
        let out = d.join("b.mp4");
        let seen = std::cell::Cell::new(0.0);
        crate::trim(&p, &out, &keep, &|p| {
            assert!(p >= seen.get(), "progress went back");
            seen.set(p);
        })
        .unwrap();
        assert_eq!(seen.get(), 1.0);
        let info = crate::probe(&out).unwrap();
        let off = info.duration.as_secs_f64() - length.as_secs_f64();
        assert!(off.abs() < 0.07, "{:?} for {length:?}", info.duration);
        assert!(info.has_audio);
        let mut rd = FrameReader::open(&out).unwrap();
        let mut shown = Vec::new();
        while rd.read(&mut raw, |_, _| true).unwrap().is_some() {
            // Encoded twice, one colour alone can be off by half a frame's step.
            let px = rd.rgba(&raw, 8, 8);
            let i = (i32::from(px[0]) + 200 - i32::from(px[2])) as f32 / 12.0;
            shown.push(i.round() as i32);
        }
        let want: Vec<i32> = (0..9).chain(20..29).collect();
        assert_eq!(shown, want);
        let g = d.join("b.gif");
        let opts = crate::GifOptions {
            fps: 30,
            max_width: 0,
            keep,
            quality: 100,
            loop_forever: true,
        };
        crate::to_gif(&p, &g, &opts, &|_| {}).unwrap();
        let mut frames = GifFrames::open(&g).unwrap();
        let mut reds = Vec::new();
        while let Some((_, _, px)) = frames.next().unwrap() {
            reds.push(px[0]);
        }
        assert!(
            reds.iter().any(|r| *r < 12) && reds.iter().any(|r| *r > 215),
            "{reds:?}"
        );
        // Nothing of frames 10 to 19.
        assert!(!reds.iter().any(|r| (76..156).contains(r)), "{reds:?}");
        std::fs::remove_dir_all(&d).ok();
    }

    /// Write a clip for a look with other tools:
    /// `STINKSHOT_CLIP=<file.mp4> cargo test -p stinkshot-record --lib keep_a_clip -- --ignored`
    #[test]
    #[ignore = "writes the file named by STINKSHOT_CLIP"]
    fn keep_a_clip() {
        clip(Path::new(
            &std::env::var_os("STINKSHOT_CLIP").expect("STINKSHOT_CLIP"),
        ));
    }

    /// Previews, thumbnails and GIFs of a small recording have its colours (Windows' own
    /// conversion takes small videos for BT.601).
    #[test]
    fn a_small_video_keeps_its_colours() {
        let d = dir("colours");
        let p = d.join("a.mp4");
        clip(&p);
        let full = crate::frame_at(&p, Duration::ZERO, 0).unwrap();
        assert_eq!((full.width, full.height), (W, H));
        assert_colour(&full.data, 0);
        let last = crate::frame_at(&p, Duration::from_secs(5), 48).unwrap();
        assert_eq!((last.width, last.height), (80, 48));
        assert_colour(&last.data, 29);
        let strip = crate::thumbnails(&p, 3, 48).unwrap();
        assert_eq!(strip.len(), 3);
        // Halfway is frame 15, or 14 in a software-encoded file, which starts a frame late.
        let mut raw = crate::frames::RawFrame::default();
        let mut rd = FrameReader::open(&p).unwrap();
        rd.read(&mut raw, |_, _| false).unwrap();
        assert_colour(&strip[1].data, if raw.start > 100_000 { 14 } else { 15 });
        let g = d.join("a.gif");
        let opts = crate::GifOptions {
            fps: 10,
            max_width: 0,
            keep: Vec::new(),
            quality: 90,
            loop_forever: true,
        };
        crate::to_gif(&p, &g, &opts, &|_| {}).unwrap();
        let mut frames = GifFrames::open(&g).unwrap();
        let (_, _, first) = frames.next().unwrap().unwrap();
        assert_colour(first, 0);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_silent_preview_loops_scaled() {
        let d = dir("preview");
        let p = d.join("a.mp4");
        clip(&p);
        let opts = PlayOptions {
            max_w: 80,
            max_h: 80,
            sound: false,
            looping: true,
            autoplay: true,
            muted: false,
        };
        smoothly(|| {
            let mut pl = Player::open(&p, opts, || {});
            // Once around (a second) and into the second round.
            let got = until(&mut pl, 15, |pl| pl.clock.now() > 13_000_000);
            let info = pl.info().unwrap();
            assert_eq!((info.width, info.height), (W, H));
            assert!(info.has_sound && !info.is_gif);
            assert!(!pl.sound_live());
            assert!(got.iter().all(|f| (f.width, f.height) == (80, 48)));
            // Colours survive the NV12 path.
            assert_eq!(index(&got[0]), 0);
            assert_colour(&got[0].rgba, 0);
            // Every picture is the one of its time, however many are passed over. A software
            // encoder starts the picture a frame late, and again in the second round.
            for f in &got {
                let at = (f.at.as_secs_f64() * 30.0).round() as u32;
                assert!((at + 30 - index(f)) % 30 <= 2, "{} at {at}", index(f));
            }
            // Back to the start after the last frame.
            let idx: Vec<u32> = got.iter().map(index).collect();
            let wrap = idx.windows(2).position(|w| w[1] < w[0]);
            if got.len() >= 30 && wrap.is_some_and(|w| idx[w] >= 27 && idx[w + 1] <= 2) {
                Ok(())
            } else {
                Err(format!("{idx:?}"))
            }
        });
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
