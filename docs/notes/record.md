# record (crates/record)

## What was built

All public items of the stub contract are implemented: `Recorder` (start, pause, resume,
status, mutes, webcam visibility, overlay toggles, stop, cancel), `probe`, `thumbnails`,
`frame_at`, `trim`, `to_gif`, `list_microphones`, `list_webcams`.

Modules (all private except the re-exports in `lib.rs`):

| Module | Role |
|---|---|
| `timeline` | `Timeline` (pause/resume offsets), `FrameScheduler` (CFR: duplicate when late, skip after a 2 s stall), `pts_hns` |
| `capture` | WGC per monitor (free-threaded pools, polled), DXGI Desktop Duplication fallback, region crop into one staging texture |
| `convert` | BGRA -> NV12 (BT.709 limited, multi-threaded bands), box/bilinear scaler |
| `overlay` | tiny-skia click ripples, key chip (ab_glyph), webcam circle with white 2 px ring |
| `compose` | the NV12 frame: screen picture + pointer and overlays, converting only the parts that changed |
| `encoder` | `IMFSinkWriter` MP4: H.264 (hardware MFT first, software fallback) + AAC 192 kbps |
| `audio`, `dsp` | WASAPI loopback + mic capture threads, sinc resampler to 48 kHz stereo, mixer, PCM16 |
| `webcam` | `MFEnumDeviceSources`, `IMFSourceReader` thread keeping the latest frame |
| `mfread`, `media` | source-reader decoding; probe / thumbnails / frame_at / trim |
| `frames`, `yuv` | video frames for everything shown or exported: read as NV12, converted only when used |
| `gifenc` | MP4 -> GIF: per-frame imagequant palette + dithering, frame-diff transparency |

## Design decisions

- **Video path**: capture -> GPU `CopySubresourceRegion` into one GPU canvas texture (only the
  region; several monitors are composited by copying each intersection; GDI grabs and HDR
  conversions go through a per-monitor upload texture) -> canvas copied into one of two
  read-back textures a few ms before the frame is due -> map at the deadline -> CPU BGRA->NV12
  straight into a reused encoder buffer -> sink writer takes NV12. The pointer
  (Desktop Duplication) and the click/key/webcam overlays are drawn on a tiny-skia pixmap over
  their own small areas, and only those are converted (`compose.rs`). While the screen is static a frame is a
  new sample around the previous frame's buffer (no map, no convert, no copy). See
  "Recording performance (Nov 26 2026)".
- **tiny-skia channel order**: the overlay pixmap holds BGRA bytes; every colour is passed with
  R and B swapped so the bytes land in BGRA order. Frames are opaque so premultiplied == straight.
- **Clock**: video frame `n` is stamped `n/fps`; frames are written at their deadline, duplicating
  the last picture when WGC delivers nothing. Audio is produced by a mixer thread pulling from
  per-source queues at the same recording clock (silence fills gaps, so a quiet loopback device
  that delivers no packets stays in sync). A source that runs ahead by > 100 ms is trimmed.
  `SourceQueue` keeps 15 ms at its emptiest moment (Dec 21 2026): blocks up to 10 % short are
  stretched, and a clock difference is evened out at 0.5 % at most. Before that the queue
  could run dry at every hand-over and put in small gaps (about 35 a minute, simulated).
  The 15 ms also balance the picture, which arrives later than the sound (composed, then
  copied). Measured with `av_harness` at 97-100 % CPU: 7.5 ms kept, sound 15 to 20 ms early;
  25 ms kept, within -2..+10 ms. On the quiet PC of Nov 7 it was 6.5 ms early with nothing
  kept, so 25 would make it 18 ms late there. Not measured again on a quiet PC yet.
- **Audio device changes** (Dec 21 2026): a WASAPI stream stays on its device, and goes on
  silently when Windows switches to another. The capture threads and the player look once a
  second whether the default device changed and then open the new one; a microphone chosen by
  name is switched back to when it returns. `Status::mic_lost` / `system_audio_lost` say that
  a source has no device now (the recording bar shows it). The audio threads run as MMCSS
  "Audio" (`AudioPriority`).
- **Pause**: the timeline freezes; both threads stop writing; audio queues are cleared so resume
  starts clean. Held keys are released in the overlay on pause.
- **Mute** writes silence for that source (queue is still drained to keep sync).
- **Temp file**: `<stem>.recording.tmp.mp4` next to the output, renamed on stop; deleted on cancel,
  on drop without stop/cancel, and when no frame was captured.
- **Colours** are BT.709, limited range, at every size, and since Dec 21 2026 the H.264 stream
  says so (matrix, range, primaries and transfer on the output type). Without that players guess
  BT.601 for small video. An encoder that refuses the attributes is opened again without them.
- **Encoder name** comes from the real MFT behind the writer (`MFT_FRIENDLY_NAME_Attribute`), with
  "(hardware)" when it is async / has a hardware URL. On the dev box: "NVIDIA H.264 Encoder MFT
  (hardware)".
- **Fatal errors** after start are stored in `Status.error`; `stop()` still finalizes and returns
  the file when at least one frame was written.
- **Input hook** is installed lazily and only while click or key overlay is enabled (so no keyboard
  hook exists when the user does not use the key chip). A missing/unimplemented hook is logged and
  ignored (`catch_unwind`); overlays then simply never appear.
- **Fonts**: key chip tries `stinkshot_core::fonts::Fonts::load_system()` (panic-safe) and falls back
  to reading Segoe UI / Arial from `%WINDIR%\Fonts`.
- **Monitors** are enumerated locally (`EnumDisplayMonitors` with a temporary per-monitor-v2 thread
  DPI context) so physical rectangles are right even if the calling process is not DPI aware, and so
  this crate does not depend on `platform::monitors` being implemented.
- Webcam / audio device that was explicitly requested but cannot be opened makes `Recorder::start`
  fail with a descriptive error (no silent downgrade).
- **trim** decodes to NV12 (the decoder's own format; before Nov 26 2026 RGB32 through the
  video processor and back to NV12) and copies the planes into the encoder's buffer; audio is decoded
  to 48 kHz PCM16 and re-encoded to AAC, head/tail trimmed on sample boundaries. Output bitrate is
  the source's average bitrate, but at least 0.05 bits per pixel (2 to 30 Mbps) and at most
  60 Mbps: a mostly still recording has a low average that ruins the busy part it is cut to.
- **to_gif**: target-fps sampling of the decoded stream; unchanged frames are merged into the
  previous frame's delay (cumulative centisecond rounding, no drift); a changed frame is cropped to
  the bounding box of changed pixels, unchanged pixels inside it become transparent, and the crop is
  quantized with imagequant (dithering 1.0). Change detection compares against the source value
  each pixel last changed to, so slow gradients do not freeze.
- **HDR monitors** (Nov 6 2026): captured as FP16 scRGB (DXGI `DuplicateOutput1` FP16, WGC
  `R16G16B16A16Float` pool) into a per-monitor FP16 staging texture, then converted on the CPU
  into the BGRA stage with the display's SDR white level (`stinkshot_platform::hdr`). An 8-bit
  duplication of an HDR monitor is clipped, not tone-mapped, and recorded blown out. Verified on
  the DXGI path only (WGC hangs here). See `docs/notes/hdr.md`.

## Shakedown (Nov 7 2026)

### Recording failed to start: root causes

1. **DPI awareness.** `DuplicateOutput1` returns `DXGI_ERROR_UNSUPPORTED` (0x887A0004) to a
   DPI-unaware caller on a display scaled above 100%. The 4K HDR monitor moved to 125%; the test
   binaries have no manifest, so the HDR duplication failed (the 100% SDR monitor still worked).
   `examples/dup_probe` shows it: unaware -> 0x887A0004, thread PMv2 context -> ok. Fix: every
   duplication call and the whole video thread run inside `dpi::ThreadPerMonitorAware`.
2. **The app's warm capture session.** A process may duplicate each output once; a second
   `DuplicateOutput(1)` in the same process fails with `E_INVALIDARG` (0x80070057). Since the
   start-up capture warm-up (76385a7) the app always held every output, so recording from the app
   could not duplicate at all. Fix: `capture::lend_duplication()` (see platform.md); the lease
   lives in the DXGI `Capturer`. Another process (the release build) duplicating the same
   outputs is fine (two recorder processes ran concurrently, 249 and 59 frames, no errors).
3. **Static screens recorded nothing.** Desktop Duplication delivers no frame until the screen
   changes, so recording an idle desktop failed with "no video frames were captured". Monitors
   without a frame after 150 ms are now seeded from GDI, and pointer-only updates
   (`LastPresentTime == 0`, which also covers the placeholder first surface) are not copied.

Transient duplication errors (`E_ACCESSDENIED`, `NOT_CURRENTLY_AVAILABLE`,
`SESSION_DISCONNECTED`, `E_INVALIDARG`) are retried 4 times 150 ms apart; failures name the
display and the cause ("this process already duplicates the display", "Desktop Duplication does
not support this display mode or a DPI-unaware caller", ...).

### Silent duplication and the GDI fallback

During this shakedown the displays were idle-off (console display state 0, last input 2.6 h
earlier, 15 min display timeout). DWM then feeds no frames to any duplication, while GDI still sees
windows repaint. The recorder now cross-checks a duplication that has been silent for 1 s with a
GDI grab every 500 ms; when two grabs differ it captures that monitor with GDI at the frame rate
until the duplication delivers again (`GdiWatch` in `capture.rs`, counts logged at the end:
"N pictures from the duplication, M from GDI"). On a static screen this costs one GDI grab of the
monitor's part of the region every 500 ms. All recording numbers below went through this GDI path,
not through duplication frames.

Review fixes (Nov 7 2026): change detection compares the whole previous grab (a memcmp; the
sampled hash read 2 of every 16 pixel columns on 1920/2560/3840-wide rows and missed a typed
character or a caret). While the fallback is active every grab is written. The first probe
of a silent period is written too, since the screen may have changed after the duplication's
last frame and the stage would otherwise keep that older picture. A failing grab (secure
desktop, mode change, wrong size) backs off for 500 ms and logs once per failure streak.
The decision is `gdi_step` (unit tested).

### Late frames were lost

A picture polled when no frame was due (between deadlines, or while paused) was never converted
until the next new picture: a single update (one typed character) could be missing until something
else changed, and resume showed the picture from before the pause. The new-picture flag is now
sticky until converted. In the A/V test this took duplicate frames from 2927 to 102 of 5400.

### A/V test (examples/av_window + av_harness)

Test window (640x400, on the SDR monitor): barcode with its render clock, frame counter, moving bar,
white flash locked to a 100 ms 1 kHz beep at -30 dBFS every 2 s; the beep is written into its own
WASAPI stream and the flash is driven by that stream's clock, and the window logs the QPC time each
beep actually played. The harness records it through `Recorder` (system audio on, 30 fps, 8 Mbps,
3 min + a 5 s pause at 90 s), decodes the file with Media Foundation (`decode_all`) and compares.

| Measure | Result |
|---|---|
| Encoder | NVIDIA H.264 Encoder MFT (hardware) |
| Frames | 5401 written, 0 dropped; probe 180.03 s, 30.0 fps |
| CFR | every pts step exactly 33.333 ms (0 off-grid), first pts 0 |
| Content pacing | 102 duplicates (first 0.8 s before the GDI fallback engages), 22 steps > 70 ms (max 124 ms, all in one 13 s stretch of system load) |
| A/V offset (audio minus video) | start -11.4 ms [-12.2..-10.5], middle -11.3 [-12.1..-10.8], end -11.4 [-12.5..-9.0], 90 beeps |
| Drift | -3 ms/min fit; audio placement after 45 beeps returns to 0.0 / 0.5 ms of the first beep |
| Transient | 10 beeps at 35 to 50 s had audio placed up to +24 ms late, then recovered (same stretch as the video hiccups) |
| Pause 5 s | pts continuous across the pause (content jumps 5030 ms in one frame step), audio has no gaps, offset after resume equals before |
| Trim 30..50 s | 1.5 to 1.7 s, 20.01 s output, same offset for the same beeps (0.0 ms change) |
| GIF of the trim | 640x400, 15 fps, 298 frames, 20.00 s, 521 KB, 3.6 s, barcode blocks clean in every frame |

A shorter run with sparser content updates gave -6.8 / -6.5 / -6.1 ms and 0.04 ms/min drift. The
audio is placed by the mixer at the recording clock from the queue fill, not by device timestamps,
so a stall of the capture or mixer thread can delay audio by a few tens of ms until the drift
correction (max 0.5%) consumes the surplus. Device-timestamp placement
(`IAudioCaptureClient::GetBuffer` QPC position) would remove that; not done.

Other checks:
- Microphone (C920), 3 s: audio track present, RMS -41 dBFS, peak -23 dBFS (room noise, not
  digital silence). File deleted.
- Webcam bubble (C920), 3 s: ring pixel (255,255,253), bubble drawn from live frames. File deleted.
  Desktop test `webcam_overlay_records_when_a_camera_exists` passes.
- HDR color check (`swatch_window` + `hdr_record_probe`): 132,227,108 / 128,128,128 / 255,255,253 on
  the HDR and the SDR monitor, identical to hdr.md. With the displays off this went through GDI.
- Click and key visualizer: unit tests only (`overlay::tests`). Driving it needs real input to a
  foreground window, and this session could not make its own window foreground (foreground lock),
  so no synthetic input was sent.
- Desktop tests: all 5 pass (`cargo test -p stinkshot-record --test desktop -- --ignored
  --test-threads=1`), including the new `records_while_the_capture_session_is_warm`.

## Frame rate option, 60 and 120 FPS (Nov 8 2026)

Settings > Recording > Frame Rate offers 30, 60 and 120 FPS ("120 FPS needs hardware
encoding."); the default stays 60. The recorder already accepted 1..=120 (`opts.fps.clamp`), the
encoder sets `MF_MT_FRAME_RATE` and a keyframe every 2 s, so only the option was missing. A
config value outside the list (an older 24) shows as "Custom" and still records at that rate.
GIF frame rate labels were made Title Case ("15 FPS") on the way.

`av_harness` takes `FPS=60` / `FPS=120` (default 30); its content-pacing buckets and the "late
step" list scale with the frame interval. Runs: 60 s each with a 5 s pause at 30 s, system audio,
8 Mbps, hardware encoder "NVIDIA H.264 Encoder MFT (hardware)", DXGI backend. The displays were
off (console display state 0), so the pictures came through the GDI fallback, as in the Nov 7
runs. Quiet machine (no builds running; 20-40% CPU from other apps):

**120 FPS review fix (Nov 8).** Above 60 FPS (`encoder::MAX_SOFTWARE_FPS`) only a confirmed
hardware MFT is used; when there is none, or it refuses the type, the stream is opened at
60 FPS (hardware first, then software) and the app says so: toast "Recording at 60 FPS",
"120 FPS needs hardware encoding.", and the HUD summary shows the rate in use
(`Recorder::fps`). The encoder is now created before the capturer, which runs at the rate in
use. The encoder name and the H.264 level of the MFT's output type are logged. Measured with
`rec_probe` (`FPS=120 AWARE=1`, new `FPS=` variable), release, RTX 3060 Ti, NVIDIA H.264
Encoder MFT, DXGI backend, displays off (one GDI picture, so the encoder saw a still image):

| Region | Result |
|---|---|
| 3840x2160 (full HDR monitor) | NVENC refused 120 FPS at SetInputMediaType (0xC00D36B4); before this fix that fell through to the software MFT at 120 FPS. Now 60 FPS on NVENC, level 5.2, 239 frames in 4 s, none dropped |
| 2560x1440 | 120 FPS on NVENC, level 5.2, 360 frames in 3 s, none dropped, file probes 120.0 FPS |
| 1920x1080 | 120 FPS on NVENC, level 5.1, 360 frames in 3 s, none dropped |

Not verified: displays on through the real duplication or WGC path with moving content at
120 FPS (whether NVENC keeps up with full-screen motion), and the software fallback's speed.

| Measure | 60 FPS (run c / run d) | 120 FPS (run d) |
|---|---|---|
| Frames written / dropped | 3600 / 0, 3601 / 0 | 7202 / 0 |
| Probe | 60.01 s, 60.0 fps / 60.03 s, 60.0 fps | 60.03 s, 120.0005 fps |
| CFR | every pts step 16.667 ms, 0 off grid | every pts step 8.333 ms, 0 off grid |
| Duplicate frames | 48 / 51 of 3600 | 93 of 7202 |
| Content steps over 2.1 intervals | 1 (+ the pause jump) / 1 | 1 (+ the pause jump) |
| A/V offset start / middle / end (ms) | -9.7 / -6.8 / -6.7; -8.9 / -6.6 / -7.0 | -6.6 / -8.1 / -6.6 |
| Per-beep offsets (30 beeps) | first two beeps -12 to -14, then -8..-6 | -14 once, otherwise -8..-5 |
| Drift | 2.68 / 1.56 ms/min | -0.06 ms/min |
| Pause 5 s | pts continuous, offset unchanged after resume | same |
| Trim 30..50 s | 20.01 s, same offsets (0.0 ms change) | 20.01 s, 0.0 ms change |
| GIF of the trim | 300 frames, 20.00 s, barcode clean 300/300 | 300 frames, clean 300/300 |

The A/V offset is the same -6..-7 ms as at 30 FPS on Nov 7 (-6.1..-6.8 ms in the sparse run), so
the higher rates change neither sync nor CFR. Files at 60 s: 8.2 MB at 60 FPS, 12.4 MB at
120 FPS (8 Mbps target; the moving bar makes every frame different).

Under load the numbers are not like that. Three earlier runs overlapped other sessions' builds
(CPU 85-100%, up to 15 compiler processes): CFR held in the full recordings, but the recorder
started up to 12 s late, the content stalled for seconds (the test window itself rendered at
70-130 fps instead of 220), and audio placement wandered up to +100 ms before the drift
correction caught up (the known mixer-clock limitation in "A/V test" above). One 60 FPS run with
a 6.8 s stall at the start has a 6.8 s pts gap (the scheduler's skip after a 2 s stall, by
design), and one 120 FPS run under full load found only 1 of 30 beeps in its audio. These are
load effects, not frame-rate effects: the 30 FPS baseline run in the same window was just as
noisy (A/V offset -8..+64 ms).

## Recording performance (Nov 26 2026)

Measured with `#[ignore]` benches that touch no screen (`cargo test -p stinkshot-record
--release --lib <name> -- --ignored --nocapture`), on the dev PC (Ryzen 5 5600X, RTX 3060 Ti)
while other builds kept the CPU at 100%, so absolute numbers are noisy; the ratios held over
repeated runs.

- **Start latency.** `Recorder::prepare` opens everything without starting the clock and
  `Recorder::begin` starts it; the app prepares when its countdown starts and begins when the
  countdown window has closed (150 ms after, or at once when Hide From Captures keeps the
  countdown out of captures). After `begin` the first frame must be a picture delivered after
  it (`Capturer::restart_frames`), or, for a monitor whose screen does not change, its current
  picture after 100 ms (`SETTLE_AFTER_BEGIN`). The video thread (encoder + capture) and each
  audio source and the webcam open in parallel. Esc during the countdown cancels the prepared
  recorder; the encoder is released before the empty temp file is deleted.
- **WGC retry off the start path.** See "Known limitations".
- **BGRA -> NV12** (`bench_nv12`): bounds-check-free row kernels (`as_chunks`) compiled
  twice, generic and with AVX2 (runtime detection; the compiler vectorizes the same integer
  formula, so output is bit-identical to the old converter, which stays in the tests as the
  oracle), and a persistent 3-thread pool plus the caller instead of 4 threads spawned per
  frame. 3840x2160: old 51.6 ms single / 100.7 ms with spawned threads (the spawns starve under
  load) -> new 4.0 ms pooled (10.1 ms on one thread). 2560x1440: 20.8 / 40.0 -> 1.85 ms.
  1920x1080: 16.4 / 49.6 -> 0.97 ms.
- **Encoder buffers** (`mf::FramePool`): frames are converted straight into a locked
  `IMFMediaBuffer`, reused once Media Foundation has released it (reference count probe); a
  repeated frame is a new sample around the last frame's buffer, which is never written while
  it may still be read. No per-frame `MFCreateMemoryBuffer` + 12 MB copy (4K) any more.
- **Read-back** (`bench_readback`, 4K, offscreen textures): map right after the copy 2.16 ms
  median (p90 7.05 ms); map a copy issued earlier 0.15 ms (p90 0.18 ms). The recorder issues
  the copy 4 ms before the deadline (`PRECOPY_LEAD`), so a frame shows the screen as it was up
  to about 4 ms before its deadline (not a whole frame earlier). HDR frames are resolved one
  poll after their FP16 copy (no wait), with one map each instead of two.
- **Pointer** (Desktop Duplication + Include Cursor): the pointer image is rendered once per
  shape and monitor; frames convert the mapped picture directly and redraw only the pointer's
  area; an unchanged pointer on a static screen costs nothing (previously every frame copied
  the whole frame into a pixmap, rendered the pointer twice with GDI and converted the frame).
- **GIF jobs** captured at max(2 x GIF FPS, 30) instead of the MP4 rate until Dec 2026. Since
  Record became one command (format picked in the Trim window) every recording captures at the
  video rate; GIF FPS and width apply only at export.
- **Trim** (`bench_trim`, 6 s cut of a synthetic clip): 1920x1080 15.2 s (old RGB path, video
  only) -> 8.5 s (NV12, video + audio); 2560x1440 20.4 -> 5.5 s. `trim_nv12_matches_the_source`
  checks padded (566x318) and unpadded sizes: mean absolute difference to the source frames
  0.37-0.44. `sample_to_bgra` and the NV12 copy check every row against the buffer's real size
  (`IMF2DBuffer2::Lock2DSize`) before reading.

### Dec 21 2026

- **Webcam, clicks and keys** cost only the parts they cover (`compose.rs`): before, any of them
  made every frame a full copy, a full draw and a full conversion. 4K with the webcam,
  `bench_compose`: 13.5 ms -> 6.7 ms a frame, and 4.4 ms on a still screen.
  `partial_frames_equal_full_ones` checks that the result is the same to the byte.
- **Scaling** (`scale_4ch`: webcam, GIF export, previews) works row by row with the same result
  (`scaling_matches_the_reference`), about 2.5 times as fast.
- **HDR pictures** are converted once per video frame, and not at all while paused (before: at
  every poll, about 100 times a second).
- **Still screens** (Desktop Duplication): the GDI cross-check is for displays that are off. With
  them on it runs every 5 s instead of twice a second, and a moving pointer counts as life.
- **Sleeping** no longer spins for the last 2 ms: Windows' high-resolution timers are about 0.3 ms
  late, the same as spinning.

Not done: GPU-side BGRA -> NV12 and handing D3D11 surfaces to NVENC (zero copy). With the
converter at about 4 ms for a 4K frame on a loaded CPU it is no longer the bottleneck; worth
revisiting only if 4K at 120 FPS still drops frames.

## Playback (Dec 2026)

- `playback.rs` `Player` plays a GIF or MP4 for History and the Trim window. `open` never blocks: a
  `player-video` thread decodes (GIF through `gifdec.rs`, video through `mfread` as NV12 and
  `yuv::nv12_to_rgba`, with a BGRA fallback), scales each frame to fit the size asked for and
  stays at most three frames ahead. A `player-sound` thread feeds WASAPI (`audio_out.rs`,
  48 kHz stereo s16, the device converts) and publishes its position. The clock follows the
  sound: it eases 1/16 of the gap per frame. It waits up to 700 ms for the sound device to
  open, and sound more than 200 ms behind is moved to the picture (every 3 s at most).
- Frames that are already over are not converted; after eight in a row one is shown. More than
  3 s behind (a window that was hidden), the decoder jumps to the clock.
- Seeks carry an epoch. The clock holds at the target until the seek's first frame arrives,
  so a replay starts on frame 0. Scrubbing keeps one seek in flight and the latest pending.
  A seek past the last picture (sound can be longer) shows that picture. The decoder can
  answer before `seek` returns (a busy PC), so emptying the queue keeps frames of the new
  epoch; thrown away until Dec 21 2026, that showed the next frame or left the old one.
- **A seek away from the end can hang Windows' reader** (measured Dec 21 to 29 2026): the source
  tells the end of a stream on its own, a little after the last sample. When
  `SetCurrentPosition` overtakes that, the next `ReadSample` never returns. 0.1.9 has it.
  - Where it happens: the reader is ahead of what it gave by a packet or two of sound, and by 12
    pictures with one processor, 15 with two, 18 with four, 30 with twelve (the same from 160x96
    to 2560x1440). The bad places are the last sound but one (1 in 12 seeks on a busy PC) and
    that many pictures before the last (1 in 20), not only the very end.
  - Draining first (`MF_SOURCE_READER_CONTROLF_DRAIN` until no sample comes, 0.2.0) is not
    enough. A drain does not wait, so it can come back empty with the end still on its way (2 to
    9 % of the seeks from the last sound but one; the end came up to 80 ms later). All 13 hangs
    that were traced came after such a drain, none in the 95 000 seeks where it returned the end
    flag. The 0 hangs in 8300 seeks noted here before were luck: it is 1 in 1500 to 1 in 9000 for
    sound and 1 in 2000 to 1 in 6000 for pictures, by load.
  - `Flush`, seeking twice (1 in 9600) and deselecting the stream do not help. Opening the file
    again does and takes five times as long.
  - `Reader::seek` therefore reads on until the end flag, which waits for it, when the reader can
    be at the end of a stream (`Stream::near_end`), and drains elsewhere. Where a stream ends is
    known once it was read to its end; until then it counts as up to 1 s before the end of the
    file. A sound track that ends earlier than that and was not yet played to its end still only
    gets the drain. Recordings have sound to the end.
  - Checked with `a_seek_from_the_end_always_goes_on` (60 seeks a run, up to 10 runs at a time,
    PC at 100 %), old and new side by side: 39 of 1000 runs hung with the drain alone, 0 of 1000
    reading on. Again at low priority: 5 of 122 and 0 of 1000.
    `a_seek_from_the_last_pictures_always_goes_on`: 3 of 300 and 0 of 500. Their time limit is
    120 s: with no processor time to spare a single round took up to 21 s and then went on, which
    looks like a hang to a shorter limit.
  - Speed (2560x1440 at 60 fps, `bench_scrub` and seeks from 1 to 400 pictures before the end,
    old and new side by side on a busy PC): no difference, but for the first seek from the last
    0.7 to 1.7 s of a file, 0.13 to 0.3 s longer, and for later ones from 31 to 40 pictures before
    the end, 0.05 s.
- **Small steps forward** (Dec 21 2026): recordings have a key frame every 2 s, so a seek decodes
  about a second to get to its place. A place up to 1 s further on is read on to instead, and a
  still picture has one frame decoded after it, not a full queue. CPU time per picture on a
  2560x1440 60 fps clip (`bench_scrub`): 0.1 s forward 106 ms, 0.1 s back 579, anywhere 851;
  opening the file for each, as the Trim window did, 912.
- `media.rs` `thumbnails` (the filmstrip) takes any picture of each part, not the one in its
  middle: the first after a key frame in a long file, one pass through a short one. 267 ms a
  picture against 912 on the same clip.
- A paused picture is decoded again when the window becomes larger than it was made for.
- GIFs always loop. Video stops at its end unless `looping` is set (card previews).
- `yuv.rs` reads BT.709 limited unless the stream says BT.601 or full range. Stinkshot
  records BT.709 at every size; guessing BT.601 for small video shifted the test colours.
- Off Windows: `unsupported/audio_out.rs` and the `mfread` stand-in return unsupported
  errors; `VIDEO_PLAYBACK_SUPPORTED` and `SOUND_PLAYBACK_SUPPORTED` say so up front. GIFs
  play everywhere.
- Tests: `playback::tests` (GIF order, looping, paused seeks, scaling, missing file),
  `playback::video_tests` (writes a 160x96, 30-frame clip with a tone: silent looping
  preview, play to the end and restart on frame 0, paused seeks), `yuv::tests`,
  `gifdec::tests`. `testing.rs` writes the clips; the app's tests get it with the `testing`
  feature. Clips the app plays must have a silent sound track.

Software-encoded files start one frame in (found Dec 15 2026, on CI): the Microsoft software
H.264 encoder uses B-frames, the MP4 gets a `ctts` table and no edit list, so the first frame's
time is one frame (33 ms at 30 fps) instead of 0. A hardware encoder (NVENC here) writes none of
that and starts at 0. The player is right either way (it shows the frame whose span holds the
clock), but tests must not assume frame `i` is at `i / fps`: count from the first frame's time
(`video_tests::seeking_a_paused_video_shows_that_frame`). The picture is 33 ms behind the sound
in such files; not corrected. To reproduce on a PC with a GPU, run the tests with
`STINKSHOT_SOFTWARE_ENCODER=1`.

## Contract changes (additive)

- `Recorder::prepare(RecordOptions) -> Result<Recorder>` and `Recorder::begin(&self)` (Nov 26
  2026): open everything without starting the clock, then start it; `start` is both.
- `Recorder::capture_backend(&self) -> &'static str` ("Windows Graphics Capture" or
  "DXGI Desktop Duplication").
- `primary_monitor_rect() -> Option<PxRect>` free function (used by tests / tools).
- `decode_all(path, on_video, on_audio)`, `DecodedFrame`, `AudioSink` (doc hidden): decode a
  whole file for measurement tools.
- Examples: `av_window`, `av_harness` (A/V sync shakedown; `FPS=` sets the rate, `BEEP_AMP=0.001`
  makes it inaudible, `KEEP=1` keeps the files; the app test `trim_plays_a_real_recording` runs
  the Trim window on the one named by `STINKSHOT_CLIP`), `swatch_window` (HDR check),
  `rec_probe` (logged short recording; `MIC=1`, `CAM=1`), `dup_probe` (duplication errors per
  DPI context and frame delivery), `display_state`, `wake_display` (guarded: only when its own
  window is foreground under the pointer).
- `Recorder` is now defined in `recorder.rs` and re-exported; its (private) field layout changed.
- Cargo features added to `windows`: `Win32_Graphics_Gdi`, `Win32_Media`, `Win32_UI_HiDpi`.
  Dev-dependency `gif` for the GIF assertions in the desktop test.

## Contract requests

- None blocking. Nice to have in the workspace root `Cargo.toml` (not editable from this crate):
  `[profile.dev.package.stinkshot-record] opt-level = 3`. In an unoptimized build the NV12
  conversion of a 4K frame is too slow for 30 fps (debug-mode `cargo test -- --ignored` passes but
  the 4K recording lags and records duplicates).
- `platform::input::InputHook` events must carry virtual-desktop **physical** pixel positions and
  `vk` codes that pair KeyDown/KeyUp; labels are expected as "Ctrl", "Alt", "Shift", "Win", "P", ...
  (modifiers are sorted first in the chip).

## Known limitations

- **WGC session creation never returned on the dev machine** (`CreateCaptureSession` blocks in an
  RPC wait, reproduced with a 30-line standalone program, for monitor and window items, hardware and
  WARP devices, STA and MTA). Because of that the WGC path is written against the API docs/sources but
  was **not exercised end to end**. `Capturer::new` creates WGC sessions on a helper thread with a 3 s
  timeout and then falls back to DXGI Desktop Duplication, which is what all desktop tests used here.
  After a hang the process skips WGC for later recordings while that helper is still blocked and
  for 5 minutes after (`stinkshot_platform::hang::HangGate`), so only the first start pays 3 s and
  a hung WGC costs one blocked thread per process (it cost one per recording every 5 minutes
  before the Nov 8 soak test; docs/notes/platform.md, "Soak test"). Since Nov 26 2026 a
  remembered hang (`wgc_memo`) whose retry window has passed no longer makes a recording wait
  for the retry: the recording uses Desktop Duplication and the retry runs on a background
  thread after it (`capture::run_wgc_probe_if_due`), updating the memo for the next one.
  The Desktop Duplication fallback cannot include the mouse cursor (`include_cursor` is ignored there),
  duplicates only monitors on a single GPU, and ignores rotated outputs.
- No device-change handling for audio (the default render device is bound at start).
- Hardware encoder failures that surface only after the first frames (not at open) are not retried in
  software mid-recording.
- GIF encoding of a 4K source is single threaded; use `max_width` for speed.
- `Fonts::load_system` and `InputHook::install` were stubs in this worktree: the fallbacks above ran;
  the real ones are unexercised.

## Manual verification checklist (real desktop)

1. `cargo test -p stinkshot-record -- --ignored --test-threads=1 --nocapture` (release is ~35 s; use
   `--release`). Check the printed `capture backend:` line; on a machine where WGC works it should say
   "Windows Graphics Capture".
2. Play audio during a recording; confirm it is audible in the MP4 and that muting the system source
   silences it while video continues.
3. Speak into the mic with `microphone: true`; confirm level and sync with a clapped video.
4. Region spanning two monitors with different DPI: both halves present, no offset.
5. Toggle `set_overlays(true, true)` with the real input hook: ripples at the click positions, chip
   bottom-centre ("Ctrl + Shift + P"), fades 1.2 s after release.
6. Webcam bubble in each corner, `set_webcam_visible(false)` hides it.
7. Pause 5 s, resume: the file has no freeze/gap; audio stays in sync after resume.
8. Kill the app mid-recording: only `*.recording.tmp.mp4` is left (not a valid MP4); the final path
   never contains a partial file.
9. Trim then play: first frame is the requested start, audio aligned; GIF plays in a browser, loops.
10. Change display resolution during a recording: recording continues (WGC resizes its pool; the
    output size stays at the original region size).

## Areas too large for the encoder (Dec 22 2026)

Recording two monitors in full failed at the start: a 4K screen beside a 1440p one is 6400 px
wide, and hardware H.264 stops at 4096 px a side (the software encoder at about one 4K frame at
60 FPS). `Encoder::create` is tried with the real size first. When it is refused, the recorder
uses `fitting_size`: the largest even size of the same shape that every encoder tried took. The
frames are scaled on their way in, overlays included. HEVC would keep the size, but many players
and chats do not take it.

## Cutting parts out (Dec 22 2026)

`trim` and `GifOptions` take the parts to keep (`&[Range<Duration>]`, none = everything) in place
of a start and an end. `parts.rs` checks them (in order, apart, not empty) and maps a time in the
saved file to one in the recording.

- Video: each part starts with a seek to the key frame before it; frames before the part are only
  decoded. The parts' times in the output follow each other without a gap.
- Sound: cut to the sample. Where two parts meet, both sides fade over 5 ms: a cut in the middle
  of a sound clicks otherwise.
- GIF: output frame k is looked up through `Parts::source_at`, so the frame rate runs on over a
  cut.
- `playback.rs` test `the_middle_can_be_cut_out` checks every frame of a cut MP4 and a cut GIF,
  with the hardware and (`STINKSHOT_SOFTWARE_ENCODER=1`) the software encoder.

The Trim window's side is `record_ui/keep.rs` (pure logic: which parts stay, how far each handle
can go). A cut under a moved In or Out handle is hidden, not dropped: it comes back with the
handle.
