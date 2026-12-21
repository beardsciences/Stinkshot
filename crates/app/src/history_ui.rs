//! History window (docs/design/History.dc.html): sidebar filters (All, Starred,
//! Recordings, by source app with counts, retention summary), search box (FTS over OCR
//! text/title/app, debounced 150 ms), date filter, virtualized thumbnail grid (thumbnails
//! loaded lazily on a worker via `History::thumbnail`), per-item actions: Edit, Pin, Copy
//! image, Copy text, Open, Show in folder, Star, Delete (with confirm). Enter = Edit.
//!
//! Thumbnails: only rows near the viewport are drawn and requested. A single worker thread
//! serves requests newest-first (so a fast scroll does not wait behind stale rows), decodes
//! the cached thumbnail PNG and hands back a `ColorImage`; the UI thread uploads at most a few
//! per frame into an LRU texture cache keyed by (id, file size) so re-edited items refresh.

use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike};
use egui::{
    Align2, Color32, CornerRadius, Key, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind,
    UiBuilder, pos2, vec2,
};
use stinkshot_core::Rgba;
use stinkshot_history::{History, ItemId, ItemKind, ItemMeta, Query, Stats};
use stinkshot_platform::Hwnd;

use crate::history_player::{LiveCard, Viewer, ViewerAction, playable};
use crate::l10n::tr;
use crate::state::{Command, Shared, Surface, SurfaceStatus};
use crate::theme::{self, Icon, widgets};
use crate::toast::ui_common::{self as uc, Debounce, Lru};

const SIDEBAR_W: f32 = 240.0;
/// Sidebar rows (the filters and the Source App list share one pitch).
const SIDEBAR_ROW_H: f32 = 34.0;
const SIDEBAR_ROW_GAP: f32 = 2.0;
const THUMB_H: f32 = 150.0;
const CARD_INFO_H: f32 = 54.0;

/// Card height: the caption band grows with the Windows Text size setting.
fn card_h() -> f32 {
    THUMB_H + CARD_INFO_H * theme::text_scale_now()
}
const GAP: f32 = 16.0;
const MIN_CARD_W: f32 = 250.0;
const PAGE: usize = 400;
const TEX_CACHE: usize = 300;
const THUMB_MAX: u32 = 512;
const UPLOADS_PER_FRAME: usize = 6;
const MAX_QUEUED: usize = 48;
const STAR_COLOR: Color32 = Color32::from_rgb(0xff, 0xd1, 0x66);

// ---------------------------------------------------------------------------------------
// Pure logic
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Starred,
    Recordings,
    App(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFilter {
    Any,
    Today,
    Week,
    Month,
    Year,
}

impl DateFilter {
    pub const ALL: [DateFilter; 5] = [
        DateFilter::Any,
        DateFilter::Today,
        DateFilter::Week,
        DateFilter::Month,
        DateFilter::Year,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DateFilter::Any => tr!("history.date.any"),
            DateFilter::Today => tr!("history.date.today"),
            DateFilter::Week => tr!("history.date.week"),
            DateFilter::Month => tr!("history.date.month"),
            DateFilter::Year => tr!("history.date.year"),
        }
    }

    pub fn since(self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        match self {
            DateFilter::Any => None,
            DateFilter::Today => {
                let midnight = now.date_naive().and_hms_opt(0, 0, 0)?;
                Local.from_local_datetime(&midnight).earliest()
            }
            DateFilter::Week => Some(now - chrono::Duration::days(7)),
            DateFilter::Month => Some(now - chrono::Duration::days(30)),
            DateFilter::Year => Some(now - chrono::Duration::days(365)),
        }
    }
}

/// Columns and card width for a grid of at least `min_card` wide cards separated by `gap`.
pub fn grid_layout(avail_w: f32, min_card: f32, gap: f32) -> (usize, f32) {
    let cols = (((avail_w + gap) / (min_card + gap)).floor() as usize).max(1);
    let card_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).max(1.0);
    (cols, card_w)
}

/// Rows to draw for a scroll window, with `overscan` extra rows each side.
pub fn visible_rows(
    scroll_top: f32,
    view_h: f32,
    pitch: f32,
    nrows: usize,
    overscan: usize,
) -> Range<usize> {
    if nrows == 0 || pitch <= 0.0 {
        return 0..0;
    }
    let first = ((scroll_top / pitch).floor().max(0.0) as usize).saturating_sub(overscan);
    let last = (((scroll_top + view_h) / pitch).ceil().max(0.0) as usize + overscan).min(nrows);
    first.min(nrows)..last
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Up or down by this many rows (a screenful).
    PageUp(usize),
    PageDown(usize),
}

/// Keyboard selection movement in a `cols`-wide grid of `len` items.
pub fn move_selection(cur: Option<usize>, nav: Nav, cols: usize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(c) = cur.filter(|c| *c < len) else {
        return Some(0);
    };
    let cols = cols.max(1);
    Some(match nav {
        Nav::Left => c.saturating_sub(1),
        Nav::Right => (c + 1).min(len - 1),
        Nav::Up => {
            if c >= cols {
                c - cols
            } else {
                c
            }
        }
        Nav::Down => {
            if c + cols < len {
                c + cols
            } else if c / cols < (len - 1) / cols {
                len - 1
            } else {
                c
            }
        }
        Nav::Home => 0,
        Nav::End => len - 1,
        Nav::PageUp(rows) => c - cols * rows.max(1).min(c / cols),
        Nav::PageDown(rows) => {
            let last_row = (len - 1) / cols;
            let row = (c / cols + rows.max(1)).min(last_row);
            (row * cols + c % cols).min(len - 1)
        }
    })
}

/// "firefox.exe" -> "Firefox"; "" -> "Unknown".
pub fn pretty_app(app: &str) -> String {
    let t = app.trim();
    let t = t
        .strip_suffix(".exe")
        .or_else(|| t.strip_suffix(".EXE"))
        .unwrap_or(t);
    let mut chars = t.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => tr!("history.app.unknown").into(),
    }
}

/// Card title: "Firefox - Billing portal", falling back to the file name.
pub fn item_title(m: &ItemMeta) -> String {
    let app = m.app.trim();
    let title = m.window_title.trim();
    match (app.is_empty(), title.is_empty()) {
        (false, false) => format!("{} - {}", pretty_app(app), title),
        (true, false) => title.to_string(),
        (false, true) => pretty_app(app),
        (true, true) => m
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| tr!("history.item.fallback").into()),
    }
}

/// Empty-library body. Never "Press Not Set" when the region hotkey is cleared.
fn empty_hint(region_hotkey_display: &str) -> String {
    let unset = crate::settings_ui::ui_hotkey::display("");
    if region_hotkey_display.is_empty() || region_hotkey_display == unset {
        tr!("history.empty.hint_tray").to_string()
    } else {
        tr!("history.empty.hint_key", key = region_hotkey_display)
    }
}

/// "Today 9:14 PM", "Yesterday 16:02", "Nov 3" ("3 nov" in Spanish), "Nov 3 2025". The clock
/// follows the Windows time format.
pub fn friendly_date(created: DateTime<Local>, now: DateTime<Local>) -> String {
    friendly_date_with(created, now, crate::l10n::hour12())
}

fn friendly_date_with(created: DateTime<Local>, now: DateTime<Local>, hour12: bool) -> String {
    let days = now
        .date_naive()
        .signed_duration_since(created.date_naive())
        .num_days();
    let time = uc::fmt_time(created.hour(), created.minute(), hour12);
    match days {
        0 => tr!("history.date.today_at", time = time),
        1 => tr!("history.date.yesterday_at", time = time),
        _ if created.year() == now.year() => {
            uc::fmt_day_month(created.day(), created.month(), None)
        }
        _ => uc::fmt_day_month(created.day(), created.month(), Some(created.year())),
    }
}

/// "Today 9:14 · 1280 × 720", with the capture mode when it is not a plain region grab.
pub fn item_meta_line(m: &ItemMeta, now: DateTime<Local>) -> String {
    let mut parts = vec![friendly_date(m.created, now)];
    if !m.mode.is_empty() && m.mode != "region" && m.mode != stinkshot_history::EXTERNAL_MODE {
        parts.push(mode_label(&m.mode));
    }
    if m.width > 0 && m.height > 0 {
        parts.push(uc::fmt_dims(m.width, m.height));
    }
    parts.join(" \u{b7} ")
}

/// Display name of a stored capture mode; unknown modes show as stored.
fn mode_label(mode: &str) -> String {
    match mode {
        "window" => tr!("history.mode.window").into(),
        "fullscreen" => tr!("history.mode.fullscreen").into(),
        "scrolling" => tr!("history.mode.scrolling").into(),
        "recording" => tr!("history.mode.recording").into(),
        "text" => tr!("history.mode.text").into(),
        _ => mode.to_string(),
    }
}

fn fmt_gb(gb: f32) -> String {
    if (gb - gb.round()).abs() < 0.05 {
        format!("{} GB", gb.round() as i64)
    } else {
        format!("{} GB", uc::fmt_one_decimal(gb as f64, crate::l10n::lang()))
    }
}

/// Sidebar footer text.
pub fn retention_summary(keep_days: u32, max_gb: f32, used_bytes: u64) -> String {
    let used = uc::fmt_bytes(used_bytes);
    let days = |d: u32| {
        if d == 1 {
            tr!("history.retention.day").to_string()
        } else {
            tr!("history.retention.days", n = d)
        }
    };
    match (keep_days > 0, max_gb > 0.0) {
        (true, true) => tr!(
            "history.retention.days_and_size",
            days = days(keep_days),
            size = fmt_gb(max_gb),
            used = used
        ),
        (true, false) => tr!(
            "history.retention.days_only",
            days = days(keep_days),
            used = used
        ),
        (false, true) => tr!(
            "history.retention.size_only",
            size = fmt_gb(max_gb),
            used = used
        ),
        (false, false) => tr!("history.retention.everything", used = used),
    }
}

/// A search hit in a capture's recognized text: a short excerpt with the matched words.
#[derive(Debug, PartialEq)]
pub struct Snippet {
    pub text: String,
    /// Byte ranges of `text` to emphasize.
    pub marks: Vec<Range<usize>>,
}

/// Why a capture matched `query`: the first place its OCR text has a query word, with a few
/// words before it and the rest of the line after, whitespace collapsed. Words match like
/// the search does (whole words, the last one as a prefix, any case). None when the text has
/// no query word (the capture matched on its title or app instead).
pub fn ocr_snippet(ocr: &str, query: &str) -> Option<Snippet> {
    const BEFORE: usize = 3;
    const MAX_CHARS: usize = 140;
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let last = terms.len().checked_sub(1)?;
    let mut words: Vec<Range<usize>> = Vec::new();
    let mut start = None;
    for (i, c) in ocr.char_indices() {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                words.push(s..i);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        words.push(s..ocr.len());
    }
    let hit = |w: &str| {
        let w = w.to_lowercase();
        terms
            .iter()
            .enumerate()
            .any(|(i, t)| w == *t || (i == last && w.starts_with(t.as_str())))
    };
    let first = words.iter().position(|r| hit(&ocr[r.clone()]))?;
    let from = first.saturating_sub(BEFORE);
    let mut text = String::new();
    if from > 0 {
        text.push('\u{2026}');
    }
    let mut marks = Vec::new();
    let mut prev_end = None;
    for r in words.iter().skip(from) {
        if text.chars().count() >= MAX_CHARS {
            text.push('\u{2026}');
            break;
        }
        if let Some(pe) = prev_end {
            // What sits between two words, with any run of whitespace as one space.
            let mut space = false;
            for c in ocr[pe..r.start].chars() {
                if c.is_whitespace() {
                    space = true;
                } else {
                    if space {
                        text.push(' ');
                        space = false;
                    }
                    text.push(c);
                }
            }
            if space {
                text.push(' ');
            }
        }
        let at = text.len();
        text.push_str(&ocr[r.clone()]);
        if hit(&ocr[r.clone()]) {
            marks.push(at..text.len());
        }
        prev_end = Some(r.end);
    }
    Some(Snippet { text, marks })
}

/// Results line above the grid.
pub fn results_line(count: usize, more: bool, search: &str) -> String {
    let n = if more {
        format!("{}+", uc::fmt_thousands(count as u64))
    } else {
        uc::fmt_thousands(count as u64)
    };
    let one = count == 1 && !more;
    let q = search.trim();
    match (q.is_empty(), one) {
        (true, true) => tr!("history.results.one").to_string(),
        (true, false) => tr!("history.results.many", n = n),
        (false, true) => tr!("history.results.match_one", q = q),
        (false, false) => tr!("history.results.match_many", n = n, q = q),
    }
}

/// Things you can do with an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Edit,
    Pin,
    AddToCanvas,
    CopyImage,
    CopyText,
    Open,
    Reveal,
    ToggleStar,
    Delete,
}

impl Act {
    pub const MENU: [Act; 9] = [
        Act::Edit,
        Act::Pin,
        Act::AddToCanvas,
        Act::CopyImage,
        Act::CopyText,
        Act::Open,
        Act::Reveal,
        Act::ToggleStar,
        Act::Delete,
    ];

    pub fn label(self, m: &ItemMeta) -> &'static str {
        match self {
            Act::Edit => tr!("history.act.edit"),
            Act::Pin => tr!("history.act.pin"),
            Act::AddToCanvas => tr!("history.act.add_to_canvas"),
            Act::CopyImage => tr!("history.act.copy_image"),
            Act::CopyText => tr!("history.act.copy_text"),
            Act::Open if m.kind == ItemKind::Image => tr!("history.act.open"),
            Act::Open => tr!("history.act.play"),
            Act::Reveal => tr!("history.act.reveal"),
            Act::ToggleStar => {
                if m.starred {
                    tr!("history.act.unstar")
                } else {
                    tr!("history.act.star")
                }
            }
            Act::Delete => tr!("history.act.delete"),
        }
    }

    /// Whether the action applies to this item.
    pub fn enabled(self, m: &ItemMeta, ocr_available: bool) -> bool {
        let image = m.kind == ItemKind::Image;
        match self {
            Act::Edit | Act::Pin | Act::AddToCanvas | Act::CopyImage => image,
            Act::CopyText => {
                // Not indexed yet (or indexing is off): Copy Text recognizes it on demand.
                image && ocr_available && m.ocr_text.as_deref().is_none_or(|t| !t.trim().is_empty())
            }
            Act::Open | Act::Reveal | Act::ToggleStar | Act::Delete => true,
        }
    }

    pub fn disabled_reason(self, m: &ItemMeta, ocr_available: bool) -> Option<&'static str> {
        if self.enabled(m, ocr_available) {
            return None;
        }
        Some(match self {
            Act::CopyText if !ocr_available => tr!("history.act.no_ocr"),
            Act::CopyText if m.kind == ItemKind::Image => tr!("history.act.no_text"),
            _ => tr!("history.act.images_only"),
        })
    }

    /// The shell command for an action (Delete is confirmed first, so it has none here).
    pub fn command(self, m: &ItemMeta) -> Option<Command> {
        Some(match self {
            Act::Edit => Command::EditItem(m.id),
            Act::Pin => Command::PinItem(m.id),
            Act::AddToCanvas => Command::AddToCanvas(m.id),
            Act::CopyImage => Command::CopyItemImage(m.id),
            Act::CopyText => Command::CopyItemText(m.id),
            Act::Open => Command::OpenItem(m.id),
            Act::Reveal => Command::RevealItem(m.id),
            Act::ToggleStar => Command::StarItem(m.id, !m.starred),
            Act::Delete => return None,
        })
    }
}

/// Default action for Enter / double click.
pub fn primary_act(m: &ItemMeta) -> Act {
    if m.kind == ItemKind::Image {
        Act::Edit
    } else {
        Act::Open
    }
}

// ---------------------------------------------------------------------------------------
// Thumbnail worker
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ThumbKey {
    id: ItemId,
    bytes: u64,
}

struct ThumbResult {
    key: ThumbKey,
    image: Option<egui::ColorImage>,
}

struct Queue {
    reqs: Vec<ThumbKey>,
    closed: bool,
}

struct ThumbWorker {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    results: Receiver<ThumbResult>,
}

impl ThumbWorker {
    fn start(history: Arc<History>, ctx: egui::Context) -> Option<ThumbWorker> {
        let queue = Arc::new((
            Mutex::new(Queue {
                reqs: Vec::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let (tx, rx): (Sender<ThumbResult>, Receiver<ThumbResult>) = channel();
        let q = Arc::clone(&queue);
        let ok = uc::spawn_worker("history-thumbs", move || {
            loop {
                let key = {
                    let (lock, cv) = &*q;
                    let Ok(mut g) = lock.lock() else { return };
                    loop {
                        if g.closed {
                            return;
                        }
                        // Newest request first.
                        if let Some(k) = g.reqs.pop() {
                            break k;
                        }
                        g = match cv.wait(g) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                };
                let image = load_thumb(&history, key.id);
                if tx.send(ThumbResult { key, image }).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        ok.then_some(ThumbWorker { queue, results: rx })
    }

    /// Queue keys so that `keys[0]` is served first.
    fn enqueue(&self, keys: &[ThumbKey]) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut g) = lock.lock() {
            for k in keys.iter().rev() {
                g.reqs.push(*k);
            }
            cv.notify_one();
        }
    }
}

impl Drop for ThumbWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut g) = lock.lock() {
            g.closed = true;
        }
        cv.notify_all();
    }
}

fn load_thumb(history: &History, id: ItemId) -> Option<egui::ColorImage> {
    let path = match history.thumbnail(id, THUMB_MAX) {
        Ok(Some(p)) => p,
        Ok(None) => return None,
        Err(e) => {
            log::debug!("thumbnail for {id} failed: {e:#}");
            return None;
        }
    };
    let img: Rgba = match Rgba::load(&path) {
        Ok(i) => i,
        Err(e) => {
            log::debug!("thumbnail decode {} failed: {e:#}", path.display());
            return None;
        }
    };
    if img.width == 0 || img.height == 0 {
        return None;
    }
    let img = if img.width > THUMB_MAX * 2 || img.height > THUMB_MAX * 2 {
        img.thumbnail(THUMB_MAX, THUMB_MAX)
    } else {
        img
    };
    Some(uc::rgba_to_color_image(&img))
}

// ---------------------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------------------

/// What the keyboard asked for this frame (`HistoryWindow::read_keys`).
struct GridKeys {
    /// Esc with nothing left to clear: close the window.
    close: bool,
    /// Enter, Delete or Copy on the selected capture.
    act: Option<(Act, ItemId)>,
    /// Copy with several captures marked.
    copy_marked: bool,
    /// Ctrl+, (open Settings).
    settings: bool,
}

/// Client size History opens at, in points.
const HISTORY_SIZE: egui::Vec2 = vec2(1280.0, 820.0);
/// Smallest client size, in points: fits a 1080p screen at 175% with the title bar.
pub(crate) const HISTORY_MIN: egui::Vec2 = vec2(900.0, 520.0);

pub struct HistoryWindow {
    filter: Filter,
    search: String,
    applied_search: String,
    debounce: Debounce<String>,
    date: DateFilter,
    items: Vec<ItemMeta>,
    limit: usize,
    more: bool,
    stats: Stats,
    apps: Vec<(String, u64)>,
    dirty: bool,
    requery_at: Option<Instant>,
    selected: Option<ItemId>,
    /// Multi-selection (Ctrl+Click, Shift+Click, Ctrl+A). Empty while one card or none is
    /// selected; otherwise two or more ids, and the action bar acts on all of them.
    marked: BTreeSet<ItemId>,
    #[cfg(test)]
    soak_pick: Option<bool>,
    confirm_delete: Option<ItemId>,
    /// The delete prompt is open for every marked capture.
    confirm_delete_many: bool,
    textures: Lru<ThumbKey, egui::TextureHandle>,
    requested: HashSet<ThumbKey>,
    failed: HashSet<ThumbKey>,
    worker: Option<ThumbWorker>,
    /// The history `worker` reads from; a different one in `Shared` means the folder was
    /// changed in Settings and everything keyed by item id is stale.
    worker_history: Option<Arc<History>>,
    scroll_to: Option<ItemId>,
    /// The filter, date range or search changed: show the new results from the top.
    scroll_top: bool,
    /// A grid card had keyboard focus last frame (grid shortcuts are its own then).
    grid_focus: bool,
    /// The arrows moved the selection while a card had focus: the focus ring follows it.
    focus_follow: bool,
    /// The delete prompt opened while a card had keyboard focus.
    dialog_from_grid: bool,
    /// What held keyboard focus before the delete prompt opened, to give it back.
    focus_before_dialog: Option<egui::Id>,
    dialog_was_open: bool,
    /// The card that had keyboard focus last frame.
    focused_card: Option<ItemId>,
    /// A text field had focus when the last frame ended. egui drops focus on Esc before
    /// the frame runs, so the Esc handling asks this instead.
    typing_prev: bool,
    /// The delete dialog opened this frame: the Enter that opened it must not confirm it.
    confirm_fresh: bool,
    focus_search: bool,
    was_focused: bool,
    cols: usize,
    /// Whole rows that fit in the grid: what Page Up and Page Down move by.
    page_rows: usize,
    hwnd: Option<Hwnd>,
    load_error: Option<String>,
    pub(crate) place: uc::Placement,
    /// The GIF or recording card that plays in place: under the pointer, else selected.
    live: LiveCard,
    /// The card under the pointer last frame, and a card picture's size in physical pixels.
    hover_card: Option<ItemId>,
    card_px: (u32, u32),
    /// Play: the GIF or recording open in the player over the grid.
    viewer: Option<Viewer>,
    /// The player was muted when it last closed (kept while History is open).
    viewer_muted: bool,
    /// Play asked for (a card, or a recording's notification), opened this frame.
    pending_play: Option<ItemId>,
}

/// Inline text when the history index can not be read (details go to the log).
fn history_load_error(e: &anyhow::Error) -> String {
    let why = crate::errors::report("history query", e, tr!("history.error.load_fix"));
    tr!("history.error.load", why = why)
}

impl HistoryWindow {
    pub fn new(shared: &Shared) -> Self {
        let mut w = Self {
            filter: Filter::All,
            search: String::new(),
            applied_search: String::new(),
            debounce: Debounce::new(Duration::from_millis(150)),
            date: DateFilter::Any,
            items: Vec::new(),
            limit: PAGE,
            more: false,
            stats: Stats::default(),
            apps: Vec::new(),
            dirty: false,
            requery_at: None,
            selected: None,
            marked: BTreeSet::new(),
            #[cfg(test)]
            soak_pick: None,
            confirm_delete: None,
            confirm_delete_many: false,
            textures: Lru::new(TEX_CACHE),
            requested: HashSet::new(),
            failed: HashSet::new(),
            worker: None,
            worker_history: None,
            scroll_to: None,
            scroll_top: false,
            grid_focus: false,
            focus_follow: false,
            dialog_from_grid: false,
            focus_before_dialog: None,
            dialog_was_open: false,
            focused_card: None,
            typing_prev: false,
            confirm_fresh: false,
            focus_search: false,
            was_focused: true,
            cols: 3,
            page_rows: 1,
            hwnd: None,
            load_error: None,
            place: uc::Placement::under_cursor(),
            live: LiveCard::default(),
            hover_card: None,
            card_px: (1, 1),
            viewer: None,
            viewer_muted: false,
            pending_play: None,
        };
        w.refresh(shared);
        w
    }

    /// Soak test and offscreen renders: search for `text` as if it had been typed and the
    /// debounce had passed.
    #[cfg(any(feature = "soak", test))]
    pub fn soak_search(&mut self, text: &str) {
        self.search = text.to_string();
        self.applied_search = text.to_string();
        self.limit = PAGE;
        self.dirty = true;
    }

    /// Offscreen renders: select the first capture (`all` false) or every capture once the
    /// list has loaded.
    #[cfg(test)]
    pub fn soak_pick(&mut self, all: bool) {
        self.soak_pick = Some(all);
        self.dirty = true;
    }

    /// Play a GIF or recording (a recording's notification asks for this).
    pub fn play(&mut self, id: ItemId) {
        self.pending_play = Some(id);
    }

    /// Open the player asked for, if there is one: GIFs and recordings play here, anything
    /// else (or video where this OS has no decoder) goes to the default app.
    fn open_pending(&mut self, ctx: &egui::Context, shared: &mut Shared) {
        let Some(id) = self.pending_play.take() else {
            return;
        };
        let meta = match self.items.iter().find(|m| m.id == id) {
            Some(m) => Some(m.clone()),
            None => shared.history.get(id).ok().flatten(),
        };
        let Some(m) = meta else { return };
        if !playable(m.kind) {
            shared.outbox.push(Command::OpenItem(id));
            return;
        }
        if self.items.iter().any(|x| x.id == id) {
            self.marked.clear();
            self.selected = Some(id);
            self.scroll_to = Some(id);
        }
        self.live.stop();
        // A recording's notification can ask while the delete prompt is open: one dialog.
        self.confirm_delete = None;
        self.confirm_delete_many = false;
        let px = ctx.content_rect().size() * ctx.pixels_per_point();
        self.viewer = Some(Viewer::open(
            ctx,
            &m,
            self.viewer_muted,
            (px.x as u32, px.y as u32),
        ));
    }

    /// Shell calls this after history changes (new capture, OCR finished) to refresh.
    pub fn invalidate(&mut self) {
        self.dirty = true;
        self.failed.clear();
    }

    fn query_for(&self, now: DateTime<Local>) -> Query {
        let text = self.applied_search.trim();
        Query {
            text: if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            },
            app: if let Filter::App(a) = &self.filter {
                Some(a.clone())
            } else {
                None
            },
            kind: None,
            starred_only: self.filter == Filter::Starred,
            since: self.date.since(now),
            limit: self.limit,
            offset: 0,
        }
    }

    fn refresh(&mut self, shared: &Shared) {
        self.dirty = false;
        self.requery_at = None;
        let now = Local::now();
        let base = self.query_for(now);
        let result = if self.filter == Filter::Recordings {
            let mut all = Vec::new();
            for kind in [ItemKind::Video, ItemKind::Gif] {
                match shared.history.query(&Query {
                    kind: Some(kind),
                    ..base.clone()
                }) {
                    Ok(v) => all.extend(v),
                    Err(e) => {
                        self.load_error = Some(history_load_error(&e));
                        return;
                    }
                }
            }
            all.sort_by_key(|m| std::cmp::Reverse(m.created));
            all.truncate(self.limit);
            Ok(all)
        } else {
            shared.history.query(&base)
        };
        match result {
            Ok(v) => {
                self.more = self.limit > 0 && v.len() >= self.limit;
                self.items = v;
                self.load_error = None;
            }
            Err(e) => {
                self.load_error = Some(history_load_error(&e));
            }
        }
        if let Ok(s) = shared.history.stats() {
            self.stats = s;
        }
        if let Ok(a) = shared.history.apps() {
            self.apps = a;
        }
        if let Some(sel) = self.selected
            && !self.items.iter().any(|m| m.id == sel)
        {
            self.selected = None;
        }
        self.marked
            .retain(|id| self.items.iter().any(|m| m.id == *id));
        self.settle_marked();
        #[cfg(test)]
        if !self.items.is_empty()
            && let Some(all) = self.soak_pick.take()
        {
            self.selected = Some(self.items[0].id);
            if all {
                self.mark_all();
            }
        }
    }

    /// A multi-selection of fewer than two is a plain selection.
    fn settle_marked(&mut self) {
        if self.marked.len() < 2 {
            if let Some(id) = self.marked.pop_first() {
                self.selected = Some(id);
            }
            self.confirm_delete_many = false;
        }
    }

    /// A click on a card: plain selects it, Ctrl toggles it in the multi-selection, Shift
    /// selects everything from the current card to it.
    fn click_card(&mut self, id: ItemId, mods: egui::Modifiers) {
        if mods.shift
            && let Some(a) = self.selected_index()
            && let Some(b) = self.items.iter().position(|m| m.id == id)
        {
            let (lo, hi) = (a.min(b), a.max(b));
            self.marked = self.items[lo..=hi].iter().map(|m| m.id).collect();
        } else if mods.command {
            if self.marked.is_empty()
                && let Some(cur) = self.selected
            {
                self.marked.insert(cur);
            }
            if !self.marked.remove(&id) {
                self.marked.insert(id);
                self.selected = Some(id);
            } else if self.selected == Some(id) {
                self.selected = self.marked.first().copied();
            }
        } else {
            self.marked.clear();
            self.selected = Some(id);
        }
        self.settle_marked();
    }

    fn mark_all(&mut self) {
        self.marked = self.items.iter().map(|m| m.id).collect();
        if self.selected.is_none() {
            self.selected = self.marked.first().copied();
        }
        self.settle_marked();
    }

    /// Stars every marked capture, or removes the stars when all of them have one.
    fn star_marked(&mut self, shared: &mut Shared) {
        let all = self
            .items
            .iter()
            .filter(|m| self.marked.contains(&m.id))
            .all(|m| m.starred);
        for m in &mut self.items {
            if self.marked.contains(&m.id) && m.starred == all {
                m.starred = !all;
                self.stats.starred = if all {
                    self.stats.starred.saturating_sub(1)
                } else {
                    self.stats.starred + 1
                };
                shared.outbox.push(Command::StarItem(m.id, !all));
            }
        }
        self.requery_at = Some(Instant::now() + Duration::from_millis(700));
    }

    /// Copy the marked captures' files, in the order the grid shows them.
    fn copy_marked(&self, shared: &mut Shared) {
        let ids: Vec<ItemId> = self
            .items
            .iter()
            .map(|m| m.id)
            .filter(|id| self.marked.contains(id))
            .collect();
        if !ids.is_empty() {
            shared.outbox.push(Command::CopyItemFiles(ids));
        }
    }

    /// A drag that started on a card: the whole multi-selection when the card is part of
    /// it, else that card alone (which becomes the selection, as in Explorer).
    fn drag_card(&mut self, shared: &mut Shared, id: ItemId) {
        let ids: Vec<ItemId> = if self.marked.contains(&id) {
            self.items
                .iter()
                .map(|m| m.id)
                .filter(|i| self.marked.contains(i))
                .collect()
        } else {
            self.marked.clear();
            self.selected = Some(id);
            vec![id]
        };
        // No window handle only in tests; the drag then skips the button release it
        // would post to the window.
        let hwnd = self.hwnd.unwrap_or(0);
        shared.outbox.push(Command::DragItems { hwnd, ids });
    }

    fn delete_marked_now(&mut self, shared: &mut Shared) {
        for id in std::mem::take(&mut self.marked) {
            self.confirm_delete_now(shared, id);
        }
    }

    /// Before drawing: follow a changed history folder, take finished thumbnails, and re-run
    /// the query when something asked for it (an outside change, regained focus, a settled
    /// search, a local edit). Returns whether the window has focus.
    fn sync(&mut self, ctx: &egui::Context, shared: &mut Shared, now_i: Instant) -> bool {
        if self
            .worker_history
            .as_ref()
            .is_some_and(|h| !Arc::ptr_eq(h, &shared.history))
        {
            // Item ids, thumbnails and textures all belong to the old index.
            self.worker = None;
            self.worker_history = None;
            self.textures = Lru::new(TEX_CACHE);
            self.requested.clear();
            self.failed.clear();
            // An open delete prompt or a selection would point at whatever has the same id in
            // the new folder.
            self.confirm_delete = None;
            self.confirm_delete_many = false;
            self.marked.clear();
            self.selected = None;
            self.viewer = None;
            self.pending_play = None;
            self.hover_card = None;
            self.live.stop();
            self.dirty = true;
        }
        if self.worker.is_none() {
            self.worker = ThumbWorker::start(Arc::clone(&shared.history), ctx.clone());
            self.worker_history = Some(Arc::clone(&shared.history));
        }
        self.pump_thumbs(ctx);

        // Refresh triggers: external invalidation, regained focus, debounced search, deferred
        // re-sync after local edits, paging.
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if focused && !self.was_focused {
            self.dirty = true;
        }
        self.was_focused = focused;
        if let Some(text) = self.debounce.poll(now_i)
            && text != self.applied_search
        {
            self.applied_search = text;
            self.limit = PAGE;
            self.dirty = true;
            self.scroll_top = true;
        }
        if let Some(rem) = self.debounce.remaining(now_i) {
            ctx.request_repaint_after(rem);
        }
        if let Some(at) = self.requery_at {
            if now_i >= at {
                self.dirty = true;
            } else {
                ctx.request_repaint_after(at - now_i);
            }
        }
        if self.dirty {
            self.refresh(shared);
        }
        self.open_pending(ctx, shared);
        focused
    }

    /// This frame's keyboard: search focus, grid navigation, Enter / Delete / Copy on the
    /// selection, Esc stepping back. Not while typing in the search box or a dialog.
    fn read_keys(&mut self, ctx: &egui::Context, now_i: Instant) -> GridKeys {
        let typing = ctx.text_edit_focused();
        // Grid shortcuts only while the grid has the keyboard: a focused button or dropdown
        // keeps its own Enter and arrows instead of also acting on the selected capture.
        // An open dropdown or context menu keeps Esc, Enter and the arrows (egui popups do not
        // consume them), so they neither close the window nor act on the grid behind it.
        let popup_open = egui::Popup::is_any_open(ctx);
        let grid_keys =
            !typing && !popup_open && (self.grid_focus || ctx.memory(|m| m.focused().is_none()));
        let mut close_by_esc = false;
        let mut want_act: Option<(Act, ItemId)> = None;
        let mut want_copy_marked = false;
        // Ctrl+, opens Settings (the Windows convention), also while typing in the search box.
        let want_settings = !self.dialog_open()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Comma));
        if !self.dialog_open() {
            let (cmd_f, esc) = ctx.input(|i| {
                (
                    i.modifiers.command && i.key_pressed(Key::F),
                    i.key_pressed(Key::Escape) && !popup_open,
                )
            });
            if cmd_f {
                self.focus_search = true;
            }
            if grid_keys {
                let nav = ctx.input(|i| {
                    [
                        (Key::ArrowLeft, Nav::Left),
                        (Key::ArrowRight, Nav::Right),
                        (Key::ArrowUp, Nav::Up),
                        (Key::ArrowDown, Nav::Down),
                        (Key::Home, Nav::Home),
                        (Key::End, Nav::End),
                        (Key::PageUp, Nav::PageUp(self.page_rows)),
                        (Key::PageDown, Nav::PageDown(self.page_rows)),
                    ]
                    .into_iter()
                    .find(|(k, _)| i.key_pressed(*k))
                    .map(|(_, n)| n)
                });
                if let Some(n) = nav
                    && let Some(i) =
                        move_selection(self.selected_index(), n, self.cols, self.items.len())
                {
                    self.select_index(i);
                    self.focus_follow |= self.grid_focus;
                    // The arrow moved the selection; egui must not move focus as well.
                    ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                }
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::A)) {
                    self.mark_all();
                }
                if !self.marked.is_empty() {
                    // Several captures: Delete asks once for all of them, Copy takes their
                    // files; Enter has no single target.
                    if ctx.input(|i| i.key_pressed(Key::Delete)) {
                        self.confirm_delete_many = true;
                        self.confirm_fresh = true;
                        self.dialog_from_grid = self.grid_focus;
                    } else if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
                    {
                        want_copy_marked = true;
                    }
                } else if let Some(idx) = self.selected_index() {
                    let id = self.items[idx].id;
                    let (enter, del, copy) = ctx.input(|i| {
                        (
                            i.key_pressed(Key::Enter),
                            i.key_pressed(Key::Delete),
                            i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
                        )
                    });
                    if enter {
                        want_act = Some((primary_act(&self.items[idx]), id));
                    } else if del {
                        want_act = Some((Act::Delete, id));
                    } else if copy {
                        want_act = Some((Act::CopyImage, id));
                    }
                }
            }
            if esc {
                let typing = typing || self.typing_prev;
                if !self.marked.is_empty() && !typing {
                    self.marked.clear();
                } else if self.selected.is_some() && !typing {
                    self.selected = None;
                } else if !self.search.is_empty() {
                    self.search.clear();
                    self.debounce.push(String::new(), now_i);
                } else if !typing {
                    // Nothing left to clear: Esc closes the window like other Windows tools.
                    close_by_esc = true;
                }
            }
        }
        GridKeys {
            close: close_by_esc,
            act: want_act,
            copy_marked: want_copy_marked,
            settings: want_settings,
        }
    }

    /// The delete confirmation, for one capture or for the marked ones.
    fn delete_prompt(
        &mut self,
        ctx: &egui::Context,
        shared: &mut Shared,
        p: &theme::Palette,
        accent: Color32,
    ) {
        let confirm_fresh = std::mem::take(&mut self.confirm_fresh);
        self.settle_marked();
        let many = self.confirm_delete_many;
        let prompt_for = if many {
            self.marked.first().copied()
        } else {
            self.confirm_delete
        };
        if let Some(id) = prompt_for {
            let meta = self.items.iter().find(|m| m.id == id).cloned();
            match meta {
                None => {
                    self.confirm_delete = None;
                    self.confirm_delete_many = false;
                }
                Some(m) => {
                    let n_starred = self
                        .items
                        .iter()
                        .filter(|m| m.starred && self.marked.contains(&m.id))
                        .count();
                    let (title, name, body) = if many {
                        (
                            tr!("history.multi.delete.title", n = self.marked.len()),
                            String::new(),
                            if n_starred > 0 {
                                tr!("history.multi.delete.body_starred", n = n_starred)
                            } else {
                                tr!("history.multi.delete.body").to_string()
                            },
                        )
                    } else {
                        (
                            tr!("history.delete.title").to_string(),
                            item_title(&m),
                            if m.starred {
                                tr!("history.delete.body_starred")
                            } else {
                                tr!("history.delete.body")
                            }
                            .to_string(),
                        )
                    };
                    let modal =
                        egui::Modal::new(egui::Id::unique("hist_delete_modal")).show(ctx, |ui| {
                            ui.set_width(360.0);
                            ui.label(
                                RichText::new(title)
                                    .font(theme::semibold(15.0))
                                    .color(p.text),
                            );
                            ui.add_space(4.0);
                            if !name.is_empty() {
                                ui.label(
                                    RichText::new(name)
                                        .size(crate::theme::pt(ui.ctx(), 12.0))
                                        .color(p.text_secondary),
                                );
                                ui.add_space(2.0);
                            }
                            ui.label(
                                RichText::new(body)
                                    .size(crate::theme::pt(ui.ctx(), 12.0))
                                    .color(p.text_tertiary),
                            );
                            ui.add_space(14.0);
                            let (mut cancel, mut del, mut focused) = (false, false, false);
                            ui.horizontal(|ui| {
                                let (r1, _) =
                                    ui.allocate_exact_size(vec2(170.0, 34.0), Sense::hover());
                                let b = uc::rect_button(
                                    ui,
                                    "del_cancel",
                                    r1,
                                    tr!("history.delete.cancel"),
                                    uc::BtnKind::Neutral,
                                    true,
                                    p,
                                    accent,
                                );
                                cancel = b.clicked();
                                focused |= b.has_focus();
                                let (r2, _) =
                                    ui.allocate_exact_size(vec2(170.0, 34.0), Sense::hover());
                                let b = uc::rect_button(
                                    ui,
                                    "del_ok",
                                    r2,
                                    tr!("history.delete.confirm"),
                                    uc::BtnKind::Danger,
                                    true,
                                    p,
                                    accent,
                                );
                                del = b.clicked();
                                focused |= b.has_focus();
                            });
                            (cancel, del, focused)
                        });
                    let (cancel, del, focused) = modal.inner;
                    // Enter confirms only when it is not already a focused button's key
                    // (Cancel included), and not the press that opened the dialog.
                    let enter =
                        !confirm_fresh && !focused && ctx.input(|i| i.key_pressed(Key::Enter));
                    if del || enter {
                        self.confirm_delete = None;
                        self.confirm_delete_many = false;
                        if many {
                            self.delete_marked_now(shared);
                        } else {
                            self.confirm_delete_now(shared, id);
                        }
                    } else if cancel || modal.should_close() {
                        self.confirm_delete = None;
                        self.confirm_delete_many = false;
                    }
                }
            }
        }
    }

    /// The player, over everything else in the window.
    fn show_player(&mut self, ctx: &egui::Context, shared: &mut Shared, accent: Color32) {
        let played = self
            .viewer
            .as_mut()
            .map(|v| (v.show(ctx, accent), v.muted(), v.id));
        if let Some((action, muted, id)) = played
            && action != ViewerAction::None
        {
            self.viewer_muted = muted;
            self.viewer = None;
            if action == ViewerAction::OpenDefault {
                shared.outbox.push(Command::OpenItem(id));
            }
            ctx.request_repaint();
        }
    }

    /// The delete prompt or the player is open: the grid's keys are off.
    fn dialog_open(&self) -> bool {
        self.confirm_delete.is_some() || self.confirm_delete_many || self.viewer.is_some()
    }

    fn selected_index(&self) -> Option<usize> {
        let id = self.selected?;
        self.items.iter().position(|m| m.id == id)
    }

    fn select_index(&mut self, i: usize) {
        if let Some(m) = self.items.get(i) {
            self.marked.clear();
            self.selected = Some(m.id);
            self.scroll_to = Some(m.id);
        }
    }

    fn filtering(&self) -> bool {
        self.filter != Filter::All
            || !self.applied_search.trim().is_empty()
            || self.date != DateFilter::Any
    }

    fn clear_filters(&mut self) {
        self.filter = Filter::All;
        self.search.clear();
        self.applied_search.clear();
        self.debounce.cancel();
        self.date = DateFilter::Any;
        self.limit = PAGE;
        self.dirty = true;
        self.scroll_top = true;
    }

    fn pump_thumbs(&mut self, ctx: &egui::Context) {
        let Some(w) = &self.worker else { return };
        let mut uploads = 0;
        loop {
            if uploads >= UPLOADS_PER_FRAME {
                ctx.request_repaint();
                break;
            }
            match w.results.try_recv() {
                Ok(res) => match res.image {
                    Some(img) => {
                        let tex = ctx.load_texture(
                            format!("hist_{}_{}", res.key.id, res.key.bytes),
                            img,
                            egui::TextureOptions::LINEAR,
                        );
                        if let Some((evicted, _)) = self.textures.insert(res.key, tex) {
                            self.requested.remove(&evicted);
                        }
                        uploads += 1;
                    }
                    None => {
                        self.requested.remove(&res.key);
                        self.failed.insert(res.key);
                    }
                },
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
    }

    fn do_act(&mut self, shared: &mut Shared, act: Act, id: ItemId) {
        let Some(idx) = self.items.iter().position(|m| m.id == id) else {
            return;
        };
        let meta = self.items[idx].clone();
        if !act.enabled(&meta, shared.ocr.is_some()) {
            return;
        }
        match act {
            Act::Delete => {
                self.confirm_delete = Some(id);
                self.confirm_fresh = true;
                self.dialog_from_grid = self.grid_focus;
            }
            Act::Open if playable(meta.kind) => {
                self.pending_play = Some(id);
                self.dialog_from_grid = self.grid_focus;
            }
            Act::ToggleStar => {
                let starred = !meta.starred;
                self.items[idx].starred = starred;
                self.stats.starred = if starred {
                    self.stats.starred + 1
                } else {
                    self.stats.starred.saturating_sub(1)
                };
                shared.outbox.push(Command::StarItem(id, starred));
                self.requery_at = Some(Instant::now() + Duration::from_millis(700));
            }
            other => {
                if let Some(c) = other.command(&meta) {
                    shared.outbox.push(c);
                }
            }
        }
    }

    fn confirm_delete_now(&mut self, shared: &mut Shared, id: ItemId) {
        shared.outbox.push(Command::DeleteItem(id));
        if let Some(idx) = self.items.iter().position(|m| m.id == id) {
            let m = self.items.remove(idx);
            self.stats.count = self.stats.count.saturating_sub(1);
            if m.starred {
                self.stats.starred = self.stats.starred.saturating_sub(1);
            }
            if m.kind != ItemKind::Image {
                self.stats.recordings = self.stats.recordings.saturating_sub(1);
            }
            // Keep the keyboard cursor near where the item was.
            self.selected = self
                .items
                .get(idx.min(self.items.len().saturating_sub(1)))
                .map(|m| m.id);
        }
        self.requery_at = Some(Instant::now() + Duration::from_millis(500));
    }
}

impl Surface for HistoryWindow {
    fn title(&self) -> String {
        // Not translated: the shell derives the viewport id from the title and focus_window
        // finds the window by it (like Settings).
        "Stinkshot History".into() // l10n-ok
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        let size = self.place.fit(HISTORY_SIZE, HISTORY_MIN);
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(size)
            .with_position(self.place.open_pos(size))
            .with_min_inner_size(HISTORY_MIN)
            .with_resizable(true)
            // Not a drop target: a capture dragged out of the grid must not look
            // droppable on the window it came from.
            .with_drag_and_drop(false)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        self.hwnd = Some(hwnd);
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        self.place.center(hwnd);
        stinkshot_platform::window_util::force_foreground(hwnd);
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        let now_i = Instant::now();
        let focused = self.sync(ctx, shared, now_i);
        // The card that plays in place: the one under the pointer, else the selected one
        // while the window has focus. None behind the player or a prompt.
        let live_id = if self.dialog_open() {
            None
        } else {
            self.hover_card
                .or(self.selected.filter(|_| focused && self.marked.is_empty()))
        };
        let live_meta = live_id.and_then(|id| self.items.iter().find(|m| m.id == id));
        self.live.update(ctx, live_meta, self.card_px);
        let live_tex = self.live.texture();

        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let now = Local::now();
        let ocr_available = shared.ocr.is_some();
        let hotkey_hint = crate::settings_ui::ui_hotkey::display(&shared.config.hotkeys.region);
        let retention = retention_summary(
            shared.config.history.keep_days,
            shared.config.history.max_gb,
            self.stats.bytes,
        );
        let folder = shared.history.folder().to_path_buf();

        let GridKeys {
            close: close_by_esc,
            act: want_act,
            copy_marked: want_copy_marked,
            settings: want_settings,
        } = self.read_keys(ctx, now_i);

        // Frame state captured by the drawing closure (disjoint fields, no `self` methods).
        let mut new_filter: Option<Filter> = None;
        let mut new_date: Option<DateFilter> = None;
        let mut clear_filters = false;
        let mut open_folder = false;
        let mut capture_region = false;
        let mut open_settings = want_settings;
        let mut open_retention = false;
        let mut clicked: Option<ItemId> = None;
        let mut drag_req: Option<ItemId> = None;
        let mut act_req: Option<(Act, ItemId)> = want_act;
        let mut to_request: Vec<ThumbKey> = Vec::new();
        let mut want_more = false;
        let mut search_changed = false;
        let focus_search = std::mem::take(&mut self.focus_search);
        let mut cols_out = self.cols;
        let mut page_rows_out = self.page_rows;

        let filter = self.filter.clone();
        let stats = self.stats.clone();
        let total_empty = stats.count == 0 && !self.filtering();
        let load_error = self.load_error.clone();
        let selected = self.selected;
        let marked = self.marked.clone();
        let is_sel = |id: ItemId| {
            if marked.is_empty() {
                selected == Some(id)
            } else {
                marked.contains(&id)
            }
        };
        let mut bulk_copy = want_copy_marked;
        let mut bulk_star = false;
        let mut bulk_delete = false;
        let mut click_mods = egui::Modifiers::NONE;
        let scroll_to = self.scroll_to.take();
        let scroll_top = std::mem::take(&mut self.scroll_top);
        let mut grid_focus = false;
        let mut hover_out = None;
        let mut card_px_out = self.card_px;
        // Stays set until the selected card is drawn (the grid is virtualized and scrolls to
        // it over a frame or two).
        let follow = self.focus_follow;
        // Sampled here: the grid's scroll area zeroes the delta when it takes the wheel.
        let wheel = ctx.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO);
        let mut followed = false;
        let focused_before = self.focused_card;
        if !self.dialog_open() && !self.dialog_was_open {
            self.focus_before_dialog = ctx.memory(|m| m.focused());
        }
        let mut focused_card = None;
        let mut focus_sel = None;
        let date = self.date;
        let more = self.more;
        let applied = self.applied_search.clone();
        let queue_room =
            MAX_QUEUED.saturating_sub(self.requested.len().saturating_sub(self.textures.len()));
        let items = &self.items;
        let apps = &self.apps;
        let textures = &mut self.textures;
        let requested = &self.requested;
        let failed = &self.failed;
        let search = &mut self.search;

        uc::root_ui(ctx, p.bg, |ui, rect| {
            let sidebar = Rect::from_min_size(
                rect.min + vec2(0.0, 8.0),
                vec2(SIDEBAR_W, rect.height() - 8.0),
            );
            let main = Rect::from_min_max(
                pos2(rect.left() + SIDEBAR_W, rect.top() + 8.0),
                rect.right_bottom(),
            );
            ui.painter().rect_filled(
                main,
                CornerRadius {
                    nw: 8,
                    ne: 0,
                    sw: 0,
                    se: 0,
                },
                p.layer,
            );
            uc::layer_edges(ui, main, 8.0, p.stroke);

            // ---------------- Sidebar ----------------
            let side = draw_sidebar(
                ui,
                sidebar,
                &Sidebar {
                    p,
                    accent,
                    dark: shared.dark,
                    stats: &stats,
                    filter: &filter,
                    apps,
                    retention: &retention,
                },
            );
            if side.filter.is_some() {
                new_filter = side.filter;
            }
            open_settings |= side.open_settings;
            open_retention |= side.open_retention;

            // ---------------- Main: header ----------------
            let hover_fill = if shared.dark {
                Color32::from_white_alpha(10)
            } else {
                Color32::from_black_alpha(8)
            };
            let inner = main.shrink2(vec2(22.0, 18.0));
            let header = Rect::from_min_size(inner.min, vec2(inner.width(), 36.0));
            // Size the folder button and date picker to their text so longer languages fit.
            let text_w = |s: &str, f: egui::FontId| {
                ui.painter()
                    .layout_no_wrap(s.to_string(), f, p.text)
                    .size()
                    .x
            };
            let folder_w = (text_w(tr!("history.open_folder"), uc::font(13.0)) + 28.0).max(108.0);
            let combo_font = egui::TextStyle::Button.resolve(ui.style());
            // The combo is as wide as its selected text plus padding and the chevron.
            let combo_w = (text_w(date.label(), combo_font) + 32.0).max(130.0);
            // Laid out at the width the combo drew last frame, so the gaps on both sides
            // stay even (its button adds padding and the chevron to `combo_w`).
            let combo_w_id = ui.scope_id().with("hist_date_w");
            let date_w = ui
                .data(|d| d.get_temp::<f32>(combo_w_id))
                .unwrap_or(combo_w);
            let search_rect = Rect::from_min_max(
                header.min,
                pos2(
                    (header.right() - folder_w - date_w - 20.0).max(header.left() + 80.0),
                    header.bottom(),
                ),
            );
            let search_id = ui.scope_id().with("hist_search");
            let search_focused = ui.memory(|m| m.has_focus(search_id));
            ui.painter()
                .rect_filled(search_rect, CornerRadius::same(6), p.bg);
            ui.painter().rect_stroke(
                search_rect,
                CornerRadius::same(6),
                Stroke::new(1.0, p.stroke),
                StrokeKind::Inside,
            );
            ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(search_rect.left() + 3.0, search_rect.bottom() - 2.0),
                    pos2(search_rect.right() - 3.0, search_rect.bottom()),
                ),
                CornerRadius::same(1),
                if search_focused || !search.is_empty() {
                    accent
                } else {
                    p.stroke
                },
            );
            widgets::paint_icon(
                ui.painter(),
                Rect::from_center_size(
                    pos2(search_rect.left() + 20.0, search_rect.center().y),
                    vec2(16.0, 16.0),
                ),
                Icon::Search,
                p.text_secondary,
            );
            // The field fills the box's full height and centres its text (hint and typed
            // text share one alignment), so it sits on the box's centre line at any scale.
            let te_rect = Rect::from_min_max(
                pos2(search_rect.left() + 38.0, search_rect.top()),
                pos2(
                    (search_rect.right() - 34.0).max(search_rect.left() + 39.0),
                    search_rect.bottom(),
                ),
            );
            let te = ui.scope_builder(UiBuilder::new().max_rect(te_rect), |ui| {
                ui.add_sized(
                    te_rect.size(),
                    egui::TextEdit::singleline(search)
                        .id(search_id)
                        .frame(egui::Frame::NONE)
                        .margin(egui::Margin::ZERO)
                        .align(egui::Align2::LEFT_CENTER)
                        .hint_text(
                            egui::RichText::new(tr!("history.search.hint")).color(p.text_tertiary),
                        )
                        .font(uc::font(14.0))
                        .min_size(te_rect.size())
                        .desired_width(te_rect.width()),
                )
            });
            crate::a11y::name_from_placeholder(&te.inner);
            if focus_search {
                te.inner.request_focus();
            }
            if te.inner.changed() {
                search_changed = true;
            }
            if !search.is_empty() {
                let cr = Rect::from_center_size(
                    pos2(search_rect.right() - 18.0, search_rect.center().y),
                    vec2(24.0, 24.0),
                );
                let cresp =
                    ui.interact(cr, ui.scope_id().with("hist_search_clear"), Sense::click());
                crate::a11y::role(&cresp, egui::accesskit::Role::Button);
                if cresp.hovered() {
                    ui.painter()
                        .rect_filled(cr, CornerRadius::same(5), hover_fill);
                }
                widgets::paint_icon(
                    ui.painter(),
                    Rect::from_center_size(cr.center(), vec2(12.0, 12.0)),
                    Icon::Close,
                    p.text_secondary,
                );
                if cresp.on_hover_text(tr!("history.search.clear")).clicked() {
                    search.clear();
                    search_changed = true;
                }
            }
            let date_rect = Rect::from_min_size(
                pos2(search_rect.right() + 10.0, header.top()),
                vec2(date_w, 36.0),
            );
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(date_rect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| {
                    ui.spacing_mut().interact_size.y = 36.0;
                    let mut d = date;
                    let combo = egui::ComboBox::from_id_salt("hist_date")
                        .icon(widgets::combo_chevron)
                        .selected_text(d.label())
                        .width(combo_w - 28.0)
                        .show_ui(ui, |ui| {
                            crate::theme::popup_rows(ui);
                            for opt in DateFilter::ALL {
                                if ui.selectable_value(&mut d, opt, opt.label()).clicked() {
                                    widgets::close_combo(ui);
                                }
                            }
                        });
                    widgets::combo_refocus(&combo.response);
                    crate::a11y::name(&combo.response, tr!("history.date.filter"));
                    let drawn = combo.response.rect.width();
                    if (drawn - date_w).abs() > 0.5 {
                        ui.data_mut(|d| d.insert_temp(combo_w_id, drawn));
                        ui.ctx().request_repaint();
                    }
                    if d != date {
                        new_date = Some(d);
                    }
                },
            );
            let folder_rect = Rect::from_min_size(
                pos2(date_rect.right() + 10.0, header.top()),
                vec2(folder_w, 36.0),
            );
            if uc::rect_button(
                ui,
                "open_folder",
                folder_rect,
                tr!("history.open_folder"),
                uc::BtnKind::Neutral,
                true,
                p,
                accent,
            )
            .clicked()
            {
                open_folder = true;
            }

            // ---------------- Main: status line + notices ----------------
            let mut top = header.bottom() + 14.0;
            if !total_empty {
                let line = results_line(items.len(), more, &applied);
                ui.painter().text(
                    pos2(inner.left(), top),
                    Align2::LEFT_TOP,
                    line,
                    uc::font(13.0),
                    p.text_secondary,
                );
                top += 24.0 * theme::text_scale_now();
            }
            if !ocr_available && !total_empty {
                // Text search needs a recognition language (not worth a nag while there is
                // nothing to search); the button opens the Windows page that adds one, like
                // Settings > History.
                let label = tr!("history.no_ocr.add");
                let btn_w = ui
                    .painter()
                    .layout_no_wrap(label.to_string(), uc::font(13.0), p.text)
                    .size()
                    .x
                    + 28.0;
                let g = ui.painter().layout(
                    tr!("history.no_ocr").to_string(),
                    uc::font(12.0),
                    p.text_secondary,
                    (inner.width() - 28.0 - btn_w - 12.0).max(80.0),
                );
                let r = Rect::from_min_size(
                    pos2(inner.left(), top),
                    vec2(inner.width(), (g.size().y + 20.0).max(48.0)),
                );
                uc::card(ui, r, 8, p.card, p.stroke);
                let text_y = r.center().y - g.size().y / 2.0;
                ui.painter()
                    .galley(pos2(r.left() + 14.0, text_y), g, p.text_secondary);
                let br = Rect::from_min_size(
                    pos2(r.right() - 8.0 - btn_w, r.center().y - 16.0),
                    vec2(btn_w, 32.0),
                );
                if uc::rect_button(
                    ui,
                    "no_ocr_add",
                    br,
                    label,
                    uc::BtnKind::Neutral,
                    true,
                    p,
                    accent,
                )
                .clicked()
                    && let Err(e) = stinkshot_platform::system::open_path(std::path::Path::new(
                        crate::settings_ui::LANGUAGE_SETTINGS_URI,
                    ))
                {
                    log::warn!("open language settings: {e:#}");
                }
                top = r.bottom() + 12.0;
            }
            if let Some(err) = &load_error {
                let g = ui.painter().layout(
                    err.clone(),
                    uc::font(12.0),
                    p.danger,
                    inner.width() - 28.0,
                );
                let r = Rect::from_min_size(
                    pos2(inner.left(), top),
                    vec2(inner.width(), g.size().y + 20.0),
                );
                ui.painter()
                    .rect_filled(r, CornerRadius::same(8), uc::with_alpha(p.danger, 28));
                ui.painter().galley(r.min + vec2(14.0, 10.0), g, p.danger);
                top = r.bottom() + 12.0;
            }

            // ---------------- Main: action bar (bottom) ----------------
            let sel_meta = selected.and_then(|id| items.iter().find(|m| m.id == id));
            let bar_h = 56.0 + 28.0 * (theme::text_scale_now() - 1.0);
            let bar_rect = Rect::from_min_size(
                pos2(inner.left(), inner.bottom() - bar_h),
                vec2(inner.width(), bar_h),
            );
            let grid_bottom = if sel_meta.is_some() || marked.len() > 1 {
                bar_rect.top() - 12.0
            } else {
                inner.bottom()
            };
            let grid_rect = Rect::from_min_max(
                pos2(inner.left(), top),
                pos2(inner.right(), grid_bottom.max(top + 40.0)),
            );

            // ---------------- Main: grid / empty states ----------------
            if items.is_empty() {
                let c = Rect::from_center_size(
                    grid_rect.center(),
                    vec2(grid_rect.width().min(460.0), 220.0),
                );
                let (icon, title, body) = if total_empty {
                    (
                        Icon::History,
                        tr!("history.empty.title").to_string(),
                        empty_hint(&hotkey_hint),
                    )
                } else {
                    (
                        Icon::Search,
                        tr!("history.nomatch.title").to_string(),
                        tr!("history.nomatch.body").to_string(),
                    )
                };
                // No captures at all: the logo turning slowly (one turn per 12 s, like the
                // About page). No search results, or no logo frames yet: an icon on a soft
                // disc, so the empty state still has a focal point.
                let ctx = ui.ctx().clone();
                let orb = total_empty
                    .then(|| {
                        let t = ctx.input(|i| i.time);
                        crate::logo_anim::orb_at(
                            &ctx,
                            6.0 / crate::logo_anim::FRAMES as f64 + t / 12.0,
                        )
                    })
                    .flatten();
                if let Some(tex) = orb {
                    let side = 92.0;
                    ui.painter().image(
                        tex,
                        Rect::from_center_size(
                            pos2(c.center().x, c.top() + 14.0),
                            vec2(side, side),
                        ),
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    if crate::logo_anim::animations_on() {
                        ctx.request_repaint_after(std::time::Duration::from_millis(33));
                    }
                } else {
                    ui.painter().circle_filled(
                        pos2(c.center().x, c.top() + 20.0),
                        34.0,
                        theme::subtle_fill(shared.dark, 1),
                    );
                    widgets::paint_icon(
                        ui.painter(),
                        Rect::from_center_size(
                            pos2(c.center().x, c.top() + 20.0),
                            vec2(36.0, 36.0),
                        ),
                        icon,
                        p.text_secondary,
                    );
                }
                ui.painter().text(
                    pos2(c.center().x, c.top() + 70.0),
                    Align2::CENTER_TOP,
                    title,
                    theme::semibold(20.0),
                    p.text,
                );
                // Centre every wrapped line, not just the block.
                let mut job = egui::text::LayoutJob::simple(
                    body,
                    uc::font(13.0),
                    p.text_secondary,
                    c.width().min(400.0),
                );
                job.halign = egui::Align::Center;
                job.round_output_to_gui = true;
                let g = ui.painter().layout_job(job);
                let gh = g.size().y;
                ui.painter()
                    .galley(pos2(c.center().x, c.top() + 102.0), g, p.text_secondary);
                let b = Rect::from_center_size(
                    pos2(c.center().x, c.top() + 102.0 + gh + 36.0),
                    vec2(180.0, 34.0),
                );
                if total_empty {
                    if uc::rect_button(
                        ui,
                        "empty_capture",
                        b,
                        tr!("history.empty.capture"),
                        uc::BtnKind::Accent,
                        true,
                        p,
                        accent,
                    )
                    .clicked()
                    {
                        capture_region = true;
                    }
                } else if uc::rect_button(
                    ui,
                    "empty_clear",
                    b,
                    tr!("history.clear_filters"),
                    uc::BtnKind::Neutral,
                    true,
                    p,
                    accent,
                )
                .clicked()
                {
                    clear_filters = true;
                }
            } else {
                let now_local = now;
                ui.scope_builder(UiBuilder::new().max_rect(grid_rect), |ui| {
                    let mut grid = ScrollArea::vertical()
                        .id_salt("hist_grid")
                        .wheel_scroll_multiplier(uc::wheel_multiplier(grid_rect.height()))
                        .auto_shrink([false, false]);
                    if scroll_top {
                        grid = grid.vertical_scroll_offset(0.0);
                    }
                    grid.show_viewport(ui, |ui, viewport| {
                        let avail_w = ui.available_width();
                        let (cols, card_w) = grid_layout(avail_w, MIN_CARD_W, GAP);
                        cols_out = cols;
                        let nrows = items.len().div_ceil(cols);
                        let pitch = card_h() + GAP;
                        page_rows_out = ((viewport.height() / pitch) as usize).max(1);
                        let total_h = nrows as f32 * pitch;
                        let (full, _) =
                            ui.allocate_exact_size(vec2(avail_w, total_h), Sense::hover());
                        let cell = |i: usize| {
                            let (row, col) = (i / cols, i % cols);
                            Rect::from_min_size(
                                full.min + vec2(col as f32 * (card_w + GAP), row as f32 * pitch),
                                vec2(card_w, card_h()),
                            )
                        };
                        if let Some(id) = scroll_to
                            && let Some(i) = items.iter().position(|m| m.id == id)
                        {
                            ui.scroll_to_rect(cell(i).expand(GAP / 2.0), None);
                        }
                        let rows = visible_rows(viewport.min.y, viewport.height(), pitch, nrows, 1);
                        if rows.end >= nrows.saturating_sub(1) && more {
                            want_more = true;
                        }
                        let mut room = queue_room;
                        for row in rows {
                            for col in 0..cols {
                                let i = row * cols + col;
                                let Some(m) = items.get(i) else { break };
                                let r = cell(i);
                                if !ui.is_rect_visible(r) {
                                    continue;
                                }
                                let key = ThumbKey {
                                    id: m.id,
                                    bytes: m.bytes,
                                };
                                let live = live_tex.filter(|(id, ..)| *id == m.id);
                                let tex = match live {
                                    Some((_, t, size)) => Some((t, size)),
                                    None => textures.get(&key).map(|t| (t.id(), t.size())),
                                };
                                // Videos too: one is stored when the recording is
                                // saved, and a missing one just fails once.
                                if tex.is_none()
                                    && !requested.contains(&key)
                                    && !failed.contains(&key)
                                    && room > 0
                                {
                                    to_request.push(key);
                                    room -= 1;
                                }
                                let resp = ui.interact(
                                    r,
                                    ui.scope_id().with(("hist_card", m.id)),
                                    Sense::click_and_drag(),
                                );
                                if resp.drag_started_by(egui::PointerButton::Primary) {
                                    drag_req = Some(m.id);
                                }
                                crate::a11y::describe_with(
                                    &resp,
                                    egui::accesskit::Role::ListBoxOption,
                                    Some(is_sel(m.id)),
                                    || crate::a11y::item_name(m),
                                );
                                grid_focus |= resp.has_focus();
                                // Focus and selection are one cursor: Tab onto a card
                                // selects it, the arrows move the selection (not egui's
                                // focus) and the ring follows.
                                if resp.has_focus() {
                                    ui.memory_mut(|mem| {
                                        mem.set_focus_lock_filter(
                                            resp.id,
                                            egui::EventFilter {
                                                horizontal_arrows: true,
                                                vertical_arrows: true,
                                                ..Default::default()
                                            },
                                        )
                                    });
                                }
                                if follow {
                                    if selected == Some(m.id) {
                                        resp.request_focus();
                                        followed = true;
                                        grid_focus = true;
                                    } else if resp.has_focus() {
                                        // The card left behind gives up the keyboard, or
                                        // Enter would click it as well.
                                        resp.surrender_focus();
                                    }
                                } else if resp.has_focus()
                                    && focused_before != Some(m.id)
                                    && selected != Some(m.id)
                                {
                                    // Newly focused (Tab, or a screen reader's focus
                                    // action, which never reports `gained_focus`).
                                    focus_sel = Some(m.id);
                                }
                                if resp.has_focus() {
                                    focused_card = Some(m.id);
                                }
                                // The star and trash buttons sit on top of the card and
                                // take its hover, so `resp.hovered()` alone goes false
                                // over them; the buttons would hide, the card would get
                                // the hover back and they'd flash every frame.
                                let hovered = resp.hovered() || ui.rect_contains_pointer(r);
                                if hovered {
                                    hover_out = Some(m.id);
                                }
                                let ppp = ui.ctx().pixels_per_point();
                                card_px_out = (
                                    (r.width() * ppp).round() as u32,
                                    (THUMB_H * ppp).round() as u32,
                                );
                                paint_card(
                                    ui,
                                    r,
                                    m,
                                    tex,
                                    p,
                                    accent,
                                    is_sel(m.id),
                                    hovered,
                                    now_local,
                                    failed.contains(&key),
                                    &applied,
                                    live.is_some(),
                                );
                                // Star button.
                                let star_r = Rect::from_center_size(
                                    pos2(r.right() - 24.0, r.top() + 24.0),
                                    vec2(30.0, 30.0),
                                );
                                if m.starred || hovered {
                                    let sresp = ui.interact(
                                        star_r,
                                        ui.scope_id().with(("hist_star", m.id)),
                                        Sense::CLICK,
                                    );
                                    sresp.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::Role::Button,
                                            true,
                                            if m.starred {
                                                tr!("history.act.unstar")
                                            } else {
                                                tr!("history.act.star")
                                            },
                                        )
                                    });
                                    let (icon, col) = if m.starred {
                                        (Icon::StarFilled, STAR_COLOR)
                                    } else {
                                        (
                                            Icon::Star,
                                            Color32::from_white_alpha(if sresp.hovered() {
                                                255
                                            } else {
                                                215
                                            }),
                                        )
                                    };
                                    ui.painter().circle_filled(
                                        star_r.center(),
                                        15.0,
                                        Color32::from_black_alpha(if sresp.hovered() {
                                            235
                                        } else {
                                            205
                                        }),
                                    );
                                    widgets::paint_icon(
                                        ui.painter(),
                                        Rect::from_center_size(star_r.center(), vec2(18.0, 18.0)),
                                        icon,
                                        col,
                                    );
                                    if sresp
                                        .on_hover_text(if m.starred {
                                            tr!("history.act.unstar")
                                        } else {
                                            tr!("history.act.star")
                                        })
                                        .clicked()
                                    {
                                        act_req = Some((Act::ToggleStar, m.id));
                                        clicked = Some(m.id);
                                        continue;
                                    }
                                }
                                // Delete button, next to the star. Starred captures don't
                                // get one (deleting them still works from the menu and
                                // the action bar, with the starred warning).
                                if hovered && !m.starred {
                                    let del_r = Rect::from_center_size(
                                        pos2(r.right() - 60.0, r.top() + 24.0),
                                        vec2(30.0, 30.0),
                                    );
                                    let dresp = ui.interact(
                                        del_r,
                                        ui.scope_id().with(("hist_del", m.id)),
                                        Sense::CLICK,
                                    );
                                    dresp.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::Role::Button,
                                            true,
                                            tr!("history.act.delete"),
                                        )
                                    });
                                    ui.painter().circle_filled(
                                        del_r.center(),
                                        15.0,
                                        Color32::from_black_alpha(if dresp.hovered() {
                                            235
                                        } else {
                                            205
                                        }),
                                    );
                                    widgets::paint_icon(
                                        ui.painter(),
                                        Rect::from_center_size(del_r.center(), vec2(18.0, 18.0)),
                                        Icon::Trash,
                                        Color32::from_white_alpha(if dresp.hovered() {
                                            255
                                        } else {
                                            215
                                        }),
                                    );
                                    if dresp.on_hover_text(tr!("history.act.delete")).clicked() {
                                        act_req = Some((Act::Delete, m.id));
                                        clicked = Some(m.id);
                                        continue;
                                    }
                                }
                                if resp.clicked() {
                                    clicked = Some(m.id);
                                    click_mods = ui.input(|i| i.modifiers);
                                } else if resp.secondary_clicked() {
                                    clicked = Some(m.id);
                                }
                                if resp.double_clicked() {
                                    act_req = Some((primary_act(m), m.id));
                                }
                                resp.context_menu(|ui| {
                                    crate::theme::menu_rows(ui);
                                    for act in Act::MENU {
                                        let enabled = act.enabled(m, ocr_available);
                                        let b = ui
                                            .add_enabled(enabled, egui::Button::new(act.label(m)));
                                        let b = match act.disabled_reason(m, ocr_available) {
                                            Some(why) => b.on_disabled_hover_text(why),
                                            None => b,
                                        };
                                        if b.clicked() {
                                            act_req = Some((act, m.id));
                                            clicked = Some(m.id);
                                            ui.close();
                                        }
                                    }
                                });
                            }
                        }
                    });
                });
            }

            // Action bar contents.
            if marked.len() > 1 {
                uc::card(ui, bar_rect, 8, p.card, p.stroke);
                let picked: Vec<&ItemMeta> =
                    items.iter().filter(|m| marked.contains(&m.id)).collect();
                let bytes: u64 = picked.iter().map(|m| m.bytes).sum();
                let all_starred = picked.iter().all(|m| m.starred);
                ui.painter().text(
                    pos2(bar_rect.left() + 14.0, bar_rect.top() + 10.0),
                    Align2::LEFT_TOP,
                    tr!("history.multi.count", n = marked.len()),
                    uc::font(13.0),
                    p.text,
                );
                ui.painter().text(
                    pos2(
                        bar_rect.left() + 14.0,
                        bar_rect.top() + 10.0 + 21.0 * theme::text_scale_now(),
                    ),
                    Align2::LEFT_TOP,
                    uc::fmt_bytes(bytes),
                    uc::font(12.0),
                    p.text_tertiary,
                );
                let row_w = 3.0 * 34.0 + 2.0 * 4.0;
                let btns = Rect::from_min_max(
                    pos2(bar_rect.right() - 10.0 - row_w, bar_rect.top()),
                    pos2(bar_rect.right() - 10.0, bar_rect.bottom()),
                );
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(btns)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let (icon, tip) = if all_starred {
                            (Icon::StarFilled, tr!("history.multi.unstar"))
                        } else {
                            (Icon::Star, tr!("history.multi.star"))
                        };
                        bulk_copy |=
                            widgets::icon_button(ui, Icon::Copy, tr!("history.multi.copy"), false)
                                .clicked();
                        bulk_star = widgets::icon_button(ui, icon, tip, all_starred).clicked();
                        bulk_delete =
                            widgets::icon_button(ui, Icon::Trash, tr!("history.act.delete"), false)
                                .clicked();
                    },
                );
            } else if let Some(m) = sel_meta {
                uc::card(ui, bar_rect, 8, p.card, p.stroke);
                let text_w = (bar_rect.width() - 28.0 - 8.0 * 36.0 - 130.0).max(80.0);
                let mut job = egui::text::LayoutJob::single_section(
                    item_title(m),
                    egui::TextFormat::simple(uc::font(13.0), p.text),
                );
                job.wrap = egui::text::TextWrapping {
                    max_width: text_w,
                    max_rows: 1,
                    break_anywhere: true,
                    overflow_character: Some('\u{2026}'),
                };
                let g = ui.painter().layout_job(job);
                ui.painter().galley(
                    pos2(bar_rect.left() + 14.0, bar_rect.top() + 10.0),
                    g,
                    p.text,
                );
                ui.painter().text(
                    pos2(
                        bar_rect.left() + 14.0,
                        bar_rect.top() + 10.0 + 21.0 * theme::text_scale_now(),
                    ),
                    Align2::LEFT_TOP,
                    format!(
                        "{} \u{b7} {}",
                        item_meta_line(m, now),
                        uc::fmt_bytes(m.bytes)
                    ),
                    uc::font(12.0),
                    p.text_tertiary,
                );
                let btns = Rect::from_min_max(
                    pos2(bar_rect.left() + 14.0 + text_w + 8.0, bar_rect.top()),
                    pos2(bar_rect.right() - 10.0, bar_rect.bottom()),
                );
                // Laid out left to right so Tab runs from the primary button to Delete;
                // the row is pushed to the right edge by its known width.
                let primary = primary_act(m);
                let primary_label = primary.label(m);
                let row_w = widgets::accent_button_width(ui, primary_label) + 6.0 * (34.0 + 4.0);
                let btns = Rect::from_min_max(
                    pos2((btns.right() - row_w).max(btns.left()), btns.top()),
                    btns.max,
                );
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(btns)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if widgets::accent_button(ui, primary_label).clicked() {
                            act_req = Some((primary, m.id));
                        }
                        let mut icon_act =
                            |ui: &mut egui::Ui, act: Act, icon: Icon, selected_look: bool| {
                                let enabled = act.enabled(m, ocr_available);
                                let tip = act
                                    .disabled_reason(m, ocr_available)
                                    .map(|w| format!("{} ({w})", act.label(m)))
                                    .unwrap_or_else(|| act.label(m).to_string());
                                let r = ui
                                    .add_enabled_ui(enabled, |ui| {
                                        widgets::icon_button(ui, icon, &tip, selected_look)
                                    })
                                    .inner;
                                if r.clicked() {
                                    act_req = Some((act, m.id));
                                }
                            };
                        icon_act(ui, Act::Pin, Icon::Pin, false);
                        icon_act(ui, Act::CopyImage, Icon::Copy, false);
                        icon_act(ui, Act::CopyText, Icon::Ocr, false);
                        icon_act(ui, Act::Reveal, Icon::Folder, false);
                        icon_act(
                            ui,
                            Act::ToggleStar,
                            if m.starred {
                                Icon::StarFilled
                            } else {
                                Icon::Star
                            },
                            m.starred,
                        );
                        icon_act(ui, Act::Delete, Icon::Trash, false);
                    },
                );
            }
        });

        // ---------------- Apply the frame's results ----------------
        self.cols = cols_out;
        self.page_rows = page_rows_out;
        self.hover_card = hover_out;
        self.card_px = card_px_out;
        self.grid_focus = grid_focus;
        if focus_sel.is_some() {
            self.selected = focus_sel;
        }
        // A click or a wheel scroll takes over: the ring no longer chases the selection.
        let pointer = wheel || ctx.input(|i| i.pointer.any_pressed());
        self.focus_follow = follow
            && !followed
            && !pointer
            && self.selected.is_some()
            && ctx.memory(|m| m.focused().is_none());
        // The delete prompt took the keyboard from a focused card: give it back.
        // From anything else (the action bar's Delete), the same widget gets it back.
        if !self.dialog_open() {
            if std::mem::take(&mut self.dialog_from_grid) {
                self.focus_follow = self.selected.is_some();
                ctx.request_repaint();
            } else if let Some(id) = self.focus_before_dialog
                && self.dialog_was_open
            {
                ctx.memory_mut(|m| m.request_focus(id));
                ctx.request_repaint();
            }
        }
        self.dialog_was_open = self.dialog_open();
        self.focused_card = focused_card;
        self.typing_prev = ctx.text_edit_focused();
        if search_changed {
            self.debounce.push(self.search.clone(), Instant::now());
            ctx.request_repaint_after(Duration::from_millis(160));
        }
        if let Some(f) = new_filter
            && f != self.filter
        {
            self.filter = f;
            self.limit = PAGE;
            self.dirty = true;
            self.selected = None;
            self.scroll_top = true;
        }
        if let Some(d) = new_date {
            self.date = d;
            self.limit = PAGE;
            self.dirty = true;
            self.scroll_top = true;
        }
        if clear_filters {
            self.clear_filters();
        }
        if want_more && !self.dirty {
            self.limit += PAGE;
            self.dirty = true;
        }
        if capture_region {
            shared.outbox.push(Command::CaptureRegion);
        }
        if open_retention {
            shared.outbox.push(Command::OpenSettingsAt(
                crate::settings_ui::Section::History,
            ));
        } else if open_settings {
            shared.outbox.push(Command::OpenSettings);
        }
        if open_folder && let Err(e) = stinkshot_platform::system::open_path(&folder) {
            shared.outbox.push(Command::Notify {
                title: tr!("history.folder_error.title").into(),
                body: crate::errors::report(
                    "open history folder",
                    &e,
                    tr!("history.folder_error.fix"),
                ),
                error: true,
            });
        }
        if let Some(id) = clicked {
            self.click_card(id, click_mods);
        }
        if let Some(id) = drag_req {
            self.drag_card(shared, id);
        }
        if bulk_copy {
            self.copy_marked(shared);
        }
        if bulk_star {
            self.star_marked(shared);
        }
        if bulk_delete {
            self.confirm_delete_many = true;
            self.confirm_fresh = true;
        }
        if let Some((act, id)) = act_req {
            self.do_act(shared, act, id);
        }
        self.open_pending(ctx, shared);
        if !to_request.is_empty()
            && let Some(w) = &self.worker
        {
            w.enqueue(&to_request);
            self.requested.extend(to_request);
        }

        self.delete_prompt(ctx, shared, p, accent);
        self.show_player(ctx, shared, accent);

        if close_by_esc || ctx.input(|i| i.viewport().close_requested()) {
            SurfaceStatus::Close
        } else {
            SurfaceStatus::Open
        }
    }
}

/// A snippet as one line of text: matched words in the main text color and semibold, the
/// rest in the tertiary grey.
fn snippet_job(s: &Snippet, p: &theme::Palette) -> egui::text::LayoutJob {
    let plain = egui::TextFormat::simple(uc::font(12.0), p.text_tertiary);
    let mark = egui::TextFormat::simple(theme::semibold(12.0), p.text);
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for r in &s.marks {
        job.append(&s.text[at..r.start], 0.0, plain.clone());
        job.append(&s.text[r.clone()], 0.0, mark.clone());
        at = r.end;
    }
    job.append(&s.text[at..], 0.0, plain);
    job
}

/// What the sidebar shows.
struct Sidebar<'a> {
    p: &'a theme::Palette,
    accent: Color32,
    dark: bool,
    stats: &'a Stats,
    filter: &'a Filter,
    /// Source apps with their capture counts.
    apps: &'a [(String, u64)],
    /// "Keeping 30 days · 1.2 GB used".
    retention: &'a str,
}

/// What was clicked in the sidebar this frame.
#[derive(Default)]
struct SidebarOut {
    filter: Option<Filter>,
    open_settings: bool,
    open_retention: bool,
}

/// One sidebar row: the selection or hover fill, the label on one line with an ellipsis,
/// and the count at the right.
fn paint_nav_row(ui: &egui::Ui, s: &Sidebar<'_>, r: Rect, hovered: bool, row: (String, u64, bool)) {
    let (label, count, active) = row;
    let fill = |strong: u8, soft: u8| {
        if s.dark {
            Color32::from_white_alpha(strong)
        } else {
            Color32::from_black_alpha(soft)
        }
    };
    if active {
        ui.painter()
            .rect_filled(r, CornerRadius::same(6), fill(18, 14));
        ui.painter().rect_filled(
            Rect::from_min_size(pos2(r.left() + 2.0, r.center().y - 8.0), vec2(3.0, 16.0)),
            CornerRadius::same(2),
            s.accent,
        );
    } else if hovered {
        ui.painter()
            .rect_filled(r, CornerRadius::same(6), fill(10, 8));
    }
    let mut job = egui::text::LayoutJob::single_section(
        label,
        egui::TextFormat::simple(uc::font(13.0), s.p.text),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: r.width() - 20.0 - 52.0,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
    let g = ui.painter().layout_job(job);
    ui.painter().galley(
        pos2(r.left() + 12.0, r.center().y - g.size().y / 2.0),
        g,
        s.p.text,
    );
    ui.painter().text(
        pos2(r.right() - 10.0, r.center().y),
        Align2::RIGHT_CENTER,
        uc::fmt_thousands(count),
        uc::font(13.0),
        s.p.text_tertiary,
    );
}

/// The sidebar: All Captures, Starred and Recordings, the source apps (scrolling), the
/// retention summary and the link to Settings.
fn draw_sidebar(ui: &mut egui::Ui, sidebar: Rect, s: &Sidebar<'_>) -> SidebarOut {
    let mut out = SidebarOut::default();
    let p = s.p;
    let mut y = sidebar.top() + 8.0;
    let fixed = [
        (tr!("history.nav.all"), s.stats.count, Filter::All, "all"),
        (
            tr!("history.nav.starred"),
            s.stats.starred,
            Filter::Starred,
            "starred",
        ),
        (
            tr!("history.nav.recordings"),
            s.stats.recordings,
            Filter::Recordings,
            "rec",
        ),
    ];
    for (label, count, filter, id) in fixed {
        let r = Rect::from_min_size(
            pos2(sidebar.left() + 12.0, y),
            vec2(SIDEBAR_W - 24.0, SIDEBAR_ROW_H),
        );
        y += SIDEBAR_ROW_H + SIDEBAR_ROW_GAP;
        let resp = ui.interact(
            r,
            ui.scope_id().with(("hist_nav", id.to_string())),
            Sense::click(),
        );
        let active = *s.filter == filter;
        crate::a11y::describe(&resp, egui::accesskit::Role::Tab, label, Some(active));
        paint_nav_row(ui, s, r, resp.hovered(), (label.to_string(), count, active));
        if resp.clicked() {
            out.filter = Some(filter);
        }
    }
    y += 14.0;
    // No heading over an empty list.
    if !s.apps.is_empty() {
        ui.painter().text(
            pos2(sidebar.left() + 22.0, y),
            Align2::LEFT_TOP,
            tr!("history.nav.source_app"),
            uc::font(12.0),
            p.text_tertiary,
        );
    }
    y += 24.0;

    // Footer first so the app list knows how much room it has.
    let footer_g = ui.painter().layout(
        s.retention.to_owned(),
        uc::font(12.0),
        p.text_tertiary,
        SIDEBAR_W - 44.0,
    );
    let footer_h = footer_g.size().y + 24.0;
    // Link to Settings at the very bottom (same place as Settings' link to History).
    if uc::sidebar_link(
        ui,
        sidebar,
        Icon::Settings,
        tr!("history.nav.settings"),
        "Ctrl+,",                                         // l10n-ok
        &tr!("history.nav.settings_tip", key = "Ctrl+,"), // l10n-ok
        s.dark,
    )
    .clicked()
    {
        out.open_settings = true;
    }
    let footer_top = uc::sidebar_link_top(sidebar) - footer_h + 8.0;
    // The retention summary links straight to Settings > History, where it is changed.
    let footer_link = Rect::from_min_size(
        pos2(sidebar.left() + 12.0, footer_top + 4.0),
        vec2(SIDEBAR_W - 24.0, footer_g.size().y + 16.0),
    );
    let footer_resp = ui
        .interact(
            footer_link,
            ui.scope_id().with("hist_retention"),
            Sense::click(),
        )
        .on_hover_text(tr!("history.retention.tip"));
    crate::a11y::role(&footer_resp, egui::accesskit::Role::Link);
    if footer_resp.hovered() {
        ui.painter().rect_filled(
            footer_link,
            CornerRadius::same(6),
            theme::subtle_fill(s.dark, 1 + footer_resp.is_pointer_button_down_on() as u8),
        );
    }
    if footer_resp.clicked() {
        out.open_retention = true;
    }
    ui.painter().galley(
        pos2(sidebar.left() + 22.0, footer_top + 12.0),
        footer_g,
        if footer_resp.hovered() {
            p.text_secondary
        } else {
            p.text_tertiary
        },
    );
    let list_rect = Rect::from_min_max(
        pos2(sidebar.left(), y),
        pos2(sidebar.right(), (footer_top - 4.0).max(y)),
    );
    ui.scope_builder(UiBuilder::new().max_rect(list_rect), |ui| {
        ScrollArea::vertical()
            .id_salt("hist_apps")
            .wheel_scroll_multiplier(uc::wheel_multiplier(list_rect.height()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // The same pitch as the rows above: no item spacing on top of the gap.
                ui.spacing_mut().item_spacing.y = 0.0;
                for (name, count) in s.apps {
                    let active = matches!(s.filter, Filter::App(a) if a == name);
                    let r = Rect::from_min_size(
                        pos2(sidebar.left() + 12.0, ui.cursor().top()),
                        // As wide as the rows above (counts line up); the scroll bar has the
                        // 12 pt beside them.
                        vec2(SIDEBAR_W - 24.0, SIDEBAR_ROW_H),
                    );
                    ui.allocate_rect(r, Sense::hover());
                    let resp = ui.interact(
                        r,
                        ui.scope_id().with(("hist_app", name.as_str())),
                        Sense::click(),
                    );
                    crate::a11y::describe_with(
                        &resp,
                        egui::accesskit::Role::Tab,
                        Some(active),
                        || pretty_app(name),
                    );
                    paint_nav_row(ui, s, r, resp.hovered(), (pretty_app(name), *count, active));
                    if resp.clicked() {
                        out.filter = Some(Filter::App(name.clone()));
                    }
                    ui.add_space(SIDEBAR_ROW_GAP);
                }
            });
    });
    out
}

#[allow(clippy::too_many_arguments)]
fn paint_card(
    ui: &mut egui::Ui,
    r: Rect,
    m: &ItemMeta,
    tex: Option<(egui::TextureId, [usize; 2])>,
    p: &theme::Palette,
    accent: Color32,
    selected: bool,
    hovered: bool,
    now: DateTime<Local>,
    failed: bool,
    search: &str,
    live: bool,
) {
    let painter = ui.painter().clone();
    painter.rect_filled(r, CornerRadius::same(8), p.card);
    let thumb = Rect::from_min_size(r.min, vec2(r.width(), THUMB_H));
    let top_round = CornerRadius {
        nw: 8,
        ne: 8,
        sw: 0,
        se: 0,
    };
    painter.rect_filled(thumb, top_round, p.bg);
    match tex {
        Some((id, size)) => {
            let (u0, v0, u1, v1) = uc::cover_uv(
                (size[0] as f32, size[1] as f32),
                thumb.width(),
                thumb.height(),
            );
            painter.add(
                egui::epaint::RectShape::filled(thumb, top_round, Color32::WHITE)
                    .with_texture(id, Rect::from_min_max(pos2(u0, v0), pos2(u1, v1))),
            );
        }
        None => {
            if failed {
                // No thumbnail will ever arrive: show the type instead of a spinner.
                let label = match m.kind {
                    ItemKind::Video => "MP4",
                    ItemKind::Gif => "GIF",
                    ItemKind::Image => tr!("history.thumb.unavailable"),
                };
                painter.text(
                    thumb.center() + vec2(0.0, 22.0),
                    Align2::CENTER_CENTER,
                    label,
                    uc::font(12.0),
                    p.text_tertiary,
                );
                widgets::paint_icon(
                    &painter,
                    Rect::from_center_size(thumb.center() - vec2(0.0, 8.0), vec2(28.0, 28.0)),
                    if m.kind == ItemKind::Image {
                        Icon::Search
                    } else {
                        Icon::Play
                    },
                    p.text_tertiary,
                );
            } else {
                // Loading shimmer: static soft bars so a screenful of cards does not repaint forever.
                let bar = |y: f32, w: f32, a: u8| {
                    painter.rect_filled(
                        Rect::from_min_size(
                            thumb.min + vec2(18.0, y),
                            vec2(thumb.width() * w, 8.0),
                        ),
                        CornerRadius::same(3),
                        p.text.gamma_multiply(a as f32 / 255.0),
                    );
                };
                bar(22.0, 0.6, 22);
                bar(38.0, 0.4, 14);
            }
        }
    }
    if m.kind != ItemKind::Image {
        // Play badge (not over a card that is already playing) + kind tag.
        if !live {
            painter.circle_filled(thumb.center(), 20.0, Color32::from_black_alpha(150));
            widgets::paint_icon(
                &painter,
                Rect::from_center_size(thumb.center(), vec2(18.0, 18.0)),
                Icon::Play,
                Color32::WHITE,
            );
        }
        let tag = if m.kind == ItemKind::Gif {
            "GIF"
        } else {
            "MP4"
        };
        let g = painter.layout_no_wrap(tag.to_string(), uc::font(11.0), Color32::WHITE);
        let tr = Rect::from_min_size(
            pos2(thumb.left() + 8.0, thumb.bottom() - 8.0 - g.size().y - 6.0),
            g.size() + vec2(10.0, 6.0),
        );
        painter.rect_filled(tr, CornerRadius::same(4), Color32::from_black_alpha(160));
        painter.galley(tr.min + vec2(5.0, 3.0), g, Color32::WHITE);
    }

    // Info block.
    let text_w = r.width() - 24.0;
    let mut job = egui::text::LayoutJob::single_section(
        item_title(m),
        egui::TextFormat::simple(uc::font(13.0), p.text),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: text_w,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
    let g = painter.layout_job(job);
    painter.galley(pos2(r.left() + 12.0, thumb.bottom() + 10.0), g, p.text);
    // While searching, the second line shows why the capture matched (its text, with the
    // matched words emphasized) instead of the date and size.
    let snippet = (!search.trim().is_empty())
        .then(|| m.ocr_text.as_deref().and_then(|t| ocr_snippet(t, search)))
        .flatten();
    let mut job = match snippet {
        Some(s) => snippet_job(&s, p),
        None => egui::text::LayoutJob::single_section(
            item_meta_line(m, now),
            egui::TextFormat::simple(uc::font(12.0), p.text_tertiary),
        ),
    };
    job.wrap = egui::text::TextWrapping {
        max_width: text_w,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
    let g = painter.layout_job(job);
    painter.galley(
        pos2(
            r.left() + 12.0,
            thumb.bottom() + 10.0 + 19.0 * theme::text_scale_now(),
        ),
        g,
        p.text_tertiary,
    );

    // Border / selection.
    if selected {
        painter.rect_stroke(
            r,
            CornerRadius::same(8),
            Stroke::new(2.0, accent),
            StrokeKind::Inside,
        );
    } else {
        // Rest: the card hairline. Hover: a stronger edge in the theme's ink colour.
        let col = if hovered {
            p.text.gamma_multiply(0.22)
        } else {
            p.stroke
        };
        painter.rect_stroke(
            r,
            CornerRadius::same(8),
            Stroke::new(1.0, col),
            StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn meta(id: ItemId, kind: ItemKind) -> ItemMeta {
        ItemMeta {
            id,
            path: PathBuf::from(format!("C:\\caps\\shot{id}.png")),
            kind,
            created: Local::now(),
            width: 1280,
            height: 720,
            app: "firefox".into(),
            window_title: "Billing portal".into(),
            starred: false,
            ocr_text: Some("invoice 4471".into()),
            bytes: 1000,
            mode: "region".into(),
        }
    }

    #[test]
    fn grid_columns_follow_width() {
        // 1280 window: sidebar 240 + padding 44 + scrollbar -> ~960 usable.
        let (cols, w) = grid_layout(960.0, MIN_CARD_W, GAP);
        assert_eq!(cols, 3);
        assert!((w - (960.0 - 32.0) / 3.0).abs() < 1e-3);
        assert_eq!(grid_layout(200.0, MIN_CARD_W, GAP).0, 1);
        assert_eq!(grid_layout(250.0, MIN_CARD_W, GAP).0, 1);
        assert_eq!(grid_layout(516.0, MIN_CARD_W, GAP).0, 2);
        assert_eq!(grid_layout(515.0, MIN_CARD_W, GAP).0, 1);
        // Total width always equals available width.
        let (c, cw) = grid_layout(1000.0, MIN_CARD_W, GAP);
        assert!((cw * c as f32 + GAP * (c as f32 - 1.0) - 1000.0).abs() < 1e-3);
    }

    #[test]
    fn virtualization_draws_only_nearby_rows() {
        let pitch = 222.0;
        // 1000 items, 3 cols -> 334 rows. A 700 px window at the top shows rows 0..4 (+1 overscan).
        assert_eq!(visible_rows(0.0, 700.0, pitch, 334, 1), 0..5);
        // Mid-list.
        let r = visible_rows(22200.0, 700.0, pitch, 334, 1);
        assert_eq!(r, 99..105);
        // Never past the end.
        assert_eq!(visible_rows(1e9, 700.0, pitch, 10, 1), 10..10);
        assert_eq!(visible_rows(0.0, 700.0, pitch, 0, 1), 0..0);
        // Window larger than content.
        assert_eq!(visible_rows(0.0, 5000.0, pitch, 3, 1), 0..3);
    }

    #[test]
    fn keyboard_navigation_in_a_grid() {
        // 7 items, 3 cols:   0 1 2 / 3 4 5 / 6
        assert_eq!(move_selection(None, Nav::Down, 3, 7), Some(0));
        assert_eq!(move_selection(Some(0), Nav::Right, 3, 7), Some(1));
        assert_eq!(move_selection(Some(6), Nav::Right, 3, 7), Some(6));
        assert_eq!(move_selection(Some(0), Nav::Left, 3, 7), Some(0));
        assert_eq!(move_selection(Some(4), Nav::Up, 3, 7), Some(1));
        assert_eq!(move_selection(Some(1), Nav::Up, 3, 7), Some(1));
        assert_eq!(move_selection(Some(1), Nav::Down, 3, 7), Some(4));
        // Down from the last full row jumps to the final (short) row's last item.
        assert_eq!(move_selection(Some(5), Nav::Down, 3, 7), Some(6));
        assert_eq!(move_selection(Some(6), Nav::Down, 3, 7), Some(6));
        assert_eq!(move_selection(Some(3), Nav::End, 3, 7), Some(6));
        assert_eq!(move_selection(Some(3), Nav::Home, 3, 7), Some(0));
        // A page keeps the column, and stops at the first and last rows.
        assert_eq!(move_selection(Some(1), Nav::PageDown(2), 3, 20), Some(7));
        assert_eq!(move_selection(Some(7), Nav::PageUp(2), 3, 20), Some(1));
        assert_eq!(move_selection(Some(4), Nav::PageUp(5), 3, 20), Some(1));
        assert_eq!(move_selection(Some(14), Nav::PageDown(5), 3, 20), Some(19));
        assert_eq!(move_selection(Some(12), Nav::PageDown(5), 3, 20), Some(18));
        assert_eq!(move_selection(Some(19), Nav::PageDown(1), 3, 20), Some(19));
        assert_eq!(move_selection(Some(2), Nav::PageDown(0), 3, 20), Some(5));
        assert_eq!(move_selection(Some(2), Nav::Down, 3, 0), None);
        // A stale index (list shrank) restarts at the top.
        assert_eq!(move_selection(Some(50), Nav::Right, 3, 7), Some(0));
    }

    #[test]
    fn titles_and_apps_are_prettified() {
        assert_eq!(
            empty_hint("Print Screen"),
            "Press Print Screen to capture a region."
        );
        assert!(!empty_hint("Not Set").contains("Press"));
        assert!(!empty_hint("").contains("Press"));
        assert_eq!(pretty_app("firefox"), "Firefox");
        assert_eq!(pretty_app("Code.exe"), "Code");
        assert_eq!(pretty_app(""), "Unknown");
        let mut m = meta(1, ItemKind::Image);
        assert_eq!(item_title(&m), "Firefox - Billing portal");
        m.window_title.clear();
        assert_eq!(item_title(&m), "Firefox");
        m.app.clear();
        assert_eq!(item_title(&m), "shot1.png");
        m.window_title = "Only title".into();
        assert_eq!(item_title(&m), "Only title");
    }

    #[test]
    fn snippet_shows_why_a_capture_matched() {
        let ocr = "Order summary\n\nInvoice number:   4471\nTotal due $12.00";
        let s = ocr_snippet(ocr, "invoice 44").unwrap();
        assert_eq!(
            s.text,
            "Order summary Invoice number: 4471 Total due $12.00"
        );
        let marked: Vec<&str> = s.marks.iter().map(|r| &s.text[r.clone()]).collect();
        // Whole words, the last one as a prefix, any case.
        assert_eq!(marked, ["Invoice", "4471"]);
        // A few words of lead-in, cut with an ellipsis.
        let s = ocr_snippet("one two three four five six seven", "six").unwrap();
        assert_eq!(s.text, "\u{2026}three four five six seven");
        assert_eq!(&s.text[s.marks[0].clone()], "six");
        // Not a prefix of an earlier word, and nothing when the text has no query word.
        assert!(ocr_snippet("invoices", "invoice total").is_none());
        assert!(ocr_snippet("matched on the title", "firefox").is_none());
        assert!(ocr_snippet("anything", "  ").is_none());
    }

    #[test]
    fn long_snippets_are_cut() {
        let ocr = format!("needle {}", "word ".repeat(100));
        let s = ocr_snippet(&ocr, "needle").unwrap();
        assert!(s.text.chars().count() < 160, "{}", s.text);
        assert!(s.text.ends_with('\u{2026}'));
    }

    #[test]
    fn dates_read_naturally() {
        let now = Local.with_ymd_and_hms(2026, 11, 6, 12, 0, 0).unwrap();
        let at = |m, d, h, mi| Local.with_ymd_and_hms(2026, m, d, h, mi, 0).unwrap();
        let f = |c, h12| friendly_date_with(c, now, h12);
        assert_eq!(f(at(11, 6, 9, 14), false), "Today 9:14");
        assert_eq!(f(at(11, 6, 21, 14), true), "Today 9:14 PM");
        assert_eq!(f(at(11, 5, 16, 2), false), "Yesterday 16:02");
        assert_eq!(f(at(11, 3, 8, 0), false), "Nov 3");
        assert_eq!(
            f(Local.with_ymd_and_hms(2025, 10, 29, 8, 0, 0).unwrap(), true),
            "Oct 29 2025"
        );
    }

    #[test]
    fn meta_line_matches_design() {
        let now = Local::now();
        let mut m = meta(1, ItemKind::Image);
        m.mode = "scrolling".into();
        m.width = 1280;
        m.height = 4210;
        let line = item_meta_line(&m, now);
        assert!(line.starts_with("Today "));
        assert!(
            line.ends_with("Scrolling \u{b7} 1280 \u{d7} 4210"),
            "{line}"
        );
        m.mode = "region".into();
        assert!(!item_meta_line(&m, now).contains("region"));
    }

    #[test]
    fn date_filters_compute_since() {
        let now = Local.with_ymd_and_hms(2026, 11, 6, 15, 30, 0).unwrap();
        assert_eq!(DateFilter::Any.since(now), None);
        let today = DateFilter::Today.since(now).unwrap();
        assert_eq!(today.date_naive(), now.date_naive());
        assert_eq!(today.format("%H:%M:%S").to_string(), "00:00:00");
        assert_eq!(
            DateFilter::Week.since(now).unwrap(),
            now - chrono::Duration::days(7)
        );
        assert_eq!(
            DateFilter::Month.since(now).unwrap(),
            now - chrono::Duration::days(30)
        );
    }

    #[test]
    fn retention_text() {
        let two_gb = 2_254_857_831;
        assert_eq!(
            retention_summary(90, 5.0, two_gb),
            "90 days \u{b7} 5 GB \u{b7} 2.1 GB used"
        );
        assert_eq!(retention_summary(1, 0.0, 0), "1 day \u{b7} 0 B used");
        assert_eq!(retention_summary(0, 2.5, 0), "2.5 GB \u{b7} 0 B used");
        assert_eq!(
            retention_summary(0, 0.0, two_gb),
            "Keeping everything \u{b7} 2.1 GB used"
        );
    }

    #[test]
    fn results_line_wording() {
        assert_eq!(results_line(1284, false, ""), "1,284 captures");
        assert_eq!(results_line(1, false, ""), "1 capture");
        assert_eq!(
            results_line(6, false, "invoice 4471"),
            "6 captures match \u{201c}invoice 4471\u{201d}"
        );
        assert_eq!(
            results_line(1, false, "x"),
            "1 capture matches \u{201c}x\u{201d}"
        );
        assert_eq!(results_line(400, true, ""), "400+ captures");
    }

    #[test]
    fn actions_depend_on_kind_and_ocr() {
        let img = meta(1, ItemKind::Image);
        let vid = meta(2, ItemKind::Video);
        assert!(Act::Edit.enabled(&img, true));
        assert!(!Act::Edit.enabled(&vid, true));
        assert!(Act::Open.enabled(&vid, true));
        assert!(Act::CopyText.enabled(&img, true));
        assert!(!Act::CopyText.enabled(&img, false));
        assert_eq!(
            Act::CopyText.disabled_reason(&img, false),
            Some("Needs a Windows Text Recognition Language")
        );
        let mut pending = meta(3, ItemKind::Image);
        pending.ocr_text = None;
        assert!(Act::CopyText.enabled(&pending, true));
        pending.ocr_text = Some("  ".into());
        assert_eq!(
            Act::CopyText.disabled_reason(&pending, true),
            Some("No Text Found")
        );
        assert_eq!(primary_act(&img), Act::Edit);
        assert_eq!(primary_act(&vid), Act::Open);
        // A recording is played, an image opened.
        assert_eq!(Act::Open.label(&vid), "Play");
        assert_eq!(Act::Open.label(&meta(4, ItemKind::Gif)), "Play");
        assert_eq!(Act::Open.label(&img), "Open");
    }

    #[test]
    fn actions_map_to_commands() {
        let mut m = meta(9, ItemKind::Image);
        assert!(matches!(Act::Edit.command(&m), Some(Command::EditItem(9))));
        assert!(matches!(Act::Pin.command(&m), Some(Command::PinItem(9))));
        assert!(matches!(
            Act::CopyImage.command(&m),
            Some(Command::CopyItemImage(9))
        ));
        assert!(matches!(
            Act::CopyText.command(&m),
            Some(Command::CopyItemText(9))
        ));
        assert!(matches!(Act::Open.command(&m), Some(Command::OpenItem(9))));
        assert!(matches!(
            Act::Reveal.command(&m),
            Some(Command::RevealItem(9))
        ));
        assert!(matches!(
            Act::ToggleStar.command(&m),
            Some(Command::StarItem(9, true))
        ));
        m.starred = true;
        assert!(matches!(
            Act::ToggleStar.command(&m),
            Some(Command::StarItem(9, false))
        ));
        // Delete always goes through the confirmation dialog first.
        assert!(Act::Delete.command(&m).is_none());
    }

    #[test]
    fn thumb_queue_is_newest_first() {
        let q = Arc::new((
            Mutex::new(Queue {
                reqs: Vec::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let (_tx, rx) = channel();
        let w = ThumbWorker {
            queue: Arc::clone(&q),
            results: rx,
        };
        let k = |id| ThumbKey { id, bytes: 0 };
        w.enqueue(&[k(1), k(2), k(3)]);
        let mut g = q.0.lock().unwrap();
        // The worker pops from the end: the first key of the batch is served first.
        assert_eq!(g.reqs.pop(), Some(k(1)));
        assert_eq!(g.reqs.pop(), Some(k(2)));
        drop(g);
        // A later batch jumps ahead of what is left from the earlier one.
        w.enqueue(&[k(10)]);
        let mut g = q.0.lock().unwrap();
        assert_eq!(g.reqs.pop(), Some(k(10)));
        assert_eq!(g.reqs.pop(), Some(k(3)));
        drop(g);
        drop(w);
        assert!(q.0.lock().unwrap().closed);
    }
}
