//! Playing GIFs and recordings inside History.
//!
//! - `LiveCard`: the GIF or video card under the pointer (else the selected one) plays,
//!   silent and looping, once it has been there a moment. Only one card plays at a time, so
//!   a screenful of recordings costs one decoder.
//! - `Viewer`: Play opens the file over the whole window with sound, a scrubber and the
//!   usual keys (Space, arrows, M, Esc). "Open in Default App" stays one click away.
//!
//! With Windows animations off, cards stay still; Play still plays.

use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, Key, Modifiers, Rect, Sense, Stroke, pos2, vec2};
use stinkshot_history::{ItemId, ItemKind, ItemMeta};
use stinkshot_record::{PlayFrame, PlayOptions, Player};

use crate::l10n::tr;
use crate::theme::{Icon, widgets};
use crate::toast::ui_common as uc;

/// Whether `kind` plays inside the app on this OS.
pub fn playable(kind: ItemKind) -> bool {
    match kind {
        ItemKind::Gif => true,
        ItemKind::Video => stinkshot_record::VIDEO_PLAYBACK_SUPPORTED,
        ItemKind::Image => false,
    }
}

/// How long the pointer (or the selection) rests on a card before it plays: sweeping across
/// the grid or holding an arrow key opens no decoders.
const SETTLE: Duration = Duration::from_millis(300);

/// The frame size (physical pixels) that covers a `bw` x `bh` card picture without
/// upscaling a `w` x `h` file; the card crops the overflow like it does the poster.
pub fn cover_px(w: u32, h: u32, bw: u32, bh: u32) -> (u32, u32) {
    let (bw, bh) = (bw.max(1), bh.max(1));
    if w == 0 || h == 0 {
        return (bw, bh);
    }
    let (w64, h64, bw64, bh64) = (w as u64, h as u64, bw as u64, bh as u64);
    // The side that has to grow more sets the scale; integers, so 300 stays 300.
    let (cw, ch) = if bw64 * h64 >= bh64 * w64 {
        (bw64, (h64 * bw64).div_ceil(w64))
    } else {
        ((w64 * bh64).div_ceil(h64), bh64)
    };
    if cw >= w64 || ch >= h64 {
        return (w, h);
    }
    (cw as u32, ch as u32)
}

/// Asks for a frame when a player has something new.
pub(crate) fn waker(ctx: &egui::Context) -> impl Fn() + Send + Sync + 'static {
    let ctx = ctx.clone();
    move || ctx.request_repaint()
}

/// Upload `f` into `tex` (made on first use). Video frames are opaque, so their bytes are
/// already `Color32`: the frame's buffer becomes the image as is, with no premultiply pass
/// and no copy.
pub(crate) fn upload(
    ctx: &egui::Context,
    tex: &mut Option<egui::TextureHandle>,
    name: &str,
    f: PlayFrame,
    opaque: bool,
) {
    let size = [f.width as usize, f.height as usize];
    let img = if opaque {
        match bytemuck::allocation::try_cast_vec::<u8, Color32>(f.rgba) {
            Ok(pixels) => egui::ColorImage::new(size, pixels),
            // A buffer whose capacity is not a whole number of pixels: copy it instead.
            Err((_, bytes)) => egui::ColorImage::from_rgba_premultiplied(size, &bytes),
        }
    } else {
        egui::ColorImage::from_rgba_unmultiplied(size, &f.rgba)
    };
    match tex {
        Some(t) => t.set(img, egui::TextureOptions::LINEAR),
        None => *tex = Some(ctx.load_texture(name, img, egui::TextureOptions::LINEAR)),
    }
}

// ---------------------------------------------------------------------------------------
// Live card
// ---------------------------------------------------------------------------------------

struct Live {
    id: ItemId,
    player: Player,
    tex: Option<egui::TextureHandle>,
    opaque: bool,
}

#[derive(Default)]
pub struct LiveCard {
    /// The card that should play and since when it has been the one.
    want: Option<(ItemId, Instant)>,
    cur: Option<Live>,
}

impl LiveCard {
    /// Once a frame, before the grid is drawn: `target` is the card that should play (or
    /// None), `card` the card picture's size in physical pixels.
    pub fn update(&mut self, ctx: &egui::Context, target: Option<&ItemMeta>, card: (u32, u32)) {
        let target = target.filter(|m| playable(m.kind) && crate::logo_anim::animations_on());
        let px = target.map_or(card, |m| cover_px(m.width, m.height, card.0, card.1));
        let id = target.map(|m| m.id);
        if self.want.map(|(w, _)| w) != id {
            self.want = id.map(|i| (i, Instant::now()));
        }
        if self.cur.as_ref().map(|l| l.id) != id {
            self.cur = None;
        }
        if self.cur.is_none()
            && let (Some(m), Some((_, since))) = (target, self.want)
        {
            let waited = since.elapsed();
            if waited >= SETTLE {
                let player = Player::open(
                    &m.path,
                    PlayOptions {
                        max_w: px.0,
                        max_h: px.1,
                        sound: false,
                        looping: true,
                        autoplay: true,
                        muted: true,
                    },
                    waker(ctx),
                );
                self.cur = Some(Live {
                    id: m.id,
                    player,
                    tex: None,
                    opaque: m.kind == ItemKind::Video,
                });
            } else {
                ctx.request_repaint_after(SETTLE - waited);
            }
        }
        if let Some(l) = &mut self.cur {
            l.player.set_max_size(px.0, px.1);
            if let Some(f) = l.player.poll() {
                upload(ctx, &mut l.tex, "hist_live", f, l.opaque);
            }
            if let Some(d) = l.player.wake_in() {
                ctx.request_repaint_after(d);
            }
        }
    }

    /// The live picture for card `id`, once it has one.
    pub fn texture(&self) -> Option<(ItemId, egui::TextureId, [usize; 2])> {
        let l = self.cur.as_ref()?;
        let t = l.tex.as_ref()?;
        Some((l.id, t.id(), t.size()))
    }

    /// Stop playing (folder changed, viewer opened).
    pub fn stop(&mut self) {
        self.cur = None;
        self.want = None;
    }
}

// ---------------------------------------------------------------------------------------
// Viewer
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerAction {
    None,
    Close,
    /// Hand the file to the default app (and close).
    OpenDefault,
}

pub struct Viewer {
    pub id: ItemId,
    meta: ItemMeta,
    player: Player,
    tex: Option<egui::TextureHandle>,
    /// Was playing when a scrub started.
    scrub_resume: Option<bool>,
    /// Keyboard focus goes to Play/Pause on the first frame.
    focus_pending: bool,
}

/// `m:ss`, or `h:mm:ss` from an hour.
pub fn fmt_time(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// The time shown while playing a clip `total` long. Clips under ten seconds (most GIFs) get
/// tenths, so the readout moves with the picture instead of sitting on `0:00`.
pub fn fmt_time_in(d: Duration, total: Duration) -> String {
    if total < Duration::from_secs(10) {
        let tenths = d.as_millis() / 100;
        format!("0:{:02}.{}", tenths / 10, tenths % 10)
    } else {
        fmt_time(d)
    }
}

/// How far Left and Right move: 5 s, or a tenth of a clip shorter than 50 s (so a short GIF
/// takes ten presses to cross, not one).
pub fn seek_step(total: Duration) -> Duration {
    let long = Duration::from_secs(5);
    if total.is_zero() || total >= long * 10 {
        long
    } else {
        (total / 10).max(Duration::from_millis(100))
    }
}

/// A tooltip that names the key: "Pause (Space)".
pub(crate) fn tip_key(name: &str, key: &str) -> String {
    tr!("overlay.mode.tip_key", name = name, key = key)
}

const TOP_H: f32 = 56.0;
const BOTTOM_H: f32 = 64.0;
const BG: Color32 = Color32::from_rgb(0x0c, 0x0c, 0x0e);
const DIM: Color32 = Color32::from_rgb(0xb4, 0xb4, 0xbc);

impl Viewer {
    /// Open `meta` for playing, sized for a window of `px` physical pixels.
    pub fn open(ctx: &egui::Context, meta: &ItemMeta, muted: bool, px: (u32, u32)) -> Viewer {
        let player = Player::open(
            &meta.path,
            PlayOptions {
                max_w: px.0,
                max_h: px.1,
                sound: true,
                looping: false,
                autoplay: true,
                muted,
            },
            waker(ctx),
        );
        Viewer {
            id: meta.id,
            meta: meta.clone(),
            player,
            tex: None,
            scrub_resume: None,
            focus_pending: true,
        }
    }

    pub fn muted(&self) -> bool {
        self.player.muted()
    }

    /// Draw over the whole window and handle its keys. Dark in both themes, like other
    /// media players; `accent` fills the played part of the scrubber.
    pub fn show(&mut self, ctx: &egui::Context, accent: Color32) -> ViewerAction {
        let mut action = ViewerAction::None;
        let has_sound = stinkshot_record::SOUND_PLAYBACK_SUPPORTED
            && self.player.info().is_some_and(|i| i.has_sound && !i.is_gif);
        let dur = self.player.info().map(|i| i.duration).unwrap_or_default();

        // Keys first, so a focused button does not also take Space or the arrows.
        let (space, left, right, home, end, mute, esc) = ctx.input_mut(|i| {
            let mut k = |key| i.consume_key(Modifiers::NONE, key);
            (
                k(Key::Space) | k(Key::K),
                k(Key::ArrowLeft) | k(Key::J),
                k(Key::ArrowRight) | k(Key::L),
                k(Key::Home),
                k(Key::End),
                k(Key::M),
                k(Key::Escape),
            )
        });
        if space {
            self.player.toggle();
        }
        if left || right {
            let step = seek_step(dur);
            let pos = self.player.position();
            let to = if left {
                pos.saturating_sub(step)
            } else {
                pos + step
            };
            self.player.seek(to);
        }
        if home {
            self.player.seek(Duration::ZERO);
        }
        if end && !dur.is_zero() {
            self.player
                .seek(dur.saturating_sub(Duration::from_millis(1)));
        }
        if mute && has_sound {
            let m = !self.player.muted();
            self.player.set_muted(m);
        }
        if esc {
            action = ViewerAction::Close;
        }

        if let Some(f) = self.player.poll() {
            let opaque = self.meta.kind == ItemKind::Video;
            upload(ctx, &mut self.tex, "hist_viewer", f, opaque);
        }
        if let Some(d) = self.player.wake_in() {
            ctx.request_repaint_after(d);
        }

        let screen = ctx.content_rect();
        let area = egui::Area::new(egui::Id::unique("hist_viewer_area"))
            .kind(egui::UiKind::Modal)
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .interactable(true);
        egui::Modal::new(egui::Id::unique("hist_viewer"))
            .area(area)
            .backdrop_color(BG)
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                // Not a Tab stop: Space plays from anywhere.
                let (_, bg) = ui.allocate_exact_size(screen.size(), Sense::CLICK);
                self.draw(ui, screen, bg, has_sound, dur, &mut action, accent);
            });
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        screen: Rect,
        bg: egui::Response,
        has_sound: bool,
        dur: Duration,
        action: &mut ViewerAction,
        accent: Color32,
    ) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        painter.rect_filled(screen, CornerRadius::ZERO, BG);
        // The title and details grow with the Windows Text size; the bar grows with them.
        let top_h = TOP_H + 36.0 * (crate::theme::text_scale_now() - 1.0);
        let top = Rect::from_min_size(screen.min, vec2(screen.width(), top_h));
        let bottom = Rect::from_min_max(
            pos2(screen.left(), screen.bottom() - BOTTOM_H),
            screen.right_bottom(),
        );
        let stage = Rect::from_min_max(
            pos2(screen.left() + 16.0, top.bottom()),
            pos2(screen.right() - 16.0, bottom.top() - 8.0),
        );
        let ppp = ctx.pixels_per_point();
        self.player.set_max_size(
            (stage.width() * ppp).max(1.0) as u32,
            (stage.height() * ppp).max(1.0) as u32,
        );

        // Title and the file's details.
        let title = crate::history_ui::item_title(&self.meta);
        let close_r = Rect::from_center_size(
            pos2(screen.right() - 30.0, top.center().y),
            vec2(36.0, 36.0),
        );
        let open_r = close_r.translate(vec2(-44.0, 0.0));
        let text_w = (open_r.left() - screen.left() - 32.0).max(40.0);
        let g = uc::one_line(
            &painter,
            title,
            crate::theme::semibold(14.0),
            Color32::WHITE,
            text_w,
        );
        painter.galley(
            pos2(screen.left() + 20.0, top.top() + 10.0),
            g,
            Color32::WHITE,
        );
        let kind = if self.meta.kind == ItemKind::Gif {
            "GIF"
        } else {
            "MP4"
        };
        let mut details = vec![kind.to_string()];
        if !dur.is_zero() {
            details.push(fmt_time_in(dur, dur));
        }
        // The file knows its size; History does not when a rescan found it.
        let (w, h) = self
            .player
            .info()
            .map_or((self.meta.width, self.meta.height), |i| (i.width, i.height));
        if w > 0 && h > 0 {
            details.push(format!("{w} \u{00d7} {h}"));
        }
        details.push(uc::fmt_bytes(self.meta.bytes));
        painter.text(
            pos2(
                screen.left() + 20.0,
                top.top() + 12.0 + 19.0 * crate::theme::text_scale_now(),
            ),
            Align2::LEFT_TOP,
            details.join("  \u{00b7}  "),
            uc::font(12.0),
            DIM,
        );
        let open_default = tr!("history.player.open_default");
        if round_button(
            ui,
            "hist_viewer_open",
            open_r,
            Icon::OpenWindow,
            open_default,
            open_default,
        )
        .clicked()
        {
            *action = ViewerAction::OpenDefault;
        }
        let close = tr!("history.player.close");
        let close_tip = tip_key(close, "Esc");
        if round_button(
            ui,
            "hist_viewer_close",
            close_r,
            Icon::Close,
            close,
            &close_tip,
        )
        .clicked()
        {
            *action = ViewerAction::Close;
        }

        // The picture, letterboxed; a click plays or pauses.
        let error = self.player.error().map(str::to_owned);
        match (&self.tex, &error) {
            (Some(t), _) => {
                let [w, h] = t.size();
                let (w, h) = (w as f32 / ppp, h as f32 / ppp);
                let s = (stage.width() / w).min(stage.height() / h);
                // Never blow a small recording up past 2x (it would only get blurry).
                let s = s.min(2.0);
                let r = Rect::from_center_size(stage.center(), vec2(w * s, h * s));
                painter.image(
                    t.id(),
                    r,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                if !self.player.playing() && self.scrub_resume.is_none() {
                    painter.circle_filled(r.center(), 32.0, Color32::from_black_alpha(150));
                    widgets::paint_icon(
                        &painter,
                        Rect::from_center_size(r.center() + vec2(2.0, 0.0), vec2(28.0, 28.0)),
                        Icon::Play,
                        Color32::WHITE,
                    );
                }
            }
            (None, Some(_)) => {
                painter.text(
                    stage.center() - vec2(0.0, 12.0),
                    Align2::CENTER_CENTER,
                    tr!("history.player.failed"),
                    crate::theme::semibold(15.0),
                    Color32::WHITE,
                );
                painter.text(
                    stage.center() + vec2(0.0, 14.0),
                    Align2::CENTER_CENTER,
                    tr!("history.player.failed.body"),
                    uc::font(12.0),
                    DIM,
                );
            }
            (None, None) => {
                let r = Rect::from_center_size(stage.center(), vec2(40.0, 40.0));
                if !crate::logo_anim::paint_spinner(&painter, r) {
                    ctx.request_repaint();
                }
            }
        }
        if bg.clicked() && stage.contains(bg.interact_pointer_pos().unwrap_or_default()) {
            self.player.toggle();
        }

        // Controls: play/pause, time, scrubber, length, sound.
        let cy = bottom.center().y;
        let play_r = Rect::from_center_size(pos2(screen.left() + 36.0, cy), vec2(40.0, 40.0));
        let playing = self.player.playing();
        let (icon, name) = if playing {
            (Icon::Pause, tr!("history.player.pause"))
        } else {
            (Icon::Play, tr!("history.act.play"))
        };
        let play_tip = tip_key(name, tr!("history.player.key.space"));
        let play = round_button(ui, "hist_viewer_play", play_r, icon, name, &play_tip);
        if play.clicked() {
            self.player.toggle();
        }
        // The keyboard moves into the player (screen readers follow it there).
        if self.focus_pending {
            if play.has_focus() {
                self.focus_pending = false;
            } else {
                play.request_focus();
            }
        }
        let mute_r = Rect::from_center_size(pos2(screen.right() - 36.0, cy), vec2(40.0, 40.0));
        let right_edge = if has_sound {
            let muted = self.player.muted();
            let name = if muted {
                tr!("history.player.unmute")
            } else {
                tr!("history.player.mute")
            };
            let icon = if muted {
                Icon::SpeakerOff
            } else {
                Icon::Speaker
            };
            let tip = tip_key(name, "M");
            if round_button(ui, "hist_viewer_mute", mute_r, icon, name, &tip).clicked() {
                self.player.set_muted(!muted);
            }
            mute_r.left() - 12.0
        } else {
            screen.right() - 20.0
        };
        let pos = self.player.position();
        let pos_txt = fmt_time_in(pos, dur);
        let dur_txt = fmt_time_in(dur, dur);
        let time_font = uc::font(12.0);
        let tw = painter
            .layout_no_wrap(
                // The widest the readout gets, so the track does not shift as digits change.
                match dur_txt.len() {
                    0..=4 => "00:00",
                    5 | 6 => "0:00.0",
                    _ => "0:00:00",
                }
                .to_string(),
                time_font.clone(),
                DIM,
            )
            .size()
            .x;
        painter.text(
            pos2(play_r.right() + 12.0, cy),
            Align2::LEFT_CENTER,
            pos_txt.clone(),
            time_font.clone(),
            Color32::WHITE,
        );
        painter.text(
            pos2(right_edge, cy),
            Align2::RIGHT_CENTER,
            dur_txt.clone(),
            time_font,
            DIM,
        );
        let track = Rect::from_min_max(
            pos2(play_r.right() + 12.0 + tw + 14.0, cy - 12.0),
            pos2(right_edge - tw - 14.0, cy + 12.0),
        );
        if track.width() > 20.0 {
            self.scrubber(ui, track, pos, dur, &pos_txt, &dur_txt, accent);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scrubber(
        &mut self,
        ui: &mut egui::Ui,
        track: Rect,
        pos: Duration,
        dur: Duration,
        pos_txt: &str,
        dur_txt: &str,
        accent: Color32,
    ) {
        let resp = ui.interact(
            track,
            ui.scope_id().with("hist_viewer_seek"),
            Sense::click_and_drag(),
        );
        resp.widget_info(|| {
            let mut info = egui::WidgetInfo::labeled(
                egui::accesskit::Role::Slider,
                true,
                tr!("history.player.seek"),
            );
            info.value = Some(pos.as_secs_f64());
            info.current_text_value =
                Some(tr!("history.player.time", pos = pos_txt, dur = dur_txt));
            info
        });
        crate::a11y::focus_ring(&resp);
        keep_arrows(ui, &resp);
        let frac_at = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0);
        if !dur.is_zero()
            && (resp.dragged() || resp.drag_started() || resp.clicked())
            && let Some(p) = resp.interact_pointer_pos()
        {
            if self.scrub_resume.is_none() {
                self.scrub_resume = Some(self.player.playing());
                self.player.pause();
            }
            self.player.seek(dur.mul_f32(frac_at(p.x)));
        }
        if (resp.drag_stopped() || resp.clicked() || !resp.is_pointer_button_down_on())
            && let Some(resume) = self.scrub_resume.take()
            && resume
        {
            self.player.play();
        }
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let frac = if dur.is_zero() {
            0.0
        } else {
            (pos.as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0)
        };
        let painter = ui.painter();
        let y = track.center().y;
        let h = if resp.hovered() || resp.dragged() {
            6.0
        } else {
            4.0
        };
        let bar = Rect::from_min_max(
            pos2(track.left(), y - h / 2.0),
            pos2(track.right(), y + h / 2.0),
        );
        painter.rect_filled(bar, CornerRadius::same(3), Color32::from_white_alpha(46));
        let done = Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * frac, bar.bottom()));
        painter.rect_filled(done, CornerRadius::same(3), accent);
        if resp.hovered() || resp.dragged() || resp.has_focus() {
            painter.circle_filled(pos2(done.right(), y), 7.0, Color32::WHITE);
        }
        // The time under the pointer, so a click lands where it was aimed.
        if !dur.is_zero()
            && (resp.hovered() || resp.dragged())
            && let Some(p) = ui.ctx().pointer_latest_pos()
        {
            let x = p.x.clamp(track.left(), track.right());
            let at = fmt_time_in(dur.mul_f32(frac_at(x)), dur);
            let g = painter.layout_no_wrap(at, uc::font(11.0), Color32::WHITE);
            let size = g.size() + vec2(12.0, 6.0);
            let screen = ui.ctx().content_rect();
            let cx = x.clamp(
                screen.left() + size.x / 2.0 + 4.0,
                screen.right() - size.x / 2.0 - 4.0,
            );
            let pill = Rect::from_center_size(pos2(cx, track.top() - size.y / 2.0 - 2.0), size);
            painter.rect_filled(pill, CornerRadius::same(5), Color32::from_gray(0x2c));
            painter.galley(pill.min + vec2(6.0, 3.0), g, Color32::WHITE);
        }
    }
}

/// While `resp` has the keyboard, the arrows seek instead of moving focus.
fn keep_arrows(ui: &egui::Ui, resp: &egui::Response) {
    if resp.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            )
        });
    }
}

/// A round icon button on the dark player: white glyph, soft hover fill. `name` is what a
/// screen reader says; `tip` is the tooltip (the name, with its key when it has one).
fn round_button(
    ui: &mut egui::Ui,
    id: &str,
    r: Rect,
    icon: Icon,
    name: &str,
    tip: &str,
) -> egui::Response {
    let resp = ui.interact(r, ui.scope_id().with(id), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, name));
    keep_arrows(ui, &resp);
    let hover = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.1);
    let painter = ui.painter();
    let fill = Color32::from_white_alpha((14.0 + 30.0 * hover) as u8);
    painter.circle_filled(r.center(), r.width() / 2.0, fill);
    if resp.has_focus() {
        painter.circle_stroke(
            r.center(),
            r.width() / 2.0 + 2.0,
            Stroke::new(2.0, Color32::WHITE),
        );
    }
    let side = if resp.is_pointer_button_down_on() {
        17.0
    } else {
        18.0
    };
    widgets::paint_icon(
        painter,
        Rect::from_center_size(r.center(), vec2(side, side)),
        icon,
        Color32::WHITE,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_like_a_player() {
        assert_eq!(fmt_time(Duration::ZERO), "0:00");
        assert_eq!(fmt_time(Duration::from_millis(9_999)), "0:09");
        assert_eq!(fmt_time(Duration::from_secs(63)), "1:03");
        assert_eq!(fmt_time(Duration::from_secs(3600 + 62)), "1:01:02");
    }

    #[test]
    fn short_clips_count_in_tenths() {
        let gif = Duration::from_millis(1_400);
        assert_eq!(fmt_time_in(Duration::from_millis(730), gif), "0:00.7");
        assert_eq!(fmt_time_in(gif, gif), "0:01.4");
        let long = Duration::from_secs(42);
        assert_eq!(fmt_time_in(Duration::from_millis(730), long), "0:00");
    }

    #[test]
    fn arrows_step_a_tenth_of_a_short_clip() {
        assert_eq!(seek_step(Duration::from_secs(120)), Duration::from_secs(5));
        assert_eq!(seek_step(Duration::from_secs(50)), Duration::from_secs(5));
        assert_eq!(
            seek_step(Duration::from_secs(3)),
            Duration::from_millis(300)
        );
        assert_eq!(
            seek_step(Duration::from_millis(400)),
            Duration::from_millis(100)
        );
        assert_eq!(seek_step(Duration::ZERO), Duration::from_secs(5));
    }

    #[test]
    fn previews_cover_the_card_without_upscaling() {
        // Wide video in a wide card: as wide as the card, taller than it (cropped).
        assert_eq!(cover_px(1920, 1080, 300, 150), (300, 169));
        // Tall GIF: as wide as the card, so the crop stays sharp.
        assert_eq!(cover_px(500, 800, 300, 150), (300, 480));
        // Small GIF: its own size, never blown up.
        assert_eq!(cover_px(120, 80, 300, 150), (120, 80));
        assert_eq!(cover_px(0, 0, 300, 150), (300, 150));
    }

    #[test]
    fn what_plays_in_the_app() {
        assert!(playable(ItemKind::Gif));
        assert!(!playable(ItemKind::Image));
        assert_eq!(
            playable(ItemKind::Video),
            stinkshot_record::VIDEO_PLAYBACK_SUPPORTED
        );
    }
}
