//! English strings for the shell group: shell.rs, shell/, tray.rs, toast.rs, pin.rs,
//! record_ui.rs, errors.rs, actions.rs, cli.rs output and the rest of crates/app.
//! Keys start with `shell.`.

pub fn get(key: &str) -> Option<&'static str> {
    Some(match key {
        "shell.tray.history" => "History",
        "shell.tray.settings" => "Settings",
        "shell.tray.quit" => "Quit",
        "shell.tray.more" => "More",
        "shell.open_picture" => "Open Picture",
        "shell.open_picture.menu" => "Open Picture...",
        "shell.open_picture.pictures" => "Pictures",
        "shell.open_picture.all_files" => "All Files",
        "shell.picture.failed" => "Could Not Open Picture",
        "shell.picture.failed.body" => "Windows cannot read {file} as a picture.",
        "shell.picture.dialog_failed" => "The Open dialog could not be shown.",
        "shell.explorer.edit" => "Edit with Stinkshot",
        "shell.action.region" => "Region",
        "shell.action.window" => "Window",
        "shell.action.fullscreen" => "Full Screen",
        "shell.action.scrolling" => "Scrolling Capture",
        "shell.action.ocr" => "Copy Text (OCR)",
        "shell.action.repeat_last" => "Repeat Last Region",
        "shell.action.delayed_region" => "Region After Delay",
        "shell.action.selected_text" => "Capture Selected Text",
        "shell.action.selected_paragraph" => "Capture Selected Paragraph",
        "shell.action.pick_color" => "Pick Color",
        "shell.action.pin_clipboard" => "Pin Clipboard",
        "shell.action.record" => "Record",
        "shell.action.open_history" => "Open History",
        "shell.action.region.desc" => "Freeze the screen and drag a region.",
        "shell.action.window.desc" => "Capture the active window with its rounded corners.",
        "shell.action.fullscreen.desc" => "Capture the monitor under the cursor.",
        "shell.action.scrolling.desc" => "Select a region to scroll and capture as one tall image.",
        "shell.action.ocr.desc" => "Select a region and copy the recognized text.",
        "shell.action.repeat_last.desc" => "Capture the previous region again.",
        "shell.action.delayed_region.desc" => {
            "Wait a few seconds to open a menu or tooltip, then select a region."
        }
        "shell.action.selected_text.desc" => "Capture the text highlighted in the active app.",
        "shell.action.selected_paragraph.desc" => {
            "Capture the paragraphs around the highlighted text."
        }
        "shell.selected_text.none" => "No Selected Text",
        "shell.selected_text.none.body" => "Select text in the app first.",
        "shell.action.pick_color.desc" => "Click any pixel to copy its color as hex, RGB or HSL.",
        "shell.action.pin_clipboard.desc" => {
            "Keeps a copied picture or text on top of other windows."
        }
        "shell.action.record.desc" => "Select a region and record. Save as MP4 or GIF after.",
        "shell.error.disk_full" => "The disk is full. Free up some space, then try again.",
        "shell.error.access_denied" => {
            "Windows blocked access to the file or folder. Check its permissions or choose another folder."
        }
        "shell.error.path_too_long" => {
            "The file path is too long. Choose a shorter folder or file name pattern."
        }
        "shell.error.not_found" => {
            "The file or folder could not be found. It may have been moved or deleted."
        }
        "shell.error.in_use" => "Another program is using the file. Close it, then try again.",
        "shell.error.network_path" => {
            "The network location is not reachable. Check the connection, then try again."
        }
        "shell.error.clipboard_busy" => {
            "Another app is using the clipboard. Try again in a moment."
        }
        "shell.error.offline" => {
            "Could not reach stinkshot.com. Check your connection and try again."
        }
        "shell.error.unsupported" => {
            "This is not supported on this system yet. It works on Windows for now."
        }
        "shell.unsupported" => "Not Available Yet",
        "shell.toast.edit" => "Edit",
        "shell.toast.copy" => "Copy",
        "shell.toast.pin" => "Pin",
        "shell.toast.copy_text" => "Copy Text",
        "shell.toast.folder" => "Show in Folder",
        "shell.toast.delete" => "Move to Recycle Bin",
        "shell.toast.play" => "Play",
        "shell.toast.edit.tip" => "Open in Editor",
        "shell.toast.copy_file.tip" => "Copy the File to the Clipboard",
        "shell.toast.copy_image.tip" => "Copy the Image to the Clipboard",
        "shell.toast.pin.tip" => "Pin to Screen",
        "shell.toast.copy_text.tip" => "Copy Recognized Text",
        "shell.toast.dismiss" => "Dismiss",
        "shell.toast.ocr_missing" => "Needs a Windows Text Recognition Language",
        "shell.tray.update_check_on" => "Update Checks On",
        "shell.tray.stop_recording" => "Stop Recording",
        "shell.pin.copied" => "Copied",
        "shell.pin.copy_failed" => "Could Not Copy",
        "shell.pin.copy_image" => "Copy Image",
        "shell.pin.open_editor" => "Open in Editor",
        "shell.pin.reset_zoom" => "Reset Zoom to 100%",
        "shell.pin.close" => "Close Pin",
        "shell.pin.clipboard_empty" => "Nothing to Pin",
        "shell.pin.clipboard_empty.body" => "Copy a picture or some text first.",
        "shell.pin.clipboard_title" => "Clipboard",
        "shell.pin.click_through" => "Click Through",
        "shell.pin.click_through.on" => "Clicks Go Through This Pin",
        "shell.pin.click_through.on.body" => {
            "To undo it, choose Make Pins Clickable in the tray menu."
        }
        "shell.tray.pins_clickable" => "Make Pins Clickable",
        "shell.pin.opacity.tip" => "Opacity (Ctrl+Wheel)",
        "shell.pin.copy.tip" => "Copy (Ctrl+C)",
        "shell.pin.close.tip" => "Close Pin (Esc)",
        "shell.pin.edit.tip" => "Open in Editor (Double-Click)",
        "shell.pin.window_title" => "Pin: {name}",
        "shell.notice.no_last_region" => "Select a Region First",
        "shell.notice.last_region_off_screen" => "Last Region Is Off Screen",
        "shell.error.window_capture" => {
            "Windows could not capture that window. Try again, or use Region capture."
        }
        "shell.start.retry" => "Try starting it again.",
        "shell.welcome.no_key" => {
            "Capture from the Stinkshot tray icon. Start Stinkshot again to open History."
        }
        "shell.hud.mic_system" => "Mic + System",
        "shell.hud.mic" => "Mic",
        "shell.hud.system_audio" => "System Audio",
        "shell.hud.no_audio" => "No Audio",
        "shell.hotkeys.inactive" => "Some Hotkeys Are Not Active",
        "shell.history_dir.fallback" => "History Folder Unavailable",
        "shell.history_dir.fallback.body" => {
            "{dir} could not be opened. Captures go to the default folder until it is back."
        }
        "shell.tray.unavailable" => "Tray Icon Unavailable",
        "shell.tray.unavailable.body" => {
            "Stinkshot is still running. Use the hotkeys or the command line."
        }
        "shell.welcome.title" => "Stinkshot Is Running",
        "shell.star.failed.body" => {
            "The history index could not be updated. Try again in a moment."
        }
        "shell.star.failed" => "Could Not Update Star",
        "shell.busy.recording" => "Recording in Progress",
        "shell.busy.recording.capture" => "Finish the recording first.",
        "shell.busy.capture_open" => "Finish the current capture first.",
        "shell.busy.capture" => "Finish the current capture first.",
        "shell.busy.recording.edit" => "Finish the recording first.",
        "shell.capture.no_image.body" => {
            "Windows did not return the screen image. Try again, or restart Stinkshot if it keeps failing."
        }
        "shell.capture.screen_failed" => "Could Not Capture the Screen",
        "shell.capture.no_window" => "No Window to Capture",
        "shell.capture.no_window.body" => "Click the window first, then try again.",
        "shell.capture.no_monitor.body" => {
            "That monitor was not in the screen image. Move the cursor onto it and try again."
        }
        "shell.ocr.no_text" => "No Text Found",
        "shell.ocr.empty" => "The selection was empty.",
        "shell.selection.lost" => "Could Not Read the Selection",
        "shell.selection.lost.body" => "The screen snapshot was lost. Try again.",
        "shell.selection.too_small" => "Selection Too Small",
        "shell.selection.too_small.scroll" => "Select a larger area to scroll-capture.",
        "shell.selection.too_small.record" => "Select a larger area to record.",
        "shell.busy.recording.record" => "Finish the recording first.",
        "shell.record.temp_failed.body" => {
            "The history folder is not ready for recording. Check it in Settings > History."
        }
        "shell.record.start_failed" => "Could Not Start Recording",
        "shell.record.problem.body" => "The recording was interrupted.",
        "shell.record.problem.tail" => "Stopping and keeping what was recorded.",
        "shell.record.problem" => "Recording Problem",
        "shell.record.disk_low" => "Disk Almost Full",
        "shell.record.disk_low.body" => "Recording stopped to keep what was recorded.",
        "shell.capture.window_failed" => "Could Not Capture the Window",
        "shell.scroll.stopped" => "Scrolling Capture Stopped Early",
        "shell.scroll.stopped.body" => "The page stopped matching. What was captured is kept.",
        "shell.scroll.stopped.error" => {
            "The screen could not be captured. What was captured is kept."
        }
        "shell.scroll.failed.body" => {
            "Nothing could be captured from that area. Try again with the page scrolled to the top."
        }
        "shell.scroll.failed" => "Could Not Finish Scrolling Capture",
        "shell.record.finish_failed.body" => {
            "The recording file could not be finished. Try recording again."
        }
        "shell.record.finish_failed" => "Could Not Finish the Recording",
        "shell.record.recovered" => "Recording Recovered",
        "shell.record.recovered.body" => "An unsaved recording was added to History.",
        "shell.record.not_saved" => "Recording Not in History Yet",
        "shell.record.not_saved.body" => "A recording from last time could not be saved.",
        "shell.record.not_saved.tail" => "Stinkshot tries again at the next start.",
        "shell.record.unreadable" => "Recording Was Cut Off",
        "shell.record.unreadable.body" => {
            "Stinkshot closed before it was finished, and the file does not play. It is kept for a week."
        }
        "shell.edits.kept" => "Unsaved Edits Are in History",
        "shell.edits.kept.body" => {
            "Stinkshot had to close. Your edits were saved as a new capture."
        }
        "shell.saved.unlisted" => "Recording Saved, but Not in History",
        "shell.saved.unlisted.body" => {
            "The file is in the History folder. Stinkshot will try to list it again."
        }
        "shell.record.at_60" => "Recording at 60 FPS",
        "shell.record.mic_failed" => "Microphone Not Added",
        "shell.record.mic_failed.body" => "It could not be opened. Recording continues without it.",
        "shell.record.start_failed.body" => {
            "Windows could not start the screen recorder. Try a smaller area or restart Stinkshot."
        }
        "shell.export.failed.body" => "The recording could not be exported.",
        "shell.export.failed.tail" => "The trim window is still open. Try Save again.",
        "shell.export.failed" => "Could Not Export the Recording",
        "shell.export.partial.body" => "Part of the export failed.",
        "shell.export.partial.tail" => "What was saved is in History.",
        "shell.saved.mp4_gif" => "MP4 and GIF Saved",
        "shell.saved.gif" => "GIF Saved",
        "shell.saved.recording" => "Recording Saved",
        "shell.pin.default_title" => "Pinned Capture",
        "shell.saved.text" => "Text Copied",
        "shell.saved.updated" => "Capture Updated",
        "shell.saved.copy" => "Saved as Copy",
        "shell.saved.pinned" => "Pinned to Screen",
        "shell.saved.printed" => "Sent to Printer",
        "shell.print.failed" => "Could Not Print",
        "shell.print.failed.body" => {
            "Check that a printer is set up in Windows Settings, then try again."
        }
        "shell.saved.copied" => "Copied to Clipboard",
        "shell.saved.history" => "Saved to History",
        "shell.update.store" => "Updates Come From the Microsoft Store",
        "shell.update.store.body" => "Open the Microsoft Store to check for a newer version.",
        "shell.update.off" => "Update Checks Are Off",
        "shell.update.off.body" => {
            "Turn them on in Settings > About. They are the only network request."
        }
        "shell.update.available.body" => "Download it from stinkshot.com.",
        "shell.update.current" => "Stinkshot Is Up to Date",
        "shell.update.untrusted" => {
            "The release info failed its signature check, so it was ignored."
        }
        "shell.update.unsigned" => {
            "The latest release has no signed release info yet. Try again later."
        }
        "shell.update.no_answer" => "The update server did not answer. Try again later.",
        "shell.update.failed" => "Could Not Check for Updates",
        "shell.update.available.install" => "Restarts when done.",
        "shell.update.downloading" => "Downloading Stinkshot {tag}",
        "shell.update.downloading.body" => "Restarts when done.",
        "shell.update.ready" => "Update Ready",
        "shell.update.ready.body" => "It installs when your capture, recording or edits are done.",
        "shell.update.install_failed" => "Could Not Update",
        "shell.update.install_stopped" => "The installer closed before it finished.",
        "shell.update.install_failed.body" => "The download did not finish.",
        "shell.update.install_untrusted" => {
            "The download did not match the signed release info, so it was deleted."
        }
        "shell.update.opening_page" => "Opening the download page instead.",
        "shell.update.updated" => "Updated to {v}",
        "shell.tray.update_now" => "Update to {tag}",
        "shell.toast.update_now" => "Update Now",
        "shell.toast.update_now.tip" => "Download, Install and Restart",
        "shell.toast.download" => "Download",
        "shell.toast.download.tip" => "Open the Download Page",
        "shell.toast.whats_new" => "What's New",
        "shell.toast.whats_new.tip" => "Open the Release Notes",
        "shell.config.save_failed.body" => "The settings file could not be written.",
        "shell.config.save_failed.tail" => "Your changes apply until Stinkshot restarts.",
        "shell.config.save_failed" => "Could Not Save Settings",
        "shell.config.reset" => "Some Settings Were Reset",
        "shell.config.reset_all" => "Settings Were Reset",
        "shell.config.reset.body" => "The settings file was damaged. The old file is kept.",
        "shell.config.unread" => "Settings Could Not Be Read",
        "shell.config.unread.body" => {
            "Another program may be using the file. Until it can be read, Stinkshot uses the defaults and does not save changes."
        }
        "shell.diagnostics.saved" => "Diagnostics Saved",
        "shell.diagnostics.saved.body" => "Saved as {name}. Attach it to your report.",
        "shell.diagnostics.failed" => "Could Not Save Diagnostics",
        "shell.diagnostics.failed.body" => "The file could not be written.",
        "shell.history_dir.failed.body" => "Stinkshot could not use that folder.",
        "shell.history_dir.failed.tail" => "History stays in the previous folder.",
        "shell.history_dir.failed" => "Could Not Open That History Folder",
        "shell.start.failed" => "Stinkshot could not start. {why}",
        "shell.welcome.key" => {
            "Press {key} to capture a region, or use the tray icon. Start Stinkshot again to open History."
        }
        "shell.hud.summary" => "{fps} FPS · {audio}",
        "shell.record.needs_hw" => "{fps} FPS needs hardware encoding.",
        "shell.saved.as" => "Saved {name}",
        "shell.update.available" => "Stinkshot {tag} Is Available",
        "shell.update.current.body" => "Version {v} is the latest release.",
        "shell.tray.update_available" => "Update Available: {tag}",
        "shell.pin.opacity" => "Opacity {pct}%",
        "shell.error.log_hint" => "Details are in the log (Settings > Help > File Locations).",
        "shell.countdown.cancel" => "Esc to Cancel",
        "shell.hud.stop_trim" => "Stop and Trim",
        "shell.hud.resume" => "Resume",
        "shell.hud.pause" => "Pause",
        "shell.hud.microphone" => "Microphone",
        "shell.hud.webcam" => "Webcam",
        "shell.hud.show_input" => "Show Clicks and Keys",
        "shell.hud.stop" => "Stop",
        "shell.hud.problem" => "Recording Problem · Saving",
        "shell.trim.discard_prompt" => "Discard This Recording?",
        "shell.trim.discard_prompt.body" => "It has not been saved yet. This cannot be undone.",
        "shell.trim.save_prompt" => "Save This Recording?",
        "shell.trim.title" => "Trim Recording",
        "shell.trim.loading" => "Loading Preview",
        "shell.trim.no_preview" => "No Preview",
        "shell.trim.reading" => "Reading Frames",
        "shell.trim.hint.in" => "In",
        "shell.trim.hint.out" => "Out",
        "shell.trim.hint.arrows" => "Arrows",
        "shell.trim.hint.move" => "Move",
        "shell.trim.hint.second" => "1 s",
        "shell.trim.hint.shift_arrows" => "Shift+Arrows",
        "shell.trim.hint.space" => "Space",
        "shell.trim.hint.play" => "Play",
        "shell.trim.playhead" => "Playhead",
        "shell.trim.start" => "Trim Start",
        "shell.trim.end" => "Trim End",
        "shell.trim.cut" => "Cut Out",
        "shell.trim.cut.tip" => "Cut Out a Part",
        "shell.trim.cut_start" => "Cut Start",
        "shell.trim.cut_end" => "Cut End",
        "shell.trim.put_back" => "Put Back",
        "shell.trim.key.delete" => "Del",
        "shell.trim.gif_warning" => "Long clips make very large GIFs. MP4 is smaller.",
        "shell.trim.discard" => "Discard",
        "shell.trim.keep_editing" => "Keep Editing",
        "shell.trim.save_untrimmed" => "Save Untrimmed",
        "shell.scroll.cancel" => "Cancel",
        "shell.scroll.stop_here" => "Stop Here",
        "shell.hud.off_in_settings" => "{name} Is Off in Settings > Recording",
        "shell.hud.on" => "{name} On",
        "shell.hud.off" => "{name} Off",
        "shell.hud.stop_trim_key" => "Stop and Trim ({key})",
        "shell.hud.dropped" => "{summary} \u{b7} {n} Frames Skipped",
        "shell.hud.dropped_one" => "{summary} \u{b7} 1 Frame Skipped",
        "shell.hud.mic_lost" => "Microphone Disconnected",
        "shell.hud.system_lost" => "No Playback Device",
        "shell.trim.save_prompt.body" => {
            "Not saved yet. Save Untrimmed keeps the whole recording as {fmt}."
        }
        "shell.trim.keep" => "Keep {t}",
        "shell.scroll.stitching" => "Capturing Screen {n}",
        "shell.internal.title" => "Something Went Wrong",
        "shell.clipboard.busy_saved" => {
            "Another app is using the clipboard. The capture is saved. Use Copy on the toast or in History."
        }
        "shell.clipboard.refused_saved" => {
            "Windows refused the image on the clipboard. The capture is in History. Try Copy there."
        }
        "shell.clipboard.refused" => {
            "Windows did not accept it on the clipboard. Try again in a moment."
        }
        "shell.item.unreadable" => "The file could not be read. It may have been moved or deleted.",
        "shell.save.history_failed.body" => {
            "The capture could not be written to the history folder."
        }
        "shell.save.history_failed" => "Could Not Save to History",
        "shell.save.history_failed.elsewhere" => "It was saved to {dir} instead.",
        "shell.save.history_failed.clipboard" => "It was copied to the clipboard instead.",
        "shell.save.history_failed.lost" => "The capture was not kept.",
        "shell.save.flattened" => "Annotations Not Editable",
        "shell.save.flattened.body" => {
            "The picture is saved, but its annotations can no longer be changed."
        }
        "shell.saved.default_folder" => "Saved to Default Folder",
        "shell.history_dir.changed" => "History Folder Changed",
        "shell.history_dir.changed.body" => {
            "Captures in {dir} stay there and no longer show in History."
        }
        "shell.history_dir.back" => "History Folder Available",
        "shell.history_dir.back.body" => "{dir} is connected again. Captures go there now.",
        "shell.end_session.reason" => "Saving your work",
        "shell.crash.body" => {
            "Stinkshot hit an internal error and had to close. Details are in the log: {log}"
        }
        "shell.discard.quit" => "An Editor Window has unsaved edits. Quit and discard them?",
        "shell.clipboard.failed" => "Could Not Copy to Clipboard",
        "shell.save_as.failed" => "Could Not Save the File",
        "shell.save_as.failed.body" => "The file could not be written there. Try another folder.",
        "shell.save_as.open_failed" => "Could Not Open Save As",
        "shell.save_as.open_failed.body" => "The capture is still in History.",
        "shell.ocr.nothing" => "Nothing readable in the selection.",
        "shell.ocr.copy_failed" => "Could Not Copy Text",
        "shell.ocr.failed" => "Could Not Recognize Text",
        "shell.ocr.failed.capture" => {
            "Windows could not read text from the capture. Try a larger or sharper selection."
        }
        "shell.ocr.failed.selection" => {
            "Windows could not read text from the selection. Try a larger or sharper selection."
        }
        "shell.item.image_copied" => "Image Copied",
        "shell.item.file_copied" => "File Copied",
        "shell.item.files_copied" => "{n} Files Copied",
        "shell.ocr.item_none" => "This item has no recognizable text.",
        "shell.item.pin_failed" => "Could Not Pin",
        "shell.item.pin_failed.body" => {
            "The image could not be loaded. It may have been moved or deleted."
        }
        "shell.item.edit_failed" => "Could Not Open for Editing",
        "shell.item.canvas_failed" => "Could Not Add to Canvas",
        "shell.canvas.name" => "Canvas",
        "shell.item.edit_failed.body" => {
            "The image could not be loaded. It may have been moved or deleted."
        }
        "shell.item.in_use" => "Close any program that has it open, then try again.",
        "shell.item.delete_failed" => "Could Not Delete",
        "shell.item.forget_failed.body" => {
            "The file is in the Recycle Bin but still listed. Restart Stinkshot to refresh History."
        }
        "shell.item.open_failed.body" => {
            "Windows could not open it. Check that the file still exists."
        }
        "shell.item.open_failed" => "Could Not Open",
        "shell.item.not_found" => "Could Not Find That Item",
        "shell.item.not_found.body" => "It may have been moved or deleted.",
        "shell.history.read_failed.body" => {
            "The history index could not be read. Restart Stinkshot and try again."
        }
        "shell.history.read_failed" => "Could Not Read History",
        "shell.url.failed.body" => {
            "Windows could not open your web browser. Check that a default browser is set."
        }
        "shell.url.failed" => "Could Not Open the Page",
        "shell.internal.body" => {
            "Stinkshot hit an internal error and stopped that task. Try again. {hint}"
        }
        "shell.ocr.none" => "No Text Recognition Language Installed",
        "shell.ocr.unavailable" => "Text Recognition Not Available",
        "shell.ocr.none.body" => {
            "Add a language with text recognition in Windows Settings > Time & language > Language & region."
        }
        "shell.item.recycle_failed" => {
            "Windows could not move it to the Recycle Bin, so it was kept. {why}"
        }
        "shell.item.recycle_failed_many" => {
            "Windows could not move {n} of them to the Recycle Bin, so they were kept. {why}"
        }
        "shell.hotkey.row.invalid" => "Not a valid key combination. Record it again.",
        "shell.hotkey.row.duplicate" => "Also set for another action, so only one of them works.",
        "shell.hotkey.row.in_use" => {
            "Already used by another program. Close it or pick a different key."
        }
        "shell.hotkey.row.not_registered" => "Windows could not register it. Pick a different key.",
        "shell.hotkey.unavailable" => {
            "Global hotkeys are unavailable. Use the tray icon, or restart Stinkshot."
        }
        "shell.hotkey.prtsc_failed" => {
            "Could not take over Print Screen. It may still open Snipping Tool. Turn off Take Over Print Screen or try again."
        }
        "shell.hotkey.snip_thread_failed" => {
            "Stinkshot could not start its shortcut listener. Restart Stinkshot and try again."
        }
        "shell.hotkey.snip_failed" => {
            "Win+Shift+S and Win+Shift+R still open Snipping Tool. Turn Replace Snipping Tool off and on, or restart Stinkshot."
        }
        "shell.hotkey.not_set" => "Not Set",
        "shell.toggle.on" => "On",
        "shell.toggle.off" => "Off",
        "shell.hotkey.phrase.invalid" => "is not a valid key combination",
        "shell.hotkey.phrase.duplicate" => "is set for both",
        "shell.hotkey.phrase.in_use" => "is already used by another program",
        "shell.hotkey.phrase.not_registered" => "could not be registered with Windows",
        "shell.hotkey.invalid" => {
            "{key} ({action}) {phrase}. Record it again in Settings > Hotkeys."
        }
        "shell.hotkey.duplicate" => {
            "{key} {phrase} {other} and {action}. Only {other} works. Change one in Settings > Hotkeys."
        }
        "shell.hotkey.in_use" => {
            "{key} ({action}) {phrase}. Close that program or pick another key in Settings > Hotkeys."
        }
        "shell.hotkey.not_registered" => {
            "{key} ({action}) {phrase}. Pick a different key in Settings > Hotkeys."
        }
        "shell.about.version" => "Version {v}",
        "shell.save_as.png" => "PNG Image",
        "shell.save_as.jpeg" => "JPEG Image",
        "shell.save_as.webp" => "WebP Image",
        "shell.save_as.pdf" => "PDF Document",
        "shell.save_as.title" => "Save Capture As",
        "shell.trim.save_gif" => "Save GIF",
        "shell.trim.save_mp4" => "Save MP4",
        "shell.tray.help" => "Help",
        "shell.tour.skip" => "Skip Tour",
        "shell.tour.back" => "Back",
        "shell.tour.next" => "Next",
        "shell.tour.done" => "Done",
        "shell.tour.open_help" => "Open Help",
        "shell.tour.window_title" => "Welcome to Stinkshot",
        "shell.tour.tray.dbl" => "Double-Click Tray",
        "shell.tour.tray.right" => "Right-Click Tray",
        "shell.tour.try.title" => "Things to Try",
        "shell.tour.try.wheel" => "Wheel",
        "shell.tour.try.pick" => "Hover and Scroll to Pick a Button or Panel",
        "shell.tour.try.scroll" => "Scrolling Capture",
        "shell.tour.try.sensitive" => "Find Sensitive Info",
        "shell.tour.try.history" => "Edit Any Capture Later From History",
        "shell.tour.try_capture" => "Try a Capture",
        "shell.tour.hotkeys.title" => "Capture with a Hotkey",
        "shell.tour.hotkeys.body" => "Press {key} to capture a region, or click the tray icon.",
        "shell.tour.hotkeys.body_unset" => {
            "Set a region hotkey in Settings > Hotkeys, or use the tray icon."
        }
        "shell.tour.privacy.title" => "Your Captures Never Leave Your PC",
        "shell.tour.privacy.captures" => "Captures",
        "shell.tour.privacy.updates" => "Check for Updates",
        "shell.tour.privacy.updates.what" => "Off Until You Turn It On",
        "shell.a11y.item" => "{source}, {w} by {h}, {date}",
        _ => return None,
    })
}

/// Every key above, for the key test.
#[cfg(test)]
pub const KEYS: &[&str] = &[
    "shell.tray.history",
    "shell.tray.settings",
    "shell.tray.quit",
    "shell.tray.more",
    "shell.open_picture",
    "shell.open_picture.menu",
    "shell.open_picture.pictures",
    "shell.open_picture.all_files",
    "shell.picture.failed",
    "shell.picture.failed.body",
    "shell.picture.dialog_failed",
    "shell.explorer.edit",
    "shell.action.region",
    "shell.action.window",
    "shell.action.fullscreen",
    "shell.action.scrolling",
    "shell.action.ocr",
    "shell.action.repeat_last",
    "shell.action.delayed_region",
    "shell.action.selected_text",
    "shell.action.selected_paragraph",
    "shell.action.pick_color",
    "shell.action.pin_clipboard",
    "shell.action.record",
    "shell.action.open_history",
    "shell.action.region.desc",
    "shell.action.window.desc",
    "shell.action.fullscreen.desc",
    "shell.action.scrolling.desc",
    "shell.action.ocr.desc",
    "shell.action.repeat_last.desc",
    "shell.action.delayed_region.desc",
    "shell.action.selected_text.desc",
    "shell.action.selected_paragraph.desc",
    "shell.selected_text.none",
    "shell.selected_text.none.body",
    "shell.action.pick_color.desc",
    "shell.action.pin_clipboard.desc",
    "shell.action.record.desc",
    "shell.error.disk_full",
    "shell.error.access_denied",
    "shell.error.path_too_long",
    "shell.error.not_found",
    "shell.error.in_use",
    "shell.error.network_path",
    "shell.error.clipboard_busy",
    "shell.error.offline",
    "shell.error.unsupported",
    "shell.unsupported",
    "shell.toast.edit",
    "shell.toast.copy",
    "shell.toast.pin",
    "shell.toast.copy_text",
    "shell.toast.folder",
    "shell.toast.delete",
    "shell.toast.play",
    "shell.toast.edit.tip",
    "shell.toast.copy_file.tip",
    "shell.toast.copy_image.tip",
    "shell.toast.pin.tip",
    "shell.toast.copy_text.tip",
    "shell.toast.dismiss",
    "shell.toast.ocr_missing",
    "shell.tray.update_check_on",
    "shell.tray.stop_recording",
    "shell.pin.copied",
    "shell.pin.copy_failed",
    "shell.pin.copy_image",
    "shell.pin.open_editor",
    "shell.pin.reset_zoom",
    "shell.pin.close",
    "shell.pin.clipboard_empty",
    "shell.pin.clipboard_empty.body",
    "shell.pin.clipboard_title",
    "shell.pin.click_through",
    "shell.pin.click_through.on",
    "shell.pin.click_through.on.body",
    "shell.tray.pins_clickable",
    "shell.pin.opacity.tip",
    "shell.pin.copy.tip",
    "shell.pin.close.tip",
    "shell.pin.edit.tip",
    "shell.pin.window_title",
    "shell.notice.no_last_region",
    "shell.notice.last_region_off_screen",
    "shell.error.window_capture",
    "shell.start.retry",
    "shell.welcome.no_key",
    "shell.hud.mic_system",
    "shell.hud.mic",
    "shell.hud.system_audio",
    "shell.hud.no_audio",
    "shell.hotkeys.inactive",
    "shell.history_dir.fallback",
    "shell.history_dir.fallback.body",
    "shell.tray.unavailable",
    "shell.tray.unavailable.body",
    "shell.welcome.title",
    "shell.star.failed.body",
    "shell.star.failed",
    "shell.busy.recording",
    "shell.busy.recording.capture",
    "shell.busy.capture_open",
    "shell.busy.capture",
    "shell.busy.recording.edit",
    "shell.capture.no_image.body",
    "shell.capture.screen_failed",
    "shell.capture.no_window",
    "shell.capture.no_window.body",
    "shell.capture.no_monitor.body",
    "shell.ocr.no_text",
    "shell.ocr.empty",
    "shell.selection.lost",
    "shell.selection.lost.body",
    "shell.selection.too_small",
    "shell.selection.too_small.scroll",
    "shell.selection.too_small.record",
    "shell.busy.recording.record",
    "shell.record.temp_failed.body",
    "shell.record.start_failed",
    "shell.record.problem.body",
    "shell.record.problem.tail",
    "shell.record.problem",
    "shell.record.disk_low",
    "shell.record.disk_low.body",
    "shell.capture.window_failed",
    "shell.scroll.stopped",
    "shell.scroll.stopped.body",
    "shell.scroll.stopped.error",
    "shell.scroll.failed.body",
    "shell.scroll.failed",
    "shell.record.finish_failed.body",
    "shell.record.finish_failed",
    "shell.record.recovered",
    "shell.record.recovered.body",
    "shell.record.not_saved",
    "shell.record.not_saved.body",
    "shell.record.not_saved.tail",
    "shell.record.unreadable",
    "shell.record.unreadable.body",
    "shell.edits.kept",
    "shell.edits.kept.body",
    "shell.saved.unlisted",
    "shell.saved.unlisted.body",
    "shell.record.at_60",
    "shell.record.mic_failed",
    "shell.record.mic_failed.body",
    "shell.record.start_failed.body",
    "shell.export.failed.body",
    "shell.export.failed.tail",
    "shell.export.failed",
    "shell.export.partial.body",
    "shell.export.partial.tail",
    "shell.saved.mp4_gif",
    "shell.saved.gif",
    "shell.saved.recording",
    "shell.pin.default_title",
    "shell.saved.text",
    "shell.saved.updated",
    "shell.saved.copy",
    "shell.saved.pinned",
    "shell.saved.printed",
    "shell.print.failed",
    "shell.print.failed.body",
    "shell.saved.copied",
    "shell.saved.history",
    "shell.update.store",
    "shell.update.store.body",
    "shell.update.off",
    "shell.update.off.body",
    "shell.update.available.body",
    "shell.update.current",
    "shell.update.untrusted",
    "shell.update.unsigned",
    "shell.update.no_answer",
    "shell.update.failed",
    "shell.config.save_failed.body",
    "shell.config.save_failed.tail",
    "shell.config.save_failed",
    "shell.config.reset",
    "shell.config.reset_all",
    "shell.config.reset.body",
    "shell.config.unread",
    "shell.config.unread.body",
    "shell.diagnostics.saved",
    "shell.diagnostics.saved.body",
    "shell.diagnostics.failed",
    "shell.diagnostics.failed.body",
    "shell.history_dir.failed.body",
    "shell.history_dir.failed.tail",
    "shell.history_dir.failed",
    "shell.start.failed",
    "shell.welcome.key",
    "shell.hud.summary",
    "shell.record.needs_hw",
    "shell.saved.as",
    "shell.update.available",
    "shell.update.current.body",
    "shell.tray.update_available",
    "shell.update.available.install",
    "shell.update.downloading",
    "shell.update.downloading.body",
    "shell.update.ready",
    "shell.update.ready.body",
    "shell.update.install_failed",
    "shell.update.install_stopped",
    "shell.update.install_failed.body",
    "shell.update.install_untrusted",
    "shell.update.opening_page",
    "shell.update.updated",
    "shell.tray.update_now",
    "shell.toast.update_now",
    "shell.toast.update_now.tip",
    "shell.toast.download",
    "shell.toast.download.tip",
    "shell.toast.whats_new",
    "shell.toast.whats_new.tip",
    "shell.pin.opacity",
    "shell.error.log_hint",
    "shell.countdown.cancel",
    "shell.hud.stop_trim",
    "shell.hud.resume",
    "shell.hud.pause",
    "shell.hud.microphone",
    "shell.hud.webcam",
    "shell.hud.show_input",
    "shell.hud.stop",
    "shell.hud.problem",
    "shell.trim.discard_prompt",
    "shell.trim.discard_prompt.body",
    "shell.trim.save_prompt",
    "shell.trim.title",
    "shell.trim.loading",
    "shell.trim.no_preview",
    "shell.trim.reading",
    "shell.trim.hint.in",
    "shell.trim.hint.out",
    "shell.trim.hint.arrows",
    "shell.trim.hint.move",
    "shell.trim.hint.second",
    "shell.trim.hint.shift_arrows",
    "shell.trim.playhead",
    "shell.trim.start",
    "shell.trim.end",
    "shell.trim.cut",
    "shell.trim.cut.tip",
    "shell.trim.cut_start",
    "shell.trim.cut_end",
    "shell.trim.put_back",
    "shell.trim.key.delete",
    "shell.trim.hint.space",
    "shell.trim.hint.play",
    "shell.trim.gif_warning",
    "shell.trim.discard",
    "shell.trim.keep_editing",
    "shell.trim.save_untrimmed",
    "shell.scroll.cancel",
    "shell.scroll.stop_here",
    "shell.hud.off_in_settings",
    "shell.hud.on",
    "shell.hud.off",
    "shell.hud.stop_trim_key",
    "shell.hud.dropped",
    "shell.hud.dropped_one",
    "shell.hud.mic_lost",
    "shell.hud.system_lost",
    "shell.trim.save_prompt.body",
    "shell.trim.keep",
    "shell.scroll.stitching",
    "shell.internal.title",
    "shell.clipboard.busy_saved",
    "shell.clipboard.refused_saved",
    "shell.clipboard.refused",
    "shell.item.unreadable",
    "shell.save.history_failed.body",
    "shell.save.history_failed",
    "shell.save.history_failed.elsewhere",
    "shell.save.history_failed.clipboard",
    "shell.save.history_failed.lost",
    "shell.save.flattened",
    "shell.save.flattened.body",
    "shell.saved.default_folder",
    "shell.history_dir.changed",
    "shell.history_dir.changed.body",
    "shell.history_dir.back",
    "shell.history_dir.back.body",
    "shell.end_session.reason",
    "shell.crash.body",
    "shell.discard.quit",
    "shell.clipboard.failed",
    "shell.save_as.failed",
    "shell.save_as.failed.body",
    "shell.save_as.open_failed",
    "shell.save_as.open_failed.body",
    "shell.ocr.nothing",
    "shell.ocr.copy_failed",
    "shell.ocr.failed",
    "shell.ocr.failed.capture",
    "shell.ocr.failed.selection",
    "shell.item.image_copied",
    "shell.item.file_copied",
    "shell.item.files_copied",
    "shell.ocr.item_none",
    "shell.item.pin_failed",
    "shell.item.pin_failed.body",
    "shell.item.edit_failed",
    "shell.item.canvas_failed",
    "shell.canvas.name",
    "shell.item.edit_failed.body",
    "shell.item.in_use",
    "shell.item.delete_failed",
    "shell.item.forget_failed.body",
    "shell.item.open_failed.body",
    "shell.item.open_failed",
    "shell.item.not_found",
    "shell.item.not_found.body",
    "shell.history.read_failed.body",
    "shell.history.read_failed",
    "shell.url.failed.body",
    "shell.url.failed",
    "shell.internal.body",
    "shell.ocr.none",
    "shell.ocr.unavailable",
    "shell.ocr.none.body",
    "shell.item.recycle_failed",
    "shell.item.recycle_failed_many",
    "shell.hotkey.row.invalid",
    "shell.hotkey.row.duplicate",
    "shell.hotkey.row.in_use",
    "shell.hotkey.row.not_registered",
    "shell.hotkey.unavailable",
    "shell.hotkey.prtsc_failed",
    "shell.hotkey.snip_thread_failed",
    "shell.hotkey.snip_failed",
    "shell.hotkey.not_set",
    "shell.toggle.on",
    "shell.toggle.off",
    "shell.hotkey.phrase.invalid",
    "shell.hotkey.phrase.duplicate",
    "shell.hotkey.phrase.in_use",
    "shell.hotkey.phrase.not_registered",
    "shell.hotkey.invalid",
    "shell.hotkey.duplicate",
    "shell.hotkey.in_use",
    "shell.hotkey.not_registered",
    "shell.about.version",
    "shell.save_as.png",
    "shell.save_as.jpeg",
    "shell.save_as.webp",
    "shell.save_as.pdf",
    "shell.save_as.title",
    "shell.trim.save_gif",
    "shell.trim.save_mp4",
    "shell.tray.help",
    "shell.tour.skip",
    "shell.tour.back",
    "shell.tour.next",
    "shell.tour.done",
    "shell.tour.open_help",
    "shell.tour.window_title",
    "shell.tour.tray.dbl",
    "shell.tour.tray.right",
    "shell.tour.try.title",
    "shell.tour.try.wheel",
    "shell.tour.try.pick",
    "shell.tour.try.scroll",
    "shell.tour.try.sensitive",
    "shell.tour.try.history",
    "shell.tour.try_capture",
    "shell.tour.hotkeys.title",
    "shell.tour.hotkeys.body",
    "shell.tour.hotkeys.body_unset",
    "shell.tour.privacy.title",
    "shell.tour.privacy.captures",
    "shell.tour.privacy.updates",
    "shell.tour.privacy.updates.what",
    "shell.a11y.item",
];
