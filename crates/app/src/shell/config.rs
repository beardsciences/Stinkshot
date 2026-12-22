//! The settings file: saving and applying changes, and a file that could not be read or was
//! damaged.

use super::*;
use crate::state::UpdateState;
use stinkshot_core::config::LoadProblem;

/// How often a settings file that could not be read is tried again.
const REREAD_EVERY: Duration = Duration::from_secs(10);

/// The settings in use are defaults because the file could not be read.
pub(super) struct UnreadConfig {
    /// The settings this run started with, to tell what the user changed since.
    started_with: Config,
    retry_at: Instant,
    inflight: bool,
    /// The user was told.
    told: bool,
}

impl UnreadConfig {
    pub(super) fn new(started_with: &Config) -> Self {
        Self {
            started_with: started_with.clone(),
            retry_at: Instant::now() + REREAD_EVERY,
            inflight: false,
            told: false,
        }
    }
}

/// Turning Start with Windows off deletes the Run value, so one that is there although the
/// setting is off is newer: the installer's task wrote it (with settings kept from an earlier
/// install), or the Store build was turned on in Windows. Keep that choice; true when this
/// changed the setting.
pub(super) fn keep_autostart_choice(config: &mut Config) -> bool {
    let newer = !config.general.start_with_windows && system::autostart_enabled();
    config.general.start_with_windows |= newer;
    newer
}

impl Shell {
    pub(super) fn apply_autostart(&self) {
        // The setting is hidden where autostart is not supported yet: nothing to apply.
        if !system::AUTOSTART_SUPPORTED {
            return;
        }
        let enabled = self.shared.config.general.start_with_windows;
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                log::warn!("cannot resolve exe path for autostart: {e}");
                return;
            }
        };
        let result = if enabled {
            system::set_autostart(true, &exe)
        } else if system::autostart_enabled() {
            system::set_autostart(false, &exe)
        } else {
            Ok(())
        };
        if let Err(e) = result {
            log::warn!("autostart update failed: {e:#}");
        }
    }

    /// Edit with Stinkshot in Explorer, in the current language and for this exe.
    fn apply_explorer_menu(&self) {
        let label = self
            .shared
            .config
            .general
            .explorer_menu
            .then(|| tr!("shell.explorer.edit"));
        let set = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|exe| system::set_edit_verb(label, &exe));
        if let Err(e) = set {
            log::warn!("Explorer menu entry: {e:#}");
        }
    }

    /// Save changed settings and make them take effect.
    pub(super) fn apply_config(&mut self) {
        if !self.shared.config_dirty {
            return;
        }
        self.shared.config_dirty = false;
        let new = self.shared.config.clone();
        // The user's own settings are still in a file that could not be read: `config_read`
        // brings the two together.
        if self.unread.is_none() {
            workers::save_config(&self.env());
        }
        let old = std::mem::replace(&mut self.applied, new.clone());

        if old.general.theme != new.general.theme || old.general.accent != new.general.accent {
            self.refresh_theme(true);
        }
        // Settings applied it already; one read late (`config_read`) did not.
        if old.general.language != new.general.language {
            crate::l10n::apply(&new.general.language);
        }
        if old.general.start_with_windows != new.general.start_with_windows {
            self.apply_autostart();
        }
        if old.general.explorer_menu != new.general.explorer_menu
            || (new.general.explorer_menu && old.general.language != new.general.language)
        {
            self.apply_explorer_menu();
        }
        if old.general.detailed_logging_until != new.general.detailed_logging_until {
            apply_detailed_logging(new.general.detailed_logging_until);
            if new.general.detailed_logging_until.is_none() {
                log::info!("detailed logging off");
            }
        }
        window_util::set_hide_from_capture(new.general.hide_from_captures);
        stinkshot_platform::clipboard::set_allow_history(new.privacy.clipboard_history);
        if old.hotkeys != new.hotkeys {
            self.hotkey_errors = self.hotkeys.reload(&new.hotkeys);
            if let Some(s) = &mut self.settings {
                s.s.set_hotkey_errors(self.hotkey_errors.clone());
                s.s.set_snip_status(self.hotkeys.snip_status());
            }
            if let Some(t) = &mut self.tray {
                t.update_labels(&new);
            }
        } else if (old.general.accent != new.general.accent
            || old.general.language != new.general.language
            || old.privacy.check_for_updates != new.privacy.check_for_updates)
            && let Some(t) = &mut self.tray
        {
            t.update_labels(&new);
        }
        if old.history.folder != new.history.folder {
            // Off this thread: a share can take its time. The folder in use stays until then.
            self.history_from
                .get_or_insert_with(|| old.history.folder.clone());
            workers::open_history_folder(
                self.worker_tx.clone(),
                new.history.folder.clone(),
                new.history_folder(),
            );
        }
        if let Ok(mut g) = self.bg_cfg.lock() {
            *g = BgConfig::from(&new, self.shared.history.clone(), self.shared.ocr.clone());
        }
        if old.history.ocr_index != new.history.ocr_index
            || old.history.keep_days != new.history.keep_days
            || old.history.max_gb != new.history.max_gb
        {
            let _ = self.bg_kick.send(BgKick::Full);
        }
        if !old.privacy.check_for_updates && new.privacy.check_for_updates {
            self.maybe_check_updates(false);
        }
        // Off: drop the offer everywhere, unless Update Now is already under way (it
        // finishes; the release is still needed to run the installer).
        if old.privacy.check_for_updates
            && !new.privacy.check_for_updates
            && !self.update_installing
        {
            self.update_release = None;
            self.shared.update = UpdateState::None;
            self.toasts.retain(|t| !t.update);
            if let Some(t) = &mut self.tray {
                t.set_update(None);
            }
        }
    }

    /// Try a settings file that could not be read again.
    pub(super) fn reread_config(&mut self) {
        if let Some(u) = &mut self.unread
            && !u.inflight
            && Instant::now() >= u.retry_at
            && !self.quitting
        {
            u.inflight = true;
            workers::read_config(self.worker_tx.clone());
        }
    }

    /// The settings file was read again: if that worked, its settings take over from the
    /// defaults, together with what the user changed meanwhile.
    pub(super) fn config_read(&mut self, config: Config, problem: Option<LoadProblem>) {
        let Some(u) = &mut self.unread else { return };
        if problem == Some(LoadProblem::Unread) {
            u.inflight = false;
            u.retry_at = Instant::now() + REREAD_EVERY;
            if !std::mem::replace(&mut u.told, true) {
                self.notify(
                    tr!("shell.config.unread"),
                    tr!("shell.config.unread.body"),
                    true,
                );
            }
            return;
        }
        log::info!("the settings file could be read now; using it");
        let mut config = config.with_changes(&u.started_with, &self.shared.config);
        self.unread = None;
        keep_autostart_choice(&mut config);
        if config.history.folder != self.applied.history.folder {
            // Not a change the user made: like a folder that was away and is back.
            self.applied.history.folder = config.history.folder.clone();
            self.history_fallback = Some(config.history.folder.clone());
            self.history_retry_at = Instant::now();
        }
        self.shared.config = config;
        self.shared.config_dirty = true;
        self.start_with_settings(problem);
    }

    /// What a start does once with the user's own settings.
    pub(super) fn start_with_settings(&mut self, problem: Option<LoadProblem>) {
        self.apply_autostart();
        // The exe may have moved (a portable copy).
        if self.shared.config.general.explorer_menu {
            self.apply_explorer_menu();
        }
        self.note_version();
        if let Some(LoadProblem::Reset { all, backup }) = problem {
            self.pending.push_back(Command::NotifyFile {
                title: if all {
                    tr!("shell.config.reset_all")
                } else {
                    tr!("shell.config.reset")
                }
                .into(),
                body: tr!("shell.config.reset.body").into(),
                file: backup,
            });
        }
    }
}
