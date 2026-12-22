//! Tray icon + menu (docs/design/Tray.dc.html): header "Stinkshot <version> · offline",
//! capture modes with their hotkey labels, record MP4/GIF, History, Settings, Quit.
//! Left click = region capture, started on the button-up with no delay; double click =
//! History (the overlay the first click opened is dropped, see `Command::TrayDoubleClick`
//! and the overlay's own double-click check). Icon is the green gel orb (`icon_gen`,
//! pre-rendered at 16/20/24/32 px for DPI); it squishes and pulses after a capture
//! (`flash_capture`) and carries a red dot while recording (`set_recording`).

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::Context;
use stinkshot_core::config::{Config, parse_hex_color};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::actions::Action;
use crate::hotkeys::display;
use crate::icon_gen;
use crate::l10n::tr;
use crate::state::Command;
use crate::update::Release;

/// The trailing button-up of a double click must not count as a new single click.
const DOUBLE_CLICK_QUIET: Duration = Duration::from_millis(700);

enum Msg {
    Menu(String),
    LeftClick,
    DoubleClick,
}

struct Entry {
    action: Action,
    item: MenuItem,
    /// The action's hotkey as configured, to rebuild the label when recording starts or stops.
    hotkey: String,
}

/// Menu label of an action. While a recording runs, both record entries stop it, and say so.
fn entry_label(action: Action, recording: bool) -> &'static str {
    if recording && action.is_recording() {
        tr!("shell.tray.stop_recording")
    } else if action == Action::OpenHistory {
        tr!("shell.tray.history")
    } else {
        action.label()
    }
}

pub struct Tray {
    icon: TrayIcon,
    menu: Menu,
    header: MenuItem,
    entries: Vec<Entry>,
    /// The More submenu and the fixed entries with their label keys, relabeled when the
    /// language changes.
    more: Submenu,
    fixed: Vec<(MenuItem, &'static str)>,
    update_item: Option<MenuItem>,
    /// Make Pins Clickable, while a pin lets clicks through.
    pins_item: Option<MenuItem>,
    /// The update entry's release tag and whether it installs (Update Now) or links.
    update_label: Option<(String, bool)>,
    update_url: Option<String>,
    rx: Receiver<Msg>,
    last_double: Option<Instant>,
    accent: [u8; 3],
    dpi_size: u32,
    /// Capture animation start and the frame currently shown (`None` = rest pose).
    anim_start: Option<Instant>,
    anim_frame: Option<usize>,
    recording: bool,
}

const ID_HISTORY: &str = "history";
const ID_OPEN: &str = "open_picture";
const ID_SETTINGS: &str = "settings";
const ID_HELP: &str = "help";
const ID_QUIT: &str = "quit";
const ID_UPDATE: &str = "update";
const ID_PINS: &str = "pins_clickable";

/// "Stinkshot 1.2.3", plus "Update Checks On" while the only network feature is on.
fn header_text(config: &Config) -> String {
    let version = format!("Stinkshot {}", env!("CARGO_PKG_VERSION"));
    if crate::update::checks_allowed(config) {
        format!("{version} \u{b7} {}", tr!("shell.tray.update_check_on"))
    } else {
        version
    }
}

fn entry_text(label: &str, hotkey: &str) -> String {
    let key = display(hotkey);
    if key.is_empty() {
        label.to_string()
    } else {
        format!("{label}\t{key}")
    }
}

/// The update entry: Update to vX when this copy can install it, else a link.
fn update_text(tag: &str, install: bool) -> String {
    if install {
        tr!("shell.tray.update_now", tag = tag)
    } else {
        tr!("shell.tray.update_available", tag = tag)
    }
}

fn accent_of(config: &Config) -> [u8; 3] {
    let c = parse_hex_color(&config.general.accent).unwrap_or([0x7f, 0xd3, 0x6a, 0xff]);
    [c[0], c[1], c[2]]
}

fn make_icon(size: u32, accent: [u8; 3], pose: icon_gen::Pose) -> anyhow::Result<Icon> {
    Icon::from_rgba(icon_gen::render_pose(size, accent, pose), size, size)
        .context("build tray icon")
}

/// True while `at` is less than `window` ago.
fn recent(at: Option<Instant>, window: Duration) -> bool {
    at.is_some_and(|t| t.elapsed() < window)
}

impl Tray {
    pub fn new(config: &Config) -> anyhow::Result<Tray> {
        // On Linux tray-icon builds GTK menus, which panics unless GTK is initialized, and
        // the icon needs a GTK main loop the app does not run yet.
        if cfg!(target_os = "linux") {
            return Err(stinkshot_platform::unsupported("the tray icon"));
        }
        let menu = Menu::new();
        let header = MenuItem::new(header_text(config), false, None);
        menu.append(&header).context("tray menu")?;

        let mut entries = Vec::new();
        let mut prev_recording = false;
        // The less used capture modes sit in a "More" submenu, placed where the first of
        // them would be, so the top level stays short.
        let more = Submenu::new(tr!("shell.tray.more"), true);
        let mut more_added = false;
        for action in Action::ALL.into_iter().filter(|a| a.is_capture()) {
            if action.is_recording() && !prev_recording {
                menu.append(&PredefinedMenuItem::separator())
                    .context("tray menu")?;
            }
            prev_recording = action.is_recording();
            let hotkey = action.hotkey(&config.hotkeys).clone();
            let item = MenuItem::with_id(
                action.id(),
                entry_text(entry_label(action, false), &hotkey),
                true,
                None,
            );
            if action.in_more_menu() {
                more.append(&item).context("tray menu")?;
                if !more_added {
                    menu.append(&more).context("tray menu")?;
                    more_added = true;
                }
            } else {
                menu.append(&item).context("tray menu")?;
            }
            entries.push(Entry {
                action,
                item,
                hotkey,
            });
        }
        menu.append(&PredefinedMenuItem::separator())
            .context("tray menu")?;
        // History shows its optional hotkey like the capture entries above.
        let hotkey = config.hotkeys.open_history.clone();
        let item = MenuItem::with_id(
            ID_HISTORY,
            entry_text(entry_label(Action::OpenHistory, false), &hotkey),
            true,
            None,
        );
        menu.append(&item).context("tray menu")?;
        entries.push(Entry {
            action: Action::OpenHistory,
            item,
            hotkey,
        });
        let mut fixed = Vec::new();
        for (id, key) in [
            (ID_OPEN, "shell.open_picture.menu"),
            (ID_SETTINGS, "shell.tray.settings"),
            (ID_HELP, "shell.tray.help"),
            (ID_QUIT, "shell.tray.quit"),
        ] {
            let item = MenuItem::with_id(id, crate::l10n::lookup(key), true, None);
            menu.append(&item).context("tray menu")?;
            fixed.push((item, key));
        }

        let accent = accent_of(config);
        let dpi_size = icon_gen::tray_size_for_dpi(crate::sysutil::system_dpi());
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .with_tooltip("Stinkshot")
            .with_icon(make_icon(dpi_size, accent, icon_gen::Pose::REST)?)
            .build()
            .context("create tray icon")?;

        let (tx, rx) = channel();
        let tray_events = TrayIconEvent::receiver().clone();
        let menu_events = MenuEvent::receiver().clone();
        let tx_tray = tx.clone();
        std::thread::Builder::new()
            .name("tray-bridge".into())
            .spawn(move || {
                while let Ok(ev) = tray_events.recv() {
                    let msg = match ev {
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } => Some(Msg::LeftClick),
                        TrayIconEvent::DoubleClick {
                            button: MouseButton::Left,
                            ..
                        } => Some(Msg::DoubleClick),
                        _ => None,
                    };
                    if let Some(m) = msg {
                        if tx_tray.send(m).is_err() {
                            break;
                        }
                        crate::wake::wake();
                    }
                }
            })
            .context("start tray bridge")?;
        std::thread::Builder::new()
            .name("tray-menu-bridge".into())
            .spawn(move || {
                while let Ok(ev) = menu_events.recv() {
                    if tx.send(Msg::Menu(ev.id.0)).is_err() {
                        break;
                    }
                    crate::wake::wake();
                }
            })
            .context("start tray menu bridge")?;

        Ok(Tray {
            icon,
            menu,
            header,
            entries,
            more,
            fixed,
            update_item: None,
            pins_item: None,
            update_label: None,
            update_url: None,
            rx,
            last_double: None,
            accent,
            dpi_size,
            anim_start: None,
            anim_frame: None,
            recording: false,
        })
    }

    /// Play the short squish-and-pulse animation (a capture just completed). `poll` advances it.
    pub fn flash_capture(&mut self) {
        self.anim_start = Some(Instant::now());
        self.anim_frame = None;
        crate::wake::wake();
    }

    /// Show or clear the red recording dot, and turn the record entries into Stop Recording
    /// while it shows. Cheap to call every frame.
    pub fn set_recording(&mut self, on: bool) {
        if on != self.recording {
            self.recording = on;
            self.refresh_icon();
            self.refresh_entries();
        }
    }

    fn refresh_entries(&self) {
        for e in &self.entries {
            e.item
                .set_text(entry_text(entry_label(e.action, self.recording), &e.hotkey));
        }
    }

    fn pose(&self) -> icon_gen::Pose {
        let base = self
            .anim_frame
            .map(|f| icon_gen::ANIM[f])
            .unwrap_or(icon_gen::Pose::REST);
        icon_gen::Pose {
            recording: self.recording,
            ..base
        }
    }

    fn refresh_icon(&mut self) {
        match make_icon(self.dpi_size, self.accent, self.pose()) {
            Ok(icon) => {
                if let Err(e) = self.icon.set_icon(Some(icon)) {
                    log::warn!("tray icon update failed: {e}");
                }
            }
            Err(e) => log::warn!("tray icon rebuild failed: {e:#}"),
        }
    }

    fn tick_animation(&mut self) {
        let Some(start) = self.anim_start else {
            return;
        };
        let frame_len = Duration::from_millis(icon_gen::ANIM_FRAME_MS);
        let elapsed = start.elapsed();
        let idx = (elapsed.as_millis() / frame_len.as_millis()) as usize;
        let next = if idx < icon_gen::ANIM.len() {
            Some(idx)
        } else {
            self.anim_start = None;
            None
        };
        if next != self.anim_frame {
            self.anim_frame = next;
            self.refresh_icon();
        }
        if self.anim_start.is_some() {
            let due = frame_len * (idx as u32 + 1);
            crate::wake::wake_after(due.saturating_sub(elapsed) + Duration::from_millis(2));
        }
    }

    /// Refresh hotkey labels (and accent / header / language) after settings change.
    pub fn update_labels(&mut self, config: &Config) {
        self.header.set_text(header_text(config));
        self.more.set_text(tr!("shell.tray.more"));
        if let Some(item) = &self.pins_item {
            item.set_text(tr!("shell.tray.pins_clickable"));
        }
        for (item, key) in &self.fixed {
            item.set_text(crate::l10n::lookup(key));
        }
        if let (Some(item), Some((tag, install))) = (&self.update_item, &self.update_label) {
            item.set_text(update_text(tag, *install));
        }
        for e in &mut self.entries {
            e.hotkey = e.action.hotkey(&config.hotkeys).clone();
        }
        self.refresh_entries();
        let accent = accent_of(config);
        if accent != self.accent {
            self.accent = accent;
            self.refresh_icon();
        }
    }

    /// Show (or clear) an "Update available" entry at the top of the menu.
    pub fn set_update(&mut self, release: Option<&Release>) {
        if let Some(old) = self.update_item.take()
            && let Err(e) = self.menu.remove(&old)
        {
            log::debug!("remove update item: {e}");
        }
        self.update_url = None;
        self.update_label = None;
        if let Some(r) = release {
            let install = r.installer.is_some() && crate::update::can_self_update();
            let item = MenuItem::with_id(
                ID_UPDATE,
                update_text(&r.tag, install),
                !r.url.is_empty(),
                None,
            );
            if let Err(e) = self.menu.insert(&item, 1) {
                log::warn!("tray update item: {e}");
                return;
            }
            self.update_url = Some(r.url.clone());
            self.update_item = Some(item);
            self.update_label = Some((r.tag.clone(), install));
        }
    }

    /// Show Make Pins Clickable at the top of the menu while a pin lets clicks through: such
    /// a pin cannot be reached itself. Cheap to call every frame.
    pub fn set_click_through_pins(&mut self, any: bool) {
        if any == self.pins_item.is_some() {
            return;
        }
        if let Some(old) = self.pins_item.take() {
            if let Err(e) = self.menu.remove(&old) {
                log::warn!("remove pins item: {e}");
            }
            return;
        }
        let item = MenuItem::with_id(ID_PINS, tr!("shell.tray.pins_clickable"), true, None);
        match self.menu.insert(&item, 1) {
            Ok(()) => self.pins_item = Some(item),
            Err(e) => log::warn!("tray pins item: {e}"),
        }
    }

    /// Drain menu/icon events into commands. Call every frame.
    pub fn poll(&mut self) -> Vec<Command> {
        self.tick_animation();
        let mut out = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Menu(id) => {
                    if let Some(c) = self.menu_command(&id) {
                        out.push(c);
                    }
                }
                Msg::LeftClick => {
                    // Act on the first click at once (PrtSc-fast). The button-up that ends a
                    // double click is not a new click.
                    if !recent(self.last_double, DOUBLE_CLICK_QUIET) {
                        out.push(Command::TrayClick);
                    }
                }
                Msg::DoubleClick => {
                    self.last_double = Some(Instant::now());
                    out.push(Command::TrayDoubleClick);
                }
            }
        }
        out
    }

    fn menu_command(&self, id: &str) -> Option<Command> {
        if let Some(a) = Action::from_id(id) {
            return Some(a.command());
        }
        Some(match id {
            ID_HISTORY => Command::OpenHistory,
            ID_OPEN => Command::PickPicture,
            ID_SETTINGS => Command::OpenSettings,
            ID_HELP => Command::OpenSettingsAt(crate::settings_ui::Section::Help),
            ID_QUIT => Command::Quit,
            ID_PINS => Command::PinsClickable,
            ID_UPDATE => return self.update_url.as_ref().map(|_| Command::InstallUpdate),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_text_has_tab_separated_hotkey() {
        assert_eq!(entry_text("Region", "PrintScreen"), "Region\tPrint Screen");
        assert_eq!(
            entry_text("Scrolling", "Control+Shift+KeyS"),
            "Scrolling\tCtrl+Shift+S"
        );
        assert_eq!(entry_text("Window", ""), "Window");
    }

    #[test]
    fn record_entries_say_stop_while_recording() {
        assert_eq!(entry_label(Action::OpenHistory, false), "History");
        for a in Action::ALL.into_iter().filter(|a| a.is_capture()) {
            assert_eq!(entry_label(a, false), a.label());
            if a.is_recording() {
                assert_eq!(entry_label(a, true), "Stop Recording");
            } else {
                assert_eq!(entry_label(a, true), a.label());
            }
        }
    }

    #[test]
    fn menu_ids_map_to_their_actions() {
        let tray_ids = [
            "region", "window", "full", "scroll", "ocr", "repeat", "record",
        ];
        for id in tray_ids {
            assert!(Action::from_id(id).is_some(), "{id}");
        }
        assert!(Action::from_id(ID_HISTORY).is_none());
        assert!(!recent(None, DOUBLE_CLICK_QUIET));
        assert!(recent(Some(Instant::now()), DOUBLE_CLICK_QUIET));
    }

    #[test]
    fn more_submenu_holds_the_less_used_modes() {
        let top: Vec<_> = Action::ALL
            .iter()
            .filter(|a| a.is_capture() && !a.in_more_menu())
            .collect();
        // Five capture modes and Record stay at the top level.
        assert_eq!(top.len(), 6, "{top:?}");
        assert!(!Action::Region.in_more_menu());
        assert!(Action::PickColor.in_more_menu());
        assert!(
            Action::ALL
                .iter()
                .all(|a| !(a.is_recording() && a.in_more_menu()))
        );
    }

    #[test]
    fn header_is_the_version_by_default() {
        let mut cfg = Config::default();
        assert_eq!(
            header_text(&cfg),
            format!("Stinkshot {}", env!("CARGO_PKG_VERSION"))
        );
        cfg.privacy.check_for_updates = true;
        assert_eq!(
            header_text(&cfg).ends_with("Update Checks On"),
            crate::update::checks_allowed(&cfg)
        );
    }
}
