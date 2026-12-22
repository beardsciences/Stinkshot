//! Recording: from the picked region to the saved file.

use super::*;
use stinkshot_record::{MediaInfo, RecordingResult};

#[derive(Clone)]
pub(super) struct PendingRecord {
    pub(super) rect: PxRect,
}

/// The recorder opened during the countdown (`Recorder::prepare`).
pub(super) enum Prep {
    /// Still opening on a worker.
    Waiting,
    Ready(Box<Recorder>),
}

pub(super) enum Rec {
    Idle,
    /// The countdown shows while the recorder opens its devices; it begins recording when the
    /// countdown has closed (`begin_at`).
    Countdown {
        pending: PendingRecord,
        prep: Prep,
        /// Set when the countdown window has closed: recording begins at this time.
        begin_at: Option<Instant>,
    },
    /// Recorder is being created on a worker.
    Starting {
        pending: PendingRecord,
        cancel: bool,
    },
    Active {
        rec: Box<Recorder>,
    },
    /// `stop()` is running on a worker.
    Stopping,
    Trim {
        source: PathBuf,
        done_issued: bool,
    },
}

/// Body of the toast for a saved recording: "00:42 · 1600 × 1000 · 5.0 MB", in the same
/// formats as the recording bar and History.
fn recording_body(duration: Duration, width: u32, height: u32, bytes: u64) -> String {
    use crate::toast::ui_common as uc;
    format!(
        "{} \u{b7} {} \u{b7} {}",
        uc::fmt_clock(duration),
        uc::fmt_dims(width, height),
        uc::fmt_bytes(bytes)
    )
}

/// Capture frame rate of a recording. Every recording is captured as MP4 at the video frame
/// rate, whatever it is saved as: a GIF is sampled down to `gif_fps` on export.
fn record_fps(rc: &stinkshot_core::config::Recording) -> u32 {
    rc.fps.clamp(5, 120)
}

/// HUD summary line: frame rate and audio sources. No format: MP4 or GIF is picked when
/// saving.
fn record_summary(rc: &stinkshot_core::config::Recording, fps: u32) -> String {
    let audio = match (rc.microphone, rc.system_audio) {
        (true, true) => tr!("shell.hud.mic_system"),
        (true, false) => tr!("shell.hud.mic"),
        (false, true) => tr!("shell.hud.system_audio"),
        (false, false) => tr!("shell.hud.no_audio"),
    };
    tr!("shell.hud.summary", fps = fps, audio = audio)
}

impl Shell {
    /// The Record or Scrolling command while the capture overlay has a region selected:
    /// that region is recorded or scroll-captured, like the action bar's buttons.
    pub(super) fn region_hotkey(&mut self, purpose: RegionPurpose) -> bool {
        let taken = self
            .overlay
            .as_mut()
            .is_some_and(|o| o.s.region_hotkey(purpose));
        if taken {
            self.touch();
        }
        taken
    }

    /// Hotkey/CLI/tray "record": start selecting, or stop/cancel the running one.
    pub(super) fn record_command(&mut self) {
        match &self.rec {
            Rec::Idle => {
                if self.region_hotkey(RegionPurpose::Record)
                    || self.overlay.is_some()
                    || self.window_capture_pending
                    || self.scroll.is_some()
                {
                    return;
                }
                self.begin_overlay(OverlayMode::SelectRegion(RegionPurpose::Record));
            }
            Rec::Countdown { .. } => self.record_cancel(),
            Rec::Active { .. } => self.record_stop(),
            _ => self.notify(
                tr!("shell.busy.recording"),
                tr!("shell.busy.recording.record"),
                false,
            ),
        }
    }

    /// Start recording right away (no countdown).
    pub(super) fn begin_recording(&mut self, pending: PendingRecord) {
        let Some(opts) = self.record_options(&pending) else {
            return;
        };
        self.rec = Rec::Starting {
            pending,
            cancel: false,
        };
        workers::start_recorder(&self.env(), opts);
    }

    /// Recorder options for `pending` from the settings; None (after telling the user) when
    /// there is nowhere to write the recording.
    pub(super) fn record_options(&mut self, pending: &PendingRecord) -> Option<RecordOptions> {
        let rc = self.shared.config.recording.clone();
        let output = match workers::temp_recording_path(&self.shared.history) {
            Ok(p) => p,
            Err(e) => {
                let body = report(
                    "temp recording path",
                    &e,
                    tr!("shell.record.temp_failed.body"),
                );
                self.notify(tr!("shell.record.start_failed"), body, true);
                self.rec = Rec::Idle;
                return None;
            }
        };
        Some(RecordOptions {
            region: pending.rect,
            output,
            fps: record_fps(&rc),
            bitrate_kbps: rc.bitrate_kbps.max(500),
            system_audio: rc.system_audio,
            microphone: rc.microphone,
            mic_device: (!rc.mic_device.is_empty()).then(|| rc.mic_device.clone()),
            webcam: rc.webcam.then(|| WebcamOptions {
                device: (!rc.webcam_device.is_empty()).then(|| rc.webcam_device.clone()),
                diameter: rc.webcam_diameter.clamp(64, 480),
                corner: Corner::BottomRight,
            }),
            show_clicks: rc.show_clicks,
            show_keys: rc.show_keys,
            include_cursor: self.shared.config.capture.include_cursor,
            accent: self.shared.accent,
        })
    }

    fn record_summary(&self, fps: u32) -> String {
        record_summary(&self.shared.config.recording, fps)
    }

    pub(super) fn record_stop(&mut self) {
        if !matches!(self.rec, Rec::Active { .. }) {
            return;
        }
        if let Rec::Active { rec, .. } = std::mem::replace(&mut self.rec, Rec::Idle) {
            self.record_frame = None;
            self.record_hud = None;
            self.rec = Rec::Stopping;
            workers::stop_recorder(&self.env(), *rec);
            self.touch();
        }
    }

    pub(super) fn record_cancel(&mut self) {
        match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Countdown { pending, prep, .. } => {
                self.countdown = None;
                match prep {
                    // Nothing was written yet: cancelling deletes the empty file.
                    Prep::Ready(rec) => workers::cancel_recorder(&self.env(), *rec),
                    // Still opening: cancelled when it arrives (`recorder_started`).
                    Prep::Waiting => {
                        self.rec = Rec::Starting {
                            pending,
                            cancel: true,
                        }
                    }
                }
                self.touch();
            }
            Rec::Starting { pending, .. } => {
                self.rec = Rec::Starting {
                    pending,
                    cancel: true,
                };
            }
            Rec::Active { rec, .. } => {
                self.record_frame = None;
                self.record_hud = None;
                workers::cancel_recorder(&self.env(), *rec);
                self.touch();
            }
            Rec::Trim { source, .. } => {
                // The Trim window's Discard: drop the raw recording. The window goes first so
                // its player lets go of the file.
                self.trim = None;
                workers::remove_recording(&source);
                self.touch();
            }
            other => self.rec = other,
        }
    }

    pub(super) fn trim_done(&mut self, start: Duration, end: Duration, as_gif: bool, as_mp4: bool) {
        let Rec::Trim {
            source,
            done_issued,
        } = &mut self.rec
        else {
            return;
        };
        let source = source.clone();
        *done_issued = true;
        if !as_gif && !as_mp4 {
            self.rec = Rec::Idle;
            self.trim = None;
            workers::remove_recording(&source);
            self.touch();
            return;
        }
        // One format picked: once saved, it is the Trim window's primary choice next time.
        self.export_format = (as_gif != as_mp4).then_some(if as_gif {
            VideoFormat::Gif
        } else {
            VideoFormat::Mp4
        });
        self.exporting = true;
        if let Some(t) = &mut self.trim {
            t.s.set_progress(Some(0.0));
        }
        workers::export_recording(&self.env(), source, start, end, as_gif, as_mp4);
    }

    /// After an export that wrote nothing: put the trim window back in its idle state (reopening
    /// it if the user had closed it) so the raw recording can be saved again. False when the
    /// raw file is gone or cannot be read.
    fn keep_trim_for_retry(&mut self) -> bool {
        let Rec::Trim {
            source,
            done_issued,
        } = &mut self.rec
        else {
            return false;
        };
        if !source.exists() {
            return false;
        }
        *done_issued = false;
        if let Some(t) = &mut self.trim {
            t.s.set_progress(None);
            return true;
        }
        match stinkshot_record::probe(source) {
            Ok(info) => {
                self.trim = Some(Slot::new(TrimWindow::new(source.clone(), info)));
                true
            }
            Err(e) => {
                log::warn!("reopen trim window for {}: {e:#}", source.display());
                false
            }
        }
    }

    pub(super) fn tick_recording(&mut self) {
        self.tick_delay();
        // Countdown -> close it -> begin.
        if let Rec::Countdown { begin_at, .. } = &mut self.rec
            && begin_at.is_none()
        {
            let done = self
                .countdown
                .as_ref()
                .map(|c| c.s.finished())
                .unwrap_or(true);
            if done {
                self.countdown = None;
                // A countdown hidden from captures cannot be in the recording; otherwise
                // give its window time to leave the screen (the recorder then waits for a
                // picture captured after `begin`).
                let gap = if self.shared.config.general.hide_from_captures {
                    Duration::ZERO
                } else {
                    DELAY_CLOSE_GAP
                };
                *begin_at = Some(Instant::now() + gap);
                self.touch();
            } else {
                wake::wake_after(Duration::from_millis(100));
            }
        }
        if let Rec::Countdown {
            begin_at: Some(at), ..
        } = &self.rec
        {
            let at = *at;
            if Instant::now() < at {
                wake::wake_after(at.saturating_duration_since(Instant::now()));
            } else if let Rec::Countdown { pending, prep, .. } =
                std::mem::replace(&mut self.rec, Rec::Idle)
            {
                match prep {
                    Prep::Ready(rec) => self.activate_recording(*rec, pending),
                    // Still opening: it begins when it arrives (`recorder_started`).
                    Prep::Waiting => {
                        self.rec = Rec::Starting {
                            pending,
                            cancel: false,
                        }
                    }
                }
            }
        }
        // Live recorder: status, toggles.
        let mut stop_with_error: Option<String> = None;
        let mut mic_failed: Option<String> = None;
        let mut disk_low = false;
        if let Rec::Active { rec, .. } = &mut self.rec {
            let status = rec.status();
            if let Some(err) = status.error.clone() {
                stop_with_error = Some(err);
            } else {
                disk_low = rec.low_disk();
            }
            if let Some(hud) = &mut self.record_hud {
                hud.s.update_status(status);
                if let Some(t) = hud.s.take_toggle_changes() {
                    if t.mic && !rec.mic_open() {
                        let rc = &self.shared.config.recording;
                        let dev = (!rc.mic_device.is_empty()).then(|| rc.mic_device.clone());
                        if let Err(e) = rec.start_mic(dev) {
                            log::warn!("microphone mid-recording: {e:#}");
                            hud.s.set_mic_off();
                            mic_failed = Some(format!("{e:#}"));
                        }
                    }
                    rec.set_mic_muted(!t.mic);
                    rec.set_system_muted(!t.system);
                    rec.set_webcam_visible(t.webcam);
                    // The HUD's one switch covers the overlays Settings turned on; with none
                    // turned on there, it shows both.
                    let rc = &self.shared.config.recording;
                    let any = rc.show_clicks || rc.show_keys;
                    rec.set_overlays(
                        t.overlays && (rc.show_clicks || !any),
                        t.overlays && (rc.show_keys || !any),
                    );
                }
            }
            wake::wake_after(Duration::from_millis(200));
        }
        if let Some(err) = mic_failed {
            let body = report_str("microphone", &err, tr!("shell.record.mic_failed.body"));
            self.notify(tr!("shell.record.mic_failed"), body, true);
        }
        if let Some(err) = stop_with_error {
            let body = report_str_with(
                "recorder reported an error",
                &err,
                tr!("shell.record.problem.body"),
                tr!("shell.record.problem.tail"),
            );
            self.notify(tr!("shell.record.problem"), body, true);
            self.record_stop();
        }
        // Stop while there is still room to finish the file.
        if disk_low {
            log::warn!("recording stopped: the output disk is almost full");
            self.notify(
                tr!("shell.record.disk_low"),
                tr!("shell.record.disk_low.body"),
                true,
            );
            self.record_stop();
        }
        // Trim window closed without a choice: keep the untrimmed recording.
        if self.trim_closed_by_user {
            self.trim_closed_by_user = false;
            if let Rec::Trim {
                source,
                done_issued: false,
            } = &self.rec
                && !self.exporting
            {
                let source = source.clone();
                // The format saved last (MP4 until a GIF is saved).
                let gif = self.shared.config.recording.last_format == VideoFormat::Gif;
                self.exporting = true;
                workers::export_recording(
                    &self.env(),
                    source,
                    Duration::ZERO,
                    Duration::ZERO,
                    gif,
                    !gif,
                );
            }
        }
    }

    pub(super) fn recorder_started(&mut self, result: Result<Recorder, String>) {
        let (pending, cancel) = match std::mem::replace(&mut self.rec, Rec::Idle) {
            Rec::Starting { pending, cancel } => (pending, cancel),
            // Opened during the countdown: it begins once the countdown has closed.
            Rec::Countdown {
                pending,
                prep: Prep::Waiting,
                begin_at,
            } => {
                match result {
                    Ok(rec) => {
                        self.rec = Rec::Countdown {
                            pending,
                            prep: Prep::Ready(Box::new(rec)),
                            begin_at,
                        };
                        // `tick_recording` may be waiting for it already.
                        self.touch();
                    }
                    Err(e) => {
                        // No point counting down to a recording that cannot start.
                        self.countdown = None;
                        let body =
                            report_str("recorder start", &e, tr!("shell.record.start_failed.body"));
                        self.notify(tr!("shell.record.start_failed"), body, true);
                        self.touch();
                    }
                }
                return;
            }
            other => {
                self.rec = other;
                if let Ok(rec) = result {
                    workers::cancel_recorder(&self.env(), rec);
                }
                return;
            }
        };
        match result {
            Ok(rec) if cancel => workers::cancel_recorder(&self.env(), rec),
            Ok(rec) => self.activate_recording(rec, pending),
            Err(e) => {
                let body = report_str("recorder start", &e, tr!("shell.record.start_failed.body"));
                if !cancel {
                    self.notify(tr!("shell.record.start_failed"), body, true);
                }
            }
        }
    }

    /// Begin recording with `rec` (a no-op for one that began already) and show the frame
    /// and HUD.
    fn activate_recording(&mut self, rec: Recorder, pending: PendingRecord) {
        rec.begin();
        let rc = &self.shared.config.recording;
        let toggles = HudToggles {
            mic: rc.microphone,
            system: rc.system_audio,
            webcam: rc.webcam,
            overlays: rc.show_clicks || rc.show_keys,
        };
        let summary = self.record_summary(rec.fps());
        let wanted_fps = rc.fps;
        if rec.fps() < wanted_fps {
            self.notify(
                tr!("shell.record.at_60"),
                tr!("shell.record.needs_hw", fps = wanted_fps),
                false,
            );
        }
        let stop_key = crate::hotkeys::display(&self.shared.config.hotkeys.record);
        self.record_frame = Some(Slot::new(RecordFrame::new(pending.rect)));
        let mut hud = RecordHud::new(pending.rect, summary, toggles);
        // Sources off at start were never opened; the HUD must not offer them. The
        // microphone is the exception: with an audio track it can join mid-recording.
        let available = HudToggles {
            overlays: true,
            mic: toggles.mic || rec.can_add_mic(),
            ..toggles
        };
        hud.set_context(available, stop_key);
        self.record_hud = Some(Slot::new(hud));
        self.rec = Rec::Active { rec: Box::new(rec) };
        self.touch();
    }

    pub(super) fn record_stopped(
        &mut self,
        result: Result<(RecordingResult, MediaInfo), workers::StopFailed>,
    ) {
        match (std::mem::replace(&mut self.rec, Rec::Idle), result) {
            // Quit came after Stop: nobody is left to trim it.
            (_, Ok((res, _))) if self.quitting => workers::keep_recording(&self.env(), res.path),
            (Rec::Stopping, Ok((res, info))) => {
                log::info!(
                    "recording stopped: {} ({:?}, {})",
                    res.path.display(),
                    res.duration,
                    res.encoder
                );
                self.trim = Some(Slot::new(TrimWindow::new(res.path.clone(), info)));
                self.rec = Rec::Trim {
                    source: res.path,
                    done_issued: false,
                };
                self.touch();
            }
            (other, Ok(_)) => self.rec = other,
            (_, Err(e)) => {
                let title = tr!("shell.record.finish_failed");
                let body = report_str(
                    "recorder stop",
                    &e.error,
                    tr!("shell.record.finish_failed.body"),
                );
                match e.file {
                    Some(file) => self.pending.push_back(Command::NotifyFile {
                        title: title.into(),
                        body,
                        file,
                    }),
                    None => self.notify(title, body, true),
                }
            }
        }
    }

    /// Save the recordings an earlier run left behind in this History folder.
    pub(super) fn recover_leftovers(&mut self) {
        if !matches!(self.rec, Rec::Idle) || self.exporting || self.quitting {
            return;
        }
        let files = workers::leftover_recordings(&self.shared.history);
        workers::recover_recordings(&self.env(), files);
    }

    pub(super) fn exported(&mut self, x: workers::Exported) {
        self.exporting = false;
        self.touch();
        let format = self.export_format.take();
        if let Some(format) = format.filter(|_| !x.items.is_empty()) {
            let rc = &mut self.shared.config.recording;
            if rc.last_format != format {
                rc.last_format = format;
                self.shared.config_dirty = true;
            }
        }
        let nothing_written = x.items.is_empty() && x.unlisted.is_empty();
        // Nothing written: the raw recording is still on disk, so keep (or reopen) the trim
        // window and let Save be retried rather than strand the file.
        if let Some(err) = &x.error
            && nothing_written
            && self.keep_trim_for_retry()
        {
            let body = report_str_with(
                "export",
                err,
                tr!("shell.export.failed.body"),
                tr!("shell.export.failed.tail"),
            );
            self.notify(tr!("shell.export.failed"), body, true);
            return;
        }
        self.trim = None;
        self.rec = Rec::Idle;
        if let Some(err) = &x.error {
            let body = if nothing_written {
                report_str("export", err, tr!("shell.export.failed.body"))
            } else {
                report_str_with(
                    "export",
                    err,
                    tr!("shell.export.partial.body"),
                    tr!("shell.export.partial.tail"),
                )
            };
            self.notify(tr!("shell.export.failed"), body, true);
        }
        if let Some(file) = x.unlisted.into_iter().next() {
            self.pending.push_back(Command::NotifyFile {
                title: tr!("shell.saved.unlisted").into(),
                body: tr!("shell.saved.unlisted.body").into(),
                file,
            });
            // Its rescan lists what the folder has.
            let _ = self.bg_kick.send(BgKick::Full);
        }
        if !x.items.is_empty()
            && let Some(t) = &mut self.tray
        {
            t.flash_capture();
        }
        let Some((id, path, _)) = x.items.first().cloned() else {
            return;
        };
        if !self.shared.config.general.show_toast {
            return;
        }
        let gif_only = x.items.iter().all(|(_, _, k)| *k == ItemKind::Gif);
        let title = if x.items.len() > 1 {
            tr!("shell.saved.mp4_gif").to_string()
        } else if gif_only {
            tr!("shell.saved.gif").to_string()
        } else {
            tr!("shell.saved.recording").to_string()
        };
        let body = recording_body(x.duration, x.width, x.height, x.bytes);
        let item = self.in_history(&path).then_some(id);
        self.push_toast(ToastKind::Recording {
            thumb: x.thumb.map(|t| t.card_thumbnail(360, 220)),
            title,
            body,
            item,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_toast_body() {
        assert_eq!(
            recording_body(Duration::from_secs(42), 1600, 1000, 5 * 1024 * 1024),
            "00:42 \u{b7} 1600 \u{d7} 1000 \u{b7} 5.0 MB"
        );
    }

    #[test]
    fn hud_summary_names_no_format() {
        let rc = stinkshot_core::config::Recording::default();
        let s = record_summary(&rc, rc.fps);
        assert!(!s.contains("MP4") && !s.contains("GIF") && !s.contains("H.264"));
        assert!(s.contains(&format!("{} FPS", rc.fps)));
        assert!(s.contains("System Audio"));
        // The rate in use, not the setting, when 120 FPS fell back to 60.
        assert!(record_summary(&rc, 60).contains("60 FPS"));
    }

    #[test]
    fn recordings_capture_at_the_video_rate() {
        let mut rc = stinkshot_core::config::Recording {
            fps: 60,
            gif_fps: 10,
            ..Default::default()
        };
        // The GIF rate is applied at export, not while recording.
        assert_eq!(record_fps(&rc), 60);
        rc.fps = 500;
        assert_eq!(record_fps(&rc), 120);
        rc.fps = 1;
        assert_eq!(record_fps(&rc), 5);
    }
}
