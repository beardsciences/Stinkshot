//! The Trim window, open after a recording: the picture, the filmstrip with its In and Out
//! handles, the parts cut out between them (`keep`) and the playhead, and Discard / Save GIF /
//! Save MP4 (`Command::TrimDone`).
//!
//! Recordings are format-neutral until here: the format saved last (`recording.last_format`,
//! MP4 at first) is the primary button and what Enter saves. Discard asks first, then pushes
//! `Command::RecordCancel`: the shell deletes the raw recording and closes the window. Closing
//! the window (X or Esc) asks: Save Untrimmed (the whole recording in the format saved last),
//! Discard, or Keep Editing.
//!
//! The picture comes from the app's own player on the raw recording: the frame under the
//! handle being moved, or the kept part playing with its sound. The player has the file open,
//! so it is closed before the shell saves or deletes the recording (`submit`).

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use egui::{
    Align2, Color32, CornerRadius, Id, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use stinkshot_core::Rgba;
use stinkshot_platform::Hwnd;
use stinkshot_record::{MediaInfo, PlayOptions, Player};

use super::keep::{Handle, Keep};
use crate::history_player::{tip_key, upload, waker};
use crate::l10n::tr;
use crate::state::{Command, Shared, Surface, SurfaceStatus};
use crate::theme::{self, Icon};
use crate::toast::ui_common as uc;

// ---------------------------------------------------------------------------------------
// Pure logic
// ---------------------------------------------------------------------------------------

/// Number of filmstrip thumbnails that fill a strip without distortion.
fn filmstrip_count(strip_w: f32, strip_h: f32, aspect: f32) -> usize {
    let cell_w = (strip_h * aspect.max(0.2)).max(8.0);
    ((strip_w / cell_w).ceil() as usize).clamp(3, 24)
}

fn x_to_secs(x: f32, left: f32, width: f32, dur: f64) -> f64 {
    if width <= 0.0 {
        0.0
    } else {
        (((x - left) / width).clamp(0.0, 1.0) as f64) * dur
    }
}

fn secs_to_x(t: f64, left: f32, width: f32, dur: f64) -> f32 {
    if dur <= 0.0 {
        left
    } else {
        left + ((t / dur).clamp(0.0, 1.0) as f32) * width
    }
}

/// Time of the still picture for the handle moved last.
fn preview_time(active: Handle, keep: &Keep, playhead: f64) -> f64 {
    let at = keep.place(active);
    match (active, at) {
        // The last frame that stays is slightly before the end of its part.
        (Handle::Out | Handle::CutFrom(_), Some(t)) => (t - 0.05).clamp(0.0, keep.dur),
        (_, Some(t)) => t,
        (_, None) => playhead.clamp(keep.start, keep.end),
    }
}

/// Where Play starts: at the playhead or after the cut it is in, or at the start of what stays
/// when the playhead sits at the end.
fn play_start(playhead: f64, keep: &Keep) -> f64 {
    if playhead >= keep.last() - 0.05 {
        keep.first()
    } else {
        keep.after_cut(playhead.max(keep.first()))
    }
}

/// Where Tab moves focus among the `n` handles (`Keep::handles`). `at` is the focused one,
/// `any_focus` whether anything else has focus. None leaves it to egui: Tab past Out goes on
/// to the buttons. (The play button's two edges are handled by the caller.)
fn trim_tab_target(at: Option<usize>, n: usize, any_focus: bool, back: bool) -> Option<usize> {
    match (at, back) {
        (None, false) if !any_focus => Some(0),
        (Some(i), false) if i + 1 < n => Some(i + 1),
        (Some(i), true) if i > 0 => Some(i - 1),
        _ => None,
    }
}

fn secs(d: f64) -> Duration {
    Duration::from_secs_f64(d.max(0.0))
}

/// The key hint under the filmstrip: (key, what it does).
fn trim_hint() -> [(&'static str, &'static str); 6] {
    [
        ("I", tr!("shell.trim.hint.in")),
        ("O", tr!("shell.trim.hint.out")),
        ("X", tr!("shell.trim.cut")),
        (tr!("shell.trim.hint.arrows"), tr!("shell.trim.hint.move")),
        (
            tr!("shell.trim.hint.shift_arrows"),
            tr!("shell.trim.hint.second"),
        ),
        (tr!("shell.trim.hint.space"), tr!("shell.trim.hint.play")),
    ]
}

/// In-window question shown over the Trim window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrimPrompt {
    /// The Discard button: confirm deleting the recording.
    Discard,
    /// The window's close button or Esc: save as is, discard, or keep editing.
    Close,
}

/// What a prompt's buttons do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptChoice {
    KeepEditing,
    Discard,
    SaveUntrimmed,
}

/// Buttons a prompt offers, left to right (the last one is the primary button).
fn prompt_choices(p: TrimPrompt) -> &'static [PromptChoice] {
    match p {
        TrimPrompt::Discard => &[PromptChoice::KeepEditing, PromptChoice::Discard],
        TrimPrompt::Close => &[
            PromptChoice::KeepEditing,
            PromptChoice::Discard,
            PromptChoice::SaveUntrimmed,
        ],
    }
}

/// Prompt title and body. `gif`: Save Untrimmed saves a GIF (the format saved last).
fn prompt_text(p: TrimPrompt, gif: bool) -> (&'static str, String) {
    let fmt = if gif { "GIF" } else { "MP4" };
    match p {
        TrimPrompt::Discard => (
            tr!("shell.trim.discard_prompt"),
            tr!("shell.trim.discard_prompt.body").to_string(),
        ),
        TrimPrompt::Close => (
            tr!("shell.trim.save_prompt"),
            tr!("shell.trim.save_prompt.body", fmt = fmt),
        ),
    }
}

/// The `TrimDone` that saves the `keep` parts (none = everything) as a GIF (`gif`) or MP4.
fn trim_done(keep: Vec<Range<Duration>>, gif: bool) -> Command {
    Command::TrimDone {
        keep,
        as_gif: gif,
        as_mp4: !gif,
    }
}

/// The Trim window's primary format: the one saved last.
fn prefers_gif(shared: &Shared) -> bool {
    shared.config.recording.last_format == stinkshot_core::config::VideoFormat::Gif
}

// ---------------------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------------------

/// The filmstrip's pictures, read once on a worker.
#[derive(Default)]
struct Film {
    started: bool,
    rx: Option<Receiver<Vec<Rgba>>>,
    cells: Vec<egui::TextureHandle>,
}

impl Film {
    fn run(&mut self, ctx: &egui::Context, source: &Path, info: &MediaInfo) {
        if !std::mem::replace(&mut self.started, true) {
            self.start(ctx, source, info);
        }
        let Some(rx) = &self.rx else { return };
        match rx.try_recv() {
            Ok(strip) => {
                self.cells = strip
                    .iter()
                    .filter(|img| img.width > 0 && img.height > 0)
                    .enumerate()
                    .map(|(i, img)| {
                        ctx.load_texture(
                            format!("trim_thumb_{i}"),
                            uc::rgba_to_color_image(img),
                            egui::TextureOptions::LINEAR,
                        )
                    })
                    .collect();
                self.rx = None;
            }
            Err(TryRecvError::Disconnected) => self.rx = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    fn start(&mut self, ctx: &egui::Context, source: &Path, info: &MediaInfo) {
        let aspect = if info.height > 0 {
            info.width as f32 / info.height as f32
        } else {
            16.0 / 9.0
        };
        let count = filmstrip_count(TRIM_W - 2.0 * TRIM_MARGIN, STRIP_H, aspect);
        let (tx, rx) = channel();
        let (source, wake) = (source.to_path_buf(), waker(ctx));
        let started = uc::spawn_worker("trim-filmstrip", move || {
            let strip = stinkshot_record::thumbnails(&source, count, (STRIP_H * 2.0) as u32);
            let _ = tx.send(strip.unwrap_or_else(|e| {
                log::warn!("filmstrip failed: {e:#}");
                Vec::new()
            }));
            wake();
        });
        self.rx = started.then_some(rx);
    }

    fn loading(&self) -> bool {
        self.rx.is_some()
    }
}

/// The large picture. The player opens with the first frame drawn and again after a failed
/// save.
#[derive(Default)]
struct Preview {
    player: Option<Player>,
    tex: Option<egui::TextureHandle>,
    /// The place a still picture was last asked for.
    at: Duration,
    muted: bool,
}

impl Preview {
    /// Take the picture that is due, `px` physical pixels large at most.
    fn run(&mut self, ctx: &egui::Context, source: &Path, px: (u32, u32)) -> &mut Player {
        if self.player.is_none() {
            self.at = Duration::ZERO;
        }
        let muted = self.muted;
        let player = self.player.get_or_insert_with(|| {
            let options = PlayOptions {
                max_w: px.0,
                max_h: px.1,
                sound: true,
                looping: false,
                autoplay: false,
                muted,
            };
            Player::open(source, options, waker(ctx))
        });
        player.set_max_size(px.0, px.1);
        if let Some(f) = player.poll() {
            upload(ctx, &mut self.tex, "trim_preview", f, true);
        }
        if let Some(d) = player.wake_in() {
            ctx.request_repaint_after(d);
        }
        player
    }

    /// The still picture at `at`.
    fn show_frame(&mut self, at: Duration) {
        if let Some(player) = &mut self.player
            && self.at != at
        {
            self.at = at;
            player.seek(at);
        }
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(player) = &mut self.player {
            player.set_muted(self.muted);
        }
    }

    /// Let go of the file. The last picture stays.
    fn close(&mut self) {
        self.player = None;
    }

    /// There is no picture and there will be none.
    fn failed(&self) -> bool {
        let error = self.player.as_ref().and_then(Player::error);
        self.tex.is_none() && error.is_some()
    }
}

// ---------------------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------------------

const TRIM_W: f32 = 560.0;
const TRIM_H: f32 = 600.0;
const TRIM_MIN: egui::Vec2 = egui::vec2(460.0, 490.0);
const TRIM_MARGIN: f32 = 20.0;
const STRIP_H: f32 = 56.0;
const HANDLE_W: f32 = 8.0;
const BUTTON_H: f32 = 34.0;

pub struct TrimWindow {
    /// Take the foreground when created (not when a capture is open in front).
    pub(crate) steal_focus: bool,
    source: PathBuf,
    info: MediaInfo,
    keep: Keep,
    /// In seconds.
    playhead: f64,
    /// Moved last: the still picture is its, and so are the arrows with nothing focused.
    active: Handle,
    dragging: Option<Handle>,
    film: Film,
    preview: Preview,
    /// The kept part plays, over and over.
    playing: bool,
    progress: Option<f32>,
    submitted: bool,
    prompt: Option<TrimPrompt>,
    place: uc::Placement,
    /// Focus ids of the handles from the last frame, in Tab order.
    focus_ids: Vec<(Handle, Id)>,
    /// Focus id of the play button, which sits before In in Tab order.
    play_id: Option<Id>,
}

/// Where everything is in the window.
struct Places {
    inner: Rect,
    picture: Rect,
    film: Rect,
    times: Rect,
    hint: Rect,
    status: Rect,
    buttons: Rect,
}

impl Places {
    fn of(window: Rect) -> Places {
        let inner = window.shrink(TRIM_MARGIN);
        // From the bottom edge up; the picture gets what is left.
        let buttons = Rect::from_min_max(
            pos2(inner.left(), inner.bottom() - BUTTON_H),
            inner.right_bottom(),
        );
        // A line of text over `below`, taller with the Windows Text size.
        let ts = theme::text_scale_now().max(1.0);
        let line = |below: Rect, gap: f32, h: f32| {
            Rect::from_min_size(
                pos2(inner.left(), below.top() - gap - h * ts),
                vec2(inner.width(), h * ts),
            )
        };
        let status = line(buttons, 10.0, 18.0);
        let hint = line(status, 6.0, 16.0);
        let times = line(hint, 4.0, 16.0);
        let film = Rect::from_min_size(
            pos2(inner.left(), times.top() - 8.0 - STRIP_H),
            vec2(inner.width(), STRIP_H),
        );
        let picture = Rect::from_min_max(
            pos2(inner.left(), inner.top() + 28.0 * ts),
            pos2(inner.right(), film.top() - 14.0),
        );
        Places {
            inner,
            picture,
            film,
            times,
            hint,
            status,
            buttons,
        }
    }
}

/// What every part of the window draws with.
struct Look {
    p: &'static theme::Palette,
    accent: Color32,
    /// Saving: nothing can be changed.
    busy: bool,
    /// GIF was saved last.
    gif: bool,
}

/// A button along the bottom.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pressed {
    Discard,
    SaveGif,
    SaveMp4,
}

impl TrimWindow {
    /// The size the window opens with: larger with the Windows Text size, like its rows.
    pub(crate) fn open_size(&self) -> egui::Vec2 {
        let grow = (theme::text_scale_now() - 1.0).max(0.0);
        let want = vec2(TRIM_W, TRIM_H) + vec2(220.0, 90.0) * grow;
        self.place.fit(want, TRIM_MIN)
    }

    pub fn new(source: PathBuf, info: MediaInfo) -> Self {
        let dur = info.duration.as_secs_f64().max(0.1);
        Self {
            steal_focus: true,
            source,
            info,
            keep: Keep::all(dur),
            playhead: 0.0,
            active: Handle::Playhead,
            dragging: None,
            film: Film::default(),
            preview: Preview::default(),
            playing: false,
            progress: None,
            submitted: false,
            prompt: None,
            place: uc::Placement::under_cursor(),
            focus_ids: Vec::new(),
            play_id: None,
        }
    }

    /// The filmstrip and the first picture have loaded (the demo harness waits for them
    /// before it records the window).
    #[cfg(test)]
    pub fn loaded(&self) -> bool {
        !self.film.cells.is_empty() && self.preview.tex.is_some()
    }

    /// Shell reports export progress (0..1) while a TrimDone job runs; None = idle.
    pub fn set_progress(&mut self, p: Option<f32>) {
        if self.progress.is_some() && p.is_none() {
            // Job finished (or failed): allow another save if the shell keeps the window.
            self.submitted = false;
        }
        self.progress = p.map(|v| v.clamp(0.0, 1.0));
    }

    fn busy(&self) -> bool {
        self.submitted || self.progress.is_some()
    }

    fn has_sound(&self) -> bool {
        self.info.has_audio && stinkshot_record::SOUND_PLAYBACK_SUPPORTED
    }

    fn toggle_play(&mut self) {
        if self.playing {
            return self.pause();
        }
        self.active = Handle::Playhead;
        self.playhead = play_start(self.playhead, &self.keep);
        self.preview.show_frame(secs(self.playhead));
        if let Some(player) = &mut self.preview.player
            && player.error().is_none()
        {
            player.play();
            self.playing = true;
        }
    }

    /// Stop playing. The picture stays: it is the one at the playhead.
    fn pause(&mut self) {
        if std::mem::take(&mut self.playing) {
            self.preview.at = secs(self.playhead);
            if let Some(player) = &mut self.preview.player {
                player.pause();
            }
        }
    }

    /// Move `handle` to `t` seconds, as far as it can go. The playhead stays between In and Out.
    fn move_to(&mut self, handle: Handle, t: f64) {
        self.pause();
        self.active = handle;
        self.keep.move_to(handle, t);
        if handle == Handle::Playhead {
            self.playhead = t;
        }
        self.playhead = self.playhead.clamp(self.keep.start, self.keep.end);
    }

    /// Cut a piece out at the playhead, to adjust with its two handles.
    fn cut_out(&mut self) {
        self.pause();
        if let Some(i) = self.keep.cut(self.playhead) {
            self.active = Handle::CutTo(i);
        }
    }

    fn put_back(&mut self, cut: usize) {
        self.pause();
        self.keep.restore(cut);
        self.active = Handle::Playhead;
    }

    /// Ask before the recording is closed or thrown away.
    fn ask(&mut self, prompt: TrimPrompt) {
        self.pause();
        self.prompt = Some(prompt);
    }

    fn save(&mut self, shared: &mut Shared, gif: bool) {
        self.submit(shared, trim_done(self.keep.ranges(), gif));
    }

    /// Hand the recording over to be saved. The shell moves the file, so nothing in here may
    /// have it open.
    fn submit(&mut self, shared: &mut Shared, done: Command) {
        self.pause();
        self.preview.close();
        self.submitted = true;
        shared.outbox.push(done);
    }

    /// Take the picture that is due. Playing goes around the kept parts, the playhead with it.
    fn run_preview(&mut self, ctx: &egui::Context, picture: Rect) {
        let ppp = ctx.pixels_per_point();
        let px = |len: f32| (len * ppp).max(1.0) as u32;
        let size = (px(picture.width()), px(picture.height()));
        let player = self.preview.run(ctx, &self.source, size);
        if !self.playing {
            return;
        }
        if player.error().is_some() {
            self.playing = false;
            return;
        }
        self.active = Handle::Playhead;
        let at = player.position().as_secs_f64();
        let (first, last) = (self.keep.first(), self.keep.last());
        // A seek can show the frame that begins a little before its time.
        let slack = 0.05;
        let next = if player.ended() || at >= last || at < first - slack {
            first
        } else {
            self.keep.after_cut(at)
        };
        if (next - at).abs() > slack {
            player.seek(secs(next));
            player.play();
        }
        self.playhead = next;
    }

    /// Tab walks In, Playhead and Out (Shift+Tab back) with a focus ring on each.
    fn move_focus(&mut self, ctx: &egui::Context) {
        let ids = &self.focus_ids;
        if ids.is_empty() {
            return;
        }
        let (tab, back, arrows) = ctx.input(|i| {
            (
                i.key_pressed(Key::Tab),
                i.modifiers.shift,
                i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowRight),
            )
        });
        let focused = ctx.memory(|m| m.focused());
        let at = focused.and_then(|f| ids.iter().position(|(_, id)| *id == f));
        // The play button is drawn before the strip, so egui alone would go from it to the
        // playhead and skip In, and Shift+Tab from In would never reach it.
        let on_play = focused.is_some() && focused == self.play_id;
        let to = if tab && on_play && !back {
            Some(ids[0].1)
        } else if tab && at == Some(0) && back {
            self.play_id
        } else if tab {
            trim_tab_target(at, ids.len(), focused.is_some(), back).map(|t| ids[t].1)
        } else {
            None
        };
        // The arrows move a handle; they must not move focus as well.
        let keep = arrows && (focused.is_none() || at.is_some());
        if to.is_some() || keep {
            ctx.memory_mut(|m| {
                m.move_focus(egui::FocusDirection::None);
                if let Some(to) = to {
                    m.request_focus(to);
                }
            });
        }
    }

    fn read_keys(&mut self, ctx: &egui::Context, shared: &mut Shared) {
        if self.busy() || ctx.text_edit_focused() {
            return;
        }
        let (
            shift,
            [
                esc,
                enter,
                space,
                left,
                right,
                key_in,
                key_out,
                mute,
                cut,
                del,
                back,
            ],
        ) = ctx.input(|i| {
            let keys = [
                Key::Escape,
                Key::Enter,
                Key::Space,
                Key::ArrowLeft,
                Key::ArrowRight,
                Key::I,
                Key::O,
                Key::M,
                Key::X,
                Key::Delete,
                Key::Backspace,
            ];
            (i.modifiers.shift, keys.map(|k| i.key_pressed(k)))
        });
        // A focused button takes Space and Enter as its own click (egui), and the arrows walk
        // between buttons: those keys are the window's with nothing or a handle focused.
        let focused = ctx.memory(|m| m.focused());
        let on = focused.and_then(|f| {
            let on = self.focus_ids.iter().find(|(_, id)| *id == f);
            on.map(|(handle, _)| *handle)
        });
        let free = focused.is_none() || on.is_some();
        if space && free {
            self.toggle_play();
        }
        if mute && self.has_sound() {
            self.preview.toggle_mute();
        }
        for (key, handle) in [(key_in, Handle::In), (key_out, Handle::Out)] {
            if key {
                let active = self.active;
                self.move_to(handle, self.playhead);
                self.active = active;
            }
        }
        if cut {
            self.cut_out();
        }
        if (del || back)
            && free
            && let Some(i) = on.unwrap_or(self.active).cut()
        {
            self.put_back(i);
        }
        if left != right && free {
            let handle = on.unwrap_or(self.active);
            let from = self.keep.place(handle).unwrap_or(self.playhead);
            let step = if shift { 1.0 } else { 0.1 };
            self.move_to(handle, if left { from - step } else { from + step });
        }
        if esc {
            self.ask(TrimPrompt::Close);
        } else if enter && free {
            self.save(shared, prefers_gif(shared));
        }
    }

    // -----------------------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------------------

    fn draw(&mut self, ui: &mut Ui, at: &Places, look: &Look) -> Option<Pressed> {
        self.draw_title(ui, at.inner, look);
        self.draw_picture(ui, at.picture, look);
        self.draw_film(ui, at.film, look);
        self.draw_times(ui, at.times, look);
        draw_hint(ui, at.hint, look);
        self.draw_status(ui, at.status, look);
        draw_buttons(ui, at.buttons, look)
    }

    fn draw_title(&self, ui: &Ui, inner: Rect, look: &Look) {
        let painter = ui.painter();
        painter.text(
            inner.left_top() + vec2(0.0, 2.0),
            Align2::LEFT_TOP,
            tr!("shell.trim.title"),
            theme::semibold(14.0),
            look.p.text,
        );
        let name = self.source.file_name().unwrap_or_default();
        painter.text(
            inner.right_top() + vec2(0.0, 3.0),
            Align2::RIGHT_TOP,
            format!(
                "{} \u{b7} {}",
                name.to_string_lossy(),
                uc::fmt_clock(secs(self.keep.dur))
            ),
            uc::font(12.0),
            look.p.text_tertiary,
        );
    }

    fn draw_picture(&mut self, ui: &mut Ui, area: Rect, look: &Look) {
        let painter = ui.painter().clone();
        painter.rect_filled(
            area,
            CornerRadius::same(8),
            Color32::from_rgb(0x14, 0x14, 0x14),
        );
        // The well is always near-black, so its text uses the dark theme's grey (the light
        // theme's grey would fall below 4.5:1 here).
        let grey = theme::DARK.text_tertiary;
        if let Some(tex) = &self.preview.tex {
            let [w, h] = tex.size();
            painter.image(
                tex.id(),
                uc::contain_rect(area.shrink(1.0), w as f32, h as f32),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else if self.preview.failed() {
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                tr!("shell.trim.no_preview"),
                uc::font(12.0),
                grey,
            );
        } else {
            wait_label(&painter, area.center(), tr!("shell.trim.loading"), grey);
        }
        painter.rect_stroke(
            area,
            CornerRadius::same(8),
            Stroke::new(1.0, look.p.stroke),
            StrokeKind::Inside,
        );

        // The time of the picture.
        let shown = preview_time(self.active, &self.keep, self.playhead);
        let text = uc::fmt_tenths(secs(shown));
        let text = painter.layout_no_wrap(text, uc::font(12.0), Color32::WHITE);
        let tag = Rect::from_min_size(
            area.left_bottom() + vec2(8.0, -8.0 - text.size().y - 6.0),
            text.size() + vec2(12.0, 6.0),
        );
        painter.rect_filled(tag, CornerRadius::same(4), Color32::from_black_alpha(170));
        painter.galley(tag.min + vec2(6.0, 3.0), text, Color32::WHITE);

        // Cut out, mute, then play: Tab goes from play to the handles.
        let play_at = area.right_bottom() - vec2(8.0 + 18.0, 8.0 + 18.0);
        let cut_at = play_at - vec2(if self.has_sound() { 88.0 } else { 44.0 }, 0.0);
        let name = tr!("shell.trim.cut");
        let tip = tip_key(tr!("shell.trim.cut.tip"), "X");
        if disc_button(ui, "trim_cut", cut_at, Icon::Scissors, name, &tip).clicked() && !look.busy {
            self.cut_out();
        }
        if self.has_sound() {
            let (icon, name) = if self.preview.muted {
                (Icon::SpeakerOff, tr!("history.player.unmute"))
            } else {
                (Icon::Speaker, tr!("history.player.mute"))
            };
            let at = play_at - vec2(44.0, 0.0);
            if disc_button(ui, "trim_mute", at, icon, name, &tip_key(name, "M")).clicked() {
                self.preview.toggle_mute();
            }
        }
        let (icon, name) = if self.playing {
            (Icon::Pause, tr!("history.player.pause"))
        } else {
            (Icon::Play, tr!("history.act.play"))
        };
        let tip = tip_key(name, tr!("history.player.key.space"));
        let play = disc_button(ui, "trim_play", play_at, icon, name, &tip);
        self.play_id = Some(play.id);
        if play.clicked() && !look.busy {
            self.toggle_play();
        }
    }

    fn draw_film(&mut self, ui: &mut Ui, strip: Rect, look: &Look) {
        let painter = ui.painter().clone();
        painter.rect_filled(
            strip,
            CornerRadius::same(6),
            Color32::from_rgb(0x1e, 0x1e, 0x1e),
        );
        let cell_w = strip.width() / self.film.cells.len().max(1) as f32;
        for (i, tex) in self.film.cells.iter().enumerate() {
            let cell = Rect::from_min_size(
                pos2(strip.left() + i as f32 * cell_w, strip.top()),
                vec2(cell_w - 1.0, strip.height()),
            );
            let [w, h] = tex.size();
            let (u0, v0, u1, v1) = uc::cover_uv((w as f32, h as f32), cell.width(), cell.height());
            painter.image(
                tex.id(),
                cell,
                Rect::from_min_max(pos2(u0, v0), pos2(u1, v1)),
                Color32::WHITE,
            );
        }
        if self.film.loading() {
            // The strip is always dark grey: the dark theme's grey reads on it.
            let grey = theme::DARK.text_tertiary;
            wait_label(&painter, strip.center(), tr!("shell.trim.reading"), grey);
        }

        // What goes is dimmed, what stays has rails.
        let dur = self.keep.dur;
        let x_of = |t: f64| secs_to_x(t, strip.left(), strip.width(), dur);
        let (xs, xe) = (x_of(self.keep.start), x_of(self.keep.end));
        let fill = |x0: f32, x1: f32, y0: f32, y1: f32, colour: Color32| {
            let r = Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
            painter.rect_filled(r, CornerRadius::ZERO, colour);
        };
        let (top, bottom) = (strip.top(), strip.bottom());
        let dim = Color32::from_black_alpha(153);
        fill(strip.left(), xs, top, bottom, dim);
        fill(xe, strip.right(), top, bottom, dim);
        for (_, (from, to)) in self.keep.cuts() {
            let (from, to) = (x_of(from).max(xs), x_of(to).min(xe));
            fill(from, to, top, bottom, Color32::from_black_alpha(200));
        }
        for (from, to) in self.keep.parts() {
            let (from, to) = (x_of(from), x_of(to));
            fill(from, to, top, top + 2.0, look.accent);
            fill(from, to, bottom - 2.0, bottom, look.accent);
        }

        // The playhead. Its ends stick out past the pictures: in the text colour, so they show
        // on a light window too.
        let x = x_of(self.playhead.clamp(self.keep.start, self.keep.end));
        let line = |y0: f32, y1: f32, colour: Color32| {
            painter.line_segment([pos2(x, y0), pos2(x, y1)], Stroke::new(2.0, colour));
        };
        line(top, bottom, Color32::WHITE);
        line(top - 3.0, top, look.p.text);
        line(bottom, bottom + 3.0, look.p.text);

        let scrub = self.scrub(ui, strip, x, look);
        let mut ids = vec![(Handle::Playhead, scrub)];
        // The two ends of a cut stand beside it, so both can be taken however short it is.
        let bar = |x: f32| Rect::from_x_y_ranges(x..=x + HANDLE_W, strip.y_range());
        let cuts: Vec<_> = self.keep.cuts().collect();
        for (i, (from, to)) in cuts {
            for (handle, x) in [
                (Handle::CutFrom(i), x_of(from) - HANDLE_W),
                (Handle::CutTo(i), x_of(to)),
            ] {
                ids.push((handle, self.handle(ui, strip, handle, bar(x), look)));
            }
            let (from, to) = (x_of(from).max(xs), x_of(to).min(xe));
            if self.put_back_button(ui, strip, i, from..to, look) {
                self.put_back(i);
                break;
            }
        }
        for (handle, x) in [(Handle::In, xs), (Handle::Out, xe)] {
            let bar = bar(x - HANDLE_W / 2.0);
            ids.push((handle, self.handle(ui, strip, handle, bar, look)));
        }
        let order = self.keep.handles();
        ids.sort_by_key(|(h, _)| order.iter().position(|o| o == h));
        self.focus_ids = ids;
    }

    /// The round button that puts a cut (`span` on the strip) back in. True when clicked. It
    /// sits in the cut, or over it when that is too narrow.
    fn put_back_button(
        &self,
        ui: &mut Ui,
        strip: Rect,
        cut: usize,
        span: Range<f32>,
        look: &Look,
    ) -> bool {
        let x = (span.start + span.end) / 2.0;
        let y = if span.end - span.start >= 20.0 {
            strip.center().y
        } else {
            strip.top() - 8.0
        };
        let r = Rect::from_center_size(pos2(x, y), vec2(18.0, 18.0));
        let resp = ui.interact(
            r,
            ui.scope_id().with(("trim_put_back", cut)),
            Sense::click(),
        );
        let name = tr!("shell.trim.put_back");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !look.busy, name));
        crate::a11y::focus_ring(&resp);
        let (back, front) = if resp.hovered() && !look.busy {
            (Color32::WHITE, Color32::from_gray(20))
        } else {
            (Color32::from_gray(70), Color32::WHITE)
        };
        ui.painter().circle_filled(r.center(), 9.0, back);
        let icon = Rect::from_center_size(r.center(), vec2(11.0, 11.0));
        theme::widgets::paint_icon(ui.painter(), icon, Icon::Close, front);
        let tip = tip_key(name, tr!("shell.trim.key.delete"));
        resp.on_hover_text(tip).clicked() && !look.busy
    }

    /// The strip itself moves the playhead (a click, a drag, or the arrows while focused).
    /// `x` is where the playhead is.
    fn scrub(&mut self, ui: &mut Ui, strip: Rect, x: f32, look: &Look) -> Id {
        let sense = if look.busy {
            Sense::hover()
        } else {
            Sense::click_and_drag()
        };
        let resp = ui.interact(strip, ui.scope_id().with("trim_scrub"), sense);
        if (resp.clicked() || resp.dragged())
            && self.dragging.is_none()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let t = x_to_secs(pos.x, strip.left(), strip.width(), self.keep.dur);
            self.move_to(Handle::Playhead, t);
        }
        let at = self.playhead;
        resp.widget_info(|| egui::WidgetInfo::slider(!look.busy, at, tr!("shell.trim.playhead")));
        self.take_arrows(ui, &resp, Handle::Playhead);
        if resp.has_focus() {
            // The ring goes around the playhead, not the whole strip.
            let r = Rect::from_center_size(
                pos2(x, strip.center().y),
                vec2(10.0, strip.height() + 10.0),
            );
            ui.painter().rect_stroke(
                r,
                CornerRadius::same(4),
                Stroke::new(2.0, look.p.text),
                StrokeKind::Outside,
            );
        }
        resp.id
    }

    /// A handle to drag, drawn as `bar`: In and Out in the accent colour, those of a cut white.
    fn handle(&mut self, ui: &mut Ui, strip: Rect, handle: Handle, bar: Rect, look: &Look) -> Id {
        let center = bar.center();
        let sense = if look.busy {
            Sense::hover()
        } else {
            Sense::drag()
        };
        let resp = ui.interact(
            match handle {
                // Not over its cut: the button is there.
                Handle::CutFrom(_) => bar.with_min_x(bar.left() - 6.0),
                Handle::CutTo(_) => bar.with_max_x(bar.right() + 6.0),
                _ => bar.expand2(vec2(6.0, 0.0)),
            },
            ui.scope_id().with(("trim_handle", handle)),
            sense,
        );
        let name = match handle {
            Handle::In => tr!("shell.trim.start"),
            Handle::Out => tr!("shell.trim.end"),
            Handle::CutFrom(_) => tr!("shell.trim.cut_start"),
            Handle::CutTo(_) => tr!("shell.trim.cut_end"),
            Handle::Playhead => tr!("shell.trim.playhead"),
        };
        let at = self.keep.place(handle).unwrap_or(self.playhead);
        resp.widget_info(|| egui::WidgetInfo::slider(!look.busy, at, name));
        self.take_arrows(ui, &resp, handle);
        crate::a11y::focus_ring(&resp);
        let lit = !look.busy && (resp.hovered() || resp.dragged());
        let (fill, notch) = match (handle.cut(), lit) {
            (Some(_), true) => (Color32::WHITE, Color32::BLACK),
            (Some(_), false) => (Color32::from_gray(215), Color32::from_gray(50)),
            (None, true) => (
                look.accent.lerp_to_gamma(Color32::WHITE, 0.25),
                look.p.on_accent,
            ),
            (None, false) => (look.accent, look.p.on_accent),
        };
        let painter = ui.painter();
        painter.rect_filled(bar, CornerRadius::same(3), fill);
        // Grip notch.
        painter.line_segment(
            [center - vec2(0.0, 7.0), center + vec2(0.0, 7.0)],
            Stroke::new(1.5, notch),
        );
        if lit {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.drag_started() {
            self.dragging = Some(handle);
        }
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            // A cut's handles stand beside the time they are for.
            let beside = match handle {
                Handle::CutFrom(_) => HANDLE_W / 2.0,
                Handle::CutTo(_) => -HANDLE_W / 2.0,
                _ => 0.0,
            };
            let t = x_to_secs(pos.x + beside, strip.left(), strip.width(), self.keep.dur);
            self.move_to(handle, t);
        }
        if resp.drag_stopped() {
            self.dragging = None;
        }
        resp.id
    }

    /// The arrows move a focused handle instead of the focus, and the picture shows its place
    /// once it gets the focus.
    fn take_arrows(&mut self, ui: &Ui, resp: &egui::Response, handle: Handle) {
        if resp.gained_focus() && !self.playing {
            self.active = handle;
        }
        if resp.has_focus() {
            let arrows = egui::EventFilter {
                horizontal_arrows: true,
                ..Default::default()
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, arrows));
        }
    }

    fn draw_times(&self, ui: &Ui, row: Rect, look: &Look) {
        let text = |at: Pos2, align: Align2, text: String, colour: Color32| {
            ui.painter().text(at, align, text, uc::font(12.0), colour);
        };
        let of = |t: f64| uc::fmt_tenths(secs(t));
        let (grey, p) = (look.p.text_tertiary, look.p);
        text(
            row.left_center(),
            Align2::LEFT_CENTER,
            of(self.keep.start),
            grey,
        );
        text(
            row.center(),
            Align2::CENTER_CENTER,
            tr!("shell.trim.keep", t = of(self.keep.total())),
            p.text_secondary,
        );
        text(
            row.right_center(),
            Align2::RIGHT_CENTER,
            of(self.keep.end),
            grey,
        );
    }

    /// Progress while saving, with the logo spinner in front. Otherwise a word about large GIFs.
    fn draw_status(&self, ui: &Ui, mut row: Rect, look: &Look) {
        let painter = ui.painter();
        if !look.busy {
            if self.keep.total() > 30.0 {
                let grey = look.p.text_tertiary;
                let text = tr!("shell.trim.gif_warning");
                let g = uc::one_line(painter, text, uc::font(12.0), grey, row.width());
                painter.galley(row.left_center() - vec2(0.0, g.size().y / 2.0), g, grey);
            }
            return;
        }
        let spin = Rect::from_center_size(row.left_center() + vec2(9.0, 0.0), vec2(18.0, 18.0));
        if crate::logo_anim::paint_spinner(painter, spin) {
            row.min.x += 26.0;
        }
        if self.progress.is_some() {
            row.max.x -= 64.0;
        }
        let bar = Rect::from_min_size(row.left_center() - vec2(0.0, 2.0), vec2(row.width(), 4.0));
        painter.rect_filled(
            bar,
            CornerRadius::same(2),
            Color32::from_rgb(0x3a, 0x3a, 0x3a),
        );
        // Before the first progress report a short piece sweeps across.
        let (from, to) = match self.progress {
            Some(p) => (0.0, p),
            None => {
                let t = ((ui.input(|i| i.time) * 0.8) % 1.0) as f32;
                (t * 1.25 - 0.25, t * 1.25)
            }
        };
        let x = |f: f32| bar.left() + bar.width() * f.clamp(0.0, 1.0);
        let done = Rect::from_x_y_ranges(x(from)..=x(to), bar.y_range());
        if done.width() > 0.0 {
            painter.rect_filled(done, CornerRadius::same(2), look.accent);
        }
        if let Some(p) = self.progress {
            painter.text(
                pos2(row.right() + 64.0, row.center().y),
                Align2::RIGHT_CENTER,
                format!("{}%", (p * 100.0).round() as i32),
                uc::font(12.0),
                look.p.text_secondary,
            );
        }
    }

    /// The question over the window, if there is one, and what its answer does.
    fn show_prompt(
        &mut self,
        ctx: &egui::Context,
        shared: &mut Shared,
        look: &Look,
    ) -> SurfaceStatus {
        let Some(prompt) = self.prompt else {
            return SurfaceStatus::Open;
        };
        let (title, body) = prompt_text(prompt, look.gif);
        let choices = prompt_choices(prompt);
        let n = choices.len() as f32;
        let btn_w = 132.0;
        let modal = egui::Modal::new(Id::unique("trim_prompt")).show(ctx, |ui| {
            ui.set_width(btn_w * n + 8.0 * (n - 1.0));
            ui.label(
                egui::RichText::new(title)
                    .font(theme::semibold(15.0))
                    .color(look.p.text),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(body)
                    .size(theme::pt(ui.ctx(), 12.0))
                    .color(look.p.text_secondary),
            );
            ui.add_space(14.0);
            let mut picked = None;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (i, choice) in choices.iter().enumerate() {
                    let (label, kind) = match choice {
                        PromptChoice::KeepEditing => {
                            (tr!("shell.trim.keep_editing"), uc::BtnKind::Neutral)
                        }
                        PromptChoice::Discard if prompt == TrimPrompt::Discard => {
                            (tr!("shell.trim.discard"), uc::BtnKind::Danger)
                        }
                        PromptChoice::Discard => (tr!("shell.trim.discard"), uc::BtnKind::Neutral),
                        PromptChoice::SaveUntrimmed => {
                            (tr!("shell.trim.save_untrimmed"), uc::BtnKind::Accent)
                        }
                    };
                    let (r, _) = ui.allocate_exact_size(vec2(btn_w, BUTTON_H), Sense::hover());
                    let id = ("trim_prompt", i);
                    if uc::rect_button(ui, id, r, label, kind, true, look.p, look.accent).clicked()
                    {
                        picked = Some(*choice);
                    }
                }
            });
            picked
        });
        match modal.inner {
            // Discard from the close prompt still goes through the usual confirm.
            Some(PromptChoice::Discard) if prompt == TrimPrompt::Close => {
                self.prompt = Some(TrimPrompt::Discard);
            }
            Some(PromptChoice::Discard) => {
                // RecordCancel semantics here: the shell drops the untrimmed recording.
                shared.outbox.push(Command::RecordCancel);
                return SurfaceStatus::Close;
            }
            Some(PromptChoice::SaveUntrimmed) => {
                self.prompt = None;
                if self.progress.is_none() {
                    self.submit(shared, trim_done(Vec::new(), look.gif));
                }
            }
            Some(PromptChoice::KeepEditing) => self.prompt = None,
            None if modal.should_close() => self.prompt = None,
            None => {}
        }
        SurfaceStatus::Open
    }
}

/// A round button on the picture: a white icon on a dark disc, `name` for a screen reader and
/// `tip` with its key.
fn disc_button(
    ui: &mut Ui,
    id: &str,
    center: Pos2,
    icon: Icon,
    name: &str,
    tip: &str,
) -> egui::Response {
    let r = Rect::from_center_size(center, vec2(36.0, 36.0));
    let resp = ui.interact(r, ui.scope_id().with(id), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    crate::a11y::focus_ring(&resp);
    let alpha = if resp.hovered() { 220 } else { 170 };
    ui.painter()
        .circle_filled(center, 18.0, Color32::from_black_alpha(alpha));
    theme::widgets::paint_icon(
        ui.painter(),
        Rect::from_center_size(center, vec2(18.0, 18.0)),
        icon,
        Color32::WHITE,
    );
    resp.on_hover_text(tip)
}

/// A centered "label" with the logo spinner in front, for the window's waits.
fn wait_label(painter: &egui::Painter, center: Pos2, text: &str, col: Color32) {
    let g = painter.layout_no_wrap(text.to_string(), uc::font(12.0), col);
    let (spin, gap) = (16.0, 8.0);
    let w = spin + gap + g.size().x;
    let left = center.x - w / 2.0;
    let spun = crate::logo_anim::paint_spinner(
        painter,
        Rect::from_center_size(pos2(left + spin / 2.0, center.y), vec2(spin, spin)),
    );
    let x = if spun {
        left + spin + gap
    } else {
        center.x - g.size().x / 2.0
    };
    painter.galley(pos2(x, center.y - g.size().y / 2.0), g, col);
}

/// The keys, in the secondary grey, and what they do, in the tertiary one.
fn draw_hint(ui: &Ui, row: Rect, look: &Look) {
    let grey = look.p.text_tertiary;
    let what = egui::TextFormat::simple(uc::font(11.0), grey);
    let key = egui::TextFormat::simple(theme::semibold(11.0), look.p.text_secondary);
    let mut job = egui::text::LayoutJob::default();
    for (i, (k, does)) in trim_hint().iter().enumerate() {
        if i > 0 {
            job.append("  \u{b7}  ", 0.0, what.clone());
        }
        job.append(k, 0.0, key.clone());
        job.append(does, 4.0, what.clone());
    }
    let g = uc::one_line_job(ui.painter(), job, row.width());
    ui.painter().galley(row.center() - g.size() / 2.0, g, grey);
}

fn draw_buttons(ui: &mut Ui, row: Rect, look: &Look) -> Option<Pressed> {
    let w = (row.width() - 12.0) / 3.0;
    let (gif, mp4) = if look.gif {
        (uc::BtnKind::Accent, uc::BtnKind::Neutral)
    } else {
        (uc::BtnKind::Neutral, uc::BtnKind::Accent)
    };
    let discard = uc::BtnKind::Neutral;
    let mut pressed = None;
    for (i, (id, label, kind, does)) in [
        (
            "discard",
            tr!("shell.trim.discard"),
            discard,
            Pressed::Discard,
        ),
        ("gif", tr!("shell.trim.save_gif"), gif, Pressed::SaveGif),
        ("mp4", tr!("shell.trim.save_mp4"), mp4, Pressed::SaveMp4),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::from_min_size(
            pos2(row.left() + i as f32 * (w + 6.0), row.top()),
            vec2(w, BUTTON_H),
        );
        if uc::rect_button(ui, id, r, label, kind, !look.busy, look.p, look.accent).clicked() {
            pressed = Some(does);
        }
    }
    pressed
}

impl Surface for TrimWindow {
    fn title(&self) -> String {
        "Stinkshot Trim".into()
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        let size = self.open_size();
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(size)
            .with_min_inner_size(TRIM_MIN)
            .with_position(self.place.open_pos(size))
            .with_resizable(true)
            // Shown without activation behind an open capture (winit SW_SHOWNOACTIVATE).
            .with_active(self.steal_focus)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        // Moved, not resized: `set_rect` takes the outer size, which would take the title bar
        // out of the client area.
        self.place.center(hwnd);
        if self.steal_focus {
            stinkshot_platform::window_util::force_foreground(hwnd);
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        // Closing the window never loses the recording silently: ask what to do. While an
        // export runs, the shell closes the window when it is done.
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !self.submitted && self.prompt.is_none() {
                self.ask(TrimPrompt::Close);
            }
        }
        if self.prompt.is_none() {
            self.move_focus(ctx);
            self.read_keys(ctx, shared);
        }

        let at = Places::of(ctx.content_rect());
        self.film.run(ctx, &self.source, &self.info);
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            self.run_preview(ctx, at.picture);
        }
        let look = Look {
            p: uc::pal(shared),
            accent: uc::accent(shared),
            busy: self.busy(),
            gif: prefers_gif(shared),
        };
        let mut pressed = None;
        uc::root_ui(ctx, look.p.bg, |ui, _| pressed = self.draw(ui, &at, &look));
        match pressed {
            Some(Pressed::Discard) => self.ask(TrimPrompt::Discard),
            Some(Pressed::SaveGif) => self.save(shared, true),
            Some(Pressed::SaveMp4) => self.save(shared, false),
            None => {}
        }
        if !self.playing {
            let at = preview_time(self.active, &self.keep, self.playhead);
            self.preview.show_frame(secs(at));
        }
        self.show_prompt(ctx, shared, &look)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_walks_in_playhead_out() {
        // Nothing focused: Tab starts at In.
        assert_eq!(trim_tab_target(None, 3, false, false), Some(0));
        assert_eq!(trim_tab_target(Some(0), 3, true, false), Some(1));
        assert_eq!(trim_tab_target(Some(1), 3, true, false), Some(2));
        // Past Out, egui moves on to the buttons.
        assert_eq!(trim_tab_target(Some(2), 3, true, false), None);
        assert_eq!(trim_tab_target(Some(2), 3, true, true), Some(1));
        assert_eq!(trim_tab_target(Some(1), 3, true, true), Some(0));
        assert_eq!(trim_tab_target(Some(0), 3, true, true), None);
        // A button has focus: plain egui order.
        assert_eq!(trim_tab_target(None, 3, true, false), None);
    }

    #[test]
    fn hint_names_every_key() {
        let keys: Vec<&str> = trim_hint().iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["I", "O", "X", "Arrows", "Shift+Arrows", "Space"]);
        assert_eq!(trim_hint()[4].1, "1 s");
    }

    #[test]
    fn filmstrip_fills_the_strip() {
        // 520 px strip, 56 px tall, 16:9 -> ~100 px cells -> 6 thumbnails.
        assert_eq!(filmstrip_count(520.0, 56.0, 16.0 / 9.0), 6);
        assert_eq!(filmstrip_count(10.0, 56.0, 1.0), 3);
        assert_eq!(filmstrip_count(5000.0, 10.0, 1.0), 24);
    }

    #[test]
    fn time_x_mapping_roundtrips() {
        let (left, w, dur) = (20.0, 500.0, 38.3);
        assert_eq!(secs_to_x(0.0, left, w, dur), 20.0);
        assert_eq!(secs_to_x(dur, left, w, dur), 520.0);
        let t = x_to_secs(secs_to_x(12.5, left, w, dur), left, w, dur);
        assert!((t - 12.5).abs() < 1e-3);
        assert_eq!(x_to_secs(-100.0, left, w, dur), 0.0);
        assert_eq!(x_to_secs(9999.0, left, w, dur), dur);
        assert_eq!(x_to_secs(10.0, left, 0.0, dur), 0.0);
    }

    #[test]
    fn the_playhead_stays_in_the_kept_part() {
        let info = MediaInfo {
            duration: Duration::from_secs(10),
            width: 640,
            height: 360,
            fps: 30.0,
            has_audio: false,
        };
        let mut w = TrimWindow::new("x.mp4".into(), info);
        w.move_to(Handle::Playhead, 4.0);
        w.move_to(Handle::In, 6.0);
        assert_eq!((w.keep.start, w.playhead, w.keep.end), (6.0, 6.0, 10.0));
        w.move_to(Handle::Playhead, 9.0);
        w.move_to(Handle::Out, 8.0);
        assert_eq!((w.keep.start, w.playhead, w.keep.end), (6.0, 8.0, 8.0));
        w.move_to(Handle::Playhead, 1.0);
        assert_eq!(w.playhead, 6.0);
    }

    #[test]
    fn a_part_is_cut_out_and_put_back() {
        let info = MediaInfo {
            duration: Duration::from_secs(10),
            width: 640,
            height: 360,
            fps: 30.0,
            has_audio: false,
        };
        let mut w = TrimWindow::new("x.mp4".into(), info);
        w.move_to(Handle::Playhead, 4.0);
        w.cut_out();
        assert_eq!(w.keep.parts(), [(0.0, 4.0), (5.5, 10.0)]);
        // Its end is what the arrows move now.
        assert_eq!(w.active, Handle::CutTo(0));
        w.move_to(Handle::CutTo(0), 6.0);
        assert_eq!(w.keep.total(), 8.0);
        // There is one here already.
        w.cut_out();
        assert_eq!(w.keep.cuts().count(), 1);
        w.put_back(0);
        assert_eq!(w.keep, Keep::all(10.0));
        assert_eq!(w.active, Handle::Playhead);
    }

    /// 40 s, of which 3 to 38 stay, without 10 to 12.
    fn keep() -> Keep {
        let mut k = Keep::all(40.0);
        k.move_to(Handle::In, 3.0);
        k.move_to(Handle::Out, 38.0);
        assert_eq!(k.cut(10.0), Some(0));
        k.move_to(Handle::CutTo(0), 12.0);
        k
    }

    #[test]
    fn preview_follows_the_active_handle() {
        let at = |h: Handle, playhead: f64| preview_time(h, &keep(), playhead);
        assert_eq!(at(Handle::In, 10.0), 3.0);
        assert!((at(Handle::Out, 10.0) - 37.95).abs() < 1e-9);
        assert_eq!(at(Handle::Playhead, 1.0), 3.0);
        assert_eq!(at(Handle::Playhead, 20.0), 20.0);
        // Beside a cut: the last picture before it and the first after it.
        assert!((at(Handle::CutFrom(0), 20.0) - 9.95).abs() < 1e-9);
        assert_eq!(at(Handle::CutTo(0), 20.0), 12.0);
        // Its handle was the last one moved, and it is gone.
        assert_eq!(at(Handle::CutTo(5), 20.0), 20.0);
    }

    #[test]
    fn play_starts_in_what_stays() {
        let at = |playhead: f64| play_start(playhead, &keep());
        assert_eq!(at(5.0), 5.0);
        assert_eq!(at(0.0), 3.0);
        assert_eq!(at(11.0), 12.0, "not in the cut");
        // At the end: over again.
        assert_eq!(at(38.0), 3.0);
        assert_eq!(at(37.97), 3.0);
    }

    #[test]
    fn closing_offers_save_untrimmed() {
        assert_eq!(
            prompt_choices(TrimPrompt::Close),
            &[
                PromptChoice::KeepEditing,
                PromptChoice::Discard,
                PromptChoice::SaveUntrimmed
            ]
        );
        assert!(!prompt_choices(TrimPrompt::Discard).contains(&PromptChoice::SaveUntrimmed));
        assert!(prompt_text(TrimPrompt::Close, true).1.contains("GIF"));
        assert!(prompt_text(TrimPrompt::Close, false).1.contains("MP4"));
        match trim_done(keep().ranges(), true) {
            Command::TrimDone {
                keep,
                as_gif,
                as_mp4,
            } => {
                let s = Duration::from_secs;
                assert_eq!(keep, [s(3)..s(10), s(12)..s(38)]);
                assert!(as_gif && !as_mp4);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            trim_done(Vec::new(), false),
            Command::TrimDone {
                as_gif: false,
                as_mp4: true,
                ..
            }
        ));
    }
}
