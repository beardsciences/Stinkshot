//! Offscreen renders of the window surfaces outside the capture overlay (trim window, tour,
//! toast, History search, Settings pages, recording bar), in English and Spanish, for
//! checking layout and clipping without opening a window or touching the real screen. Each
//! surface runs its own `show` against scripted egui input in a headless context and the
//! last frame is saved as a PNG. Uses a scratch History folder and default settings; the real
//! config is never read or written.
//!
//! Ignored by default (needs a GPU):
//! `STINKSHOT_SHOTS_DIR=<dir> cargo test -p stinkshot surface_shots -- --ignored --nocapture`
//! `STINKSHOT_SHOTS_LIGHT=1` renders the light theme.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui_wgpu::{self, wgpu};
use egui::{Color32, Context, Event, Key, Modifiers, Pos2, Rect, Vec2, ViewportId, ViewportInfo};
use stinkshot_core::PxRect;
use stinkshot_core::config::Config;
use stinkshot_core::fonts::Fonts;

use crate::state::{Shared, Surface};
use crate::theme;

const PPP: f32 = 1.5;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

struct Gpu {
    dev: wgpu::Device,
    queue: wgpu::Queue,
}

/// Input for one frame: optional key presses and a pointer position.
#[derive(Default, Clone)]
struct Frame {
    keys: Vec<(Key, Modifiers)>,
    pointer: Option<Pos2>,
}

fn raw_input(size: Vec2, t: f64, f: &Frame) -> egui::RawInput {
    let held = f.keys.first().map_or(Modifiers::NONE, |(_, m)| *m);
    let mut events = vec![Event::ModifiersChanged(held)];
    if let Some(p) = f.pointer {
        events.push(Event::PointerMoved(p));
    }
    for (k, m) in &f.keys {
        for pressed in [true, false] {
            events.push(Event::Key {
                key: *k,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: *m,
            });
        }
    }
    let mut raw = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        time: Some(t),
        predicted_dt: 1.0 / 30.0,
        events,
        focused: true,
        ..Default::default()
    };
    raw.viewports.insert(
        ViewportId::ROOT,
        ViewportInfo {
            native_pixels_per_point: Some(PPP),
            focused: Some(true),
            inner_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        },
    );
    raw
}

/// An 8 s recording with a silent sound track: a disc that crosses a slowly changing sky.
#[cfg(windows)]
fn take(path: &Path) {
    use stinkshot_record::testing::{Clip, Tone};
    const W: usize = 640;
    const H: usize = 360;
    let clip = Clip {
        width: W as u32,
        height: H as u32,
        fps: 15,
        frames: 120,
        sound: Some(Tone {
            samples: 48_000 * 8,
            loudness: 0,
        }),
    };
    clip.write(path, |i| {
        let at = i as f32 / 120.0;
        let (cx, cy) = (60.0 + 520.0 * at, 180.0 - 90.0 * (at * 9.0).sin());
        let mut out = Vec::with_capacity(W * H * 4);
        for y in 0..H {
            let down = y as f32 / H as f32;
            let sky = [
                200.0 - 120.0 * down,
                90.0 + 60.0 * at,
                60.0 + 150.0 * at * down,
            ];
            for x in 0..W {
                let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                let c = if dx * dx + dy * dy < 1600.0 {
                    [90, 210, 250]
                } else {
                    sky.map(|v| v as u8)
                };
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        out
    })
    .expect("write the take");
}

/// Runs `surface` for `secs` of real time (so worker threads and the logo cache catch up),
/// feeding `script` (frame index -> input), and saves the last frame to `out`.
fn shoot(
    gpu: &Gpu,
    shared: &mut Shared,
    size: Vec2,
    secs: f32,
    script: &dyn Fn(usize) -> Frame,
    surface: &mut dyn Surface,
    out: &Path,
) {
    let clear = if shared.dark {
        wgpu::Color {
            r: 0.11,
            g: 0.11,
            b: 0.12,
            a: 1.0,
        }
    } else {
        wgpu::Color {
            r: 0.95,
            g: 0.95,
            b: 0.95,
            a: 1.0,
        }
    };
    render(gpu, shared, size, secs, script, surface, clear)
        .save(out)
        .expect("save shot");
}

/// Runs `surface` like `shoot` and returns the last frame drawn over `clear`.
fn render(
    gpu: &Gpu,
    shared: &mut Shared,
    size: Vec2,
    secs: f32,
    script: &dyn Fn(usize) -> Frame,
    surface: &mut dyn Surface,
    clear: wgpu::Color,
) -> image::RgbaImage {
    let ctx = Context::default();
    let a = shared.accent;
    theme::install(
        &ctx,
        &shared.fonts,
        shared.dark,
        Color32::from_rgb(a[0], a[1], a[2]),
    );
    let (w, h) = ((size.x * PPP) as u32, (size.y * PPP) as u32);
    let mut renderer = egui_wgpu::Renderer::new(&gpu.dev, FORMAT, Default::default());
    let t0 = Instant::now();
    let mut i = 0;
    let mut last = None;
    while t0.elapsed().as_secs_f32() < secs || last.is_none() {
        let raw = raw_input(size, t0.elapsed().as_secs_f64(), &script(i));
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = surface.show(ui.ctx(), shared);
        });
        shared.outbox.clear();
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                renderer.update_texture(&gpu.dev, &gpu.queue, *id, delta);
            }
        }
        for id in &out.textures_delta.free {
            renderer.free_texture(id);
        }
        out.textures_delta.clear();
        last = Some(ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point));
        i += 1;
        std::thread::sleep(Duration::from_millis(33));
    }
    let jobs = last.unwrap();
    let tex = gpu.dev.create_texture(&wgpu::TextureDescriptor {
        label: Some("surface shot"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: [w, h],
        pixels_per_point: PPP,
    };
    let mut enc = gpu.dev.create_command_encoder(&Default::default());
    let mut cmds = renderer.update_buffers(&gpu.dev, &gpu.queue, &mut enc, &jobs, &screen);
    {
        let mut pass = enc
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("surface shot"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        renderer.render(&mut pass, &jobs, &screen);
    }
    let row = (w * 4).div_ceil(256) * 256;
    let buf = gpu.dev.create_buffer(&wgpu::BufferDescriptor {
        label: Some("surface shot readback"),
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
    gpu.queue.submit(cmds);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    gpu.dev
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        let src = &data[(y * row) as usize..(y * row + w * 4) as usize];
        img.as_mut()[(y * w * 4) as usize..((y + 1) * w * 4) as usize].copy_from_slice(src);
    }
    img
}

/// A scratch History with a few captures and their recognized text.
fn demo_history(dir: &Path) -> Arc<stinkshot_history::History> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let h = stinkshot_history::History::open(dir).expect("history");
    let items = [
        (
            "invoice.png",
            [70u8, 110, 160],
            "firefox",
            "Billing - Acme",
            "Order summary\nInvoice number: 4471\nTotal due $12.00",
        ),
        (
            "shader.png",
            [150, 90, 60],
            "code",
            "main.wgsl",
            "fn fragment shader output color sample texture",
        ),
        (
            "notes.png",
            [80, 140, 90],
            "notepad",
            "Invoice ideas.txt",
            "Groceries milk eggs bread",
        ),
    ];
    for (name, rgb, app, title, ocr) in items {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(640, 400, image::Rgba([rgb[0], rgb[1], rgb[2], 255]))
            .save(&path)
            .unwrap();
        let id = h
            .add(stinkshot_history::NewItem {
                path,
                kind: None,
                width: 640,
                height: 400,
                app: app.into(),
                window_title: title.into(),
                mode: "region".into(),
            })
            .unwrap();
        h.set_ocr_text(&h.get(id).unwrap().unwrap(), ocr).unwrap();
    }
    Arc::new(h)
}

/// Adds a 480x270 looping GIF (a white block crossing a blue gradient) to `h`.
fn demo_gif(h: &stinkshot_history::History, dir: &Path) -> stinkshot_history::ItemId {
    let path = dir.join("demo.gif");
    let (w, ht) = (480u16, 270u16);
    let mut file = std::fs::File::create(&path).unwrap();
    let mut enc = gif::Encoder::new(&mut file, w, ht, &[]).unwrap();
    enc.set_repeat(gif::Repeat::Infinite).unwrap();
    for f in 0..24u32 {
        let mut px = Vec::with_capacity(w as usize * ht as usize * 4);
        for y in 0..ht as u32 {
            for x in 0..w as u32 {
                let block =
                    (x as i32 - (f * 18) as i32).rem_euclid(480) < 60 && (100..170).contains(&y);
                if block {
                    px.extend_from_slice(&[245, 245, 245, 255]);
                } else {
                    px.extend_from_slice(&[(30 + x / 6) as u8, (60 + y / 5) as u8, 170, 255]);
                }
            }
        }
        let mut frame = gif::Frame::from_rgba_speed(w, ht, &mut px, 10);
        frame.delay = 6;
        enc.write_frame(&frame).unwrap();
    }
    drop(enc);
    h.add(stinkshot_history::NewItem {
        path,
        kind: Some(stinkshot_history::ItemKind::Gif),
        width: w as u32,
        height: ht as u32,
        app: "stinkshot".into(),
        window_title: "Demo Loop".into(),
        mode: "recording".into(),
    })
    .unwrap()
}

fn shared(history: Arc<stinkshot_history::History>, fonts: Arc<Fonts>, dark: bool) -> Shared {
    Shared {
        config: Config::default(),
        config_dirty: false,
        history,
        fonts,
        ocr: None,
        deleting: Default::default(),
        outbox: Vec::new(),
        dark,
        accent: [0x7f, 0xd3, 0x6a, 0xff],
        update: Default::default(),
        update_check_failed: false,
    }
}

#[test]
#[ignore = "needs a GPU; switches the global language; see the module docs"]
fn surface_shots() {
    let dir = std::path::PathBuf::from(
        std::env::var("STINKSHOT_SHOTS_DIR").unwrap_or_else(|_| "surface-shots".into()),
    );
    std::fs::create_dir_all(&dir).unwrap();
    let setup = crate::gpu::start()
        .and_then(|h| h.join().ok().flatten())
        .expect("no wgpu device");
    let gpu = Gpu {
        dev: setup.device.clone(),
        queue: setup.queue,
    };
    let fonts = Arc::new(Fonts::load_system().unwrap());
    let history = demo_history(&dir.join("history"));
    let none = |_: usize| Frame::default();
    for lang in ["en", "es"] {
        crate::l10n::apply(lang);
        let shot = |name: &str| dir.join(format!("{name}-{lang}.png"));
        // STINKSHOT_SHOTS_LIGHT=1 renders the light theme instead.
        let light = std::env::var_os("STINKSHOT_SHOTS_LIGHT").is_some();
        let mut sh = shared(history.clone(), fonts.clone(), !light);

        // Trim window on a file that is not there: no preview. Tab twice puts the focus ring
        // on the playhead.
        let info = stinkshot_record::MediaInfo {
            duration: Duration::from_secs(42),
            width: 1280,
            height: 720,
            fps: 30.0,
            has_audio: false,
        };
        let mut trim = crate::record_ui::TrimWindow::new(dir.join("missing.mp4"), info);
        let size = trim.open_size();
        shoot(&gpu, &mut sh, size, 8.0, &none, &mut trim, &shot("trim"));
        let tab = |i: usize| Frame {
            keys: match i {
                10 | 12 => vec![(Key::Tab, Modifiers::NONE)],
                14 => vec![(Key::I, Modifiers::NONE)],
                _ => Vec::new(),
            },
            pointer: None,
        };
        let info = stinkshot_record::MediaInfo {
            duration: Duration::from_secs(42),
            width: 1280,
            height: 720,
            fps: 30.0,
            has_audio: false,
        };
        let mut trim = crate::record_ui::TrimWindow::new(dir.join("missing.mp4"), info);
        let size = trim.open_size();
        shoot(&gpu, &mut sh, size, 1.5, &tab, &mut trim, &shot("trim-tab"));

        // With a recording: In at 2 s, Out at 6 s, the playhead on 5 s.
        #[cfg(windows)]
        {
            let path = dir.join("take.mp4");
            take(&path);
            let info = stinkshot_record::probe(&path).expect("probe the take");
            let mut trim = crate::record_ui::TrimWindow::new(path.clone(), info.clone());
            let size = trim.open_size();
            let keys = |i: usize| {
                let second = (Key::ArrowRight, Modifiers::SHIFT);
                let key = match i {
                    40 | 42 | 46 | 48 | 50 | 52 => second,
                    44 => (Key::I, Modifiers::NONE),
                    54 => (Key::O, Modifiers::NONE),
                    56 => (Key::ArrowLeft, Modifiers::SHIFT),
                    _ => return Frame::default(),
                };
                Frame {
                    keys: vec![key],
                    pointer: None,
                }
            };
            shoot(
                &gpu,
                &mut sh,
                size,
                4.0,
                &keys,
                &mut trim,
                &shot("trim-take"),
            );

            // Two parts cut out: from 2 s, and a short one from 6 s.
            let mut trim = crate::record_ui::TrimWindow::new(path, info);
            let keys = |i: usize| {
                let key = match i {
                    40 | 42 | 52 | 54 | 56 | 58 => (Key::ArrowRight, Modifiers::SHIFT),
                    44 | 60 => (Key::X, Modifiers::NONE),
                    // Its end, a second on; then Tab to the playhead.
                    46 => (Key::ArrowRight, Modifiers::SHIFT),
                    48 | 50 => (Key::Tab, Modifiers::NONE),
                    62 => (Key::ArrowLeft, Modifiers::SHIFT),
                    _ => return Frame::default(),
                };
                Frame {
                    keys: vec![key],
                    pointer: None,
                }
            };
            shoot(
                &gpu,
                &mut sh,
                size,
                4.0,
                &keys,
                &mut trim,
                &shot("trim-cut"),
            );
        }

        // Tour, every step.
        for step in 0..3 {
            let mut tour = crate::tour::TourWindow::at_step(step);
            let size = tour.size();
            shoot(
                &gpu,
                &mut sh,
                size,
                1.5,
                &none,
                &mut tour,
                &shot(&format!("tour-{step}")),
            );
        }

        // Capture toast, pointer over it so the actions show.
        let kind = crate::toast::ToastKind::Capture {
            thumb: stinkshot_core::Rgba {
                width: 96,
                height: 60,
                data: [90u8, 120, 170, 255].repeat(96 * 60),
            },
            title: crate::l10n::tr!("shell.saved.copied").into(),
            body: "1600 \u{d7} 1000".into(),
            item: Some(1),
            can_edit: true,
        };
        let size = crate::toast::logical_size(&kind);
        let mut toast = crate::toast::Toast::new(kind, 7, 0);
        let over = move |_: usize| Frame {
            keys: Vec::new(),
            pointer: Some(Pos2::new(size.x / 2.0, 20.0)),
        };
        shoot(&gpu, &mut sh, size, 1.5, &over, &mut toast, &shot("toast"));

        // A message about a file that is still there.
        let kind = crate::toast::ToastKind::Message {
            title: crate::l10n::tr!("shell.record.unreadable").into(),
            body: crate::l10n::tr!("shell.record.unreadable.body").into(),
            error: true,
            file: Some(dir.join("missing.mp4")),
        };
        let size = crate::toast::logical_size(&kind);
        let mut toast = crate::toast::Toast::new(kind, 8, 0);
        shoot(
            &gpu,
            &mut sh,
            size,
            1.5,
            &over,
            &mut toast,
            &shot("toast-file"),
        );

        // History searching "invoice 44": a text match with a snippet, a title match without.
        let mut hw = crate::history_ui::HistoryWindow::new(&sh);
        hw.soak_search("invoice 44");
        shoot(
            &gpu,
            &mut sh,
            Vec2::new(1280.0, 800.0),
            3.0,
            &none,
            &mut hw,
            &shot("history-search"),
        );
        let mut hw = crate::history_ui::HistoryWindow::new(&sh);
        hw.soak_search("invoice");
        shoot(
            &gpu,
            &mut sh,
            Vec2::new(1280.0, 800.0),
            3.0,
            &none,
            &mut hw,
            &shot("history-search2"),
        );

        // History with one capture selected, and with all of them (the action bar).
        for (all, name) in [(false, "history-selected"), (true, "history-multi")] {
            let mut hw = crate::history_ui::HistoryWindow::new(&sh);
            hw.soak_pick(all);
            shoot(
                &gpu,
                &mut sh,
                Vec2::new(1280.0, 800.0),
                3.0,
                &none,
                &mut hw,
                &shot(name),
            );
        }

        // History at its minimum size (a small or zoomed screen).
        let mut hw = crate::history_ui::HistoryWindow::new(&sh);
        hw.soak_search("invoice");
        shoot(
            &gpu,
            &mut sh,
            crate::history_ui::HISTORY_MIN,
            3.0,
            &none,
            &mut hw,
            &shot("history-min"),
        );

        // History with nothing in it.
        let empty = Arc::new(
            stinkshot_history::History::open(&{
                let d = dir.join("history-empty");
                let _ = std::fs::remove_dir_all(&d);
                std::fs::create_dir_all(&d).unwrap();
                d
            })
            .expect("history"),
        );
        let mut esh = shared(empty, fonts.clone(), !light);
        let mut hw = crate::history_ui::HistoryWindow::new(&esh);
        shoot(
            &gpu,
            &mut esh,
            Vec2::new(1280.0, 800.0),
            2.0,
            &none,
            &mut hw,
            &shot("history-empty"),
        );

        // A GIF playing in its card under the pointer, then open in the player.
        let play_dir = dir.join("history-play");
        let phist = demo_history(&play_dir);
        let gif_id = demo_gif(&phist, &play_dir);
        let mut psh = shared(phist, fonts.clone(), !light);
        let mut hw = crate::history_ui::HistoryWindow::new(&psh);
        let over = |_: usize| Frame {
            keys: Vec::new(),
            pointer: Some(Pos2::new(400.0, 200.0)),
        };
        shoot(
            &gpu,
            &mut psh,
            Vec2::new(1280.0, 800.0),
            2.5,
            &over,
            &mut hw,
            &shot("history-live"),
        );
        let mut hw = crate::history_ui::HistoryWindow::new(&psh);
        hw.play(gif_id);
        let scrub = |_: usize| Frame {
            keys: Vec::new(),
            pointer: Some(Pos2::new(640.0, 768.0)),
        };
        shoot(
            &gpu,
            &mut psh,
            Vec2::new(1280.0, 800.0),
            2.5,
            &scrub,
            &mut hw,
            &shot("history-player"),
        );

        // Every Settings page, at the default and at the minimum window width.
        use crate::settings_ui::Section as S;
        let pages = [
            ("general", S::General),
            ("hotkeys", S::Hotkeys),
            ("capture", S::Capture),
            ("editor", S::Editor),
            ("recording", S::Recording),
            ("history", S::History),
            ("privacy", S::Privacy),
            ("help", S::Help),
            ("about", S::About),
        ];
        for (width, suffix) in [(1040.0, ""), (760.0, "-narrow")] {
            for (page, section) in pages {
                let mut sw = crate::settings_ui::SettingsWindow::new();
                sw.show_section(section);
                shoot(
                    &gpu,
                    &mut sh,
                    Vec2::new(width, 1700.0),
                    1.5,
                    &none,
                    &mut sw,
                    &shot(&format!("settings-{page}{suffix}")),
                );
            }
        }
        // Settings at its minimum size: the page scrolls, the sidebar footer stays put.
        let mut sw = crate::settings_ui::SettingsWindow::new();
        sw.show_section(S::General);
        shoot(
            &gpu,
            &mut sh,
            crate::settings_ui::SETTINGS_MIN,
            1.5,
            &none,
            &mut sw,
            &shot("settings-min"),
        );
        // Start with Windows on here and off in Task Manager.
        sh.config.general.start_with_windows = true;
        let mut sw = crate::settings_ui::SettingsWindow::new();
        sw.soak_startup_blocked();
        shoot(
            &gpu,
            &mut sh,
            Vec2::new(1040.0, 700.0),
            1.5,
            &none,
            &mut sw,
            &shot("settings-startup-blocked"),
        );
        // About with update checks on: the status row, a newer release, and one that waits
        // for a recording to end.
        sh.config.privacy.check_for_updates = true;
        sh.config.privacy.last_update_check = Some(chrono::Utc::now() - chrono::Duration::hours(2));
        for (name, update) in [
            ("about-updates", crate::state::UpdateState::None),
            (
                "about-available",
                crate::state::UpdateState::Available {
                    tag: "0.2.0".into(),
                    self_update: true,
                },
            ),
            (
                "about-waiting",
                crate::state::UpdateState::Ready {
                    tag: "0.2.0".into(),
                },
            ),
        ] {
            sh.update = update;
            let mut sw = crate::settings_ui::SettingsWindow::new();
            sw.show_section(S::About);
            shoot(
                &gpu,
                &mut sh,
                Vec2::new(1040.0, 1100.0),
                1.5,
                &none,
                &mut sw,
                &shot(&format!("settings-{name}")),
            );
        }
        sh.update = Default::default();
        sh.config = Config::default();

        // Recording bar with a summary too long for its line.
        let mut hud = crate::record_ui::RecordHud::new(
            PxRect::new(0, 0, 1280, 720),
            format!(
                "{} \u{b7} 1920 \u{d7} 1080 \u{b7} D:\\Grabaciones\\una carpeta muy larga",
                crate::l10n::tr!(
                    "shell.hud.summary",
                    fps = 60,
                    audio = crate::l10n::tr!("shell.hud.mic_system")
                )
            ),
            crate::record_ui::HudToggles {
                mic: true,
                system: true,
                webcam: false,
                overlays: true,
            },
        );
        shoot(
            &gpu,
            &mut sh,
            // The real window size, so the shot shows what fits.
            Vec2::new(crate::record_ui::HUD_W, crate::record_ui::HUD_H),
            1.0,
            &none,
            &mut hud,
            &shot("hud"),
        );
        hud.update_status(stinkshot_record::Status {
            elapsed: Duration::from_secs(83),
            paused: false,
            frames: 2490,
            dropped: 0,
            mic_lost: true,
            system_audio_lost: false,
            error: None,
        });
        shoot(
            &gpu,
            &mut sh,
            Vec2::new(crate::record_ui::HUD_W, crate::record_ui::HUD_H),
            1.0,
            &none,
            &mut hud,
            &shot("hud-mic-lost"),
        );
    }
    crate::l10n::apply("en");
}

/// The countdown window as the compositor gets it (cleared to transparent, like the shell's
/// `clear_color`): nothing but the logo, the digit and the hint may cover the screen. Checks
/// the first frame (the plain disc or a preview while the logo frames load) and a late one,
/// and the opaque fallback, which must fill the disc the window is cut to. Saves the frames
/// to `STINKSHOT_SHOTS_DIR` when set.
///
/// `cargo test -p stinkshot countdown_window_alpha -- --ignored --nocapture`
#[test]
#[ignore = "needs a GPU; see the module docs"]
fn countdown_window_alpha() {
    let setup = crate::gpu::start()
        .and_then(|h| h.join().ok().flatten())
        .expect("no wgpu device");
    let gpu = Gpu {
        dev: setup.device.clone(),
        queue: setup.queue,
    };
    let dir = std::env::temp_dir().join(format!("stinkshot-countdown-{}", std::process::id()));
    let fonts = Arc::new(Fonts::load_system().unwrap());
    let history = demo_history(&dir.join("history"));
    let none = |_: usize| Frame::default();
    let clear = wgpu::Color::TRANSPARENT;
    let size = Vec2::splat(220.0);
    let region = PxRect::new(0, 0, 800, 600);
    let save = |name: &str, img: &image::RgbaImage| {
        if let Ok(d) = std::env::var("STINKSHOT_SHOTS_DIR") {
            let _ = std::fs::create_dir_all(&d);
            img.save(Path::new(&d).join(format!("{name}.png"))).unwrap();
        }
    };
    for dark in [true, false] {
        let mut sh = shared(history.clone(), fonts.clone(), dark);
        for (secs, name) in [(0.0, "first"), (2.5, "late")] {
            let mut cd = crate::record_ui::Countdown::new(60, region);
            let img = render(&gpu, &mut sh, size, secs, &none, &mut cd, clear);
            save(&format!("countdown-{name}-dark-{dark}"), &img);
            let (w, h) = img.dimensions();
            for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (w / 2, 2)] {
                assert_eq!(
                    img.get_pixel(x, y)[3],
                    0,
                    "{name}: corner {x},{y} not clear"
                );
            }
            // Anything drawn lies in the orb's square (100 pt down, `logo_anim::VIEW`
            // across, a little more for the squash) or the hint at the bottom.
            let half = crate::logo_anim::VIEW * 0.5 * 1.2 * PPP;
            let (cx, cy) = (w as f32 / 2.0, 100.0 * PPP);
            let hint_top = (220.0 - 32.0) * PPP;
            for (x, y, p) in img.enumerate_pixels() {
                let (fx, fy) = (x as f32, y as f32);
                let in_orb = (fx - cx).abs() <= half && (fy - cy).abs() <= half;
                if in_orb || fy >= hint_top {
                    continue;
                }
                assert!(
                    p[3] == 0,
                    "{name}: pixel {x},{y} outside the logo is {:?}",
                    p.0
                );
            }
        }
        // Opaque fallback: the disc the window is cut to is fully opaque.
        let mut cd = crate::record_ui::Countdown::new(60, region).with_opaque(true);
        let img = render(&gpu, &mut sh, size, 0.3, &none, &mut cd, clear);
        save(&format!("countdown-opaque-dark-{dark}"), &img);
        let (w, _) = img.dimensions();
        let r = crate::record_ui::COUNTDOWN_R * PPP;
        let (cx, cy) = (w as f32 / 2.0, 100.0 * PPP);
        for (x, y, p) in img.enumerate_pixels() {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            if d < r - 1.5 {
                assert_eq!(p[3], 255, "opaque disc pixel {x},{y} is {:?}", p.0);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every window that is not the capture overlay asks for a position when it opens. Without one
/// Windows puts it at its default spot near the top left of the primary monitor, which
/// renders cannot show. The overlay, the editor and pins place themselves from a capture.
#[test]
fn surfaces_open_placed() {
    let dir = std::env::temp_dir().join(format!("stinkshot-placed-{}", std::process::id()));
    let fonts = Arc::new(Fonts::load_system().unwrap());
    let sh = shared(demo_history(&dir.join("history")), fonts, true);
    let region = PxRect::new(100, 100, 800, 600);
    let info = stinkshot_record::MediaInfo {
        duration: Duration::from_secs(5),
        width: 1280,
        height: 720,
        fps: 30.0,
        has_audio: false,
    };
    let toggles = crate::record_ui::HudToggles {
        mic: false,
        system: false,
        webcam: false,
        overlays: false,
    };
    let kind = crate::toast::ToastKind::Message {
        title: "t".into(),
        body: String::new(),
        error: false,
        file: None,
    };
    let surfaces: Vec<Box<dyn Surface>> = vec![
        Box::new(crate::settings_ui::SettingsWindow::new()),
        Box::new(crate::history_ui::HistoryWindow::new(&sh)),
        Box::new(crate::tour::TourWindow::new()),
        Box::new(crate::record_ui::TrimWindow::new(dir.join("x.mp4"), info)),
        Box::new(crate::record_ui::Countdown::new(3, region)),
        Box::new(crate::record_ui::RecordFrame::new(region)),
        Box::new(crate::record_ui::RecordHud::new(
            region,
            String::new(),
            toggles,
        )),
        Box::new(crate::record_ui::ScrollHud::new(region)),
        Box::new(crate::toast::Toast::new(kind, 1, 0)),
    ];
    for s in &surfaces {
        let b = s.viewport_builder(&sh);
        assert!(
            b.position.is_some(),
            "{} opens without a position",
            s.title()
        );
    }
    drop(surfaces);
    let _ = std::fs::remove_dir_all(&dir);
}
