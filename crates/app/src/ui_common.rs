//! Shared helpers for the window surfaces (toast, pin, history, settings, record HUDs).
//!
//! Everything that can be pure is pure and unit tested: placement math, debounce, LRU,
//! throttle, time/size formatting, thumbnail cover math. The few OS bits (async key poll,
//! no-activate style, folder picker) are small wrappers around the `windows` crate.
//!
//! This module is mounted from `toast.rs` with `#[path]` so `main.rs` does not need to change;
//! other files reach it as `crate::toast::ui_common`.

use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};
use stinkshot_core::{PxRect, Rgba};
use stinkshot_platform::Hwnd;

use crate::l10n::Lang;
use crate::state::Shared;
use crate::theme::{self, Palette};

// ---------------------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------------------

pub fn pal(shared: &Shared) -> &'static Palette {
    theme::palette(shared.dark)
}

pub fn accent(shared: &Shared) -> Color32 {
    theme::rgba(shared.accent)
}

pub fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Parse "#rrggbb" / "#rrggbbaa" (leading '#' optional). Independent of core so it can be
/// unit tested here.
pub fn parse_hex(s: &str) -> Option<[u8; 4]> {
    let t = s.trim().trim_start_matches('#');
    if !t.is_ascii() || (t.len() != 6 && t.len() != 8) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&t[i..i + 2], 16).ok();
    let a = if t.len() == 8 { byte(6)? } else { 255 };
    Some([byte(0)?, byte(2)?, byte(4)?, a])
}

pub fn hex_to_color(s: &str) -> Option<Color32> {
    parse_hex(s).map(theme::rgba)
}

/// "#rrggbb" (alpha dropped when opaque).
pub fn color_to_hex(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

pub fn rgba_to_color_image(img: &Rgba) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied([img.width as usize, img.height as usize], &img.data)
}

// ---------------------------------------------------------------------------------------
// Placement math (physical pixels)
// ---------------------------------------------------------------------------------------

pub fn px(logical: f32, scale: f32) -> i32 {
    (logical * scale).round() as i32
}

pub fn pts(physical: i32, scale: f32) -> f32 {
    physical as f32 / scale.max(0.1)
}

/// A work area + DPI scale pair (one monitor).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonArea {
    pub work: PxRect,
    pub scale: f32,
}

impl MonArea {
    pub const FALLBACK: MonArea = MonArea {
        work: PxRect::new(0, 0, 1920, 1040),
        scale: 1.0,
    };
}

/// Monitor under the cursor (work area + scale). Falls back to a 1080p area if the platform
/// layer reports nothing.
pub fn area_under_cursor() -> MonArea {
    let p = stinkshot_platform::input::cursor_pos();
    area_at(p)
}

pub fn area_at(p: stinkshot_core::PxPoint) -> MonArea {
    match stinkshot_platform::monitors::at_point(p) {
        Some(m) => MonArea {
            work: m.work,
            scale: if m.scale > 0.0 { m.scale } else { 1.0 },
        },
        None => stinkshot_platform::monitors::list()
            .into_iter()
            .find(|m| m.primary)
            .map(|m| MonArea {
                work: m.work,
                scale: if m.scale > 0.0 { m.scale } else { 1.0 },
            })
            .unwrap_or(MonArea::FALLBACK),
    }
}

/// MonArea of the monitor containing the center of `r`.
pub fn area_of_rect(r: PxRect) -> MonArea {
    area_at(stinkshot_core::PxPoint {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2,
    })
}

/// Clamp `r` (keeping its size when possible) so it lies inside `bounds`.
pub fn clamp_into(r: PxRect, bounds: PxRect) -> PxRect {
    let w = r.w.min(bounds.w);
    let h = r.h.min(bounds.h);
    let x = r.x.clamp(bounds.x, (bounds.right() - w).max(bounds.x));
    let y = r.y.clamp(bounds.y, (bounds.bottom() - h).max(bounds.y));
    PxRect::new(x, y, w, h)
}

/// Where a regular window (Settings, History, the tour) opens: centered on the monitor that
/// was under the cursor when it was asked for. Without a position Windows uses its default
/// spot near the top left of the primary monitor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub area: MonArea,
    /// The primary monitor's scale: winit creates the window there, and converts the
    /// position from points with it.
    pub create_scale: f32,
}

impl Placement {
    /// On the monitor under the cursor now.
    pub fn under_cursor() -> Self {
        let create_scale = stinkshot_platform::monitors::list()
            .into_iter()
            .find(|m| m.primary)
            .map_or(1.0, |m| m.scale);
        Self {
            area: area_under_cursor(),
            create_scale: create_scale.max(0.1),
        }
    }

    /// `want` (client points) shrunk to fit the work area with the title bar and a margin,
    /// never below `min`. A 1080p laptop at 150% has about 690 points of height to spare.
    pub fn fit(&self, want: Vec2, min: Vec2) -> Vec2 {
        const MARGIN: f32 = 24.0;
        const TITLE_BAR: f32 = 32.0;
        let s = self.area.scale.max(0.1);
        let room = Vec2::new(
            self.area.work.w as f32 / s - 2.0 * MARGIN,
            self.area.work.h as f32 / s - 2.0 * MARGIN - TITLE_BAR,
        );
        want.min(room).max(min).round()
    }

    /// Top-left for the viewport builder, in the primary monitor's points (see
    /// `create_scale`), that centers a client area of `inner` points on this monitor. A first
    /// guess that puts the window on the right monitor (the title bar is not counted);
    /// `center` corrects it.
    pub fn open_pos(&self, inner: Vec2) -> egui::Pos2 {
        let (w, h) = (px(inner.x, self.area.scale), px(inner.y, self.area.scale));
        let r = clamp_into(centered_in(self.area.work, w, h), self.area.work);
        egui::pos2(pts(r.x, self.create_scale), pts(r.y, self.create_scale))
    }

    /// The outer rect `outer` (physical px) centered on the work area, kept inside it.
    pub fn centered(&self, outer: PxRect) -> PxRect {
        clamp_into(
            centered_in(self.area.work, outer.w, outer.h),
            self.area.work,
        )
    }

    /// Center the created window, frame and title bar included, without resizing it.
    /// A move onto a monitor with another scale resizes the window (winit keeps its size in
    /// points), so it is centered again at the new size.
    pub fn center(&self, hwnd: Hwnd) {
        use stinkshot_platform::window_util as wu;
        for _ in 0..2 {
            let Some(r) = wu::get_rect(hwnd) else {
                return;
            };
            let c = self.centered(r);
            if (c.x, c.y) == (r.x, r.y) {
                return;
            }
            wu::move_to(hwnd, c.x, c.y);
        }
    }
}

pub fn centered_in(work: PxRect, w: i32, h: i32) -> PxRect {
    PxRect::new(work.x + (work.w - w) / 2, work.y + (work.h - h) / 2, w, h)
}

/// Toast slot: bottom-right of the work area, `margin` from the edges, stacked upward by
/// `stack_index` using a fixed `slot_h` pitch (`gap` between slots). The toast is bottom
/// aligned inside its slot so short message toasts line up with tall capture toasts.
pub fn toast_rect(
    work: PxRect,
    size: (i32, i32),
    slot_h: i32,
    stack_index: usize,
    margin: i32,
    gap: i32,
) -> PxRect {
    let (w, h) = size;
    let x = work.right() - margin - w;
    let bottom = work.bottom() - margin - stack_index as i32 * (slot_h + gap);
    let y = (bottom - h).max(work.y);
    PxRect::new(x.max(work.x), y, w, h)
}

/// HUD under the region (left aligned), above it when there is no room below, and inside the
/// region's bottom edge as a last resort.
pub fn hud_rect(region: PxRect, size: (i32, i32), work: PxRect, gap: i32) -> PxRect {
    let (w, h) = size;
    let x = region.x.clamp(work.x, (work.right() - w).max(work.x));
    let below = region.bottom() + gap;
    let y = if below + h <= work.bottom() {
        below
    } else if region.y - gap - h >= work.y {
        region.y - gap - h
    } else {
        (region.bottom() - gap - h).clamp(work.y, (work.bottom() - h).max(work.y))
    };
    PxRect::new(x, y, w, h)
}

// ---------------------------------------------------------------------------------------
// Debounce / throttle / LRU
// ---------------------------------------------------------------------------------------

/// Trailing-edge debouncer. `now` is passed in so it is testable.
#[derive(Debug)]
pub struct Debounce<T> {
    delay: Duration,
    pending: Option<(T, Instant)>,
}

impl<T> Debounce<T> {
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            pending: None,
        }
    }
    pub fn push(&mut self, value: T, now: Instant) {
        self.pending = Some((value, now));
    }
    /// The value, once `delay` has passed since the last push.
    pub fn poll(&mut self, now: Instant) -> Option<T> {
        match &self.pending {
            Some((_, at)) if now.duration_since(*at) >= self.delay => {
                self.pending.take().map(|(v, _)| v)
            }
            _ => None,
        }
    }
    #[cfg(test)]
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
    /// Time until `poll` would fire (for `request_repaint_after`).
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.pending
            .as_ref()
            .map(|(_, at)| self.delay.saturating_sub(now.duration_since(*at)))
    }
    pub fn cancel(&mut self) {
        self.pending = None;
    }
}

/// Small least-recently-used map. `get` and `insert` refresh recency; inserting beyond the
/// capacity evicts the stalest entry. O(n) eviction is fine for a few hundred textures.
#[derive(Debug)]
pub struct Lru<K, V> {
    cap: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
}

impl<K: Eq + Hash + Clone, V> Lru<K, V> {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            tick: 0,
            map: HashMap::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    #[allow(dead_code)] // std-style companion of `len`
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    #[cfg(test)]
    pub fn contains(&self, k: &K) -> bool {
        self.map.contains_key(k)
    }
    pub fn get(&mut self, k: &K) -> Option<&V> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|e| {
            e.1 = t;
            &e.0
        })
    }
    /// Returns the evicted entry, if any.
    pub fn insert(&mut self, k: K, v: V) -> Option<(K, V)> {
        self.tick += 1;
        self.map.insert(k, (v, self.tick));
        if self.map.len() <= self.cap {
            return None;
        }
        let stalest = self
            .map
            .iter()
            .min_by_key(|(_, (_, t))| *t)
            .map(|(k, _)| k.clone())?;
        self.map.remove(&stalest).map(|(v, _)| (stalest, v))
    }
}

// ---------------------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------------------

/// "00:42", or "1:02:03" past an hour.
pub fn fmt_clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// "00:03.2" (tenths, truncated).
pub fn fmt_tenths(d: Duration) -> String {
    let tenths = d.as_millis() / 100;
    let s = tenths / 10;
    format!("{:02}:{:02}.{}", s / 60, s % 60, tenths % 10)
}

/// "5.0 MB" ("5,0 MB" in Spanish), "512 B".
pub fn fmt_bytes(b: u64) -> String {
    fmt_bytes_in(b, crate::l10n::lang())
}

fn fmt_bytes_in(b: u64, lang: Lang) -> String {
    const KB: f64 = 1024.0;
    let f = b as f64;
    if f >= KB * KB * KB {
        format!("{} GB", fmt_one_decimal(f / (KB * KB * KB), lang))
    } else if f >= KB * KB {
        format!("{} MB", fmt_one_decimal(f / (KB * KB), lang))
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{b} B")
    }
}

/// `v` with one decimal, in the language's decimal separator ("2.5", "2,5").
pub fn fmt_one_decimal(v: f64, lang: Lang) -> String {
    let s = format!("{v:.1}");
    match number_marks(lang).1 {
        '.' => s,
        sep => s.replace('.', &sep.to_string()),
    }
}

/// (group separator, decimal separator, smallest number that gets grouped) per language.
/// Spanish groups from five digits ("6912", "12.345"), as CLDR and the RAE have it.
fn number_marks(lang: Lang) -> (char, char, u64) {
    match lang {
        Lang::Es => ('.', ',', 10_000),
        Lang::En | Lang::Pseudo => (',', '.', 1_000),
    }
}

/// A count with the language's digit grouping: "6,912" in English, "6912" / "12.345" in
/// Spanish. Not for pixel sizes (`fmt_dims`).
pub fn fmt_thousands(n: u64) -> String {
    fmt_thousands_in(n, crate::l10n::lang())
}

fn fmt_thousands_in(n: u64, lang: Lang) -> String {
    let (sep, _, from) = number_marks(lang);
    let s = n.to_string();
    if n < from {
        return s;
    }
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

/// "1600 × 1000": pixel sizes are never grouped, in any language.
pub fn fmt_dims(w: u32, h: u32) -> String {
    format!("{w} \u{d7} {h}")
}

/// "9:14 PM" (12-hour) or "21:14", with the language's AM/PM marks.
pub fn fmt_time(hour: u32, minute: u32, hour12: bool) -> String {
    if !hour12 {
        return format!("{hour}:{minute:02}");
    }
    let mark = if hour < 12 {
        crate::l10n::tr!("history.time.am")
    } else {
        crate::l10n::tr!("history.time.pm")
    };
    let h = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{h}:{minute:02} {mark}")
}

/// Abbreviated month name, 1-based ("Nov", "nov").
pub fn month_abbr(month: u32) -> &'static str {
    use crate::l10n::tr;
    match month {
        1 => tr!("history.month.1"),
        2 => tr!("history.month.2"),
        3 => tr!("history.month.3"),
        4 => tr!("history.month.4"),
        5 => tr!("history.month.5"),
        6 => tr!("history.month.6"),
        7 => tr!("history.month.7"),
        8 => tr!("history.month.8"),
        9 => tr!("history.month.9"),
        10 => tr!("history.month.10"),
        11 => tr!("history.month.11"),
        _ => tr!("history.month.12"),
    }
}

/// "Nov 20" / "20 nov", with the year when `year` is set ("Nov 20 2025", "20 nov 2025").
pub fn fmt_day_month(day: u32, month: u32, year: Option<i32>) -> String {
    use crate::l10n::tr;
    let m = month_abbr(month);
    match year {
        None => tr!("history.date.month_day", month = m, day = day),
        Some(y) => tr!(
            "history.date.month_day_year",
            month = m,
            day = day,
            year = y
        ),
    }
}

// ---------------------------------------------------------------------------------------
// Image math
// ---------------------------------------------------------------------------------------

/// UV rect that makes an image of `img` pixels fill a `bx` x `by` box without distortion
/// ("object-fit: cover"), centered horizontally and aligned to the top vertically so tall
/// scrolling captures show their beginning. Returns (u0, v0, u1, v1).
pub fn cover_uv(img: (f32, f32), bx: f32, by: f32) -> (f32, f32, f32, f32) {
    let (iw, ih) = img;
    if iw <= 0.0 || ih <= 0.0 || bx <= 0.0 || by <= 0.0 {
        return (0.0, 0.0, 1.0, 1.0);
    }
    let img_aspect = iw / ih;
    let box_aspect = bx / by;
    if img_aspect > box_aspect {
        let vis = box_aspect / img_aspect;
        let u0 = (1.0 - vis) / 2.0;
        (u0, 0.0, u0 + vis, 1.0)
    } else {
        let vis = img_aspect / box_aspect;
        (0.0, 0.0, 1.0, vis)
    }
}

/// Size that fits `(w, h)` into `max` x `max` while keeping aspect; unchanged when it fits.
pub fn fit_texture_size(w: u32, h: u32, max: u32) -> (u32, u32) {
    let max = max.max(1);
    if w <= max && h <= max {
        return (w, h);
    }
    let s = (max as f64 / w as f64).min(max as f64 / h as f64);
    (
        ((w as f64 * s).floor() as u32).clamp(1, max),
        ((h as f64 * s).floor() as u32).clamp(1, max),
    )
}

/// Largest rect with the aspect of `(iw, ih)` that fits inside `bounds`, centered.
pub fn contain_rect(bounds: Rect, iw: f32, ih: f32) -> Rect {
    if iw <= 0.0 || ih <= 0.0 {
        return bounds;
    }
    let s = (bounds.width() / iw).min(bounds.height() / ih);
    Rect::from_center_size(bounds.center(), Vec2::new(iw * s, ih * s))
}

// ---------------------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------------------

/// Proportional font at exactly `size` points, for fixed-size surfaces (toast, pinned image).
pub fn font_exact(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Proportional font at `size` points, scaled by the Windows Text size setting.
pub fn font(size: f32) -> FontId {
    FontId::proportional(size * crate::theme::text_scale_now())
}

/// One line of `text`, cut with an ellipsis where it would pass `max_w`.
pub fn one_line(
    painter: &egui::Painter,
    text: impl Into<String>,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let format = egui::TextFormat::simple(font, color);
    one_line_job(
        painter,
        egui::text::LayoutJob::single_section(text.into(), format),
        max_w,
    )
}

/// `one_line` for text in more than one style.
pub fn one_line_job(
    painter: &egui::Painter,
    mut job: egui::text::LayoutJob,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    job.wrap = egui::text::TextWrapping {
        max_width: max_w.max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
    painter.layout_job(job)
}

/// Selects all of the text field `id`, which holds `text`. Call before the field draws.
pub fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(0),
        CCursor::new(text.chars().count()),
    )));
    state.store(ctx, id);
}

/// Scrolls the enclosing scroll area to the widget Tab just moved focus to. Call at the end
/// of the area's content: egui moves focus to widgets below the edge without showing them.
pub fn follow_focus(ui: &Ui) {
    let ctx = ui.ctx();
    let id = ui.scope_id().with("follow_focus");
    let now = ctx.memory(|m| m.focused());
    let before = ctx.data(|d| d.get_temp::<Option<egui::Id>>(id)).flatten();
    if now == before {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, now));
    // Not for a click: what was clicked is on screen, and a page must not jump under it.
    if ctx.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
        return;
    }
    if let Some(r) = now.and_then(|f| ctx.read_response(f))
        && r.layer_id == ui.layer_id()
        && ui.min_rect().x_range().contains(r.rect.center().x)
        && ui.min_rect().y_range().contains(r.rect.center().y)
        && !ui.clip_rect().contains_rect(r.rect)
    {
        ui.scroll_to_rect(r.rect.expand(12.0), None);
        ctx.request_repaint();
    }
}

/// `c` without its accent, for searches: "configuracion" finds "Configuración". Lowercase
/// Latin letters; anything else comes back unchanged.
pub fn unaccent(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnKind {
    Neutral,
    Accent,
    Danger,
}

/// Button drawn into an exact rect (toast grids, HUD rows) so layouts are deterministic.
/// Same look as `theme::widgets::button` / `accent_button`: 6 px radius, control fill.
#[allow(clippy::too_many_arguments)]
pub fn rect_button(
    ui: &mut Ui,
    id: impl Hash + std::fmt::Debug,
    rect: Rect,
    text: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    accent: Color32,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(rect, ui.scope_id().with(id), sense);
    crate::a11y::describe(&resp, egui::accesskit::Role::Button, text, None);
    let dark = p.text == theme::DARK.text;
    let hover_t = ui.ctx().animate_bool_with_time(
        resp.id.with("stinkshot.hover"),
        enabled && resp.hovered(),
        0.1,
    );
    let pressed = enabled && resp.is_pointer_button_down_on();
    let (mut fill, text_col, stroke) = match kind {
        BtnKind::Neutral => (
            p.control,
            if enabled { p.text } else { p.text_tertiary },
            Stroke::new(1.0, theme::control_stroke(dark)),
        ),
        BtnKind::Accent => (accent, p.on_accent, Stroke::NONE),
        BtnKind::Danger => (p.danger, theme::on_danger(dark), Stroke::NONE),
    };
    // Hover lightens on dark and darkens on light (lightening #fbfbfb was invisible).
    let toward = if dark || kind != BtnKind::Neutral {
        Color32::WHITE
    } else {
        Color32::BLACK
    };
    if !enabled {
        fill = fill.gamma_multiply(0.6);
    } else if pressed {
        fill = fill.lerp_to_gamma(Color32::BLACK, 0.12);
    } else {
        fill = fill.lerp_to_gamma(toward, (if dark { 0.08 } else { 0.04 }) * hover_t);
    }
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), fill);
    if stroke != Stroke::NONE {
        painter.rect_stroke(rect, CornerRadius::same(6), stroke, StrokeKind::Inside);
    }
    // Filled (accent / danger) buttons are semibold like the design's primary buttons.
    let text_font = |size: f32| {
        if kind == BtnKind::Neutral {
            font(size)
        } else {
            theme::semibold(size)
        }
    };
    // Longer (translated) labels shrink to fit instead of running past the edges.
    let avail = (rect.width() - 12.0).max(1.0);
    let mut galley = painter.layout_no_wrap(text.to_owned(), text_font(13.0), text_col);
    if galley.size().x > avail {
        let size = (13.0 * avail / galley.size().x).max(10.0);
        galley = painter.layout_no_wrap(text.to_owned(), text_font(size), text_col);
    }
    painter.galley(rect.center() - galley.size() / 2.0, galley, text_col);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Run `add` inside a fresh top-level Ui covering the whole viewport, after filling it with
/// `fill`. The surfaces use this instead of panels so layout is fully manual and works with
/// any viewport size.
pub fn root_ui(ctx: &egui::Context, fill: Color32, add: impl FnOnce(&mut Ui, Rect)) {
    let rect = ctx.content_rect();
    let mut ui = Ui::new(
        ctx.clone(),
        egui::Id::unique("stinkshot_root_ui"),
        egui::UiBuilder::new().max_rect(rect),
    );
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::ZERO, fill);
    }
    add(&mut ui, rect);
}

/// The content layer's top and left hairlines (with the rounded top-left corner of
/// `radius`), snapped to physical pixel centres and one physical pixel wide so they stay
/// crisp at 125 / 150 / 200 % instead of smearing across two pixel rows.
pub fn layer_edges(ui: &Ui, layer: Rect, radius: f32, color: Color32) {
    let painter = ui.painter();
    let w = 1.0 / painter.pixels_per_point();
    let y = painter.round_to_pixel_center(layer.top());
    let x = painter.round_to_pixel_center(layer.left());
    painter.hline(
        (layer.left() + radius)..=layer.right(),
        y,
        Stroke::new(w, color),
    );
    painter.vline(
        x,
        (layer.top() + radius)..=layer.bottom(),
        Stroke::new(w, color),
    );
    // Quarter arc joining the two edges along the layer's rounded corner.
    let c = egui::pos2(x + radius, y + radius);
    let pts: Vec<egui::Pos2> = (0..=8)
        .map(|i| {
            let a = std::f32::consts::PI + std::f32::consts::FRAC_PI_2 * i as f32 / 8.0;
            egui::pos2(c.x + radius * a.cos(), c.y + radius * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(pts, Stroke::new(w, color)));
}

/// Width of a sidebar that is `base` points wide at 100% Text size: larger text makes it
/// wider, so its labels are not cut short, up to a third of the window.
pub fn sidebar_width(base: f32, window: f32) -> f32 {
    let more = (crate::theme::text_scale_now() - 1.0).max(0.0);
    (base * (1.0 + 0.6 * more)).min(window / 3.0).max(base)
}

/// Height of the link row at the bottom of the History and Settings sidebars.
pub const SIDEBAR_LINK_H: f32 = 36.0;

/// Rect of the cross-window link row at the bottom of a sidebar (History <-> Settings).
/// Both windows use this so the link sits in the same place in each.
pub fn sidebar_link_rect(sidebar: Rect) -> Rect {
    Rect::from_min_size(
        egui::pos2(
            sidebar.left() + 12.0,
            sidebar.bottom() - 12.0 - SIDEBAR_LINK_H,
        ),
        egui::vec2(sidebar.width() - 24.0, SIDEBAR_LINK_H),
    )
}

/// Top of the area the link row and its hairline take (content above must end here).
pub fn sidebar_link_top(sidebar: Rect) -> f32 {
    sidebar_link_rect(sidebar).top() - 9.0
}

/// Cross-window link at the bottom of a sidebar: hairline above, icon, label and the
/// keyboard shortcut right-aligned, hover wash like the nav rows. Returns the response
/// (tooltip included); the caller acts on `clicked()`.
pub fn sidebar_link(
    ui: &mut Ui,
    sidebar: Rect,
    icon: theme::Icon,
    label: &str,
    shortcut: &str,
    tooltip: &str,
    dark: bool,
) -> egui::Response {
    let p = theme::palette(dark);
    let r = sidebar_link_rect(sidebar);
    let painter = ui.painter().clone();
    let y = painter.round_to_pixel_center(r.top() - 5.0);
    painter.hline(
        r.left()..=r.right(),
        y,
        Stroke::new(1.0 / painter.pixels_per_point(), p.stroke),
    );
    let resp = ui.interact(
        r,
        ui.scope_id().with(("sidebar_link", label)),
        Sense::click(),
    );
    crate::a11y::describe(&resp, egui::accesskit::Role::Link, label, None);
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    if t > 0.0 {
        let wash = if dark {
            Color32::from_white_alpha((10.0 * t).round() as u8)
        } else {
            Color32::from_black_alpha((8.0 * t).round() as u8)
        };
        painter.rect_filled(r, CornerRadius::same(6), wash);
    }
    if resp.is_pointer_button_down_on() {
        let press = if dark {
            Color32::from_white_alpha(6)
        } else {
            Color32::from_black_alpha(6)
        };
        painter.rect_filled(r, CornerRadius::same(6), press);
    }
    theme::widgets::paint_icon(
        &painter,
        Rect::from_center_size(
            egui::pos2(r.left() + 20.0, r.center().y),
            egui::vec2(16.0, 16.0),
        ),
        icon,
        p.text_secondary,
    );
    // Long (translated) labels drop the shortcut hint first, then cut off with an ellipsis.
    let label_x = r.left() + 38.0;
    let short = painter.layout_no_wrap(shortcut.to_owned(), font(12.0), p.text_tertiary);
    let full_w = r.right() - 10.0 - label_x;
    let label_w = painter
        .layout_no_wrap(label.to_owned(), font(13.0), p.text)
        .size()
        .x;
    let show_short = label_w + 8.0 + short.size().x <= full_w;
    let max_w = if show_short {
        full_w - 8.0 - short.size().x
    } else {
        full_w
    };
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font(13.0), p.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = painter.layout_job(job);
    painter.galley(
        egui::pos2(label_x, r.center().y - galley.size().y / 2.0),
        galley,
        p.text,
    );
    if show_short {
        painter.galley(
            egui::pos2(
                r.right() - 10.0 - short.size().x,
                r.center().y - short.size().y / 2.0,
            ),
            short,
            p.text_tertiary,
        );
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tooltip)
}

/// Paint a 1px hairline card border + fill (used for cards inside windows).
pub fn card(ui: &Ui, rect: Rect, radius: u8, fill: Color32, stroke: Color32) {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
}

/// Points a list moves per line of the Windows "lines to scroll" wheel setting: three lines
/// (the default) come to about what browsers and Explorer move per notch.
const WHEEL_LINE_PT: f32 = 34.0;
/// What egui moves per notch on its own (`InputOptions::line_scroll_speed`).
const EGUI_NOTCH_PT: f32 = 40.0;

/// The Windows wheel setting: lines per notch, or a page at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelStep {
    Lines(u32),
    /// Only Windows has this setting, so nothing builds it elsewhere.
    #[cfg_attr(not(windows), allow(dead_code))]
    Page,
}

impl WheelStep {
    /// The user's setting (Settings > Mouse > Lines to scroll at a time). Three lines where
    /// it cannot be read, and in tests so they do not depend on the machine.
    pub fn system() -> Self {
        #[cfg(all(windows, not(test)))]
        {
            use windows::Win32::UI::WindowsAndMessaging::{
                SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
            };
            let mut lines = 3u32;
            // SAFETY: `lines` is a live u32, which is what this query writes.
            let ok = unsafe {
                SystemParametersInfoW(
                    SPI_GETWHEELSCROLLLINES,
                    0,
                    Some(&mut lines as *mut u32 as *mut _),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            };
            match (ok.is_ok(), lines) {
                (false, _) => Self::Lines(3),
                // WHEEL_PAGESCROLL
                (true, u32::MAX) => Self::Page,
                (true, n) => Self::Lines(n),
            }
        }
        #[cfg(not(all(windows, not(test))))]
        Self::Lines(3)
    }

    /// Points one notch moves a list `page_h` tall: never more than most of a page, so a
    /// short list keeps some of what was on screen.
    pub fn notch_points(self, page_h: f32) -> f32 {
        let page = (page_h * 0.8).max(EGUI_NOTCH_PT);
        match self {
            Self::Lines(n) => (n as f32 * WHEEL_LINE_PT).min(page),
            Self::Page => page,
        }
    }
}

/// For `ScrollArea::wheel_scroll_multiplier`: makes one wheel notch move a list `page_h`
/// tall by the Windows wheel setting. egui's own 40 points crawl through tall rows.
pub fn wheel_multiplier(page_h: f32) -> Vec2 {
    Vec2::splat(WheelStep::system().notch_points(page_h) / EGUI_NOTCH_PT)
}

/// Wheel notches from a raw egui mouse wheel event (lines = 1 notch, points ~ 50 px/notch).
pub fn wheel_notches(unit: egui::MouseWheelUnit, delta_y: f32) -> f32 {
    match unit {
        egui::MouseWheelUnit::Line => delta_y,
        egui::MouseWheelUnit::Point => delta_y / 50.0,
        egui::MouseWheelUnit::Page => delta_y * 10.0,
    }
}

/// Sum of vertical wheel notches this frame and whether Ctrl was held. Reads the raw
/// events because egui turns Ctrl+wheel into a zoom gesture and removes it from the
/// smooth scroll delta.
pub fn frame_wheel(ctx: &egui::Context) -> (f32, bool) {
    ctx.input(|i| {
        let mut n = 0.0;
        let mut ctrl = i.modifiers.ctrl;
        for e in &i.raw.events {
            if let egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } = e
            {
                n += wheel_notches(*unit, delta.y);
                ctrl |= modifiers.ctrl;
            }
        }
        (n, ctrl)
    })
}

// ---------------------------------------------------------------------------------------
// Files dropped on a window
// ---------------------------------------------------------------------------------------

/// Most files one drop opens.
const MAX_DROPPED: usize = 10;

/// The files dropped on this window in this frame.
pub fn dropped_files(ctx: &egui::Context) -> Vec<std::path::PathBuf> {
    ctx.input(|i| {
        let files = i.raw.dropped_files.iter().map(|f| f.path().to_path_buf());
        files
            .filter(|f| f.is_absolute())
            .take(MAX_DROPPED)
            .collect()
    })
}

/// Files are being dragged over this window.
pub fn files_over(ctx: &egui::Context) -> bool {
    ctx.input(|i| !i.raw.hovered_files.is_empty())
}

/// Cover the window while files are dragged over it, saying what a drop does.
pub fn drop_veil(ctx: &egui::Context, text: &str, shared: &crate::state::Shared) {
    let p = pal(shared);
    let accent = accent(shared);
    let r = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("drop_veil"),
    ));
    painter.rect_filled(r, 0.0, p.bg.gamma_multiply(0.86));
    painter.rect_stroke(
        r.shrink(12.0),
        egui::CornerRadius::same(10),
        egui::Stroke::new(2.0, accent),
        egui::StrokeKind::Inside,
    );
    painter.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        text,
        crate::theme::semibold(18.0),
        p.text,
    );
}

// ---------------------------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------------------------

/// Spawn a named worker; failure to spawn is logged and reported as `false`.
pub fn spawn_worker(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name(name.to_string()).spawn(f) {
        Ok(_) => true,
        Err(e) => {
            log::error!("could not start worker {name}: {e}");
            false
        }
    }
}

// ---------------------------------------------------------------------------------------
// Windows glue
// ---------------------------------------------------------------------------------------

#[cfg(windows)]
mod sys {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOACTIVATE,
    };

    pub fn key_down(vk: u16) -> bool {
        // High bit set = currently down.
        unsafe { (GetAsyncKeyState(vk as i32) as u16) & 0x8000 != 0 }
    }

    pub fn set_no_activate(hwnd: isize, on: bool) {
        let h = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let cur = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let flag = WS_EX_NOACTIVATE.0 as isize;
            let new = if on { cur | flag } else { cur & !flag };
            if new != cur {
                SetWindowLongPtrW(h, GWL_EXSTYLE, new);
            }
        }
    }

    pub fn pick_folder(
        owner: Option<isize>,
        start: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        };
        use windows::Win32::UI::Shell::{
            FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
            SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
        };
        use windows::core::HSTRING;

        unsafe {
            let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let inited = init.is_ok();
            let result = (|| -> windows::core::Result<Option<std::path::PathBuf>> {
                let dlg: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                let opts = dlg.GetOptions()?;
                dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
                if let Some(dir) = start.filter(|d| d.is_dir())
                    && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                        &HSTRING::from(dir.as_os_str()),
                        None,
                    )
                {
                    let _ = dlg.SetFolder(&item);
                }
                let owner = owner.map(|h| HWND(h as *mut core::ffi::c_void));
                if dlg.Show(owner).is_err() {
                    // Cancelled (HRESULT_FROM_WIN32(ERROR_CANCELLED)) or failed to show.
                    return Ok(None);
                }
                let item = dlg.GetResult()?;
                let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = name.to_string().ok().map(std::path::PathBuf::from);
                CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
                Ok(path)
            })();
            if inited {
                CoUninitialize();
            }
            match result {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("folder picker failed: {e}");
                    None
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn key_down(_vk: u16) -> bool {
        false
    }
    pub fn set_no_activate(_hwnd: isize, _on: bool) {}
    pub fn pick_folder(
        _owner: Option<isize>,
        _start: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        None
    }
}

pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SNAPSHOT: u16 = 0x2C;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;

/// Physical key state independent of window focus.
pub fn async_key_down(vk: u16) -> bool {
    sys::key_down(vk)
}

/// WS_EX_NOACTIVATE: clicking the window never takes focus from the app being captured.
pub fn set_no_activate(hwnd: Hwnd, on: bool) {
    sys::set_no_activate(hwnd, on);
}

/// Blocking native folder picker. Call from a worker thread, never from the UI thread.
pub fn pick_folder(owner: Option<Hwnd>, start: Option<&std::path::Path>) -> Option<PathBuf> {
    sys::pick_folder(owner, start)
}

/// Apply the common "HUD style" window flags: topmost, tool window (no taskbar / Alt+Tab),
/// optional exclusion from capture, optional no-activate, and an exact physical rect.
pub fn apply_hud_style(hwnd: Hwnd, rect: PxRect, exclude_capture: bool, no_activate: bool) {
    use stinkshot_platform::window_util as wu;
    wu::set_tool_window(hwnd, true);
    wu::set_topmost(hwnd, true);
    if exclude_capture {
        wu::exclude_from_capture(hwnd, true);
    }
    if no_activate {
        set_no_activate(hwnd, true);
    }
    wu::set_rect(hwnd, rect);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_centers_on_its_monitor() {
        // A 150% monitor to the left of the primary one, taskbar at the bottom.
        let place = Placement {
            area: MonArea {
                work: PxRect::new(-2560, 0, 2560, 1380),
                scale: 1.5,
            },
            create_scale: 1.5,
        };
        // 560 x 450 pt is 840 x 675 px, centered in the work area.
        let p = place.open_pos(Vec2::new(560.0, 450.0));
        assert_eq!((px(p.x, 1.5), px(p.y, 1.5)), (-2560 + 860, 352));
        // A 100% primary: winit converts the position with its scale, so the same physical
        // spot is given in its points.
        let mixed = Placement {
            create_scale: 1.0,
            ..place
        };
        let p = mixed.open_pos(Vec2::new(560.0, 450.0));
        assert_eq!((p.x, p.y), (-1700.0, 352.0));
        // The created window (frame and title bar included) is centered as a whole.
        let outer = PxRect::new(-1700, 352, 856, 720);
        assert_eq!(place.centered(outer), PxRect::new(-1708, 330, 856, 720));
        // Larger than the work area: kept on the monitor, top-left in.
        let big = place.centered(PxRect::new(0, 0, 3000, 1600));
        assert_eq!((big.x, big.y), (-2560, 0));
        // 1920 x 1032 work area at 150% is 1280 x 688 pt: Settings shrinks to fit.
        let laptop = Placement {
            area: MonArea {
                work: PxRect::new(0, 0, 1920, 1032),
                scale: 1.5,
            },
            create_scale: 1.5,
        };
        let min = Vec2::new(760.0, 520.0);
        assert_eq!(
            laptop.fit(Vec2::new(1040.0, 760.0), min),
            Vec2::new(1040.0, 608.0)
        );
        // Already fits: unchanged.
        let small = Vec2::new(560.0, 450.0);
        assert_eq!(laptop.fit(small, Vec2::new(400.0, 300.0)), small);
        // Room to spare: the size asked for.
        assert_eq!(
            place.fit(Vec2::new(1040.0, 760.0), min),
            Vec2::new(1040.0, 760.0)
        );
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(parse_hex("#7fd36a"), Some([0x7f, 0xd3, 0x6a, 255]));
        assert_eq!(parse_hex("7FD36A80"), Some([0x7f, 0xd3, 0x6a, 0x80]));
        assert_eq!(parse_hex("#zzz"), None);
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("#ééé"), None);
        let c = hex_to_color("#ff8a3d").unwrap();
        assert_eq!(color_to_hex(c), "#ff8a3d");
    }

    #[test]
    fn toast_stacks_upward_in_work_area() {
        let work = PxRect::new(0, 0, 1920, 1040);
        let a = toast_rect(work, (400, 140), 140, 0, 16, 10);
        assert_eq!((a.x, a.y), (1920 - 16 - 400, 1040 - 16 - 140));
        let b = toast_rect(work, (400, 140), 140, 1, 16, 10);
        assert_eq!(b.y, a.y - 150);
        // Short message toast is bottom aligned in the same slot.
        let m = toast_rect(work, (400, 80), 140, 0, 16, 10);
        assert_eq!(m.bottom(), a.bottom());
        // Never leaves the top of the work area.
        let far = toast_rect(work, (400, 140), 140, 50, 16, 10);
        assert_eq!(far.y, 0);
    }

    #[test]
    fn toast_respects_offset_work_area() {
        // Secondary monitor to the left with a taskbar on top.
        let work = PxRect::new(-1920, 40, 1920, 1040);
        let r = toast_rect(work, (400, 140), 140, 0, 16, 10);
        assert_eq!(r.right(), 0 - 16);
        assert_eq!(r.bottom(), 40 + 1040 - 16);
    }

    #[test]
    fn hud_below_then_above_then_inside() {
        let work = PxRect::new(0, 0, 1920, 1040);
        let below = hud_rect(PxRect::new(100, 100, 500, 300), (370, 70), work, 12);
        assert_eq!((below.x, below.y), (100, 412));
        let above = hud_rect(PxRect::new(100, 700, 500, 300), (370, 70), work, 12);
        assert_eq!(above.y, 700 - 12 - 70);
        let inside = hud_rect(PxRect::new(0, 0, 1920, 1040), (370, 70), work, 12);
        assert_eq!(inside.bottom(), 1040 - 12);
        // Right edge clamp.
        let clamped = hud_rect(PxRect::new(1800, 100, 100, 100), (370, 70), work, 12);
        assert_eq!(clamped.right(), 1920);
    }

    #[test]
    fn clamp_into_keeps_size() {
        let b = PxRect::new(0, 0, 1000, 800);
        assert_eq!(
            clamp_into(PxRect::new(900, 700, 300, 300), b),
            PxRect::new(700, 500, 300, 300)
        );
        assert_eq!(
            clamp_into(PxRect::new(-50, -50, 100, 100), b),
            PxRect::new(0, 0, 100, 100)
        );
        assert_eq!(clamp_into(PxRect::new(0, 0, 2000, 100), b).w, 1000);
    }

    #[test]
    fn debounce_fires_once_after_delay() {
        let t0 = Instant::now();
        let mut d = Debounce::new(Duration::from_millis(150));
        d.push("a".to_string(), t0);
        assert_eq!(d.poll(t0 + Duration::from_millis(100)), None);
        // A newer push restarts the timer.
        d.push("ab".to_string(), t0 + Duration::from_millis(120));
        assert_eq!(d.poll(t0 + Duration::from_millis(200)), None);
        assert_eq!(
            d.remaining(t0 + Duration::from_millis(200)),
            Some(Duration::from_millis(70))
        );
        assert_eq!(
            d.poll(t0 + Duration::from_millis(271)),
            Some("ab".to_string())
        );
        assert_eq!(d.poll(t0 + Duration::from_secs(5)), None);
        assert!(!d.is_pending());
    }

    #[test]
    fn lru_evicts_least_recent() {
        let mut l: Lru<u32, &str> = Lru::new(2);
        assert!(l.insert(1, "a").is_none());
        assert!(l.insert(2, "b").is_none());
        assert_eq!(l.get(&1), Some(&"a")); // 1 is now fresher than 2
        let evicted = l.insert(3, "c");
        assert_eq!(evicted, Some((2, "b")));
        assert!(l.contains(&1) && l.contains(&3) && !l.contains(&2));
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn lru_overwrite_does_not_grow() {
        let mut l: Lru<u32, u32> = Lru::new(2);
        l.insert(1, 1);
        l.insert(1, 2);
        l.insert(2, 3);
        assert_eq!(l.len(), 2);
        assert_eq!(l.get(&1), Some(&2));
    }

    #[test]
    fn time_formats() {
        assert_eq!(fmt_clock(Duration::from_secs(42)), "00:42");
        assert_eq!(fmt_clock(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(fmt_tenths(Duration::from_millis(3250)), "00:03.2");
        assert_eq!(fmt_tenths(Duration::from_millis(61_990)), "01:01.9");
        assert_eq!(fmt_tenths(Duration::ZERO), "00:00.0");
    }

    #[test]
    fn size_formats() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2 KB");
        assert_eq!(fmt_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(fmt_bytes(2_254_857_831), "2.1 GB");
        assert_eq!(fmt_thousands_in(6912, Lang::En), "6,912");
        assert_eq!(fmt_thousands_in(12, Lang::En), "12");
        assert_eq!(fmt_thousands_in(1_000_000, Lang::En), "1,000,000");
        assert_eq!(fmt_dims(1280, 6912), "1280 \u{d7} 6912");
        assert_eq!(fmt_dims(1600, 1000), "1600 \u{d7} 1000");
    }

    #[test]
    fn spanish_numbers() {
        assert_eq!(fmt_thousands_in(6912, Lang::Es), "6912");
        assert_eq!(fmt_thousands_in(12_345, Lang::Es), "12.345");
        assert_eq!(fmt_thousands_in(1_000_000, Lang::Es), "1.000.000");
        assert_eq!(fmt_bytes_in(5 * 1024 * 1024, Lang::Es), "5,0 MB");
        assert_eq!(fmt_bytes_in(2_254_857_831, Lang::Es), "2,1 GB");
        assert_eq!(fmt_bytes_in(5 * 1024 * 1024, Lang::En), "5.0 MB");
        assert_eq!(fmt_one_decimal(2.5, Lang::Es), "2,5");
    }

    #[test]
    fn times_and_dates() {
        assert_eq!(fmt_time(9, 14, false), "9:14");
        assert_eq!(fmt_time(21, 4, false), "21:04");
        assert_eq!(fmt_time(9, 14, true), "9:14 AM");
        assert_eq!(fmt_time(21, 4, true), "9:04 PM");
        assert_eq!(fmt_time(0, 30, true), "12:30 AM");
        assert_eq!(fmt_time(12, 0, true), "12:00 PM");
        assert_eq!(fmt_day_month(20, 11, None), "Nov 20");
        assert_eq!(fmt_day_month(3, 1, Some(2025)), "Jan 3 2025");
    }

    #[test]
    fn cover_uv_crops_wide_and_tall() {
        // Wide image in a squarer box: crop left/right equally.
        let (u0, v0, u1, v1) = cover_uv((200.0, 100.0), 100.0, 100.0);
        assert!((u0 - 0.25).abs() < 1e-6 && (u1 - 0.75).abs() < 1e-6 && v0 == 0.0 && v1 == 1.0);
        // Tall image: keep the top.
        let (u0, v0, u1, v1) = cover_uv((100.0, 400.0), 100.0, 100.0);
        assert!(u0 == 0.0 && u1 == 1.0 && v0 == 0.0 && (v1 - 0.25).abs() < 1e-6);
        // Same aspect: whole image.
        assert_eq!(cover_uv((50.0, 25.0), 100.0, 50.0), (0.0, 0.0, 1.0, 1.0));
        // Degenerate input is safe.
        assert_eq!(cover_uv((0.0, 0.0), 10.0, 10.0), (0.0, 0.0, 1.0, 1.0));
    }

    #[test]
    fn texture_fit() {
        assert_eq!(fit_texture_size(800, 600, 2048), (800, 600));
        let (w, h) = fit_texture_size(1280, 30000, 8192);
        assert!(w <= 8192 && h <= 8192 && h == 8192);
        assert_eq!(w, (1280.0 * 8192.0 / 30000.0_f64).floor() as u32);
    }

    #[test]
    fn contain_rect_letterboxes() {
        let b = Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(400.0, 200.0));
        let r = contain_rect(b, 100.0, 100.0);
        assert_eq!(r.size(), Vec2::new(200.0, 200.0));
        assert_eq!(r.center(), b.center());
    }

    #[test]
    fn wheel_units() {
        assert_eq!(wheel_notches(egui::MouseWheelUnit::Line, 2.0), 2.0);
        // The default three lines: about 100 points, 2.55 of egui's notches.
        assert_eq!(WheelStep::Lines(3).notch_points(700.0), 102.0);
        assert_eq!(wheel_multiplier(700.0), Vec2::splat(2.55));
        // Zero lines turns the wheel off, as Windows documents it.
        assert_eq!(WheelStep::Lines(0).notch_points(700.0), 0.0);
        // A short list never jumps past what was on screen; a page keeps a little overlap.
        assert_eq!(WheelStep::Lines(3).notch_points(100.0), 80.0);
        assert_eq!(WheelStep::Lines(100).notch_points(500.0), 400.0);
        assert_eq!(WheelStep::Page.notch_points(500.0), 400.0);
        assert_eq!(wheel_notches(egui::MouseWheelUnit::Point, 100.0), 2.0);
        assert_eq!(wheel_notches(egui::MouseWheelUnit::Page, 1.0), 10.0);
    }
}
