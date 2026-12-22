//! Offscreen renders of the overlay's panels and bars in the pseudo locale, for spotting
//! clipped or overflowing text without opening a real overlay (which is excluded from
//! capture). Ignored by default because it switches the global language:
//! `STINKSHOT_SHOTS_DIR=<dir> cargo test -p stinkshot pseudo_shots -- --ignored`.
//! `STINKSHOT_SHOTS_LANG=es` renders a translation instead of pseudo.

use eframe::egui_wgpu::{self, wgpu};
use egui::{Align2, Color32, Context, Pos2, Rect, Vec2};
use stinkshot_core::PxRect;
use stinkshot_core::beautify::Beautify;
use stinkshot_core::codes::Code;
use stinkshot_core::color::ColorFormat;
use stinkshot_core::fonts::Fonts;
use stinkshot_core::sensitive::{Finding, SensitiveKind};
use stinkshot_core::table::Table;

use super::scan::{ScanResult, ScanView};
use super::shapes::Tool;
use super::smart_redact::{PanelView, RedactStyle, Review};
use super::ui::{self, ActionBarState, BarInfo, ContextBar};
use crate::theme;

type Scene = Box<dyn Fn(&Context)>;

/// One hint bar variant (see the "modes" scenes).
fn modes_scene(variant: u8) -> Scene {
    Box::new(move |ctx| {
        let pal = theme::palette(true);
        let accent = Color32::from_rgb(0x4c, 0xc2, 0xff);
        let items = [
            (
                crate::l10n::tr!("overlay.keys.k.drag"),
                crate::l10n::tr!("overlay.hint.region"),
            ),
            (
                crate::l10n::tr!("overlay.keys.k.click"),
                crate::l10n::tr!("overlay.keys.window_or_element"),
            ),
            ("Esc", crate::l10n::tr!("overlay.hint.cancel")),
            ("?", crate::l10n::tr!("overlay.hint.shortcuts")),
        ];
        let hk = stinkshot_core::config::Hotkeys::default();
        let strip = ui::ModeStrip {
            active: if variant == 0 {
                ui::CaptureMode::Region
            } else {
                ui::CaptureMode::Scrolling
            },
            ocr: variant != 0,
            tips: ui::CaptureMode::ALL
                .iter()
                .map(|m| m.tip(m.hotkey(&hk)))
                .collect(),
        };
        let lead = super::hover::purpose_label(crate::state::RegionPurpose::Scrolling);
        let (lead, strip, fade) = match variant {
            0 => (None, Some(&strip), 1.0),
            1 => (Some(lead), Some(&strip), 1.0),
            2 => (Some(lead), None, ui::HINT_FADED),
            _ => (None, None, ui::HINT_FADED),
        };
        ui::hint_bar(
            ctx,
            Pos2::new(650.0, 12.0),
            lead,
            &items,
            strip,
            fade,
            pal,
            accent,
            &mut Vec::new(),
        );
    })
}

fn scenes() -> Vec<(&'static str, Vec2, Scene)> {
    let accent = Color32::from_rgb(0x4c, 0xc2, 0xff);
    let pal = || theme::palette(true);
    let at = Pos2::new(16.0, 16.0);
    vec![
        (
            "bars",
            Vec2::new(1500.0, 260.0),
            Box::new(move |ctx| {
                let info = BarInfo {
                    tool: Tool::Arrow,
                    color: [230, 60, 60, 255],
                    width: 4.0,
                    has_stroke: true,
                    picking: false,
                    highlight_box: None,
                    stamp: None,
                    choosing_stamp: false,
                };
                ui::tool_bar(ctx, at, &info, pal(), false, &mut Vec::new());
                let st = ActionBarState {
                    ocr: true,
                    add_regions: Some(false),
                    edit_window: Some(false),
                    ..Default::default()
                };
                ui::action_bar(
                    ctx,
                    Pos2::new(16.0, 70.0),
                    pal(),
                    st,
                    false,
                    &mut Vec::new(),
                );
                let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1500.0, 260.0));
                let text = ContextBar::Text {
                    bold: false,
                    pill: false,
                    cover: false,
                    size: 20.0,
                };
                let anchor = Rect::from_min_size(Pos2::new(16.0, 130.0), Vec2::new(10.0, 10.0));
                ui::context_bar(ctx, anchor, screen, text, pal(), &mut Vec::new());
                let mut exact = String::new();
                let mut chips = ui::ChipState {
                    size: (760, 420),
                    ratio: None,
                    exact_open: false,
                    exact_just_opened: false,
                    exact_text: &mut exact,
                    purpose: Some(super::hover::purpose_label(
                        crate::state::RegionPurpose::Record,
                    )),
                    editable: true,
                    zoom: Some(150),
                };
                ui::size_chips(
                    ctx,
                    Pos2::new(16.0, 200.0),
                    &mut chips,
                    pal(),
                    accent,
                    &mut Vec::new(),
                );
            }),
        ),
        (
            "hints",
            Vec2::new(1500.0, 140.0),
            Box::new(move |ctx| {
                let items = [
                    (
                        crate::l10n::tr!("overlay.keys.k.drag"),
                        crate::l10n::tr!("overlay.hint.region"),
                    ),
                    (
                        crate::l10n::tr!("overlay.keys.k.click"),
                        crate::l10n::tr!("overlay.keys.window_or_element"),
                    ),
                    (
                        crate::l10n::tr!("overlay.keys.k.wheel"),
                        crate::l10n::tr!("overlay.hint.parent_child"),
                    ),
                    ("Enter", crate::l10n::tr!("overlay.hint.select_highlight")),
                    ("Esc", crate::l10n::tr!("overlay.hint.cancel")),
                    ("?", crate::l10n::tr!("overlay.hint.shortcuts")),
                ];
                let lead = crate::l10n::tr!("overlay.notice.discard_prompt");
                ui::hint_bar(
                    ctx,
                    Pos2::new(750.0, 16.0),
                    Some(lead),
                    &items,
                    None,
                    1.0,
                    pal(),
                    accent,
                    &mut Vec::new(),
                );
                ui::loupe_plate(
                    ctx,
                    Pos2::new(16.0, 70.0),
                    (1234, 567),
                    150,
                    "#CE9178",
                    [0xce, 0x91, 0x78],
                    None,
                    pal(),
                    accent,
                );
                let label = super::snap_label_text("Pane", "Files", 1, 4);
                ui::element_chip(ctx, Pos2::new(300.0, 80.0), &label, pal());
            }),
        ),
        (
            "help",
            Vec2::new(1920.0, 1000.0),
            Box::new(move |ctx| {
                let mut sheet = super::keys::sheet(super::keys::SheetFor::Capture);
                super::keys::add_region_actions(
                    &mut sheet,
                    &stinkshot_core::config::Hotkeys::default(),
                );
                ui::shortcut_sheet(
                    ctx,
                    Pos2::new(960.0, 500.0),
                    Vec2::new(1920.0, 1000.0),
                    &sheet,
                    0.0,
                    pal(),
                    accent,
                );
            }),
        ),
        (
            "beautify",
            Vec2::new(420.0, 760.0),
            Box::new(move |ctx| {
                let note = super::beautify_panel::fit_note(
                    stinkshot_core::beautify::Fit::PaddingOnly,
                    stinkshot_core::beautify::Aspect::Wide,
                );
                let b = Beautify {
                    enabled: true,
                    ..Default::default()
                };
                super::beautify_panel::panel(
                    ctx,
                    ctx.content_rect(),
                    at,
                    Align2::LEFT_TOP,
                    &b,
                    None,
                    note.as_deref(),
                    pal(),
                    &mut Vec::new(),
                );
            }),
        ),
        (
            "scan",
            Vec2::new(420.0, 560.0),
            Box::new(move |ctx| {
                let result = ScanResult {
                    codes: vec![Code {
                        format: "QR Code",
                        text: "https://example.com/a/long/path".into(),
                        rect: PxRect::new(0, 0, 10, 10),
                    }],
                    text: Some("Item  Qty  Price\nApples  3  $1.20\nPears  5  $0.90\nA very long item name  12  $14.00".into()),
                    table: Some(Table {
                        rows: [
                            ["Item", "Qty", "Price"],
                            ["Apples", "3", "$1.20"],
                            ["Pears", "5", "$0.90"],
                            ["A very long item name", "12", "$14.00"],
                        ]
                        .iter()
                        .map(|r| r.iter().map(|c| c.to_string()).collect())
                        .collect(),
                        columns: 3,
                    }),
                    ocr_failed: false,
                };
                let view = ScanView::Ready {
                    result: &result,
                    copied: None,
                    ocr: true,
                };
                super::scan::panel(ctx, at, Align2::LEFT_TOP, &view, pal(), &mut Vec::new());
            }),
        ),
        (
            "redact",
            Vec2::new(420.0, 460.0),
            Box::new(move |ctx| {
                let kinds = [
                    SensitiveKind::Ssn,
                    SensitiveKind::Email,
                    SensitiveKind::Card,
                    SensitiveKind::Secret,
                ];
                let review = Review {
                    findings: kinds
                        .iter()
                        .map(|k| Finding {
                            kind: *k,
                            preview: "j\u{2022}\u{2022}\u{2022}@example.com".into(),
                            rect: PxRect::new(0, 0, 10, 10),
                        })
                        .collect(),
                    on: vec![true; 4],
                    hovered: None,
                    style: RedactStyle::Box,
                };
                let view = PanelView::Review(&review);
                super::smart_redact::panel(
                    ctx,
                    at,
                    Align2::LEFT_TOP,
                    &view,
                    pal(),
                    accent,
                    &mut Vec::new(),
                );
            }),
        ),
        (
            // The editor's action bar and its Picture popup.
            "picture",
            Vec2::new(760.0, 170.0),
            Box::new(move |ctx| {
                let st = ActionBarState {
                    ocr: true,
                    editing: true,
                    picture: Some(true),
                    ..Default::default()
                };
                let at = Pos2::new(120.0, 16.0);
                let bar = ui::action_bar(ctx, at, pal(), st, false, &mut Vec::new());
                let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 170.0));
                let mut f = super::picture_tools::SizeFields::new((1920, 1080), true);
                super::picture_tools::popup(
                    ctx,
                    bar.picture_btn,
                    screen,
                    &mut f,
                    false,
                    pal(),
                    &mut Vec::new(),
                );
            }),
        ),
        (
            "stamps",
            Vec2::new(760.0, 270.0),
            Box::new(move |ctx| {
                let info = BarInfo {
                    tool: Tool::Stamp,
                    color: [230, 60, 60, 255],
                    width: 4.0,
                    has_stroke: false,
                    picking: false,
                    highlight_box: None,
                    stamp: Some(None),
                    choosing_stamp: true,
                };
                let lay = ui::tool_bar(
                    ctx,
                    Pos2::new(8.0, 12.0),
                    &info,
                    pal(),
                    false,
                    &mut Vec::new(),
                );
                let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 270.0));
                super::stamps::popup_drawn(ctx, (lay.stamp_btn, screen), pal());
            }),
        ),
        // Before a selection the mode strip leads the hint bar (Region active, no OCR so
        // Copy Text is disabled; then Scrolling active with its status). Then the bar faded
        // because the pointer or the selection is near: with a status, and keys only.
        ("modes", Vec2::new(1300.0, 60.0), modes_scene(0)),
        ("modes_scroll", Vec2::new(1300.0, 60.0), modes_scene(1)),
        (
            "hints_faded_status",
            Vec2::new(1300.0, 60.0),
            modes_scene(2),
        ),
        ("hints_faded", Vec2::new(1300.0, 60.0), modes_scene(3)),
        (
            // The action bar with Record and Scroll Capture This Area, the Finishing pill,
            // and both no-OCR panels. (Named "more" from when those two sat in a menu.)
            "more",
            Vec2::new(1100.0, 300.0),
            Box::new(move |ctx| {
                let st = ActionBarState {
                    ocr: false,
                    add_regions: Some(false),
                    edit_window: Some(false),
                    region_actions: Some((
                        "Record This Area (Ctrl+Alt+R)",
                        "Scroll Capture This Area",
                    )),
                    ..Default::default()
                };
                ui::action_bar(
                    ctx,
                    Pos2::new(16.0, 16.0),
                    pal(),
                    st,
                    false,
                    &mut Vec::new(),
                );
                ui::busy_pill(ctx, Pos2::new(160.0, 220.0), pal());
                let view = PanelView::NoOcr;
                super::smart_redact::panel(
                    ctx,
                    Pos2::new(440.0, 16.0),
                    Align2::LEFT_TOP,
                    &view,
                    pal(),
                    accent,
                    &mut Vec::new(),
                );
                let result = ScanResult {
                    codes: Vec::new(),
                    text: None,
                    table: None,
                    ocr_failed: false,
                };
                let view = ScanView::Ready {
                    result: &result,
                    copied: None,
                    ocr: false,
                };
                super::scan::panel(
                    ctx,
                    Pos2::new(770.0, 16.0),
                    Align2::LEFT_TOP,
                    &view,
                    pal(),
                    &mut Vec::new(),
                );
            }),
        ),
        (
            "icons",
            Vec2::new(760.0, 150.0),
            Box::new(move |ctx| {
                use crate::theme::Icon;
                egui::Area::new(egui::Id::unique("icons"))
                    .fixed_pos(Pos2::ZERO)
                    .show(ctx, |ui| {
                        let icons = [
                            Icon::Spotlight,
                            Icon::Frame,
                            Icon::Magnifier,
                            Icon::Regions,
                            Icon::SelectText,
                            Icon::Blur,
                            Icon::Redact,
                        ];
                        for (i, icon) in icons.into_iter().enumerate() {
                            let x = 20.0 + i as f32 * 104.0;
                            let big = Rect::from_min_size(Pos2::new(x, 16.0), Vec2::splat(72.0));
                            theme::widgets::paint_icon(ui.painter(), big, icon, Color32::WHITE);
                            let small =
                                Rect::from_min_size(Pos2::new(x + 27.0, 110.0), Vec2::splat(18.0));
                            theme::widgets::paint_icon(ui.painter(), small, icon, Color32::WHITE);
                        }
                    });
            }),
        ),
        (
            "picker",
            Vec2::new(700.0, 160.0),
            Box::new(move |ctx| {
                let recent = vec!["#CE9178".to_string(), "#4CC2FF".to_string()];
                super::picker::panel(
                    ctx,
                    Pos2::new(520.0, 16.0),
                    ColorFormat::Hex,
                    &recent,
                    pal(),
                    &mut Vec::new(),
                );
                let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 160.0));
                let anchor = Rect::from_min_size(Pos2::new(16.0, 60.0), Vec2::new(34.0, 4.0));
                // Ten colors: Settings allows up to 12, so the popup wraps to a second row.
                let colors = [
                    [255, 138, 61, 255],
                    [255, 86, 86, 255],
                    [255, 209, 102, 255],
                    [127, 211, 106, 255],
                    [76, 194, 255, 255],
                    [196, 150, 255, 255],
                    [255, 255, 255, 255],
                    [17, 17, 17, 255],
                    [230, 60, 160, 255],
                    [40, 160, 140, 255],
                ];
                let recent = [[0xce, 0x91, 0x78, 255]];
                ui::color_popup(
                    ctx,
                    anchor,
                    screen,
                    &colors,
                    &recent,
                    colors[0],
                    pal(),
                    &mut Vec::new(),
                );
            }),
        ),
    ]
}

/// Renders `scene` for a few frames and returns RGBA8 pixels of the last one.
fn render(
    dev: &wgpu::Device,
    queue: &wgpu::Queue,
    fonts: &Fonts,
    size: Vec2,
    scene: &dyn Fn(&Context),
) -> image::RgbaImage {
    let ctx = Context::default();
    theme::install(&ctx, fonts, true, Color32::from_rgb(0x4c, 0xc2, 0xff));
    let (w, h) = (size.x as u32, size.y as u32);
    let format = wgpu::TextureFormat::Rgba8Unorm; // like the app windows (gamma-space blending)
    let mut renderer = egui_wgpu::Renderer::new(dev, format, Default::default());
    let mut jobs = Vec::new();
    let mut ppp = 1.0;
    for _ in 0..4 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| scene(ui.ctx()));
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                renderer.update_texture(dev, queue, *id, delta);
            }
        }
        for id in &out.textures_delta.free {
            renderer.free_texture(id);
        }
        out.textures_delta.clear();
        ppp = out.pixels_per_point;
        jobs = ctx.tessellate(std::mem::take(&mut out.shapes), ppp);
    }
    let tex = dev.create_texture(&wgpu::TextureDescriptor {
        label: Some("pseudo shot"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: [w, h],
        pixels_per_point: ppp,
    };
    let mut enc = dev.create_command_encoder(&Default::default());
    let mut cmds = renderer.update_buffers(dev, queue, &mut enc, &jobs, &screen);
    {
        let mut pass = enc
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pseudo shot"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.18,
                            g: 0.2,
                            b: 0.24,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        renderer.render(&mut pass, &jobs, &screen);
    }
    let row = (w * 4).div_ceil(256) * 256;
    let buf = dev.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pseudo shot readback"),
        size: u64::from(row * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    cmds.push(enc.finish());
    queue.submit(cmds);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    dev.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        let src = &data[(y * row) as usize..(y * row + w * 4) as usize];
        img.as_mut()[(y * w * 4) as usize..((y + 1) * w * 4) as usize].copy_from_slice(src);
    }
    img
}

#[test]
#[ignore = "switches the global language; run alone with STINKSHOT_SHOTS_DIR set"]
fn pseudo_shots() {
    let dir = std::path::PathBuf::from(
        std::env::var("STINKSHOT_SHOTS_DIR").unwrap_or_else(|_| "pseudo-shots".into()),
    );
    std::fs::create_dir_all(&dir).unwrap();
    // STINKSHOT_SHOTS_LANG=es renders a real translation instead.
    crate::l10n::apply(&std::env::var("STINKSHOT_SHOTS_LANG").unwrap_or_else(|_| "pseudo".into()));
    let setup = crate::gpu::start()
        .and_then(|h| h.join().ok().flatten())
        .expect("no wgpu device");
    let fonts = Fonts::load_system().unwrap();
    for (name, size, scene) in scenes() {
        let img = render(&setup.device, &setup.queue, &fonts, size, scene.as_ref());
        img.save(dir.join(format!("{name}.png"))).unwrap();
    }
    crate::l10n::apply("en");
}
