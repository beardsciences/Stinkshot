//! `%APPDATA%\Stinkshot\config.toml`. Every field has a serde default so old or partial
//! files always load. Unknown keys are ignored. The settings UI edits this struct and calls
//! `save`; nothing else writes the file.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::image::ImageFormat;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub hotkeys: Hotkeys,
    pub capture: Capture,
    pub editor: Editor,
    pub recording: Recording,
    pub history: HistoryCfg,
    pub privacy: Privacy,
    pub pins: Pins,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub start_with_windows: bool,
    /// Edit with Stinkshot in Explorer's right-click menu for pictures.
    pub explorer_menu: bool,
    /// "system" | "dark" | "light"
    pub theme: String,
    /// UI language: "system" (Windows locale), a code like "en", or "pseudo".
    pub language: String,
    /// Hex like "#7fd36a".
    pub accent: String,
    pub copy_to_clipboard: bool,
    pub show_toast: bool,
    pub toast_seconds: u32,
    pub play_sound: bool,
    /// Keep Stinkshot's overlay, toasts and recording bar out of screen captures (its own
    /// and other apps'). Off: they show up in screenshots and recordings.
    pub hide_from_captures: bool,
    /// The first-run tour was shown (or skipped). Settings > About > Show Tour reopens it.
    pub tour_seen: bool,
    /// The version that last ran with this config, for the "Updated to" toast. Empty before
    /// 0.1.3 wrote it.
    pub last_version: String,
    /// Detailed Logging (Settings > About) is on until this time, unix seconds. None: off.
    pub detailed_logging_until: Option<i64>,
}

/// Hotkey strings use the `global-hotkey` crate's format, e.g. "PrintScreen",
/// "Alt+PrintScreen", "Ctrl+Shift+KeyS". Empty string = unbound.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub take_over_printscreen: bool,
    /// Route the Snipping Tool shortcuts (Win+Shift+S, Win+Shift+R, and PrintScreen through
    /// the takeover) to Stinkshot with a low-level keyboard hook. Off by default.
    pub replace_snipping_tool: bool,
    pub region: String,
    pub window: String,
    pub fullscreen: String,
    pub scrolling: String,
    pub ocr: String,
    pub repeat_last_region: String,
    /// Region After Delay. Unbound by default.
    pub delayed_region: String,
    /// Record (one command since Dec 2026; MP4 or GIF is picked when saving).
    pub record: String,
    /// A second Record hotkey: a custom Record GIF hotkey carried over from before Record
    /// was one command. Empty = none. Setting or clearing Record in Settings clears it.
    pub record_alt: String,
    /// Read only to migrate files from before one Record command (Dec 2026). Never written;
    /// `migrate_record_hotkeys` folds them into `record` and `record_alt`.
    #[serde(skip_serializing)]
    pub record_mp4: Option<String>,
    #[serde(skip_serializing)]
    pub record_gif: Option<String>,
    /// Standalone color picker (empty = no hotkey; also in the tray menu).
    pub pick_color: String,
    /// Capture the text selected in the focused app (UI Automation). Empty = no hotkey.
    pub selected_text: String,
    /// Same, grown to whole paragraphs. Empty = no hotkey.
    pub selected_paragraph: String,
    /// Pin the picture or text on the clipboard. Empty = no hotkey.
    pub pin_clipboard: String,
    /// Open the History window. Empty = no hotkey (the default).
    pub open_history: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capture {
    /// Draw the pointer into the pixels of captures that skip the editor (quick window and
    /// full-screen captures, scrolling, CLI), and of editor captures when `cursor_object`
    /// is off.
    pub include_cursor: bool,
    /// In the editor (region overlay, full screen with the editor on), keep the pointer as a
    /// movable object, selected at first so Del removes it. Overrides `include_cursor` there.
    pub cursor_object: bool,
    pub snap_to_elements: bool,
    pub show_loupe: bool,
    /// The region overlay's hint bar lists keys (status text shows either way).
    pub show_key_hints: bool,
    /// Window captures keep the real Windows 11 corners (transparent). No settings row since
    /// Nov 2026: it is how the window looks, so it stays on; kept so a file can turn it off.
    pub window_rounded_corners: bool,
    /// Window captures get the Beautify frame (`[editor.beautify]`).
    pub beautify_window: bool,
    /// Read only to migrate files from before `beautify_window` (Nov 2026): the old drop
    /// shadow and padded background frame of window captures. Never written; `normalize`
    /// folds them into `beautify_window` and `[editor.beautify]`.
    #[serde(skip_serializing)]
    pub window_shadow: Option<bool>,
    #[serde(skip_serializing)]
    pub window_padding: Option<bool>,
    #[serde(skip_serializing)]
    pub window_padding_px: Option<u32>,
    #[serde(skip_serializing)]
    pub window_padding_color: Option<String>,
    pub format: ImageFormat,
    pub jpeg_quality: u8,
    /// See `naming::file_name` for tokens.
    pub filename_pattern: String,
    pub scroll_max_height: u32,
    pub scroll_delay_ms: u32,
    /// Scrolling capture scrolls to the top first, so it gets the whole page.
    pub scroll_from_top: bool,
    /// Region After Delay: seconds before the screen freezes (1..=30).
    pub delay_seconds: u32,
    pub last_region: Option<crate::geom::PxRect>,
    /// Window and full-screen captures open in the editor first. Off: they are finished
    /// right away (clipboard, history, toast) and the toast's Edit opens the editor.
    pub open_editor_after_capture: bool,
    /// What confirming a selected region (Enter) does in the region overlay.
    pub after_region: AfterRegion,
}

/// Region overlay: what happens once a region is selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AfterRegion {
    /// Annotate on the frozen screen; Enter copies.
    #[default]
    Annotate,
    /// Enter unfreezes the screen and opens the capture in an Editor Window.
    Window,
    /// Selecting a region unfreezes the screen and opens it in an Editor Window at once.
    Instant,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Editor {
    pub color: String,
    pub stroke_width: f32,
    pub font_size: f32,
    pub blur_radius: f32,
    pub pixelate_block: u32,
    pub palette: Vec<String>,
    /// Last style picked in Find Sensitive Info: "box", "blur" or "pixelate".
    pub smart_redact_style: String,
    /// Last colors used in the editor, newest first (at most 6), as hex.
    pub recent_colors: Vec<String>,
    /// Color and stroke width each editor tool last used, keyed by tool ("arrow", "rect",
    /// "redact", ...). Tools without an entry start from `color` / `stroke_width`.
    pub tool_styles: std::collections::BTreeMap<String, ToolStyle>,
    /// Highlighter draws boxes instead of freehand strokes (Shift while dragging draws the
    /// other mode).
    pub highlighter_box: bool,
    /// Color picker copy format: "hex", "rgb" or "hsl".
    pub picker_format: String,
    /// Colors picked with the color picker (C in the overlay, Pick Color), newest first, hex.
    pub picker_recent: Vec<String>,
    /// Beautify frame for sharing (applied at export when enabled).
    pub beautify: crate::beautify::Beautify,
    /// The editor tool picked last (a tool key like "arrow"; empty = Select). The editor
    /// opens with it, and the region overlay switches to it once a region is selected.
    pub last_tool: String,
    /// The emoji the Stamp tool placed last (empty = the first one).
    pub stamp: String,
}

/// A tool's remembered color (hex) and stroke width.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolStyle {
    pub color: String,
    pub width: f32,
}

impl Default for ToolStyle {
    fn default() -> Self {
        Self {
            color: "#ff8a3d".into(),
            width: 4.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recording {
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub system_audio: bool,
    pub microphone: bool,
    /// Empty = default device.
    pub mic_device: String,
    pub webcam: bool,
    /// Empty = default device.
    pub webcam_device: String,
    pub webcam_diameter: u32,
    pub show_clicks: bool,
    pub show_keys: bool,
    pub countdown_seconds: u32,
    pub gif_fps: u32,
    pub gif_max_width: u32,
    /// The format the trim window saved last: its primary button, Enter, and Save Untrimmed
    /// when the window is closed.
    pub last_format: VideoFormat,
}

/// What a recording is saved as. Recordings are always captured as MP4 (H.264, audio);
/// a GIF is made from that at export with `gif_fps` and `gif_max_width`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoFormat {
    #[default]
    Mp4,
    Gif,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryCfg {
    /// Empty = `%USERPROFILE%\Pictures\Stinkshot`.
    pub folder: String,
    pub ocr_index: bool,
    /// 0 = keep forever.
    pub keep_days: u32,
    /// 0 = no size cap.
    pub max_gb: f32,
    /// Keep the unannotated original + annotation sidecar so captures stay re-editable.
    /// NOTE: the original contains pixels that were later redacted; it never leaves the PC.
    pub keep_editable: bool,
}

/// Pinned captures (always-on-top image windows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pins {
    /// Pins are normal app windows: listed in Alt+Tab, Task View and the taskbar (still
    /// always on top). Off: tool windows that stay out of those.
    pub show_in_task_view: bool,
    /// The pin toolbar is always shown in a strip above the image. Off: it appears on hover
    /// over the image.
    pub always_show_toolbar: bool,
}

impl Default for Pins {
    fn default() -> Self {
        Self {
            show_in_task_view: true,
            always_show_toolbar: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Privacy {
    /// The one and only network feature. Off by default.
    pub check_for_updates: bool,
    pub last_update_check: Option<chrono::DateTime<chrono::Utc>>,
    /// Let Windows clipboard history (Win+V) keep what Stinkshot copies. Off by default:
    /// captures often hold things that should not linger there.
    pub clipboard_history: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            start_with_windows: false,
            explorer_menu: false,
            theme: "system".into(),
            language: "system".into(),
            accent: "#7fd36a".into(),
            copy_to_clipboard: true,
            show_toast: true,
            toast_seconds: 6,
            play_sound: false,
            hide_from_captures: true,
            tour_seen: false,
            last_version: String::new(),
            detailed_logging_until: None,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            take_over_printscreen: true,
            replace_snipping_tool: false,
            region: "PrintScreen".into(),
            window: "Alt+PrintScreen".into(),
            fullscreen: "Control+PrintScreen".into(),
            scrolling: "Control+Alt+KeyS".into(),
            ocr: "Control+Alt+KeyT".into(),
            repeat_last_region: "Shift+PrintScreen".into(),
            record: "Control+Alt+KeyR".into(),
            record_alt: String::new(),
            record_mp4: None,
            record_gif: None,
            pick_color: String::new(),
            delayed_region: String::new(),
            selected_text: String::new(),
            selected_paragraph: String::new(),
            pin_clipboard: String::new(),
            open_history: String::new(),
        }
    }
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            include_cursor: false,
            cursor_object: true,
            snap_to_elements: true,
            show_loupe: true,
            show_key_hints: true,
            window_rounded_corners: true,
            beautify_window: false,
            window_shadow: None,
            window_padding: None,
            window_padding_px: None,
            window_padding_color: None,
            format: ImageFormat::Png,
            jpeg_quality: 90,
            filename_pattern: "Stinkshot_{yyyy}-{MM}-{dd}_{HH}-{mm}-{ss}".into(),
            scroll_max_height: 30000,
            scroll_delay_ms: 120,
            scroll_from_top: true,
            delay_seconds: 5,
            last_region: None,
            open_editor_after_capture: false,
            after_region: AfterRegion::Annotate,
        }
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            color: "#ff8a3d".into(),
            stroke_width: 4.0,
            font_size: 20.0,
            blur_radius: 12.0,
            pixelate_block: 12,
            palette: [
                "#ff8a3d", "#ff5a52", "#ffd166", "#7fd36a", "#4cc2ff", "#c49cff", "#ffffff",
                "#111111",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            smart_redact_style: "box".into(),
            recent_colors: Vec::new(),
            tool_styles: Default::default(),
            highlighter_box: false,
            picker_format: "hex".into(),
            picker_recent: Vec::new(),
            beautify: Default::default(),
            last_tool: String::new(),
            stamp: String::new(),
        }
    }
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            fps: 60,
            bitrate_kbps: 16000,
            system_audio: true,
            microphone: false,
            mic_device: String::new(),
            webcam: false,
            webcam_device: String::new(),
            webcam_diameter: 180,
            show_clicks: true,
            // Off until asked for: it puts keys on screen in every recording.
            show_keys: false,
            countdown_seconds: 3,
            gif_fps: 15,
            gif_max_width: 960,
            last_format: VideoFormat::Mp4,
        }
    }
}

impl Default for HistoryCfg {
    fn default() -> Self {
        Self {
            folder: String::new(),
            ocr_index: true,
            keep_days: 0,
            max_gb: 0.0,
            keep_editable: true,
        }
    }
}

/// Development profile: when `STINKSHOT_PROFILE=<name>` is set, the app uses
/// `%APPDATA%\Stinkshot-<name>`, `Pictures\Stinkshot-<name>`, and its own single-instance
/// mutex and IPC window, so a dev build can run beside the user's real instance without
/// touching its config or history. Returns "" (normal) or "-<name>" (ASCII alnum, '-', '_').
pub fn profile_suffix() -> String {
    // A build can carry a default profile (`STINKSHOT_BUILD_PROFILE` at compile time): the
    // local test Store package uses it to run beside an installed copy. Release builds set none.
    std::env::var("STINKSHOT_PROFILE")
        .ok()
        .or_else(|| option_env!("STINKSHOT_BUILD_PROFILE").map(str::to_string))
        .map(|p| {
            p.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(32)
                .collect::<String>()
        })
        .filter(|p| !p.is_empty())
        .map(|p| format!("-{p}"))
        .unwrap_or_default()
}

/// The default `capture.filename_pattern` written by builds that spelled the name "StinkShot".
const LEGACY_FILENAME_PATTERN: &str = "StinkShot_{yyyy}-{MM}-{dd}_{HH}-{mm}-{ss}";

/// The default Record GIF hotkey from before one Record command (Dec 2026).
const LEGACY_RECORD_GIF: &str = "Control+Alt+KeyG";

impl Config {
    /// `%APPDATA%\Stinkshot` (plus the dev profile suffix, see `profile_suffix`).
    pub fn dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| directories::BaseDirs::new().map(|d| d.config_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join(format!("Stinkshot{}", profile_suffix()))
    }
    pub fn path() -> PathBuf {
        Self::dir().join("config.toml")
    }
    /// Load from `path()`; missing file -> defaults (and writes them). A setting with a
    /// value that cannot be used, or a line that is no TOML, costs only that setting. A file
    /// that is there but cannot be read (locked, no access) gives defaults for now.
    pub fn load() -> (Config, Option<LoadProblem>) {
        let (cfg, problem) = Self::load_or_repair(&Self::path());
        UNREAD.store(
            problem == Some(LoadProblem::Unread),
            std::sync::atomic::Ordering::SeqCst,
        );
        (cfg, problem)
    }

    fn load_or_repair(path: &Path) -> (Config, Option<LoadProblem>) {
        // Not `exists`: that also says no when the folder cannot be looked into.
        if matches!(path.try_exists(), Ok(false)) {
            let cfg = Config::default();
            if let Err(e) = cfg.save_to(path) {
                log::warn!(
                    "could not write default config to {}: {e:#}",
                    path.display()
                );
            }
            return (cfg, None);
        }
        let bad = match Self::load_from(path) {
            Ok(cfg) => {
                // Rewrite a file that still has settings a migration replaced, so the old
                // keys cannot win over a later hand edit of the new ones.
                if Self::has_legacy_keys(path)
                    && let Err(e) = cfg.save_to(path)
                {
                    log::warn!("could not rewrite migrated config: {e:#}");
                }
                return (cfg, None);
            }
            Err(e) if e.chain().any(|c| c.is::<std::io::Error>()) => {
                // Not a bad file: one this run could not get at. Leave it exactly as it is.
                log::error!(
                    "config {} could not be read: {e:#}; using defaults for now",
                    path.display()
                );
                return (Config::default(), Some(LoadProblem::Unread));
            }
            Err(e) => e,
        };
        let salvaged = Self::read_text(path).ok().and_then(|t| Self::salvage(&t));
        let all = salvaged.is_none();
        let cfg = match salvaged {
            Some((cfg, dropped)) => {
                log::error!(
                    "config {}: {bad:#}; reset to default: {}",
                    path.display(),
                    dropped.join(", ")
                );
                cfg
            }
            None => {
                log::error!("config {} is unusable: {bad:#}", path.display());
                Config::default()
            }
        };
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let mut name = path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(format!(".bad-{stamp}"));
        let backup = path.with_file_name(name);
        if let Err(e) = std::fs::copy(path, &backup) {
            log::warn!("could not back up config: {e}");
            return (cfg, Some(LoadProblem::Unread));
        }
        log::warn!("kept the config as it was in {}", backup.display());
        if let Err(e) = cfg.save_to(path) {
            log::warn!("could not write the repaired config: {e:#}");
        }
        (cfg, Some(LoadProblem::Reset { all, backup }))
    }

    /// The last `load` could not get at the file, so these settings are not the user's and
    /// `save` refuses. Loading again may work (`LoadProblem::Unread`).
    pub fn is_unread() -> bool {
        UNREAD.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The file's text. A read that fails for a reason other than the file being absent
    /// is tried again: a scanner or sync tool holding the file must not cost the settings.
    fn read_text(path: &Path) -> std::io::Result<String> {
        let mut tries = 0;
        loop {
            match std::fs::read(path) {
                Ok(bytes) => return Ok(decode_text(bytes)),
                Err(e) if tries < 4 && e.kind() != std::io::ErrorKind::NotFound => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// For a file that does not load: the config from what in it can be used, and the names
    /// of the settings that cannot. None when nothing can.
    fn salvage(text: &str) -> Option<(Config, Vec<String>)> {
        let (mut table, mut dropped) = lenient_table(text);
        for leaf in leaf_paths(&table) {
            // Every struct has defaults for missing fields, so a setting loads on its own
            // exactly when its value is usable.
            let Some(value) = get_path(&table, &leaf).cloned() else {
                continue;
            };
            if nest(&leaf, value).try_into::<Config>().is_err() {
                remove_path(&mut table, &leaf);
                dropped.push(leaf.join("."));
            }
        }
        if leaf_paths(&table).is_empty() {
            return None;
        }
        let mut cfg: Config = table.try_into().ok()?;
        cfg.normalize();
        Some((cfg, dropped))
    }

    /// These settings with everything that differs between `before` and `after` as it is in
    /// `after`: what the user changed while the file could not be read.
    pub fn with_changes(&self, before: &Config, after: &Config) -> Config {
        let table = |c: &Config| toml::Table::try_from(c).unwrap_or_default();
        let (before, after, mut out) = (table(before), table(after), table(self));
        for leaf in leaf_paths(&before) {
            if get_path(&after, &leaf).is_none() {
                remove_path(&mut out, &leaf);
            }
        }
        for leaf in leaf_paths(&after) {
            let value = get_path(&after, &leaf);
            if let Some(value) = value.filter(|v| get_path(&before, &leaf) != Some(*v)) {
                set_path(&mut out, &leaf, value.clone());
            }
        }
        out.try_into().unwrap_or_else(|e| {
            log::warn!("settings changed meanwhile could not be carried over: {e}");
            self.clone()
        })
    }

    /// The file still names `hotkeys.record_mp4` or `hotkeys.record_gif` (before Record was
    /// one command).
    fn has_legacy_keys(path: &Path) -> bool {
        let Ok(text) = Self::read_text(path) else {
            return false;
        };
        let Ok(table) = text.parse::<toml::Table>() else {
            return false;
        };
        table
            .get("hotkeys")
            .and_then(|h| h.as_table())
            .is_some_and(|h| h.contains_key("record_mp4") || h.contains_key("record_gif"))
    }
    pub fn load_from(path: &Path) -> anyhow::Result<Config> {
        let text = Self::read_text(path).with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.normalize();
        Ok(cfg)
    }
    /// Clamp values that would break callers (hand-edited files).
    fn normalize(&mut self) {
        self.capture.jpeg_quality = self.capture.jpeg_quality.clamp(1, 100);
        self.migrate_window_frame();
        self.migrate_record_hotkeys();
        // Empty, or the untouched default from before the "Stinkshot" spelling (Nov 2026):
        // both become the current default. A customized pattern is left alone.
        if self.capture.filename_pattern.trim().is_empty()
            || self.capture.filename_pattern == LEGACY_FILENAME_PATTERN
        {
            self.capture.filename_pattern = Capture::default().filename_pattern;
        }
        if !(self.editor.stroke_width.is_finite() && self.editor.stroke_width > 0.0) {
            self.editor.stroke_width = Editor::default().stroke_width;
        }
        if !(self.editor.font_size.is_finite() && self.editor.font_size > 0.0) {
            self.editor.font_size = Editor::default().font_size;
        }
        if self.editor.palette.is_empty() {
            self.editor.palette = Editor::default().palette;
        }
        if self.recording.fps == 0 {
            self.recording.fps = Recording::default().fps;
        }
        if self.recording.gif_fps == 0 {
            self.recording.gif_fps = Recording::default().gif_fps;
        }
        if !(self.history.max_gb.is_finite() && self.history.max_gb >= 0.0) {
            self.history.max_gb = 0.0;
        }
    }
    /// Files from before `capture.beautify_window`: a padded background frame becomes
    /// Beautify Window Captures. Its padding, color, shadow and corners become the Beautify
    /// defaults only while those are untouched (the editor may already use its own). A
    /// shadow without padding was no frame, so it maps to off. The old keys are dropped.
    fn migrate_window_frame(&mut self) {
        let c = &mut self.capture;
        let (shadow, padding, px, color) = (
            c.window_shadow.take(),
            c.window_padding.take(),
            c.window_padding_px.take(),
            c.window_padding_color.take(),
        );
        if padding != Some(true) {
            return;
        }
        c.beautify_window = true;
        let b = &mut self.editor.beautify;
        let untouched = crate::beautify::Beautify {
            enabled: false,
            ..b.clone()
        } == crate::beautify::Beautify::default();
        if !untouched {
            return;
        }
        // The old defaults: 48 px of #5b7fa8.
        b.padding = px.unwrap_or(48).min(256);
        b.background = crate::beautify::BackgroundKind::Solid;
        b.color = color
            .filter(|h| parse_hex_color(h).is_some())
            .unwrap_or_else(|| "#5b7fa8".into());
        b.shadow = shadow.unwrap_or(true);
        // The old frame kept the window's own 8 px corners.
        b.corner_radius = if c.window_rounded_corners { 8.0 } else { 0.0 };
    }
    /// Files from before one Record command (Dec 2026) had Record MP4 (`record_mp4`) and
    /// Record GIF (`record_gif`). Record MP4's key becomes Record's. Record GIF's key becomes
    /// Record's when Record has none; otherwise a custom one (not the old Ctrl+Alt+G default)
    /// stays bound as `record_alt`, and the default is dropped so it is not a dead binding.
    fn migrate_record_hotkeys(&mut self) {
        let h = &mut self.hotkeys;
        if let Some(mp4) = h.record_mp4.take() {
            h.record = mp4.trim().to_string();
        }
        let Some(gif) = h.record_gif.take() else {
            return;
        };
        let gif = gif.trim();
        if gif.is_empty() || gif.eq_ignore_ascii_case(h.record.trim()) {
            return;
        }
        if h.record.trim().is_empty() {
            h.record = gif.to_string();
        } else if !gif.eq_ignore_ascii_case(LEGACY_RECORD_GIF) && h.record_alt.trim().is_empty() {
            h.record_alt = gif.to_string();
        }
    }
    /// Atomic write (temp + rename). Refused while the user's own settings are still in a
    /// file that `load` could not get at.
    pub fn save(&self) -> anyhow::Result<()> {
        if Self::is_unread() {
            anyhow::bail!("the settings file could not be read, so it is not written over");
        }
        self.save_to(&Self::path())
    }
    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serializing config")?;
        crate::image::write_atomic(path, text.as_bytes())
    }
    /// Resolved history folder (applies the empty-string default). A custom folder may use
    /// `%VAR%` environment references.
    pub fn history_folder(&self) -> PathBuf {
        let custom = self.history.folder.trim();
        if !custom.is_empty() {
            return PathBuf::from(expand_env(custom));
        }
        let home = std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Pictures")
            .join(format!("Stinkshot{}", profile_suffix()))
    }
}

/// Why `Config::load` did not return exactly what the file says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadProblem {
    /// The file is there but could not be read (locked, no access), or not be backed up
    /// before a repair. It is left as it is, and `save` refuses until a `load` gets at it.
    Unread,
    /// Settings that could not be used are back to their defaults: `all` of them when nothing
    /// in the file could be. The file as it was is now `backup`.
    Reset { all: bool, backup: PathBuf },
}

/// `Config::is_unread`.
static UNREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The text of a file other programs may have written: UTF-8, UTF-16 with its byte order mark
/// (Notepad's "Unicode", a PowerShell redirect), or a single-byte code page.
fn decode_text(bytes: Vec<u8>) -> String {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|b| unit(*b)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes.as_slice() {
        [0xff, 0xfe, text @ ..] => utf16(text, u16::from_le_bytes),
        [0xfe, 0xff, text @ ..] => utf16(text, u16::from_be_bytes),
        _ => match String::from_utf8(bytes) {
            Ok(text) => match text.strip_prefix('\u{feff}') {
                Some(rest) => rest.to_string(),
                None => text,
            },
            Err(e) => e.as_bytes().iter().map(|b| *b as char).collect(),
        },
    }
}

/// The settings in a file that is not TOML any more (a hand edit gone wrong): the lines the
/// parser stumbles over are left out until the rest parses. Also returns their keys.
fn lenient_table(text: &str) -> (toml::Table, Vec<String>) {
    /// More bad lines than this and it is some other file.
    const MAX_BAD_LINES: usize = 400;
    let parse = |lines: &[&str]| lines.join("\n").parse::<toml::Table>();
    let is_header = |line: &&str| line.trim_start().starts_with('[');
    let mut lines: Vec<&str> = text.lines().collect();
    let mut dropped = Vec::new();
    for _ in 0..MAX_BAD_LINES {
        let at = match parse(&lines) {
            Ok(table) => return (table, dropped),
            Err(e) => e.span().map_or(0, |s| s.start),
        };
        if lines.is_empty() {
            break;
        }
        // The line that byte is in.
        let mut end = 0;
        let stumbled = lines
            .iter()
            .position(|l| {
                end += l.len() + 1;
                at < end
            })
            .unwrap_or(lines.len() - 1);
        // A list or text that was never closed is noticed further down: what is broken starts
        // at the last line with nothing left open before it.
        let bad = (0..=stumbled)
            .rev()
            .find(|&n| parse(&lines[..n]).is_ok())
            .unwrap_or(stumbled);
        if is_header(&lines[bad]) {
            // What follows a header that cannot be read belongs to no other table.
            let next = lines[bad + 1..].iter().position(is_header);
            let end = next.map_or(lines.len(), |n| bad + 1 + n);
            dropped.push(lines[bad].trim().to_string());
            lines.drain(bad..end);
        } else if let Some((key, _)) = lines.remove(bad).split_once('=') {
            dropped.push(key.trim().to_string());
        }
    }
    (toml::Table::new(), dropped)
}

/// Key paths of every value in `t` that is not itself a table.
fn leaf_paths(t: &toml::Table) -> Vec<Vec<String>> {
    fn walk(t: &toml::Table, at: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        for (k, v) in t {
            at.push(k.clone());
            match v {
                toml::Value::Table(inner) => walk(inner, at, out),
                _ => out.push(at.clone()),
            }
            at.pop();
        }
    }
    let mut out = Vec::new();
    walk(t, &mut Vec::new(), &mut out);
    out
}

fn get_path<'a>(t: &'a toml::Table, path: &[String]) -> Option<&'a toml::Value> {
    let (last, parents) = path.split_last()?;
    let mut t = t;
    for k in parents {
        t = t.get(k)?.as_table()?;
    }
    t.get(last)
}

/// Take out the value at `path`, and the tables that leaves empty.
fn remove_path(t: &mut toml::Table, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    let emptied = match t.get_mut(first) {
        Some(toml::Value::Table(inner)) if !rest.is_empty() => {
            remove_path(inner, rest);
            inner.is_empty()
        }
        _ => rest.is_empty(),
    };
    if emptied {
        t.remove(first);
    }
}

fn set_path(t: &mut toml::Table, path: &[String], value: toml::Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut t = t;
    for k in parents {
        let inner = t
            .entry(k.clone())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        match inner.as_table_mut() {
            Some(inner) => t = inner,
            None => return,
        }
    }
    t.insert(last.clone(), value);
}

/// A table holding only `value` at `path`.
fn nest(path: &[String], value: toml::Value) -> toml::Table {
    let mut t = toml::Table::new();
    set_path(&mut t, path, value);
    t
}

/// Expand `%NAME%` references; unknown variables are left as written.
fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) if j > 0 => {
                let name = &after[..j];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[j + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parse "#rrggbb" or "#rrggbbaa" into RGBA. Invalid -> None.
pub fn parse_hex_color(s: &str) -> Option<[u8; 4]> {
    let s = s.trim().strip_prefix('#')?;
    if !s.is_ascii() || !(s.len() == 6 || s.len() == 8) || !s.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    let a = if s.len() == 8 { byte(6)? } else { 255 };
    Some([byte(0)?, byte(2)?, byte(4)?, a])
}

pub fn to_hex_color(c: [u8; 4]) -> String {
    if c[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", c[0], c[1], c[2], c[3])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("stinkshot-core-cfg-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn migrated_hotkeys_are_rewritten_once() {
        let d = tmp("legacy-rewrite");
        let p = d.join("config.toml");
        std::fs::write(
            &p,
            "[hotkeys]
record_mp4 = \"Control+Alt+KeyR\"
record_gif = \"Control+Alt+KeyG\"
",
        )
        .unwrap();
        let (cfg, problem) = Config::load_or_repair(&p);
        assert_eq!(problem, None);
        assert_eq!(cfg.hotkeys.record, "Control+Alt+KeyR");
        assert!(!Config::has_legacy_keys(&p), "old keys still in the file");
        // A later hand edit of the new key now sticks.
        let text = std::fs::read_to_string(&p)
            .unwrap()
            .replace("record = \"Control+Alt+KeyR\"", "record = \"Alt+F10\"");
        std::fs::write(&p, text).unwrap();
        assert_eq!(Config::load_or_repair(&p).0.hotkeys.record, "Alt+F10");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex_color("#ff8a3d"), Some([0xff, 0x8a, 0x3d, 255]));
        assert_eq!(parse_hex_color("#FF8A3D80"), Some([0xff, 0x8a, 0x3d, 0x80]));
        assert_eq!(parse_hex_color("  #000000 "), Some([0, 0, 0, 255]));
        for bad in [
            "",
            "#",
            "ff8a3d",
            "#ff8a3",
            "#ff8a3dd",
            "#gg0000",
            "#12345678a",
            "#é12345",
            "#+12345",
        ] {
            assert_eq!(parse_hex_color(bad), None, "{bad:?}");
        }
        assert_eq!(to_hex_color([1, 2, 3, 255]), "#010203");
        assert_eq!(
            parse_hex_color(&to_hex_color([9, 8, 7, 6])),
            Some([9, 8, 7, 6])
        );
    }

    #[test]
    fn default_round_trip() {
        let d = tmp("rt");
        let p = d.join("config.toml");
        let cfg = Config::default();
        cfg.save_to(&p).unwrap();
        assert_eq!(Config::load_from(&p).unwrap(), cfg);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn modified_round_trip_including_options() {
        let d = tmp("rt2");
        let p = d.join("sub").join("config.toml");
        let mut cfg = Config::default();
        cfg.general.theme = "dark".into();
        cfg.hotkeys.region = String::new();
        cfg.capture.format = ImageFormat::Webp;
        cfg.capture.last_region = Some(crate::geom::PxRect::new(-1920, 10, 800, 600));
        cfg.editor.stroke_width = 0.1;
        cfg.editor.palette = vec!["#010203".into()];
        cfg.editor.recent_colors = vec!["#112233".into(), "#445566".into()];
        cfg.editor.tool_styles.insert(
            "arrow".into(),
            ToolStyle {
                color: "#ff0000".into(),
                width: 6.0,
            },
        );
        cfg.editor.highlighter_box = true;
        cfg.editor.picker_format = "hsl".into();
        cfg.editor.picker_recent = vec!["#abcdef".into()];
        cfg.editor.beautify.enabled = true;
        cfg.editor.beautify.aspect = crate::beautify::Aspect::Portrait;
        cfg.editor.beautify.background = crate::beautify::BackgroundKind::Blurred;
        cfg.hotkeys.pick_color = "Control+Alt+KeyC".into();
        cfg.hotkeys.selected_text = "Control+Alt+KeyP".into();
        cfg.hotkeys.selected_paragraph = "Control+Alt+Shift+KeyP".into();
        cfg.hotkeys.pin_clipboard = "Control+Alt+KeyV".into();
        cfg.hotkeys.open_history = "Control+Alt+KeyH".into();
        cfg.history.max_gb = 2.5;
        cfg.privacy.check_for_updates = true;
        cfg.privacy.last_update_check = Some(chrono::Utc::now());
        cfg.save_to(&p).unwrap();
        let back = Config::load_from(&p).unwrap();
        assert_eq!(back, cfg);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn partial_file_fills_defaults_and_ignores_unknown() {
        let d = tmp("partial");
        let p = d.join("config.toml");
        std::fs::write(
            &p,
            "mystery = 1\n[general]\ntheme = \"light\"\nnew_future_key = true\n[capture]\njpeg_quality = 70\nfreeze_screen = false\n[hotkeys]\nregion = \"F9\"\n",
        )
        .unwrap();
        let cfg = Config::load_from(&p).unwrap();
        assert_eq!(cfg.general.theme, "light");
        assert_eq!(cfg.general.accent, General::default().accent);
        // `freeze_screen` was removed (the overlay always freezes); old files still load.
        assert_eq!(cfg.capture.jpeg_quality, 70);
        assert_eq!(
            cfg.capture.filename_pattern,
            Capture::default().filename_pattern
        );
        assert_eq!(cfg.hotkeys.region, "F9");
        assert_eq!(cfg.hotkeys.window, Hotkeys::default().window);
        assert_eq!(cfg.recording, Recording::default());
        // Editor memory added later: absent in old files, empty when loaded.
        assert!(cfg.editor.recent_colors.is_empty() && cfg.editor.tool_styles.is_empty());
        assert_eq!(cfg.editor.picker_format, "hex");
        assert!(cfg.editor.picker_recent.is_empty());
        assert!(!cfg.editor.highlighter_box);
        assert_eq!(cfg.editor.beautify, crate::beautify::Beautify::default());
        assert!(cfg.hotkeys.pick_color.is_empty());
        // Pin options added later: both on for old files.
        assert!(cfg.pins.show_in_task_view && cfg.pins.always_show_toolbar);
        assert!(cfg.hotkeys.selected_text.is_empty() && cfg.hotkeys.selected_paragraph.is_empty());
        assert!(cfg.hotkeys.pin_clipboard.is_empty() && cfg.hotkeys.open_history.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn old_config_without_editor_flag_loads_with_it_off() {
        let d = tmp("editor_flag");
        let p = d.join("config.toml");
        // A config written before the flag existed: the [capture] table lacks it.
        std::fs::write(
            &p,
            "[capture]
include_cursor = true
",
        )
        .unwrap();
        let cfg = Config::load_from(&p).unwrap();
        assert!(cfg.capture.include_cursor);
        assert!(!cfg.capture.open_editor_after_capture);
        // Configs from before the cursor object existed get it on.
        assert!(cfg.capture.cursor_object);
        std::fs::write(
            &p,
            "[capture]
open_editor_after_capture = true
",
        )
        .unwrap();
        assert!(
            Config::load_from(&p)
                .unwrap()
                .capture
                .open_editor_after_capture
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn after_region_defaults_to_annotate_and_round_trips() {
        let d = tmp("after_region");
        let p = d.join("config.toml");
        std::fs::write(
            &p,
            "[capture]
include_cursor = true
",
        )
        .unwrap();
        assert_eq!(
            Config::load_from(&p).unwrap().capture.after_region,
            AfterRegion::Annotate
        );
        std::fs::write(
            &p,
            "[capture]
after_region = \"window\"
",
        )
        .unwrap();
        assert_eq!(
            Config::load_from(&p).unwrap().capture.after_region,
            AfterRegion::Window
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn empty_file_is_all_defaults() {
        let d = tmp("empty");
        let p = d.join("config.toml");
        std::fs::write(&p, "").unwrap();
        assert_eq!(Config::load_from(&p).unwrap(), Config::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn malformed_and_missing_are_errors_in_load_from() {
        let d = tmp("bad");
        let p = d.join("config.toml");
        assert!(Config::load_from(&p).is_err());
        std::fs::write(&p, "this is [not toml").unwrap();
        assert!(Config::load_from(&p).is_err());
        std::fs::write(&p, "[capture]\njpeg_quality = \"high\"\n").unwrap();
        assert!(Config::load_from(&p).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn one_bad_value_costs_only_that_setting() {
        let d = tmp("salvage");
        let p = d.join("config.toml");
        std::fs::write(
            &p,
            "[capture]
jpeg_quality = \"high\"
delay_seconds = 7
last_region = { x = -1920, y = 10, w = 800, h = 600 }
             [history]
keep_days = 30
max_gb = \"lots\"
",
        )
        .unwrap();
        assert!(Config::load_from(&p).is_err());
        let salvage = |p: &Path| Config::salvage(&Config::read_text(p).unwrap());
        let (cfg, dropped) = salvage(&p).unwrap();
        assert_eq!(dropped, ["capture.jpeg_quality", "history.max_gb"]);
        assert_eq!(cfg.capture.delay_seconds, 7);
        // A table-valued setting next to the bad one is kept whole.
        assert_eq!(
            cfg.capture.last_region,
            Some(crate::geom::PxRect::new(-1920, 10, 800, 600))
        );
        assert_eq!(cfg.history.keep_days, 30);
        assert_eq!(
            cfg.capture.jpeg_quality,
            Config::default().capture.jpeg_quality
        );
        assert_eq!(cfg.history.max_gb, Config::default().history.max_gb);
        // Not TOML at all: nothing to save.
        std::fs::write(&p, "this is [not toml").unwrap();
        assert!(salvage(&p).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_broken_line_costs_only_what_is_on_it() {
        let salvage = |text: &str| Config::salvage(text).unwrap();
        // No value, a string never closed, a key given twice.
        let (cfg, dropped) = salvage(
            "[capture]\ndelay_seconds = 7\njpeg_quality =\n[hotkeys]\nregion = \"Alt+KeyA\n\
             window = \"Alt+KeyB\"\n[history]\nkeep_days = 30\nkeep_days = 40\n",
        );
        assert_eq!(dropped, ["jpeg_quality", "region", "keep_days"]);
        assert_eq!(cfg.capture.delay_seconds, 7);
        assert_eq!(cfg.hotkeys.region, Hotkeys::default().region);
        assert_eq!(cfg.hotkeys.window, "Alt+KeyB");
        assert_eq!(cfg.history.keep_days, 30);
        // A list never closed: the parser only stumbles further down, at the next header.
        let (cfg, dropped) = salvage(
            "[editor]\nstroke_width = 9.0\npalette = [\"#ffffff\",\n\n[history]\nkeep_days = 30\n",
        );
        assert_eq!(dropped, ["palette"]);
        assert_eq!(cfg.editor.stroke_width, 9.0);
        assert_eq!(cfg.history.keep_days, 30);
        // A broken header takes its own settings along: they must not land in the table
        // before it.
        let (cfg, dropped) = salvage(
            "[capture]\ndelay_seconds = 7\n[history\nkeep_days = 30\n[recording]\nfps = 24\n",
        );
        assert_eq!(dropped, ["[history"]);
        assert_eq!(cfg.capture.delay_seconds, 7);
        assert_eq!(cfg.history.keep_days, HistoryCfg::default().keep_days);
        assert_eq!(cfg.recording.fps, 24);
        // A setting with a table where a value belongs.
        let (cfg, dropped) =
            salvage("[capture.jpeg_quality]\nhigh = 1\n[history]\nkeep_days = 30\n");
        assert_eq!(dropped, ["capture.jpeg_quality.high"]);
        assert_eq!(cfg.history.keep_days, 30);
        // Some other file altogether, however long.
        assert!(Config::salvage(&"lorem ipsum\n".repeat(5000)).is_none());
        assert!(Config::salvage("\0\0\0\0").is_none());
    }

    #[test]
    fn files_other_programs_saved_are_read() {
        let d = tmp("encodings");
        let p = d.join("config.toml");
        let text = "[history]\nfolder = \"D:\\\\Im\u{e1}genes\"\n";
        let want = "D:\\Im\u{e1}genes";
        let utf16 = |unit: fn(u16) -> [u8; 2]| -> Vec<u8> {
            "\u{feff}"
                .encode_utf16()
                .chain(text.encode_utf16())
                .flat_map(unit)
                .collect()
        };
        let latin1: Vec<u8> = text.chars().map(|c| c as u8).collect();
        for bytes in [
            text.as_bytes().to_vec(),
            utf16(u16::to_le_bytes),
            utf16(u16::to_be_bytes),
            latin1,
        ] {
            std::fs::write(&p, bytes).unwrap();
            assert_eq!(Config::load_from(&p).unwrap().history.folder, want);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn changes_made_before_the_file_was_read_are_kept() {
        let mut file = Config::default();
        file.hotkeys.region = "Alt+KeyA".into();
        file.history.keep_days = 30;
        file.capture.last_region = Some(crate::geom::PxRect::new(1, 2, 3, 4));
        let started_with = Config::default();
        // Nothing changed: the file's settings, all of them.
        assert_eq!(file.with_changes(&started_with, &started_with), file);
        let mut now = started_with.clone();
        now.history.keep_days = 90;
        now.capture.last_region = Some(crate::geom::PxRect::new(10, 20, 30, 40));
        let mut want = file.clone();
        want.history.keep_days = 90;
        want.capture.last_region = now.capture.last_region;
        assert_eq!(file.with_changes(&started_with, &now), want);
        // Something cleared is cleared.
        assert_eq!(
            file.with_changes(&now, &started_with).capture.last_region,
            None
        );
    }

    #[test]
    fn a_config_that_cannot_be_read_is_not_replaced() {
        let d = tmp("unread");
        // Something that exists under the name but cannot be read as a file.
        let p = d.join("config.toml");
        std::fs::create_dir_all(&p).unwrap();
        let (cfg, problem) = Config::load_or_repair(&p);
        assert_eq!(problem, Some(LoadProblem::Unread));
        assert_eq!(cfg, Config::default());
        assert!(p.is_dir(), "left as it was");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no .bad copy");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_repaired_config_keeps_the_file_as_it_was() {
        let d = tmp("repair");
        let p = d.join("config.toml");
        for (text, all, keep_days) in [
            ("[history]\nkeep_days = 30\nmax_gb = \n", false, 30),
            ("this is [not toml", true, HistoryCfg::default().keep_days),
        ] {
            std::fs::write(&p, text).unwrap();
            let (cfg, problem) = Config::load_or_repair(&p);
            assert_eq!(cfg.history.keep_days, keep_days);
            let Some(LoadProblem::Reset { all: a, backup }) = problem else {
                panic!("{problem:?}");
            };
            assert_eq!(a, all);
            assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);
            std::fs::remove_file(&backup).unwrap();
            // The file itself is whole again.
            assert_eq!(Config::load_or_repair(&p), (cfg, None));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `[hotkeys]` text as an old file had it, loaded through `load_from`.
    fn load_hotkeys(name: &str, hotkeys: &str) -> Hotkeys {
        let d = tmp(name);
        let p = d.join("config.toml");
        std::fs::write(&p, format!("[hotkeys]\n{hotkeys}")).unwrap();
        let cfg = Config::load_from(&p).unwrap();
        let _ = std::fs::remove_dir_all(&d);
        cfg.hotkeys
    }

    #[test]
    fn old_record_hotkeys_migrate_to_one_record() {
        // The old defaults: Ctrl+Alt+R records, Ctrl+Alt+G is dropped (no dead binding).
        let h = load_hotkeys(
            "rec_defaults",
            "record_mp4 = \"Control+Alt+KeyR\"\nrecord_gif = \"Control+Alt+KeyG\"\n",
        );
        assert_eq!(h.record, "Control+Alt+KeyR");
        assert_eq!(h.record_alt, "");
        assert_eq!((h.record_mp4, h.record_gif), (None, None));

        // A custom Record MP4 key carries over.
        let h = load_hotkeys("rec_custom_mp4", "record_mp4 = \"Control+Shift+KeyV\"\n");
        assert_eq!(h.record, "Control+Shift+KeyV");
        assert_eq!(h.record_alt, "");

        // A custom Record GIF key keeps working as a second Record key.
        let h = load_hotkeys(
            "rec_custom_gif",
            "record_mp4 = \"Control+Alt+KeyR\"\nrecord_gif = \"Alt+F9\"\n",
        );
        assert_eq!(h.record, "Control+Alt+KeyR");
        assert_eq!(h.record_alt, "Alt+F9");

        // Record MP4 unbound: the GIF key (even the old default) becomes Record's only key.
        let h = load_hotkeys(
            "rec_mp4_unbound",
            "record_mp4 = \"\"\nrecord_gif = \"Control+Alt+KeyG\"\n",
        );
        assert_eq!(h.record, "Control+Alt+KeyG");
        assert_eq!(h.record_alt, "");

        // Both unbound: Record stays unbound.
        let h = load_hotkeys("rec_unbound", "record_mp4 = \"\"\nrecord_gif = \"\"\n");
        assert_eq!((h.record.as_str(), h.record_alt.as_str()), ("", ""));

        // Only record_gif in the file: Record MP4 had its default, so Record keeps Ctrl+Alt+R.
        let h = load_hotkeys("rec_gif_only", "record_gif = \"Shift+F9\"\n");
        assert_eq!(h.record, "Control+Alt+KeyR");
        assert_eq!(h.record_alt, "Shift+F9");

        // The same key on both: one binding.
        let h = load_hotkeys(
            "rec_same",
            "record_mp4 = \"Alt+F9\"\nrecord_gif = \"alt+f9\"\n",
        );
        assert_eq!((h.record.as_str(), h.record_alt.as_str()), ("Alt+F9", ""));

        // New files are left alone, and the old keys are never written back.
        let h = load_hotkeys(
            "rec_new",
            "record = \"Alt+F10\"\nrecord_alt = \"Alt+F11\"\n",
        );
        assert_eq!(
            (h.record.as_str(), h.record_alt.as_str()),
            ("Alt+F10", "Alt+F11")
        );
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(text.contains("record = \"Control+Alt+KeyR\""));
        assert!(!text.contains("record_mp4") && !text.contains("record_gif"));
    }

    #[test]
    fn recording_last_format_defaults_to_mp4_and_round_trips() {
        assert_eq!(Recording::default().last_format, VideoFormat::Mp4);
        let d = tmp("lastfmt");
        let p = d.join("config.toml");
        let mut cfg = Config::default();
        cfg.recording.last_format = VideoFormat::Gif;
        cfg.save_to(&p).unwrap();
        assert!(
            std::fs::read_to_string(&p)
                .unwrap()
                .contains("last_format = \"gif\"")
        );
        assert_eq!(
            Config::load_from(&p).unwrap().recording.last_format,
            VideoFormat::Gif
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn old_window_frame_settings_migrate_to_beautify() {
        let d = tmp("winframe");
        let p = d.join("config.toml");
        // The padded frame on: Beautify Window Captures, with the old look as the defaults.
        std::fs::write(
            &p,
            "[capture]\nwindow_rounded_corners = true\nwindow_shadow = false\nwindow_padding = true\nwindow_padding_px = 900\nwindow_padding_color = \"#112233\"\n",
        )
        .unwrap();
        let cfg = Config::load_from(&p).unwrap();
        assert!(cfg.capture.beautify_window);
        let b = &cfg.editor.beautify;
        assert_eq!(b.padding, 256);
        assert_eq!(b.background, crate::beautify::BackgroundKind::Solid);
        assert_eq!(b.color, "#112233");
        assert!(!b.shadow);
        assert_eq!(b.corner_radius, 8.0);
        assert!(!b.enabled, "the editor's Apply on Export is its own");
        // The old keys are gone once saved.
        cfg.save_to(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("window_padding") && !text.contains("window_shadow"));
        assert_eq!(Config::load_from(&p).unwrap(), cfg);

        // A customized Beautify is kept; a bad color falls back to the old default.
        std::fs::write(
            &p,
            "[capture]\nwindow_padding = true\nwindow_padding_color = \"nope\"\n[editor.beautify]\npadding = 10\n",
        )
        .unwrap();
        let cfg = Config::load_from(&p).unwrap();
        assert!(cfg.capture.beautify_window);
        assert_eq!(cfg.editor.beautify.padding, 10);
        assert_eq!(
            cfg.editor.beautify.background,
            crate::beautify::Beautify::default().background
        );

        // Shadow only (the old default) or nothing at all: no frame.
        for text in [
            "[capture]\nwindow_shadow = true\nwindow_padding = false\n",
            "[capture]\nwindow_padding_px = \"wide\"\n",
            "",
        ] {
            std::fs::write(&p, text).unwrap();
            let (cfg, _) = Config::load_or_repair(&p);
            assert!(!cfg.capture.beautify_window, "{text}");
            assert_eq!(cfg.editor.beautify, crate::beautify::Beautify::default());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn last_tool_and_key_hints_round_trip() {
        let d = tmp("lasttool");
        let p = d.join("config.toml");
        let mut cfg = Config::default();
        assert!(cfg.capture.show_key_hints);
        assert!(cfg.editor.last_tool.is_empty());
        cfg.editor.last_tool = "arrow".into();
        cfg.capture.show_key_hints = false;
        cfg.save_to(&p).unwrap();
        assert_eq!(Config::load_from(&p).unwrap(), cfg);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn out_of_range_values_are_normalized() {
        let d = tmp("norm");
        let p = d.join("config.toml");
        std::fs::write(
            &p,
            "[capture]\njpeg_quality = 0\nfilename_pattern = \"  \"\n[editor]\npalette = []\nstroke_width = -3.0\n",
        )
        .unwrap();
        let cfg = Config::load_from(&p).unwrap();
        assert_eq!(cfg.capture.jpeg_quality, 1);
        assert_eq!(
            cfg.capture.filename_pattern,
            Capture::default().filename_pattern
        );
        assert_eq!(cfg.editor.palette, Editor::default().palette);
        assert_eq!(cfg.editor.stroke_width, 4.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let d = tmp("bom");
        let p = d.join("config.toml");
        std::fs::write(&p, "\u{feff}[general]\ntheme = \"dark\"\n").unwrap();
        assert_eq!(Config::load_from(&p).unwrap().general.theme, "dark");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn legacy_default_filename_pattern_is_respelled() {
        let d = tmp("legacy_pattern");
        let p = d.join("config.toml");
        let text = format!("[capture]\nfilename_pattern = \"{LEGACY_FILENAME_PATTERN}\"\n");
        std::fs::write(&p, text).unwrap();
        let cfg = Config::load_from(&p).unwrap();
        assert_eq!(
            cfg.capture.filename_pattern,
            Capture::default().filename_pattern
        );
        assert!(cfg.capture.filename_pattern.starts_with("Stinkshot_"));
        // A pattern the user changed keeps its spelling.
        let text = "[capture]\nfilename_pattern = \"StinkShot_{title}\"\n";
        std::fs::write(&p, text).unwrap();
        assert_eq!(
            Config::load_from(&p).unwrap().capture.filename_pattern,
            "StinkShot_{title}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn history_folder_default_and_custom() {
        let mut cfg = Config::default();
        let def = cfg.history_folder();
        assert!(
            def.ends_with("Pictures/Stinkshot") || def.ends_with("Pictures\\Stinkshot"),
            "{def:?}"
        );
        cfg.history.folder = "D:\\Shots".into();
        assert_eq!(cfg.history_folder(), PathBuf::from("D:\\Shots"));
        cfg.history.folder = "   ".into();
        assert_eq!(cfg.history_folder(), def);
    }

    #[test]
    fn env_expansion() {
        let path = std::env::var("PATH").unwrap();
        assert_eq!(expand_env("%PATH%\\x"), format!("{path}\\x"));
        assert_eq!(
            expand_env("%STINKSHOT_NOPE_XYZ%\\x"),
            "%STINKSHOT_NOPE_XYZ%\\x"
        );
        assert_eq!(expand_env("100%"), "100%");
        assert_eq!(expand_env("a%%b"), "a%%b");
    }

    #[test]
    fn config_dir_ends_with_app_name() {
        assert!(Config::dir().ends_with("Stinkshot"));
        assert!(Config::path().ends_with("config.toml"));
    }

    #[test]
    fn load_backs_up_malformed_file() {
        // Config::load() is bound to %APPDATA%, so exercise the same flow by pointing APPDATA
        // at a temp dir. Tests in this module that read APPDATA only compare suffixes.
        let d = tmp("load");
        // SAFETY: tests that touch APPDATA run only here and set it before reading.
        unsafe { std::env::set_var("APPDATA", &d) };
        assert_eq!(Config::load(), (Config::default(), None));
        assert!(
            Config::path().exists(),
            "defaults are written on first load"
        );
        std::fs::write(Config::path(), "garbage [[[").unwrap();
        let (second, problem) = Config::load();
        assert_eq!(second, Config::default());
        assert!(matches!(
            problem,
            Some(LoadProblem::Reset { all: true, .. })
        ));
        let backups: Vec<_> = std::fs::read_dir(Config::dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.toml.bad-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            std::fs::read_to_string(backups[0].path()).unwrap(),
            "garbage [[["
        );
        assert!(Config::load_from(&Config::path()).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }
}
