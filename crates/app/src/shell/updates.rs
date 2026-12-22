//! Update checks and Update Now.

use super::*;
use crate::state::UpdateState;

/// Update Now waits this long after the last capture, recording or edit before it goes on.
const UPDATE_QUIET: Duration = Duration::from_secs(3);

/// A downloaded and verified update.
pub(super) struct ReadyUpdate {
    installer: PathBuf,
    /// When something was last in its way (`Shell::update_must_wait`).
    busy_at: Option<Instant>,
}

impl Shell {
    pub(super) fn maybe_check_updates(&mut self, force: bool) {
        if crate::update::store_build() {
            return;
        }
        if !self.shared.config.privacy.check_for_updates {
            if force {
                self.notify(tr!("shell.update.off"), tr!("shell.update.off.body"), false);
            }
            return;
        }
        if self.update_inflight {
            // Check Now while the daily check runs: its answer is the one the user gets.
            self.update_forced |= force;
            return;
        }
        if !force && Instant::now() < self.update_retry_at {
            return;
        }
        let due = match self.shared.config.privacy.last_update_check {
            Some(t) => chrono::Utc::now().signed_duration_since(t) >= chrono::Duration::hours(24),
            None => true,
        };
        if !due && !force {
            return;
        }
        self.update_inflight = true;
        self.update_forced = force;
        workers::check_updates(self.worker_tx.clone());
    }

    pub(super) fn update_checked(&mut self, result: Result<Option<Release>, String>) {
        self.update_inflight = false;
        let forced = std::mem::take(&mut self.update_forced);
        let install = std::mem::take(&mut self.install_after_check);
        // Check for Updates was turned off while this check ran: drop its answer.
        if !self.shared.config.privacy.check_for_updates {
            return;
        }
        match result {
            Ok(release) => {
                self.shared.update_check_failed = false;
                self.shared.config.privacy.last_update_check = Some(chrono::Utc::now());
                self.shared.config_dirty = true;
                if let Some(r) = release {
                    let first = self
                        .update_release
                        .as_ref()
                        .map(|u| u.tag != r.tag)
                        .unwrap_or(true);
                    let self_update = r.installer.is_some() && crate::update::can_self_update();
                    if (first || forced) && !self.update_installing && !install {
                        self.push_toast(ToastKind::Update {
                            title: tr!("shell.update.available", tag = r.tag),
                            body: if self_update {
                                tr!("shell.update.available.install").to_string()
                            } else {
                                tr!("shell.update.available.body").to_string()
                            },
                            self_update,
                        });
                    }
                    if let Some(t) = &mut self.tray {
                        t.set_update(Some(&r));
                    }
                    if !self.update_installing {
                        self.shared.update = UpdateState::Available {
                            tag: r.tag.clone(),
                            self_update,
                        };
                    }
                    self.update_release = Some(r);
                    if install {
                        self.install_update();
                    }
                } else if forced {
                    self.notify(
                        tr!("shell.update.current"),
                        tr!("shell.update.current.body", v = env!("CARGO_PKG_VERSION")),
                        false,
                    );
                }
            }
            Err(e) => {
                let body = if e.starts_with(crate::update::UNTRUSTED) {
                    log::warn!("update check: {e}");
                    tr!("shell.update.untrusted").to_string()
                } else if e.starts_with(crate::update::UNSIGNED) {
                    log::info!("update check: {e}");
                    tr!("shell.update.unsigned").to_string()
                } else {
                    errors::report_network_str("update check", &e, tr!("shell.update.no_answer"))
                };
                if forced {
                    self.notify(tr!("shell.update.failed"), body, true);
                }
                self.shared.update_check_failed = true;
                self.update_retry_at = Instant::now() + Duration::from_secs(3600);
            }
        }
    }

    /// First start of a newer version: say so once, and remember this version. A config
    /// from before 0.1.3 has no `last_version`; one that finished the tour was used by an
    /// older version, so that counts as an update too.
    pub(super) fn note_version(&mut self) {
        let current = env!("CARGO_PKG_VERSION");
        let g = &self.shared.config.general;
        if g.last_version == current {
            return;
        }
        let updated = if g.last_version.is_empty() {
            g.tour_seen
        } else {
            crate::update::is_newer(current, &g.last_version)
        };
        self.shared.config.general.last_version = current.to_string();
        self.shared.config_dirty = true;
        // The setup.exe that installed this version is still in %TEMP%.
        workers::remove_update_download();
        if updated && self.shared.config.general.show_toast {
            self.push_toast(ToastKind::Updated {
                title: tr!("shell.update.updated", v = current),
                body: String::new(),
            });
        }
    }

    /// Update Now: download, verify and run the installer, or open the release page when
    /// this copy cannot update itself (portable, dev build, no installer listed).
    pub(super) fn install_update(&mut self) {
        if crate::update::store_build() || self.update_installing {
            return;
        }
        let Some(r) = self.update_release.clone() else {
            return;
        };
        let inst = match &r.installer {
            Some(i) if crate::update::can_self_update() => i.clone(),
            _ => {
                self.pending.push_back(Command::OpenUrl(r.url.clone()));
                return;
            }
        };
        log::info!("update: downloading {} ({} bytes)", inst.name, inst.size);
        self.update_installing = true;
        self.shared.update = UpdateState::Downloading {
            tag: r.tag.clone(),
            percent: 0,
        };
        self.notify(
            &tr!("shell.update.downloading", tag = r.tag),
            tr!("shell.update.downloading.body"),
            false,
        );
        workers::download_update(self.worker_tx.clone(), inst);
    }

    /// The installer is here: it runs at once, or when the user is done with what is open
    /// (`tick_update`).
    pub(super) fn update_downloaded(&mut self, result: Result<PathBuf, String>) {
        let path = match result {
            Ok(path) => path,
            Err(e) => return self.update_failed(&e),
        };
        self.update_ready = Some(ReadyUpdate {
            installer: path,
            busy_at: None,
        });
        if let Some(r) = &self.update_release {
            self.shared.update = UpdateState::Ready { tag: r.tag.clone() };
        }
        self.tick_update();
        if self.update_ready.is_some() {
            self.notify(
                tr!("shell.update.ready"),
                tr!("shell.update.ready.body"),
                false,
            );
        }
    }

    /// What the installer would cut short: it closes this copy without asking.
    fn update_must_wait(&self) -> bool {
        self.overlay.is_some()
            || self.queued_annotate.is_some()
            || self.window_capture_pending
            || self.delay.is_some()
            || self.delay_fire_at.is_some()
            || self.scroll.is_some()
            || !matches!(self.rec, Rec::Idle)
            || self.exporting
            || self.unsaved_edits()
    }

    /// Run a downloaded update once nothing is in its way any more.
    pub(super) fn tick_update(&mut self) {
        let wait = self.update_must_wait();
        let Some(ready) = &mut self.update_ready else {
            return;
        };
        if self.quitting {
            return;
        }
        if wait {
            ready.busy_at = Some(Instant::now());
        }
        // Between two captures in a row nothing is open for a moment either.
        if ready.busy_at.is_some_and(|at| at.elapsed() < UPDATE_QUIET) {
            wake::wake_after(Duration::from_secs(1));
            return;
        }
        let Some(ReadyUpdate { installer, .. }) = self.update_ready.take() else {
            return;
        };
        let Some((tag, inst)) = self
            .update_release
            .as_ref()
            .and_then(|r| Some((r.tag.clone(), r.installer.clone()?)))
        else {
            self.update_installing = false;
            return;
        };
        log::info!("update: starting installer {}", installer.display());
        self.shared.update = UpdateState::Installing { tag };
        // The installer asks this copy to quit (`stinkshot quit`) and starts the new version
        // afterwards; nothing else to do here.
        workers::run_installer(self.worker_tx.clone(), installer, inst);
    }

    /// Update Now went wrong before the installer ran: offer the update again and open the
    /// release page.
    pub(super) fn update_failed(&mut self, e: &str) {
        self.update_installing = false;
        self.update_ready = None;
        let Some(r) = self.update_release.clone() else {
            return;
        };
        self.shared.update = UpdateState::Available {
            tag: r.tag,
            self_update: r.installer.is_some(),
        };
        let why = if e.starts_with(crate::update::UNTRUSTED) {
            log::warn!("update: {e}");
            tr!("shell.update.install_untrusted").to_string()
        } else {
            errors::report_network_str(
                "update download",
                e,
                tr!("shell.update.install_failed.body"),
            )
        };
        self.notify(
            tr!("shell.update.install_failed"),
            format!("{why} {}", tr!("shell.update.opening_page")),
            true,
        );
        self.pending.push_back(Command::OpenUrl(r.url));
    }

    /// The installer ended and this copy is still running: it was cancelled or failed before
    /// it asked us to quit. Offer the update again instead of showing Installing forever.
    pub(super) fn installer_exited(&mut self, code: Option<i32>) {
        if !self.update_installing {
            return;
        }
        log::warn!("update: the installer exited with {code:?} without replacing this copy");
        self.update_installing = false;
        if let Some(r) = self.update_release.clone() {
            self.shared.update = UpdateState::Available {
                tag: r.tag,
                self_update: r.installer.is_some(),
            };
        }
        self.notify(
            tr!("shell.update.install_failed"),
            tr!("shell.update.install_stopped"),
            true,
        );
    }
}
