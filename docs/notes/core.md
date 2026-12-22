# core (stinkshot-core)

All `todo!()` bodies in `crates/core` are implemented. `cargo test -p stinkshot-core` (98 tests) and
`cargo clippy -p stinkshot-core --all-targets -- -D warnings` are clean.

## What was built

- `image`: PNG / JPEG / lossless WebP encode, decode, `save` (atomic temp + rename), `thumbnail`
  (Lanczos3, premultiplied when alpha is present, never upscales). JPEG composites over white.
  PNG uses the png crate's fast (fdeflate) compression with adaptive filters since Nov 7 2026:
  a real 3840x2160 screenshot encodes in 47-120 ms instead of 1.1-1.9 s (zlib level 6), files
  are about 17 % larger (7.75 MB vs 6.65 MB; 6400x2160: 8.73 vs 7.36 MB). `Up` filtering alone
  was 20 % faster again but 40 % larger. `examples/encode_bench` compares the settings on any
  PNG. `thumbnail` averages k x k blocks first when shrinking by 4x or more (keeping twice the
  target size for the Lanczos pass): 27 ms instead of 75 ms for 3840x2160, 62 instead of 144 ms
  for 6400x2160.
- `config`: `dir()` (`%APPDATA%\Stinkshot`), `load()` (writes defaults when missing; see "A
  settings file that does not load"), `load_from`, atomic `save_to`, `history_folder()`,
  `parse_hex_color`.
- `naming`: all tokens, `sanitize`, `unique_path`.
- `redact`: `blur`, `pixelate`, `fill`.
- `frame`: `round_corners`, `apply_window_fx`.
- `fonts`: `load_system`, `from_bytes`, `measure`.
- `annotate`: `shape_bounds`, `translate_shape`, `render`, `render_ground`, `render_region`,
  sidecars. Hit testing is the editor's (`overlay/shapes.rs`), which has the text extents.
  Drawing lives in `annotate/render.rs`, tests in `annotate/tests.rs`.

## Design decisions

- **Redaction strength.** Blur sigma is `max(radius, 4)`: three box passes (gaussian
  approximation) on premultiplied floats, clamped at the rect edge so nothing outside the rect
  leaks in. Deterministic per-pixel noise (+-7 levels) is added before blurring. Pixelate block
  is `max(block, 4)`; cells are aligned to the rect origin, and partial edge cells are averaged.
  `fill` overwrites (never blends), and `Redact` shapes always force alpha 255.
- **Render order** follows the doc comment of `annotate::render`. The magnifier samples the
  step-2 image, the "ground": redactions applied, and pasted pictures, the pointer and covering
  text drawn in, since they belong to the picture (`ground_mask`). It can never show redacted
  pixels no matter its z-order relative to the redaction shape. Tested for Redact, Blur and
  Pixelate.
- **Spotlight** with several shapes: clear area is the union; the dim amount is the max of the
  `dim` values. Dimming is drawn under all vector shapes.
- **Highlighter** is a normal-blend stroke at 40% of the style color's alpha (a true multiply
  would vanish on dark UIs). Round caps.
- **Text** top-left anchored; baseline = line top + (1.25*size - size)/2 + ascent. A background
  pill pads the text box by 0.4*size horizontally and 0.2*size vertically (pad grows outward from
  `pos`, so `shape_bounds` is larger than the raw text box when a background is set).
- **Step** number is bold, ink-centered, black or white by luminance of the style color; a thin
  white ring sits inside the disc edge.
- **Callout**: body color = `style.fill` or else `style.color`; text color is picked for contrast
  against the body; when `style.fill` is Some, `style.color` outlines the bubble with `width`.
  Text word-wraps to the rect width and is vertically centered. The tail attaches to the side
  facing the tail point, at the intersection of the center-to-tail line (clamped away from the
  corners).
- **Magnifier**: circular insets use the inscribed circle of `dest` (zoom stays uniform); rounded
  boxes use radius `clamp(0.12*min(w,h), 4, 24)`. White ring `max(0.75*width, 2.5)`. Source
  areas outside the image repeat the edge pixels. `translate_shape` moves only `dest`, never
  `source`.
- **Shadows** (`Style::shadow`) are a single offset dark copy (0, ~0.35*width, clamped 1..3 px),
  not a blurred shadow, to keep per-shape cost tiny.
- **Window fx**: shadow reach is `1.5*blur` (3 sigma, sigma = blur/2) plus the `blur/3` y offset.
  With a background the canvas margin is exactly `padding` (the shadow is clipped to the canvas if
  padding is smaller than its reach). With no background the transparent margin is exactly what
  the shadow needs. With neither, the result is the rounded window at its original size.
- **Fonts**: regular = `SegUIVar.ttf` (Segoe UI Variable) -> `segoeui.ttf` -> `arial.ttf`; bold =
  `segoeuib.ttf` -> `arialbd.ttf` -> regular. Variable-font weight axes are not used, so the
  variable face renders at its default instance.
- **Sidecars**: written base-first, then JSON, each atomically. `load_editable` returns `None`
  unless both files exist; corrupt JSON is an error.
- **Config**: `load_from` normalizes hand-edited junk (jpeg_quality clamped to 1..=100, empty
  filename pattern or palette restored, non-positive stroke/font size restored, fps 0 restored).
  A leading UTF-8 BOM is tolerated. `history.folder` may contain `%VAR%` references.
- **Naming**: unknown or unterminated `{tokens}` are kept literally; `{title}` is sanitized then
  cut to 40 chars; `{app}` has `.exe` stripped; the final stem is sanitized, capped at 150 chars,
  and reserved device names (`CON`, `NUL`, `COM1`...) get a trailing `_`; an empty result becomes
  `Stinkshot`.

## Contract changes (additive)

- `image::write_atomic(path, bytes)` is public (also used by config and sidecars).
- `fonts::LINE_HEIGHT` constant (1.25), `Fonts::line_width`, `Fonts::ascent`,
  `Fonts::outline_line` (outlined glyph layout) are public.
- `redact::MIN_BLUR_SIGMA` and `redact::MIN_PIXELATE_BLOCK` constants are public.
- `Config` and `Privacy` now `#[derive(Default)]` instead of hand-written impls (same values).
- `config::Capture::open_editor_after_capture` (default false; `#[serde(default)]` on the
  table, so older configs load with it off).
- `config::Hotkeys::replace_snipping_tool` (default false, Nov 7 2026; older configs load
  with it off). See `docs/notes/snipping-tool.md`.
- Editor polish (Nov 7 2026), all additive with serde defaults:
  - `ShapeKind::Arrow` gains `ctrl: Option<PtF>` (quadratic control point, curved arrow),
    `double: bool` (head at both ends) and `head: ArrowHead` (`Notched` default, `Triangle`,
    `Open`). `ShapeKind::Text` gains `bold: bool`. Missing fields load as straight / single /
    notched / regular, and default values are not written (`skip_serializing_if`), so a doc
    without the new features serializes exactly as before. Tests:
    `old_sidecar_json_loads_with_defaults`, `new_arrow_and_text_fields_round_trip`.
  - Shared geometry made public so the editor preview matches the renderer:
    `arrow_parts` (+ `ArrowParts`, `ArrowGeom`), `arrow_centerline`, `arrow_mid`,
    `ctrl_through`, `follow_ctrl`, `quad_points`, `callout_radius`, `callout_tail_base`,
    `text_layout` (+ `TextLine`, byte ranges per laid-out line, used for the caret).
  - `render_region(ground, doc, fonts, region)`: the `region` crop of `render(base, doc)` drawn
    over `ground = render_ground(base, doc)`; equal to the full render within 2 levels
    (`region_render_matches_full_render`). The editor's render worker uses it for dirty
    rectangles.
  - `render_shape_patch(shape, fonts)`: one vector shape on a small transparent canvas (the
    editor's live text while typing).
  - Plain text whose color is dark gets a light halo instead of the black drop shadow.
  - Callout text wrapping keeps spaces between words exactly as typed (the old wrap dropped a
    leading space); render and caret share `text_layout`.
  - `config::Editor::recent_colors` (hex, newest first) and `config::Editor::tool_styles`
    (`BTreeMap<String, ToolStyle { color, width }>`), both empty by default.
- Editor tools (Nov 8 2026), all additive with serde defaults (app side in app-overlay.md):
  - `fonts`: per-character fallback. Order Microsoft YaHei, Yu Gothic, Malgun Gothic,
    Microsoft JhengHei, Segoe UI Emoji, Segoe UI Symbol; a line with kana prefers Yu Gothic
    (Japanese Han forms), a line with Hangul prefers Malgun. Bold uses each family's bold file
    when present. Files load on first need (2-20 MB each, read once per process, leaked as
    `&'static [u8]` and shared with egui; nothing loads for Latin-only text, so idle memory is
    unchanged). Fallback glyphs are scaled to the primary's em size; kerning only within one
    face. Zero-width modifiers (ZWJ, variation selectors, tags, emoji skin tones) are skipped.
    New: `Fonts::missing_glyphs`, `face_name_for`, `fallback_for_char` (+ `FallbackFont`),
    `fonts::is_ignorable`. `Fonts` has a private field now (only `from_bytes` / `load_system`
    construct it; `from_bytes` has no fallbacks). Emoji draw monochrome in the text color
    (outlines only), and ZWJ sequences draw as their parts.
  - `codes`: `decode(&Rgba) -> Vec<Code { format, text, rect }>` via rxing 0.9 (decoders only,
    no image / network features); alpha composited over white, TryHarder + AlsoInverted, a 2x
    pass for images up to 1200 px when nothing is found. `Code::is_url`.
  - `table`: `detect(&[TextWord]) -> Option<Table>`, `detect_lines`, `Table::to_tsv`.
  - `color`: `ColorFormat` (Hex / Rgb / Hsl, `format`, config names), `to_hsl`.
  - `beautify`: `Beautify` settings, `apply`, `layout`, `preview_thumbnail`, presets
    `GRADIENTS` / `SOLIDS`, `Aspect`, `BackgroundKind`.
  - `config`: `Hotkeys::pick_color` (""), `Editor::picker_format` ("hex"),
    `Editor::picker_recent`, `Editor::beautify`.
  - Tests: CJK / Japanese / Korean / emoji strings have no missing glyphs (skipped when the
    fonts are absent), script-based face choice, mixed-line layout vs measure, CJK render
    differs from primary-only and stays inside the measured width; codes round trip (QR URL,
    Unicode + inverted, EAN-13, Code 128, small QR via the 2x pass, blank); table layouts;
    HSL edge cases; beautify layout / solid / gradient / shadow / blurred / serde / preview.
    Ignored: `codes_perf`, `beautify_perf`, `editor_showcase` (writes PNGs to
    `STINKSHOT_EDITOR_SHOWCASE`).
- Box highlighter (Nov 9 2026, Forgejo #1): new `ShapeKind::HighlightBox { rect }`
  (serialized `"type": "highlight_box"`). Older sidecars load as before; a doc containing one
  does not load in builds older than this. Filled with the same translucent color as a
  `Highlighter` stroke, no outline, hit anywhere inside, not destructive. New
  `highlight_color(color)` (what highlighters paint with) and
  `highlighter_box_rect(kind, width)` (the box over a stroke's painted extent).
  `config::Editor::highlighter_box` (default false). Tests: `highlight_box_*`,
  `render_highlight_box_fills_exactly_its_rect_like_a_stroke`,
  `highlighter_box_rect_covers_the_painted_stroke`.
- No signatures changed.
- Perf track (Nov 8 2026):
  - `png_opt` (new): `optimize(png, Effort) -> (Outcome, Report)`, lossless re-compression
    (details under "Smaller PNGs" below). `Effort::{Miniz, Zopfli(n)}`,
    `Outcome::{Smaller(bytes), NotSmaller, Skipped(why)}`.
  - `fonts`: **signature change in core's own API.** `Fonts::regular_bytes` / `bold_bytes`
    are `&'static [u8]` (were `Arc<Vec<u8>>`); new `Fonts::from_static` and
    `fonts::map_font_file(path)`. `load_system` memory-maps the font files instead of reading
    them (about 7 MB less private memory: Segoe UI Variable, 1.8 MB, was held three times).
    `from_bytes` still takes owned bytes and leaks them (fonts live for the process). The only
    users were `app/src/theme.rs` (now `FontData::from_static`, no copy) and tests.
  - `Rgba::encode` writes opaque images as RGB (no alpha channel) on the fast PNG path.

## Smaller PNGs (Nov 8 2026)

The fast PNG encoder (fdeflate, adaptive filter) stays the save path: the file must exist at
once for clipboard, toast and history. `png_opt::optimize` re-compresses a saved file
afterwards (the app runs it on a background thread, docs/notes/app-shell.md):

1. Decode (8-bit only; 16-bit and APNG are skipped), normalize to RGBA8.
2. Lossless layouts: palette (up to 256 colors, 1/2/4/8 bit, alpha entries first for a short
   tRNS), gray / gray+alpha, RGB when every pixel is opaque, else RGBA. No grayscale when an
   iCCP profile is present (an RGB profile on a gray image is invalid).
3. Filters: none, sub, up, average, paeth, and per-row minimum-sum and minimum-entropy
   heuristics; each candidate is ranked by a miniz level 3 deflate, only the best buffer is
   kept.
4. Final deflate of the winner: miniz level 10, or zopfli (`Effort::Zopfli(n)` iterations).
5. Ancillary chunks (sRGB, gAMA, iCCP, pHYs, text, ...) are copied in place; bKGD / sBIT /
   hIST (color-type bound) are dropped; an unknown critical chunk skips the file.
6. The output is decoded and compared with the original pixels; any difference is an error,
   never a result. `NotSmaller` when it does not beat the input.

Measured on the benchmark's sample captures with `examples/png_opt_bench` (release; times on
one core of the Ryzen 5 5600X with the PC in use): see "Results" in
docs/notes/app-shell.md, "Perf track". Entropy filtering won on every full-screen sample,
min-sum on a 1000x700 crop; every opaque sample reduced to RGB (Greenshot's, which has
transparent pixels, stayed RGBA). The RGB fast path alone: the 4K sample 8.58 -> 7.54 MB,
53-59 ms either way.

## A settings file that does not load (Dec 21 2026)

- `Config::load()` returns the settings and, when they are not exactly what the file says, a
  `LoadProblem`. The app tells the user (`shell/config.rs`).
- `Reset`: a value of the wrong type, or a line that is no TOML, costs only that setting. The
  file is copied to `config.toml.bad-<yyyymmdd-hhmmss>` first and then written anew. `salvage`
  tries every setting on its own; for text the parser rejects, `lenient_table` leaves out the
  line it stumbles over and tries again (what follows a broken table header goes with it).
- `Unread`: the file is there but cannot be read (locked by a backup, no access). The app runs on
  defaults, `save` refuses, and the shell reads it again every 10 s. `with_changes` then puts
  what the user changed meanwhile on top of the file's settings.
- UTF-16 files (Notepad's "Unicode", a PowerShell redirect) and a byte order mark are read.

## Limits on very large pictures (Dec 21 2026)

- `png_opt::optimize` leaves pictures above 40 megapixels alone (it needs about 13 bytes per
  pixel, and long scrolling captures reach 100).
- `Rgba::card_thumbnail` cuts a picture taller than its card to the top before scaling, so a long
  page is readable there instead of a blurred strip.

## Known limitations

- Callout tails are straight triangles attached to one side of the bubble. If the tail point lies
  inside the bubble rect, no tail is drawn.
- WebP output is lossless only (the pure-Rust encoder in `image` 0.25 has no lossy mode), so
  `jpeg_quality` is ignored for WebP.
- Sidecar folder `.stinkshot` is a dot-folder but is not given the Windows hidden attribute
  (no Win32 calls in core). History/platform may set it.
- Segoe UI Variable bold is not used; step digits use Segoe UI Bold.
- No text shaping: complex scripts (Arabic joining, Indic reordering) and emoji ZWJ sequences
  draw glyph by glyph. CJK, Hangul (precomposed) and single emoji are fine.

## Manual verification checklist (needs a real desktop)

1. Run `STINKSHOT_SHOWCASE_OUT=C:\temp\showcase.png cargo test -p stinkshot-core showcase -- --ignored`
   and eyeball: arrow heads, rounded rect, translucent ellipse, smooth pen, highlighter over text,
   pill label, step circles, callout with tail, circular and rounded magnifier, dimmed spotlight.
2. On a machine with the Segoe UI Variable font removed or a different `%WINDIR%`, confirm
   `Fonts::load_system` still falls back (Segoe UI, then Arial).
3. Redaction: screenshot real text (small UI font), apply Blur radius 12 and Pixelate 12, and
   confirm it cannot be read at 400% zoom, in the flattened PNG and in the JPEG/WebP encodes.
4. Window fx on a real WGC window capture: rounded corner radius 8 at 100/125/150% scale, shadow
   on a dark and a light wallpaper, padded background.
5. Config: delete `%APPDATA%\Stinkshot\config.toml` and call `Config::load()` (defaults are
   written); corrupt the file and confirm a `.bad-<timestamp>` copy appears next to it.
6. Open a saved capture's sidecar from a path on a mapped/network drive and on a path with
   non-ASCII characters.
