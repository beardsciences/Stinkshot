# Stinkshot benchmark: Stinkshot vs ShareX vs Greenshot vs Flameshot

Fourth run, Dec 12 2026 (02:53-03:27), on the main desktop while nobody was using it,
**displays on for every number in this file**. Stinkshot 0.1.8 (main at 866b944), ShareX
22.5.0, Greenshot 1.3.328 and Flameshot 15.0.0, interleaved in one batch. Raw samples,
summaries and the display state per step are in `results.json`.

The harness (Rust, `C:\dev\stinkshot-bench\harness-mem`) and the portable tools live outside the
repo in `C:\dev\stinkshot-bench`. To re-run: `harness-mem\prepare-dec.ps1` once, then
`harness-mem\run-dec.ps1` (it waits until the PC has been left alone for 4 minutes; the steps
take about 35 minutes), then `python -I harness-mem\make-results.py`. Earlier runs are kept in
`results-third-run` (Nov 7, f334f45, ShareX 22.3.0; summarized under "Earlier runs"),
`results-second-run` and `results-first-run`. The full third-run write-up is in this file's git
history.

## Away gate and display state

Every step started a batch only after 240 s without keyboard or mouse input, with the session
unlocked, the displays on, nothing full-screen, no sound playing and the monitor layout
unchanged (`harness-mem\src\away.rs`). Input during a trial voided it, and the step waited for
the next away period before redoing it. No synthetic input was sent. The run was armed at 01:45
and first found the PC unattended at 02:53. One start-up trial (Flameshot, 02:54) was voided by
input and redone at 02:59; no other trial was voided and no step had to pause.

While a step ran, the harness held the displays on (`SetThreadExecutionState` with
`ES_DISPLAY_REQUIRED`); the 15-minute display timeout would otherwise have turned them off. The
console display state (0 off, 1 on, 2 dimmed) was logged before every step and every 5 s
(`display-state.log`; `display_state_per_step` in `results.json`): 1 (on) in all 1217 samples
(01:45-03:27).

## Headline

**Overlay ready** (region command issued until the tool's overlay window is shown at its final
size), median / p90, 30 runs each:

| | Overlay ready (ms) | Slow runs |
|---|---|---|
| Stinkshot 0.1.8 | **102 / 108** | 0 of 30 |
| ShareX 22.5.0 | 229 / 250 | 0 of 30 |
| Greenshot 1.3.328 (window message, no process start: a lower bound, see caveats) | 332 / 359 | 0 of 30 |
| Flameshot 15.0.0 (its monitor picker, not an overlay, see caveats) | 335 / 354 | 0 of 30 |

All 30 of Stinkshot's runs (96-110 ms) were faster than any run of the other tools (fastest
205 ms, ShareX). Its median was 2.2x lower than ShareX's and 3.3x lower than Greenshot's and
Flameshot's picker. ShareX 22.5.0 took 229 ms against 626 ms for 22.3.0 on Nov 7 (not like
for like, see "Against the Nov 7 run"), in line with its changelog ("Region capture now opens
about twice as fast"), and is now second.

## Results

Median / p90 unless marked as a range. Lower is better everywhere.

| Metric | Stinkshot | ShareX | Greenshot | Flameshot |
|---|---|---|---|---|
| **Overlay ready (ms)**, 30 runs | **102 / 108** | 229 / 250 | 332 / 359 | 335 / 354 (picker) |
| Slow runs (more than 150 ms above the median) | 0 of 30 | 0 of 30 | 0 of 30 | 0 of 30 |
| Runs where the window changed after it became visible | 0 of 30 | 0 of 30 | 0 of 30 | 0 of 30 |
| Launch to ready (tray / main window up, ms), 15 runs, during a backup (caveats) | 28 / 34 | 1424 / 1494 | 266 / 316 | 94 / 109 |
| Cold launch to first overlay (ms), 10 runs | frozen screen 150 / 158, full overlay 482 / 502 | not measured | not measured | not measured |
| Idle working set after 60 s (MB), range of 3 | 8 (handed back, see definitions) | 194 | 67 | 38 |
| Idle private bytes after 60 s (MB), range of 3 | 125-155 (125-127 at 120 s) | 130-132 | 45 | 8 |
| Idle handles, range of 3 | 680-685 | 735 | 447 | 506-508 |
| Idle CPU over 60 s (% of one core), range of 3 | 0.05-0.08 | 0.03-0.08 | 0.00 | 0.00-0.03 |
| Working set before the overlay, warm (MB) | 138 / 193 | 297 / 330 | 111 / 111 | 38 (daemon only) |
| Peak working set, overlay + 1 s (MB) | 267 / 322 | 441 / 488 | 348 / 349 | 211 / 212 (incl. picker process) |
| Peak private bytes during the overlay (MB) | 394 / 462 | 649 / 692 | 277 / 278 | 112 / 112 |
| Tool CPU per overlay open + close (ms) | 172 / 250 | 312 / 594 | 422 / 750 | not captured |
| Full-screen capture to PNG on disk (ms), 20 runs | 103 / 120 (headless, one 4K monitor) | 493 / 514 | 575 / 592 | 665 / 758 |
| Captured area | 3840x2160, 8.3 MP | 6400x2160, 13.8 MP | 6400x2160, 13.8 MP | 6400x2160, 13.8 MP |
| PNG size, median (not comparable with Nov 7, see caveats) | 0.51 MB | 1.64 MB | 1.44 MB | 1.12 MB |
| SDR swatch on the HDR monitor, max channel error | 0 | 0 | 0 | 0 |

Stinkshot's `full` through the running instance (20 runs, 51 / 54 ms) captured the monitor
under the cursor, which was the 2560x1440 SDR monitor again (3.7 MP, 1.37 MB PNGs, no swatch
on it), so it is not in the table.

Cold launch to first overlay, Stinkshot only, median (range) from the launch timestamp:

| Case | Frozen screen shown | Full overlay ready |
|---|---|---|
| `stinkshot region` is the launching process (the common real case) | 150 (142-159) | 482 (467-544) |
| `stinkshot --tray`, then `region` from a second process about 33 ms later | 158 (150-171) | 478 (451-532) |
| Same, `region` sent 1 ms after the tray window exists (23-27 ms after launch) | 152 (148-158) | 476 (472-543) |

All samples sorted (ms):

- Overlay ready. Stinkshot: 96-110. ShareX: 205-276. Greenshot: 305-378. Flameshot (picker):
  305-367, then 425.
- Launch to ready. Stinkshot: 23-49. ShareX: 1143-1678. Greenshot: 226-324. Flameshot: 80-116.
- Full-screen to PNG. Stinkshot headless: 97-128. ShareX: 481-579. Greenshot: 558-610.
  Flameshot: 649-774.

### Against the Nov 7 run

| Metric | Nov 7 (third run) | Dec 12 (this run) |
|---|---|---|
| Builds | Stinkshot f334f45, ShareX 22.3.0 | Stinkshot 0.1.8 (866b944), ShareX 22.5.0 |
| Overlay ready, Stinkshot | 134 / 289 | 102 / 108 |
| Overlay ready, ShareX | 626 / 771 | 229 / 250 |
| Overlay ready, Greenshot | 329 / 348 | 332 / 359 |
| Overlay ready, Flameshot (picker) | 354 / 785 | 335 / 354 |
| Launch to ready, Stinkshot / ShareX | 34 / 861 | 28 / 1424 |
| Cold launch, region about 40 ms after launch, Stinkshot | full overlay 593 / 643, nothing shown before it | frozen screen 158, full overlay 478 / 512 |
| Idle private bytes, Stinkshot / ShareX | 134-135 / 112-114 | 125-155 / 130-132 |
| Idle working set, Stinkshot / ShareX | 120 / 163-164 | 8 / 194 |

Not like for like: the LG monitor went from 125% to 150% scale, Windows from 25H2 to 26H2, and
the PC was in use on Nov 7 (background 11-21%) but unattended for this run's overlay and
full-screen steps (6-10%), which is the likely reason no tool had a slow run this time.
Full-screen times are not compared: what was on screen differs (PNGs of 7.5-10.7 MB then,
1.1-1.6 MB now), and encoding time depends on content. Stinkshot's own changes since f334f45
that show here are the early frozen screen on a cold start and the idle working-set hand-back
(perf track, below).

## Environment

- AMD Ryzen 5 5600X (6 cores / 12 threads), 32 GB RAM, NVIDIA GeForce RTX 3060 Ti (driver
  32.0.16.2147).
- Windows 11 Home 26H2, build 26300.10075, Balanced power plan.
- Monitors: LG HDR 4K, 3840x2160 at 150%, primary, HDR on (10 bpc); OMEN 27i IPS, 2560x1440 at
  100%, SDR, to the right. Virtual screen 6400x2160 physical pixels.
- **Displays on** (state 1 in every sample, held on during the steps, see above).
- Background: the user's own Stinkshot (not touched) and the usual background programs, with
  nobody at the PC. Machine-wide CPU outside the benchmarked tools, measured for 500 ms before
  each trial, had a median of 7-10% per tool for the overlay (max 50%) and 6-8% for
  full-screen. The start-up step overlapped the scheduled 3:00 AM NAS backup: median 21-37%
  per tool (see caveats).
- Versions: Stinkshot 0.1.8 at commit 866b944 (0.1.8 plus History multi-select, text scaling
  and keyboard fixes, no capture changes; release, `CARGO_TARGET_DIR=stinkshot-target`,
  `STINKSHOT_PROFILE=bench`); ShareX 22.5.0 portable (self-contained .NET 11, Avalonia UI);
  Greenshot 1.3.328 portable (.NET Framework); Flameshot 15.0.0 win64 zip (Qt 6.9). SHA256 of
  each download checked against the GitHub release digest (and Flameshot's published
  `.sha256sum`).

## Method

The harness is a Rust console program using Win32 directly. Times come from
QueryPerformanceCounter. The start time is taken right before `CreateProcess` (or `PostMessage`
for Greenshot) and the end time is when a poller first sees the condition. Window polling runs a
tight loop over `EnumWindows` plus message-only windows (`FindWindowEx(HWND_MESSAGE)`), filtered
to processes whose image path is under the tool's folder in `C:\dev\stinkshot-bench`. The
harness is per-monitor DPI aware, so all rects are physical pixels. Trials are interleaved
across the four tools in a shuffled order with fixed seeds.

No synthetic mouse or keyboard input was sent. Overlays were closed with `WM_CLOSE`, and every
close succeeded. Tools were stopped with `TerminateProcess`, after checking that the image path
was under the bench folder. Leftover tray icons were then removed with `NIM_DELETE`.

Background load: before each trial the harness measures machine-wide busy CPU for 500 ms, minus
the benchmarked tools' own CPU. A trial whose background exceeded 35% is flagged and repeated
once at the end, and the summaries use the repeat in place of the flagged sample (overlay: 5 of
120 trials; start-up: 34 of 60, of which 5 repeats were flagged again and kept).

### Configuration (each tool's own portable config)

- Stinkshot: `%APPDATA%\Stinkshot-bench\config.toml`. Settings: `take_over_printscreen=false`,
  `replace_snipping_tool=false`, every hotkey empty, `copy_to_clipboard=false`,
  `show_toast=false`, `play_sound=false`, update check off, history folder under
  `C:\dev\stinkshot-bench\captures`. Everything else at defaults, including OCR indexing (the
  screen always freezes).
- ShareX: `Portable` flag file plus `ShareX\ApplicationConfig.json` / `HotkeysConfig.json`,
  copied from the 22.3.0 setup. Settings: start screen off, update checks off, no hotkeys,
  after-capture task `SaveImageToFile` only (no upload, no clipboard), toasts and sounds off,
  PNG forced with `ImageAutoUseJPEG=false`.
- Greenshot: `greenshot.ini` next to the exe. Settings: `IsFirstLaunch=False`,
  `UpdateCheckInterval=0`, `Destinations=FileNoDialog` into the captures folder, PNG, tray
  notification off, `ScreenCaptureMode=FullScreen` (all monitors). Hotkeys: region
  Ctrl+Alt+Shift+F10, fullscreen Ctrl+Alt+Shift+F11, all others None.
- Flameshot: no portable mode on Windows, so `run-dec.ps1` backs up the user's
  `%APPDATA%\flameshot\flameshot.ini`, swaps in `tools\flameshot\flameshot.bench.ini` for the
  run and restores it in a `finally` block. Settings: startup launch, update check,
  notifications and help off, both shortcuts empty, save path fixed to the captures folder.
- After the run `harness\verify-baseline.ps1` compared the HKCU Run and Keyboard keys and
  `%APPDATA%\flameshot` with the exports `prepare-dec.ps1` made in `..\baseline-dec`: all
  unchanged, no bench process left (`baseline-check.txt`).

### Definitions

**Overlay ready** (headline). The harness polls until a window of the tool is visible, not
cloaked, and covers at least 95% of some monitor ("first visible"). It then keeps polling at
the same rate for 600 ms and records every change of the shown overlay (which window, its rect,
or no overlay shown at all). The final rect is the one the overlay has at the end of those
600 ms. **Ready is the start of the last unbroken stretch in which the overlay is shown at that
final rect**, so a window counts only once it is at its final size, and a hide and re-show
restarts the clock. In this run every tool showed its overlay at its final size straight away,
so ready equals first visible for all four. For Flameshot the topmost "flameshot"
monitor-picker window also counts (it is the first UI its region command produces).

**Slow runs.** Runs more than 150 ms above the tool's own median.

**Launch to ready.** The process is killed between runs, so OS file caches stay warm. The event
per tool: Stinkshot, the `tray_icon_app` window (created right before
`Shell_NotifyIcon(NIM_ADD)`, before fonts, history and the GPU); ShareX, the main window gets
its title ("ShareX 22.5 Portable"); Greenshot, the main form gets its title (it owns the
hotkeys and tray icon); Flameshot, the daemon's `Qt693TrayIconMessageWindowClass`. These are
comparable ("the tray icon is up / the app can take commands"), not identical internal
milestones. For Stinkshot the tray is up before the app can paint, which is why it also has
cold-launch rows.

**Cold launch to first overlay** (Stinkshot only). Kill, wait 3 s, then one of: launch
`stinkshot region` directly; or launch `stinkshot --tray` and send `stinkshot region` from a
second process 30 ms after `CreateProcess` returned (33-35 ms after the launch timestamp, which
is taken before `CreateProcess`) or 1 ms after the tray window exists. "Frozen screen" is the
first window shown: a GDI copy of the screen that takes the first drag, click and Esc while the
full overlay loads. "Full overlay" is overlay ready as defined above. The other tools were not
measured this way.

**Idle.** All four tools running at once, footprint after 60 s idle, CPU averaged over the next
60 s, 3 repetitions; reported as the range over the 3. CPU time comes from `GetProcessTimes`, so
values under 0.1% of a core are at the limit of its resolution. Stinkshot releases its capture
shadow textures 30 s after the last capture, and after 60 s with nothing open it hands its
working set back to Windows (`trim_when_idle`): the pages stay committed (private bytes do not
change) and the next capture faults them back in, with no measurable cost on the next overlay
(docs/notes/app-shell.md, "Perf track", displays off: 276 vs 282 ms median). Windows does the same to any
program under memory pressure. The idle figures are for an app that has not captured yet; after
one overlay Stinkshot's private bytes sit about 30 MB higher (perf track).

**Memory/CPU around the overlay.** A sampler thread sums working set and private bytes over the
tool's processes every 5 ms, from trigger until 1 s after close; the table reports the peak. CPU
is the tool's process CPU time over the same window.

**Full-screen to PNG.** The command is issued, then the harness polls the output folder every
millisecond for a .png whose last 12 bytes are the IEND chunk, unchanged for 300 ms afterwards.
Triggers: Stinkshot `stinkshot full --out <file> --monitor 1` (headless, new process each time)
and `stinkshot full` to the running instance (saves to history, monitor under the cursor);
ShareX `ShareX.exe -PrintScreen`; Greenshot `WM_HOTKEY` for its fullscreen hotkey; Flameshot
`flameshot full -p <dir>`.

**Swatch check.** A harness window of six sRGB patches sits on the HDR monitor and is open
before the tools start; the first three PNGs per variant are checked at each patch center.

**Frozen.** A small harness window animates one color patch every 15 ms; while the overlay is
up the harness reads that pixel from the screen DC five times, 40 ms apart. ShareX (30 of 30)
and Greenshot (34 of 34, including 4 repeats) were frozen every time. Stinkshot cannot be
checked (below); Flameshot never reached its overlay.

## Caveats

- **Triggering differs between tools.** Stinkshot, ShareX and Flameshot were triggered through
  their command line, so every overlay and full-screen sample includes starting a short-lived
  process that forwards the command to the running instance (Stinkshot's headless full-screen
  starts the whole app). None of these is a real key press: no tool was measured from PrtSc or
  a hotkey, which is how most people trigger them. On Nov 7 every CLI-triggered tool had a few
  slow runs from process start-up on a busy PC; with the PC unattended there were none.
- **Greenshot's numbers are a lower bound against the others.** It has no capture command line
  (its CLI only accepts `/help`, `/exit`, `/reload`, `/language`), so the harness posts
  `WM_HOTKEY` straight to its main form. That skips process creation, which every other tool's
  sample pays.
- **Flameshot 15 never reached its region overlay.** On this mixed-DPI layout `flameshot gui`
  first shows a monitor picker ("Click or press 1 to select"), which needs input. Its "overlay
  ready" is command to picker shown at its final rect (1362x530 at 150%), not to an overlay;
  the time to a real overlay would be longer. Real users also go through the picker. Its
  overlay CPU could not be captured (the `gui` process is short-lived) and its memory peak may
  be understated.
- **Full-screen captures differ in scope.** Stinkshot captures one monitor; the others capture
  the whole 6400x2160 desktop. The headless figure in the table is the 4K monitor (8.3 MP, 60%
  of the others' 13.8 MP) and includes starting the process every run. The instance figure
  (51 / 54 ms) is for the 1440p monitor under the cursor (3.7 MP), so it is only noted under
  the table. Neither is normalized per pixel.
- **PNG sizes say little in this run.** The screen content compressed far better than on Nov 7,
  the captured areas differ, and the 4K monitor's content differs from the rest of the desktop.
  For a fair size comparison on identical pixels, see "PNG size on identical pixels" below.
- **The start-up step ran during a backup.** The scheduled NAS backup started at 03:00:01,
  during this step: background median 21-37% per tool, and 34 of 60 first tries were above
  35% and repeated. ShareX's 15 samples without a flag also have a median of 1424 ms, so its
  slower start than 22.3.0 on Nov 7 (861 ms) is not just the load. Stinkshot, Greenshot and
  Flameshot started at least as fast as on Nov 7.
- **Stinkshot's capture path depends on the display state.** With the displays on (this run) it
  freezes from its warm Desktop Duplication session; with them off it falls back to GDI.
  ShareX, Greenshot and Flameshot capture with GDI either way.
- **Stinkshot's overlay contents cannot be checked from outside.** Its overlay sets
  `WDA_EXCLUDEFROMCAPTURE`, so screen-DC reads see the desktop behind it. "Frozen" for Stinkshot
  is how its overlay always works. For the same reason the harness cannot see when the overlay
  first paints; "ready" means shown at its final rect for every tool. Stinkshot keeps the window
  cloaked until two frames have been presented (docs/notes/app-overlay.md), so for it shown
  means painted; the other tools were not checked for a blank first frame.
- **Stinkshot still reserves more memory than Greenshot and Flameshot.** Idle private bytes
  125-126 MB (155 in one rep at 60 s, back to 127 by 120 s) against ShareX 130-132, Greenshot
  45 and Flameshot 8; its overlay peak (394 MB private) is above Greenshot's and Flameshot's but
  below ShareX's. Its idle working set (8 MB) is the lowest of the four only because it hands
  the pages back.
- **Clipboard and toasts were off for every tool**, so the user's clipboard was left alone.
  Real capture-to-done times with clipboard copy on will be a little longer.
- **The swatch test covers SDR content on the HDR monitor.** Every checked variant returned exact
  sRGB values. Real HDR content was not tested.
- **Ghost tray icons.** Killing a process leaves its tray icon behind; the harness removes them
  with `NIM_DELETE` (uID 0-31 per window), best effort.

## Findings

1. **Overlay ready: Stinkshot 102 ms median**, every one of its 30 runs faster than any run of
   the other tools. ShareX 22.5.0 is now second at 229 ms (2.2x Stinkshot), ahead of Greenshot
   (332, with its trigger advantage) and Flameshot's picker (335).
2. **Launch to tray 28 ms**, against ShareX 1424, Greenshot 266 and Flameshot 94. A cold
   launch with a capture right away shows the frozen screen in about 150 ms and the full
   overlay in about 480 ms (Nov 7: nothing shown until the overlay at 593 ms).
3. **Full-screen to PNG: 103 ms for one 4K monitor headless** (51 ms through the running
   instance for the 1440p monitor), against 493-665 ms for the others' whole desktop.
4. **Idle: 8 MB working set / 126 MB private.** Private bytes are now level with ShareX
   (132) and still well above Greenshot (45) and Flameshot (8). Idle CPU was under 0.1% of a
   core for all four.

## Earlier runs

### Stinkshot across the runs

| Metric | First (Nov 7 17:05, 3d3c876) | Second (Nov 7 20:00, b5409a9) | Third (Nov 7 22:32, f334f45) | Fourth (Dec 12, 866b944) |
|---|---|---|---|---|
| Display state | most likely on (not logged) | **off** for the whole run | on | on (held on) |
| Overlay ready (ms) | 227 / 549 (old "settled") | 220 / 547 | 134 / 289 | 102 / 108 |
| Launch to ready (ms) | 843 / 1005 | 32 / 36 | 34 / 490 | 28 / 34 |
| Idle private bytes (MB) | 620 / 621 | 164-166 (displays off) | 134-135 | 125-155 |
| Full-screen to PNG (ms) | 1350 / 1431 (instance) | 168 / 175 (instance), 161 / 172 (headless) | 156 / 465 (headless) | 103 / 120 (headless) |

The third run (Nov 7, ShareX 22.3.0, LG at 125%, PC in use) had overlay ready at 134 / 289 ms
for Stinkshot, 626 / 771 ShareX, 329 / 348 Greenshot and 354 / 785 Flameshot's picker, and
full-screen to PNG at 156 / 465 (Stinkshot headless, one 4K monitor), 1037 / 1445, 785 / 827
and 1546 / 1706 ms.

### Perf track (Nov 8 2026)

Changes made after the third run, measured against its build (f334f45) on the same machine with
the displays off. Method and raw numbers: docs/notes/app-shell.md, "Perf track". Its cold-launch
and idle changes (the frozen screen, the working-set hand-back) were re-measured with the
displays on in the fourth run above.

**PNG size on identical pixels.** Each tool's sample capture from the third run decoded and
re-encoded by Stinkshot (`crates/core/examples/png_opt_bench`). "Saved" is what the capture
path writes at once; "after background pass" is the file once the low-priority re-compression
has replaced it (seconds later; miniz level 10, zopfli for images up to 1 MP). MB = 10^6 bytes.

| Pixels | Other tool's file | Stinkshot before | Saved now | After background pass |
|---|---|---|---|---|
| ShareX's 6400x2160 sample | ShareX 9.48 MB (0.686 MB/MP) | 9.68 MB (0.700) | 8.54 MB (0.617) | **7.43 MB (0.538)** |
| Flameshot's 6400x2160 sample (same pixels as ShareX's) | Flameshot 7.50 MB (0.542) | 9.68 MB (0.700) | 8.54 MB (0.617) | **7.43 MB (0.538)** |
| Greenshot's 6400x2160 sample (has transparent pixels) | Greenshot 10.65 MB (0.770) | 9.68 MB (0.700) | 9.68 MB (0.700) | **8.19 MB (0.592)** |
| Stinkshot's 3840x2160 sample | - | 8.58 MB (1.034) | 7.54 MB (0.909) | **6.73 MB (0.812)** |

On the same pixels the re-compressed file is 22-23 % smaller than ShareX's and Greenshot's
and 1 % smaller than Flameshot's; the file written at once is 10-12 % smaller than before
(opaque images no longer carry an alpha channel) and is written as fast (59-78 ms here). The
background pass took 6.3 s (4K) and 7.6-9.1 s (6400x2160) on one core with the PC in use
(the app runs it at background priority).

**Targets.** Idle private bytes under 60 MB: still not met (126 MB). The GPU driver alone
keeps 68 MB committed even after both of Stinkshot's devices are released, so only a design
that keeps the GPU out of the idle process could get there (frontier in the notes). Full region
overlay under 400 ms on a cold start: still not met (476-482 ms median with the displays on),
but the frozen screen that takes the first drag is up in about 150 ms. About 250 ms of the
480 is the graphics driver creating its device, which the app cannot shorten (re-measured Dec
19, docs/notes/app-shell.md, "Cold start floor"). A hotkey or PrintScreen
press during start-up is still not pre-frozen.
