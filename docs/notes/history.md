# history

## What was built

`stinkshot-history` is complete: every `todo!()` is replaced. Code lives in
`crates/history/src/lib.rs` (public types) and `store.rs` (items, search, stars, thumbnails),
with `store/index.rs` (opening and repairing the index), `store/rescan.rs` (syncing with the
folder), `store/retention.rs` (deleting old captures) and `store/tests.rs`.

- Schema v1 (`PRAGMA user_version`): `items` table, `path` UNIQUE NOCASE, created stored as
  unix milliseconds. FTS5 external-content table `items_fts` over
  `ocr_text, window_title, app, name` (file name) with insert/delete/update triggers.
  Tokenizer `unicode61 remove_diacritics 2`.
- WAL mode, `synchronous=NORMAL`, 5 s busy timeout. `Mutex<Connection>`; a static
  `Send + Sync` assertion test exists. A poisoned mutex is recovered, not propagated.
- Search: user text is split into alphanumeric words, each double-quoted (so FTS operators,
  column filters and punctuation are inert), AND-ed, last word gets a `*` prefix. Text with
  no word characters means no text filter.
- Filters: app (case-insensitive exact), kind, starred, since; newest first; limit 0 means
  unlimited; offset works without limit.
- `add` on an already-indexed path updates that row (and clears OCR text) and returns the
  existing id. Dimensions come from the image header (no full decode); width/height given
  in `NewItem` are trusted when both nonzero. Videos have 0x0 unless provided.
- `delete`: removes file (missing file is fine), core sidecar, thumbnail, row. `delete_many` and
  `set_starred_many` do a selection in one go.
- `apply_retention`: age first (strictly older than N days), then oldest non-starred until
  total bytes <= cap. The total counts starred items too; starred are never removed. Files the
  app did not make are neither removed nor counted.
- `rescan`: top level only, skips dotfiles and `.stinkshot`, extensions png/jpg/jpeg/webp/
  mp4/gif (case-insensitive). Path comparison is case-insensitive. See "Files other programs
  touch".
- Thumbnails: `.stinkshot/thumbs/<id>.png`, regenerated when the source is newer, or when a
  larger size than cached is requested; never upscaled; atomic write. Videos only return a
  path after `store_thumbnail`.
- Corrupt index: see "A damaged index". An index with a newer schema version is an error and is
  left untouched.

## Deviations

- Thumbnails decode/resize/encode with the `image` crate directly (added dependency with the
  `gif` feature, version from the workspace), not `stinkshot_core::Rgba::load/thumbnail`.
  Reason: core is still `todo!()` in this branch, and header-only dimension reads need
  `image` anyway. `store_thumbnail` also encodes through `image`.
- `delete`/rescan call `stinkshot_core::annotate::delete_editable` inside `catch_unwind`
  so that a not-yet-implemented core (or a sidecar failure) never blocks deletion. Once core
  is real the panic guard is harmless and can be removed.
- `Stats.recordings` counts videos and GIFs. `apps()` omits items with an empty app.

## Contract changes

- Only an added `image` dependency in `crates/history/Cargo.toml`.
- `History::refresh_bytes(id)` (Nov 8 2026, additive): re-read the stored file size only,
  after the app's background PNG re-compression swapped in a smaller file with the same
  pixels (OCR text and thumbnail stay).

## Contract requests

None. Note for core: `cargo clippy -p stinkshot-core -- -D warnings` currently fails with
`derivable_impls` in config.rs (run history clippy with `--no-deps`).

## Known limitations

- No MP4 header parsing, so video width/height stay 0 unless the caller passes them.
- Subfolders are not scanned (spec: top level).
- Size-cap accounting uses stored byte counts, which can lag if files are edited externally
  until the next rescan.

## Manual verification checklist

- Open a real captures folder with existing PNGs, run `rescan`, confirm items and sizes.
- Drop a file into the folder while the app runs, run `rescan`, confirm it appears.
- Re-edit an item, confirm `touch` clears OCR and the OCR worker re-indexes it.
- Delete an annotated item and confirm `.stinkshot\edit\` sidecar is gone (needs real core).
- Search "invo" finds OCR text containing "invoice" after the worker stores text.
- Retention with real-size files, starred items survive.

## Edit sidecars hold redacted pixels only

`annotate::save_editable` writes the base with every destructive shape (Blur, Pixelate,
Redact) already applied (`annotate::stored_form`). The flattened file and the sidecar
base therefore both lack whatever a redaction hid; only the vector shapes stay editable.
Covered by `annotate::tests::sidecar_base_has_redactions_baked_in`. Sidecars written by older
builds still hold the unredacted base until the item is edited and saved again or deleted.
Since Nov 19 2026 shapes under a redaction (pasted pictures, pointer, text) are flattened into
the stored base too (`annotate::stored_form`), so the sidecar JSON no longer holds them.

## Multi-selection (Dec 2026)

- `HistoryWindow::marked` holds two or more ids, or is empty; `selected` stays the keyboard
  cursor. `click_card` applies the rules: plain click selects one, Ctrl+Click toggles,
  Shift+Click takes the range from the cursor. Ctrl+A marks every loaded card; arrows, a
  plain click and Esc go back to one.
- With several marked the action bar shows the count and total size with Copy Files, Star
  All (Remove Stars when all are starred) and Delete; the Delete key asks once ("Delete N
  Captures?", with the starred count when any are). Ctrl+C or Copy Files sends
  `Command::CopyItemFiles` (grid order): `workers::copy_item_files` puts the files on the
  clipboard as one CF_HDROP list (`clipboard::set_files`), so they paste into Explorer, chats
  and mail. Enter does nothing, since there is no single target. A right-click selects just
  that card.
- Only loaded cards can be marked (the list pages in as it scrolls).

## Drag out (Dec 2026)

- Cards sense click and drag. `drag_started_by(Primary)` on a card calls
  `HistoryWindow::drag_card`: the whole marked set when the card is part of it (grid order),
  else that card alone, which becomes the selection as in Explorer. It pushes
  `Command::DragItems { hwnd, ids }`; the toast's thumbnail pushes the same for its item.
- `App::drag_items` (shell.rs) runs when the outbox is drained, after every surface has drawn:
  it looks the paths up, drops files that no longer exist, loads the first item's cached
  thumbnail (`History::cached_thumbnail`, never generates one on the UI thread) scaled to
  220 px as the drag picture, and calls `stinkshot_platform::drag::start_drag`.
- `start_drag` only queues the drag; it starts once the frame is done, outside winit's
  event handler. Whether a playing card keeps playing during the drag has not been seen
  on a real desktop. See docs/notes/platform.md, "Drag out".
- Only a copy is offered. History's own window is not a drop target
  (`with_drag_and_drop(false)`), so the pointer shows "no drop" over the grid it came from.
- Pins are not a drag source: dragging a pin moves it.
- Tests: `ui_tests::history_card_drag_takes_the_selection`; platform `drag::tests` (the
  CF_HDROP list a target reads, the drag picture on the data object, a missing file).
  The drag itself needs a real pointer and is not covered by any test.
- Tests: `ui_tests::history_multi_select_stars_and_deletes_together`,
  `history_ctrl_and_shift_click_select_several`. Renders: `history-selected`,
  `history-multi`.

## Playing GIFs and recordings (Dec 2026)

- `history_player.rs`. `LiveCard`: the card under the pointer, else the selected one while
  the window has focus, plays silent and looping once it has rested 300 ms there. One
  decoder at a time. Frames are sized to cover the card picture (`cover_px`) without
  upscaling, the poster shows until the first frame, and the play badge hides while it
  plays. Cards stay still with Windows animations off (`logo_anim::animations_on`).
- `Viewer`: Play (`Act::Open` on a GIF or MP4, Enter, double-click) and `Command::PlayItem`
  (a recording notification's Play button and body) open a player over History: Play/Pause,
  a seek bar, time, Mute when the file has sound, Open in Default App, Close. Keys: Space or
  K, Left/Right or J/L (5 s), Home/End, M, Esc. A click on the picture plays or pauses.
  Mute is kept while History is open. The keyboard moves to Play/Pause and goes back to the
  card on close. `dialog_open()` counts the player, so the grid's keys are off under it.
- Images still go to the default app (`Command::OpenItem`), and so does video where
  `stinkshot_record::VIDEO_PLAYBACK_SUPPORTED` is false.
- Engine: `stinkshot_record::Player`, see record.md.
- Video frames are opaque RGBA, which is already `Color32`: `upload` hands the frame's buffer
  to egui as the image (`bytemuck` `try_cast_vec`), so a frame is not copied pixel by pixel
  before the texture upload. GIF frames have alpha and still go through the premultiply pass.
- Tests: `ui_tests::history_plays_gifs_in_the_window`, `history_player::tests`. Renders:
  `history-live`, `history-player`.
- Limits: egui keeps the grid's widgets in the accessibility tree behind the player. Only one
  card plays at a time, not every visible GIF.

## Structure of `HistoryWindow::show` (Dec 15 2026)

`show` was one 1,500-line function. Its steps that only need `self` are now methods, called in
this order: `sync` (folder change, thumbnails, re-query triggers), `read_keys` (returns
`GridKeys`), the drawing closure (sidebar, top bar, grid, action bar: still about 1,050 lines,
it writes its results into locals because it borrows disjoint fields), applying those results,
`delete_prompt`, `show_player`. The sidebar is `draw_sidebar` (a free function: `Sidebar` in,
`SidebarOut` back), and its fixed rows and app rows share `paint_nav_row`. Behavior is
unchanged. Check with the `surface_shots` renders, comparing RGB: Pillow's `getbbox()` on an
RGBA difference looks at alpha only and calls any two opaque renders identical (that mistake
was made here once). Expect differences only in the timestamps, the animated logo and spinner,
and the player's position. Splitting the rest of the drawing closure (header, grid, action
bar) needs its two dozen result locals gathered into a struct first; not done.

Player details (Dec 15 2026): `fmt_time_in` shows tenths for clips under 10 s; `seek_step` is
5 s, or a tenth of a clip under 50 s; the scrubber paints the time under the pointer; button
tooltips carry the key (`tip_key`), while the accessible name stays the bare name.

## Scrolling (Dec 18 2026)

- egui moves a list 40 points per wheel notch and ignores the Windows wheel setting. With
  220-point card rows that took five or six notches per row. `ui_common::wheel_multiplier`
  reads the setting (`SPI_GETWHEELSCROLLLINES`, 3 by default) and gives 34 points per line,
  so 102 per notch, capped at 80% of the list's height; "one screen at a time" uses that cap.
  It goes on the History grid, the History app list and the Settings pages through
  `ScrollArea::wheel_scroll_multiplier`.
- Not `InputOptions::line_scroll_speed`: that is global and also changes Ctrl+wheel zoom in
  the overlay and editor. The small lists in the editor's panels keep egui's step.
- Tests always see three lines, so they do not depend on the machine.
- Page Up and Page Down move the selection by the whole rows that fit (`page_rows`), in the
  same column, like the arrows.
- Measured in a kittest probe before the change (150 cards): no jump or snap-back after a
  click, an arrow key, or the window regaining focus. Only the step size was off.

## Files other programs touch (Dec 21 2026)

- **Whose file it is.** Captures carry a mode; anything a rescan finds is `EXTERNAL_MODE`, and
  retention never deletes those. 0.1.0 to 0.1.3 indexed found files without marking them, so
  `extend` (once per index) marks every row without a mode that has no edit sidecar. The names of
  external files and of starred ones are also kept in `external.json` and `starred.json` beside
  the index, for a rebuild.
- **Renamed** in Explorer: a row whose file is gone is pointed at the one new file with the same
  kind, size and time, and the edit sidecar moves along (`annotate::move_editable`), so the star,
  app, title, text and edits stay. Two files that look the same cannot be told apart and count as
  new. A row whose file cannot be looked at (a drive waking up) stays.
- **Edited** elsewhere: another size or time clears the recognized text and the thumbnail. The
  same time with another size is the app's own recompression, which keeps the time.
- `set_ocr_text(item, text)` stores nothing when the file changed since `item` was read, so words
  that were redacted meanwhile do not come back into search. A file that could not be read is not
  stored as "no text".
- Removed text leaves the file: `secure_delete` for SQLite and FTS5, a checkpoint after deletes,
  re-edits and retention, and `tidy()` (one rebuild and `VACUUM` of an index from an older build,
  on a worker). A damaged copy moved aside is deleted once a rescan has filled the new index.
- `pending_ocr` and the totals are answered from indexes (`items_unread`, `items_totals`), so
  refreshing History no longer reads every row on the UI thread.
- Retention takes the save lock per deletion, not for the whole pass, and looks at the star again
  right before it deletes.

## A damaged index (Dec 21 2026)

`open` first tries to repair it (rebuild the search part, then `integrity_check`). When that does
not help, it moves the file to `index.sqlite.corrupt`, copies over the rows that can still be read
(`salvage`) and leaves the rest to `rescan`. Damage found by a later query is noted
(`note_damage`, the file `index.damaged`) and dealt with by the next `open`. A locked or
unreachable index is an error, not damage: it is tried three times and left alone.
