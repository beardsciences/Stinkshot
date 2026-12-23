//! Settings window (docs/design/Settings.dc.html). Sections: General, Hotkeys, Capture,
//! Editor, Recording, History, Privacy, Help (`help.rs`), About. Edits `shared.config` in
//! place and sets `shared.config_dirty = true`; the shell persists and applies. Hotkey
//! fields capture the next key combo when clicked and show conflicts reported by the shell.
//! About holds the update check (toggle, status, Update Now); Privacy mirrors its toggle
//! next to the other privacy switch.
//!
//! Dirty tracking: the config is compared with a copy taken at the start of the frame. A
//! change made while the pointer is held (slider drags, colour pickers) is flushed when the
//! pointer is released, so the shell saves once per gesture instead of once per frame. Text
//! fields commit on Enter or focus loss.

#[path = "ui_hotkey.rs"]
pub mod ui_hotkey;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, UiBuilder,
    pos2, vec2,
};
use stinkshot_core::config::{Config, Hotkeys};
use stinkshot_core::image::ImageFormat;
use stinkshot_history::Stats;
use stinkshot_platform::snip::SnipChord;
use stinkshot_platform::{Hwnd, clipboard, snip, system};

use self::ui_hotkey::{Captured, display, same_combo};
use crate::hotkeys::SnipStatus;
use crate::l10n::{self, tr};
use crate::settings_search as search;
use crate::state::{Command, Shared, Surface, SurfaceStatus};
use crate::theme::{self, Icon, widgets};
use crate::toast::ui_common as uc;

const NAV_W: f32 = 220.0;
const CONTENT_MAX_W: f32 = 760.0;
const REPO_URL: &str = "https://code.mccullough.dev/christian/stinkshot";
/// Windows Settings > Time & language > Language & region, where text recognition is added.
pub(crate) const LANGUAGE_SETTINGS_URI: &str = "ms-settings:regionlanguage";
/// Opens the Windows page that lists what starts with Windows.
const STARTUP_APPS_URI: &str = "ms-settings:startupapps";

/// Open a page of Windows Settings.
fn open_windows_settings(uri: &str) {
    if let Err(e) = system::open_path(std::path::Path::new(uri)) {
        log::warn!("open {uri}: {e:#}");
    }
}
const ISSUES_URL: &str = "https://code.mccullough.dev/christian/stinkshot/issues";
const DEFAULT_ACCENTS: [&str; 4] = ["#7fd36a", "#4cc2ff", "#ffb454", "#c49cff"];

/// A page of the Settings window (`Command::OpenSettingsAt` opens one directly).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    Hotkeys,
    Capture,
    Editor,
    Recording,
    History,
    Privacy,
    Help,
    About,
}

impl Section {
    /// Page by its English name, any case ("help", "About"), for `stinkshot settings --page`.
    pub fn from_name(name: &str) -> Option<Section> {
        SECTIONS
            .iter()
            .find(|(_, k)| {
                k.strip_prefix("settings.nav.")
                    .is_some_and(|n| n.eq_ignore_ascii_case(name.trim()))
            })
            .map(|(s, _)| *s)
    }
}

/// Pages and their name keys (looked up when drawn; the key doubles as a stable id).
const SECTIONS: [(Section, &str); 9] = [
    (Section::General, "settings.nav.general"),
    (Section::Hotkeys, "settings.nav.hotkeys"),
    (Section::Capture, "settings.nav.capture"),
    (Section::Editor, "settings.nav.editor"),
    (Section::Recording, "settings.nav.recording"),
    (Section::History, "settings.nav.history"),
    (Section::Privacy, "settings.nav.privacy"),
    (Section::Help, "settings.nav.help"),
    (Section::About, "settings.nav.about"),
];

/// Synonym keys searched along with each page's name (Help is not searched: it has no
/// settings).
const SEARCH_KEYWORDS: [(Section, &str); 9] = [
    (Section::General, "settings.search.kw.general"),
    (Section::Hotkeys, "settings.search.kw.hotkeys"),
    (Section::Capture, "settings.search.kw.capture"),
    (Section::Editor, "settings.search.kw.editor"),
    (Section::Recording, "settings.search.kw.recording"),
    (Section::History, "settings.search.kw.history"),
    (Section::Privacy, "settings.search.kw.privacy"),
    (Section::Help, "settings.search.kw.help"),
    (Section::About, "settings.search.kw.about"),
];

/// Displayed name of a page.
fn section_name(section: Section) -> &'static str {
    SECTIONS
        .iter()
        .find(|(s, _)| *s == section)
        .map_or("", |(_, n)| l10n::lookup(n))
}

/// `(config value, label key)` for the Theme setting.
const THEMES: [(&str, &str); 3] = [
    ("system", "settings.theme.system"),
    ("dark", "settings.theme.dark"),
    ("light", "settings.theme.light"),
];

/// Hotkey rows are the shared capture actions (one naming source, `actions.rs`).
use crate::actions::Action as HotkeyField;

const HOTKEY_FIELDS: [HotkeyField; HotkeyField::ALL.len()] = HotkeyField::ALL;

// ---------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------

/// Fields (other than `me`) bound to the same combination as `me`.
fn conflicts_with(h: &Hotkeys, me: HotkeyField) -> Vec<HotkeyField> {
    let mine = combos(h, me);
    if mine.is_empty() {
        return Vec::new();
    }
    HOTKEY_FIELDS
        .iter()
        .copied()
        .filter(|f| {
            *f != me
                && combos(h, *f)
                    .iter()
                    .any(|o| mine.iter().any(|m| same_combo(o, m)))
        })
        .collect()
}

/// The bound combinations of a field: its own, plus the second Record hotkey for Record.
fn combos(h: &Hotkeys, f: HotkeyField) -> Vec<&str> {
    let mut v = vec![f.hotkey(h).as_str()];
    if f == HotkeyField::Record {
        v.push(h.record_alt.as_str());
    }
    v.retain(|s| !s.trim().is_empty());
    v
}

/// Set (or clear, with "") a field's hotkey. Record also drops its second hotkey: the row
/// shows one key, so a new choice there replaces both.
fn set_hotkey(h: &mut Hotkeys, f: HotkeyField, s: String) {
    *f.hotkey_mut(h) = s;
    if f == HotkeyField::Record {
        h.record_alt.clear();
    }
}

/// Registration error the shell reported for this hotkey string, if any. Matches either the
/// raw string or its friendly form as the whole first word of the message ("Ctrl+Q (Window)
/// ..."), so "Alt+P" does not match an error about "Alt+Print Screen".
fn error_for<'a>(errors: &'a [String], hotkey: &str) -> Option<&'a str> {
    let t = hotkey.trim();
    if t.is_empty() {
        return None;
    }
    let friendly = display(t).to_lowercase();
    let raw = t.to_lowercase();
    let leads_with = |el: &str, key: &str| {
        el.strip_prefix(key)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '+'))
    };
    errors.iter().map(String::as_str).find(|e| {
        let el = e.to_lowercase();
        leads_with(&el, &raw) || leads_with(&el, &friendly)
    })
}

/// When some problem is a key Windows refused (so Check Again can help), the sentence to show
/// after a check that left it: "Still in use." when another program holds one, else
/// "No change.". None when nothing is retryable.
fn retry_status(errors: &[String]) -> Option<&'static str> {
    use crate::hotkeys::ErrorKind;
    let kinds: Vec<ErrorKind> = errors.iter().filter_map(|e| ErrorKind::of(e)).collect();
    if kinds.contains(&ErrorKind::InUse) {
        Some(tr!("settings.hotkeys.still_in_use"))
    } else if kinds.contains(&ErrorKind::NotRegistered) {
        Some(tr!("settings.hotkeys.no_change"))
    } else {
        None
    }
}

/// Color of a status sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
    Neutral,
}

/// Whether some action is bound to a plain PrintScreen-based hotkey.
fn printscreen_bound(h: &Hotkeys) -> bool {
    HOTKEY_FIELDS
        .iter()
        .any(|f| f.hotkey(h).to_ascii_lowercase().contains("printscreen"))
}

/// The status sentence under Replace Snipping Tool.
fn snip_status_line(status: &SnipStatus, h: &Hotkeys) -> (String, Tone) {
    let replace = h.replace_snipping_tool;
    match (replace, status) {
        (false, SnipStatus::Active) => (
            tr!("settings.hotkeys.snip_turning_off").into(),
            Tone::Neutral,
        ),
        (false, _) => (String::new(), Tone::Neutral),
        (true, SnipStatus::Off) => (
            tr!("settings.hotkeys.snip_turning_on").into(),
            Tone::Neutral,
        ),
        (true, SnipStatus::Unavailable(why)) => (why.clone(), Tone::Bad),
        (true, SnipStatus::Active) => (tr!("settings.hotkeys.snip_active").into(), Tone::Good),
    }
}

/// A second, neutral line when Replace Snipping Tool is on but no shortcut uses PrtSc, so
/// the key cannot be taken over.
fn snip_prtsc_note(h: &Hotkeys) -> Option<&'static str> {
    (h.replace_snipping_tool && !printscreen_bound(h))
        .then_some(tr!("settings.hotkeys.prtsc_unbound"))
}

/// Title and description of a Snipping Tool chord row in the shortcut list.
fn snip_chord_row(chord: SnipChord, action: HotkeyField, replace: bool) -> (String, String) {
    let title = match chord {
        SnipChord::Region => tr!("settings.hotkeys.chord_snip"),
        SnipChord::Record => tr!("settings.hotkeys.chord_record"),
    };
    let desc = if replace {
        tr!("settings.hotkeys.chord_opens", action = action.label())
    } else {
        tr!("settings.hotkeys.snipping_tool").to_string()
    };
    (title.to_string(), desc)
}

/// Options for a device dropdown: "" (default device) first, then the detected names, then the
/// configured one if it is no longer present.
fn device_options(detected: &[String], current: &str) -> Vec<(String, String)> {
    let mut v = vec![(
        String::new(),
        tr!("settings.recording.default_device").to_string(),
    )];
    v.extend(detected.iter().map(|d| (d.clone(), d.clone())));
    if !current.is_empty() && !detected.iter().any(|d| d == current) {
        v.push((
            current.to_string(),
            tr!("settings.recording.device_missing", name = current),
        ));
    }
    v
}

/// "30 FPS"-style options for a frame-rate dropdown.
fn fps_labels(values: &[u32]) -> Vec<(u32, String)> {
    values
        .iter()
        .map(|&n| (n, tr!("settings.fps", n = n)))
        .collect()
}

/// Borrowed view of owned dropdown options, for `combo_row`.
fn as_refs<T: Copy>(opts: &[(T, String)]) -> Vec<(T, &str)> {
    opts.iter().map(|(v, l)| (*v, l.as_str())).collect()
}

fn days_label(days: u32) -> String {
    match days {
        0 => tr!("settings.history.forever").into(),
        1 => tr!("settings.history.one_day").into(),
        7 => tr!("settings.history.one_week").into(),
        30 => tr!("settings.history.one_month").into(),
        90 => tr!("settings.history.months", n = 3),
        180 => tr!("settings.history.months", n = 6),
        365 => tr!("settings.history.one_year").into(),
        n => tr!("settings.history.days", n = n),
    }
}

fn gb_label(gb: f32) -> String {
    if gb <= 0.0 {
        tr!("settings.history.no_limit").into()
    } else {
        tr!("settings.history.gb", gb = slider_text(f64::from(gb)))
    }
}

/// Recording Quality choices, in kbps: Standard, High (the default), Maximum.
const QUALITY_KBPS: &[u32] = &[8000, 16000, 32000];

/// "High (16 Mbps)". A bitrate set in the config file shows as "24 Mbps".
fn quality_label(kbps: u32) -> String {
    let mbps = slider_text(f64::from(kbps) / 1000.0);
    let name = match kbps {
        8000 => tr!("settings.recording.quality.standard"),
        16000 => tr!("settings.recording.quality.high"),
        32000 => tr!("settings.recording.quality.max"),
        _ => return tr!("settings.recording.mbps", n = mbps),
    };
    format!("{name} ({})", tr!("settings.recording.mbps", n = mbps))
}

/// Keep Captures For choices, in days (0 = forever).
const KEEP_DAYS: &[u32] = &[0, 7, 30, 90, 180, 365];
/// Storage Limit choices, in GB (0 = no limit).
const MAX_GB: &[f32] = &[0.0, 1.0, 5.0, 10.0, 25.0, 50.0, 100.0];

/// A dropdown of preset values. A value set elsewhere (an older version, the config file)
/// is kept and listed too, so opening the menu never changes it.
fn preset_combo<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    v: &mut T,
    presets: &[T],
    label: fn(T) -> String,
) -> egui::Response {
    let mut options: Vec<T> = presets.to_vec();
    if !options.contains(v) {
        options.push(*v);
    }
    let combo = egui::ComboBox::from_id_salt(id)
        .icon(widgets::combo_chevron)
        .selected_text(label(*v))
        .width(150.0)
        .show_ui(ui, |ui| {
            crate::theme::popup_rows(ui);
            for o in options {
                if ui.selectable_value(v, o, label(o)).clicked() {
                    widgets::close_combo(ui);
                }
            }
        });
    widgets::combo_refocus(&combo.response);
    combo.response
}

/// Whether retention `new` (days, GB; 0 = no limit) deletes sooner than `old` in either
/// limit. Such a change is staged for Apply instead of saved, because the background
/// retention pass deletes for good.
fn retention_tighter(old: (u32, f32), new: (u32, f32)) -> bool {
    let days = new.0 > 0 && (old.0 == 0 || new.0 < old.0);
    let size = new.1 > 0.0 && (old.1 <= 0.0 || new.1 < old.1);
    days || size
}

/// The storage limit in bytes, as the retention pass computes it (0 = no limit).
fn gb_to_bytes(gb: f32) -> u64 {
    (gb.max(0.0) as f64 * 1024.0 * 1024.0 * 1024.0) as u64
}

/// The sentence under the retention rows while a tighter value waits for Apply.
fn retention_pending_text(preview: &RetentionPreview) -> String {
    match *preview {
        RetentionPreview::Checking => tr!("settings.history.pending_checking").into(),
        RetentionPreview::Failed => tr!("settings.history.pending_failed").into(),
        RetentionPreview::Known(0, _) => tr!("settings.history.pending_none").into(),
        RetentionPreview::Known(1, bytes) => {
            tr!("settings.history.pending_one", size = uc::fmt_bytes(bytes))
        }
        RetentionPreview::Known(n, bytes) => tr!(
            "settings.history.pending",
            n = uc::fmt_thousands(u64::from(n)),
            size = uc::fmt_bytes(bytes)
        ),
    }
}

/// Text of the problem banner on the Hotkeys page: the shell's sentences, except that
/// several "used by another program" ones become a single line (each row repeats its own).
fn hotkey_banner(errors: &[String]) -> String {
    use crate::hotkeys::ErrorKind;
    let in_use = |e: &&String| ErrorKind::of(e) == Some(ErrorKind::InUse);
    let n = errors.iter().filter(in_use).count();
    if n < 2 {
        return errors.join("\n");
    }
    let mut lines = vec![tr!("settings.hotkeys.in_use_many", n = n)];
    lines.extend(errors.iter().filter(|e| !in_use(e)).cloned());
    lines.join("\n")
}

/// "Last checked 2 h ago" style text from a UTC timestamp; empty when never checked (the
/// status title already says so).
fn last_check_text(
    last: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let Some(t) = last else {
        return String::new();
    };
    let d = now.signed_duration_since(t);
    let s = d.num_seconds().max(0);
    let ago = if s < 60 {
        tr!("settings.about.update.just_now").to_string()
    } else if s < 3600 {
        tr!("settings.about.update.min_ago", n = s / 60)
    } else if s < 86_400 {
        tr!("settings.about.update.h_ago", n = s / 3600)
    } else if s < 2 * 86_400 {
        tr!("settings.about.update.day_ago").to_string()
    } else {
        tr!("settings.about.update.days_ago", n = s / 86_400)
    };
    tr!("settings.about.update.last_checked", ago = ago)
}

/// Title of the update status row: a check in flight, the last one failed, never checked,
/// or up to date.
fn update_status_title(
    checking: bool,
    failed: bool,
    last: Option<chrono::DateTime<chrono::Utc>>,
) -> &'static str {
    if checking {
        tr!("settings.about.update.checking")
    } else if failed {
        tr!("settings.about.update.failed")
    } else if last.is_none() {
        tr!("settings.about.update.never")
    } else {
        tr!("settings.about.update.up_to_date")
    }
}

/// How long Check Now shows "Checking..." at most when no answer arrives.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------------------

struct Devices {
    mics: Vec<String>,
    cams: Vec<String>,
    loaded: bool,
}

/// What applying a staged retention change would delete right now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RetentionPreview {
    Checking,
    /// Captures and bytes.
    Known(u32, u64),
    Failed,
}

/// Retention values tighter than the saved ones, waiting for Apply or Cancel.
struct PendingRetention {
    keep_days: u32,
    max_gb: f32,
    preview: RetentionPreview,
    rx: Option<Receiver<Option<(u32, u64)>>>,
    /// The history the preview counted; a folder change makes the count stale.
    history: std::sync::Arc<stinkshot_history::History>,
}

/// Client size Settings opens at, in points.
const SETTINGS_SIZE: egui::Vec2 = vec2(1040.0, 760.0);
/// Smallest client size, in points.
pub(crate) const SETTINGS_MIN: egui::Vec2 = vec2(760.0, 520.0);

pub struct SettingsWindow {
    section: Section,
    hotkey_errors: Vec<String>,
    snip_status: SnipStatus,
    capturing: Option<HotkeyField>,
    print_prev: bool,
    pending_dirty: bool,
    devices: Devices,
    device_rx: Option<Receiver<(Vec<String>, Vec<String>)>>,
    folder_rx: Option<Receiver<Option<PathBuf>>>,
    stats: Option<Stats>,
    stats_at: Option<Instant>,
    hwnd: Option<Hwnd>,
    /// When Check Now was clicked, and the last-check time then (a new one ends "Checking").
    update_requested: Option<(Instant, Option<chrono::DateTime<chrono::Utc>>)>,
    copied_url_at: Option<Instant>,
    /// When Check Again was clicked, and when the shell answered.
    hotkey_check_requested: bool,
    hotkey_checked_at: Option<Instant>,
    /// Settings search text; results replace the page while it is not blank.
    search: String,
    /// Clear the search once this frame has drawn.
    clear_search: bool,
    /// A text field had focus when the last frame ended. egui drops focus on Esc before the
    /// frame runs, so the Esc handling asks this instead.
    focus_prev: bool,
    /// Best row score per page from the last results frame, to put the best page first.
    search_scores: Vec<(Section, u32)>,
    /// Tighter Keep Captures For / Storage Limit values that are not saved yet.
    retention: Option<PendingRetention>,
    /// Apply or Cancel was pressed: focus the first retention row's list next frame.
    focus_retention: bool,
    startup: StartupCheck,
    pub(crate) place: uc::Placement,
}

/// Whether Windows skips Start with Windows because the user turned it off in Task Manager.
/// Asked on a thread (slow in the Store build), again every second the page is drawn.
#[derive(Default)]
struct StartupCheck {
    blocked: Arc<AtomicBool>,
    at: Option<Instant>,
}

impl StartupCheck {
    fn blocked(&mut self, ctx: &egui::Context) -> bool {
        const EVERY: Duration = Duration::from_secs(1);
        if self.at.is_none_or(|t| t.elapsed() >= EVERY) {
            // One more look after the last frame: a switch just flipped is applied by then.
            if self.at.is_none_or(|t| t.elapsed() >= 2 * EVERY) {
                ctx.request_repaint_after(EVERY);
            }
            self.at = Some(Instant::now());
            let (blocked, ctx) = (self.blocked.clone(), ctx.clone());
            std::thread::spawn(move || {
                let now = system::autostart_blocked();
                if blocked.swap(now, Ordering::Relaxed) != now {
                    ctx.request_repaint();
                }
            });
        }
        self.blocked.load(Ordering::Relaxed)
    }
}

impl SettingsWindow {
    /// As if Start with Windows were turned off in Task Manager (`surface_shots`).
    #[cfg(test)]
    pub fn soak_startup_blocked(&mut self) {
        self.startup.blocked.store(true, Ordering::Relaxed);
        self.startup.at = Some(Instant::now() + Duration::from_secs(3600));
    }

    pub fn new() -> Self {
        Self {
            section: Section::General,
            hotkey_errors: Vec::new(),
            snip_status: SnipStatus::Off,
            capturing: None,
            print_prev: false,
            pending_dirty: false,
            devices: Devices {
                mics: Vec::new(),
                cams: Vec::new(),
                loaded: false,
            },
            device_rx: None,
            folder_rx: None,
            stats: None,
            stats_at: None,
            hwnd: None,
            update_requested: None,
            copied_url_at: None,
            hotkey_check_requested: false,
            hotkey_checked_at: None,
            search: String::new(),
            clear_search: false,
            focus_prev: false,
            search_scores: Vec::new(),
            retention: None,
            focus_retention: false,
            startup: StartupCheck::default(),
            place: uc::Placement::under_cursor(),
        }
    }

    /// Switch to `section` (another window asked for a specific page).
    pub fn show_section(&mut self, section: Section) {
        self.search.clear();
        if section != self.section {
            self.section = section;
            self.stats_at = None;
        }
    }

    /// Shell reports hotkey registration failures (e.g. "Ctrl+Shift+KeyS: already in use").
    pub fn set_hotkey_errors(&mut self, errors: Vec<String>) {
        self.hotkey_errors = errors;
    }

    /// Shell finished the retry Check Again asked for (`hotkey_errors` is current).
    pub fn hotkeys_checked(&mut self) {
        if std::mem::take(&mut self.hotkey_check_requested) {
            self.hotkey_checked_at = Some(Instant::now());
        }
    }

    /// Shell reports whether the Replace Snipping Tool hook is running.
    pub fn set_snip_status(&mut self, status: SnipStatus) {
        self.snip_status = status;
    }

    /// True while a hotkey field is waiting for a key press. The shell should suspend global
    /// hotkeys (`Hotkeys::set_suspended`) while this is true, otherwise pressing the combo
    /// being recorded triggers the capture it is currently bound to.
    pub fn is_capturing_hotkey(&self) -> bool {
        self.capturing.is_some()
    }

    fn scan_devices(&mut self, ctx: &egui::Context) {
        if self.device_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let c = ctx.clone();
        if uc::spawn_worker("device-scan", move || {
            let r = (
                stinkshot_record::list_microphones(),
                stinkshot_record::list_webcams(),
            );
            let _ = tx.send(r);
            c.request_repaint();
        }) {
            self.device_rx = Some(rx);
        } else {
            self.devices.loaded = true;
        }
    }

    fn pump(&mut self, ctx: &egui::Context, shared: &mut Shared) {
        if let Some(rx) = &self.device_rx {
            match rx.try_recv() {
                Ok((m, c)) => {
                    self.devices = Devices {
                        mics: m,
                        cams: c,
                        loaded: true,
                    };
                    self.device_rx = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.devices.loaded = true;
                    self.device_rx = None;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        }
        if let Some(rx) = &self.folder_rx {
            match rx.try_recv() {
                Ok(picked) => {
                    self.folder_rx = None;
                    if let Some(p) = picked {
                        shared.config.history.folder = p.to_string_lossy().to_string();
                    }
                }
                Err(TryRecvError::Disconnected) => self.folder_rx = None,
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        }
        // Library stats for the History page (cheap SQL), refreshed every few seconds.
        if self.section == Section::History
            && self
                .stats_at
                .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
        {
            self.stats = shared.history.stats().ok();
            self.stats_at = Some(Instant::now());
        }
    }

    fn start_folder_pick(&mut self, ctx: &egui::Context, current: PathBuf) {
        if self.folder_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let owner = self.hwnd;
        let c = ctx.clone();
        if uc::spawn_worker("folder-picker", move || {
            let _ = tx.send(uc::pick_folder(owner, Some(&current)));
            c.request_repaint();
        }) {
            self.folder_rx = Some(rx);
        }
    }

    /// Hold `(days, GB)` back until Apply and count, off the UI thread, what it would delete.
    fn stage_retention(&mut self, ctx: &egui::Context, shared: &Shared, value: (u32, f32)) {
        let (tx, rx) = channel();
        let history = shared.history.clone();
        let counted = history.clone();
        let c = ctx.clone();
        let (days, bytes) = (value.0, gb_to_bytes(value.1));
        let started = uc::spawn_worker("retention-preview", move || {
            let r = history.retention_preview(days, bytes);
            if let Err(e) = &r {
                log::warn!("retention preview: {e:#}");
            }
            let _ = tx.send(r.ok());
            c.request_repaint();
        });
        self.retention = Some(PendingRetention {
            keep_days: value.0,
            max_gb: value.1,
            preview: if started {
                RetentionPreview::Checking
            } else {
                RetentionPreview::Failed
            },
            rx: started.then_some(rx),
            history: counted,
        });
    }

    fn apply_capture(&mut self, shared: &mut Shared, ctx: &egui::Context) -> bool {
        let Some(field) = self.capturing else {
            return false;
        };
        // Switching to another window cancels: the global hotkeys stay paused while a field
        // records, and PrintScreen below is read system-wide.
        if ctx.input(|i| i.viewport().focused) == Some(false) {
            self.capturing = None;
            self.print_prev = false;
            return false;
        }
        let down = uc::async_key_down(uc::VK_SNAPSHOT);
        let polled = if down && !self.print_prev {
            Some("PrintScreen")
        } else {
            None
        };
        self.print_prev = down;
        let win = uc::async_key_down(uc::VK_LWIN) || uc::async_key_down(uc::VK_RWIN);
        let (events, mods) = ctx.input(|i| (i.events.clone(), i.modifiers));
        match ui_hotkey::scan(&events, mods, win, polled) {
            Captured::Nothing => false,
            Captured::Cancel => {
                self.capturing = None;
                true
            }
            Captured::Clear => {
                set_hotkey(&mut shared.config.hotkeys, field, String::new());
                self.capturing = None;
                true
            }
            Captured::Combo(s) => {
                set_hotkey(&mut shared.config.hotkeys, field, s);
                self.capturing = None;
                true
            }
        }
    }
}

impl Surface for SettingsWindow {
    fn title(&self) -> String {
        // Not translated: the shell derives the viewport id from the title.
        "Stinkshot Settings".into() // l10n-ok
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        let size = self.place.fit(SETTINGS_SIZE, SETTINGS_MIN);
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_inner_size(size)
            .with_position(self.place.open_pos(size))
            .with_min_inner_size(SETTINGS_MIN)
            .with_resizable(true)
    }

    fn on_created(&mut self, hwnd: Hwnd, shared: &Shared) {
        self.hwnd = Some(hwnd);
        stinkshot_platform::window_util::apply_mica(hwnd, shared.dark);
        self.place.center(hwnd);
        stinkshot_platform::window_util::force_foreground(hwnd);
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut Shared) -> SurfaceStatus {
        // Load (or render) the About page's logo loop in the background so it moves as
        // soon as the page is opened.
        crate::logo_anim::prewarm(ctx);
        let before = shared.config.clone();
        self.pump(ctx, shared);
        let capturing_before = self.capturing.is_some();
        let key_consumed = self.apply_capture(shared, ctx);
        // Esc closes the window unless it belongs to a hotkey field, a text field or a popup.
        // With search text it clears the search instead.
        let esc_free = !capturing_before
            && !key_consumed
            && self.capturing.is_none()
            && !ctx.egui_wants_keyboard_input()
            // Esc out of a focused field only leaves the field, unless there is search text
            // to clear.
            && (!self.focus_prev || !self.search.is_empty())
            && !egui::Popup::is_any_open(ctx)
            && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let esc_close = esc_free && self.search.is_empty();
        if esc_free && !self.search.is_empty() {
            // After the frame, so a field in the results still commits its text.
            self.clear_search = true;
            ctx.request_repaint();
        }
        if self.capturing.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        // Ctrl+H opens History, unless a hotkey field is recording (then it is the combo).
        let mut open_history = !capturing_before
            && !key_consumed
            && self.capturing.is_none()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::H));
        // Ctrl+F focuses the search field (same rule).
        let focus_search = !capturing_before
            && !key_consumed
            && self.capturing.is_none()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F));
        let search_before = self.search.clone();

        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let section = self.section;
        // A nav click takes effect after this frame: the page being left still draws once,
        // so a field that just lost focus to the click commits its text.
        let mut nav_to = None;

        uc::root_ui(ctx, p.bg, |ui, rect| {
            let nav = egui::Rect::from_min_size(
                rect.min + vec2(0.0, 8.0),
                vec2(uc::sidebar_width(NAV_W, rect.width()), rect.height() - 8.0),
            );
            let content = egui::Rect::from_min_max(nav.right_top(), rect.right_bottom());

            // Content layer (rounded top-left like the History window).
            ui.painter().rect_filled(
                content,
                CornerRadius {
                    nw: 8,
                    ne: 0,
                    sw: 0,
                    se: 0,
                },
                p.layer,
            );
            uc::layer_edges(ui, content, 8.0, p.stroke);

            // Search, above the pages like Windows Settings.
            let search_rect = egui::Rect::from_min_size(
                pos2(nav.left() + 12.0, nav.top() + 8.0),
                vec2(nav.width() - 24.0, 34.0),
            );
            self.search_box(ui, search_rect, shared, accent, focus_search);
            let searching = !search::Query::parse(&self.search).is_empty();

            // Navigation.
            let mut y = search_rect.bottom() + 10.0;
            for (sec, name) in SECTIONS {
                let r = egui::Rect::from_min_size(
                    pos2(nav.left() + 12.0, y),
                    vec2(nav.width() - 24.0, 36.0),
                );
                y += 38.0;
                let resp = ui.interact(r, ui.scope_id().with(("nav", name)), Sense::click());
                let selected = sec == section && !searching;
                crate::a11y::describe(
                    &resp,
                    egui::accesskit::Role::Tab,
                    l10n::lookup(name),
                    Some(selected),
                );
                if selected {
                    ui.painter().rect_filled(
                        r,
                        CornerRadius::same(6),
                        Color32::from_white_alpha(if shared.dark { 18 } else { 0 }),
                    );
                    if !shared.dark {
                        ui.painter().rect_filled(
                            r,
                            CornerRadius::same(6),
                            Color32::from_black_alpha(14),
                        );
                    }
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            pos2(r.left() + 10.0, r.center().y - 8.0),
                            vec2(3.0, 16.0),
                        ),
                        CornerRadius::same(2),
                        accent,
                    );
                } else if resp.hovered() {
                    ui.painter().rect_filled(
                        r,
                        CornerRadius::same(6),
                        Color32::from_white_alpha(if shared.dark { 10 } else { 0 }),
                    );
                    if !shared.dark {
                        ui.painter().rect_filled(
                            r,
                            CornerRadius::same(6),
                            Color32::from_black_alpha(8),
                        );
                    }
                }
                let g = uc::one_line(
                    ui.painter(),
                    l10n::lookup(name),
                    uc::font(13.0),
                    p.text,
                    r.width() - 26.0 - 8.0,
                );
                ui.painter().galley(
                    pos2(r.left() + 26.0, r.center().y - g.size().y / 2.0),
                    g,
                    p.text,
                );
                if resp.clicked() {
                    nav_to = Some(sec);
                    ui.ctx().request_repaint();
                    self.clear_search = true;
                }
            }

            // Link to History at the very bottom (same place as History's link to Settings).
            if uc::sidebar_link(
                ui,
                nav,
                theme::Icon::History,
                tr!("settings.open_history"),
                "Ctrl+H", // l10n-ok
                tr!("settings.open_history_tip"),
                shared.dark,
            )
            .clicked()
            {
                open_history = true;
            }

            // Page, or search results while the search has words.
            let query = search::Query::parse(&self.search);
            // No bottom inset: rows scroll out under the window edge, not a gap above it.
            let mut area = content.shrink2(vec2(28.0, 18.0));
            area.max.y = content.bottom();
            let w = area.width().min(CONTENT_MAX_W);
            let page_rect = egui::Rect::from_min_size(area.min, vec2(w, area.height()));
            ui.scope_builder(UiBuilder::new().max_rect(page_rect), |ui| {
                let salt = if query.is_empty() {
                    section as u8
                } else {
                    u8::MAX
                };
                ScrollArea::vertical()
                    .id_salt(("settings_page", salt))
                    .wheel_scroll_multiplier(uc::wheel_multiplier(ui.available_height()))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(w - 12.0);
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.spacing_mut().slider_width = 180.0;
                        if !query.is_empty() {
                            self.search_results(ui, shared, &query, key_consumed);
                            uc::follow_focus(ui);
                            return;
                        }
                        ui.label(
                            RichText::new(
                                SECTIONS
                                    .iter()
                                    .find(|(s, _)| *s == section)
                                    .map_or("", |(_, n)| l10n::lookup(n)),
                            )
                            .font(theme::semibold(28.0))
                            .color(p.text),
                        );
                        ui.add_space(6.0);
                        self.page(section, ui, shared, key_consumed);
                        ui.add_space(24.0);
                        uc::follow_focus(ui);
                    });
            });
        });

        let section = nav_to.unwrap_or(section);
        // Cleared after the frame for the same reason: the results drew once more.
        if std::mem::take(&mut self.clear_search) {
            self.search.clear();
        }
        self.focus_prev = ctx.text_edit_focused();
        if section != self.section {
            self.section = section;
            self.stats_at = None;
            if section == Section::Recording && !self.devices.loaded {
                self.scan_devices(ctx);
            }
        }
        let searching = !search::Query::parse(&self.search).is_empty();
        // Landing on Recording through other paths (first frame) also needs the scan, and so
        // do search results, which can show its device rows.
        if (self.section == Section::Recording || searching)
            && !self.devices.loaded
            && self.device_rx.is_none()
        {
            self.scan_devices(ctx);
        }
        // A hotkey field records only while it is on screen: on its page, or in results
        // that have not changed since it was clicked.
        if (self.section != Section::Hotkeys && !searching) || self.search != search_before {
            self.capturing = None;
        }

        if open_history {
            shared.outbox.push(Command::OpenHistory);
        }

        // Dirty flag: once per gesture.
        if shared.config != before {
            self.pending_dirty = true;
        }
        let held = ctx.input(|i| i.pointer.any_down());
        let closing = esc_close || ctx.input(|i| i.viewport().close_requested());
        if self.pending_dirty && (!held || closing) {
            shared.config_dirty = true;
            self.pending_dirty = false;
        }
        if closing {
            SurfaceStatus::Close
        } else {
            SurfaceStatus::Open
        }
    }
}

// ---------------------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------------------

impl SettingsWindow {
    fn page(&mut self, section: Section, ui: &mut Ui, shared: &mut Shared, key_consumed: bool) {
        match section {
            Section::General => self.page_general(ui, shared),
            Section::Hotkeys => self.page_hotkeys(ui, shared, key_consumed),
            Section::Capture => self.page_capture(ui, shared),
            Section::Editor => self.page_editor(ui, shared),
            Section::Recording => self.page_recording(ui, shared),
            Section::History => self.page_history(ui, shared),
            Section::Privacy => self.page_privacy(ui, shared),
            Section::Help => crate::help::page(ui, shared),
            Section::About => self.page_about(ui, shared),
        }
    }

    /// The search field at the top of the navigation. Esc in it clears the text.
    fn search_box(
        &mut self,
        ui: &mut Ui,
        rect: egui::Rect,
        shared: &Shared,
        accent: Color32,
        focus: bool,
    ) {
        let p = uc::pal(shared);
        let id = ui.scope_id().with("settings_search");
        let focused = ui.memory(|m| m.has_focus(id));
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.layer);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0, p.stroke),
            StrokeKind::Inside,
        );
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                pos2(rect.left() + 3.0, rect.bottom() - 2.0),
                pos2(rect.right() - 3.0, rect.bottom()),
            ),
            CornerRadius::same(1),
            if focused || !self.search.is_empty() {
                accent
            } else {
                p.stroke
            },
        );
        widgets::paint_icon(
            ui.painter(),
            egui::Rect::from_center_size(
                pos2(rect.left() + 17.0, rect.center().y),
                vec2(15.0, 15.0),
            ),
            Icon::Search,
            p.text_secondary,
        );
        let te_rect = egui::Rect::from_min_max(
            pos2(rect.left() + 32.0, rect.top()),
            pos2(rect.right() - 30.0, rect.bottom()),
        );
        let te = ui.scope_builder(UiBuilder::new().max_rect(te_rect), |ui| {
            ui.add_sized(
                te_rect.size(),
                egui::TextEdit::singleline(&mut self.search)
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::ZERO)
                    .align(Align2::LEFT_CENTER)
                    .hint_text(
                        egui::RichText::new(tr!("settings.search.hint")).color(p.text_tertiary),
                    )
                    .font(uc::font(13.0))
                    .min_size(te_rect.size())
                    .desired_width(te_rect.width()),
            )
        });
        crate::a11y::name_from_placeholder(&te.inner);
        if focus {
            te.inner.request_focus();
            uc::select_all(ui.ctx(), id, &self.search);
        }
        if te.inner.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.search.clear();
        }
        if !self.search.is_empty() {
            let cr = egui::Rect::from_center_size(
                pos2(rect.right() - 16.0, rect.center().y),
                vec2(22.0, 22.0),
            );
            let cresp = ui.interact(cr, id.with("clear"), Sense::click());
            crate::a11y::role(&cresp, egui::accesskit::Role::Button);
            if cresp.hovered() {
                ui.painter().rect_filled(
                    cr,
                    CornerRadius::same(5),
                    theme::subtle_fill(shared.dark, 1),
                );
            }
            widgets::paint_icon(
                ui.painter(),
                egui::Rect::from_center_size(cr.center(), vec2(11.0, 11.0)),
                Icon::Close,
                p.text_secondary,
            );
            if cresp.on_hover_text(tr!("settings.search.clear")).clicked() {
                self.clear_search = true;
                ui.ctx().request_repaint();
                te.inner.request_focus();
            }
        }
    }

    /// Every page's matching rows under its name, best page first, or the empty state.
    fn search_results(
        &mut self,
        ui: &mut Ui,
        shared: &mut Shared,
        query: &search::Query,
        key_consumed: bool,
    ) {
        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let mark = (p.on_accent, accent);
        let pages: Vec<Section> = SEARCH_KEYWORDS.iter().map(|(s, _)| *s).collect();
        let mut scores = Vec::new();
        let head_h = 30.0;
        for section in search::order(&pages, &self.search_scores) {
            let name = section_name(section);
            let keywords = SEARCH_KEYWORDS
                .iter()
                .find(|(s, _)| *s == section)
                .map_or("", |(_, k)| l10n::lookup(k));
            // The page draws into a child below room for its heading. Only rows draw while
            // the filter is active, so a page with no match leaves nothing behind.
            let top = ui.cursor().min;
            let width = ui.available_width();
            let body =
                egui::Rect::from_min_size(top + vec2(0.0, head_h), vec2(width, f32::INFINITY));
            let mut child = ui.new_child(
                UiBuilder::new()
                    .max_rect(body)
                    .layout(egui::Layout::top_down(egui::Align::Min))
                    .id_salt(("search_page", section as u8)),
            );
            let filter = search::begin(query, name, keywords);
            self.page(section, &mut child, shared, key_consumed);
            let (rows, best) = filter.finish();
            if rows == 0 {
                continue;
            }
            scores.push((section, best));
            let head = egui::Rect::from_min_size(top, vec2(width, head_h));
            ui.scope_builder(UiBuilder::new().max_rect(head), |ui| {
                ui.add(egui::Label::new(search::highlighted(
                    name,
                    &search::highlights(query, name),
                    theme::semibold(18.0),
                    p.text,
                    mark,
                )));
            });
            let used =
                egui::Rect::from_min_max(top, pos2(top.x + width, child.min_rect().bottom()));
            ui.advance_cursor_after_rect(used);
            ui.add_space(10.0);
        }
        if scores.is_empty() {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 200.0), Sense::hover());
            let c = pos2(r.center().x, r.top() + 70.0);
            ui.painter()
                .circle_filled(c, 30.0, theme::subtle_fill(shared.dark, 1));
            widgets::paint_icon(
                ui.painter(),
                egui::Rect::from_center_size(c, vec2(30.0, 30.0)),
                Icon::Search,
                p.text_secondary,
            );
            let r = ui.painter().text(
                pos2(c.x, c.y + 48.0),
                Align2::CENTER_TOP,
                tr!("settings.search.none"),
                theme::semibold(18.0),
                p.text,
            );
            crate::a11y::painted_label(ui, "no_results", r, tr!("settings.search.none"));
        }
        // A new query can reorder the pages: draw again with the fresh order.
        if search::order(&pages, &scores) != search::order(&pages, &self.search_scores) {
            ui.ctx().request_repaint();
        }
        self.search_scores = scores;
    }
}

// ---------------------------------------------------------------------------------------
// Row helpers
// ---------------------------------------------------------------------------------------

fn toggle_row(ui: &mut Ui, title: &str, desc: &str, v: &mut bool) {
    widgets::setting_row(ui, title, desc, |ui| {
        widgets::toggle(ui, v);
    });
}

fn combo_row<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    title: &str,
    desc: &str,
    v: &mut T,
    opts: &[(T, &str)],
) {
    widgets::setting_row(ui, title, desc, |ui| {
        let cur = opts
            .iter()
            .find(|(o, _)| *o == *v)
            .map(|(_, l)| *l)
            .unwrap_or(tr!("settings.custom"));
        let combo = egui::ComboBox::from_id_salt(id)
            .icon(widgets::combo_chevron)
            .selected_text(cur)
            .width(150.0)
            .show_ui(ui, |ui| {
                crate::theme::popup_rows(ui);
                for (o, l) in opts {
                    if ui.selectable_value(v, *o, *l).clicked() {
                        widgets::close_combo(ui);
                    }
                }
            });
        widgets::combo_refocus(&combo.response);
    });
}

fn slider_row<N: egui::emath::Numeric>(
    ui: &mut Ui,
    title: &str,
    desc: &str,
    v: &mut N,
    range: std::ops::RangeInclusive<N>,
    suffix: &str,
) {
    widgets::setting_row(ui, title, desc, |ui| {
        // egui sizes the round thumb from the row height; 24 pt gives a ~19 pt Fluent-sized
        // thumb instead of a 26 pt disc.
        ui.spacing_mut().interact_size.y = 24.0;
        // Value box the same height so the two share a centre line.
        ui.spacing_mut().button_padding.y = 3.0;
        widgets::slider(
            ui,
            v,
            range,
            |s| s,
            |b| {
                b.suffix(suffix.to_string())
                    .custom_formatter(|v, _| slider_text(v))
            },
            title,
            // The box shows one decimal.
            0.1,
        );
    });
}

/// A slider value with at most one decimal and no ".0": "4 px", "2.5 px", "16000 kbps".
fn slider_text(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// The capture rows of General's After a Capture group (they live in `config.capture`).
fn after_capture_rows(ui: &mut Ui, c: &mut stinkshot_core::config::Capture) {
    use stinkshot_core::config::AfterRegion;
    combo_row(
        ui,
        "after_region",
        tr!("settings.capture.after_region"),
        tr!("settings.capture.after_region.desc"),
        &mut c.after_region,
        &[
            (
                AfterRegion::Annotate,
                tr!("settings.capture.after_region.annotate"),
            ),
            (
                AfterRegion::Window,
                tr!("settings.capture.after_region.window"),
            ),
            (
                AfterRegion::Instant,
                tr!("settings.capture.after_region.instant"),
            ),
        ],
    );
    toggle_row(
        ui,
        tr!("settings.capture.open_editor"),
        tr!("settings.capture.open_editor.desc"),
        &mut c.open_editor_after_capture,
    );
}

/// A small "?" beside the File Name Pattern field: hovering lists the tokens, so the row's
/// description stays one line.
fn tokens_info(ui: &mut Ui) {
    // Focusable, so the keyboard can read the list too.
    let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::FOCUSABLE);
    let (dark, _) = theme::current(ui.ctx());
    let p = theme::palette(dark);
    let col = if resp.hovered() || resp.has_focus() {
        p.text
    } else {
        p.text_secondary
    };
    ui.painter()
        .circle_stroke(rect.center(), 8.5, Stroke::new(1.2, col));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "?",
        theme::semibold(11.0),
        col,
    );
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Label,
            true,
            tr!("settings.capture.pattern.tokens_name"),
        )
    });
    crate::a11y::focus_ring(&resp);
    if resp.has_focus() {
        resp.show_tooltip_text(tr!("settings.capture.pattern.tokens"));
    } else {
        resp.on_hover_text(tr!("settings.capture.pattern.tokens"));
    }
}

fn group_title(ui: &mut Ui, p: &theme::Palette, text: &str) {
    if search::searching() {
        return;
    }
    ui.add_space(14.0);
    ui.label(
        RichText::new(text)
            .font(theme::semibold(14.0))
            .color(p.text),
    );
    ui.add_space(2.0);
}

/// Single-line text field that edits a local buffer and returns the final text on Enter or
/// focus loss, and when the window is closed while it is focused. The buffer re-syncs from
/// `current` whenever the field is not focused.
fn commit_text(ui: &mut Ui, id: &str, current: &str, width: f32, hint: &str) -> Option<String> {
    let te_id = ui.scope_id().with(("commit_text", id));
    // Last frame counts: a widget drawn earlier may have taken the focus this frame, and the
    // text typed so far is what gets committed.
    let focused = ui.memory(|m| m.has_focus(te_id) || m.had_focus_last_frame(te_id));
    let mut buf: String = if focused {
        ui.data(|d| d.get_temp::<String>(te_id))
            .unwrap_or_else(|| current.to_string())
    } else {
        current.to_string()
    };
    let resp = ui.add(
        egui::TextEdit::singleline(&mut buf)
            .id(te_id)
            .desired_width(width)
            .hint_text(hint.to_string()),
    );
    ui.data_mut(|d| d.insert_temp(te_id, buf.clone()));
    let closing = resp.has_focus() && ui.input(|i| i.viewport().close_requested());
    (resp.lost_focus() || closing).then_some(buf)
}

/// Row of colour swatches; returns the clicked colour.
fn swatch_row(ui: &mut Ui, colors: &[String], selected: &str, ring: Color32) -> Option<String> {
    let mut picked = None;
    // In a right-to-left row the first color would land rightmost; keep the stored order
    // reading left to right.
    let rtl = ui.layout().prefer_right_to_left();
    let ordered: Vec<&String> = if rtl {
        colors.iter().rev().collect()
    } else {
        colors.iter().collect()
    };
    for hex in ordered {
        let Some(c) = uc::hex_to_color(hex) else {
            continue;
        };
        let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
        let is_sel = hex.eq_ignore_ascii_case(selected);
        crate::a11y::describe(&resp, egui::accesskit::Role::RadioButton, hex, Some(is_sel));
        ui.painter()
            .rect_filled(r.shrink(3.0), CornerRadius::same(13), c);
        // A hairline so a swatch the color of the card (white on light, black on dark) shows.
        ui.painter().rect_stroke(
            r.shrink(3.0),
            CornerRadius::same(13),
            Stroke::new(1.0, ring.gamma_multiply(0.22)),
            StrokeKind::Inside,
        );
        if is_sel {
            ui.painter().rect_stroke(
                r.shrink(0.5),
                CornerRadius::same(13),
                Stroke::new(2.0, ring),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter().rect_stroke(
                r.shrink(1.5),
                CornerRadius::same(13),
                Stroke::new(1.0, ring.gamma_multiply(0.5)),
                StrokeKind::Inside,
            );
        }
        if resp
            .on_hover_text(hex.as_str())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            picked = Some(hex.clone());
        }
    }
    picked
}

/// Color swatch that opens a picker: the new color when it was changed, and the swatch's
/// response.
fn color_button(ui: &mut Ui, hex: &str) -> (Option<String>, egui::Response) {
    let mut c = uc::hex_to_color(hex).unwrap_or(Color32::WHITE);
    let resp =
        egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::Opaque);
    // A hairline so a color matching the card (white on light, black on dark) still shows.
    let v = ui.visuals();
    ui.painter().rect_stroke(
        resp.rect,
        v.widgets.inactive.corner_radius,
        Stroke::new(1.0, v.text_color().gamma_multiply(0.22)),
        StrokeKind::Inside,
    );
    let resp = resp.on_hover_text(tr!("settings.custom"));
    (resp.changed().then(|| uc::color_to_hex(c)), resp)
}

// ---------------------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------------------

impl SettingsWindow {
    fn page_general(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let p = uc::pal(shared);
        let g = &mut shared.config.general;
        // Windows-only rows are hidden where the platform has no implementation yet.
        if system::AUTOSTART_SUPPORTED {
            let blocked = g.start_with_windows && self.startup.blocked(ui.ctx());
            let desc = if blocked {
                tr!("settings.general.start_with_windows.blocked")
            } else {
                tr!("settings.general.start_with_windows.desc")
            };
            let title = tr!("settings.general.start_with_windows");
            widgets::setting_row(ui, title, desc, |ui| {
                widgets::toggle(ui, &mut g.start_with_windows);
                if blocked
                    && widgets::button(ui, tr!("settings.general.start_with_windows.open"))
                        .clicked()
                {
                    open_windows_settings(STARTUP_APPS_URI);
                }
            });
        }
        if system::edit_verb_supported() {
            toggle_row(
                ui,
                tr!("settings.general.explorer"),
                tr!("settings.general.explorer.desc"),
                &mut g.explorer_menu,
            );
        }
        widgets::setting_row(ui, tr!("settings.theme"), "", |ui| {
            let label = THEMES
                .iter()
                .find(|(v, _)| *v == g.theme)
                .map_or(tr!("settings.theme.system"), |(_, k)| l10n::lookup(k));
            let combo = egui::ComboBox::from_id_salt("theme")
                .icon(widgets::combo_chevron)
                .selected_text(label)
                .width(170.0)
                .show_ui(ui, |ui| {
                    crate::theme::popup_rows(ui);
                    for (value, key) in THEMES {
                        if ui
                            .selectable_value(&mut g.theme, value.to_string(), l10n::lookup(key))
                            .clicked()
                        {
                            widgets::close_combo(ui);
                        }
                    }
                });
            widgets::combo_refocus(&combo.response);
        });
        widgets::setting_row(ui, tr!("settings.language"), "", |ui| {
            let current = l10n::CHOICES
                .iter()
                .find(|(v, _)| *v == g.language)
                .map_or(tr!("settings.language.system"), |(_, k)| l10n::lookup(k));
            let combo = egui::ComboBox::from_id_salt("language")
                .icon(widgets::combo_chevron)
                .selected_text(current)
                .width(170.0)
                .show_ui(ui, |ui| {
                    crate::theme::popup_rows(ui);
                    for (value, key) in l10n::CHOICES {
                        // Pseudo is a layout test, not a language: debug builds only
                        // (and while selected, so it can be switched back).
                        if *value == "pseudo" && !cfg!(debug_assertions) && g.language != "pseudo" {
                            continue;
                        }
                        let r = ui.selectable_value(
                            &mut g.language,
                            value.to_string(),
                            l10n::lookup(key),
                        );
                        if r.changed() {
                            l10n::apply(&g.language);
                        }
                        if r.clicked() {
                            widgets::close_combo(ui);
                        }
                    }
                });
            widgets::combo_refocus(&combo.response);
        });
        widgets::setting_row(
            ui,
            tr!("settings.general.accent"),
            tr!("settings.general.accent.desc"),
            |ui| {
                ui.horizontal(|ui| {
                    let presets: Vec<String> =
                        DEFAULT_ACCENTS.iter().map(|s| s.to_string()).collect();
                    if let (Some(h), _) = color_button(ui, &g.accent) {
                        g.accent = h;
                    }
                    if let Some(h) = swatch_row(ui, &presets, &g.accent, p.text) {
                        g.accent = h;
                    }
                    if widgets::button(ui, tr!("settings.general.windows_accent")).clicked()
                        && let Some(c) = stinkshot_platform::system::system_accent()
                    {
                        g.accent = stinkshot_core::config::to_hex_color(c);
                    }
                });
            },
        );
        group_title(ui, p, tr!("settings.general.after_capture"));
        toggle_row(
            ui,
            tr!("settings.general.copy"),
            "",
            &mut g.copy_to_clipboard,
        );
        toggle_row(ui, tr!("settings.general.toast"), "", &mut g.show_toast);
        ui.add_enabled_ui(g.show_toast, |ui| {
            slider_row(
                ui,
                tr!("settings.general.toast_duration"),
                tr!("settings.general.toast_duration.desc"),
                &mut g.toast_seconds,
                2..=30,
                " s",
            );
        });
        toggle_row(ui, tr!("settings.general.sound"), "", &mut g.play_sound);
        after_capture_rows(ui, &mut shared.config.capture);
        group_title(ui, p, tr!("settings.general.pins"));
        let pins = &mut shared.config.pins;
        toggle_row(
            ui,
            tr!("settings.general.pin_task_view"),
            tr!("settings.general.pin_task_view.desc"),
            &mut pins.show_in_task_view,
        );
        toggle_row(
            ui,
            tr!("settings.general.pin_toolbar"),
            tr!("settings.general.pin_toolbar.desc"),
            &mut pins.always_show_toolbar,
        );
    }

    /// Check Again under the hotkey problems, while one of them is a key Windows refused
    /// (the shell also retries those on its own). Says "Still in use." for a moment after a
    /// check that did not clear everything.
    fn check_again_row(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let Some(still) = retry_status(&self.hotkey_errors) else {
            self.hotkey_checked_at = None;
            return;
        };
        let p = uc::pal(shared);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let checking = self.hotkey_check_requested;
            let clicked = ui
                .add_enabled_ui(!checking, |ui| {
                    widgets::button(ui, tr!("settings.hotkeys.check_again"))
                })
                .inner
                .clicked();
            if clicked {
                shared.outbox.push(Command::RetryHotkeys);
                self.hotkey_check_requested = true;
                self.hotkey_checked_at = None;
            }
            const SHOW: Duration = Duration::from_secs(4);
            if let Some(at) = self.hotkey_checked_at {
                let age = at.elapsed();
                if age < SHOW {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(still)
                            .size(crate::theme::pt(ui.ctx(), 12.0))
                            .color(p.text_tertiary),
                    );
                    ui.ctx().request_repaint_after(SHOW - age);
                } else {
                    self.hotkey_checked_at = None;
                }
            }
        });
    }

    fn page_hotkeys(&mut self, ui: &mut Ui, shared: &mut Shared, key_consumed: bool) {
        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let routes = crate::hotkeys::snip_routes(&shared.config.hotkeys);
        let browsing = !search::searching();
        if snip::SUPPORTED || system::PRINTSCREEN_SUPPORTED {
            group_title(ui, p, tr!("settings.hotkeys.integration"));
        }
        if snip::SUPPORTED {
            self.snip_rows(ui, shared, accent, browsing);
        }
        if snip::SUPPORTED && shared.config.hotkeys.replace_snipping_tool {
            // Included in Replace Snipping Tool: shown on and locked.
            let mut on = true;
            ui.add_enabled_ui(false, |ui| {
                toggle_row(
                    ui,
                    tr!("settings.hotkeys.printscreen"),
                    tr!("settings.hotkeys.printscreen.locked"),
                    &mut on,
                );
            });
        } else if system::PRINTSCREEN_SUPPORTED {
            toggle_row(
                ui,
                tr!("settings.hotkeys.printscreen"),
                tr!("settings.hotkeys.printscreen.desc"),
                &mut shared.config.hotkeys.take_over_printscreen,
            );
        }
        self.hotkey_rows(ui, shared, key_consumed, routes, browsing);
    }

    /// Replace Snipping Tool and its status lines (Windows only).
    fn snip_rows(&mut self, ui: &mut Ui, shared: &mut Shared, accent: Color32, browsing: bool) {
        let p = uc::pal(shared);
        toggle_row(
            ui,
            tr!("settings.hotkeys.replace_snip"),
            tr!("settings.hotkeys.replace_snip.desc"),
            &mut shared.config.hotkeys.replace_snipping_tool,
        );
        let (status, tone) = snip_status_line(&self.snip_status, &shared.config.hotkeys);
        let color = match tone {
            Tone::Good => theme::accent_fg(accent, shared.dark),
            Tone::Bad => p.danger,
            Tone::Neutral => p.text_tertiary,
        };
        let mut lines = Vec::new();
        if !status.is_empty() {
            lines.push((status, color));
        }
        if let Some(note) = snip_prtsc_note(&shared.config.hotkeys) {
            lines.push((note.to_string(), p.text_tertiary));
        }
        // Nothing to say: no gap either, so the two rows read as one group.
        if browsing && !lines.is_empty() {
            ui.add_space(2.0);
            // Indented to line up with the text inside the card above.
            ui.horizontal(|ui| {
                ui.add_space(19.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (text, color) in lines {
                        ui.add(
                            egui::Label::new(
                                RichText::new(text)
                                    .size(crate::theme::pt(ui.ctx(), 12.0))
                                    .color(color),
                            )
                            .wrap(),
                        );
                    }
                });
            });
            ui.add_space(4.0);
        }
    }

    /// The hotkey error banner, the shortcut list and Reset.
    fn hotkey_rows(
        &mut self,
        ui: &mut Ui,
        shared: &mut Shared,
        key_consumed: bool,
        routes: [(SnipChord, HotkeyField); 2],
        browsing: bool,
    ) {
        let p = uc::pal(shared);
        if browsing && !self.hotkey_errors.is_empty() {
            ui.add_space(4.0);
            let text = hotkey_banner(&self.hotkey_errors);
            let w = ui.available_width();
            let galley = ui
                .painter()
                .layout(text.clone(), uc::font(12.0), p.danger, w - 28.0);
            let (r, _) = ui.allocate_exact_size(vec2(w, galley.size().y + 24.0), Sense::hover());
            crate::a11y::painted_label(ui, "hotkey_errors", r, &text);
            ui.painter()
                .rect_filled(r, CornerRadius::same(8), uc::with_alpha(p.danger, 28));
            ui.painter().rect_stroke(
                r,
                CornerRadius::same(8),
                Stroke::new(1.0, uc::with_alpha(p.danger, 110)),
                StrokeKind::Inside,
            );
            ui.painter()
                .galley(r.min + vec2(14.0, 12.0), galley, p.danger);
            self.check_again_row(ui, shared);
        }
        group_title(ui, p, tr!("settings.hotkeys.shortcuts"));
        let hk_snapshot = shared.config.hotkeys.clone();
        for field in HOTKEY_FIELDS {
            let current = field.hotkey(&hk_snapshot).clone();
            let mut desc = field.description().to_string();
            if field == HotkeyField::Record && !hk_snapshot.record_alt.trim().is_empty() {
                desc.push_str("  ");
                desc.push_str(&tr!(
                    "settings.hotkeys.record_alt",
                    key = display(&hk_snapshot.record_alt)
                ));
            }
            let dupes = conflicts_with(&hk_snapshot, field);
            if !dupes.is_empty() {
                let list = dupes
                    .iter()
                    .map(|f| f.label())
                    .collect::<Vec<_>>()
                    .join(", ");
                desc.push_str("  ");
                desc.push_str(&tr!("settings.hotkeys.also_used", list = list));
            }
            // Short form: the row already names the action, shows the key and sits in
            // Settings > Hotkeys; "Also used by" above already covers a duplicate.
            // Record's second key (kept from a custom Record GIF key) fails on this row too.
            let alert = error_for(&self.hotkey_errors, &current)
                .or_else(|| {
                    (field == HotkeyField::Record)
                        .then(|| error_for(&self.hotkey_errors, &hk_snapshot.record_alt))
                        .flatten()
                })
                .and_then(crate::hotkeys::ErrorKind::of)
                .filter(|kind| *kind != crate::hotkeys::ErrorKind::Duplicate || dupes.is_empty())
                .map(crate::hotkeys::ErrorKind::row_text);
            let capturing = self.capturing == Some(field);
            let mut clear = false;
            let mut toggle_capture = false;
            widgets::setting_row_alert(ui, field.label(), desc.trim(), alert, |ui| {
                ui.horizontal(|ui| {
                    // A quiet x instead of a Clear button on every row. Rows without a key
                    // keep the space so the key buttons line up.
                    if !current.is_empty() && !capturing {
                        // Own id scope: the x must not take over the key button's id (and
                        // with it the focus) when it appears after a recording.
                        let x = ui
                            .push_id("clear", |ui| {
                                widgets::icon_button(
                                    ui,
                                    Icon::Close,
                                    tr!("settings.hotkeys.clear"),
                                    false,
                                )
                            })
                            .inner;
                        if x.clicked() && !key_consumed {
                            clear = true;
                        }
                    } else {
                        ui.add_space(34.0 + ui.spacing().item_spacing.x);
                        // Keeps the key button's id the same with or without the x.
                        ui.skip_ahead_auto_ids(1);
                    }
                    let label = if capturing {
                        tr!("settings.hotkeys.press_keys").to_string()
                    } else {
                        display(&current)
                    };
                    let resp = ui
                        .push_id("key", |ui| {
                            if capturing {
                                widgets::accent_button(ui, &label)
                            } else {
                                widgets::button(ui, &label)
                            }
                        })
                        .inner;
                    if clear {
                        // The x goes away with the key: the keyboard moves to the key button.
                        resp.request_focus();
                    }
                    if !capturing && resp.has_focus() {
                        // Recording is over: Tab, arrows and Esc move focus again.
                        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, Default::default()));
                    }
                    if capturing {
                        // Keep Tab / arrows / Esc from moving focus while recording.
                        resp.request_focus();
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                resp.id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                },
                            )
                        });
                    }
                    if resp.clicked() && !key_consumed {
                        toggle_capture = true;
                    } else if capturing
                        && !key_consumed
                        && ui.input(|i| i.pointer.any_click())
                        && !resp.hovered()
                    {
                        // Clicked elsewhere: abandon.
                        toggle_capture = true;
                    }
                });
            });
            if clear {
                set_hotkey(&mut shared.config.hotkeys, field, String::new());
            }
            if toggle_capture {
                if capturing {
                    self.capturing = None;
                } else {
                    self.capturing = Some(field);
                    self.print_prev = uc::async_key_down(uc::VK_SNAPSHOT);
                }
            }
        }
        // The Snipping Tool chords: fixed keys, routed by Replace Snipping Tool (Windows only).
        let replace = shared.config.hotkeys.replace_snipping_tool;
        for (chord, action) in routes.into_iter().filter(|_| snip::SUPPORTED) {
            let (title, desc) = snip_chord_row(chord, action, replace);
            widgets::setting_row(ui, &title, &desc, |ui| {
                ui.horizontal(|ui| {
                    // The space of the other rows' x, so all the key buttons line up.
                    ui.add_space(34.0 + ui.spacing().item_spacing.x);
                    ui.add_enabled_ui(false, |ui| {
                        widgets::button(ui, chord.display())
                            .on_disabled_hover_text(tr!("settings.hotkeys.chord_fixed"));
                    });
                });
            });
        }
        if !browsing {
            return;
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new(tr!("settings.hotkeys.help"))
                .size(crate::theme::pt(ui.ctx(), 12.0))
                .color(p.text_tertiary),
        );
        ui.add_space(4.0);
        if widgets::button(ui, tr!("settings.hotkeys.reset")).clicked() {
            let keep = shared.config.hotkeys.take_over_printscreen;
            let replace = shared.config.hotkeys.replace_snipping_tool;
            shared.config.hotkeys = Hotkeys {
                take_over_printscreen: keep,
                replace_snipping_tool: replace,
                ..Hotkeys::default()
            };
            self.capturing = None;
        }
    }

    fn page_capture(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let p = uc::pal(shared);
        let c = &mut shared.config.capture;
        toggle_row(
            ui,
            tr!("settings.capture.cursor"),
            tr!("settings.capture.cursor.desc"),
            &mut c.include_cursor,
        );
        toggle_row(
            ui,
            tr!("settings.capture.cursor_object"),
            tr!("settings.capture.cursor_object.desc"),
            &mut c.cursor_object,
        );
        toggle_row(
            ui,
            tr!("settings.capture.snap"),
            tr!("settings.capture.snap.desc"),
            &mut c.snap_to_elements,
        );
        toggle_row(
            ui,
            tr!("settings.capture.loupe"),
            tr!("settings.capture.loupe.desc"),
            &mut c.show_loupe,
        );
        toggle_row(
            ui,
            tr!("settings.capture.key_hints"),
            "",
            &mut c.show_key_hints,
        );
        toggle_row(
            ui,
            tr!("settings.general.hide_capture"),
            tr!("settings.general.hide_capture.desc"),
            &mut shared.config.general.hide_from_captures,
        );
        let c = &mut shared.config.capture;
        slider_row(
            ui,
            tr!("settings.capture.delay"),
            tr!("settings.capture.delay.desc"),
            &mut c.delay_seconds,
            1..=30,
            " s",
        );

        group_title(ui, p, tr!("settings.capture.window"));
        toggle_row(
            ui,
            tr!("settings.capture.beautify_window"),
            tr!("settings.capture.beautify_window.desc"),
            &mut c.beautify_window,
        );

        group_title(ui, p, tr!("settings.capture.saving"));
        combo_row(
            ui,
            "format",
            tr!("settings.capture.format"),
            tr!("settings.capture.format.desc"),
            &mut c.format,
            &[
                (ImageFormat::Png, "PNG"),
                (ImageFormat::Jpeg, "JPEG"),
                (ImageFormat::Webp, "WebP"),
            ],
        );
        if c.format == ImageFormat::Jpeg {
            slider_row(
                ui,
                tr!("settings.capture.jpeg_quality"),
                "",
                &mut c.jpeg_quality,
                40..=100,
                "",
            );
        }
        let preview = {
            let parts = stinkshot_core::naming::NameParts {
                now: chrono::Local::now(),
                app: "firefox",
                title: tr!("settings.capture.example_title"),
                width: 1280,
                height: 720,
            };
            format!(
                "{}.{}",
                stinkshot_core::naming::expand_pattern(&c.filename_pattern, &parts),
                c.format.extension()
            )
        };
        widgets::setting_row(
            ui,
            tr!("settings.capture.pattern"),
            &tr!("settings.capture.pattern.desc", preview = preview),
            |ui| {
                if let Some(t) = commit_text(
                    ui,
                    "pattern",
                    &c.filename_pattern,
                    // Wide enough to show the default pattern whole.
                    340.0_f32.min(ui.available_width() - 40.0).max(160.0),
                    "Stinkshot_{yyyy}-{MM}-{dd}", // l10n-ok
                ) {
                    let t = t.trim().to_string();
                    c.filename_pattern = if t.is_empty() {
                        Config::default().capture.filename_pattern
                    } else {
                        t
                    };
                }
                // Right to left: this sits just before the field.
                tokens_info(ui);
            },
        );

        group_title(ui, p, tr!("settings.capture.scrolling"));
        slider_row(
            ui,
            tr!("settings.capture.max_height"),
            "",
            &mut c.scroll_max_height,
            2000..=60000,
            " px",
        );
        slider_row(
            ui,
            tr!("settings.capture.scroll_delay"),
            tr!("settings.capture.scroll_delay.desc"),
            &mut c.scroll_delay_ms,
            30..=1000,
            " ms",
        );
        toggle_row(
            ui,
            tr!("settings.capture.scroll_from_top"),
            "",
            &mut c.scroll_from_top,
        );
    }

    fn page_editor(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let p = uc::pal(shared);
        let accent = uc::accent(shared);
        let e = &mut shared.config.editor;
        let defaults_before = (e.color.clone(), e.stroke_width);
        group_title(ui, p, tr!("settings.editor.defaults"));
        widgets::setting_row(
            ui,
            tr!("settings.editor.color"),
            tr!("settings.editor.color.desc"),
            |ui| {
                ui.horizontal(|ui| {
                    if let Some(h) = swatch_row(ui, &e.palette, &e.color, p.text) {
                        e.color = h;
                    }
                });
            },
        );
        slider_row(
            ui,
            tr!("settings.editor.stroke"),
            tr!("settings.editor.stroke.desc"),
            &mut e.stroke_width,
            1.0..=24.0,
            " px",
        );
        slider_row(
            ui,
            tr!("settings.editor.font_size"),
            "",
            &mut e.font_size,
            8.0..=96.0,
            " px",
        );
        slider_row(
            ui,
            tr!("settings.editor.blur"),
            "",
            &mut e.blur_radius,
            2.0..=48.0,
            " px",
        );
        slider_row(
            ui,
            tr!("settings.editor.pixelate"),
            "",
            &mut e.pixelate_block,
            4..=64,
            " px",
        );

        group_title(ui, p, tr!("settings.editor.palette"));
        let mut remove: Option<usize> = None;
        let mut add = false;
        let mut reset = false;
        widgets::setting_row(
            ui,
            tr!("settings.editor.palette_colors"),
            tr!("settings.editor.palette_colors.desc"),
            |ui| {
                // The swatches, with Add Color and Reset under them, both right-aligned.
                let rtl = egui::Layout::right_to_left(egui::Align::Center);
                ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                    ui.with_layout(rtl, |ui| {
                        let palette = e.palette.clone();
                        // Right to left draws the first color rightmost; reverse so the stored order reads
                        // left to right.
                        for (i, hex) in palette.iter().enumerate().rev() {
                            let (changed, resp) = color_button(ui, hex);
                            if let Some(h) = changed {
                                // Keep the default color in sync when its swatch is edited.
                                if e.color.eq_ignore_ascii_case(hex) {
                                    e.color = h.clone();
                                }
                                e.palette[i] = h;
                            }
                            // Right-click or Delete removes (the last color stays).
                            let del =
                                resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Delete));
                            if (resp.secondary_clicked() || del) && e.palette.len() > 1 {
                                remove = Some(i);
                            }
                        }
                    });
                    ui.with_layout(rtl, |ui| {
                        reset = widgets::button(ui, tr!("settings.editor.reset")).clicked();
                        add = e.palette.len() < 12
                            && widgets::button(ui, tr!("settings.editor.add")).clicked();
                    });
                });
            },
        );
        if add {
            e.palette.push(uc::color_to_hex(accent));
        }
        if let Some(i) = remove
            && i < e.palette.len()
        {
            e.palette.remove(i);
        }
        if reset {
            e.palette = Config::default().editor.palette;
        }
        // The starting color is always one of the palette's.
        if (remove.is_some() || reset)
            && !e.palette.iter().any(|h| h.eq_ignore_ascii_case(&e.color))
        {
            e.color = e
                .palette
                .first()
                .cloned()
                .unwrap_or_else(|| "#ff8a3d".into());
        }
        // Each tool remembers the style it last used and would keep ignoring a new default,
        // so a change here starts every tool over from it.
        if defaults_before != (e.color.clone(), e.stroke_width) {
            e.tool_styles.clear();
        }
    }

    fn page_recording(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let p = uc::pal(shared);
        let ctx = ui.ctx().clone();
        let mut rescan = false;
        let loaded = self.devices.loaded;
        let mic_opts = device_options(&self.devices.mics, &shared.config.recording.mic_device);
        let cam_opts = device_options(&self.devices.cams, &shared.config.recording.webcam_device);
        let r = &mut shared.config.recording;
        group_title(ui, p, tr!("settings.recording.video"));
        combo_row(
            ui,
            "fps",
            tr!("settings.recording.fps"),
            tr!("settings.recording.fps.desc"),
            &mut r.fps,
            &as_refs(&fps_labels(&[30, 60, 120])),
        );
        widgets::setting_row(ui, tr!("settings.recording.bitrate"), "", |ui| {
            preset_combo(
                ui,
                "bitrate",
                &mut r.bitrate_kbps,
                QUALITY_KBPS,
                quality_label,
            );
        });
        slider_row(
            ui,
            tr!("settings.recording.countdown"),
            tr!("settings.recording.countdown.desc"),
            &mut r.countdown_seconds,
            0..=10,
            " s",
        );
        toggle_row(ui, tr!("settings.recording.clicks"), "", &mut r.show_clicks);
        toggle_row(
            ui,
            tr!("settings.recording.keys"),
            tr!("settings.recording.keys.desc"),
            &mut r.show_keys,
        );

        group_title(ui, p, tr!("settings.recording.audio_webcam"));
        toggle_row(
            ui,
            tr!("settings.recording.system_audio"),
            "",
            &mut r.system_audio,
        );
        toggle_row(ui, tr!("settings.recording.mic"), "", &mut r.microphone);
        // A device picker with a refresh button beside it (devices plugged in later).
        let dev_row = |ui: &mut Ui,
                       id: &str,
                       title: &str,
                       desc: &str,
                       value: &mut String,
                       opts: &[(String, String)],
                       enabled: bool|
         -> bool {
            let mut refresh = false;
            widgets::setting_row(ui, title, desc, |ui| {
                // Right to left: the button sits after the picker.
                ui.add_enabled_ui(loaded, |ui| {
                    refresh = widgets::icon_button(
                        ui,
                        Icon::Refresh,
                        tr!("settings.recording.refresh"),
                        false,
                    )
                    .clicked();
                });
                ui.add_enabled_ui(enabled, |ui| {
                    let cur = opts
                        .iter()
                        .find(|(v, _)| v == value)
                        .map(|(_, l)| l.as_str())
                        .unwrap_or(tr!("settings.recording.default_device"));
                    let combo = egui::ComboBox::from_id_salt(id)
                        .icon(widgets::combo_chevron)
                        .selected_text(cur.to_string())
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            crate::theme::popup_rows(ui);
                            for (v, l) in opts {
                                if ui.selectable_value(value, v.clone(), l.as_str()).clicked() {
                                    widgets::close_combo(ui);
                                }
                            }
                        });
                    widgets::combo_refocus(&combo.response);
                });
            });
            refresh
        };
        // Greyed out with their toggle, like Webcam Size.
        rescan |= ui
            .add_enabled_ui(r.microphone, |ui| {
                dev_row(
                    ui,
                    "mic_dev",
                    tr!("settings.recording.mic_device"),
                    if loaded {
                        tr!("settings.recording.mic_device.desc")
                    } else {
                        tr!("settings.recording.scanning")
                    },
                    &mut r.mic_device,
                    &mic_opts,
                    r.microphone,
                )
            })
            .inner;
        toggle_row(ui, tr!("settings.recording.webcam"), "", &mut r.webcam);
        rescan |= ui
            .add_enabled_ui(r.webcam, |ui| {
                dev_row(
                    ui,
                    "cam_dev",
                    tr!("settings.recording.webcam_device"),
                    if loaded {
                        ""
                    } else {
                        tr!("settings.recording.scanning")
                    },
                    &mut r.webcam_device,
                    &cam_opts,
                    r.webcam,
                )
            })
            .inner;
        ui.add_enabled_ui(r.webcam, |ui| {
            slider_row(
                ui,
                tr!("settings.recording.webcam_size"),
                "",
                &mut r.webcam_diameter,
                96..=360,
                " px",
            );
        });

        group_title(ui, p, tr!("settings.recording.gif"));
        combo_row(
            ui,
            "gif_fps",
            tr!("settings.recording.gif_fps"),
            "",
            &mut r.gif_fps,
            &as_refs(&fps_labels(&[10, 12, 15, 20, 25, 30])),
        );
        slider_row(
            ui,
            tr!("settings.recording.gif_width"),
            "",
            &mut r.gif_max_width,
            240..=1920,
            " px",
        );
        if rescan {
            self.devices.loaded = false;
            self.scan_devices(&ctx);
        }
    }

    fn history_rows(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let ctx = ui.ctx().clone();
        let p = uc::pal(shared);
        let shown_folder = shared.config.history_folder();
        let has_ocr = shared.ocr.is_some();
        let picking = self.folder_rx.is_some();
        let mut pick = false;
        let mut open = false;
        let mut reset = false;
        let custom = !shared.config.history.folder.is_empty();
        widgets::setting_row(
            ui,
            tr!("settings.history.folder"),
            &tr!(
                "settings.history.folder.desc",
                path = shown_folder.display()
            ),
            |ui| {
                ui.horizontal(|ui| {
                    if custom && widgets::button(ui, tr!("settings.history.use_default")).clicked()
                    {
                        reset = true;
                    }
                    if widgets::button(ui, tr!("settings.open")).clicked() {
                        open = true;
                    }
                    if widgets::button(
                        ui,
                        if picking {
                            tr!("settings.history.choosing")
                        } else {
                            tr!("settings.history.change")
                        },
                    )
                    .clicked()
                        && !picking
                    {
                        pick = true;
                    }
                });
            },
        );
        if pick {
            self.start_folder_pick(&ctx, shown_folder.clone());
        }
        if open && let Err(e) = stinkshot_platform::system::open_path(&shown_folder) {
            shared.outbox.push(Command::Notify {
                title: tr!("settings.history.open_failed").into(),
                body: crate::errors::report(
                    "open folder",
                    &e,
                    tr!("settings.history.open_failed.hint"),
                ),
                error: true,
            });
        }
        if reset {
            shared.config.history.folder.clear();
        }
        if has_ocr {
            toggle_row(
                ui,
                tr!("settings.history.ocr"),
                tr!("settings.history.ocr.desc"),
                &mut shared.config.history.ocr_index,
            );
        } else {
            // No language can read text: a switch would read On while nothing is indexed, and a
            // button that opens the right Windows page beats spelling out the path to it.
            widgets::setting_row(
                ui,
                tr!("settings.history.ocr"),
                tr!("settings.history.ocr.desc_missing"),
                |ui| {
                    if widgets::button(ui, tr!("settings.history.ocr.add_language")).clicked() {
                        open_windows_settings(LANGUAGE_SETTINGS_URI);
                    }
                },
            );
        }
        // A tighter limit makes the retention pass delete for good, so it is staged and
        // only saved by Apply. A looser one saves at once.
        let saved = (
            shared.config.history.keep_days,
            shared.config.history.max_gb,
        );
        let before = self
            .retention
            .as_ref()
            .map_or(saved, |r| (r.keep_days, r.max_gb));
        let mut shown = before;
        widgets::setting_row(
            ui,
            tr!("settings.history.keep"),
            tr!("settings.history.keep.desc"),
            |ui| {
                let combo = preset_combo(ui, "keep_days", &mut shown.0, KEEP_DAYS, days_label);
                if std::mem::take(&mut self.focus_retention) {
                    combo.request_focus();
                }
            },
        );
        widgets::setting_row(
            ui,
            tr!("settings.history.limit"),
            tr!("settings.history.limit.desc"),
            |ui| {
                preset_combo(ui, "max_gb", &mut shown.1, MAX_GB, gb_label);
            },
        );
        if shown != before {
            if retention_tighter(saved, shown) {
                self.stage_retention(&ctx, shared, shown);
            } else {
                shared.config.history.keep_days = shown.0;
                shared.config.history.max_gb = shown.1;
                self.retention = None;
            }
        }
        // While searching, the notice shows with either of its rows.
        if search::row_visible(
            tr!("settings.history.keep"),
            tr!("settings.history.keep.desc"),
        ) || search::row_visible(
            tr!("settings.history.limit"),
            tr!("settings.history.limit.desc"),
        ) {
            // The History folder changed under a staged change: count again in the new one.
            if let Some(r) = &self.retention
                && !std::sync::Arc::ptr_eq(&r.history, &shared.history)
            {
                let value = (r.keep_days, r.max_gb);
                let ctx = ui.ctx().clone();
                self.stage_retention(&ctx, shared, value);
            }
            self.retention_pending(ui, shared);
        }
        let h = &mut shared.config.history;
        toggle_row(
            ui,
            tr!("settings.history.originals"),
            tr!("settings.history.originals.desc"),
            &mut h.keep_editable,
        );
        if let Some(s) = &self.stats
            && !search::searching()
        {
            ui.add_space(2.0);
            ui.label(
                RichText::new(if s.count == 1 {
                    tr!("settings.history.stats_one", size = uc::fmt_bytes(s.bytes))
                } else {
                    tr!(
                        "settings.history.stats",
                        count = uc::fmt_thousands(s.count),
                        size = uc::fmt_bytes(s.bytes)
                    )
                })
                .size(crate::theme::pt(ui.ctx(), 12.0))
                .color(p.text_tertiary),
            );
        }
    }

    /// Under the retention rows while a tighter value is staged: what it would delete now,
    /// with Apply (saves it; the retention pass then deletes) and Cancel.
    fn retention_pending(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let Some(r) = &mut self.retention else {
            return;
        };
        if let Some(rx) = &r.rx {
            match rx.try_recv() {
                Ok(found) => {
                    r.preview = found.map_or(RetentionPreview::Failed, |(n, bytes)| {
                        RetentionPreview::Known(n, bytes)
                    });
                    r.rx = None;
                }
                Err(TryRecvError::Disconnected) => {
                    r.preview = RetentionPreview::Failed;
                    r.rx = None;
                }
                Err(TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
            }
        }
        let p = uc::pal(shared);
        let checking = r.preview == RetentionPreview::Checking;
        let text = retention_pending_text(&r.preview);
        let value = (r.keep_days, r.max_gb);
        let (mut apply, mut cancel) = (false, false);
        egui::Frame::new()
            .fill(uc::with_alpha(p.danger, 28))
            .stroke(Stroke::new(1.0, uc::with_alpha(p.danger, 110)))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(18, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    if checking {
                        crate::logo_anim::spinner(ui, 14.0);
                    }
                    ui.label(
                        RichText::new(text)
                            .size(crate::theme::pt(ui.ctx(), 13.0))
                            .color(p.text),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    // Apply waits for the count, so it is never pressed blind.
                    apply = ui
                        .add_enabled_ui(!checking, |ui| {
                            widgets::button(ui, tr!("settings.history.apply"))
                        })
                        .inner
                        .clicked();
                    cancel = widgets::button(ui, tr!("settings.history.cancel")).clicked();
                });
            });
        if apply {
            shared.config.history.keep_days = value.0;
            shared.config.history.max_gb = value.1;
        }
        if apply || cancel {
            self.retention = None;
            // Both buttons go away: the keyboard goes back up to the rows they belong to.
            self.focus_retention = true;
            ui.ctx().request_repaint();
        }
    }

    fn page_history(&mut self, ui: &mut Ui, shared: &mut Shared) {
        self.history_rows(ui, shared);
    }

    /// Privacy: the update check toggle (its home is About) and Clipboard History.
    fn page_privacy(&mut self, ui: &mut Ui, shared: &mut Shared) {
        if !crate::update::store_build() {
            update_toggle(ui, shared);
        }
        if clipboard::HISTORY_MARKERS_SUPPORTED {
            toggle_row(
                ui,
                tr!("settings.privacy.clipboard_history"),
                tr!("settings.privacy.clipboard_history.desc"),
                &mut shared.config.privacy.clipboard_history,
            );
        }
    }

    /// About's Updates group: Check for Updates, then either the newer release or (while
    /// checks are on) the last check's status with Check Now. The Store build gets one line.
    fn update_rows(&mut self, ui: &mut Ui, shared: &mut Shared) {
        use crate::state::UpdateState;
        let p = uc::pal(shared);
        group_title(ui, p, tr!("settings.about.updates"));
        if crate::update::store_build() {
            widgets::setting_row(ui, tr!("settings.about.update.store"), "", |_| {});
            return;
        }
        update_toggle(ui, shared);
        if shared.update != UpdateState::None {
            self.update_requested = None;
            self.update_row(ui, shared);
            return;
        }
        if !shared.config.privacy.check_for_updates {
            self.update_requested = None;
            return;
        }
        let last = shared.config.privacy.last_update_check;
        // "Checking" until the answer lands (a new last-check time or a failure).
        let checking = self.update_requested.is_some_and(|(at, before)| {
            at.elapsed() < CHECK_TIMEOUT && last == before && !shared.update_check_failed
        });
        if checking {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        } else {
            self.update_requested = None;
        }
        let title = update_status_title(checking, shared.update_check_failed, last);
        let desc = last_check_text(last, chrono::Utc::now());
        let mut check = false;
        widgets::setting_row(ui, title, &desc, |ui| {
            ui.add_enabled_ui(!checking, |ui| {
                check = widgets::button(ui, tr!("settings.about.update.check_now")).clicked();
            });
        });
        if check {
            // The failure belongs to the previous check.
            shared.update_check_failed = false;
            shared.outbox.push(Command::CheckForUpdates);
            self.update_requested = Some((Instant::now(), last));
        }
    }

    /// The newer release: What's New and Update Now (Download for a portable copy), or the
    /// download's progress.
    fn update_row(&mut self, ui: &mut Ui, shared: &mut Shared) {
        use crate::state::UpdateState;
        let (tag, desc) = match &shared.update {
            UpdateState::None => return,
            UpdateState::Available {
                tag,
                self_update: true,
            }
            | UpdateState::Downloading { tag, .. }
            | UpdateState::Installing { tag } => {
                (tag.clone(), tr!("settings.about.update.ready.desc"))
            }
            UpdateState::Ready { tag } => (tag.clone(), tr!("settings.about.update.waits.desc")),
            UpdateState::Available { tag, .. } => {
                (tag.clone(), tr!("settings.about.update.page.desc"))
            }
        };
        let state = shared.update.clone();
        let (mut install, mut whats_new) = (false, false);
        widgets::setting_row(
            ui,
            &tr!("settings.about.update.ready", tag = tag),
            desc,
            |ui| match &state {
                UpdateState::Available { self_update, .. } => {
                    // Right to left: the accent button ends the row.
                    let label = if *self_update {
                        tr!("settings.about.update.update_now")
                    } else {
                        tr!("settings.about.update.download")
                    };
                    install = widgets::accent_button(ui, label).clicked();
                    whats_new =
                        widgets::button(ui, tr!("settings.about.update.whats_new")).clicked();
                }
                UpdateState::Downloading { percent, .. } => {
                    ui.label(tr!("settings.about.update.downloading", pct = percent));
                    crate::logo_anim::spinner(ui, 14.0);
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
                UpdateState::Ready { .. } => {
                    ui.label(tr!("settings.about.update.waits"));
                }
                UpdateState::Installing { .. } => {
                    ui.label(tr!("settings.about.update.installing"));
                    crate::logo_anim::spinner(ui, 14.0);
                }
                UpdateState::None => {}
            },
        );
        if install {
            shared.outbox.push(Command::InstallUpdate);
        }
        if whats_new {
            shared.outbox.push(Command::OpenReleaseNotes);
        }
    }

    fn page_about(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let p = uc::pal(shared);
        if !search::searching() {
            let (r, text) = crate::logo_anim::header(
                ui,
                theme::semibold(22.0),
                uc::font(13.0),
                p.text,
                p.text_secondary,
            );
            crate::a11y::painted_label(ui, "version", r, &text);
        }
        self.update_rows(ui, shared);

        group_title(ui, p, tr!("settings.about.project"));
        let copied = self
            .copied_url_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        let mut open = false;
        let mut copy = false;
        widgets::setting_row(ui, tr!("settings.about.source"), REPO_URL, |ui| {
            ui.horizontal(|ui| {
                if widgets::button(
                    ui,
                    if copied {
                        tr!("settings.about.copied")
                    } else {
                        tr!("settings.about.copy_link")
                    },
                )
                .clicked()
                {
                    copy = true;
                }
                if widgets::button(ui, tr!("settings.open")).clicked() {
                    open = true;
                }
            });
        });
        if open
            && let Err(e) = stinkshot_platform::system::open_path(std::path::Path::new(REPO_URL))
        {
            shared.outbox.push(Command::Notify {
                title: tr!("settings.about.link_failed").into(),
                body: crate::errors::report(
                    "open link",
                    &e,
                    tr!("settings.about.link_failed.hint"),
                ),
                error: true,
            });
        }
        if copy {
            match stinkshot_platform::clipboard::set_text(REPO_URL) {
                Ok(()) => self.copied_url_at = Some(Instant::now()),
                Err(e) => shared.outbox.push(Command::Notify {
                    title: tr!("settings.about.copy_failed").into(),
                    body: crate::workers::clipboard_text_error(&e),
                    error: true,
                }),
            }
        }
        if copied {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }

        group_title(ui, p, tr!("settings.about.troubleshooting"));
        let now = crate::logger::now_unix();
        let until = shared.config.general.detailed_logging_until;
        let mut detailed = crate::logger::detailed_active(until, now);
        let detailed_desc = match until.and_then(|u| chrono::DateTime::from_timestamp(u, 0)) {
            Some(t) if detailed => tr!("settings.about.detailed.on").replace(
                "{time}",
                &t.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string(),
            ),
            _ => tr!("settings.about.detailed.desc").to_string(),
        };
        let was = detailed;
        toggle_row(
            ui,
            tr!("settings.about.detailed"),
            &detailed_desc,
            &mut detailed,
        );
        if detailed != was {
            shared.config.general.detailed_logging_until =
                detailed.then_some(now + crate::logger::DETAILED_HOURS * 3600);
        }
        let (mut save_diag, mut report) = (false, false);
        widgets::setting_row(
            ui,
            tr!("settings.about.report"),
            tr!("settings.about.report.desc"),
            |ui| {
                // Right to left: Save Diagnostics, then Open Issues.
                report = widgets::button(ui, tr!("settings.about.report.open")).clicked();
                save_diag = widgets::button(ui, tr!("settings.about.diagnostics.save"))
                    .on_hover_text(tr!("settings.about.diagnostics.tip"))
                    .clicked();
            },
        );
        if save_diag {
            shared.outbox.push(Command::SaveDiagnostics);
        }
        // The browser opens the page; Stinkshot itself requests nothing.
        if report {
            shared.outbox.push(Command::OpenUrl(ISSUES_URL.into()));
        }
    }
}

/// Check for Updates, on About and mirrored on Privacy.
fn update_toggle(ui: &mut Ui, shared: &mut Shared) {
    toggle_row(
        ui,
        tr!("settings.about.update.toggle"),
        tr!("settings.about.update.toggle.desc"),
        &mut shared.config.privacy.check_for_updates,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_detection_is_order_and_case_insensitive() {
        // Window shares its combination with scrolling ("Control+Alt+KeyS").
        let h = Hotkeys {
            window: "alt+control+keys".into(),
            ..Hotkeys::default()
        };
        assert_eq!(
            conflicts_with(&h, HotkeyField::Scrolling),
            vec![HotkeyField::Window]
        );
        assert_eq!(
            conflicts_with(&h, HotkeyField::Window),
            vec![HotkeyField::Scrolling]
        );
        assert!(conflicts_with(&h, HotkeyField::Region).is_empty());
    }

    #[test]
    fn second_record_hotkey_conflicts_and_is_replaced_with_record() {
        let mut h = Hotkeys {
            record_alt: "Control+Alt+KeyS".into(),
            ..Hotkeys::default()
        };
        assert_eq!(
            conflicts_with(&h, HotkeyField::Scrolling),
            vec![HotkeyField::Record]
        );
        assert_eq!(
            conflicts_with(&h, HotkeyField::Record),
            vec![HotkeyField::Scrolling]
        );
        // Another field keeps the second key; a new Record key replaces both.
        set_hotkey(&mut h, HotkeyField::Ocr, "Alt+F1".into());
        assert_eq!(h.record_alt, "Control+Alt+KeyS");
        set_hotkey(&mut h, HotkeyField::Record, "Alt+F2".into());
        assert_eq!((h.record.as_str(), h.record_alt.as_str()), ("Alt+F2", ""));
    }

    #[test]
    fn unbound_fields_never_conflict() {
        let mut h = Hotkeys::default();
        h.window.clear();
        h.ocr.clear();
        assert!(conflicts_with(&h, HotkeyField::Window).is_empty());
        assert!(conflicts_with(&h, HotkeyField::Ocr).is_empty());
    }

    #[test]
    fn defaults_have_no_conflicts() {
        let h = Hotkeys::default();
        for f in HOTKEY_FIELDS {
            assert!(conflicts_with(&h, f).is_empty(), "{f:?}");
        }
    }

    #[test]
    fn shell_errors_match_raw_or_friendly_prefix() {
        let errors = vec![
            "Control+Shift+KeyS: already in use".to_string(),
            "Alt+Print Screen: invalid".to_string(),
        ];
        assert_eq!(
            error_for(&errors, "Control+Shift+KeyS"),
            Some("Control+Shift+KeyS: already in use")
        );
        assert_eq!(
            error_for(&errors, "Alt+PrintScreen"),
            Some("Alt+Print Screen: invalid")
        );
        assert_eq!(error_for(&errors, "Control+KeyT"), None);
        assert_eq!(error_for(&errors, ""), None);
        // A shorter key is not a prefix match of a longer one.
        let errors =
            vec!["Alt+Print Screen (Window) is already used by another program.".to_string()];
        assert_eq!(error_for(&errors, "Alt+P"), None);
        assert!(error_for(&errors, "Alt+PrintScreen").is_some());
    }

    #[test]
    fn check_again_only_for_keys_windows_refused() {
        let in_use = tr!(
            "shell.hotkey.in_use",
            key = "Ctrl+F9",
            action = "Full Screen",
            phrase = tr!("shell.hotkey.phrase.in_use")
        );
        let refused = tr!(
            "shell.hotkey.not_registered",
            key = "Ctrl+F9",
            action = "Full Screen",
            phrase = tr!("shell.hotkey.phrase.not_registered")
        );
        let invalid = tr!(
            "shell.hotkey.invalid",
            key = "Ctrl+F9",
            action = "Full Screen",
            phrase = tr!("shell.hotkey.phrase.invalid")
        );
        assert_eq!(retry_status(&[]), None);
        assert_eq!(retry_status(std::slice::from_ref(&invalid)), None);
        assert_eq!(
            retry_status(&[invalid, refused.clone()]),
            Some(tr!("settings.hotkeys.no_change"))
        );
        assert_eq!(
            retry_status(&[refused, in_use]),
            Some(tr!("settings.hotkeys.still_in_use"))
        );
    }

    #[test]
    fn device_options_keep_missing_selection() {
        let detected = vec!["Mic A".to_string(), "Mic B".to_string()];
        let o = device_options(&detected, "Mic B");
        assert_eq!(o.len(), 3);
        assert_eq!(o[0].0, "");
        let o = device_options(&detected, "USB Mic");
        assert_eq!(o.last().map(|x| x.1.as_str()), Some("USB Mic (Not Found)"));
        assert_eq!(device_options(&[], "").len(), 1);
    }

    #[test]
    fn retention_labels() {
        assert_eq!(days_label(0), "Forever");
        assert_eq!(days_label(1), "1 Day");
        assert_eq!(days_label(90), "3 Months");
        assert_eq!(days_label(365), "1 Year");
        assert_eq!(days_label(45), "45 Days");
        assert_eq!(gb_label(0.0), "No Limit");
        assert_eq!(gb_label(5.0), "5 GB");
        assert_eq!(gb_label(2.5), "2.5 GB");
        assert_eq!(quality_label(16000), "High (16 Mbps)");
        assert_eq!(quality_label(24500), "24.5 Mbps");
        // Every preset has its own label.
        let days: std::collections::HashSet<_> = KEEP_DAYS.iter().map(|d| days_label(*d)).collect();
        assert_eq!(days.len(), KEEP_DAYS.len());
    }

    #[test]
    fn only_tighter_retention_is_staged() {
        // Days: 0 is Forever, so any number is tighter than it and fewer days are tighter.
        assert!(retention_tighter((0, 0.0), (1, 0.0)));
        assert!(retention_tighter((30, 0.0), (7, 0.0)));
        assert!(!retention_tighter((30, 0.0), (90, 0.0)));
        assert!(!retention_tighter((30, 0.0), (0, 0.0)));
        // Size: 0 is No Limit.
        assert!(retention_tighter((0, 0.0), (0, 5.0)));
        assert!(retention_tighter((0, 10.0), (0, 5.0)));
        assert!(!retention_tighter((0, 5.0), (0, 10.0)));
        assert!(!retention_tighter((0, 5.0), (0, 0.0)));
        // One limit looser does not excuse the other being tighter.
        assert!(retention_tighter((30, 5.0), (90, 1.0)));
        assert!(!retention_tighter((30, 5.0), (30, 5.0)));
        assert_eq!(gb_to_bytes(1.0), 1 << 30);
        assert_eq!(gb_to_bytes(-1.0), 0);
    }

    #[test]
    fn retention_pending_wording() {
        let many = retention_pending_text(&RetentionPreview::Known(1200, 3 << 30));
        assert!(many.starts_with("Applying this permanently deletes 1,200 captures ("));
        let one = retention_pending_text(&RetentionPreview::Known(1, 1 << 20));
        assert!(one.contains("deletes 1 capture ("), "{one}");
        assert_eq!(
            retention_pending_text(&RetentionPreview::Known(0, 0)),
            "Nothing would be deleted right now."
        );
    }

    #[test]
    fn several_hotkeys_in_use_share_one_banner_line() {
        let in_use = |key: &str| {
            tr!(
                "shell.hotkey.in_use",
                key = key,
                action = "Region",
                phrase = tr!("shell.hotkey.phrase.in_use")
            )
        };
        let invalid = tr!(
            "shell.hotkey.invalid",
            key = "Ctrl+F9",
            action = "Full Screen",
            phrase = tr!("shell.hotkey.phrase.invalid")
        );
        // One: the shell's own sentence.
        let one = vec![in_use("Ctrl+F1"), invalid.clone()];
        assert_eq!(hotkey_banner(&one), one.join("\n"));
        let many = vec![in_use("Ctrl+F1"), invalid.clone(), in_use("Ctrl+F2")];
        assert_eq!(
            hotkey_banner(&many),
            format!(
                "2 hotkeys are used by another program. Close it or pick other keys.\n{invalid}"
            )
        );
        assert_eq!(hotkey_banner(&[]), "");
    }

    #[test]
    fn last_check_text_buckets() {
        let now = chrono::Utc::now();
        assert_eq!(last_check_text(None, now), "");
        assert_eq!(last_check_text(Some(now), now), "Last checked just now.");
        assert_eq!(
            last_check_text(Some(now - chrono::Duration::minutes(5)), now),
            "Last checked 5 min ago."
        );
        assert_eq!(
            last_check_text(Some(now - chrono::Duration::hours(3)), now),
            "Last checked 3 h ago."
        );
        assert_eq!(
            last_check_text(Some(now - chrono::Duration::days(2)), now),
            "Last checked 2 days ago."
        );
    }

    #[test]
    fn every_field_round_trips_through_accessors() {
        let mut h = Hotkeys::default();
        for (i, f) in HOTKEY_FIELDS.iter().enumerate() {
            *f.hotkey_mut(&mut h) = format!("KeyF{i}");
        }
        for (i, f) in HOTKEY_FIELDS.iter().enumerate() {
            assert_eq!(f.hotkey(&h), &format!("KeyF{i}"));
        }
    }

    #[test]
    fn snip_status_lines() {
        let mut h = Hotkeys::default();
        let (s, t) = snip_status_line(&SnipStatus::Off, &h);
        assert!(s.is_empty() && t == Tone::Neutral, "{s}");
        h.replace_snipping_tool = true;
        let (s, t) = snip_status_line(&SnipStatus::Active, &h);
        assert_eq!(t, Tone::Good);
        assert_eq!(s, "Active");
        let why = SnipStatus::Unavailable("Nope. Try again.".into());
        assert_eq!(
            snip_status_line(&why, &h),
            ("Nope. Try again.".to_string(), Tone::Bad)
        );
        assert_eq!(snip_status_line(&SnipStatus::Off, &h).1, Tone::Neutral);
        // No PrintScreen binding: a note says PrtSc still opens the Snipping Tool.
        assert_eq!(snip_prtsc_note(&h), None);
        for f in HOTKEY_FIELDS {
            f.hotkey_mut(&mut h).clear();
        }
        assert!(snip_prtsc_note(&h).is_some_and(|n| n.contains("No hotkey uses Print Screen")));
        h.replace_snipping_tool = false;
        assert_eq!(snip_prtsc_note(&h), None);
        assert_eq!(
            snip_status_line(&SnipStatus::Active, &h).0,
            "Turning off\u{2026}"
        );
    }

    #[test]
    fn snip_chord_rows() {
        let (t, d) = snip_chord_row(SnipChord::Region, HotkeyField::Region, true);
        assert_eq!(t, "Snipping Tool Snip");
        assert_eq!(d, "Opens Stinkshot (Region).");
        let (t, d) = snip_chord_row(SnipChord::Record, HotkeyField::Record, false);
        assert_eq!(t, "Snipping Tool Recording");
        assert_eq!(d, "Opens Snipping Tool.");
    }
}
