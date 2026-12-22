//! Region overlay + inline annotation editor (docs/design/Main.dc.html).
//!
//! One borderless, topmost, tool-window viewport covering `frozen.bounds` exactly in
//! physical px (use `window_util::set_rect` in `on_created`; the egui scale factor of the
//! spanning window may differ from other monitors, so convert physical px <-> points with
//! `ctx.pixels_per_point()` and draw the frozen texture 1:1 in physical pixels).
//!
//! Behavior summary (full spec in docs/ARCHITECTURE.md, "Overlay", and
//! docs/notes/app-overlay.md):
//! - Frozen screenshot fills the window; outside the selection is dimmed (palette.overlay_dim).
//! - Hover: highlight the UI element (via `uia::ElementSnapper`) or window under the cursor;
//!   wheel cycles element -> parent -> window; click selects it. Drag draws a free region.
//! - Selection has 8 handles; Space+drag moves; arrows nudge 1px (Shift = 10px, Ctrl =
//!   resize). Size label + aspect presets (Free, 16:9, 4:3, 1:1, exact WxH input) above it.
//!   The region stays adjustable after annotating (shapes keep their place on the image).
//! - Loupe near the cursor: 11x11 px grid zoomed, coords, scale, hex color; C copies hex.
//! - After a selection exists, the tool bar (design order) appears below it (or above /
//!   inside when no room); action bar on its right: OCR, Pin, Save, Cancel, Copy (Enter).
//! - Tools create `annotate::ShapeKind`s in base-image px; shapes are selectable (Shift+click,
//!   marquee), movable with smart guides, resizable, deletable, recolorable, reorderable,
//!   duplicable and copyable; Ctrl+Z / Ctrl+Y undo/redo; text is typed straight onto the
//!   image. Ctrl+wheel zooms, Space or middle drag pans.
//! - Committed shapes render through `stinkshot_core::annotate` into a texture on a worker
//!   (only the area an edit touched is re-rendered); the shapes being dragged are previewed
//!   with the egui painter.
//! - Finish pushes `Command::CaptureDone` / `RegionChosen` / `Cancelled` and returns Close.
//!
//! Coordinates: "canvas" px are overlay-local physical px of the frozen screen (the selection,
//! hover rects and gestures live there); "screen" px are what the window shows, the same as
//! canvas px until the editor is zoomed or panned (`view.rs`). Image px are base-image px
//! (annotations), mapped onto the canvas by `Mapping`.
//!
//! Module layout: `selection` (rect math), `shapes` (annotation math), `snap` (guides),
//! `view` (zoom/pan), `textedit` (caret logic), `undo`, `hover` (snap picking), `render`
//! (worker + tiled textures), `paint` (painter drawing), `ui` (egui widgets), `panels` (shared
//! panel look), `scan` (Codes and Text), `beautify_panel`, `picker` (color picker), `measure`
//! (ruler), `multi` (multi-region capture). This file owns the state machine.

mod beautify_panel;
mod cursor;
#[cfg(test)]
mod demo_clips;
mod freehand;
mod hover;
pub(crate) mod keys;
mod measure;
mod multi;
mod paint;
mod panels;
mod picker;
mod picture_tools;
#[cfg(test)]
mod pseudo_shots;
mod render;
mod scan;
mod select_text;
mod selection;
mod shapes;
mod smart_redact;
mod snap;
mod stamps;
mod textedit;
mod toolbar;
mod ui;
mod undo;
mod view;
mod window_host;

pub use undo::UndoStack;
pub use window_host::EditorWindow;

/// Title for a new Editor Window: the file name (history items) or "Stinkshot Editor",
/// numbered when another open window has it.
pub fn window_title(name: Option<&str>, taken: &[String]) -> String {
    window_host::unique_title(&window_host::base_title(name), taken)
}

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::{Color32, Context, CursorIcon, Event, Key, LayerId, Order, Pos2, Rect, Vec2};
use stinkshot_core::annotate::{Doc, Shape, ShapeId, ShapeKind, Style};
use stinkshot_core::config::{ToolStyle, parse_hex_color, to_hex_color};
use stinkshot_core::fonts::Fonts;
use stinkshot_core::{PtF, PxPoint, PxRect, RectF, Rgba};
use stinkshot_platform::occlusion::{self, Layer};
use stinkshot_platform::uia::ElementSnapper;
use stinkshot_platform::windows_enum::{self, WinInfo};
use stinkshot_platform::{Hwnd, clipboard, monitors, window_util};

use self::paint::ImgToPt;
use self::render::{Renderer, TilePrep, TiledTexture};
use self::selection::{Handle8, Mapping, Ratio};
use self::shapes::{ShapeHandle, ShapeOptions, Tool, ToolParams};
use self::textedit::Caret;
use self::ui::{ChipState, GripEvent, Popup, UiAction};
use self::view::View;
use crate::l10n::tr;
use crate::state::{
    CaptureOutput, Changed, Command, FinishAction, OverlayMode, OverlayRequest, RegionPurpose,
    Shared, SourceInfo, Surface, SurfaceStatus,
};
use crate::theme;

/// Selection handle grab radius and shape handle grab radius, in egui points.
/// How far the size / zoom chips sit above the selection (chip height plus a 12 pt gap).
const CHIP_ABOVE_PT: f32 = 42.0;
const SEL_HANDLE_PT: f32 = 9.0;
const SHAPE_HANDLE_PT: f32 = 9.0;
const SHAPE_TOL_PT: f32 = 4.0;
/// A press that moves less than this many points is a click, not a drag.
const CLICK_SLOP_PT: f32 = 4.0;
/// Ctrl+D / Ctrl+V offset, in screen points.
const COPY_OFFSET_PT: f32 = 16.0;
/// Frames presented on the cloaked overlay window before it is uncloaked (`prepare_window`).
const REVEAL_AFTER_PRESENTS: u8 = 2;
/// Most recent colors kept.
const RECENT_COLORS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Capture,
    Select(RegionPurpose),
    Annotate,
}

/// Rendered pixels of the text shape being typed (exactly what the final render draws).
struct TextPatch {
    shape: Shape,
    rect: PxRect,
    tex: Option<egui::TextureHandle>,
}

/// Exact pixels of a text shape being moved, so the drag shows the same glyphs the render
/// will (the painter's approximation has different metrics). `shape` is the doc shape the
/// patch currently stands for and `rect` where it sits (image px).
struct MovePatch {
    shape: Shape,
    rect: RectF,
    tex: egui::TextureHandle,
}

struct EditState {
    id: ShapeId,
    is_new: bool,
    pre: Doc,
    buffer: String,
    caret: Caret,
    /// When the caret last moved or text changed (the caret stays solid for a moment).
    blink_from: Instant,
    patch: Option<TextPatch>,
    /// Pointer is dragging a text selection.
    selecting: bool,
    /// Ctrl+Z / Ctrl+Y while typing.
    history: textedit::TextHistory,
    /// IME composition in progress (shown in place of the selection, not yet in `buffer`).
    preedit: String,
}

/// What the pointer is over, for handle hover highlights and cursors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverHandle {
    Shape(ShapeHandle),
    Sel(Handle8),
}

enum Drag {
    None,
    /// Pressed on UI chrome: ignore the rest of the gesture.
    Ignore,
    /// Dragging a new region (or clicking to snap). Coordinates are canvas px.
    Selecting {
        anchor: (f32, f32),
        start: (f32, f32),
        cur: (f32, f32),
        moved: bool,
    },
    /// Drawing around an area to capture (canvas px; `freehand.rs`).
    Freehand {
        points: Vec<(f32, f32)>,
    },
    MoveSel {
        start_sel: PxRect,
        start: (f32, f32),
    },
    ResizeSel {
        handle: Handle8,
        start_sel: PxRect,
        /// Handle position minus the press point (canvas px): the edge stays under the
        /// spot it was grabbed at, so a click does not move it.
        grab: (f32, f32),
        /// Annotate mode: the crop at press (image px); edges not dragged keep its values.
        start_crop: PxRect,
    },
    Draw {
        tool: Tool,
        a: PtF,
        cur: PtF,
        points: Vec<PtF>,
        /// The press was on the picture; one outside draws from the edge, and only once it
        /// is dragged.
        inside: bool,
    },
    /// Moving the selected shapes; `start` is the press in image px, `applied` the offset
    /// already applied to the doc.
    MoveShapes {
        ids: Vec<ShapeId>,
        start: PtF,
        start_screen: (f32, f32),
        applied: (f32, f32),
        bbox: Option<RectF>,
        pre: Doc,
        moved: bool,
        /// Shift+click toggled this shape on press: a click without a drag keeps the toggle.
        toggled: bool,
    },
    ResizeShape {
        id: ShapeId,
        handle: ShapeHandle,
        pre: Doc,
        start_screen: (f32, f32),
        /// The pointer left the click slop: until then the shape is untouched.
        moved: bool,
    },
    /// Rubber-band selection with the Select tool (image px).
    Marquee {
        start: PtF,
        cur: PtF,
        additive: bool,
        before: Vec<ShapeId>,
        start_screen: (f32, f32),
    },
    /// Panning the zoomed view (screen px).
    Pan {
        start: (f32, f32),
        view: View,
    },
    /// Selecting text with the pointer while typing on the image.
    TextSelect,
    /// Dragging the Measure tool's ruler from `a` (image px).
    Measure {
        a: PtF,
    },
    /// Selecting OCR words with the Select Text tool (`select_text.rs`).
    SelectWords,
    /// Marking a strip to cut out of the picture (image px; `picture_tools.rs`).
    CutOut {
        start: PtF,
        cur: PtF,
        start_screen: (f32, f32),
    },
}

/// What an editor shows at some point, to tell later whether that changed.
#[derive(Clone)]
struct Shown {
    doc: Doc,
    crop: PxRect,
    /// The whole picture; another `Arc` is another picture.
    picture: Option<Arc<Rgba>>,
}

impl Shown {
    fn same_picture(&self, orig: Option<&Arc<Rgba>>) -> bool {
        match (&self.picture, orig) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }
}

/// Unsaved work taken out of an editor (`Overlay::keep_unsaved`).
pub struct Unsaved {
    pub base: Arc<Rgba>,
    pub doc: Doc,
    pub fonts: Arc<Fonts>,
    pub mode: &'static str,
    pub source: SourceInfo,
}

impl Unsaved {
    pub fn flatten(&self) -> Option<Rgba> {
        render::flatten(&self.base, &self.doc, &self.fonts)
    }
}

struct Finishing {
    /// The output image, and the image without its Beautify frame when one was applied.
    rx: Receiver<Option<(Rgba, Option<Rgba>)>>,
    action: FinishAction,
    base: Arc<Rgba>,
    doc: Doc,
    rect: PxRect,
}

/// Per-frame input snapshot. `pos` is canvas px, `spos` screen px.
#[derive(Clone, Default)]
struct Input {
    pos: Option<(f32, f32)>,
    spos: Option<(f32, f32)>,
    pressed: bool,
    down: bool,
    released: bool,
    middle_pressed: bool,
    middle_down: bool,
    shift: bool,
    alt: bool,
    space: bool,
    /// Plain wheel (no Ctrl), points.
    wheel: Vec2,
    /// Ctrl+wheel / pinch zoom factor this frame (1.0 = none).
    zoom: f32,
    over_ui: bool,
    double_click: bool,
}

#[derive(Default)]
struct Keys {
    esc: bool,
    enter: bool,
    copy_event: bool,
    paste: bool,
    duplicate: bool,
    save: bool,
    /// Shift held with the save chord (Save As while re-editing).
    save_shift: bool,
    pin: bool,
    print: bool,
    text: bool,
    smart: bool,
    undo: bool,
    redo: bool,
    delete: bool,
    hex: bool,
    help: bool,
    eyedropper: bool,
    /// Q: Codes and Text panel.
    scan: bool,
    /// F: Beautify panel.
    beautify: bool,
    /// Tab: next color format (picker).
    tab: bool,
    bold: bool,
    /// Z-order: +1 forward, -1 backward, +2 to front, -2 to back.
    order: i32,
    /// Zoom: +1 in, -1 out.
    zoom_step: i32,
    zoom_fit: bool,
    zoom_actual: bool,
    tool: Option<Tool>,
    palette: Option<usize>,
    bracket: i32,
    arrows: (i32, i32),
    shift: bool,
    ctrl: bool,
}

impl Keys {
    /// Esc alone, for a frame whose other keys belong to a focused egui field.
    fn only_esc(&self) -> Keys {
        Keys {
            esc: self.esc,
            ..Keys::default()
        }
    }

    /// The shortcuts that work while typing a text (`keys::FINISH_WHILE_TYPING`), without
    /// the keys the text took.
    fn only_finish(&self) -> Keys {
        Keys {
            save: self.save,
            save_shift: self.save_shift,
            pin: self.pin,
            print: self.print,
            text: self.text,
            smart: self.smart,
            shift: self.shift,
            ctrl: self.ctrl,
            ..Keys::default()
        }
    }
}

pub struct Overlay {
    kind: Kind,
    bounds: PxRect,
    /// Shared with the tile preparation thread (`render::TilePrep`) while the window opens.
    frozen_image: Arc<Rgba>,
    cursor_local: (i32, i32),
    windows: Vec<WinInfo>,
    /// Z-ordered occlusion stack (topmost first), see `OverlayRequest::layers`.
    layers: Vec<Layer>,
    fonts: Arc<Fonts>,
    /// Monitor rects in overlay-local (screen) px with their DPI scale.
    monitors: Vec<(PxRect, f32)>,
    /// DPI scale of the primary monitor, where winit creates new windows before moving them:
    /// the viewport builder divides the physical rect by it so the window is created at its
    /// final size (no oversized first frame, see `viewport_builder`).
    create_scale: f32,
    /// The overlay window once `prepare_window` has styled and shown it.
    window: Option<Hwnd>,
    /// Set while the window is shown but still cloaked (`prepare_window`), with the number of
    /// frames presented on it since; `after_paint` uncloaks it after `REVEAL_AFTER_PRESENTS`.
    reveal: Option<(Hwnd, u8)>,
    annotate_meta: Option<(&'static str, Option<stinkshot_history::ItemId>, SourceInfo)>,

    // Selection (canvas px). In Annotate mode this is the crop of the displayed image.
    sel: Option<PxRect>,
    /// Multi-region capture: regions added before the active `sel` (canvas px), see
    /// `multi.rs`. Combined into one picture before annotating or finishing.
    extra_regions: Vec<PxRect>,
    /// Add Regions toggle: a drag outside the selection adds a region without Shift.
    add_regions: bool,
    /// The region drag in progress adds a region (the previous one is in `extra_regions`).
    adding_region: bool,
    /// The editor shows a combined multi-region picture (transparent gaps).
    combined: bool,
    /// Canvas px per image px (1.0 outside Annotate mode).
    scale: f32,
    /// Annotate mode: the whole pre-captured image, where its top-left sits on the canvas,
    /// and the crop (image px) the selection shows.
    orig: Option<Arc<Rgba>>,
    /// The picture the editor opened with (`orig` changes when it is rotated and so on).
    opened: Option<Arc<Rgba>>,
    /// Editor Window: client size, scale and bar height the picture is fitted for.
    fit_area: Option<((i32, i32), f32, f32)>,
    img_origin: (f32, f32),
    crop: PxRect,
    /// Zoom and pan (identity = unzoomed).
    view: View,
    aspect: Option<Ratio>,
    exact_open: bool,
    exact_just_opened: bool,
    exact_text: String,
    hover: Option<PxRect>,
    /// The element chain `hover` was picked from (canvas px, innermost first), so a click
    /// can tie the region to it (`selection::SnapTie`).
    hover_chain: Vec<PxRect>,
    /// Regions made by clicking a snapped element, tied to its chain (`selection::SnapTie`).
    snap_ties: Vec<selection::SnapTie>,
    /// Settings > Capture > Snap to Elements, read each frame: the measure tool snaps its
    /// ends to edges when on (Alt flips it either way).
    snap_edges: bool,
    snap_level: usize,
    snap_sig: Option<PxRect>,
    snap_req: Option<PxPoint>,
    snapper: Option<ElementSnapper>,
    /// Label of the highlighted element ("Pane \u{201c}Files\u{201d} \u{b7} Level 2 of 4"),
    /// shown once the wheel was used on the current element chain.
    snap_label: Option<String>,
    snap_wheel_used: bool,
    /// Wheel movement (points) that does not make a whole level yet (`hover::wheel_steps`).
    snap_wheel: f32,

    // Annotation state.
    base: Option<Arc<Rgba>>,
    doc: Doc,
    undo: UndoStack,
    tool: Tool,
    color: [u8; 4],
    width: f32,
    font_size: f32,
    blur_radius: f32,
    pixelate_block: u32,
    palette: Vec<[u8; 4]>,
    /// Newest first.
    recent: Vec<[u8; 4]>,
    /// Per-tool color and width (seeded from config, saved back on finish).
    tool_styles: HashMap<Tool, ([u8; 4], f32)>,
    /// Sticky arrow and text options for new shapes.
    options: ShapeOptions,
    /// Selected shapes, in the order they were picked.
    selected: Vec<ShapeId>,
    /// The captured mouse pointer as an object (`cursor.rs`).
    cursor: cursor::CursorObj,
    /// Shapes copied with Ctrl+C (editor only) and how often they were pasted.
    clipboard: Vec<Shape>,
    pastes: u32,
    /// The system clipboard's sequence number when shapes were copied: once something else
    /// lands on the clipboard, Ctrl+V pastes that picture instead.
    clipboard_seq: u32,
    magnifier_source: Option<RectF>,
    magnifier_cursor: Option<PtF>,
    edit: Option<EditState>,
    /// The last typed text's rendered pixels, shown until the cached render includes it (no
    /// flash of the painter's approximation after Esc).
    settled_text: Option<TextPatch>,
    /// Moved text shapes' exact pixels, shown until the cached render includes them.
    move_patches: Vec<MovePatch>,
    drag: Drag,
    /// Smart guides of the gesture in progress (image px).
    guides: Vec<snap::Guide>,
    hover_handle: Option<HoverHandle>,
    /// Eyedropper is picking (I or the toolbar button).
    picking: bool,
    /// Cutting strips out of the picture (Picture popup).
    cutting: bool,
    popup: Option<Popup>,
    /// The emoji the Stamp tool places.
    stamp: String,
    /// What is typed in the stamp popup's field.
    stamp_typed: String,
    stamps: Option<stamps::Stamps>,
    stamp_btn: Rect,
    /// The Resize fields while the Picture popup is open.
    size_fields: Option<picture_tools::SizeFields>,
    bar_sizes: (Vec2, Vec2),
    /// Undocked toolbar origin (top-left of the tool bar, screen px, unclamped); None =
    /// docked under the selection. See `toolbar.rs`.
    bar_origin: Option<(f32, f32)>,
    /// `bar_origin` came from an earlier overlay (not dragged in this one): it applies only
    /// while the selection is on the same monitor, otherwise the bar docks.
    bar_from_memory: bool,
    /// Grip drag in progress.
    grip_drag: Option<toolbar::GripDrag>,
    /// Where the tool bar was drawn last frame (screen px), the start of a first undock.
    bar_drawn_at: Option<(f32, f32)>,
    color_btn: Rect,
    width_btn: Rect,
    picture_btn: Rect,
    prefs_dirty: bool,
    /// The editor color from before the Redact tool took over `color` with its own (black):
    /// restored when another tool is picked, and what is saved as the editor color meanwhile.
    color_before_redact: Option<[u8; 4]>,
    /// The tool the user picked last (`[editor] last_tool`): the editor opens with it and a
    /// new region switches to it.
    last_tool: Tool,
    /// Mode strip: Window picks whole windows only (no element snapping).
    window_only: bool,
    /// Mode strip: Freehand draws around an area instead of a box (`freehand.rs`).
    freehand: bool,
    /// Mode strip: Copy Text in the screen overlay; a selected region is read at once.
    ocr_mode: bool,
    /// A finish to run once input handling is done (Copy Text after a region in `ocr_mode`).
    pending_finish: Option<FinishAction>,
    /// The Record or Scrolling hotkey was pressed with a region selected (`region_hotkey`):
    /// hand the region over on the next frame.
    pending_region_to: Option<RegionPurpose>,
    /// Where the hint bar was drawn last frame (points), for fading it when things come near.
    hint_rect: Option<Rect>,
    /// Last pointer position, canvas px and screen px.
    last_pointer: Option<(f32, f32)>,
    last_screen: Option<(f32, f32)>,

    // Rendering.
    renderer: Option<Renderer>,
    frozen_tex: Option<TiledTexture>,
    /// Textures of the frozen screen and of the editor's picture, converted on worker
    /// threads from `Overlay::new` until `init_once` uploads them.
    frozen_prep: Option<TilePrep>,
    base_prep: Option<TilePrep>,
    base_tex: Option<TiledTexture>,
    rendered_tex: Option<TiledTexture>,
    rendered_doc: Option<Doc>,
    submitted: Option<Doc>,
    render_ok: bool,
    /// Shapes excluded from cached renders while they are manipulated and painted live.
    live: Vec<ShapeId>,
    live_release_pending: bool,
    initialized: bool,

    finishing: Option<Finishing>,
    closed: bool,
    /// Something was pressed that drops unsaved annotations: the same press again within
    /// `DISCARD_WINDOW` goes ahead.
    discard_armed: Option<Armed>,
    /// Editor Window: the Cancel button was clicked with unsaved annotations; the window
    /// shows its Discard Changes prompt.
    pub(crate) ask_discard: bool,
    /// The Editor Window is showing its Keep or Discard prompt this frame.
    pub(crate) host_prompt: bool,

    /// Inline hint-bar notice (replaces toasts while the screen is frozen).
    notice: Option<Notice>,
    /// The F1 / ? shortcut cheat sheet is showing.
    help_open: bool,
    /// Cheat sheet scroll (points) for windows too short to show it whole, and its limit.
    help_scroll: f32,
    help_scroll_max: f32,
    /// Find Sensitive Info scan or review panel (see `smart_redact.rs`).
    smart: Option<smart_redact::SmartRedact>,
    /// Codes and Text panel (see `scan.rs`).
    scan: Option<scan::Scan>,
    /// Beautify panel (see `beautify_panel.rs`) and its settings (saved on close / finish).
    beautify_open: bool,
    beautify: stinkshot_core::beautify::Beautify,
    /// The frame was turned on by opening the panel and nothing in it was changed since.
    beautify_auto_on: bool,
    beautify_preview: Option<beautify_panel::Preview>,
    /// The Measure tool's ruler ends (image px), shown while the tool is active.
    ruler: Option<(PtF, PtF)>,
    /// Select Text tool: OCR words of the capture and the selected ones (`select_text.rs`).
    text_select: Option<select_text::TextSelect>,
    /// Last C (copy color) result, shown in the loupe plate for a moment.
    hex_flash: Option<HexFlash>,
    /// Opened by a tray icon click (see `OverlayRequest::from_tray_click`).
    from_tray_click: bool,
    /// The press of a tray double click landed here; History opens on its release, so the
    /// button-up cannot fall through to the tray icon once the overlay is gone.
    tray_double_pending: bool,
    opened_at: Instant,

    /// Hosted in an Editor Window (`window_host.rs`) instead of the fullscreen overlay: no
    /// frozen screen, the window's client area is the canvas and its only "monitor".
    windowed: bool,
    /// Shown in a real window: the tests and the demo clips feed made-up input instead.
    on_screen: bool,
    /// Frames in a row Windows said the button is up during a drag (`release_lost`).
    up_frames: u8,
    /// Editor Window: the capture's virtual-desktop rect (a fresh region capture), reported
    /// instead of where the window shows the picture.
    fixed_rect: Option<PxRect>,
    /// Editor Window: this capture is not in History yet, so closing asks even before the
    /// first edit.
    unsaved_capture: bool,
    /// What `keep_unsaved` handed out last.
    kept: Option<Shown>,
    /// Editor Window: the document and picture as opened or last saved back to its history
    /// item (the window stays open after Save); no prompt on close while both are unchanged.
    clean: Option<Shown>,
    /// `clean` before the last save, for when that save fails.
    clean_before: Option<Shown>,
    /// Settings > Capture > After Selecting a Region.
    after_region: stinkshot_core::config::AfterRegion,
    /// Pictures added while a save was in progress; placed once it is done.
    pending_pictures: Vec<Rgba>,
    /// What the last arrow-key nudge or `[` / `]` step left: the next one of the same kind
    /// that starts from exactly that state joins its undo entry.
    key_run: Option<KeyRun>,
    /// `content_image` and `readable_image` as last made.
    content: Option<Drawn>,
    readable: Option<Drawn>,
    /// Textures of the pointer and pasted pictures painted live; freed with the editor.
    image_tex: paint::ImageTextures,
}

/// A short message in the hint bar's leading slot.
struct Notice {
    text: String,
    /// None: until a selection exists.
    until: Option<Instant>,
}

struct HexFlash {
    hex: String,
    ok: bool,
    at: Instant,
}

/// How long a transient notice or the copied-color flash stays.
const NOTICE_SECS: Duration = Duration::from_millis(2500);
const HEX_FLASH: Duration = Duration::from_millis(1400);
/// A press on the tray icon spot this soon after a tray-click overlay opened is the second
/// half of a double click (Windows' default double-click time is 500 ms).
const TRAY_DOUBLE_CLICK: Duration = Duration::from_millis(500);
const TRAY_DOUBLE_CLICK_SLOP_PX: i32 = 8;

/// Whether a press at `p` (overlay-local px) `since_open` after a tray-click overlay opened
/// with the cursor at `cursor` is really the second click of a double click on the icon.
fn is_tray_double_click(
    from_tray: bool,
    since_open: Duration,
    cursor: (i32, i32),
    p: (i32, i32),
) -> bool {
    from_tray
        && since_open < TRAY_DOUBLE_CLICK
        && (p.0 - cursor.0).abs() <= TRAY_DOUBLE_CLICK_SLOP_PX
        && (p.1 - cursor.1).abs() <= TRAY_DOUBLE_CLICK_SLOP_PX
}

/// The element chip's name for a UIA control type (`stinkshot_platform::uia`'s English
/// names), in plain words and the current language: "Panel", not "Pane".
fn control_label(control: &str) -> &'static str {
    match control {
        "Button" => tr!("overlay.control.button"),
        "Calendar" => tr!("overlay.control.calendar"),
        "Check Box" => tr!("overlay.control.check_box"),
        "Combo Box" => tr!("overlay.control.combo_box"),
        "Edit" => tr!("overlay.control.edit"),
        "Hyperlink" => tr!("overlay.control.hyperlink"),
        "Image" => tr!("overlay.control.image"),
        "List Item" => tr!("overlay.control.list_item"),
        "List" => tr!("overlay.control.list"),
        "Menu" => tr!("overlay.control.menu"),
        "Menu Bar" => tr!("overlay.control.menu_bar"),
        "Menu Item" => tr!("overlay.control.menu_item"),
        "Progress Bar" => tr!("overlay.control.progress_bar"),
        "Radio Button" => tr!("overlay.control.radio_button"),
        "Scroll Bar" => tr!("overlay.control.scroll_bar"),
        "Slider" => tr!("overlay.control.slider"),
        "Spinner" => tr!("overlay.control.spinner"),
        "Status Bar" => tr!("overlay.control.status_bar"),
        "Tab" => tr!("overlay.control.tab"),
        "Tab Item" => tr!("overlay.control.tab_item"),
        "Text" => tr!("overlay.control.text"),
        "Tool Bar" => tr!("overlay.control.tool_bar"),
        "Tooltip" => tr!("overlay.control.tooltip"),
        "Tree" => tr!("overlay.control.tree"),
        "Tree Item" => tr!("overlay.control.tree_item"),
        "Custom" => tr!("overlay.control.custom"),
        "Group" => tr!("overlay.control.group"),
        "Thumb" => tr!("overlay.control.thumb"),
        "Data Grid" => tr!("overlay.control.data_grid"),
        "Data Item" => tr!("overlay.control.data_item"),
        "Document" => tr!("overlay.control.document"),
        "Split Button" => tr!("overlay.control.split_button"),
        "Window" => tr!("overlay.control.window"),
        "Pane" => tr!("overlay.control.pane"),
        "Header" => tr!("overlay.control.header"),
        "Header Item" => tr!("overlay.control.header_item"),
        "Table" => tr!("overlay.control.table"),
        "Title Bar" => tr!("overlay.control.title_bar"),
        "Separator" => tr!("overlay.control.separator"),
        "Semantic Zoom" => tr!("overlay.control.semantic_zoom"),
        "App Bar" => tr!("overlay.control.app_bar"),
        "Element" => tr!("overlay.control.element"),
        _ => tr!("overlay.control.element"),
    }
}

/// Text for the wheel-snapping label. `level` is 0 for the innermost element.
fn snap_label_text(control: &str, name: &str, level: usize, count: usize) -> String {
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = if name.chars().count() > 40 {
        let cut: String = name.chars().take(39).collect();
        format!("{}\u{2026}", cut.trim_end())
    } else {
        name
    };
    let control = control_label(control);
    let what = if name.is_empty() {
        control.to_string()
    } else {
        tr!("overlay.element.named", control = control, name = name)
    };
    tr!(
        "overlay.element.level",
        what = what,
        level = level + 1,
        count = count.max(level + 1)
    )
}

/// How long the "press Esc again to discard" prompt waits for the second Esc.
const DISCARD_WINDOW: Duration = Duration::from_secs(3);

/// What the second press does with unsaved annotations (`Overlay::discard_confirmed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Discard {
    /// Esc or Cancel: drop the capture.
    Cancel,
    /// Record or scroll capture the region, which leaves the annotations out.
    Region(RegionPurpose),
}

struct Armed {
    what: Discard,
    at: Instant,
    /// `UndoStack::generation` at the press: an edit since then calls it off.
    generation: u64,
}

/// `key` went down in this frame, not counting the repeats of a held key.
fn pressed_once(i: &egui::InputState, key: Key) -> bool {
    i.events
        .iter()
        .any(|e| matches!(e, Event::Key { key: k, pressed: true, repeat: false, .. } if *k == key))
}

/// Whether this Esc should only arm the discard prompt instead of closing the editor.
fn esc_needs_confirm(edited: bool, armed_at: Option<Instant>, now: Instant) -> bool {
    edited && armed_at.is_none_or(|t| now.saturating_duration_since(t) >= DISCARD_WINDOW)
}

/// Annotate mode: the crop (image px) for the canvas rect `new` of a handle drag that
/// began at `start_sel` showing `start_crop`. Edges still where they started keep the
/// start crop's values exactly; the others are converted (`origin` and `scale` place the
/// `size` image on the canvas).
fn crop_for_resize(
    new: PxRect,
    start_sel: PxRect,
    start_crop: PxRect,
    origin: (f32, f32),
    scale: f32,
    size: (i32, i32),
) -> PxRect {
    let edge = |v: i32, start: i32, kept: i32, o: f32| {
        if v == start {
            kept
        } else {
            ((v as f32 - o) / scale).round() as i32
        }
    };
    let (w, h) = (size.0.max(1), size.1.max(1));
    let x0 = edge(new.x, start_sel.x, start_crop.x, origin.0).clamp(0, w - 1);
    let y0 = edge(new.y, start_sel.y, start_crop.y, origin.1).clamp(0, h - 1);
    let x1 = edge(new.right(), start_sel.right(), start_crop.right(), origin.0).clamp(x0 + 1, w);
    let y1 = edge(
        new.bottom(),
        start_sel.bottom(),
        start_crop.bottom(),
        origin.1,
    )
    .clamp(y0 + 1, h);
    PxRect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Push `c` to the front of the recent colors (no duplicates, at most `RECENT_COLORS`).
fn push_recent(recent: &mut Vec<[u8; 4]>, c: [u8; 4]) {
    let c = [c[0], c[1], c[2], 255];
    recent.retain(|r| r[..3] != c[..3]);
    recent.insert(0, c);
    recent.truncate(RECENT_COLORS);
}

/// A pasted picture (part of what the image shows, unlike the other annotations).
fn is_picture(s: &Shape) -> bool {
    matches!(s.kind, ShapeKind::Image { .. })
}

/// Changes which words the picture shows: a pasted picture, or an annotation that hides what
/// is under it. Text and codes are read with these drawn in, so nothing hidden comes back.
fn changes_words(s: &Shape) -> bool {
    match &s.kind {
        ShapeKind::Blur { .. }
        | ShapeKind::Pixelate { .. }
        | ShapeKind::Redact { .. }
        | ShapeKind::Erase { .. }
        | ShapeKind::Callout { .. } => true,
        ShapeKind::Text { background, .. } => background.is_some(),
        _ => is_picture(s),
    }
}

/// The base with some of the shapes drawn on it.
struct Drawn {
    base: Arc<Rgba>,
    shapes: Vec<Shape>,
    img: Arc<Rgba>,
}

impl Drawn {
    /// Would drawing the `kept` shapes of `doc` on `base` give this picture again?
    fn is_current(&self, base: Option<&Arc<Rgba>>, doc: &Doc, kept: fn(&Shape) -> bool) -> bool {
        base.is_some_and(|b| Arc::ptr_eq(b, &self.base))
            && doc.shapes.iter().filter(|s| kept(s)).eq(&self.shapes)
    }
}

/// Keys that repeat while held and then make one undo entry.
#[derive(Clone, Copy, PartialEq)]
enum RunKind {
    Move,
    Size,
}

struct KeyRun {
    kind: RunKind,
    ids: Vec<ShapeId>,
    doc: Doc,
    generation: u64,
}

/// Default color and width for a tool without a remembered style: redaction boxes start
/// black, everything else uses the editor color.
fn default_tool_style(tool: Tool, color: [u8; 4], width: f32) -> ([u8; 4], f32) {
    match tool {
        Tool::Redact => ([0, 0, 0, 255], width),
        _ => (color, width),
    }
}

fn load_tool_styles(cfg: &stinkshot_core::config::Editor) -> HashMap<Tool, ([u8; 4], f32)> {
    cfg.tool_styles
        .iter()
        .filter_map(|(k, v)| {
            let t = Tool::from_config_key(k)?;
            let c = parse_hex_color(&v.color)?;
            Some((t, ([c[0], c[1], c[2], 255], v.width.clamp(1.0, 64.0))))
        })
        .collect()
}

impl Overlay {
    pub fn new(req: OverlayRequest, shared: &Shared) -> Self {
        let mut o = Self::with_config(req, &shared.config, shared.fonts.clone());
        // Convert the textures while the window is being created (about 80-100 ms before
        // the first frame); doing it in `init_once` delayed the first paint by 17-19 ms on
        // a 6400x2160 desktop.
        o.frozen_prep = Some(TilePrep::start(o.frozen_image.clone(), true));
        if matches!(o.kind, Kind::Annotate)
            && let Some(b) = &o.orig
        {
            o.base_prep = Some(TilePrep::start(b.clone(), false));
        }
        o
    }

    fn with_config(
        req: OverlayRequest,
        config: &stinkshot_core::config::Config,
        fonts: Arc<Fonts>,
    ) -> Self {
        let OverlayRequest {
            mode,
            frozen,
            windows,
            layers,
            notice,
            from_tray_click,
        } = req;
        let bounds = frozen.bounds;
        let cfg = &config.editor;
        let color = parse_hex_color(&cfg.color).unwrap_or([0xff, 0x8a, 0x3d, 0xff]);
        let palette: Vec<[u8; 4]> = cfg
            .palette
            .iter()
            .filter_map(|h| parse_hex_color(h))
            .collect();
        let palette = if palette.is_empty() {
            vec![[0xff, 0x8a, 0x3d, 0xff]]
        } else {
            palette
        };
        let recent: Vec<[u8; 4]> = cfg
            .recent_colors
            .iter()
            .filter_map(|h| parse_hex_color(h))
            .map(|c| [c[0], c[1], c[2], 255])
            .take(RECENT_COLORS)
            .collect();

        let mon_list = monitors::list();
        let monitors_local: Vec<(PxRect, f32)> = mon_list
            .iter()
            .map(|m| (m.rect.translate(-bounds.x, -bounds.y), m.scale))
            .collect();
        let cursor_local = (frozen.cursor.x - bounds.x, frozen.cursor.y - bounds.y);
        let cursor_obj = cursor::CursorObj::new(&frozen, config.capture.cursor_object);

        let mut o = Overlay {
            kind: Kind::Capture,
            bounds,
            frozen_image: Arc::new(frozen.image),
            cursor_local,
            layers: if layers.is_empty() {
                hover::layers_from_windows(&windows)
            } else {
                layers
            },
            windows,
            fonts,
            monitors: monitors_local,
            create_scale: mon_list
                .iter()
                .find(|m| m.primary)
                .map_or(1.0, |m| m.scale)
                .max(0.1),
            window: None,
            reveal: None,
            annotate_meta: None,
            sel: None,
            extra_regions: Vec::new(),
            add_regions: false,
            adding_region: false,
            combined: false,
            scale: 1.0,
            orig: None,
            img_origin: (0.0, 0.0),
            crop: PxRect::default(),
            view: View::IDENTITY,
            aspect: None,
            exact_open: false,
            opened: None,
            fit_area: None,
            cutting: false,
            stamp: stamps::from_config(&cfg.stamp),
            stamp_typed: String::new(),
            stamps: None,
            stamp_btn: Rect::NOTHING,
            size_fields: None,
            picture_btn: Rect::NOTHING,
            exact_just_opened: false,
            exact_text: String::new(),
            hover: None,
            hover_chain: Vec::new(),
            snap_ties: Vec::new(),
            snap_edges: config.capture.snap_to_elements,
            snap_level: 0,
            snap_sig: None,
            snap_req: None,
            snapper: None,
            snap_label: None,
            snap_wheel_used: false,
            snap_wheel: 0.0,
            base: None,
            doc: Doc::new(1, 1),
            undo: UndoStack::new(),
            tool: Tool::Select,
            color: [color[0], color[1], color[2], 255],
            width: cfg.stroke_width.clamp(1.0, 64.0),
            font_size: cfg.font_size.clamp(8.0, 200.0),
            blur_radius: cfg.blur_radius,
            pixelate_block: cfg.pixelate_block,
            palette,
            recent,
            tool_styles: load_tool_styles(cfg),
            options: ShapeOptions {
                highlight_box: cfg.highlighter_box,
                ..ShapeOptions::default()
            },
            selected: Vec::new(),
            cursor: cursor_obj,
            clipboard: Vec::new(),
            pastes: 0,
            clipboard_seq: 0,
            magnifier_source: None,
            magnifier_cursor: None,
            edit: None,
            settled_text: None,
            move_patches: Vec::new(),
            drag: Drag::None,
            guides: Vec::new(),
            hover_handle: None,
            picking: false,
            popup: None,
            bar_sizes: (Vec2::new(760.0, 46.0), Vec2::new(280.0, 46.0)),
            bar_origin: toolbar::remembered().map(|v| toolbar::to_local(v, bounds)),
            bar_from_memory: true,
            grip_drag: None,
            bar_drawn_at: None,
            color_btn: Rect::NOTHING,
            width_btn: Rect::NOTHING,
            prefs_dirty: false,
            color_before_redact: None,
            last_tool: Tool::from_last(&cfg.last_tool),
            window_only: false,
            freehand: false,
            ocr_mode: false,
            pending_finish: None,
            pending_region_to: None,
            hint_rect: None,
            last_pointer: None,
            last_screen: None,
            renderer: None,
            frozen_tex: None,
            frozen_prep: None,
            base_prep: None,
            base_tex: None,
            rendered_tex: None,
            rendered_doc: None,
            submitted: None,
            render_ok: true,
            live: Vec::new(),
            live_release_pending: false,
            initialized: false,
            finishing: None,
            closed: false,
            discard_armed: None,
            ask_discard: false,
            host_prompt: false,
            notice: notice.map(|t| Notice {
                text: t.to_string(),
                until: None,
            }),
            help_open: false,
            help_scroll: 0.0,
            help_scroll_max: 0.0,
            smart: None,
            scan: None,
            beautify_open: false,
            beautify: cfg.beautify.clone(),
            beautify_auto_on: false,
            beautify_preview: None,
            ruler: None,
            text_select: None,
            hex_flash: None,
            from_tray_click,
            tray_double_pending: false,
            opened_at: Instant::now(),
            windowed: false,
            on_screen: false,
            up_frames: 0,
            fixed_rect: None,
            unsaved_capture: false,
            kept: None,
            clean_before: None,
            clean: None,
            after_region: config.capture.after_region,
            pending_pictures: Vec::new(),
            key_run: None,
            content: None,
            readable: None,
            image_tex: paint::ImageTextures::default(),
        };

        // Element snapping picks regions on the screen; the editor never does.
        if config.capture.snap_to_elements && !matches!(mode, OverlayMode::Annotate { .. }) {
            match ElementSnapper::new() {
                Ok(s) => o.snapper = Some(s),
                Err(e) => {
                    let level = crate::errors::log_level(&e, log::Level::Warn);
                    log::log!(level, "overlay: element snapping unavailable: {e:#}");
                }
            }
        }

        match mode {
            OverlayMode::Capture => o.kind = Kind::Capture,
            OverlayMode::SelectRegion(p) => {
                o.kind = Kind::Select(p);
                o.cursor.pending = false;
            }
            OverlayMode::Annotate {
                base,
                mut doc,
                mode,
                editing,
                source,
            } => {
                o.kind = Kind::Annotate;
                o.cursor.pending = false;
                // A fresh capture whose only shape is the pointer (full screen with Cursor
                // as Object): it starts selected so Del removes it.
                let fresh_cursor = match doc.shapes.as_slice() {
                    [s] if editing.is_none() && matches!(s.kind, ShapeKind::Cursor { .. }) => {
                        Some(s.id)
                    }
                    _ => None,
                };
                // The editor centres the image on the cursor's monitor and leaves room for
                // the docked bars under it; a remembered spot would land on the image or on
                // another monitor, so the editor always opens docked.
                o.bar_origin = None;
                doc.base_width = base.width;
                doc.base_height = base.height;
                o.doc = doc;
                o.annotate_meta = Some((mode, editing, source));
                o.layout_annotate(&base);
                let base = Arc::new(base);
                o.orig = Some(base.clone());
                o.opened = Some(base.clone());
                o.base = Some(base);
                // A fresh pointer starts selected so Del removes it; otherwise the tool used
                // last is ready.
                if let Some(id) = fresh_cursor {
                    o.auto_select_cursor(id);
                } else {
                    o.start_with_tool(o.last_tool);
                }
            }
        }
        o
    }

    /// Show all of the pre-captured image, centred on the monitor under the cursor.
    fn layout_annotate(&mut self, base: &Rgba) {
        self.crop = PxRect::new(0, 0, base.width as i32, base.height as i32);
        self.place_on_monitor(base);
        self.sel = Some(self.sel_from_crop());
    }

    /// Center `base` on the monitor under the cursor (scaled down to fit).
    fn place_on_monitor(&mut self, base: &Rgba) {
        let area = self
            .monitors
            .iter()
            .map(|(r, _)| *r)
            .find(|r| {
                r.contains(PxPoint {
                    x: self.cursor_local.0,
                    y: self.cursor_local.1,
                })
            })
            .unwrap_or(PxRect::new(0, 0, self.bounds.w, self.bounds.h));
        // Leave room for the toolbars below the image.
        let usable = PxRect::new(area.x, area.y, area.w, (area.h - 80).max(area.h / 2));
        let s = selection::fit_scale(
            base.width as f32,
            base.height as f32,
            (usable.w as f32, usable.h as f32),
            0.9,
        );
        let (w, h) = (
            (base.width as f32 * s).round().max(1.0),
            (base.height as f32 * s).round().max(1.0),
        );
        let (x, y) = selection::center_in(w, h, usable);
        self.scale = s;
        self.img_origin = (x.round(), y.round());
    }

    // ---------------------------------------------------------------- geometry helpers

    fn local_bounds(&self) -> PxRect {
        PxRect::new(0, 0, self.bounds.w, self.bounds.h)
    }

    /// Annotate mode: the canvas rect the crop occupies.
    fn sel_from_crop(&self) -> PxRect {
        let x0 = (self.img_origin.0 + self.crop.x as f32 * self.scale).round() as i32;
        let y0 = (self.img_origin.1 + self.crop.y as f32 * self.scale).round() as i32;
        let x1 = (self.img_origin.0 + self.crop.right() as f32 * self.scale).round() as i32;
        let y1 = (self.img_origin.1 + self.crop.bottom() as f32 * self.scale).round() as i32;
        PxRect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
    }

    /// Where the selection may go: the screen, or in Annotate mode the displayed image.
    fn sel_bounds(&self) -> PxRect {
        match (&self.orig, self.kind) {
            (Some(o), Kind::Annotate) => {
                let x0 = self.img_origin.0.round() as i32;
                let y0 = self.img_origin.1.round() as i32;
                PxRect::new(
                    x0,
                    y0,
                    ((o.width as f32 * self.scale).round() as i32).max(1),
                    ((o.height as f32 * self.scale).round() as i32).max(1),
                )
            }
            _ => self.local_bounds(),
        }
    }

    fn mapping(&self) -> Option<Mapping> {
        if matches!(self.kind, Kind::Annotate) {
            return Some(Mapping {
                origin: (
                    self.img_origin.0 + self.crop.x as f32 * self.scale,
                    self.img_origin.1 + self.crop.y as f32 * self.scale,
                ),
                scale: self.scale,
            });
        }
        self.sel.map(|s| Mapping {
            origin: (s.x as f32, s.y as f32),
            scale: self.scale,
        })
    }

    fn to_image(&self, p: (f32, f32)) -> PtF {
        let m = self.mapping().unwrap_or(Mapping {
            origin: (0.0, 0.0),
            scale: 1.0,
        });
        let (x, y) = m.to_image(p);
        PtF::new(x, y)
    }

    fn image_size(&self) -> (f32, f32) {
        (self.doc.base_width as f32, self.doc.base_height as f32)
    }

    fn clamp_image(&self, p: PtF) -> PtF {
        let (w, h) = self.image_size();
        PtF::new(p.x.clamp(0.0, w), p.y.clamp(0.0, h))
    }

    /// Screen points of `pt` per image px.
    fn img_pt(&self, ppp: f32) -> f32 {
        self.scale * self.view.zoom / ppp
    }

    /// `pt` screen points in image px (handle radii, tolerances).
    fn pt_to_img(&self, pt: f32, ppp: f32) -> f32 {
        pt / self.img_pt(ppp)
    }

    /// `pt` screen points in canvas px.
    fn pt_to_canvas(&self, pt: f32, ppp: f32) -> f32 {
        pt * ppp / self.view.zoom
    }

    /// Canvas rect -> screen rect in points.
    fn canvas_rect_pt(&self, r: PxRect, ppp: f32) -> Rect {
        let (x, y, w, h) = self
            .view
            .rect_to_screen((r.x as f32, r.y as f32, r.w as f32, r.h as f32));
        Rect::from_min_size(Pos2::new(x / ppp, y / ppp), Vec2::new(w / ppp, h / ppp))
    }

    /// Canvas rect -> screen px rect (for toolbar and chip placement).
    fn canvas_rect_screen(&self, r: PxRect) -> PxRect {
        let (x, y, w, h) = self
            .view
            .rect_to_screen((r.x as f32, r.y as f32, r.w as f32, r.h as f32));
        PxRect::new(
            x.round() as i32,
            y.round() as i32,
            w.round() as i32,
            h.round() as i32,
        )
    }

    /// Image px -> screen points mapping for painting.
    fn img_to_pt(&self, ppp: f32) -> Option<ImgToPt> {
        let m = self.mapping()?;
        let (x, y) = self.view.to_screen(m.origin);
        Some(ImgToPt {
            origin: Pos2::new(x / ppp, y / ppp),
            k: self.img_pt(ppp),
        })
    }

    fn sel_editable(&self) -> bool {
        true
    }

    /// A press outside the selection may start a new region (not in the editor, whose
    /// region is the image).
    fn can_start_region(&self) -> bool {
        !matches!(self.kind, Kind::Annotate)
    }

    /// Enter opens the capture in an Editor Window instead of copying it (screen overlay
    /// with a region, After Selecting a Region = Open Editor Window).
    fn enter_opens_window(&self) -> bool {
        self.after_region != stinkshot_core::config::AfterRegion::Annotate
            && !self.windowed
            && matches!(self.kind, Kind::Capture)
            && self.sel.is_some()
    }

    /// A canvas that can take another picture. Not while it is being saved (it closes
    /// when that is done): Add to Canvas then starts a new canvas instead.
    pub(crate) fn is_canvas(&self) -> bool {
        matches!(self.annotate_meta, Some(("canvas", ..)))
            && self.finishing.is_none()
            && !self.closed
    }

    pub(crate) fn add_picture(&mut self, img: Rgba) {
        // A save in progress has its own copy of the document: the picture waits for it
        // (`frame` places it) instead of landing in a state the save may replace.
        if self.finishing.is_some() {
            self.pending_pictures.push(img);
        } else {
            self.paste_image(img);
        }
    }

    fn annotating(&self) -> bool {
        matches!(self.kind, Kind::Capture | Kind::Annotate)
    }

    fn monitor_for(&self, r: PxRect) -> PxRect {
        let c = PxPoint {
            x: r.x + r.w / 2,
            y: r.y + r.h / 2,
        };
        self.monitors
            .iter()
            .map(|(m, _)| *m)
            .find(|m| m.contains(c))
            .unwrap_or(self.local_bounds())
    }

    /// The undocked origin to lay the bars out from this frame, or None to dock. A spot
    /// remembered from an earlier overlay is ignored while the selection is on another
    /// monitor. `sel` is in screen px.
    fn effective_bar_origin(&self, ppp: f32, sel: PxRect) -> Option<(f32, f32)> {
        let origin = self.bar_origin?;
        if !self.bar_from_memory {
            return Some(origin);
        }
        let mons: Vec<PxRect> = self.monitors.iter().map(|(m, _)| *m).collect();
        toolbar::remembered_applies(
            origin,
            (self.bar_sizes.0.x * ppp, self.bar_sizes.0.y * ppp),
            (self.bar_sizes.1.x * ppp, self.bar_sizes.1.y * ppp),
            8.0 * ppp,
            &mons,
            self.monitor_for(sel),
        )
        .then_some(origin)
    }

    /// Undocked toolbar placement for `origin`: (tool bar pos, action bar pos, monitor),
    /// screen px. Sizes are last frame's, in physical px.
    fn undocked_bars(
        &self,
        origin: (f32, f32),
        ppp: f32,
        sel: PxRect,
    ) -> ((f32, f32), (f32, f32), PxRect) {
        let mons: Vec<PxRect> = self.monitors.iter().map(|(m, _)| *m).collect();
        toolbar::undocked_layout(
            origin,
            (self.bar_sizes.0.x * ppp, self.bar_sizes.0.y * ppp),
            (self.bar_sizes.1.x * ppp, self.bar_sizes.1.y * ppp),
            8.0 * ppp,
            &mons,
            self.monitor_for(sel),
        )
    }

    fn monitor_at(&self, p: (i32, i32)) -> (PxRect, f32) {
        let pt = PxPoint { x: p.0, y: p.1 };
        self.monitors
            .iter()
            .find(|(m, _)| m.contains(pt))
            .copied()
            .unwrap_or((self.local_bounds(), 1.0))
    }

    fn effective_aspect(&self, shift: bool) -> Option<Ratio> {
        if shift { Some((1, 1)) } else { self.aspect }
    }

    fn measurer(&self) -> impl Fn(&str, f32, bool) -> (f32, f32) + 'static {
        let fonts = self.fonts.clone();
        move |t: &str, s: f32, b: bool| fonts.measure(t, s, b)
    }

    fn params(&self) -> ToolParams {
        ToolParams {
            style: Style {
                color: self.color,
                width: self.width,
                fill: None,
                shadow: true,
            },
            font_size: self.font_size,
            blur_radius: self.blur_radius,
            pixelate_block: self.pixelate_block,
            options: self.options,
        }
    }

    /// The single selected shape, if exactly one is selected.
    fn sel_one(&self) -> Option<ShapeId> {
        match self.selected.as_slice() {
            [id] => Some(*id),
            _ => None,
        }
    }

    fn select_only(&mut self, id: ShapeId) {
        self.selected = vec![id];
    }

    /// Keep the doc's base size in step with the selection (or the crop).
    fn sync_doc_size(&mut self) {
        match self.kind {
            Kind::Annotate => {
                self.doc.base_width = self.crop.w.max(1) as u32;
                self.doc.base_height = self.crop.h.max(1) as u32;
            }
            _ => {
                if let Some(sel) = self.sel {
                    self.doc.base_width = sel.w.max(1) as u32;
                    self.doc.base_height = sel.h.max(1) as u32;
                }
            }
        }
    }

    /// Change the selection rect (canvas px). Annotations keep their place on the picture:
    /// when the region's origin moves they are re-based onto the new top-left (history too).
    /// In Annotate mode the rect becomes a crop of the image (inside it).
    fn set_sel(&mut self, new: PxRect) {
        let old = self.sel;
        if matches!(self.kind, Kind::Annotate) {
            let Some(orig) = self.orig.clone() else {
                self.sel = Some(new);
                return;
            };
            let to_img = |v: i32, o: f32| ((v as f32 - o) / self.scale).round() as i32;
            let (w, h) = (orig.width as i32, orig.height as i32);
            let x0 = to_img(new.x, self.img_origin.0).clamp(0, w - 1);
            let y0 = to_img(new.y, self.img_origin.1).clamp(0, h - 1);
            let x1 = to_img(new.right(), self.img_origin.0).clamp(x0 + 1, w);
            let y1 = to_img(new.bottom(), self.img_origin.1).clamp(y0 + 1, h);
            self.set_crop(PxRect::new(x0, y0, x1 - x0, y1 - y0));
            return;
        }
        if let Some(o) = old
            && (o.x, o.y) != (new.x, new.y)
        {
            self.rebase((o.x - new.x) as f32, (o.y - new.y) as f32);
        }
        self.doc.base_width = new.w.max(1) as u32;
        self.doc.base_height = new.h.max(1) as u32;
        if old != Some(new) {
            self.base = None;
            self.clear_render_cache();
        }
        self.sel = Some(new);
    }

    /// The selection after a handle drag that began at `start_sel` showing `start_crop`.
    /// In Annotate mode only the edges that moved are converted to image px: at a display
    /// scale below 1 a round trip through canvas px would shift the others.
    fn set_sel_resized(&mut self, new: PxRect, start_sel: PxRect, start_crop: PxRect) {
        match (&self.orig, self.kind) {
            (Some(o), Kind::Annotate) => {
                let size = (o.width as i32, o.height as i32);
                let crop = crop_for_resize(
                    new,
                    start_sel,
                    start_crop,
                    self.img_origin,
                    self.scale,
                    size,
                );
                self.set_crop(crop);
            }
            _ => self.set_sel(new),
        }
    }

    /// Annotate mode: set the crop (image px, inside the image) and place the selection on
    /// it. Annotations keep their place on the picture.
    fn set_crop(&mut self, crop: PxRect) {
        if let Some(o) = self.orig.as_ref() {
            debug_assert!(crop.x >= 0 && crop.y >= 0);
            debug_assert!(crop.right() <= o.width as i32 && crop.bottom() <= o.height as i32);
        }
        if crop != self.crop {
            let (dx, dy) = ((self.crop.x - crop.x) as f32, (self.crop.y - crop.y) as f32);
            if dx != 0.0 || dy != 0.0 {
                self.rebase(dx, dy);
            }
            self.crop = crop;
            self.base = None;
            self.clear_render_cache();
        }
        self.sel = Some(self.sel_from_crop());
        self.sync_doc_size();
    }

    /// The region or crop origin moved by (-dx, -dy): move every shape by (dx, dy) so it
    /// keeps its place on the picture, in the document, its history, the text being typed
    /// (its pre-edit document) and the shape clipboard.
    fn rebase(&mut self, dx: f32, dy: f32) {
        shapes::translate_all(&mut self.doc, dx, dy);
        self.undo.map_docs(|d| shapes::translate_all(d, dx, dy));
        if let Some(e) = self.edit.as_mut() {
            shapes::translate_all(&mut e.pre, dx, dy);
            e.patch = None;
        }
        shapes::translate_shapes(&mut self.clipboard, dx, dy);
        self.ruler = None;
    }

    /// Annotate mode: the whole image as a crop bounds rect (image px).
    fn image_bounds(&self) -> Option<PxRect> {
        self.orig
            .as_ref()
            .map(|o| PxRect::new(0, 0, o.width as i32, o.height as i32))
    }

    fn clear_render_cache(&mut self) {
        self.rendered_tex = None;
        self.rendered_doc = None;
        self.submitted = None;
    }

    /// Unannotated pixels of the selection.
    fn ensure_base(&mut self) -> Arc<Rgba> {
        self.combine_regions();
        if let Some(b) = &self.base {
            return b.clone();
        }
        let b = match (&self.orig, self.kind) {
            (Some(o), Kind::Annotate) => {
                if self.crop == PxRect::new(0, 0, o.width as i32, o.height as i32) {
                    o.clone()
                } else {
                    Arc::new(o.crop(self.crop))
                }
            }
            _ => {
                let sel = self.sel.unwrap_or(self.local_bounds());
                Arc::new(self.frozen_image.crop(sel))
            }
        };
        self.base = Some(b.clone());
        b
    }

    fn has_pictures(&self) -> bool {
        self.doc.shapes.iter().any(is_picture)
    }

    /// What the picture shows before annotations: the base with the pasted pictures drawn
    /// on it (a canvas is a blank base plus pictures). Color sampling and edge snapping look
    /// at this. The same `Arc` comes back until the base or a picture changes.
    fn content_image(&mut self) -> Arc<Rgba> {
        let last = self.content.take();
        let (img, drawn) = self.draw_shapes(last, is_picture);
        self.content = drawn;
        img.unwrap_or_else(|| self.ensure_base())
    }

    /// The picture with only the words that show: `content_image` with blurred, pixelated,
    /// redacted and covered areas hidden. Everything that reads text or codes looks at this.
    fn readable_image(&mut self) -> Arc<Rgba> {
        let last = self.readable.take();
        let (img, drawn) = self.draw_shapes(last, changes_words);
        self.readable = drawn;
        // Never fall back to the pixels the annotations hide.
        img.unwrap_or_else(|| {
            let (w, h) = self.image_size();
            Arc::new(Rgba::filled(w as u32, h as u32, [255; 4]))
        })
    }

    /// `img` came from `readable_image` and nothing it shows has changed since.
    fn still_readable(&self, img: &Arc<Rgba>) -> bool {
        if !self.doc.shapes.iter().any(changes_words) {
            return self.base.as_ref().is_some_and(|b| Arc::ptr_eq(b, img));
        }
        self.readable.as_ref().is_some_and(|d| {
            Arc::ptr_eq(&d.img, img) && d.is_current(self.base.as_ref(), &self.doc, changes_words)
        })
    }

    /// The base with the `kept` shapes drawn on it, and what to pass as `last` next time.
    /// None when drawing failed.
    fn draw_shapes(
        &mut self,
        last: Option<Drawn>,
        kept: fn(&Shape) -> bool,
    ) -> (Option<Arc<Rgba>>, Option<Drawn>) {
        let base = self.ensure_base();
        if !self.doc.shapes.iter().any(kept) {
            return (Some(base), None);
        }
        if let Some(d) = last.filter(|d| d.is_current(Some(&base), &self.doc, kept)) {
            return (Some(d.img.clone()), Some(d));
        }
        let mut doc = self.doc.clone();
        doc.shapes.retain(kept);
        doc.base_width = base.width;
        doc.base_height = base.height;
        let Some(img) = render::flatten(&base, &doc, &self.fonts).map(Arc::new) else {
            return (None, None);
        };
        let drawn = Drawn {
            base,
            shapes: doc.shapes,
            img: img.clone(),
        };
        (Some(img), Some(drawn))
    }

    /// The `content_image` made last, while it still matches the base and the pictures.
    fn content_cached(&self) -> Option<&Arc<Rgba>> {
        self.content
            .as_ref()
            .filter(|d| d.is_current(self.base.as_ref(), &self.doc, is_picture))
            .map(|d| &d.img)
    }

    /// `sample_at` with the pasted pictures counted in.
    fn sample_picture(&mut self, p: (f32, f32)) -> [u8; 3] {
        if self.annotating() && self.sel.is_some() && self.has_pictures() {
            self.content_image();
        }
        self.sample_at(p)
    }

    /// Color under canvas point `p` for the eyedropper and the loupe: the captured image
    /// (in the editor the picture itself, elsewhere the frozen screen), or a pasted
    /// picture over it once `content_image` has been made for the current pictures.
    fn sample_at(&self, p: (f32, f32)) -> [u8; 3] {
        if let Some(img) = self.content_cached() {
            let ip = self.to_image(p);
            let (x, y) = (ip.x.floor() as i32, ip.y.floor() as i32);
            if x >= 0 && y >= 0 && x < img.width as i32 && y < img.height as i32 {
                return paint::sample(img, x, y);
            }
        }
        if let (Kind::Annotate, Some(orig)) = (self.kind, &self.orig) {
            let ix = ((p.0 - self.img_origin.0) / self.scale).floor() as i32;
            let iy = ((p.1 - self.img_origin.1) / self.scale).floor() as i32;
            if ix >= 0 && iy >= 0 && ix < orig.width as i32 && iy < orig.height as i32 {
                return paint::sample(orig, ix, iy);
            }
        }
        paint::sample(&self.frozen_image, p.0.floor() as i32, p.1.floor() as i32)
    }

    fn source_info(&self, local: PxRect) -> SourceInfo {
        let v = hover::local_to_virtual(local, self.bounds);
        let c = PxPoint {
            x: v.x + v.w / 2,
            y: v.y + v.h / 2,
        };
        // What is visible at the centre: our own History/Settings window is not a source,
        // an untitled popup reports the window it belongs over.
        let top = occlusion::top_layer_at(&self.layers, c).map(|i| self.layers[i]);
        if top.is_some_and(|l| l.own) {
            return SourceInfo::default();
        }
        top.and_then(|l| self.windows.iter().find(|w| w.hwnd == l.hwnd))
            .or_else(|| windows_enum::window_at(&self.windows, c))
            .map(|w| SourceInfo {
                app: w.process.clone(),
                window_title: w.title.clone(),
                scale: None,
            })
            .unwrap_or_default()
    }

    // ---------------------------------------------------------------- init

    fn init_once(&mut self, ctx: &Context) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        crate::timing::point(format_args!(
            "overlay: first frame, {:.1} ms after Overlay::new",
            self.opened_at.elapsed().as_secs_f64() * 1000.0
        ));
        self.renderer = Some(Renderer::new(ctx));
        self.frozen_tex = Some(TiledTexture::upload_prepared(
            ctx,
            "ov-frozen",
            self.frozen_prep.take(),
            &self.frozen_image,
            true,
        ));
        let base_prep = self.base_prep.take();
        if matches!(self.kind, Kind::Annotate)
            && let Some(b) = &self.orig
        {
            self.base_tex = Some(TiledTexture::upload_prepared(
                ctx, "ov-base", base_prep, b, false,
            ));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        crate::timing::point(format_args!("overlay: textures uploaded"));
    }

    // ---------------------------------------------------------------- input reading

    fn read_input(&self, ctx: &Context, ppp: f32) -> Input {
        let over_ui = ctx.is_pointer_over_egui();
        let view = self.view;
        ctx.input(|i| {
            let spos = i.pointer.latest_pos().map(|p| (p.x * ppp, p.y * ppp));
            let ctrl = i.modifiers.command;
            let mut wheel = Vec2::ZERO;
            for e in &i.events {
                if let Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    ..
                } = e
                    && !modifiers.command
                {
                    let k = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => 400.0,
                    };
                    wheel += *delta * k;
                }
            }
            Input {
                pos: spos.map(|s| view.to_canvas(s)),
                spos,
                pressed: i.pointer.primary_pressed(),
                down: i.pointer.primary_down(),
                released: i.pointer.primary_released(),
                middle_pressed: i.pointer.button_pressed(egui::PointerButton::Middle),
                middle_down: i.pointer.button_down(egui::PointerButton::Middle),
                shift: i.modifiers.shift,
                alt: i.modifiers.alt,
                space: i.key_down(Key::Space),
                wheel,
                zoom: if ctrl { i.zoom_delta() } else { 1.0 },
                over_ui,
                double_click: i
                    .pointer
                    .button_double_clicked(egui::PointerButton::Primary),
            }
        })
    }

    fn read_keys(ctx: &Context) -> Keys {
        // egui zooms the whole UI on Ctrl+= / Ctrl+- / Ctrl+0 at the end of the frame; the
        // editor uses them for its own zoom, so take them first.
        let (zoom_in, zoom_out, zoom_fit) = ctx.input_mut(|i| {
            use egui::{KeyboardShortcut, Modifiers};
            let mut take = |k: Key| {
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, k))
                    | i.consume_shortcut(&KeyboardShortcut::new(
                        Modifiers::COMMAND | Modifiers::SHIFT,
                        k,
                    ))
            };
            let zin = take(Key::Equals) | take(Key::Plus);
            let zout = take(Key::Minus);
            let fit = take(keys::ZOOM_FIT.key);
            (zin, zout, fit)
        });
        ctx.input(|i| {
            let cmd = i.modifiers.command;
            let plain = !cmd && !i.modifiers.alt;
            let mut k = Keys {
                shift: i.modifiers.shift,
                ctrl: cmd,
                ..Keys::default()
            };
            // Holding either must not go on to cancel, or to finish what the press started.
            k.esc = pressed_once(i, Key::Escape);
            k.enter = pressed_once(i, Key::Enter) && !cmd;
            k.copy_event = i.events.iter().any(|e| matches!(e, Event::Copy));
            // egui-winit turns Ctrl+V into a paste of whatever the clipboard holds (text or
            // an image) instead of a key press.
            k.paste = i.events.iter().any(|e| {
                matches!(e, Event::Paste(_) | Event::PasteImage(_))
                    || matches!(e, Event::Key { key: Key::V, pressed: true, modifiers, .. } if modifiers.command)
            });
            k.duplicate = keys::DUPLICATE.pressed(i);
            k.save = keys::SAVE.pressed(i);
            k.save_shift = i.modifiers.shift;
            k.pin = keys::PIN.pressed(i) && !i.modifiers.shift;
            k.print = stinkshot_platform::print::SUPPORTED
                && keys::PIN.pressed(i) && i.modifiers.shift;
            k.text = keys::COPY_TEXT.pressed(i);
            k.smart = keys::FIND_SENSITIVE.pressed(i);
            k.undo = keys::UNDO.pressed(i) && !i.modifiers.shift;
            k.redo = keys::REDO.pressed(i)
                || (cmd && i.modifiers.shift && i.key_pressed(keys::UNDO.key));
            k.delete = i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace);
            k.help = keys::HELP.pressed(i)
                || i.events
                    .iter()
                    .any(|e| matches!(e, Event::Text(t) if t == keys::HELP_CHAR));
            k.bold = keys::BOLD.pressed(i);
            k.zoom_step = i32::from(zoom_in) - i32::from(zoom_out);
            k.zoom_fit = zoom_fit;
            k.zoom_actual = keys::ZOOM_ACTUAL.pressed(i);
            if cmd && !i.modifiers.alt {
                // Page Up and Page Down too: many keyboard layouts have no bracket keys.
                let any = |keys: [Key; 3]| keys.into_iter().any(|key| i.key_pressed(key));
                let fwd = any([Key::CloseBracket, Key::CloseCurlyBracket, Key::PageUp]);
                let back = any([Key::OpenBracket, Key::OpenCurlyBracket, Key::PageDown]);
                let far = if i.modifiers.shift { 2 } else { 1 };
                k.order = if fwd {
                    far
                } else if back {
                    -far
                } else {
                    0
                };
            }
            if plain {
                k.hex = keys::COPY_COLOR.pressed(i);
                k.eyedropper = keys::EYEDROPPER.pressed(i);
                k.scan = keys::SCAN.pressed(i);
                k.beautify = keys::BEAUTIFY.pressed(i);
                k.tab = i.key_pressed(Key::Tab) && !i.modifiers.shift;
                for (tool, key) in keys::TOOL_KEYS {
                    if i.key_pressed(key) {
                        k.tool = Some(tool);
                    }
                }
                for (idx, key) in keys::PALETTE_KEYS.iter().enumerate() {
                    if i.key_pressed(*key) {
                        k.palette = Some(idx);
                    }
                }
                if i.key_pressed(Key::OpenBracket) {
                    k.bracket -= 1;
                }
                if i.key_pressed(Key::CloseBracket) {
                    k.bracket += 1;
                }
            }
            if i.key_pressed(Key::ArrowLeft) {
                k.arrows.0 -= 1;
            }
            if i.key_pressed(Key::ArrowRight) {
                k.arrows.0 += 1;
            }
            if i.key_pressed(Key::ArrowUp) {
                k.arrows.1 -= 1;
            }
            if i.key_pressed(Key::ArrowDown) {
                k.arrows.1 += 1;
            }
            k
        })
    }

    // ---------------------------------------------------------------- keyboard

    fn handle_keys(&mut self, ctx: &Context, shared: &mut Shared, k: &Keys) {
        // Text editing owns the keyboard (handled in `text_keys`).
        if self.edit.is_some() {
            return;
        }
        if self.exact_open {
            return;
        }
        if k.help {
            self.help_open = !self.help_open;
            self.help_scroll = 0.0;
            return;
        }
        if self.help_open {
            // The cheat sheet is modal for the keyboard: Esc (or F1 / ?) closes it.
            if k.esc {
                self.help_open = false;
            }
            return;
        }
        if k.hex {
            self.copy_hex(shared);
        }

        if self.select_text_keys(ctx, k) {
            return;
        }
        if k.esc {
            self.on_escape(shared);
            return;
        }
        if self.picker_mode() {
            if k.tab {
                self.cycle_picker_format(shared);
            }
            if (k.enter || k.copy_event)
                && let Some(p) = self.last_pointer
            {
                let c = self.sample_at(p);
                self.pick_and_close(shared, c);
            }
            return;
        }
        // Find Sensitive Info decides Enter and Ctrl+C first (they must not copy the
        // findings in the clear).
        if (k.enter || k.copy_event) && self.smart_key(shared, k.enter) {
            return;
        }
        // Ctrl+C with shapes selected copies the shapes (inside the editor only); Enter
        // always copies the image.
        // The automatically selected pointer does not count: Ctrl+C still copies the image.
        if k.copy_event
            && !k.enter
            && self.annotating()
            && !self.selected.is_empty()
            && !self.cursor_auto_selected()
        {
            self.copy_shapes();
            return;
        }
        if k.enter && !k.copy_event && !self.ocr_mode && self.enter_opens_window() {
            self.open_in_window(shared);
            return;
        }
        if k.enter || k.copy_event {
            match self.kind {
                Kind::Select(_) => {
                    let r = self.sel.or(self.hover);
                    if let Some(r) = r {
                        self.accept_region(r, shared);
                    }
                }
                _ => {
                    if self.sel.is_some() {
                        let action = if self.ocr_mode {
                            FinishAction::CopyText
                        } else {
                            FinishAction::Copy
                        };
                        self.finish(ctx, shared, action);
                    } else if let Some(h) = self.hover {
                        self.accept_region(h, shared);
                    }
                }
            }
            return;
        }
        if self.sel.is_some() {
            if k.zoom_step != 0 {
                let f = if k.zoom_step > 0 {
                    view::STEP
                } else {
                    1.0 / view::STEP
                };
                let anchor = self.zoom_anchor();
                self.set_view(view::zoom_by(self.view, anchor, f, self.scale));
            }
            if k.zoom_fit {
                self.set_view(View::IDENTITY);
            }
            if k.zoom_actual {
                let anchor = self.zoom_anchor();
                self.set_view(view::actual_size(self.view, anchor, self.scale));
            }
        }
        // Not in the middle of a pointer gesture: its undo snapshot was taken at the press.
        if self.annotating() && self.sel.is_some() && self.edit_keys_allowed() {
            if k.save {
                let action = crate::edit_save::save_shortcut(self.editing_item(), k.save_shift);
                self.finish(ctx, shared, action);
                return;
            }
            if k.pin {
                self.finish(ctx, shared, FinishAction::Pin);
                return;
            }
            if k.print {
                self.finish(ctx, shared, FinishAction::Print);
                return;
            }
            if k.text {
                self.finish(ctx, shared, FinishAction::CopyText);
                return;
            }
            if k.smart {
                self.scan = None;
                if self.beautify_open {
                    self.close_beautify(shared);
                }
                self.toggle_smart_redact(ctx, shared);
            }
            if k.scan {
                self.toggle_scan(ctx, shared);
            }
            if k.beautify {
                self.toggle_beautify(shared);
            }
            if k.undo {
                self.do_undo();
            }
            if k.redo {
                self.do_redo();
            }
            if k.delete {
                self.delete_selected();
            }
            if k.paste {
                self.paste_shapes(ctx.pixels_per_point());
            }
            if k.duplicate {
                self.duplicate_selected(ctx.pixels_per_point());
            }
            if k.order != 0 {
                self.reorder(k.order);
            }
            if k.bold {
                self.toggle_bold();
            }
            if k.eyedropper {
                self.toggle_eyedropper();
            }
            if let Some(t) = k.tool {
                self.pick_tool(t);
            }
            if let Some(idx) = k.palette
                && let Some(c) = self.palette.get(idx).copied()
            {
                self.set_color(c);
            }
            if k.bracket != 0 {
                self.bump_size(k.bracket as f32);
            }
        }

        // Arrows: nudge the selected shapes, otherwise the selection rectangle.
        if k.arrows != (0, 0) && self.sel.is_some() && matches!(self.drag, Drag::None) {
            let (dx, dy) = k.arrows;
            let step = if k.shift { 10 } else { 1 };
            if self.annotating() && !self.selected.is_empty() && !self.cursor_auto_selected() {
                // One screen px per press, whatever the zoom.
                let k_img = 1.0 / (self.scale * self.view.zoom).max(0.01);
                self.nudge_selected(
                    dx as f32 * step as f32 * k_img,
                    dy as f32 * step as f32 * k_img,
                );
            } else if self.sel_editable() {
                // The region: Arrows move it, Shift+Arrows resize it, Ctrl takes 10 px steps.
                let s = if k.ctrl { 10 } else { 1 };
                let nudge = |r: PxRect, b: PxRect| {
                    if k.shift {
                        selection::grow_rect(r, dx * s, dy * s, b)
                    } else {
                        selection::move_rect(r, dx * s, dy * s, b)
                    }
                };
                if matches!(self.kind, Kind::Annotate)
                    && let Some(img) = self.image_bounds()
                {
                    // The crop moves by whole image px (a move keeps its size).
                    self.set_crop(nudge(self.crop, img));
                } else {
                    let sel = self.sel.unwrap_or_default();
                    let new = nudge(sel, self.sel_bounds());
                    self.set_sel(new);
                }
            }
        } else if k.arrows != (0, 0) && self.sel.is_none() && matches!(self.drag, Drag::None) {
            // Keyboard-only selection: arrows with nothing selected start from the hover
            // highlight (else a centred box on the pointer's monitor); arrows then move it,
            // Shift+Arrows resize it and Enter confirms.
            let start = self.hover.unwrap_or_else(|| {
                let mon = match self.last_screen {
                    Some((x, y)) => self.monitor_for(PxRect::new(x as i32, y as i32, 1, 1)),
                    None => self
                        .monitors
                        .first()
                        .map(|(m, _)| *m)
                        .unwrap_or(self.local_bounds()),
                };
                selection::keyboard_start(mon)
            });
            if matches!(self.kind, Kind::Select(_)) {
                self.set_sel(selection::clamp_rect(start, self.local_bounds()));
            } else {
                self.accept_region_from(start, shared, true);
            }
        }
    }

    /// Edit shortcuts (undo, delete, duplicate, colors, tools, save...) wait while a
    /// pointer gesture is in progress.
    fn edit_keys_allowed(&self) -> bool {
        matches!(self.drag, Drag::None | Drag::Ignore)
    }

    /// Arrow keys: move the selected shapes by (`dx`, `dy`) image px. Consecutive nudges
    /// of the same selection share one undo entry.
    fn nudge_selected(&mut self, dx: f32, dy: f32) {
        let pre = self.doc.clone();
        for id in self.selected.clone() {
            if let Some(s) = self.doc.get_mut(id) {
                shapes::translate(&mut s.kind, dx, dy);
            }
        }
        if self.doc == pre {
            return;
        }
        // A covering text now sits on other pixels.
        self.resample_covers(&self.selected.clone());
        self.push_run(RunKind::Move, &pre);
    }

    /// Record a change made by a key that repeats while held: the first one makes an undo
    /// entry from `pre`, the ones right after it join that entry.
    fn push_run(&mut self, kind: RunKind, pre: &Doc) {
        let continues = self.key_run.as_ref().is_some_and(|r| {
            r.kind == kind
                && r.ids == self.selected
                && r.doc == *pre
                && r.generation == self.undo.generation()
        });
        if !continues {
            self.undo.push(pre);
        }
        self.key_run = Some(KeyRun {
            kind,
            ids: self.selected.clone(),
            doc: self.doc.clone(),
            generation: self.undo.generation(),
        });
    }

    /// Screen px point zoom keys zoom around: the pointer if it is on screen, else the
    /// selection centre.
    fn zoom_anchor(&self) -> (f32, f32) {
        if let Some(p) = self.last_screen {
            return p;
        }
        let s = self
            .sel
            .map(|s| self.canvas_rect_screen(s))
            .unwrap_or_default();
        ((s.x + s.w / 2) as f32, (s.y + s.h / 2) as f32)
    }

    /// Apply a new view, keeping the selection on screen.
    fn set_view(&mut self, v: View) {
        let v = match self.sel {
            Some(s) if !v.is_identity() => {
                let mon = self.monitor_for(self.canvas_rect_screen(s));
                view::clamp_pan(
                    v,
                    (s.x as f32, s.y as f32, s.w as f32, s.h as f32),
                    (mon.x as f32, mon.y as f32, mon.w as f32, mon.h as f32),
                    64.0,
                )
            }
            _ => v,
        };
        self.view = v;
    }

    /// Abort the pointer gesture in progress, undoing any live edit. False when there was
    /// none.
    fn abort_drag(&mut self) -> bool {
        if matches!(self.drag, Drag::None | Drag::Ignore) {
            return false;
        }
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::MoveShapes { pre, .. } | Drag::ResizeShape { pre, .. } => {
                self.doc = pre;
                self.release_live();
            }
            Drag::ResizeSel {
                start_sel,
                start_crop,
                ..
            } => self.set_sel_resized(start_sel, start_sel, start_crop),
            Drag::MoveSel { start_sel, .. } => self.set_sel(start_sel),
            Drag::Marquee { before, .. } => self.selected = before,
            _ => {}
        }
        self.cancel_add();
        self.guides.clear();
        true
    }

    fn on_escape(&mut self, shared: &mut Shared) {
        if self.abort_drag() {
            return;
        }
        if self.help_open {
            self.help_open = false;
            return;
        }
        if self.picking {
            self.picking = false;
            return;
        }
        if self.smart.take().is_some() {
            return;
        }
        if self.scan.take().is_some() {
            return;
        }
        if self.beautify_open {
            self.close_beautify(shared);
            return;
        }
        if self.popup.is_some() {
            self.popup = None;
            return;
        }
        if std::mem::take(&mut self.cutting) {
            return;
        }
        if self.magnifier_source.take().is_some() {
            return;
        }
        // Esc does what it did before the pointer was selected for the user.
        if self.cursor_auto_selected() {
            self.selected.clear();
            self.forget_cursor_auto();
        }
        if self.annotating() && (!self.selected.is_empty() || self.tool != Tool::Select) {
            self.selected.clear();
            self.set_tool(Tool::Select);
            return;
        }
        if self.remove_active_region() {
            return;
        }
        if self.discard_confirmed(Discard::Cancel) {
            self.cancel(shared);
        }
    }

    /// Unsaved annotations are dropped only by a second press of the same thing: true when
    /// there are none, or when this is that second press. Otherwise the hint bar asks for it.
    fn discard_confirmed(&mut self, what: Discard) -> bool {
        let now = Instant::now();
        let armed = self.armed_discard().filter(|a| a.what == what);
        if !esc_needs_confirm(self.has_unsaved_edits(), armed.map(|a| a.at), now) {
            return true;
        }
        self.discard_armed = Some(Armed {
            what,
            at: now,
            generation: self.undo.generation(),
        });
        false
    }

    /// The first press, while a second one still counts.
    fn armed_discard(&self) -> Option<&Armed> {
        self.discard_armed
            .as_ref()
            .filter(|a| a.at.elapsed() < DISCARD_WINDOW && a.generation == self.undo.generation())
    }

    /// The Cancel button: like Esc, unsaved annotations are not dropped on one click (a
    /// second click within the window discards; an Editor Window asks).
    pub(super) fn cancel_clicked(&mut self, shared: &mut Shared) {
        // Text still being typed is an annotation too.
        self.commit_text();
        if self.windowed && self.has_unsaved_edits() {
            self.ask_discard = true;
        } else if self.discard_confirmed(Discard::Cancel) {
            self.cancel(shared);
        }
    }

    /// Re-editing a history item (Save writes back to it).
    fn editing_item(&self) -> bool {
        matches!(self.annotate_meta, Some((_, Some(_), _)))
    }

    /// Annotations the user drew or changed in this session (lost on cancel).
    pub fn has_unsaved_edits(&self) -> bool {
        if !self.annotating() {
            return false;
        }
        match &self.clean {
            Some(c) => self.unsaved_capture || !self.shows(c),
            None => {
                self.picture_replaced() || (!self.doc.shapes.is_empty() && self.undo.can_undo())
            }
        }
    }

    /// The editor shows exactly what it did at `then`.
    fn shows(&self, then: &Shown) -> bool {
        then.same_picture(self.orig.as_ref()) && then.crop == self.crop && then.doc == self.doc
    }

    fn shown(&self) -> Shown {
        Shown {
            doc: self.doc.clone(),
            crop: self.crop,
            picture: self.orig.clone(),
        }
    }

    /// The picture is not the one the editor opened with (rotated, resized, ...).
    fn picture_replaced(&self) -> bool {
        match (&self.orig, &self.opened) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// What differs from the history item being re-edited.
    fn changed(&self) -> Changed {
        // Another crop or another picture: not the item's any more.
        let other = match &self.clean {
            Some(c) => c.crop != self.crop || !c.same_picture(self.orig.as_ref()),
            None => self.picture_replaced() || self.image_bounds().is_some_and(|b| b != self.crop),
        };
        let edited = match &self.clean {
            Some(c) => c.doc != self.doc,
            None => self.undo.can_undo(),
        };
        if other {
            Changed::Crop
        } else if edited {
            Changed::Annotations
        } else {
            Changed::Nothing
        }
    }

    /// The state an Editor Window compares against before asking to discard.
    pub(crate) fn mark_clean(&mut self) {
        self.sync_doc_size();
        let now = self.shown();
        self.clean_before = self.clean.replace(now);
    }

    /// The save that `mark_clean` counted on did not work: its changes are unsaved again.
    fn save_failed(&mut self) {
        if let Some(c) = self.clean_before.take() {
            self.clean = Some(c);
        }
    }

    fn cancel(&mut self, shared: &mut Shared) {
        // Beautify choices and the last tool are remembered even when the capture is dropped.
        self.persist_beautify(shared);
        self.persist_last_tool(shared);
        shared.outbox.push(Command::Cancelled);
        self.closed = true;
    }

    /// C: copy the color under the cursor in the picker's format (hex by default).
    /// Feedback stays inside the overlay (loupe plate, or the hint bar when the loupe is
    /// hidden) instead of a toast.
    fn copy_hex(&mut self, shared: &mut Shared) {
        let Some(p) = self.last_pointer else { return };
        let c = self.sample_picture(p);
        self.copy_color(shared, c);
    }

    /// Copied-color feedback text while it is fresh.
    fn hex_flash_text(&self) -> Option<(String, bool)> {
        let f = self.hex_flash.as_ref()?;
        if f.at.elapsed() >= HEX_FLASH {
            return None;
        }
        Some(if f.ok {
            (tr!("overlay.notice.copied_hex", hex = f.hex), true)
        } else {
            (tr!("overlay.notice.clipboard_busy_c").to_string(), false)
        })
    }

    /// Show `text` in the hint bar for a few seconds.
    fn flash_notice(&mut self, text: &str) {
        self.notice = Some(Notice {
            text: text.to_string(),
            until: Some(Instant::now() + NOTICE_SECS),
        });
    }

    /// The current hint-bar notice, if still due.
    fn notice_text(&self) -> Option<&str> {
        let n = self.notice.as_ref()?;
        let live = match n.until {
            Some(t) => Instant::now() < t,
            None => self.sel.is_none(),
        };
        live.then_some(n.text.as_str())
    }

    /// The window is up and visible (uncloaked after its first frames).
    pub fn revealed(&self) -> bool {
        self.window.is_some() && self.reveal.is_none()
    }

    /// Take over from the quick overlay shown during a cold start
    /// (`stinkshot_platform::quick_overlay`): Esc there cancels, a drag still in progress
    /// continues here, a finished drag becomes the selection, a plain click takes the window
    /// under it.
    pub fn take_quick_input(
        &mut self,
        inp: stinkshot_platform::quick_overlay::QuickInput,
        shared: &mut Shared,
    ) {
        if inp.cancelled {
            self.cancel(shared);
            return;
        }
        if self.sel.is_some() || !matches!(self.drag, Drag::None) {
            return;
        }
        if let (false, Some(click)) = (inp.down, inp.clicked) {
            // The quick overlay highlighted the whole window under the cursor; a click there
            // takes that window, as a click on the hover target does here.
            let hit = hover::hover_target(&self.layers, click)
                .and_then(|t| hover::virtual_to_local(t.frame, self.bounds));
            if let Some(r) = hit.filter(|r| r.w >= 1 && r.h >= 1) {
                self.accept_region(r, shared);
            }
            return;
        }
        let end = if inp.down { inp.cursor } else { inp.release };
        let (Some(press), Some(cursor)) = (inp.press, end) else {
            return;
        };
        let local = |p: PxPoint| ((p.x - self.bounds.x) as f32, (p.y - self.bounds.y) as f32);
        let (start, cur) = (local(press), local(cursor));
        let moved = (start.0 - cur.0).abs().max((start.1 - cur.1).abs()) >= CLICK_SLOP_PT;
        if inp.down {
            self.hover = None;
            self.drag = Drag::Selecting {
                anchor: start,
                start,
                cur,
                moved,
            };
        } else if moved {
            let r = selection::drag_rect(
                self.edge_at(start, (0.0, 0.0)),
                self.edge_at(cur, (0.0, 0.0)),
                self.local_bounds(),
                self.effective_aspect(false),
            );
            if r.w >= 1 && r.h >= 1 {
                self.accept_region(r, shared);
            }
        }
    }

    /// The Record or Scrolling global hotkey while this overlay is open: with one region
    /// selected it does what the action bar's button does. False when it does not apply.
    pub fn region_hotkey(&mut self, purpose: RegionPurpose) -> bool {
        let applies = self.region_actions() && self.sel.is_some() && self.finishing.is_none();
        if applies {
            self.pending_region_to = Some(purpose);
        }
        applies
    }

    /// Nothing has happened in this overlay yet (no selection, no gesture, no edits): it can
    /// be dropped without losing anything.
    pub fn is_untouched(&self) -> bool {
        matches!(self.kind, Kind::Capture)
            && self.sel.is_none()
            && matches!(self.drag, Drag::None)
            && self.doc.shapes.is_empty()
    }

    /// The editor color memory to save: (global color, global width, per-tool styles,
    /// recent colors).
    fn tool_style_config(&self) -> std::collections::BTreeMap<String, ToolStyle> {
        self.tool_styles
            .iter()
            .map(|(t, (c, w))| {
                (
                    t.config_key().to_string(),
                    ToolStyle {
                        color: to_hex_color(*c),
                        width: *w,
                    },
                )
            })
            .collect()
    }
}

// ------------------------------------------------------------------------------------
// The remaining impl blocks live next to the code they belong to.
// ------------------------------------------------------------------------------------

mod frame;
mod ops;
mod pointer;

impl Surface for Overlay {
    fn title(&self) -> String {
        "StinkShot.Overlay".into()
    }

    fn viewport_builder(&self, _shared: &Shared) -> egui::ViewportBuilder {
        // Created hidden, at its final physical rect: winit creates the window on the primary
        // monitor and egui converts points with that monitor's scale, so dividing by it lands
        // on the physical px. It used to be created visible with physical px as points, which
        // showed an oversized window (8000x2700 for a 6400x2160 desktop at 125 %) until
        // `on_created` resized it, and the tool-window restyle then hid and re-showed it.
        // `prepare_window` styles the hidden window and shows it.
        let s = self.create_scale;
        egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(false)
            .with_taskbar(false)
            .with_has_shadow(false)
            .with_always_on_top()
            .with_active(true)
            .with_visible(false)
            .with_position(Pos2::new(
                self.bounds.x as f32 / s,
                self.bounds.y as f32 / s,
            ))
            .with_inner_size(Vec2::new(
                self.bounds.w as f32 / s,
                self.bounds.h as f32 / s,
            ))
    }

    fn on_created(&mut self, hwnd: Hwnd, _shared: &Shared) {
        // Normally done already by `show` on the first frame.
        self.prepare_window(hwnd);
    }

    fn after_paint(&mut self) {
        let Some((hwnd, presented)) = &mut self.reveal else {
            return;
        };
        *presented += 1;
        crate::timing::point(format_args!("overlay: presented {presented} (cloaked)"));
        if *presented >= REVEAL_AFTER_PRESENTS {
            let hwnd = *hwnd;
            self.reveal = None;
            crate::sysutil::set_cloaked(hwnd, false);
            window_util::force_foreground(hwnd);
            crate::timing::point(format_args!("overlay: uncloaked"));
        }
    }

    fn wants_frame_now(&self) -> bool {
        self.reveal.is_some()
    }

    fn show(&mut self, ctx: &Context, shared: &mut Shared) -> SurfaceStatus {
        // The window exists (hidden) before the first frame's UI runs, so it is styled and
        // shown here and that same frame is painted onto it.
        if self.window.is_none()
            && let Some(hwnd) = crate::sysutil::find_own_window(&self.title())
        {
            self.prepare_window(hwnd);
        }
        if self.reveal.is_some() {
            ctx.request_repaint();
        }
        self.ensure_base_texture(ctx);
        self.frame(ctx, shared)
    }
}

impl Overlay {
    /// Style the hidden window and show it cloaked; `after_paint` uncloaks it once a frame
    /// is on it. Runs once.
    ///
    /// Still hidden here, so the tool-window restyle does not hide and re-show it, and
    /// `set_rect` changes nothing when the creation rect is already right (it is unless a DPI
    /// change on the way moved it). The cloak: a freshly shown window is composited white
    /// until DWM picks up a present, and the first present on a new swapchain is not always
    /// the one it shows (measured with the overlay made capturable: a white frame in 3 of 6
    /// opens when uncloaked after the first present, none in 16 after the second). Painting
    /// while still hidden instead stalled the next frame by about 100 ms.
    fn prepare_window(&mut self, hwnd: Hwnd) {
        if self.window.is_some() {
            return;
        }
        self.window = Some(hwnd);
        self.on_screen = true;
        window_util::set_tool_window(hwnd, true);
        window_util::set_topmost(hwnd, true);
        window_util::set_rect(hwnd, self.bounds);
        window_util::exclude_from_capture(hwnd, true);
        crate::sysutil::set_cloaked(hwnd, true);
        crate::sysutil::show_window(hwnd);
        window_util::force_foreground(hwnd);
        self.reveal = Some((hwnd, 0));
        crate::timing::point(format_args!("overlay: window styled and shown (cloaked)"));
    }
}

#[cfg(test)]
mod esc_tests {
    use super::*;

    #[test]
    fn tray_double_click_needs_the_same_spot_and_quick_timing() {
        let at = (100, 1060);
        let soon = Duration::from_millis(150);
        assert!(is_tray_double_click(true, soon, at, (103, 1058)));
        assert!(!is_tray_double_click(false, soon, at, at));
        assert!(!is_tray_double_click(
            true,
            TRAY_DOUBLE_CLICK + Duration::from_millis(1),
            at,
            at
        ));
        assert!(!is_tray_double_click(true, soon, at, (140, 1060)));
    }

    #[test]
    fn snap_label_names_type_name_and_level() {
        assert_eq!(
            snap_label_text("Button", "Save", 0, 3),
            "Button \u{201c}Save\u{201d} \u{b7} Level 1 of 3"
        );
        assert_eq!(
            snap_label_text("Pane", "  ", 2, 3),
            "Panel \u{b7} Level 3 of 3"
        );
        // Every UIA type the platform names has a plain label of its own.
        for id in 50000..=50041 {
            let name = stinkshot_platform::uia::control_type_name(id);
            let label = control_label(name);
            assert!(!label.starts_with("overlay."), "{name}");
            assert!(
                name == "Custom" || name == "Element" || label != "Element",
                "{name}"
            );
        }
        let long = snap_label_text("Document", &"x".repeat(80), 1, 2);
        assert!(long.contains('\u{2026}'));
        assert!(long.chars().count() < 80);
        // Count never reads lower than the level.
        assert!(snap_label_text("Group", "", 4, 2).ends_with("Level 5 of 5"));
    }

    #[test]
    fn esc_with_edits_needs_a_second_press() {
        let now = Instant::now();
        assert!(!esc_needs_confirm(false, None, now));
        assert!(esc_needs_confirm(true, None, now));
        // Second Esc inside the window cancels.
        assert!(!esc_needs_confirm(
            true,
            Some(now),
            now + Duration::from_millis(500)
        ));
        // Too late: it asks again.
        assert!(esc_needs_confirm(
            true,
            Some(now),
            now + DISCARD_WINDOW + Duration::from_millis(1)
        ));
    }

    #[test]
    fn recent_colors_are_most_recent_first_without_duplicates() {
        let mut r = Vec::new();
        for c in [[1, 0, 0, 255], [2, 0, 0, 255], [1, 0, 0, 128]] {
            push_recent(&mut r, c);
        }
        assert_eq!(r, vec![[1, 0, 0, 255], [2, 0, 0, 255]]);
        for i in 0..10u8 {
            push_recent(&mut r, [i, 9, 9, 255]);
        }
        assert_eq!(r.len(), RECENT_COLORS);
        assert_eq!(r[0], [9, 9, 9, 255]);
    }

    #[test]
    fn redaction_boxes_default_to_black() {
        let orange = [255, 138, 61, 255];
        assert_eq!(
            default_tool_style(Tool::Redact, orange, 4.0),
            ([0, 0, 0, 255], 4.0)
        );
        assert_eq!(default_tool_style(Tool::Arrow, orange, 6.0), (orange, 6.0));
    }
}

/// Editor logic on an `Overlay` without a window: a capture overlay over a made-up frozen
/// screen with a region selected.
#[cfg(test)]
mod editor_tests {
    use super::*;
    use stinkshot_platform::capture::Frozen;

    pub(super) fn white() -> Rgba {
        Rgba::filled(400, 300, [255, 255, 255, 255])
    }

    /// Region (0, 0, 200, 150) of `screen` selected, so image px equal canvas px.
    pub(super) fn overlay(screen: Rgba) -> Overlay {
        let mut config = stinkshot_core::config::Config::default();
        config.capture.snap_to_elements = false;
        let fonts = Arc::new(Fonts::load_system().unwrap());
        let frozen = Frozen {
            bounds: PxRect::new(0, 0, screen.width as i32, screen.height as i32),
            image: screen,
            cursor: PxPoint { x: 0, y: 0 },
            cursor_shot: None,
            cursor_drawn: false,
        };
        let req = OverlayRequest {
            mode: OverlayMode::Capture,
            frozen,
            windows: Vec::new(),
            layers: Vec::new(),
            notice: None,
            from_tray_click: false,
        };
        let mut o = Overlay::with_config(req, &config, fonts);
        o.set_sel(PxRect::new(0, 0, 200, 150));
        o
    }

    /// The editor on `picture`, unscaled with its top-left at the canvas's.
    pub(super) fn editor(picture: Rgba) -> Overlay {
        let mut o = overlay(white());
        let (w, h) = (picture.width, picture.height);
        o.kind = Kind::Annotate;
        o.annotate_meta = Some(("region", None, SourceInfo::default()));
        o.doc = Doc::new(w, h);
        o.monitors = vec![(PxRect::new(0, 0, 4 * w as i32, 4 * h as i32), 1.0)];
        o.bounds = PxRect::new(0, 0, 4 * w as i32, 4 * h as i32);
        o.layout_annotate(&picture);
        let picture = Arc::new(picture);
        o.orig = Some(picture.clone());
        o.opened = Some(picture.clone());
        o.base = Some(picture);
        o
    }

    #[test]
    fn record_hotkey_takes_the_selected_region() {
        // One region selected: the hotkey hands it over on the next frame.
        let mut o = overlay(white());
        assert!(o.region_hotkey(RegionPurpose::Record));
        assert_eq!(o.pending_region_to, Some(RegionPurpose::Record));

        // Nothing selected yet: the hotkey is not for this overlay.
        let mut o = overlay(white());
        o.sel = None;
        assert!(!o.region_hotkey(RegionPurpose::Record));
        assert_eq!(o.pending_region_to, None);
    }

    #[test]
    fn last_tool_is_remembered_and_restored() {
        assert_eq!(Tool::from_last(""), Tool::Select);
        assert_eq!(Tool::from_last("rect"), Tool::Rect);
        assert_eq!(Tool::from_last("nonsense"), Tool::Select);
        // One-off look-ups are never restored, even from a hand-edited file.
        assert_eq!(Tool::from_last("measure"), Tool::Select);
        assert_eq!(Tool::from_last("select_text"), Tool::Select);

        let mut o = overlay(white());
        assert_eq!(o.last_tool, Tool::Select);
        o.pick_tool(Tool::Arrow);
        assert_eq!(o.last_tool, Tool::Arrow);
        o.pick_tool(Tool::Measure);
        assert_eq!(o.tool, Tool::Measure);
        assert_eq!(o.last_tool, Tool::Arrow, "Measure is not kept");
        // Esc and automatic switches go through set_tool and leave the memory alone.
        o.set_tool(Tool::Select);
        assert_eq!(o.last_tool, Tool::Arrow);
        // A new region starts with it; a keyboard starting box and added regions keep Select.
        assert_eq!(o.region_tool(false), Tool::Arrow);
        assert_eq!(o.region_tool(true), Tool::Select);
        o.add_regions = true;
        assert_eq!(o.region_tool(false), Tool::Select);
        o.add_regions = false;
        // Starting with the tool that is already active never toggles it off.
        o.start_with_tool(Tool::Arrow);
        o.start_with_tool(Tool::Arrow);
        assert_eq!(o.tool, Tool::Arrow);
        // Clicking the active tool again turns it off, and Select is what is remembered.
        o.pick_tool(Tool::Arrow);
        assert_eq!(o.tool, Tool::Select);
        assert_eq!(o.last_tool, Tool::Select);
    }

    #[test]
    fn editor_opens_with_the_last_tool() {
        let mut config = stinkshot_core::config::Config::default();
        config.editor.last_tool = "highlighter".into();
        let fonts = Arc::new(Fonts::load_system().unwrap());
        let screen = white();
        let frozen = Frozen {
            bounds: PxRect::new(0, 0, screen.width as i32, screen.height as i32),
            image: screen,
            cursor: PxPoint { x: 0, y: 0 },
            cursor_shot: None,
            cursor_drawn: false,
        };
        let base = Rgba::filled(50, 40, [0, 0, 0, 255]);
        let req = OverlayRequest {
            mode: OverlayMode::Annotate {
                doc: Doc::new(base.width, base.height),
                base,
                mode: "window",
                editing: None,
                source: Default::default(),
            },
            frozen,
            windows: Vec::new(),
            layers: Vec::new(),
            notice: None,
            from_tray_click: false,
        };
        let o = Overlay::with_config(req, &config, fonts);
        assert_eq!(o.tool, Tool::Highlighter);
        assert_eq!(o.last_tool, Tool::Highlighter);
    }

    const RED: [u8; 3] = [200, 0, 0];

    fn picture() -> Rgba {
        Rgba::filled(20, 10, [RED[0], RED[1], RED[2], 255])
    }

    fn pictures(o: &Overlay) -> usize {
        o.doc.shapes.iter().filter(|s| is_picture(s)).count()
    }

    pub(super) fn redact(o: &mut Overlay, x: f32) -> ShapeId {
        let rect = RectF::new(x, 10.0, 30.0, 30.0);
        o.create_shape(ShapeKind::Redact { rect }, Style::default())
    }

    #[test]
    fn picture_added_over_an_empty_text_caret_stays() {
        let mut o = overlay(white());
        let (kind, style) = shapes::new_text(PtF::new(10.0, 10.0), &o.params());
        o.create_textual(kind, style);
        assert!(o.edit.is_some());
        o.add_picture(picture());
        assert!(o.edit.is_none());
        assert_eq!(pictures(&o), 1);
        assert_eq!(o.doc.shapes.len(), 1, "the empty text is gone");
        o.do_undo();
        assert!(o.doc.shapes.is_empty());
    }

    #[test]
    fn picture_added_mid_drag_stays_and_the_drag_is_undone() {
        let mut o = overlay(white());
        let id = redact(&mut o, 10.0);
        let pre = o.doc.clone();
        // A move in progress, 5 px applied so far.
        if let Some(s) = o.doc.get_mut(id) {
            shapes::translate(&mut s.kind, 5.0, 0.0);
        }
        o.drag = Drag::MoveShapes {
            ids: vec![id],
            start: PtF::new(0.0, 0.0),
            start_screen: (0.0, 0.0),
            applied: (5.0, 0.0),
            bbox: None,
            pre: pre.clone(),
            moved: true,
            toggled: false,
        };
        o.add_picture(picture());
        assert!(matches!(o.drag, Drag::None));
        assert_eq!(pictures(&o), 1);
        assert_eq!(o.doc.get(id), pre.get(id));
    }

    #[test]
    fn picture_added_during_a_save_waits_for_it() {
        let mut o = overlay(white());
        let (_tx, rx) = channel();
        o.finishing = Some(Finishing {
            rx,
            action: FinishAction::Copy,
            base: Arc::new(white()),
            doc: o.doc.clone(),
            rect: PxRect::default(),
        });
        o.add_picture(picture());
        assert_eq!(pictures(&o), 0);
        assert_eq!(o.pending_pictures.len(), 1);
        // A canvas being saved is not offered for Add to Canvas in the first place.
        o.annotate_meta = Some(("canvas", None, o.source_info(PxRect::new(0, 0, 10, 10))));
        assert!(!o.is_canvas());
        o.finishing = None;
        assert!(o.is_canvas());
    }

    #[test]
    fn pasted_picture_survives_several_regions() {
        let mut o = overlay(white());
        o.extra_regions.push(PxRect::new(220, 0, 100, 100));
        o.paste_image(picture());
        // The regions are one picture now, so finishing has nothing left to combine
        // (combining starts a new document).
        assert!(o.extra_regions.is_empty());
        assert!(matches!(o.kind, Kind::Annotate));
        o.combine_regions();
        assert_eq!(pictures(&o), 1);
    }

    #[test]
    fn pasted_shapes_survive_several_regions() {
        let mut o = overlay(white());
        o.extra_regions.push(PxRect::new(220, 0, 100, 100));
        o.clipboard = vec![Shape {
            id: 99,
            kind: ShapeKind::Redact {
                rect: RectF::new(10.0, 10.0, 30.0, 30.0),
            },
            style: Style::default(),
        }];
        // The shapes were copied "just now": Ctrl+V pastes them, not the system clipboard.
        o.clipboard_seq = clipboard::sequence();
        o.paste_shapes(1.0);
        assert!(o.extra_regions.is_empty());
        o.combine_regions();
        assert_eq!(o.doc.shapes.len(), 1);
    }

    #[test]
    fn edit_keys_wait_for_the_gesture_to_end() {
        let mut o = overlay(white());
        assert!(o.edit_keys_allowed());
        o.drag = Drag::Marquee {
            start: PtF::new(0.0, 0.0),
            cur: PtF::new(5.0, 5.0),
            additive: false,
            before: Vec::new(),
            start_screen: (0.0, 0.0),
        };
        assert!(!o.edit_keys_allowed());
        // A press on the toolbar is not a gesture on the picture.
        o.drag = Drag::Ignore;
        assert!(o.edit_keys_allowed());
    }

    #[test]
    fn arrow_nudges_of_one_selection_share_an_undo_entry() {
        let mut o = overlay(white());
        let a = redact(&mut o, 10.0);
        let _b = redact(&mut o, 60.0);
        let start = o.doc.clone();
        o.nudge_selected(1.0, 0.0);
        o.nudge_selected(1.0, 0.0);
        o.nudge_selected(0.0, 3.0);
        o.do_undo();
        assert_eq!(o.doc, start, "one undo takes back the whole run");
        o.do_redo();
        // After an undo or redo, and for another selection, a new entry starts.
        o.nudge_selected(1.0, 0.0);
        let mid = o.doc.clone();
        o.select_only(a);
        o.nudge_selected(1.0, 0.0);
        o.nudge_selected(1.0, 0.0);
        o.do_undo();
        assert_eq!(o.doc, mid);
        o.do_undo();
        o.do_undo();
        assert_eq!(o.doc, start);
    }

    #[test]
    fn typing_shortcuts_keep_only_their_own_keys() {
        let k = Keys {
            esc: true,
            enter: true,
            delete: true,
            save: true,
            pin: true,
            tool: Some(Tool::Pen),
            palette: Some(2),
            ..Keys::default()
        };
        let esc = k.only_esc();
        assert!(esc.esc && !esc.enter && !esc.delete && !esc.save && esc.palette.is_none());
        let fin = k.only_finish();
        assert!(fin.save && fin.pin && !fin.esc && !fin.enter && !fin.delete);
        assert!(fin.tool.is_none() && fin.palette.is_none());
    }

    #[test]
    fn cover_text_takes_the_colors_where_it_lands() {
        // Light on the left, dark from x = 100.
        let dark = [20, 20, 20, 255];
        let mut screen = white();
        for x in 100..400 {
            for y in 0..300 {
                screen.set_pixel(x, y, dark);
            }
        }
        let mut o = overlay(screen);
        let (mut kind, style) = shapes::new_text(PtF::new(4.0, 10.0), &o.params());
        if let ShapeKind::Text { size, text, .. } = &mut kind {
            *size = 16.0;
            *text = "ab".into();
        }
        let id = o.doc.add(kind, style);
        o.set_cover_on(id, true);
        let bg = |o: &Overlay| match o.doc.get(id).map(|s| &s.kind) {
            Some(ShapeKind::Text {
                background, cover, ..
            }) => background.filter(|_| *cover),
            _ => None,
        };
        assert_eq!(bg(&o), Some([255, 255, 255, 255]));
        // Moved onto the dark half (what a drag leaves on release).
        if let Some(s) = o.doc.get_mut(id) {
            shapes::translate(&mut s.kind, 116.0, 0.0);
        }
        o.resample_covers(&[id]);
        assert_eq!(bg(&o), Some(dark));
    }

    #[test]
    fn content_image_has_the_pasted_pictures_and_is_cached() {
        let mut o = overlay(white());
        let bare = o.content_image();
        assert!(Arc::ptr_eq(&bare, &o.ensure_base()));
        // 20x10, centred on the 200x150 region: x 90..110, y 70..80.
        o.paste_image(picture());
        let with = o.content_image();
        assert_eq!(paint::sample(&with, 100, 75), RED);
        assert_eq!(paint::sample(&o.ensure_base(), 100, 75), [255, 255, 255]);
        assert!(Arc::ptr_eq(&with, &o.content_image()));
        // Other annotations are not part of it and do not remake it.
        redact(&mut o, 10.0);
        assert!(Arc::ptr_eq(&with, &o.content_image()));
        assert_eq!(paint::sample(&with, 20, 20), [255, 255, 255]);
        // Moving the picture does.
        for s in o.doc.shapes.iter_mut().filter(|s| is_picture(s)) {
            shapes::translate(&mut s.kind, 60.0, 40.0);
        }
        let moved = o.content_image();
        assert!(!Arc::ptr_eq(&with, &moved));
        assert_eq!(paint::sample(&moved, 100, 75), [255, 255, 255]);
        assert_eq!(paint::sample(&moved, 160, 115), RED);
        // The eyedropper sees it (canvas px equal image px here).
        assert_eq!(o.sample_picture((160.5, 115.5)), RED);
    }

    #[test]
    fn crop_resize_converts_only_the_dragged_edges() {
        // A 1000x800 picture shown at 30% with its corner at canvas (50, 40).
        let (origin, scale, size) = ((50.0, 40.0), 0.3, (1000, 800));
        let start_crop = PxRect::new(101, 203, 555, 333);
        let on_canvas = |v: i32, o: f32| (o + v as f32 * scale).round() as i32;
        let (x0, y0) = (
            on_canvas(start_crop.x, origin.0),
            on_canvas(start_crop.y, origin.1),
        );
        let start_sel = PxRect::new(
            x0,
            y0,
            on_canvas(start_crop.right(), origin.0) - x0,
            on_canvas(start_crop.bottom(), origin.1) - y0,
        );
        let crop = |new: PxRect| crop_for_resize(new, start_sel, start_crop, origin, scale, size);
        // A click on a handle: nothing moves (a round trip through canvas px would turn
        // x = 101 into 100).
        assert_eq!(crop(start_sel), start_crop);
        // The right edge dragged 30 canvas px: only that edge changes.
        let new = PxRect::new(start_sel.x, start_sel.y, start_sel.w + 30, start_sel.h);
        let c = crop(new);
        assert_eq!(
            (c.x, c.y, c.bottom()),
            (start_crop.x, start_crop.y, start_crop.bottom())
        );
        assert_eq!(
            c.right(),
            ((new.right() as f32 - origin.0) / scale).round() as i32
        );
        // Dragged edges stay inside the picture.
        let far = PxRect::new(start_sel.x, start_sel.y, 5000, start_sel.h);
        assert_eq!(crop(far).right(), 1000);
    }
    #[test]
    fn text_is_read_with_the_annotations_that_hide_it() {
        let mut o = overlay(white());
        assert!(Arc::ptr_eq(&o.readable_image(), &o.ensure_base()));
        let id = redact(&mut o, 10.0);
        let hidden = o.readable_image();
        assert_ne!(paint::sample(&hidden, 20, 20), [255, 255, 255]);
        assert_eq!(paint::sample(&hidden, 100, 100), [255, 255, 255]);
        assert!(o.still_readable(&hidden));
        // The eyedropper looks at the picture itself.
        assert_eq!(paint::sample(&o.content_image(), 20, 20), [255, 255, 255]);
        // An arrow hides no words, so what was read stays valid.
        let arrow = ShapeKind::Line {
            from: PtF::new(5.0, 100.0),
            to: PtF::new(90.0, 100.0),
        };
        o.create_shape(arrow, Style::default());
        assert!(o.still_readable(&hidden));
        // Moving the redaction uncovers some and hides others.
        if let Some(s) = o.doc.get_mut(id) {
            shapes::translate(&mut s.kind, 100.0, 0.0);
        }
        assert!(!o.still_readable(&hidden));
        let moved = o.readable_image();
        assert_eq!(paint::sample(&moved, 20, 20), [255, 255, 255]);
        assert_ne!(paint::sample(&moved, 120, 20), [255, 255, 255]);
        // Text with a background covers what is under it, a caption without one does not.
        let mut covered = overlay(white());
        let (mut kind, mut style) = shapes::new_text(PtF::new(4.0, 10.0), &covered.params());
        style.color = [255, 0, 0, 255];
        if let ShapeKind::Text { text, .. } = &mut kind {
            *text = "ab".into();
        }
        let id = covered.doc.add(kind, style);
        assert!(!covered.doc.shapes.iter().any(changes_words));
        covered.set_cover_on(id, true);
        assert!(covered.doc.shapes.iter().any(changes_words));
    }

    #[test]
    fn a_held_size_key_makes_one_undo_entry() {
        let mut o = overlay(white());
        let rect = RectF::new(20.0, 20.0, 60.0, 40.0);
        let kind = ShapeKind::Rect {
            rect,
            corner_radius: 0.0,
        };
        let id = o.create_shape(kind, Style::default());
        o.select_only(id);
        let start = o.doc.clone();
        for _ in 0..5 {
            o.bump_size(1.0);
        }
        let grown = o.doc.get(id).map(|s| s.style.width);
        assert_eq!(grown, Some(Style::default().width + 5.0));
        o.do_undo();
        assert_eq!(o.doc, start);
        // The toolbar shows the width the keys arrived at.
        o.do_redo();
        o.bump_size(1.0);
        assert_eq!(Some(o.width), o.doc.get(id).map(shapes::display_width));
    }

    #[test]
    fn the_width_button_leaves_no_empty_undo_entry() {
        let mut o = overlay(white());
        let id = redact(&mut o, 10.0);
        o.select_only(id);
        let before = o.undo.generation();
        // A redaction has no stroke.
        o.set_width(9.0);
        assert_eq!(o.undo.generation(), before);
        let kind = ShapeKind::Step {
            center: PtF::new(100.0, 100.0),
            radius: 10.0,
            n: 1,
        };
        let step = o.create_shape(kind, Style::default());
        o.select_only(step);
        o.set_width(9.0);
        assert_eq!(o.doc.get(step).map(shapes::display_width), Some(9.0));
        assert_ne!(o.undo.generation(), before);
    }

    #[test]
    fn a_press_outside_never_drops_a_drawing() {
        use pointer::Outside;
        let mut o = overlay(white());
        // Nothing drawn: a new region.
        for t in [Tool::Select, Tool::Arrow, Tool::Text] {
            o.set_tool(t);
            assert_eq!(o.press_outside(), Outside::NewRegion, "{t:?}");
        }
        redact(&mut o, 10.0);
        for t in [Tool::Select, Tool::Arrow, Tool::Rect, Tool::Pen] {
            o.set_tool(t);
            assert_eq!(o.press_outside(), Outside::Draw, "{t:?}");
        }
        for t in [Tool::Text, Tool::Step, Tool::Measure] {
            o.set_tool(t);
            assert_eq!(o.press_outside(), Outside::Nothing, "{t:?}");
        }
    }

    #[test]
    fn a_drag_to_the_screen_edge_takes_the_last_pixel() {
        let mut o = overlay(white());
        // Two monitors side by side.
        o.monitors = vec![
            (PxRect::new(0, 0, 250, 300), 1.0),
            (PxRect::new(250, 0, 150, 300), 1.5),
        ];
        // The pointer stops on the last pixel, 399, 299.
        assert_eq!(o.edge_at((399.0, 299.0), (0.0, 0.0)), (400, 300));
        assert_eq!(o.edge_at((249.0, 100.0), (0.0, 0.0)), (250, 100));
        assert_eq!(o.edge_at((250.0, 100.0), (0.0, 0.0)), (250, 100));
        assert_eq!(o.edge_at((0.0, 0.0), (0.0, 0.0)), (0, 0));
        assert_eq!(o.edge_at((120.4, 80.6), (0.0, 0.0)), (120, 81));
        // Holding an edge a few px beside it: it follows at that distance, and still gets
        // to the end of the screen.
        assert_eq!(o.edge_at((120.0, 80.0), (3.0, -4.0)), (123, 76));
        assert_eq!(o.edge_at((399.0, 0.0), (-5.0, 5.0)), (400, 0));
        // Zoomed in, the end of the view is not the end of the screen.
        o.set_view(view::zoom_by(o.view, (0.0, 0.0), 2.0, o.scale));
        assert_eq!(o.edge_at((399.0, 299.0), (0.0, 0.0)), (399, 299));
    }

    #[test]
    fn cancel_asks_about_text_still_being_typed() {
        let dir = crate::ui_tests::scratch("cancel-typing");
        let mut shared = crate::ui_tests::shared(&dir);
        let mut o = overlay(white());
        let (kind, style) = shapes::new_text(PtF::new(10.0, 10.0), &o.params());
        o.create_textual(kind, style);
        o.edit.as_mut().unwrap().buffer = "typed".into();
        o.cancel_clicked(&mut shared);
        assert!(!o.closed && o.armed_discard().is_some());
        assert_eq!(o.doc.shapes.len(), 1, "the text is kept");
        o.cancel_clicked(&mut shared);
        assert!(o.closed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn opening_beautify_frames_this_capture_only() {
        let dir = crate::ui_tests::scratch("beautify");
        let mut shared = crate::ui_tests::shared(&dir);
        let mut o = overlay(white());
        o.toggle_beautify(&mut shared);
        assert!(o.beautify.enabled);
        o.toggle_beautify(&mut shared);
        assert!(!shared.config.editor.beautify.enabled);
        // A choice made in the panel is remembered for later captures.
        o.toggle_beautify(&mut shared);
        let chosen = o.beautify.clone();
        let set = beautify_panel::BeautifyAction::Set(chosen);
        o.apply_beautify_action(&mut shared, set);
        o.toggle_beautify(&mut shared);
        assert!(shared.config.editor.beautify.enabled);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dropping_annotations_takes_the_same_press_twice() {
        let mut o = overlay(white());
        let record = Discard::Region(RegionPurpose::Record);
        assert!(o.discard_confirmed(Discard::Cancel), "nothing drawn");
        redact(&mut o, 10.0);
        assert!(!o.discard_confirmed(Discard::Cancel));
        // Another action asks for itself.
        assert!(!o.discard_confirmed(record));
        assert!(o.armed_discard().is_some_and(|a| a.what == record));
        // Drawing on in between starts over.
        redact(&mut o, 60.0);
        assert!(o.armed_discard().is_none());
        assert!(!o.discard_confirmed(record));
        assert!(o.discard_confirmed(record));
    }

    #[test]
    fn a_held_key_counts_once() {
        let mut i = egui::InputState::default();
        let press = |key, repeat| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        i.events = vec![press(Key::Escape, true)];
        assert!(!pressed_once(&i, Key::Escape));
        i.events = vec![press(Key::Enter, false), press(Key::Escape, false)];
        assert!(pressed_once(&i, Key::Escape));
        assert!(!pressed_once(&i, Key::Delete));
    }

    #[test]
    fn unsaved_work_is_handed_out_once_per_change() {
        let mut o = overlay(white());
        assert!(o.keep_unsaved().is_none());
        redact(&mut o, 10.0);
        let kept = o.keep_unsaved().unwrap();
        assert_eq!((kept.doc.shapes.len(), kept.mode), (1, "region"));
        assert!(o.keep_unsaved().is_none(), "the same work twice");
        redact(&mut o, 60.0);
        assert_eq!(o.keep_unsaved().unwrap().doc.shapes.len(), 2);
        assert!(o.has_unsaved_edits(), "closing the editor still asks");
    }

    #[test]
    fn what_a_re_edit_changed() {
        let mut o = overlay(white());
        o.mark_clean();
        assert_eq!(o.changed(), Changed::Nothing);
        redact(&mut o, 10.0);
        assert_eq!(o.changed(), Changed::Annotations);
        o.crop.w -= 1;
        assert_eq!(o.changed(), Changed::Crop);
        // Saved, then the save turns out to have failed.
        o.mark_clean();
        assert_eq!(o.changed(), Changed::Nothing);
        o.save_failed();
        assert!(o.has_unsaved_edits());
    }
}
