# Changelog

All notable changes to Stinkshot are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

`scripts/release.ps1` copies the section for the version it builds into the release notes, so
write entries for people who use Stinkshot, not for people who read the diff.

## [Unreleased]

### Fixed

- Replaying a recording or jumping back from near its end, in History and in the Trim window, no
  longer freezes the player now and then.

## [0.2.1] - 2026-12-29

### Fixed

- Stinkshot starts on PCs without the Visual C++ Redistributable. Before, Windows said
  VCRUNTIME140.dll was missing.
- What's New opens the release notes of that version, not the download section.

## [0.2.0] - 2026-12-22

### Added

- Drag a capture out of History, or off its notification, straight into a chat, a mail or an
  Explorer folder. With several captures selected, dragging one takes them all. The file is
  copied; the capture stays in History.
- Edit any picture file: Open Picture in History (Ctrl+O) or the tray menu, drop files on
  History, or turn on Explorer Right-Click Menu in Settings > General. The file itself is never
  changed.
- The editor's new Picture button rotates, flips and resizes, and cuts a strip out of the middle
  and closes the gap. Your annotations move along and stay editable.
- Eraser (D): removes what is in a box and fills it from the pixels around it.
- Emoji Stamp (J): put a check mark, a warning sign or any emoji on a capture.
- Freehand capture: draw around what you want. Everything outside the line is left out.
- Cut parts out of a recording in the Trim window (X, or the scissors), as many as you like.
  Playing skips them, and the X on a part puts it back.
- Print from the editor (Ctrl+Shift+P) or History, over several pages when a capture is long,
  and save as PDF.
- Click Through in a pin's menu lets the mouse reach what is under it. Make Pins Clickable in the
  tray menu turns that off again.
- Pin Clipboard keeps a copied picture or text on top of other windows, from the tray menu or a
  hotkey you choose.
- Scrolling capture handles many more pages. Fixed sidebars, chat buttons and cookie boxes show
  up once, and a playing video, a highlighted row, a menu bar that sticks later or a slow page no
  longer end it after one screen.
- Unsaved edits survive when Stinkshot has to close (Windows shuts down, the graphics driver
  fails): they are saved as a new capture. A recording cut off by a crash is saved at the next
  start if it still plays.
- The recording bar says so when the microphone is disconnected or there is no playback device.
- The installer is also in Spanish.
- Ctrl+Page Up and Ctrl+Page Down move an annotation forward and back, for keyboards without
  bracket keys.

### Changed

- The Trim window plays your recording smoothly and with its sound (M mutes it).
- Stepping forward through a video, in the Trim window and in History, is about five times
  quicker, and the filmstrip appears in a third of the time.
- Update Now waits until your capture, recording or edits are done.
- Renaming a capture in Explorer keeps its star, text and edits in History.
- Long captures show the top of the page on their card and notification, not a thin strip.
- Recording with a webcam and making GIFs take less than half the work per frame.
- Record and Scroll Capture This Area ask before they leave out annotations, and closing the
  editor asks about a capture that was never saved.
- Settings > General says when Windows blocks Start with Windows, with a button to the list.
- When one setting in the settings file is damaged, only that one is reset. If another program
  holds the file, Stinkshot waits for it instead of starting over.

### Fixed

- Recording two large monitors at once works. The video is made smaller when it is more than the
  graphics card can encode.
- Stinkshot could keep waking the processor while idle after the mouse passed over its tray icon.
- Select Text, Codes and Text and Find Sensitive Info no longer read words you blurred, pixelated
  or covered, and search no longer finds words you redacted after saving.
- History cleanup never deletes files of your own that you put in the captures folder. Versions
  0.1.0 to 0.1.3 did not mark them as yours.
- Recording: no more short gaps in the sound, the sound follows when you switch speakers, small
  videos keep their colors, and trimming no longer costs quality.
- History player: jumping around a clip no longer freezes it or lands one frame too far, and sound
  and picture stay together.
- The first capture after an administrator prompt is quick again, and windows that are busy or
  that Windows scales are captured whole.
- Editor: Magnifier Inset no longer stretches its picture, pasted pictures show up in magnifiers
  and spotlights, the outermost pixels of the screen can be selected, holding Esc no longer
  drops your annotations, and Edit in Window keeps undo.
- With a Windows Text size above 100%, text no longer gets cut off in the editor, Settings,
  History, the tour and the Trim window.
- Text recognition covers very long captures.
- Deleting or starring many captures at once is one step, and a damaged History index is repaired
  without losing stars and titles.
- Keyboard and screen readers: Settings and History scroll to what has focus, Shift with the arrow
  keys selects several captures, the menu key opens a card's menu, and counts, notices and search
  results are read out.
- Search finds words with accents when you type them without, in Settings too.
- The light theme's selected cards and buttons are easier to see.
- Beautify, Codes and Text and Find Sensitive Info open beside your capture, not on top of it,
  when there is room.

## [0.1.9] - 2026-12-19

### Added

- History selects several captures at once: Ctrl+Click, Shift+Click or Ctrl+A, then copy
  their files (Ctrl+C), star or delete them together. Esc goes back to one.
- GIFs and recordings play inside History. A card previews silently while you point at it or
  have it selected, and Play opens a player with sound, a seek bar and keys (Space, the arrows,
  M, Esc).

### Changed

- Record This Area and Scroll Capture This Area are their own buttons on the capture toolbar,
  no longer inside a More menu. With a region selected, the Record and Scrolling Capture
  hotkeys do the same, and the shortcut sheet (F1) lists them.
- The capture toolbar's buttons are grouped with dividers: edit, output, record, finish.
- The mouse wheel scrolls History and Settings about two and a half times as far per notch,
  and follows the Windows "lines to scroll" setting. Page Up and Page Down move the History
  selection a screenful.
- The Windows Text size setting now scales all text in Settings, History, Help, the tour, the
  Trim window and the editor's side panels. The capture toolbar, notifications, the recording
  bar and pinned images keep their size.
- Releases are signed with a new key from this version on (`SECURITY.md` has it). Update Now
  works from 0.1.7 and 0.1.8. A copy on 0.1.6 or older has to download this version from
  stinkshot.com once.

### Fixed

- Tab walks History's action bar from left to right, starting at the main button.
- Screen readers name a slider's value box after its setting instead of its unit.
- After a dropdown pick with Enter or Space, keyboard focus goes back to the dropdown.

## [0.1.8] - 2026-12-09

### Changed

- Record MP4 and Record GIF are now one Record command (Ctrl+Alt+R, the tray, the capture mode
  strip and `stinkshot record`). Pick MP4 or GIF in the Trim window when you save. The format
  you saved last is the default next time, for Enter and for Save Untrimmed.
- Every recording is captured at full video quality, so a GIF is made from the same source as
  an MP4. GIF Frame Rate and GIF Maximum Width still apply when you save a GIF.
- The recording bar no longer names a format.
- Your Record MP4 hotkey becomes the Record hotkey. A custom Record GIF hotkey keeps working as
  a second Record key, shown in Settings > Hotkeys; setting or clearing Record there removes it.
  The old Ctrl+Alt+G default is freed. `stinkshot gif` still starts a recording.
- Settings > Recording: Microphone Device and Webcam Device grey out while their toggle is off.
  The GIF group is now GIF Export.
- The Tour button moved from About to Help.
- Settings cleanup: shorter descriptions, and rows that only repeated their title lost theirs.
  Help no longer lists features. The Region After Delay setting moved to the top of Capture.
  Manage Palette is part of Palette Colors. The Refresh Devices row became a refresh button
  beside the microphone and webcam pickers.
- Updates moved to Settings > About: Check for Updates, the last check with Check Now, and a
  newer release with What's New and Update Now. Privacy keeps the Check for Updates switch.
- About shows the version and license under the logo. Report a Problem now holds Save
  Diagnostics and Open Issues; the Log row is gone (Help > File Locations shows the log).
- Privacy drops the info card, the History link and the settings file line (Help > File
  Locations has it).
- History's footer reads like "30 days · 5 GB · 1.2 GB used". Without a text recognition
  language, History offers Add a Language.
- The tray header shows only the version, plus "Update Checks On" while checks are on.
- The welcome notification waits until the tour was seen, and the tour's privacy step lists
  only the captures folder and the update check.
- Some notifications are shorter (copied, updated, update downloading).

### Fixed

- Palette and accent swatches in Settings show in their saved order instead of reversed.
- Index Text for Search can no longer be switched while no text recognition language is
  installed (it did nothing).
- Include Mouse Cursor says that the editor uses Movable Cursor instead when that is on.
- The unused Freeze Screen setting is gone from the settings file (the screen always freezes).
  Old settings files still load.
- The recording countdown no longer shows a white square around the logo for a moment
  before it starts, seen on some PCs with AMD integrated graphics. Pins, the recording frame
  and bar, the scrolling capture bar and notifications also appear only once they are drawn.
- On PCs whose graphics give windows no transparency, the countdown is a solid disc instead
  of a box covering the screen. Save Diagnostics now says whether windows are transparent.
- Keyboard: in History, the focus ring and the selection move together with the arrow keys,
  Home and End, and focus comes back after the delete prompt closes. In Settings, Esc clears
  the search before it closes the window, a dropdown closes after a pick with Enter or Space,
  and Up and Down work in every slider's value box. In the Trim window, Tab reaches Play and
  the arrow keys walk the buttons. In the tour, arrow keys no longer also move focus.
- Tab in the editor no longer puts keyboard focus on a toolbar button, so the next key still
  goes to the tool keys.
- Text typed in a Settings field is kept when you leave the page before pressing Enter.
- Esc closes a pin only when no menu is open on it.
- The text caret in an annotation stays solid right after it moves.
- Screen readers: the star and delete buttons on a History card and the Beautify sliders
  have names.
- Disabled sliders no longer show an accent fill, and disabled controls are easier to read.
- Notification buttons with long labels (Spanish) are no longer cut off.
- The format you saved last is remembered only when the save worked.
- Spanish: several labels and descriptions corrected.

## [0.1.7] - 2026-12-01

### Added

- Help for bug reports: Settings > About > Detailed Logging adds more detail to the log for
  24 hours, and Save Diagnostics puts one text file on your Desktop with the version, Windows,
  graphics cards, monitors, settings and log. It has no images or window titles, and nothing is
  sent anywhere: you read it and attach it yourself. Also `stinkshot diagnostics`.
- Capture modes before you select: Region, Window, Full Screen, Scrolling, Record, GIF and
  Copy Text sit in a strip on the frozen screen, so you can switch without starting over.
- The editor remembers your last drawing tool.
- The action bar's More menu can start a scrolling capture or a recording of the selected
  area.
- History search results show the matching text with your search words highlighted, and
  History can have its own hotkey.
- Trim window: I and O set the start and end at the playhead, and Tab moves between them.
- The tour ends with a Try a Capture button.

### Changed

- Microsoft Store version: Take Over PrintScreen works without changing the Windows
  "Print screen key opens screen capture" setting, and settings live in the app's own Store
  folder.
- The key hints at the bottom of the screen fade while you work near them (Settings > Capture
  > Show Key Hints).
- Beautify: changing a control turns on Apply on Export. The window capture frame settings are
  one Beautify Window Captures switch now; your old choice carries over.
- Spanish: dates, times and numbers follow the language and your Windows clock format.
- The recording countdown and other waits show the spinning logo.
- The region overlay opens and captures finish faster.
- Editor controls have names for screen readers.

- Recording starts the moment the countdown ends: the microphone, webcam and screen capture
  open while it counts down. Esc during the countdown still cancels without leaving a file.
- Recording uses much less CPU per frame, most of all at 4K and 120 FPS.
- GIF recordings capture at twice the GIF frame rate (at least 30 FPS) instead of the MP4 rate,
  which is lighter. Saving one as MP4 from the trim window keeps that rate.
- Trimming a recording is faster.

### Fixed

- On some PCs with several monitors, the monitor under the mouse turned black during region
  selection. Stinkshot now notices a black picture from the graphics driver and takes that
  monitor a slower, reliable way instead.
- Recording a very small area failed with an encoder error. Areas under 34 pixels now say the
  selection is too small.

### Security

- Show Key Presses no longer shows typed text: only shortcuts (with Ctrl, Alt or Win) and keys
  such as Enter, Esc, Tab and the F-keys, and nothing while a password field has focus. It is
  now off by default for new settings.
- A second launch forwards its command only to a running copy of the same exe.
- History opens only images, videos and GIFs in its folder, whatever its index says.
- Stinkshot opts out of Windows Error Reporting dumps, which could contain screen pixels.
- The update check refuses release info past its signed expiry date and can trust a second
  release key, so the signing key can be rotated.

## [0.1.6] - 2026-11-23

### Added

- Region After Delay: waits a few seconds (5 by default) before freezing the screen, so open
  menus and tooltips can be captured. It is in the tray menu, can have a hotkey, and runs from
  the command line as `stinkshot region --delay N`.
- Scrolling capture starts from the top of the page, so a capture started halfway down still
  gets the whole page. Turn off Start From the Top in Settings > Capture to start where you are.
- Settings > Privacy > Add Copies to Clipboard History. Off by default: what Stinkshot copies no
  longer shows up in Win+V.
- Spanish (Latin American). Stinkshot follows the Windows language, or pick one in Settings >
  General.
- A Microsoft Store version. It installs without a SmartScreen warning and updates through the
  Store.

### Changed

- Shorter, plainer wording across Settings, messages and command-line help. "Toast" is now
  "notification", and "OCR language" is now "text recognition language".
- The tray menu is shorter: Repeat Last Region, Region After Delay, Capture Selected Text and
  Paragraph, and Pick Color are under More.
- Recording Quality is Standard, High or Maximum instead of a bitrate in kbps.
- Keep Captures For and Storage Limit are menus with common choices instead of typed fields.
- When no text recognition language is installed, Settings > History has an Add a Language
  button that opens the right Windows page.
- Help lists only the hotkeys you have set. The Hotkeys page has a small clear button per row.
- The first-start tour shows the tray clicks and what stays on your PC.
- Snapping shows plain names for what is under the cursor ("Panel", "Text Box").

### Security

- The app file no longer contains folder paths from the PC it was built on.
- Updated the URL parsing library for a crash fix (RUSTSEC-2026-0592).

## [0.1.5] - 2026-11-19

### Fixed

- A white box no longer covers the area being recorded on PCs whose graphics driver gives the
  recording frame no transparency.
- Settings > History: a shorter Keep Captures For or a smaller Storage Limit now shows how many
  captures it would permanently delete and waits for Apply. Before, the change (even one press
  of the Up arrow) deleted them at once.
- After a damaged history index is rebuilt, files Stinkshot did not create are no longer
  treated as captures, so cleanup cannot delete your own pictures in a shared folder.
- The Storage Limit no longer counts files Stinkshot did not create.
- Moving or renaming the history folder keeps each capture's app, title and searchable text.
- Shutting down, restarting or signing out of Windows now finishes a recording in progress and
  gives the PrintScreen key back to Windows.
- A recording is no longer lost when the disk fills up (it stops and saves with about 300 MB
  left), and no longer breaks when the PC sleeps; the PC stays awake while recording.
- A recording you discarded, or already saved, no longer comes back at the next start.
- Recording recovers from a monitor change or a graphics driver reset on more setups, and a
  very small region with the webcam on no longer stops the video.
- GIF export no longer fails on busy, photo-like frames.
- If the history folder cannot be written, the capture is saved to the default folder or put
  on the clipboard instead of being lost, and the toast says which.
- A history folder on a drive that is not connected at start-up keeps its setting; Stinkshot
  switches back when the drive returns.
- Two captures taken in the same second no longer overwrite each other.
- One bad value in the settings file no longer resets every setting.
- If Stinkshot hits an internal error it restarts itself, or tells you where the log is,
  instead of vanishing from the tray.
- Editor: typing in the Beautify number fields no longer triggers shortcuts (Enter copied and
  closed, Backspace deleted shapes).
- Editor: dragging a handle past the opposite edge flips the shape instead of collapsing it.
- Editor: Find Sensitive Info, Select Text, Codes and the eyedropper now see pasted pictures
  and canvases.
- Editor: a picture added to a canvas while a text box was open no longer disappears; pasted
  items survive when several regions are selected; small pasted pictures keep their size.
- Editor: Ctrl+S, Ctrl+P, Ctrl+T and Ctrl+R work while typing text; holding an arrow key is
  one undo step.
- History: Enter in the delete question no longer deletes when Cancel is focused; recordings
  show their thumbnail; the list jumps back to the top when you search or filter.
- Settings > Editor: changing the starting color or stroke width now applies to tools you have
  already used. Right-click removes a palette color.
- Window capture no longer rounds the corners of full-screen or Windows 10 windows when it has
  to use the fallback method.
- The capture overlay no longer waits on a frozen app before appearing.

### Changed

- Privacy: anything under a Blur, Pixelate or Redact box, including pasted pictures and text,
  is now also removed from the editable copy kept for re-editing, not only from the saved
  image.
- Privacy: copied captures and text are marked so Windows does not sync them to other devices
  through Cloud Clipboard.
- Privacy: text of deleted captures is wiped from the search index, and log files no longer
  record window titles or capture file names.
- Quit and Update Now ask before closing an Editor Window with unsaved edits.
- The tray menu says Stop Recording while a recording is running.
- About has Report a Problem; Open Log is now Show Log.
- Clearer, more consistent wording across Settings, History and the editor.
- Windows 10 version 2004 or later is now the stated minimum.

### Security

- The portable build no longer loads system libraries from its own folder.
- Update Now checks the downloaded installer again immediately before running it.

## [0.1.4] - 2026-11-13

### Added

- Ctrl+V in the editor pastes a picture copied from any app as an image you can move and
  resize.
- Add to Canvas in History puts screenshots on a blank canvas to arrange side by side; each
  one added goes onto the open canvas.
- Cover What's Under It on text: the box takes the color of the page under it and the text
  the color of the words it covers, so you can type over text in one step.
- Delete on the capture toast moves a capture you don't want to the Recycle Bin.
- After Selecting a Region can be Open Editor Window Right Away: the screen unfreezes as soon
  as the region is chosen.
- Hide Stinkshot From Captures in Settings > General: turn it off to show the overlay, toasts
  and recording bar in screenshots and screen shares.

### Changed

- The region overlay no longer outlines the previous region.

### Fixed

- A region made by clicking a window or element can be dragged anywhere, not only inside
  that window.
- Dragging inside a region moves it again when the captured pointer is in it (with Cursor as
  Object on, it started a selection box instead).
- Text keeps its size and look while it is dragged.

## [0.1.3] - 2026-11-10

### Added

- Update Now: when an update is out, the toast, the tray menu and Settings > Privacy can
  download it, check it against the signed release info and install it, then restart on the new
  version. `stinkshot update` does the same from the command line. Copies that were not
  installed by the setup still get the download page.
- An "Updated to" message with What's New on the first start after an update.

### Changed

- The installer says Update, not Install, when Stinkshot is already installed, and skips the
  folder and options pages.
- The shortcut sheet (F1 or ?) in the editor lists only what works there, with the crop and
  view keys in their own groups. It is solid instead of see-through, centers on the editor
  window, and scrolls with the wheel when the window is too short for it.
- Toasts show the Stinkshot logo in the header.
- Settings > Privacy says when the last update check failed, and links to History instead of
  repeating its settings.
- Settings pages scroll to the bottom edge of the window, and several descriptions are shorter.

### Fixed

- Ctrl+V pastes into text fields (Settings search, file name pattern, text boxes), and Ctrl+C
  and Ctrl+X copy and cut from them.

## [0.1.2] - 2026-11-09

### Added

- Box mode for the Highlighter. Pick Freehand or Box in the tool bar, or hold Shift while
  dragging to use the other one. A selected freehand stroke has a To Box button.
- The mouse pointer is kept as an object in the editor. It starts selected, so Del removes it.
  Turn it off with Settings > Capture > Cursor as Object.
- Settings > Hotkeys shows hotkeys another program holds, with a Check Again button.
- Editor Window: editing from History, a toast or a pin opens a normal window instead of
  freezing the screen, and several can be open at once. Edit in Window on the action bar moves
  a fresh capture into one; Settings > Capture > After Selecting a Region can make that the
  Enter action.
- Save and Save as Copy when re-editing a History item (Ctrl+S saves back to the item).
- Pins show in Alt+Tab, Task View and the taskbar, and have a toolbar above the image. Both can
  be turned off in Settings > General > Pins.
- Text tool: drag to draw a fixed-width box; text wraps inside it. Click still makes self-sizing
  text.
- Select Text tool (W): select words in a capture and copy them.
- A region snapped to a window or element stays inside it when moved or resized. Hold Alt to
  resize freely.
- Settings search (Ctrl+F).
- The recording toolbar's Microphone button can switch the microphone on mid-recording when
  the recording has sound, even if it was off in Settings.
- Play and pause in the trim window (Space) to preview the clip before saving a GIF or MP4.
- Capture Selected Text and Capture Selected Paragraph: capture the text highlighted in the
  active app. No hotkey by default; set one in Settings > Hotkeys.

### Fixed

- A hotkey that another program held now starts working once that program closes, without
  restarting Stinkshot.
- GIFs (and trimmed MP4s) of a region whose width isn't a multiple of 16 came out as diagonal
  streaks.
- The star and trash buttons on History thumbnails flashed on hover and could miss clicks.

## [0.1.1] - 2026-11-09

First release with downloads. The full feature list is under 0.1.0.

### Added

- History cards show a Delete button next to the star on hover. Starred captures don't get one; delete them from the menu.

### Fixed

- Menus and dropdowns have even spacing and room around each item.
- The Beautify preview shows captures that have no annotations yet.
- The History star and Delete buttons stay readable on light thumbnails.

## [0.1.0] - 2026-11-08

Tagged in the repository; no downloads were published.

### Added

- Region capture on a frozen snapshot of all monitors, one selection across mixed-DPI displays,
  with a magnifier loupe, color picker, window and UI-element snapping, and size presets.
- Inline annotation: arrow, line, rectangle, ellipse, pen, highlighter, text, step counters,
  callout, magnifier inset, spotlight. Annotations stay editable from History.
- Real redaction (blur, pixelate, solid box) and Find Sensitive Info.
- Window capture with Windows 11 rounded corners, optional shadow and padded background.
- Multi-region capture: Shift+drag or Add Regions to combine several regions in one picture.
- Scrolling capture with sticky header and footer handling, lazy-loading pages and full web
  pages without the browser frame.
- QR and barcode reading, Copy as Table from OCR text, a Pick Color tool, a Measure ruler and
  Beautify frames (background, padding, corners, shadow).
- CJK and emoji text in annotations and the UI.
- OCR through Windows.Media.Ocr, offline.
- Pin to screen.
- Screen recording to MP4 (hardware H.264, AAC, 30/60/120 FPS) or GIF, with system audio, microphone,
  pause/resume, click and key visualizer, webcam bubble, countdown and trim.
- History folder with full-text search over OCR text, filters and retention limits.
- Optional Snipping Tool replacement (Win+Shift+S, Win+Shift+R, PrtSc).
- CLI for scripts: `stinkshot region|window|full|scroll|ocr|repeat|record|gif|pick-color|history|settings`,
  and `stinkshot quit` for installers and scripts.
- Per-user installer (no admin) and a portable zip.
- Opt-in update check that only trusts release info signed with the project's minisign key.
- Accessibility: Narrator and other screen readers can read and use every window, the capture
  overlay can be driven by keyboard alone (arrows start, move and resize a selection),
  Windows contrast themes are followed, and most text follows the Windows text size.
- A short first-run tour (Settings > About > Show Tour reopens it) and an offline Help page
  listing every hotkey and editor shortcut.
- All UI text is ready for translation. English is the only language so far.

### Security

- No upload targets, accounts or telemetry. The update check is the only network request and
  is off by default.

[Unreleased]: https://code.mccullough.dev/christian/stinkshot/compare/v0.2.1...main
[0.2.1]: https://code.mccullough.dev/christian/stinkshot/compare/v0.2.0...v0.2.1
[0.2.0]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.9...v0.2.0
[0.1.9]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.8...v0.1.9
[0.1.8]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.7...v0.1.8
[0.1.7]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.6...v0.1.7
[0.1.6]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.5...v0.1.6
[0.1.5]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.4...v0.1.5
[0.1.4]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.3...v0.1.4
[0.1.3]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.2...v0.1.3
[0.1.2]: https://code.mccullough.dev/christian/stinkshot/compare/v0.1.1...v0.1.2
[0.1.1]: https://code.mccullough.dev/christian/stinkshot/releases/tag/v0.1.1
[0.1.0]: https://code.mccullough.dev/christian/stinkshot/releases/tag/v0.1.0
