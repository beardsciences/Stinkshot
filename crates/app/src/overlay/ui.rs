//! Overlay chrome built from egui widgets: tool bar, action bar, size/preset chips, hint
//! bar, color and width popups. Layout follows docs/design/Main.dc.html. Widgets never
//! mutate overlay state directly; they push `UiAction`s that the overlay applies.

use egui::{
    Align2, Area, Color32, Context, FontId, Frame, Id, Margin, Order, Pos2, Rect, RichText, Sense,
    Vec2,
};

use super::paint::color32;
use super::selection::Ratio;
use super::shapes::Tool;
use crate::l10n::tr;
use crate::state::FinishAction;
use crate::theme::{self, Icon, Palette};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popup {
    Color,
    Width,
    /// Which emoji the Stamp tool places (`stamps.rs`).
    Stamp,
    /// Rotate, flip, resize and cut out (`picture_tools.rs`).
    Picture,
}

/// The capture mode switcher at the top before a region is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Region,
    Freehand,
    Window,
    FullScreen,
    Scrolling,
    Record,
    CopyText,
}

impl CaptureMode {
    pub const ALL: [CaptureMode; 7] = [
        CaptureMode::Region,
        CaptureMode::Freehand,
        CaptureMode::Window,
        CaptureMode::FullScreen,
        CaptureMode::Scrolling,
        CaptureMode::Record,
        CaptureMode::CopyText,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CaptureMode::Region => tr!("overlay.mode.region"),
            CaptureMode::Freehand => tr!("overlay.mode.freehand"),
            CaptureMode::Window => tr!("overlay.mode.window"),
            CaptureMode::FullScreen => tr!("overlay.mode.fullscreen"),
            CaptureMode::Scrolling => tr!("overlay.mode.scrolling"),
            CaptureMode::Record => tr!("overlay.mode.record"),
            CaptureMode::CopyText => tr!("overlay.mode.copy_text"),
        }
    }

    /// The full name, for the tooltip.
    pub fn name(self) -> &'static str {
        match self {
            CaptureMode::Region => tr!("overlay.mode.tip.region"),
            CaptureMode::Freehand => tr!("overlay.mode.tip.freehand"),
            CaptureMode::Window => tr!("overlay.mode.tip.window"),
            CaptureMode::FullScreen => tr!("overlay.mode.tip.fullscreen"),
            CaptureMode::Scrolling => tr!("overlay.mode.tip.scrolling"),
            CaptureMode::Record => tr!("overlay.mode.tip.record"),
            CaptureMode::CopyText => tr!("overlay.mode.tip.copy_text"),
        }
    }

    /// The mode's global hotkey, in config form ("Control+Alt+KeyS"; empty = none).
    pub fn hotkey(self, h: &stinkshot_core::config::Hotkeys) -> &str {
        match self {
            CaptureMode::Region => &h.region,
            CaptureMode::Freehand => "",
            CaptureMode::Window => &h.window,
            CaptureMode::FullScreen => &h.fullscreen,
            CaptureMode::Scrolling => &h.scrolling,
            CaptureMode::Record => &h.record,
            CaptureMode::CopyText => &h.ocr,
        }
    }

    /// Tooltip: the name and the hotkey that starts this mode directly.
    pub fn tip(self, hotkey: &str) -> String {
        let key = crate::hotkeys::display(hotkey);
        if key.is_empty() {
            self.name().to_string()
        } else {
            tr!("overlay.mode.tip_key", name = self.name(), key = key)
        }
    }
}

/// What the mode strip shows.
#[derive(Clone, Debug)]
pub struct ModeStrip {
    pub active: CaptureMode,
    /// An OCR language is installed (Copy Text needs one).
    pub ocr: bool,
    /// Tooltip per mode, in `CaptureMode::ALL` order.
    pub tips: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    Tool(Tool),
    Finish(FinishAction),
    Cancel,
    Color([u8; 4]),
    Width(f32),
    Ratio(Option<Ratio>),
    OpenExact,
    ExactSize(i32, i32),
    CloseExact,
    TogglePopup(Popup),
    /// The toolbar grip (see `toolbar.rs`). Positions are egui points.
    Grip(GripEvent),
    /// Find Sensitive Info button: start a scan or close the panel.
    FindSensitive,
    /// Inside the Find Sensitive Info panel.
    Smart(super::smart_redact::SmartAction),
    /// Eyedropper button (or I): pick a color from the image.
    Eyedropper,
    /// Codes and Text button (or Q).
    ToggleScan,
    Scan(super::scan::ScanAction),
    /// Beautify button (or F).
    ToggleBeautify,
    Beautify(super::beautify_panel::BeautifyAction),
    /// Color picker panel (standalone Pick Color).
    Picker(super::picker::PickerAction),
    /// The emoji the Stamp tool places from now on.
    Stamp(String),
    /// The Picture popup.
    Picture(super::picture_tools::PictureAction),
    /// A context bar option on the selected arrow or text.
    Shape(super::ops::ShapeOpt),
    /// Highlighter mode buttons: true = Box, false = Freehand.
    HighlightBox(bool),
    /// The zoom chip: back to the fitted view.
    ZoomFit,
    /// Add Regions toggle (multi-region capture).
    ToggleAddRegions,
    /// Edit in Window: hand the capture to an Editor Window.
    EditInWindow,
    /// The mode strip before a region is selected.
    Mode(CaptureMode),
    /// Record This Area / Scroll Capture This Area: hand the selected region over.
    RegionTo(crate::state::RegionPurpose),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GripEvent {
    /// Drag started with the pointer at this position.
    Start(Pos2),
    /// Pointer moved to this position while dragging.
    Move(Pos2),
    End,
    /// Double click: dock under the selection again.
    Redock,
}

pub const WIDTH_PRESETS: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0];

pub const TOOL_GROUPS: [&[(Tool, Icon)]; 2] = [
    &[
        (Tool::Select, Icon::Select),
        (Tool::Arrow, Icon::Arrow),
        (Tool::Line, Icon::Line),
        (Tool::Rect, Icon::Rect),
        (Tool::Ellipse, Icon::Ellipse),
        (Tool::Pen, Icon::Pen),
        (Tool::Highlighter, Icon::Highlighter),
        (Tool::Text, Icon::Text),
        (Tool::Step, Icon::Step),
        (Tool::Stamp, Icon::Emoji),
    ],
    &[
        (Tool::Blur, Icon::Blur),
        (Tool::Pixelate, Icon::Pixelate),
        (Tool::Redact, Icon::Redact),
        (Tool::Erase, Icon::Eraser),
        (Tool::Magnifier, Icon::Magnifier),
        (Tool::Callout, Icon::Callout),
        (Tool::Spotlight, Icon::Spotlight),
        (Tool::Measure, Icon::Ruler),
        (Tool::SelectText, Icon::SelectText),
    ],
];

pub struct BarInfo {
    pub tool: Tool,
    pub color: [u8; 4],
    pub width: f32,
    /// The stroke width applies to what is selected (or to the next shape).
    pub has_stroke: bool,
    /// The eyedropper is picking.
    pub picking: bool,
    /// Highlighter tool active: its mode (true = Box). None hides the mode buttons.
    pub highlight_box: Option<bool>,
    /// Stamp tool active: the picture of its emoji, once drawn. None hides the button.
    pub stamp: Option<Option<egui::TextureId>>,
    pub choosing_stamp: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct BarLayout {
    pub rect: Rect,
    pub color_btn: Rect,
    pub width_btn: Rect,
    pub stamp_btn: Rect,
}

/// `lifted`: the toolbar is being dragged by its grip (deeper, softer shadow).
fn bar_frame(pal: &Palette, lifted: bool) -> Frame {
    let shadow = if lifted {
        egui::epaint::Shadow {
            offset: [0, 14],
            blur: 36,
            spread: 2,
            color: Color32::from_black_alpha(140),
        }
    } else {
        egui::epaint::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(115),
        }
    };
    Frame::NONE
        .fill(pal.flyout.gamma_multiply(0.96))
        .stroke(egui::Stroke::new(1.0, pal.stroke))
        .corner_radius(10)
        .inner_margin(Margin::same(5))
        .shadow(shadow)
}

fn grip_tip() -> &'static str {
    tr!("overlay.tip.grip")
}

/// Dotted grip at the tool bar's leading edge: drag moves the whole toolbar, double click
/// docks it under the selection again. Move cursor on hover and while dragging.
fn grip(ui: &mut egui::Ui, pal: &Palette, lifted: bool, out: &mut Vec<UiAction>) {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(14.0, 34.0), Sense::click_and_drag());
    let active = resp.hovered() || resp.dragged() || lifted;
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
    }
    let alpha = if active { 0.75 } else { 0.4 };
    let dot = pal.text.gamma_multiply(alpha);
    // Two columns of three dots, centred.
    for col in [-1.0f32, 1.0] {
        for row in [-1.0f32, 0.0, 1.0] {
            ui.painter().circle_filled(
                Pos2::new(r.center().x + col * 2.5, r.center().y + row * 5.0),
                1.25,
                dot,
            );
        }
    }
    if resp.double_clicked() {
        out.push(UiAction::Grip(GripEvent::Redock));
    } else if resp.drag_started() {
        if let Some(p) = resp.interact_pointer_pos() {
            out.push(UiAction::Grip(GripEvent::Start(p)));
        }
    } else if resp.dragged()
        && let Some(p) = resp.interact_pointer_pos()
    {
        out.push(UiAction::Grip(GripEvent::Move(p)));
    }
    if resp.drag_stopped() {
        out.push(UiAction::Grip(GripEvent::End));
    }
    if !resp.dragged() {
        resp.on_hover_text(grip_tip());
    }
}

pub(super) fn separator(ui: &mut egui::Ui, pal: &Palette) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(9.0, 34.0), Sense::hover());
    let x = r.center().x;
    ui.painter().line_segment(
        [
            Pos2::new(x, r.center().y - 11.0),
            Pos2::new(x, r.center().y + 11.0),
        ],
        egui::Stroke::new(1.0, pal.text.gamma_multiply(0.12)),
    );
}

/// Tool bar: grip, design order, a separator between groups, color swatch and width
/// button. `lifted` = the toolbar is being dragged.
pub fn tool_bar(
    ctx: &Context,
    pos: Pos2,
    info: &BarInfo,
    pal: &Palette,
    lifted: bool,
    out: &mut Vec<UiAction>,
) -> BarLayout {
    let mut color_btn = Rect::NOTHING;
    let mut width_btn = Rect::NOTHING;
    let mut stamp_btn = Rect::NOTHING;
    let (dark, _) = theme::current(ctx);
    let resp = Area::new(Id::unique("stinkshot-ov-tools"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            bar_frame(pal, lifted).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                ui.horizontal(|ui| {
                    grip(ui, pal, lifted, out);
                    for (gi, group) in TOOL_GROUPS.iter().enumerate() {
                        if gi > 0 {
                            separator(ui, pal);
                        }
                        for (tool, icon) in *group {
                            if theme::widgets::icon_button(
                                ui,
                                *icon,
                                &tool.label(),
                                info.tool == *tool,
                            )
                            .clicked()
                            {
                                out.push(UiAction::Tool(*tool));
                            }
                        }
                    }
                    separator(ui, pal);

                    // Color swatch.
                    let hex =
                        super::hover::hex_string([info.color[0], info.color[1], info.color[2]]);
                    let (r, resp) = theme::widgets::swatch_button(
                        ui,
                        Vec2::splat(34.0),
                        &tr!("overlay.a11y.color", hex = hex),
                        None,
                    );
                    let resp = resp.on_hover_text(tr!("overlay.color"));
                    color_btn = r;
                    let c = r.center();
                    // Design: 18 px swatch, 2 px gap, 1.5 px ring in the ink colour.
                    ui.painter().circle_filled(
                        c,
                        9.0,
                        color32([info.color[0], info.color[1], info.color[2], 255]),
                    );
                    ui.painter()
                        .circle_stroke(c, 9.0, egui::Stroke::new(1.0, pal.stroke));
                    ui.painter()
                        .circle_stroke(c, 11.75, egui::Stroke::new(1.5, pal.text));
                    if resp.clicked() {
                        out.push(UiAction::TogglePopup(Popup::Color));
                    }
                    let tip = tr!(
                        "overlay.tip.eyedropper",
                        key = super::keys::EYEDROPPER.label
                    );
                    if theme::widgets::icon_button(ui, Icon::Eyedropper, &tip, info.picking)
                        .clicked()
                    {
                        out.push(UiAction::Eyedropper);
                    }

                    // Stroke width: painted like the icon buttons so hover/press match.
                    // Off for a selected blur, text, picture... that has no stroke.
                    ui.add_enabled_ui(info.has_stroke, |ui| {
                        let width_px = info.width.round() as i32;
                        let (wr, wb, hover) = theme::widgets::small_button(
                            ui,
                            Vec2::new(46.0, 34.0),
                            &tr!("overlay.a11y.stroke_width", n = width_px),
                            None,
                        );
                        let fill = if wb.is_pointer_button_down_on() {
                            theme::subtle_fill(dark, 2)
                        } else {
                            theme::subtle_fill(dark, 1).gamma_multiply(hover)
                        };
                        ui.painter().rect_filled(wr, 6.0, fill);
                        ui.painter().text(
                            wr.center(),
                            Align2::CENTER_CENTER,
                            tr!("overlay.px", n = width_px),
                            egui::FontId::proportional(12.0),
                            pal.text,
                        );
                        let wb = wb.on_hover_text(tr!("overlay.stroke_width"));
                        width_btn = wb.rect;
                        if wb.clicked() {
                            out.push(UiAction::TogglePopup(Popup::Width));
                        }
                    });

                    // Highlighter mode, trailing so it never shifts the tools.
                    if let Some(boxed) = info.highlight_box {
                        separator(ui, pal);
                        let tip = tr!("overlay.tip.highlight_freehand");
                        if opt_button(ui, tip, !boxed, freehand_glyph).clicked() {
                            out.push(UiAction::HighlightBox(false));
                        }
                        let tip = tr!("overlay.tip.highlight_box");
                        if opt_button(ui, tip, boxed, box_glyph).clicked() {
                            out.push(UiAction::HighlightBox(true));
                        }
                    }
                    if let Some(tex) = info.stamp {
                        separator(ui, pal);
                        let tip = tr!("overlay.tip.stamp");
                        let r = opt_button(ui, tip, info.choosing_stamp, |p, r, _| {
                            if let Some(tex) = tex {
                                super::stamps::paint_fitted(p, tex, r.expand(3.0), Color32::WHITE);
                            }
                        });
                        stamp_btn = r.rect;
                        if r.clicked() {
                            out.push(UiAction::TogglePopup(Popup::Stamp));
                        }
                    }
                });
            });
        });
    BarLayout {
        rect: resp.response.rect,
        color_btn,
        width_btn,
        stamp_btn,
    }
}

/// What the action bar shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct ActionBarState<'a> {
    /// An OCR language is installed (otherwise Find Sensitive Info and Copy Text are
    /// disabled and say why).
    pub ocr: bool,
    /// The Find Sensitive Info panel is showing.
    pub smart_open: bool,
    /// The Add Regions toggle and whether it is on (screen overlay only).
    pub add_regions: Option<bool>,
    /// The Codes and Text panel is showing.
    pub scan: bool,
    /// The Beautify panel is showing.
    pub beautify: bool,
    /// Beautify applies on export.
    pub beautify_on: bool,
    /// The Edit in Window button (not in an Editor Window itself); true when Enter does it
    /// (then Copy is Ctrl+C).
    pub edit_window: Option<bool>,
    /// Re-editing a history item: Save writes back to it, plus Save as Copy and Save As.
    pub editing: bool,
    /// Record This Area and Scroll Capture This Area, as their tooltips (see
    /// `region_action_tips`): screen overlay with one region only.
    pub region_actions: Option<(&'a str, &'a str)>,
    /// The Picture button (the editor only), and whether its popup or Cut Out is on.
    pub picture: Option<bool>,
}

#[derive(Clone, Copy, Debug)]
pub struct ActionBarLayout {
    pub rect: Rect,
    pub picture_btn: Rect,
}

/// Tooltips for Record This Area and Scroll Capture This Area. Each names its global hotkey,
/// which does the same thing while a region is selected.
pub fn region_action_tips(h: &stinkshot_core::config::Hotkeys) -> (String, String) {
    let tip = |name: &str, hotkey: &str| {
        let key = crate::hotkeys::display(hotkey);
        if key.is_empty() {
            name.to_string()
        } else {
            tr!("overlay.mode.tip_key", name = name, key = key)
        }
    };
    (
        tip(tr!("overlay.action.record_area"), &h.record),
        tip(tr!("overlay.action.scroll_area"), &h.scrolling),
    )
}

/// Action bar: Add Regions (screen overlay) or Picture (editor), Find Sensitive Info, Codes and Text, Beautify,
/// OCR, Pin, Save, Edit in Window (overlay only), Record and Scroll Capture This Area
/// (screen overlay), Cancel, then the accent Copy button.
pub fn action_bar(
    ctx: &Context,
    pos: Pos2,
    pal: &Palette,
    st: ActionBarState<'_>,
    lifted: bool,
    out: &mut Vec<UiAction>,
) -> ActionBarLayout {
    let mut picture_btn = Rect::NOTHING;
    let ActionBarState {
        ocr,
        smart_open,
        add_regions,
        edit_window,
        ..
    } = st;
    let panels = st;
    let resp = Area::new(Id::unique("stinkshot-ov-actions"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            bar_frame(pal, lifted).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                ui.horizontal(|ui| {
                    if let Some(on) = add_regions
                        && theme::widgets::icon_button(
                            ui,
                            Icon::Regions,
                            tr!("overlay.tip.add_regions"),
                            on,
                        )
                        .clicked()
                    {
                        out.push(UiAction::ToggleAddRegions);
                    }
                    if let Some(on) = st.picture {
                        let r = theme::widgets::icon_button(
                            ui,
                            Icon::Crop,
                            tr!("overlay.tip.picture"),
                            on,
                        );
                        picture_btn = r.rect;
                        if r.clicked() {
                            out.push(UiAction::TogglePopup(Popup::Picture));
                        }
                    }
                    // Enabled without OCR too: the panel then explains and offers Add Language.
                    let smart_tip = super::smart_redact::button_tip(ocr);
                    if theme::widgets::icon_button(ui, Icon::Shield, &smart_tip, smart_open)
                        .clicked()
                    {
                        out.push(UiAction::FindSensitive);
                    }
                    let scan_tip = tr!("overlay.tip.scan", key = super::keys::SCAN.label);
                    if theme::widgets::icon_button(ui, Icon::Qr, &scan_tip, panels.scan).clicked() {
                        out.push(UiAction::ToggleScan);
                    }
                    let frame_tip = if panels.beautify_on {
                        tr!("overlay.tip.beautify_on", key = super::keys::BEAUTIFY.label)
                    } else {
                        tr!("overlay.tip.beautify", key = super::keys::BEAUTIFY.label)
                    };
                    if theme::widgets::icon_button(
                        ui,
                        Icon::Frame,
                        &frame_tip,
                        panels.beautify || panels.beautify_on,
                    )
                    .clicked()
                    {
                        out.push(UiAction::ToggleBeautify);
                    }
                    // What to do with the picture, apart from what is done to it.
                    separator(ui, pal);
                    let ocr_tip = if ocr {
                        tr!("overlay.tip.copy_text", key = super::keys::COPY_TEXT.label)
                    } else {
                        tr!("overlay.tip.copy_text_no_ocr").to_string()
                    };
                    let r = ui
                        .add_enabled_ui(ocr, |ui| {
                            theme::widgets::icon_button(ui, Icon::Ocr, &ocr_tip, false)
                        })
                        .inner;
                    if r.on_disabled_hover_text(&ocr_tip).clicked() {
                        out.push(UiAction::Finish(FinishAction::CopyText));
                    }
                    let pin_tip = tr!("overlay.tip.pin", key = super::keys::PIN.label);
                    if theme::widgets::icon_button(ui, Icon::Pin, &pin_tip, false).clicked() {
                        out.push(UiAction::Finish(FinishAction::Pin));
                    }
                    if st.editing {
                        save_buttons_editing(ui, out);
                    } else {
                        let save_tip = tr!("overlay.tip.save_as", key = super::keys::SAVE.label);
                        if theme::widgets::icon_button(ui, Icon::Save, &save_tip, false).clicked() {
                            out.push(UiAction::Finish(FinishAction::SaveAs));
                        }
                    }
                    if stinkshot_platform::print::SUPPORTED {
                        let tip = tr!("overlay.tip.print", key = super::keys::PRINT);
                        if theme::widgets::icon_button(ui, Icon::Print, &tip, false).clicked() {
                            out.push(UiAction::Finish(FinishAction::Print));
                        }
                    }
                    if let Some(on_enter) = edit_window {
                        let tip = if on_enter {
                            tr!("overlay.tip.edit_window_enter")
                        } else {
                            tr!("overlay.tip.edit_window")
                        };
                        if theme::widgets::icon_button(ui, Icon::OpenWindow, tip, false).clicked() {
                            out.push(UiAction::EditInWindow);
                        }
                    }
                    if let Some((record_tip, scroll_tip)) = st.region_actions {
                        use crate::state::RegionPurpose;
                        // The region goes somewhere else: not a way to finish this capture.
                        separator(ui, pal);
                        // One click from a selected region, in the record dot's red.
                        if theme::widgets::icon_button_tinted(
                            ui,
                            Icon::Record,
                            record_tip,
                            false,
                            Some(pal.danger),
                        )
                        .clicked()
                        {
                            out.push(UiAction::RegionTo(RegionPurpose::Record));
                        }
                        if theme::widgets::icon_button(ui, Icon::Scroll, scroll_tip, false)
                            .clicked()
                        {
                            out.push(UiAction::RegionTo(RegionPurpose::Scrolling));
                        }
                    }
                    separator(ui, pal);
                    if theme::widgets::icon_button(
                        ui,
                        Icon::Close,
                        tr!("overlay.tip.cancel"),
                        false,
                    )
                    .clicked()
                    {
                        out.push(UiAction::Cancel);
                    }
                    let copy_tip = if edit_window == Some(true) {
                        tr!("overlay.tip.copy_ctrl_c")
                    } else {
                        tr!("overlay.tip.copy")
                    };
                    if theme::widgets::accent_button(ui, tr!("overlay.action.copy"))
                        .on_hover_text(copy_tip)
                        .clicked()
                    {
                        out.push(UiAction::Finish(FinishAction::Copy));
                    }
                });
            });
        });
    ActionBarLayout {
        rect: resp.response.rect,
        picture_btn,
    }
}

/// Re-editing a history item: Save (back to the item), Save as Copy, Save As.
fn save_buttons_editing(ui: &mut egui::Ui, out: &mut Vec<UiAction>) {
    let buttons = [
        (
            Icon::Save,
            tr!("overlay.tip.save", key = super::keys::SAVE.label),
            FinishAction::Save,
        ),
        (
            Icon::SaveCopy,
            tr!("overlay.tip.save_copy").to_string(),
            FinishAction::SaveCopy,
        ),
        (
            Icon::SaveAs,
            tr!("overlay.tip.save_as", key = super::keys::SAVE_AS_EDITING),
            FinishAction::SaveAs,
        ),
    ];
    for (icon, tip, action) in buttons {
        if theme::widgets::icon_button(ui, icon, &tip, false).clicked() {
            out.push(UiAction::Finish(action));
        }
    }
}

/// Popup anchored under (or above) a toolbar button.
pub(super) fn popup_area(
    ctx: &Context,
    id: &str,
    anchor: Rect,
    screen: Rect,
    size_hint: Vec2,
    pal: &Palette,
    add: impl FnOnce(&mut egui::Ui),
) {
    let below = anchor.bottom() + 8.0 + size_hint.y <= screen.bottom();
    // Kept on the bar's monitor horizontally too (the bar can be dragged to an edge).
    let x = super::toolbar::popup_x(
        anchor.center().x,
        size_hint.x + 10.0,
        screen.left(),
        screen.right(),
        8.0,
    );
    let (pos, pivot) = if below {
        (Pos2::new(x, anchor.bottom() + 8.0), Align2::CENTER_TOP)
    } else {
        (Pos2::new(x, anchor.top() - 8.0), Align2::CENTER_BOTTOM)
    };
    Area::new(Id::unique(id))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .pivot(pivot)
        .show(ctx, |ui| {
            bar_frame(pal, false).show(ui, add);
        });
}

/// One round swatch button (palette and recent colors). `name` is what a screen reader
/// says ("Color 2, #FF5A52").
fn swatch(
    ui: &mut egui::Ui,
    c: [u8; 4],
    current: [u8; 4],
    (tip, name): (String, String),
    pal: &Palette,
    out: &mut Vec<UiAction>,
) {
    let (r, resp) =
        theme::widgets::swatch_button(ui, Vec2::splat(34.0), &name, Some(c[..3] == current[..3]));
    let resp = resp.on_hover_text(tip);
    ui.painter()
        .circle_filled(r.center(), 9.0, color32([c[0], c[1], c[2], 255]));
    // A hairline, so black (or any color close to the panel's) still reads as a swatch.
    ui.painter().circle_stroke(
        r.center(),
        8.5,
        egui::Stroke::new(1.0, pal.text.gamma_multiply(0.22)),
    );
    if c[..3] == current[..3] {
        ui.painter()
            .circle_stroke(r.center(), 11.5, egui::Stroke::new(1.5, pal.text));
    }
    if resp.clicked() {
        out.push(UiAction::Color(c));
    }
}

/// Palette popup: 8 swatches from config, then the recent colors (newest first).
#[allow(clippy::too_many_arguments)]
pub fn color_popup(
    ctx: &Context,
    anchor: Rect,
    screen: Rect,
    palette: &[[u8; 4]],
    recent: &[[u8; 4]],
    current: [u8; 4],
    pal: &Palette,
    out: &mut Vec<UiAction>,
) {
    // Settings allows up to 12 colors: eight to a row (keys 1-8 pick the first row).
    let rows = palette.len().div_ceil(8).max(1) as f32;
    let h = 6.0 + rows * 38.0 + if recent.is_empty() { 0.0 } else { 42.0 };
    popup_area(
        ctx,
        "stinkshot-ov-color",
        anchor,
        screen,
        Vec2::new(8.0 * 34.0, h),
        pal,
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(2.0, 4.0);
            for (row, chunk) in palette.chunks(8).enumerate() {
                ui.horizontal(|ui| {
                    for (k, c) in chunk.iter().enumerate() {
                        let n = row * 8 + k + 1;
                        let hex = super::hover::hex_string([c[0], c[1], c[2]]);
                        let labels = (
                            tr!("overlay.color.n", n = n),
                            tr!("overlay.a11y.color_n", n = n, hex = hex),
                        );
                        swatch(ui, *c, current, labels, pal, out);
                    }
                });
            }
            if !recent.is_empty() {
                ui.horizontal(|ui| {
                    // Two swatches wide, so recent colors line up under the palette.
                    let (r, _) = ui.allocate_exact_size(Vec2::new(70.0, 34.0), Sense::hover());
                    ui.painter().text(
                        Pos2::new(r.left() + 8.0, r.center().y),
                        Align2::LEFT_CENTER,
                        tr!("overlay.color.recent"),
                        FontId::proportional(12.0),
                        pal.text_secondary,
                    );
                    for c in recent {
                        let hex = super::hover::hex_string([c[0], c[1], c[2]]);
                        let tip = tr!("overlay.color.recent_hex", hex = hex);
                        swatch(ui, *c, current, (tip.clone(), tip), pal, out);
                    }
                });
            }
        },
    );
}

/// What the context bar above a selected arrow or text shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContextBar {
    Text {
        bold: bool,
        pill: bool,
        cover: bool,
        size: f32,
    },
    Arrow {
        double: bool,
        head: stinkshot_core::annotate::ArrowHead,
        curved: bool,
    },
    /// A freehand highlighter stroke: To Box.
    Highlighter,
}

/// A 30x30 option button styled like the icon buttons, its glyph drawn by `glyph`.
fn opt_button(
    ui: &mut egui::Ui,
    tip: &str,
    selected: bool,
    glyph: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (dark, accent) = theme::current(ui.ctx());
    let pal = theme::palette(dark);
    let (r, resp, hover) = theme::widgets::small_button(ui, Vec2::splat(30.0), tip, Some(selected));
    let bg = if selected {
        theme::accent_soft(accent, 56 + (24.0 * hover) as u8)
    } else if resp.is_pointer_button_down_on() {
        theme::subtle_fill(dark, 2)
    } else {
        theme::subtle_fill(dark, 1).gamma_multiply(hover)
    };
    ui.painter().rect_filled(r, 6.0, bg);
    if selected {
        ui.painter().rect_stroke(
            r,
            6.0,
            egui::Stroke::new(1.0, theme::accent_soft(accent, 140)),
            egui::StrokeKind::Inside,
        );
    }
    let ink = if selected {
        theme::accent_fg(accent, dark)
    } else {
        pal.text
    };
    glyph(ui.painter(), r.shrink(7.0), ink);
    resp.on_hover_text(tip)
}

/// A 30 px tall context bar button with a small glyph and a text label.
fn label_button(
    ui: &mut egui::Ui,
    label: &str,
    width: f32,
    glyph: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (dark, _) = theme::current(ui.ctx());
    let pal = theme::palette(dark);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, label));
    let hover = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.1);
    let bg = if resp.is_pointer_button_down_on() {
        theme::subtle_fill(dark, 2)
    } else {
        theme::subtle_fill(dark, 1).gamma_multiply(hover)
    };
    ui.painter().rect_filled(r, 6.0, bg);
    let icon = Rect::from_min_size(
        Pos2::new(r.left() + 8.0, r.center().y - 8.0),
        Vec2::splat(16.0),
    );
    glyph(ui.painter(), icon, pal.text);
    ui.painter().text(
        Pos2::new(icon.right() + 7.0, r.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        pal.text,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Freehand highlight: a thick translucent squiggle.
fn freehand_glyph(p: &egui::Painter, r: Rect, c: Color32) {
    let pts: Vec<Pos2> = (0..=12)
        .map(|i| {
            let t = i as f32 / 12.0;
            Pos2::new(
                r.left() + r.width() * t,
                r.center().y + (t * std::f32::consts::TAU).sin() * r.height() * 0.22,
            )
        })
        .collect();
    p.add(egui::Shape::line(
        pts,
        egui::Stroke::new(r.height() * 0.42, c.gamma_multiply(0.55)),
    ));
}

/// Box highlight: a translucent band with a text line through it.
fn box_glyph(p: &egui::Painter, r: Rect, c: Color32) {
    let band = Rect::from_center_size(r.center(), Vec2::new(r.width(), r.height() * 0.62));
    p.rect_filled(band, 1.5, c.gamma_multiply(0.55));
    p.line_segment(
        [
            Pos2::new(band.left() + 2.5, band.center().y),
            Pos2::new(band.right() - 2.5, band.center().y),
        ],
        egui::Stroke::new(1.4, c),
    );
}

fn arrow_glyph(
    p: &egui::Painter,
    r: Rect,
    c: Color32,
    double: bool,
    head: stinkshot_core::annotate::ArrowHead,
) {
    use stinkshot_core::annotate::ArrowHead;
    let a = Pos2::new(r.left(), r.center().y);
    let b = Pos2::new(r.right(), r.center().y);
    let stroke = egui::Stroke::new(1.6, c);
    let head_at = |tip: Pos2, dir: f32| {
        let back = tip.x - dir * 6.0;
        let (l, rr) = (Pos2::new(back, tip.y - 4.5), Pos2::new(back, tip.y + 4.5));
        match head {
            ArrowHead::Open => {
                p.line_segment([l, tip], stroke);
                p.line_segment([rr, tip], stroke);
            }
            ArrowHead::Triangle => {
                p.add(egui::Shape::convex_polygon(
                    vec![tip, l, rr],
                    c,
                    egui::Stroke::NONE,
                ));
            }
            ArrowHead::Notched => {
                let n = Pos2::new(tip.x - dir * 4.0, tip.y);
                p.add(egui::Shape::convex_polygon(
                    vec![tip, l, n],
                    c,
                    egui::Stroke::NONE,
                ));
                p.add(egui::Shape::convex_polygon(
                    vec![tip, n, rr],
                    c,
                    egui::Stroke::NONE,
                ));
            }
        }
    };
    let (sa, sb) = (
        if double { Pos2::new(a.x + 4.0, a.y) } else { a },
        Pos2::new(b.x - 4.0, b.y),
    );
    p.line_segment([sa, sb], stroke);
    head_at(b, 1.0);
    if double {
        head_at(a, -1.0);
    }
}

/// Width of the context bar's To Box button (points).
const TO_BOX_W: f32 = 78.0;

/// Small floating bar of options for the selected arrow or text (or the text being typed),
/// above `anchor` (the shape's screen rect, points), below it when there is no room.
pub fn context_bar(
    ctx: &Context,
    anchor: Rect,
    screen: Rect,
    bar: ContextBar,
    pal: &Palette,
    out: &mut Vec<UiAction>,
) {
    use super::ops::ShapeOpt;
    use stinkshot_core::annotate::ArrowHead;
    let (w, h) = match bar {
        ContextBar::Text { .. } => (5.0 * 32.0 + 40.0, 40.0),
        ContextBar::Arrow { curved, .. } => {
            ((5.0 + f32::from(u8::from(curved))) * 32.0 + 22.0, 40.0)
        }
        ContextBar::Highlighter => (TO_BOX_W + 10.0, 40.0),
    };
    let above = anchor.top() - 10.0 - h >= screen.top() + 4.0;
    let y = if above {
        anchor.top() - 10.0 - h
    } else {
        (anchor.bottom() + 10.0).min(screen.bottom() - h - 4.0)
    };
    let x = (anchor.center().x - w / 2.0).clamp(
        screen.left() + 4.0,
        (screen.right() - w - 4.0).max(screen.left() + 4.0),
    );
    Area::new(Id::unique("stinkshot-ov-context"))
        .order(Order::Foreground)
        .fixed_pos(Pos2::new(x, y))
        .show(ctx, |ui| {
            Frame::NONE
                .fill(pal.flyout.gamma_multiply(0.97))
                .stroke(egui::Stroke::new(1.0, pal.stroke))
                .corner_radius(8)
                .inner_margin(Margin::same(4))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: Color32::from_black_alpha(90),
                })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                    ui.horizontal(|ui| match bar {
                        ContextBar::Text {
                            bold,
                            pill,
                            cover,
                            size,
                        } => {
                            let tip = tr!(
                                "overlay.ctx.text_smaller",
                                px = super::shapes::step_text_size(size, false).round()
                            );
                            if opt_button(ui, &tip, false, |p, r, c| {
                                p.text(
                                    r.center(),
                                    Align2::CENTER_CENTER,
                                    "A\u{2212}",
                                    FontId::proportional(13.0),
                                    c,
                                );
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::TextSmaller));
                            }
                            let (r, _) =
                                ui.allocate_exact_size(Vec2::new(30.0, 30.0), Sense::hover());
                            ui.painter().text(
                                r.center(),
                                Align2::CENTER_CENTER,
                                format!("{}", size.round() as i32),
                                FontId::proportional(12.0),
                                pal.text_secondary,
                            );
                            let tip = tr!(
                                "overlay.ctx.text_larger",
                                px = super::shapes::step_text_size(size, true).round()
                            );
                            if opt_button(ui, &tip, false, |p, r, c| {
                                p.text(
                                    r.center(),
                                    Align2::CENTER_CENTER,
                                    "A+",
                                    FontId::proportional(15.0),
                                    c,
                                );
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::TextLarger));
                            }
                            let tip = tr!("overlay.ctx.bold", key = super::keys::BOLD.label);
                            if opt_button(ui, &tip, bold, |p, r, c| {
                                p.text(
                                    r.center(),
                                    Align2::CENTER_CENTER,
                                    "B",
                                    theme::semibold_exact(15.0),
                                    c,
                                );
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::Bold(!bold)));
                            }
                            if opt_button(ui, tr!("overlay.ctx.pill"), pill, |p, r, c| {
                                let pr = Rect::from_center_size(
                                    r.center(),
                                    Vec2::new(r.width(), r.height() * 0.62),
                                );
                                p.rect_filled(pr, pr.height() / 2.0, c);
                                p.text(
                                    pr.center(),
                                    Align2::CENTER_CENTER,
                                    "T",
                                    theme::semibold_exact(10.0),
                                    pal.flyout,
                                );
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::Pill(!pill)));
                            }
                            if opt_button(ui, tr!("overlay.ctx.cover"), cover, |p, r, c| {
                                // Lines of text with a box over them.
                                let s = r.width() / 30.0;
                                for dy in [-6.0, 0.0, 6.0] {
                                    let y = r.center().y + dy * s;
                                    p.line_segment(
                                        [
                                            Pos2::new(r.left() + 5.0 * s, y),
                                            Pos2::new(r.right() - 5.0 * s, y),
                                        ],
                                        egui::Stroke::new(1.5 * s, c.gamma_multiply(0.5)),
                                    );
                                }
                                let b = Rect::from_center_size(
                                    r.center(),
                                    Vec2::new(r.width() * 0.5, r.height() * 0.42),
                                );
                                p.rect_filled(b, 2.0 * s, c);
                                p.text(
                                    b.center(),
                                    Align2::CENTER_CENTER,
                                    "T",
                                    theme::semibold_exact(10.0),
                                    pal.flyout,
                                );
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::Cover(!cover)));
                            }
                        }
                        ContextBar::Arrow {
                            double,
                            head,
                            curved,
                        } => {
                            if opt_button(ui, tr!("overlay.ctx.one_head"), !double, |p, r, c| {
                                arrow_glyph(p, r, c, false, head)
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::Double(false)));
                            }
                            if opt_button(ui, tr!("overlay.ctx.both_heads"), double, |p, r, c| {
                                arrow_glyph(p, r, c, true, head)
                            })
                            .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::Double(true)));
                            }
                            separator(ui, pal);
                            for (h, tip) in [
                                (ArrowHead::Notched, tr!("overlay.ctx.head_notched")),
                                (ArrowHead::Triangle, tr!("overlay.ctx.head_triangle")),
                                (ArrowHead::Open, tr!("overlay.ctx.head_open")),
                            ] {
                                if opt_button(ui, tip, head == h, |p, r, c| {
                                    arrow_glyph(p, r, c, false, h)
                                })
                                .clicked()
                                {
                                    out.push(UiAction::Shape(ShapeOpt::Head(h)));
                                }
                            }
                            if curved
                                && opt_button(
                                    ui,
                                    tr!("overlay.ctx.straighten"),
                                    false,
                                    |p, r, c| {
                                        p.line_segment(
                                            [r.left_bottom(), r.right_top()],
                                            egui::Stroke::new(1.6, c),
                                        );
                                    },
                                )
                                .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::Straighten));
                            }
                        }
                        ContextBar::Highlighter => {
                            if label_button(ui, tr!("overlay.ctx.to_box"), TO_BOX_W, box_glyph)
                                .on_hover_text(tr!("overlay.ctx.to_box_tip"))
                                .clicked()
                            {
                                out.push(UiAction::Shape(ShapeOpt::ToBox));
                            }
                        }
                    });
                });
        });
}

/// Stroke width popup with preset dots.
pub fn width_popup(
    ctx: &Context,
    anchor: Rect,
    screen: Rect,
    current: f32,
    pal: &Palette,
    accent: Color32,
    out: &mut Vec<UiAction>,
) {
    popup_area(
        ctx,
        "stinkshot-ov-width",
        anchor,
        screen,
        Vec2::new(8.0 * 34.0, 44.0),
        pal,
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
            ui.horizontal(|ui| {
                for w in WIDTH_PRESETS {
                    let sel = (w - current).abs() < 0.5;
                    let name = tr!("overlay.a11y.stroke_width", n = w as i32);
                    let (r, resp) =
                        theme::widgets::swatch_button(ui, Vec2::splat(34.0), &name, Some(sel));
                    let resp = resp.on_hover_text(tr!("overlay.px", n = w as i32));
                    let (dark, _) = theme::current(ui.ctx());
                    if sel {
                        ui.painter()
                            .rect_filled(r, 6.0, theme::accent_soft(accent, 56));
                    }
                    ui.painter().circle_filled(
                        r.center(),
                        (w / 2.0).clamp(1.0, 9.0),
                        if sel {
                            theme::accent_fg(accent, dark)
                        } else {
                            pal.text
                        },
                    );
                    if resp.clicked() {
                        out.push(UiAction::Width(w));
                    }
                }
            });
        },
    );
}

pub struct ChipState<'a> {
    pub size: (i32, i32),
    pub ratio: Option<Ratio>,
    pub exact_open: bool,
    /// True on the first frame the exact editor is shown (requests focus).
    pub exact_just_opened: bool,
    pub exact_text: &'a mut String,
    pub purpose: Option<&'a str>,
    /// Aspect/exact chips only make sense while the selection can still be edited.
    pub editable: bool,
    /// Image zoom in percent while the view is zoomed or panned; clicking it fits again.
    pub zoom: Option<i32>,
}

const PRESETS: [(&str, Option<Ratio>); 4] = [
    ("", None), // "Free", localized at draw time
    ("16:9", Some((16, 9))),
    ("4:3", Some((4, 3))),
    ("1:1", Some((1, 1))),
];

/// Size label and presets chip above the selection (design: "760 x 420" + "Free . 16:9 . 1:1 . Exact").
pub fn size_chips(
    ctx: &Context,
    pos: Pos2,
    st: &mut ChipState,
    pal: &Palette,
    accent: Color32,
    out: &mut Vec<UiAction>,
) {
    Area::new(Id::unique("stinkshot-ov-chips"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
            let accent_fg = theme::accent_fg(accent, theme::current(ctx).0);
            ui.horizontal(|ui| {
                let chip = |pal: &Palette| {
                    Frame::NONE
                        .fill(pal.flyout.gamma_multiply(0.94))
                        .stroke(egui::Stroke::new(1.0, pal.stroke))
                        .corner_radius(6)
                        .inner_margin(Margin::symmetric(9, 4))
                };
                chip(pal).show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("{} \u{d7} {}", st.size.0, st.size.1))
                            .size(12.0)
                            .color(pal.text),
                    );
                });
                if let Some(z) = st.zoom {
                    let r = chip(pal)
                        .show(ui, |ui| {
                            ui.label(RichText::new(format!("{z}%")).size(12.0).color(accent_fg));
                        })
                        .response
                        .interact(Sense::click())
                        .on_hover_text(tr!(
                            "overlay.chip.zoom_tip",
                            key = super::keys::ZOOM_FIT.label
                        ));
                    if r.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if r.clicked() {
                        out.push(UiAction::ZoomFit);
                    }
                }
                if st.editable {
                    chip(pal).show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                        ui.horizontal(|ui| {
                            if st.exact_open {
                                let te = egui::TextEdit::singleline(st.exact_text)
                                    .desired_width(92.0)
                                    .hint_text("1280 \u{d7} 720")
                                    .font(egui::FontId::proportional(12.0));
                                let resp = ui.add(te);
                                if st.exact_just_opened {
                                    resp.request_focus();
                                }
                                let enter = resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if enter {
                                    match super::selection::parse_exact_size(st.exact_text) {
                                        Some((w, h)) => out.push(UiAction::ExactSize(w, h)),
                                        None => out.push(UiAction::CloseExact),
                                    }
                                } else if resp.lost_focus() {
                                    out.push(UiAction::CloseExact);
                                }
                                return;
                            }
                            for (i, (label, ratio)) in PRESETS.iter().enumerate() {
                                if i > 0 {
                                    ui.label(
                                        RichText::new("\u{b7}").size(12.0).color(pal.text_tertiary),
                                    );
                                }
                                let active = st.ratio == *ratio;
                                let color = if active {
                                    accent_fg
                                } else {
                                    pal.text_secondary
                                };
                                let label = if ratio.is_none() {
                                    tr!("overlay.chip.free")
                                } else {
                                    label
                                };
                                let r = ui.add(
                                    egui::Label::new(RichText::new(label).size(12.0).color(color))
                                        .sense(Sense::click()),
                                );
                                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    out.push(UiAction::Ratio(*ratio));
                                }
                            }
                            ui.label(RichText::new("\u{b7}").size(12.0).color(pal.text_tertiary));
                            let r = ui.add(
                                egui::Label::new(
                                    RichText::new(tr!("overlay.chip.exact"))
                                        .size(12.0)
                                        .color(pal.text_secondary),
                                )
                                .sense(Sense::click()),
                            );
                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                out.push(UiAction::OpenExact);
                            }
                        });
                    });
                }
                if let Some(p) = st.purpose {
                    chip(pal).show(ui, |ui| {
                        ui.label(RichText::new(p).size(12.0).color(accent_fg));
                    });
                }
            });
        });
}

/// A `hint_bar` key that shows the logo spinner instead of a key (a wait, like Reading Text).
pub const LOADING: &str = "\u{1}";

/// How faint the hint bar's keys get while the pointer or the selection is near it.
pub const HINT_FADED: f32 = 0.15;
/// How near (points) the pointer or the selection must come to fade the hint bar.
pub const HINT_NEAR: f32 = 48.0;

/// Should the hint bar (last drawn at `bar`) fade? Yes while the selection comes within
/// `HINT_NEAR` of it, or the pointer does. Only moving the pointer does not fade a bar that
/// holds the mode strip, which the pointer may be heading for; dragging does.
pub fn hint_should_fade(
    bar: Rect,
    pointer: Option<Pos2>,
    selection: Option<Rect>,
    dragging: bool,
    has_strip: bool,
) -> bool {
    let near = bar.expand(HINT_NEAR);
    let pointer_near = pointer.is_some_and(|p| near.contains(p)) && (dragging || !has_strip);
    pointer_near || selection.is_some_and(|s| near.intersects(s))
}

/// Top-center hint bar; `items` are (key, action) pairs with the key emphasised. `strip`
/// leads it with the capture mode switcher. `fade` (1 = solid, down to `HINT_FADED`) applies
/// to the keys, and to the frame when nothing else is in it: status text (`leading`) and the
/// strip stay readable. Returns the bar's rect.
#[allow(clippy::too_many_arguments)]
pub fn hint_bar(
    ctx: &Context,
    center_top: Pos2,
    leading: Option<&str>,
    items: &[(&str, &str)],
    strip: Option<&ModeStrip>,
    fade: f32,
    pal: &Palette,
    accent: Color32,
    out: &mut Vec<UiAction>,
) -> Rect {
    let frame_alpha = if leading.is_some() || strip.is_some() {
        1.0
    } else {
        fade
    };
    Area::new(Id::unique("stinkshot-ov-hint"))
        .order(Order::Foreground)
        .fixed_pos(center_top)
        .pivot(Align2::CENTER_TOP)
        .interactable(strip.is_some())
        .show(ctx, |ui| {
            Frame::NONE
                .fill(pal.flyout.gamma_multiply(0.9 * frame_alpha))
                .stroke(egui::Stroke::new(
                    1.0,
                    pal.stroke.gamma_multiply(frame_alpha),
                ))
                .corner_radius(8)
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(14.0, 0.0);
                    ui.horizontal(|ui| {
                        let accent_fg = theme::accent_fg(accent, theme::current(ui.ctx()).0);
                        if let Some(s) = strip {
                            mode_strip(ui, s, pal, out);
                        }
                        if let Some(l) = leading {
                            ui.label(
                                RichText::new(l)
                                    .font(theme::semibold_exact(12.0))
                                    .color(accent_fg),
                            );
                        }
                        for (k, v) in items {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if *k == LOADING {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    crate::logo_anim::spinner(ui, 15.0);
                                } else {
                                    ui.label(
                                        RichText::new(*k)
                                            .font(theme::semibold_exact(12.0))
                                            .color(pal.text.gamma_multiply(fade)),
                                    );
                                }
                                ui.label(
                                    RichText::new(*v)
                                        .size(12.0)
                                        .color(pal.text_secondary.gamma_multiply(fade)),
                                );
                            });
                        }
                    });
                });
        })
        .response
        .rect
}

/// Segmented capture mode switcher: Region | Window | ... | Copy Text.
fn mode_strip(ui: &mut egui::Ui, s: &ModeStrip, pal: &Palette, out: &mut Vec<UiAction>) {
    let (dark, accent) = theme::current(ui.ctx());
    let font = FontId::proportional(12.0);
    Frame::NONE
        .fill(theme::subtle_fill(dark, 1).gamma_multiply(0.7))
        .corner_radius(6)
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
            ui.horizontal(|ui| {
                for (i, mode) in CaptureMode::ALL.into_iter().enumerate() {
                    let enabled = mode != CaptureMode::CopyText || s.ocr;
                    let selected = s.active == mode;
                    let galley = ui.painter().layout_no_wrap(
                        mode.label().to_owned(),
                        font.clone(),
                        pal.text,
                    );
                    let size = Vec2::new(galley.size().x + 16.0, 22.0);
                    let tip = if enabled {
                        s.tips.get(i).cloned().unwrap_or_default()
                    } else {
                        tr!("overlay.tip.copy_text_no_ocr").to_string()
                    };
                    let resp = ui
                        .add_enabled_ui(enabled, |ui| {
                            let (r, resp, hover) =
                                theme::widgets::small_button(ui, size, &tip, Some(selected));
                            crate::a11y::role(&resp, egui::accesskit::Role::RadioButton);
                            let bg = if selected {
                                theme::accent_soft(accent, 70)
                            } else if resp.is_pointer_button_down_on() {
                                theme::subtle_fill(dark, 2)
                            } else {
                                theme::subtle_fill(dark, 1).gamma_multiply(hover)
                            };
                            ui.painter().rect_filled(r, 5.0, bg);
                            let ink = if !enabled {
                                pal.text_tertiary.gamma_multiply(0.7)
                            } else if selected {
                                theme::accent_fg(accent, dark)
                            } else {
                                pal.text_secondary.lerp_to_gamma(pal.text, hover)
                            };
                            ui.painter()
                                .galley(r.center() - galley.size() / 2.0, galley, ink);
                            resp
                        })
                        .inner;
                    let clicked = resp
                        .on_hover_text(&tip)
                        .on_disabled_hover_text(&tip)
                        .clicked();
                    if clicked && !selected {
                        out.push(UiAction::Mode(mode));
                    }
                }
            });
        });
}

/// Loupe info plate: coordinates, scale, hex swatch. `flash` = (text, ok) right after C:
/// "Copied #CE9178" replaces the "C to Copy" hint for a moment.
#[allow(clippy::too_many_arguments)]
pub fn loupe_plate(
    ctx: &Context,
    pos: Pos2,
    xy: (i32, i32),
    scale_pct: i32,
    hex: &str,
    rgb: [u8; 3],
    flash: Option<(&str, bool)>,
    pal: &Palette,
    accent: Color32,
) {
    let (dark, _) = theme::current(ctx);
    Area::new(Id::unique("stinkshot-ov-loupe-plate"))
        .order(Order::Tooltip)
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(pal.flyout.gamma_multiply(0.94))
                .stroke(egui::Stroke::new(1.0, pal.stroke))
                .corner_radius(8)
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 3.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(
                                RichText::new(tr!("overlay.loupe.xy", x = xy.0, y = xy.1))
                                    .size(12.0)
                                    .color(pal.text),
                            );
                            ui.label(
                                RichText::new(format!("@ {scale_pct}%"))
                                    .size(12.0)
                                    .color(pal.text_tertiary),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                            ui.painter().rect_filled(
                                r,
                                2.0,
                                Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                            );
                            match flash {
                                Some((text, ok)) => {
                                    let col = if ok {
                                        theme::accent_fg(accent, dark)
                                    } else {
                                        pal.danger
                                    };
                                    ui.label(
                                        RichText::new(text)
                                            .font(theme::semibold_exact(12.0))
                                            .color(col),
                                    );
                                }
                                None => {
                                    ui.label(RichText::new(hex).size(12.0).color(pal.text));
                                    ui.label(
                                        RichText::new(tr!("overlay.loupe.c_to_copy"))
                                            .size(12.0)
                                            .color(pal.text_tertiary),
                                    );
                                }
                            }
                        });
                    });
                });
        });
}

/// Element label chip next to the hover highlight (same look as the size chip).
pub fn element_chip(ctx: &Context, pos: Pos2, text: &str, pal: &Palette) {
    Area::new(Id::unique("stinkshot-ov-element"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(pal.flyout.gamma_multiply(0.94))
                .stroke(egui::Stroke::new(1.0, pal.stroke))
                .corner_radius(6)
                .inner_margin(Margin::symmetric(9, 4))
                .show(ui, |ui| {
                    ui.label(RichText::new(text).size(12.0).color(pal.text));
                });
        });
}

/// Measured size of one cheat-sheet group, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SheetGroup {
    pub key_w: f32,
    pub what_w: f32,
    pub title_w: f32,
    pub rows: usize,
}

const SHEET_KEY_GAP: f32 = 10.0;
const SHEET_COL_GAP: f32 = 32.0;
const SHEET_GROUP_GAP: f32 = 18.0;
/// More columns than this read as a wall of text; short groups stack instead.
const SHEET_MAX_COLS: usize = 4;
const SHEET_ROW_H: f32 = 16.0;
const SHEET_ROW_GAP: f32 = 5.0;
const SHEET_TITLE_H: f32 = 18.0;

/// Width of a column holding these groups: they share one key column so the rows line up.
fn sheet_col_width(col: &[SheetGroup]) -> (f32, f32) {
    let max = |f: fn(&SheetGroup) -> f32| col.iter().map(f).fold(0.0_f32, f32::max);
    let key_w = max(|g| g.key_w);
    (
        key_w,
        (key_w + SHEET_KEY_GAP + max(|g| g.what_w)).max(max(|g| g.title_w)),
    )
}

fn sheet_col_height(col: &[SheetGroup]) -> f32 {
    col.iter()
        .map(|g| SHEET_TITLE_H + 2.0 + g.rows as f32 * (SHEET_ROW_H + SHEET_ROW_GAP))
        .sum::<f32>()
        + SHEET_GROUP_GAP * col.len().saturating_sub(1) as f32
}

/// Groups per column, in order. One group per column when that fits in `max_w`; otherwise the
/// split into stacked columns that fits and is shortest (fewest columns on a tie), so short
/// groups share a column instead of leaving holes. Nothing fits: a single column.
pub fn sheet_layout(groups: &[SheetGroup], max_w: f32) -> Vec<usize> {
    let n = groups.len();
    if n == 0 {
        return Vec::new();
    }
    // Bit i set: a column break after group i.
    let split = |mask: u32| -> Vec<usize> {
        let mut out = Vec::new();
        let mut len = 0;
        for i in 0..n {
            len += 1;
            if i + 1 == n || mask & (1 << i) != 0 {
                out.push(len);
                len = 0;
            }
        }
        out
    };
    let size = |cols: &[usize]| -> (f32, f32) {
        let mut at = 0;
        let (mut w, mut h) = (0.0_f32, 0.0_f32);
        for &len in cols {
            let col = &groups[at..at + len];
            w += sheet_col_width(col).1;
            h = h.max(sheet_col_height(col));
            at += len;
        }
        (w + SHEET_COL_GAP * cols.len().saturating_sub(1) as f32, h)
    };
    let all = split(u32::MAX);
    if all.len() <= SHEET_MAX_COLS && size(&all).0 <= max_w {
        return all;
    }
    let mut best: Option<(f32, Vec<usize>)> = None;
    for mask in 0..(1u32 << (n - 1).min(16)) {
        let cols = split(mask);
        let (w, h) = size(&cols);
        if w > max_w || cols.len() > SHEET_MAX_COLS {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bh, bc)) => h < *bh || (h == *bh && cols.len() < bc.len()),
        };
        if better {
            best = Some((h, cols));
        }
    }
    best.map_or_else(|| vec![n], |(_, cols)| cols)
}

/// F1 / ? cheat sheet: the overlay's shortcuts in columns sized to their text, centered on the
/// monitor or editor window (`max` logical px). Short groups stack when one row is too wide, and
/// the body scrolls by `scroll` points when the window is too short. Returns the scroll limit.
pub fn shortcut_sheet(
    ctx: &Context,
    center: Pos2,
    max: Vec2,
    groups: &super::keys::Sheet,
    scroll: f32,
    pal: &Palette,
    accent: Color32,
) -> f32 {
    const MARGIN_X: i8 = 22;
    const MARGIN_Y: i8 = 18;
    let key_font = theme::semibold_exact(12.0);
    let what_font = FontId::proportional(12.0);
    let mut scroll_max = 0.0;
    Area::new(Id::unique("stinkshot-ov-shortcuts"))
        .order(Order::Tooltip)
        .fixed_pos(center)
        .pivot(Align2::CENTER_CENTER)
        .interactable(false)
        // egui's default area size would cap the sheet on its first frame, and it never grows.
        .default_size(max)
        .show(ctx, |ui| {
            ui.set_max_size(max);
            let measure = |t: &str, f: &FontId| {
                ui.painter()
                    .layout_no_wrap(t.to_owned(), f.clone(), pal.text)
                    .size()
                    .x
                    .ceil()
            };
            let sizes: Vec<SheetGroup> = groups
                .iter()
                .map(|(title, rows)| SheetGroup {
                    key_w: rows
                        .iter()
                        .map(|(k, _)| measure(k, &key_font))
                        .fold(0.0_f32, f32::max),
                    what_w: rows
                        .iter()
                        .map(|(_, w)| measure(w, &what_font))
                        .fold(0.0_f32, f32::max),
                    title_w: measure(title, &theme::semibold_exact(13.0)),
                    rows: rows.len(),
                })
                .collect();
            let room = max.x - 32.0 - 2.0 * MARGIN_X as f32;
            let layout = sheet_layout(&sizes, room);
            // Header (title row and its gap) plus margins leave this much height for the body.
            let body_h = (max.y - 32.0 - 2.0 * MARGIN_Y as f32 - 34.0).max(80.0);
            let content_h = {
                let mut at = 0;
                let mut h = 0.0_f32;
                for &len in &layout {
                    h = h.max(sheet_col_height(&sizes[at..at + len]));
                    at += len;
                }
                h
            };
            Frame::NONE
                .fill(pal.flyout)
                .stroke(egui::Stroke::new(1.0, pal.stroke))
                .corner_radius(10)
                .inner_margin(Margin::symmetric(MARGIN_X, MARGIN_Y))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 8],
                    blur: 24,
                    spread: 0,
                    color: Color32::from_black_alpha(115),
                })
                .show(ui, |ui| {
                    let accent_fg = theme::accent_fg(accent, theme::current(ui.ctx()).0);
                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tr!("overlay.help.title"))
                                .font(theme::semibold_exact(15.0))
                                .color(pal.text),
                        );
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new(tr!("overlay.help.close_hint"))
                                .size(12.0)
                                .color(pal.text_tertiary),
                        );
                    });
                    ui.add_space(8.0);
                    let out = egui::ScrollArea::vertical()
                        .id_salt("stinkshot-ov-shortcuts-body")
                        .max_height(body_h)
                        .min_scrolled_height(body_h.min(content_h + 4.0))
                        .vertical_scroll_offset(scroll)
                        .show(ui, |ui| {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(SHEET_COL_GAP, 0.0);
                                let mut at = 0;
                                for &len in &layout {
                                    let (key_w, col_w) = sheet_col_width(&sizes[at..at + len]);
                                    ui.vertical(|ui| {
                                        ui.set_width(col_w);
                                        ui.spacing_mut().item_spacing =
                                            Vec2::new(0.0, SHEET_ROW_GAP);
                                        for (i, (title, rows)) in
                                            groups[at..at + len].iter().enumerate()
                                        {
                                            if i > 0 {
                                                ui.add_space(SHEET_GROUP_GAP - SHEET_ROW_GAP);
                                            }
                                            ui.label(
                                                RichText::new(*title)
                                                    .font(theme::semibold_exact(13.0))
                                                    .color(accent_fg),
                                            );
                                            ui.add_space(2.0);
                                            for (keys, what) in rows {
                                                // Painted, not laid out: every row is exactly SHEET_ROW_H.
                                                let (r, _) = ui.allocate_exact_size(
                                                    Vec2::new(col_w, SHEET_ROW_H),
                                                    Sense::hover(),
                                                );
                                                ui.painter().text(
                                                    r.left_center(),
                                                    Align2::LEFT_CENTER,
                                                    keys,
                                                    key_font.clone(),
                                                    pal.text,
                                                );
                                                ui.painter().text(
                                                    r.left_center()
                                                        + Vec2::new(key_w + SHEET_KEY_GAP, 0.0),
                                                    Align2::LEFT_CENTER,
                                                    *what,
                                                    what_font.clone(),
                                                    pal.text_secondary,
                                                );
                                            }
                                        }
                                    });
                                    at += len;
                                }
                            });
                        });
                    scroll_max = (out.content_size.y - out.inner_rect.height()).max(0.0);
                });
        });
    scroll_max
}

/// Small centered pill ("Saving...") shown while the final flatten runs.
pub fn busy_pill(ctx: &Context, center: Pos2, pal: &Palette) {
    Area::new(Id::unique("stinkshot-ov-busy"))
        .order(Order::Tooltip)
        .fixed_pos(center)
        .pivot(Align2::CENTER_CENTER)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(pal.flyout.gamma_multiply(0.96))
                .stroke(egui::Stroke::new(1.0, pal.stroke))
                .corner_radius(8)
                .inner_margin(Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        crate::logo_anim::spinner(ui, 16.0);
                        ui.label(
                            RichText::new(tr!("overlay.busy.finishing"))
                                .size(13.0)
                                .color(pal.text),
                        );
                    });
                });
        });
}

#[cfg(test)]
mod sheet_tests {
    use super::{SHEET_MAX_COLS, SheetGroup, sheet_layout};

    fn g(rows: usize) -> SheetGroup {
        SheetGroup {
            key_w: 90.0,
            what_w: 136.0,
            title_w: 40.0,
            rows,
        }
    }

    #[test]
    fn sheet_stacks_short_groups_when_one_row_is_too_wide() {
        // Each column is 236 wide with a 32 gap.
        let four = [g(8), g(8), g(8), g(8)];
        // 1920 px at 100 %: one row.
        assert_eq!(sheet_layout(&four, 1920.0 - 76.0), vec![1, 1, 1, 1]);
        // 1280 px at 125 % or 1920 px at 200 %: only three columns fit, so the groups pair up
        // (as tall as three columns with one pair, and narrower).
        assert_eq!(sheet_layout(&four, 1024.0 - 76.0), vec![2, 2]);
        // Six groups never make more than four columns, however wide the screen.
        let six = [g(11), g(17), g(15), g(8), g(5), g(8)];
        let cols = sheet_layout(&six, 3840.0);
        assert!(cols.len() <= SHEET_MAX_COLS, "{cols:?}");
        assert_eq!(cols.iter().sum::<usize>(), 6);
        // Absurdly narrow: one column.
        assert_eq!(sheet_layout(&four, 300.0), vec![4]);
        // The region-only sheet has two groups.
        assert_eq!(sheet_layout(&four[..2], 960.0 - 76.0), vec![1, 1]);
        assert!(sheet_layout(&[], 500.0).is_empty());
    }

    #[test]
    fn hint_bar_fades_when_things_come_near() {
        use super::hint_should_fade as fade;
        use egui::{Pos2, Rect, Vec2};
        let bar = Rect::from_min_size(Pos2::new(500.0, 18.0), Vec2::new(600.0, 30.0));
        let far = Pos2::new(800.0, 400.0);
        let near = Pos2::new(800.0, 90.0); // 42 below the bar
        assert!(!fade(bar, Some(far), None, false, false));
        assert!(fade(bar, Some(near), None, false, false));
        // With the mode strip, moving the pointer up to it keeps it solid; dragging fades.
        assert!(!fade(bar, Some(near), None, false, true));
        assert!(fade(bar, Some(near), None, true, true));
        // A selection reaching within 48 pt fades it wherever the pointer is.
        let sel = Rect::from_min_size(Pos2::new(700.0, 80.0), Vec2::new(200.0, 200.0));
        assert!(fade(bar, Some(far), Some(sel), false, true));
        let low = sel.translate(Vec2::new(0.0, 40.0));
        assert!(!fade(bar, Some(far), Some(low), false, false));
        assert!(!fade(bar, None, None, true, false));
    }

    #[test]
    fn editor_sheet_pairs_its_short_groups() {
        // Tools, Edit, Crop, Arrange, View, Finish in a window with room for four columns.
        let six = [g(13), g(12), g(4), g(4), g(7), g(4)];
        assert_eq!(
            sheet_layout(&six, 4.0 * 236.0 + 3.0 * 32.0),
            vec![1, 1, 2, 2]
        );
    }
}
