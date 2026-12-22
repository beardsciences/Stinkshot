//! Headless UI tests with egui_kittest: each surface runs its real `show` and is driven and
//! queried through its AccessKit tree, the way a screen reader sees it. No window opens and
//! nothing touches the real screen or config.
//!
//! Every test also checks that each visible control has an accessible name (kittest's
//! `unnamed_widgets`): an unnamed control cannot be reached by a screen reader or by a test.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use egui::Color32;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable};
use stinkshot_core::PxRect;
use stinkshot_core::config::Config;
use stinkshot_core::fonts::Fonts;

use crate::state::{Shared, Surface};
use crate::theme;

struct Rig {
    shared: Shared,
    surface: Box<dyn Surface>,
    installed: bool,
    /// The surface asked to close.
    closed: bool,
}

fn fonts() -> Arc<Fonts> {
    static FONTS: std::sync::OnceLock<Arc<Fonts>> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| Arc::new(Fonts::load_system().expect("fonts")))
        .clone()
}

pub(crate) fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("stinkshot-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A History with a few captures and their recognized text.
fn history(dir: &Path) -> Arc<stinkshot_history::History> {
    let h = stinkshot_history::History::open(dir).expect("history");
    for (name, ocr) in [
        ("invoice.png", "Invoice number 4471"),
        ("shader.png", "fn fragment"),
        ("notes.png", "milk eggs"),
    ] {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(64, 40, image::Rgba([90, 120, 160, 255]))
            .save(&path)
            .unwrap();
        let id = h
            .add(stinkshot_history::NewItem {
                path,
                kind: None,
                width: 64,
                height: 40,
                app: "notepad".into(),
                window_title: name.into(),
                mode: "region".into(),
            })
            .unwrap();
        h.set_ocr_text(&h.get(id).unwrap().unwrap(), ocr).unwrap();
    }
    Arc::new(h)
}

pub(crate) fn shared(dir: &Path) -> Shared {
    Shared {
        config: Config::default(),
        config_dirty: false,
        history: history(dir),
        fonts: fonts(),
        ocr: None,
        deleting: Default::default(),
        outbox: Vec::new(),
        dark: true,
        accent: [0x7f, 0xd3, 0x6a, 0xff],
        update: Default::default(),
        update_check_failed: false,
    }
}

fn harness<'a>(shared: Shared, surface: Box<dyn Surface>, size: (f32, f32)) -> Harness<'a, Rig> {
    crate::l10n::apply("en");
    Harness::builder()
        .with_size(size)
        .with_pixels_per_point(1.0)
        .with_accessibility_check(false)
        .build_ui_state(
            |ui, rig: &mut Rig| {
                if !rig.installed {
                    let a = rig.shared.accent;
                    theme::install(
                        ui.ctx(),
                        &rig.shared.fonts,
                        rig.shared.dark,
                        Color32::from_rgb(a[0], a[1], a[2]),
                    );
                    rig.installed = true;
                }
                if rig.surface.show(ui.ctx(), &mut rig.shared) == crate::state::SurfaceStatus::Close
                {
                    rig.closed = true;
                }
            },
            Rig {
                shared,
                surface,
                installed: false,
                closed: false,
            },
        )
}

/// Frames enough for layout passes and deferred measurements to settle (spinners keep
/// asking for repaints, so `run` would never settle).
fn settle(h: &mut Harness<'_, Rig>) {
    h.run_steps(6);
}

/// Whether a card, page or switch reads as the chosen one.
fn is_on(n: &egui_kittest::Node<'_>) -> bool {
    let n = n.accesskit_node();
    n.toggled() == Some(egui::accesskit::Toggled::True) || n.is_selected() == Some(true)
}

fn unnamed(h: &Harness<'_, Rig>, what: &str, out: &mut Vec<String>) {
    for w in h.unnamed_widgets() {
        out.push(format!("{what}: {w}"));
    }
}

#[test]
fn settings_pages_name_every_control() {
    let dir = scratch("settings");
    let sh = shared(&dir);
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (1040.0, 760.0));
    settle(&mut h);
    let mut missing = Vec::new();
    for page in [
        "General",
        "Hotkeys",
        "Capture",
        "Editor",
        "Recording",
        "History",
        "Privacy",
        "Help",
        "About",
    ] {
        h.get_by_role_and_label(egui::accesskit::Role::Tab, page)
            .click();
        settle(&mut h);
        unnamed(&h, page, &mut missing);
    }
    assert!(
        missing.is_empty(),
        "unnamed controls:\n{}",
        missing.join("\n")
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_names_every_control() {
    let dir = scratch("history");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let mut missing = Vec::new();
    unnamed(&h, "History", &mut missing);
    assert!(
        missing.is_empty(),
        "unnamed controls:\n{}",
        missing.join("\n")
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A surface to check, its name and its window size.
type Case = (&'static str, Box<dyn Surface>, (f32, f32));

#[test]
fn small_surfaces_name_every_control() {
    let dir = scratch("small");
    let region = PxRect::new(100, 100, 800, 600);
    let info = stinkshot_record::MediaInfo {
        duration: Duration::from_secs(42),
        width: 1280,
        height: 720,
        fps: 30.0,
        has_audio: true,
    };
    let toggles = crate::record_ui::HudToggles {
        mic: true,
        system: false,
        webcam: false,
        overlays: true,
    };
    let capture = crate::toast::ToastKind::Message {
        title: "Saved".into(),
        body: "Copied to the clipboard.".into(),
        error: false,
        file: None,
    };
    let cases: Vec<Case> = vec![
        (
            "Tour",
            Box::new(crate::tour::TourWindow::new()),
            (560.0, 450.0),
        ),
        (
            "Trim",
            Box::new(crate::record_ui::TrimWindow::new(dir.join("x.mp4"), info)),
            (900.0, 600.0),
        ),
        (
            "Recording HUD",
            Box::new(crate::record_ui::RecordHud::new(
                region,
                "1280 x 720".into(),
                toggles,
            )),
            (crate::record_ui::HUD_W, crate::record_ui::HUD_H),
        ),
        (
            "Scroll HUD",
            Box::new(crate::record_ui::ScrollHud::new(region)),
            (400.0, 120.0),
        ),
        (
            "Toast",
            Box::new(crate::toast::Toast::new(capture, 1, 0)),
            (380.0, 140.0),
        ),
    ];
    let mut missing = Vec::new();
    for (what, surface, size) in cases {
        let mut h = harness(shared(&dir.join(what)), surface, size);
        settle(&mut h);
        unnamed(&h, what, &mut missing);
    }
    assert!(
        missing.is_empty(),
        "unnamed controls:\n{}",
        missing.join("\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn editor(sh: &Shared, shapes: bool) -> crate::overlay::EditorWindow {
    editor_for(sh, shapes, None)
}

/// An Editor Window on a capture History does not have, or on its item `editing`.
fn editor_for(
    sh: &Shared,
    shapes: bool,
    editing: Option<stinkshot_history::ItemId>,
) -> crate::overlay::EditorWindow {
    use stinkshot_core::annotate::{Doc, ShapeKind, Style};
    let base = stinkshot_core::Rgba::filled(400, 300, [200, 210, 220, 255]);
    let mut doc = Doc::new(400, 300);
    if shapes {
        doc.add(
            ShapeKind::Rect {
                rect: stinkshot_core::RectF::new(40.0, 40.0, 120.0, 80.0),
                corner_radius: 0.0,
            },
            Style::default(),
        );
    }
    let req = crate::state::EditorRequest {
        base,
        doc,
        mode: "region",
        editing,
        source: Default::default(),
        name: None,
        rect: None,
        undo: Default::default(),
    };
    crate::overlay::EditorWindow::new(req, "Editor Test".into(), sh)
}

#[derive(Debug)]
struct Dropped(std::path::PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        Err("not read here".into())
    }
}

/// Drop `files` on the window in the next frame.
fn drop_files(h: &mut Harness<'_, Rig>, files: &[std::path::PathBuf]) {
    let files = files
        .iter()
        .map(|f| Arc::new(Dropped(f.clone())) as egui::DroppedFileHandle);
    h.input_mut().dropped_files = files.collect();
    h.run_steps(1);
    h.input_mut().dropped_files.clear();
}

/// A picture dropped on History opens in the editor; one from History's own folder (its own
/// drag, dropped back) does not. Dropped on an editor it is added to that picture.
#[test]
fn dropped_pictures_open_or_are_added() {
    use crate::state::Command;
    let dir = scratch("drop");
    let sh = shared(&dir);
    let own = sh.history.folder().join("invoice.png");
    let other = std::env::temp_dir().join("elsewhere.png");
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    h.state_mut().shared.outbox.clear();
    drop_files(&mut h, &[own, other.clone()]);
    let out = std::mem::take(&mut h.state_mut().shared.outbox);
    let opened: Vec<_> = out
        .iter()
        .filter_map(|c| match c {
            Command::OpenPicture(f) => Some(f.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(opened, vec![other.clone()]);
    h.get_by_label("Open Picture").click();
    settle(&mut h);
    let out = std::mem::take(&mut h.state_mut().shared.outbox);
    assert!(out.iter().any(|c| matches!(c, Command::PickPicture)));
    drop(h);

    let sh = shared(&dir.join("editor"));
    let e = editor(&sh, false);
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    drop_files(&mut h, std::slice::from_ref(&other));
    let out = std::mem::take(&mut h.state_mut().shared.outbox);
    assert!(out.iter().any(|c| matches!(
        c,
        Command::AddPictureFile { editor, file } if editor == "Editor Test" && *file == other
    )));
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

fn cancelled(h: &Harness<'_, Rig>) -> bool {
    h.state().closed
}

/// The action bar's X is Cancel (Esc): with annotations not saved anywhere it asks first,
/// like Esc and the title-bar close, instead of dropping them.
#[test]
fn editor_cancel_button_asks_before_discarding() {
    let dir = scratch("editor-cancel");
    let sh = shared(&dir);
    let e = editor(&sh, true);
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    h.get_by_label("Cancel (Esc)").click();
    settle(&mut h);
    assert!(!cancelled(&h), "Cancel dropped unsaved annotations");
    assert!(
        h.query_by_label("Discard Capture?").is_some(),
        "no discard prompt"
    );
    let mut missing = Vec::new();
    unnamed(&h, "Editor prompt", &mut missing);
    assert!(
        missing.is_empty(),
        "unnamed controls:\n{}",
        missing.join("\n")
    );
    drop(h);

    // Nothing drawn, but the capture is not in History either.
    let sh = shared(&dir.join("new"));
    let e = editor(&sh, false);
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    h.get_by_label("Cancel (Esc)").click();
    settle(&mut h);
    assert!(!cancelled(&h), "Cancel dropped a capture that is not saved");
    assert!(h.query_by_label("Discard Capture?").is_some());
    drop(h);

    // A picture file: it is on disk already, so nothing is lost until something is drawn.
    let sh = shared(&dir.join("opened"));
    let req = crate::state::EditorRequest {
        base: stinkshot_core::Rgba::filled(400, 300, [200, 210, 220, 255]),
        doc: stinkshot_core::annotate::Doc::new(400, 300),
        mode: crate::state::OPENED_MODE,
        editing: None,
        source: Default::default(),
        name: Some("photo.png".into()),
        rect: None,
        undo: Default::default(),
    };
    let e = crate::overlay::EditorWindow::new(req, "Editor Test".into(), &sh);
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    h.get_by_label("Cancel (Esc)").click();
    h.run_steps(2);
    assert!(cancelled(&h), "an opened picture asked before closing");
    drop(h);

    // A history item without changes: Cancel closes at once.
    let sh = shared(&dir.join("clean"));
    let e = editor_for(&sh, true, Some(1));
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    let mut missing = Vec::new();
    unnamed(&h, "Editor", &mut missing);
    assert!(
        missing.is_empty(),
        "unnamed controls:\n{}",
        missing.join("\n")
    );
    h.get_by_label("Cancel (Esc)").click();
    h.run_steps(2);
    assert!(cancelled(&h), "Cancel did not close a clean editor");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every Settings page in Spanish too: longer strings must not drop names.
#[test]
fn settings_pages_name_every_control_in_spanish() {
    let dir = scratch("settings-es");
    let sh = shared(&dir);
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (1040.0, 760.0));
    crate::l10n::apply("es");
    settle(&mut h);
    let pages: Vec<String> = h
        .get_all_by_role(egui::accesskit::Role::Tab)
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    crate::l10n::apply("en");
    assert_eq!(pages.len(), 9, "pages: {pages:?}");
    crate::l10n::apply("es");
    let mut missing = Vec::new();
    for page in &pages {
        h.get_by_role_and_label(egui::accesskit::Role::Tab, page)
            .click();
        settle(&mut h);
        unnamed(&h, page, &mut missing);
    }
    crate::l10n::apply("en");
    assert!(
        missing.is_empty(),
        "unnamed controls:\n{}",
        missing.join("\n")
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A switch flips its setting and marks the config to be saved.
#[test]
fn settings_switch_changes_the_setting() {
    let dir = scratch("settings-switch");
    let sh = shared(&dir);
    let before = sh.config.general.play_sound;
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (1040.0, 760.0));
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::Switch, "Play Sound")
        .click();
    settle(&mut h);
    let sh = &h.state().shared;
    assert_eq!(sh.config.general.play_sound, !before);
    assert!(sh.config_dirty, "the change is not saved");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Typing in History's search narrows the grid and says how many match.
#[test]
fn history_search_filters() {
    let dir = scratch("history-search");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    h.get_by_label("Search Captures").focus();
    h.run_steps(1);
    h.get_by_label("Search Captures").type_text("invoice");
    // The search runs on a worker: give it real time. Tiles are named "<file>, <w> by <h>, ...".
    let tiles = |h: &Harness<'_, Rig>| -> Vec<String> {
        h.query_all_by_label_contains(" by 40, ")
            .filter_map(|n| n.accesskit_node().label())
            .collect()
    };
    let mut shown = tiles(&h);
    for _ in 0..40 {
        h.run_steps(1);
        shown = tiles(&h);
        if shown.len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        shown.len() == 1 && shown[0].starts_with("invoice.png"),
        "search for invoice shows {shown:?}"
    );
    h.get_by_label("Clear Search").click();
    for _ in 0..40 {
        h.run_steps(1);
        if tiles(&h).len() == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        tiles(&h).len(),
        3,
        "Clear Search did not bring the captures back"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Next walks the tour to Done, Back goes back, and Done closes it.
#[test]
fn tour_walks_to_done() {
    let dir = scratch("tour");
    let sh = shared(&dir);
    let mut h = harness(sh, Box::new(crate::tour::TourWindow::new()), (560.0, 450.0));
    settle(&mut h);
    assert!(h.query_by_label("Back").is_none(), "Back on the first step");
    h.get_by_label("Next").click();
    settle(&mut h);
    h.get_by_label("Back").click();
    settle(&mut h);
    assert!(
        h.query_by_label("Back").is_none(),
        "Back did not return to the first step"
    );
    let mut steps = 0;
    while h.query_by_label("Done").is_none() {
        h.get_by_label("Next").click();
        settle(&mut h);
        steps += 1;
        assert!(steps < 20, "the tour never reaches Done");
    }
    assert!(
        h.query_by_label("Skip Tour").is_none(),
        "Skip on the last step"
    );
    h.get_by_label("Done").click();
    settle(&mut h);
    assert!(h.state().closed, "Done did not close the tour");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// One Esc with unsaved annotations keeps the Editor Window open.
#[test]
fn editor_esc_keeps_unsaved_annotations() {
    let dir = scratch("editor-esc");
    let sh = shared(&dir);
    let e = editor(&sh, true);
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(!h.state().closed, "one Esc dropped unsaved annotations");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Picture button turns and resizes the capture, and Ctrl+Z takes each step back.
#[test]
fn editor_picture_button_changes_the_picture() {
    use egui::accesskit::Role;

    /// The size the popup's two fields show.
    fn size(h: &Harness<'_, Rig>) -> (String, String) {
        let field = |name| {
            let n = h.get_by_role_and_label(Role::TextInput, name);
            n.accesskit_node().value().unwrap_or_default()
        };
        (field("Width in Pixels"), field("Height in Pixels"))
    }
    let was = |w: &str, h: &str| (w.to_owned(), h.to_owned());
    let dir = scratch("editor-picture");
    let sh = shared(&dir);
    let e = editor(&sh, true);
    let mut h = harness(sh, Box::new(e), (1100.0, 700.0));
    settle(&mut h);
    h.get_by_label("Rotate, Flip, Resize, Cut Out").click();
    settle(&mut h);
    assert_eq!(size(&h), was("400", "300"));
    h.get_by_label("Rotate Right").click();
    settle(&mut h);
    assert_eq!(size(&h), was("300", "400"));
    h.get_by_label("Flip Horizontally").click();
    settle(&mut h);
    assert_eq!(size(&h), was("300", "400"));
    for _ in 0..2 {
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        settle(&mut h);
    }
    assert_eq!(size(&h), was("400", "300"), "two steps back");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Delete on a selected capture asks first; Esc keeps it, and Delete in the prompt sends
/// the delete for that item only.
#[test]
fn history_delete_asks_first() {
    let dir = scratch("history-delete");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    h.get_by_label_contains("invoice.png, ").click();
    settle(&mut h);
    h.key_press(egui::Key::Delete);
    settle(&mut h);
    assert!(
        h.query_by_label("Delete This Capture?").is_some(),
        "no delete prompt"
    );
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(
        h.query_by_label("Delete This Capture?").is_none(),
        "Esc left the prompt open"
    );
    let deletes = |h: &Harness<'_, Rig>| {
        h.state()
            .shared
            .outbox
            .iter()
            .filter(|c| matches!(c, crate::state::Command::DeleteItems(ids) if ids.len() == 1))
            .count()
    };
    assert_eq!(deletes(&h), 0, "Esc deleted the capture");
    h.key_press(egui::Key::Delete);
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Delete")
        .click();
    settle(&mut h);
    assert_eq!(
        deletes(&h),
        1,
        "Delete in the prompt did not delete exactly one item"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Adds a small looping three-frame GIF to `h` and returns its id.
fn add_gif(h: &stinkshot_history::History, dir: &Path) -> stinkshot_history::ItemId {
    let path = dir.join("loop.gif");
    let (w, ht) = (32u16, 20u16);
    let mut file = std::fs::File::create(&path).unwrap();
    let mut enc = gif::Encoder::new(&mut file, w, ht, &[]).unwrap();
    enc.set_repeat(gif::Repeat::Infinite).unwrap();
    for i in 0..3u8 {
        let mut px = [i * 80, 120, 200, 255].repeat(w as usize * ht as usize);
        let mut frame = gif::Frame::from_rgba_speed(w, ht, &mut px, 10);
        frame.delay = 10;
        enc.write_frame(&frame).unwrap();
    }
    drop(enc);
    h.add(stinkshot_history::NewItem {
        path,
        kind: Some(stinkshot_history::ItemKind::Gif),
        width: w as u32,
        height: ht as u32,
        app: "stinkshot".into(),
        window_title: "loop.gif".into(),
        mode: "recording".into(),
    })
    .unwrap()
}

/// Play on a GIF opens History's own player, not the default app: Space pauses, Esc closes
/// the player (History stays), and Open in Default App hands the file over.
#[test]
fn history_plays_gifs_in_the_window() {
    use crate::state::Command;
    use egui::accesskit::Role;
    let dir = scratch("history-play");
    let sh = shared(&dir);
    let id = add_gif(&sh.history, &dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let opened = |h: &Harness<'_, Rig>| {
        h.state()
            .shared
            .outbox
            .iter()
            .filter(|c| matches!(c, Command::OpenItem(x) if *x == id))
            .count()
    };
    h.get_by_label_contains("loop.gif, ").click();
    settle(&mut h);
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert_eq!(opened(&h), 0, "Play went to the default app");
    assert!(
        h.query_by_role_and_label(Role::Button, "Pause").is_some(),
        "the player did not open playing"
    );
    h.key_press(egui::Key::Space);
    settle(&mut h);
    // (The action bar has a Play button for the selected card too.)
    assert!(
        h.query_by_role_and_label(Role::Button, "Pause").is_none(),
        "Space did not pause"
    );
    let mut missing = Vec::new();
    unnamed(&h, "Player", &mut missing);
    assert!(missing.is_empty(), "unnamed:\n{}", missing.join("\n"));
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(
        !h.state().closed,
        "Esc closed History instead of the player"
    );
    assert!(
        h.query_by_label("Open in Default App").is_none(),
        "Esc left the player open"
    );
    // Enter on the same card plays it again; the player can hand it to the default app.
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    h.get_by_label("Open in Default App").click();
    settle(&mut h);
    assert_eq!(opened(&h), 1, "Open in Default App did not open the file");
    assert!(
        h.query_by_label("Open in Default App").is_none(),
        "the player stayed open"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Text typed in File Name Pattern is kept when a click on another page takes the focus.
#[test]
fn settings_text_commits_when_leaving_the_page() {
    let dir = scratch("settings-commit");
    let sh = shared(&dir);
    let before = sh.config.capture.filename_pattern.clone();
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (1040.0, 2400.0));
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::Tab, "Capture")
        .click();
    settle(&mut h);
    h.get_by(|n| {
        n.role() == egui::accesskit::Role::TextInput
            && n.value().as_deref() == Some(before.as_str())
    })
    .click();
    settle(&mut h);
    h.key_press(egui::Key::End);
    h.get_by(|n| {
        n.role() == egui::accesskit::Role::TextInput
            && n.value().as_deref() == Some(before.as_str())
    })
    .type_text("X");
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::Tab, "General")
        .click();
    settle(&mut h);
    assert_eq!(
        h.state().shared.config.capture.filename_pattern,
        format!("{before}X"),
        "the typed pattern was dropped"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Tab is an editor key: it must not hand keyboard focus to a toolbar button.
#[test]
fn editor_tab_does_not_take_focus() {
    let dir = scratch("editor-tab");
    let sh = shared(&dir);
    let e = editor(&sh, true);
    let mut h = harness(sh, Box::new(e), (900.0, 700.0));
    settle(&mut h);
    h.key_press(egui::Key::Tab);
    settle(&mut h);
    assert!(
        h.ctx.memory(|m| m.focused().is_none()),
        "Tab focused a widget, which then owns the keyboard"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// One wheel notch moves History about 100 points (egui's own 40 crawls through 220-point
/// rows), and Page Down moves the selection a screenful in the same column.
#[test]
fn history_wheel_and_page_keys_move_a_useful_distance() {
    let dir = scratch("history-scroll");
    let sh = shared(&dir);
    for i in 0..60 {
        let path = dir.join(format!("cap-{i:03}.png"));
        image::RgbaImage::from_pixel(64, 40, image::Rgba([90, 120, 160, 255]))
            .save(&path)
            .unwrap();
        sh.history
            .add(stinkshot_history::NewItem {
                path,
                kind: None,
                width: 64,
                height: 40,
                app: "notepad".into(),
                window_title: format!("cap-{i:03}"),
                mode: "region".into(),
            })
            .unwrap();
    }
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let cards = |h: &Harness<'_, Rig>| -> Vec<(String, egui::Rect, bool)> {
        h.query_all_by_label_contains("cap-")
            .filter_map(|n| Some((n.accesskit_node().label()?, n.rect(), is_on(&n))))
            .collect()
    };
    let top_of = |h: &Harness<'_, Rig>, label: &str| {
        cards(h)
            .into_iter()
            .find(|(l, ..)| l == label)
            .map(|(_, r, _)| r.top())
    };
    let before = cards(&h);
    let rows: std::collections::BTreeSet<i32> =
        before.iter().map(|(_, r, _)| r.top() as i32).collect();
    assert!(rows.len() >= 3, "need three rows on screen, have {rows:?}");
    // A card in the lowest row stays on screen after one notch.
    let low = before
        .iter()
        .max_by(|a, b| a.1.top().total_cmp(&b.1.top()))
        .unwrap()
        .clone();
    h.event(egui::Event::PointerMoved(low.1.center()));
    settle(&mut h);
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0.0, -1.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(30);
    let moved = low.1.top() - top_of(&h, &low.0).expect("the card left the screen");
    assert!(
        (moved - 102.0).abs() < 1.0,
        "one notch moved {moved} points, not about 102"
    );

    // Page Down from the first card: same column, a screenful of whole rows down.
    let first = before
        .iter()
        .min_by(|a, b| {
            (a.1.top(), a.1.left())
                .partial_cmp(&(b.1.top(), b.1.left()))
                .unwrap()
        })
        .unwrap()
        .clone();
    let per_row = before
        .iter()
        .filter(|(_, r, _)| r.top() as i32 == first.1.top() as i32)
        .count();
    let num = |label: &str| -> i32 {
        let at = label.find("cap-").unwrap() + 4;
        label[at..at + 3].parse().unwrap()
    };
    h.key_press(egui::Key::Home);
    h.run_steps(30);
    h.get_by_label(&first.0).focus();
    settle(&mut h);
    h.key_press(egui::Key::PageDown);
    h.run_steps(30);
    let sel: Vec<_> = cards(&h).into_iter().filter(|c| c.2).collect();
    assert_eq!(sel.len(), 1, "Page Down left {} cards selected", sel.len());
    let page_rows = 2.max(rows.len() as i32 - 1);
    let jumped = (num(&sel[0].0) - num(&first.0)).abs();
    assert!(
        jumped % per_row as i32 == 0 && jumped >= page_rows * per_row as i32,
        "Page Down moved {jumped} cards with {per_row} per row"
    );
    assert_eq!(
        sel[0].1.left() as i32,
        first.1.left() as i32,
        "Page Down changed column"
    );
    h.key_press(egui::Key::PageUp);
    h.run_steps(30);
    let back: Vec<_> = cards(&h).into_iter().filter(|c| c.2).collect();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].0, first.0, "Page Up did not come back");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keyboard in the History grid: focusing a card selects it, the arrows move selection and
/// focus together, and Delete then asks about that card.
#[test]
fn history_focus_and_selection_move_together() {
    let dir = scratch("history-cursor");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let tiles: Vec<String> = h
        .query_all_by_label_contains(" by 40, ")
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    assert_eq!(tiles.len(), 3);
    let state = |h: &Harness<'_, Rig>, label: &str| {
        let n = h.get_by_label(label);
        (is_on(&n), n.accesskit_node().is_focused())
    };
    h.get_by_label(&tiles[0]).focus();
    settle(&mut h);
    assert_eq!(state(&h, &tiles[0]), (true, true), "focus did not select");
    h.key_press(egui::Key::ArrowRight);
    settle(&mut h);
    assert_eq!(
        state(&h, &tiles[1]),
        (true, true),
        "Right did not move both"
    );
    assert_eq!(state(&h, &tiles[0]), (false, false), "the old card kept it");
    h.key_press(egui::Key::ArrowRight);
    settle(&mut h);
    assert_eq!(state(&h, &tiles[2]), (true, true), "second Right skipped");
    h.key_press(egui::Key::Home);
    settle(&mut h);
    assert_eq!(state(&h, &tiles[0]), (true, true), "Home did not move both");
    h.key_press(egui::Key::Delete);
    settle(&mut h);
    assert!(
        h.query_by_label("Delete This Capture?").is_some(),
        "Delete did nothing with a focused card"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_bar_delete_returns_focus() {
    let dir = scratch("history-bar-delete");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let tile = h
        .query_all_by_label_contains(" by 40, ")
        .find_map(|n| n.accesskit_node().label())
        .expect("no cards");
    h.get_by_label(&tile).focus();
    settle(&mut h);
    let bar = |h: &Harness<'_, Rig>| {
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Delete\u{2026}")
            .accesskit_node()
            .is_focused()
    };
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Delete\u{2026}")
        .focus();
    settle(&mut h);
    assert!(bar(&h), "the bar button did not take focus");
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert!(h.query_by_label("Delete This Capture?").is_some());
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(h.query_by_label("Delete This Capture?").is_none());
    assert!(bar(&h), "focus was lost after the prompt closed");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_value_box_steps_with_arrow_keys() {
    let dir = scratch("settings-box-keys");
    let sh = shared(&dir);
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (900.0, 2400.0));
    settle(&mut h);
    let value = |h: &Harness<'_, Rig>| {
        h.query_all_by_role(egui::accesskit::Role::SpinButton)
            .next()
            .and_then(|n| n.accesskit_node().numeric_value())
    };
    let before = value(&h).expect("no value box on the first page");
    h.query_all_by_role(egui::accesskit::Role::SpinButton)
        .next()
        .expect("no value box")
        .focus();
    settle(&mut h);
    h.key_press(egui::Key::ArrowUp);
    settle(&mut h);
    assert_eq!(value(&h), Some(before + 1.0), "Up did not step by one");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A screen reader hears the setting's name on a slider's value box, not its unit.
#[test]
fn settings_value_boxes_are_named_after_the_setting() {
    let dir = scratch("settings-box-names");
    let sh = shared(&dir);
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (900.0, 2400.0));
    settle(&mut h);
    let labels: Vec<String> = h
        .query_all_by_role(egui::accesskit::Role::SpinButton)
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    assert!(!labels.is_empty(), "no value boxes on the first page");
    for l in &labels {
        assert!(l.chars().count() > 3, "value box named {l:?}");
    }
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Picking a dropdown row with the keyboard puts focus back on the dropdown.
#[test]
fn settings_dropdown_keeps_focus_after_a_keyboard_pick() {
    let dir = scratch("settings-combo-focus");
    let sh = shared(&dir);
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (900.0, 2400.0));
    settle(&mut h);
    let focused_combo = |h: &Harness<'_, Rig>| {
        h.query_all_by_role(egui::accesskit::Role::ComboBox)
            .any(|n| n.accesskit_node().is_focused())
    };
    h.query_all_by_role(egui::accesskit::Role::ComboBox)
        .next()
        .expect("no dropdown on the first page")
        .focus();
    settle(&mut h);
    assert!(focused_combo(&h), "the dropdown did not take focus");
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    h.key_press(egui::Key::ArrowDown);
    settle(&mut h);
    assert!(!focused_combo(&h), "Down did not move into the list");
    h.key_press(egui::Key::Enter);
    settle(&mut h);
    assert!(focused_combo(&h), "focus did not return to the dropdown");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Tab walks History's action bar left to right: Star comes before Delete.
#[test]
fn history_action_bar_tabs_left_to_right() {
    let dir = scratch("history-bar-order");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let tile = h
        .query_all_by_label_contains(" by 40, ")
        .find_map(|n| n.accesskit_node().label())
        .expect("no cards");
    h.get_by_label(&tile).focus();
    settle(&mut h);
    // Still right-aligned and in the same visual order.
    let edges = |h: &Harness<'_, Rig>, label: &str| {
        let r = h
            .get_by_role_and_label(egui::accesskit::Role::Button, label)
            .rect();
        (r.left(), r.right())
    };
    let (star, del) = (edges(&h, "Star"), edges(&h, "Delete\u{2026}"));
    assert!(
        star.1 <= del.0,
        "Star is not left of Delete: {star:?} {del:?}"
    );
    assert!(
        (1280.0 - del.1) < 40.0,
        "the bar is not at the right edge: {del:?}"
    );
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Star")
        .focus();
    settle(&mut h);
    h.key_press(egui::Key::Tab);
    settle(&mut h);
    assert!(
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Delete\u{2026}")
            .accesskit_node()
            .is_focused(),
        "Tab from Star did not reach Delete"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Dragging a card asks the shell to drag that capture's file out; with several selected,
/// dragging one of them takes them all.
#[test]
fn history_card_drag_takes_the_selection() {
    let dir = scratch("history-drag");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let rects: Vec<egui::Rect> = h
        .query_all_by_label_contains(" by 40, ")
        .map(|n| n.rect())
        .collect();
    let total = rects.len();
    assert!(total >= 2, "need two cards, have {total}");
    let dragged = |h: &mut Harness<'_, Rig>| -> Vec<usize> {
        let got = h
            .state()
            .shared
            .outbox
            .iter()
            .filter_map(|c| match c {
                crate::state::Command::DragItems { ids, .. } => Some(ids.len()),
                _ => None,
            })
            .collect();
        h.state_mut().shared.outbox.clear();
        got
    };
    let drag = |h: &mut Harness<'_, Rig>, from: egui::Pos2| {
        h.drag_at(from);
        h.step();
        h.hover_at(from + egui::vec2(40.0, 24.0));
        h.step();
        h.drop_at(from + egui::vec2(40.0, 24.0));
        settle(h);
    };

    // A plain click drags nothing.
    h.drag_at(rects[1].center());
    h.step();
    h.drop_at(rects[1].center());
    settle(&mut h);
    assert_eq!(
        dragged(&mut h),
        Vec::<usize>::new(),
        "a click started a drag"
    );

    // One card: its file alone.
    drag(&mut h, rects[1].center());
    assert_eq!(dragged(&mut h), vec![1], "one card did not drag one file");

    // Every card selected: dragging one takes them all, once.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    settle(&mut h);
    drag(&mut h, rects[0].center());
    assert_eq!(
        dragged(&mut h),
        vec![total],
        "the selection did not go along"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ctrl+A selects every capture: the action bar offers Star All and Delete for all of them,
/// Delete asks once, and Esc goes back to one selected capture.
#[test]
fn history_multi_select_stars_and_deletes_together() {
    let dir = scratch("history-multi");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let cards = |h: &Harness<'_, Rig>| h.query_all_by_label_contains(" by 40, ").count();
    let total = cards(&h);
    assert!(total >= 2, "need two cards, have {total}");
    let tile = h
        .query_all_by_label_contains(" by 40, ")
        .find_map(|n| n.accesskit_node().label())
        .expect("no cards");
    h.get_by_label(&tile).focus();
    settle(&mut h);
    let has_action = |h: &Harness<'_, Rig>, label: &str| {
        h.query_all_by_role(egui::accesskit::Role::Button)
            .any(|n| n.accesskit_node().label().as_deref() == Some(label))
    };
    assert!(
        has_action(&h, "Pin to Screen"),
        "one capture selected: no Pin button"
    );

    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    settle(&mut h);
    assert!(has_action(&h, "Star All"), "no Star All after Ctrl+A");
    assert!(
        !has_action(&h, "Pin to Screen"),
        "Pin is offered for several captures"
    );
    let selected = h
        .query_all_by_label_contains(" by 40, ")
        .filter(is_on)
        .count();
    assert_eq!(selected, total, "not every card reads as selected");

    // Copy Files hands every selected capture to the shell in one command.
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Copy Files")
        .click();
    settle(&mut h);
    let copied = h.state().shared.outbox.iter().find_map(|c| match c {
        crate::state::Command::CopyItemFiles(ids) => Some(ids.len()),
        _ => None,
    });
    assert_eq!(copied, Some(total), "Copy Files did not take every capture");

    // Esc drops back to one capture.
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(
        has_action(&h, "Pin to Screen"),
        "Esc did not end the multi-selection"
    );

    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    settle(&mut h);
    h.key_press(egui::Key::Delete);
    settle(&mut h);
    let title = format!("Delete {total} Captures?");
    assert!(
        h.query_by_label(&title).is_some(),
        "no prompt titled {title:?}"
    );
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Delete")
        .click();
    settle(&mut h);
    assert_eq!(cards(&h), 0, "cards are left after deleting all");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ctrl+Click adds a card to the selection and takes it out again; Shift+Click selects the
/// range from the current card.
#[test]
fn history_ctrl_and_shift_click_select_several() {
    let dir = scratch("history-multi-click");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let labels: Vec<String> = h
        .query_all_by_label_contains(" by 40, ")
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    assert!(labels.len() >= 3, "need three cards, have {}", labels.len());
    let picked = |h: &Harness<'_, Rig>| {
        h.query_all_by_label_contains(" by 40, ")
            .filter(is_on)
            .count()
    };
    h.get_by_label(&labels[0]).click();
    settle(&mut h);
    assert_eq!(picked(&h), 1);
    h.get_by_label(&labels[1])
        .click_modifiers(egui::Modifiers::COMMAND);
    settle(&mut h);
    assert_eq!(picked(&h), 2, "Ctrl+Click did not add the second card");
    h.get_by_label(&labels[1])
        .click_modifiers(egui::Modifiers::COMMAND);
    settle(&mut h);
    assert_eq!(picked(&h), 1, "Ctrl+Click did not take the card out again");
    h.get_by_label(&labels[2])
        .click_modifiers(egui::Modifiers::SHIFT);
    settle(&mut h);
    assert_eq!(picked(&h), 3, "Shift+Click did not select the range");
    // A plain click goes back to one.
    h.get_by_label(&labels[1]).click();
    settle(&mut h);
    assert_eq!(picked(&h), 1);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Shift+arrows grow and shrink the selection from the card it started on.
#[test]
fn history_shift_arrows_select_a_range() {
    let dir = scratch("history-shift-arrows");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let labels: Vec<String> = h
        .query_all_by_label_contains(" by 40, ")
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    assert_eq!(labels.len(), 3);
    let picked = |h: &Harness<'_, Rig>| {
        h.query_all_by_label_contains(" by 40, ")
            .filter(is_on)
            .count()
    };
    h.get_by_label(&labels[0]).focus();
    settle(&mut h);
    for (key, want) in [
        (egui::Key::ArrowRight, 2),
        (egui::Key::ArrowRight, 3),
        (egui::Key::ArrowLeft, 2),
        (egui::Key::ArrowLeft, 1),
    ] {
        h.key_press_modifiers(egui::Modifiers::SHIFT, key);
        settle(&mut h);
        assert_eq!(picked(&h), want, "after Shift+{key:?}");
    }
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Menu key opens the selected card's menu with the keyboard in it; Esc closes it and the
/// card has the keyboard again.
#[test]
fn history_menu_key_opens_the_card_menu() {
    let dir = scratch("history-menu-key");
    let sh = shared(&dir);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let card = h
        .query_all_by_label_contains(" by 40, ")
        .find_map(|n| n.accesskit_node().label())
        .expect("no cards");
    h.get_by_label(&card).focus();
    settle(&mut h);
    let open = |h: &Harness<'_, Rig>| egui::Popup::is_any_open(&h.ctx);
    let focused = |h: &Harness<'_, Rig>| h.get_by_label(&card).accesskit_node().is_focused();
    assert!(!open(&h) && focused(&h));
    h.key_press(egui::Key::Menu);
    settle(&mut h);
    assert!(open(&h), "the Menu key did not open the menu");
    assert!(!focused(&h), "the keyboard stayed on the card");
    assert!(
        h.ctx.memory(|m| m.focused().is_some()),
        "no menu item has the keyboard"
    );
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    assert!(!open(&h), "Esc did not close the menu");
    assert!(!h.state().closed, "Esc closed History, not just the menu");
    assert!(focused(&h), "the card did not get the keyboard back");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Captures being deleted are left out of the grid.
#[test]
fn history_hides_captures_being_deleted() {
    let dir = scratch("history-deleting");
    let mut sh = shared(&dir);
    let all = stinkshot_history::Query {
        limit: 10,
        ..Default::default()
    };
    let items = sh.history.query(&all).unwrap();
    assert_eq!(items.len(), 3);
    sh.deleting.insert(items[0].id);
    let gone = crate::a11y::item_name(&items[0]);
    let s = crate::history_ui::HistoryWindow::new(&sh);
    let mut h = harness(sh, Box::new(s), (1280.0, 820.0));
    settle(&mut h);
    let cards: Vec<String> = h
        .query_all_by_label_contains(" by 40, ")
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(!cards.contains(&gone), "the card being deleted still shows");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Tab through a Settings page longer than the window keeps the focused control in view.
#[test]
fn settings_page_scrolls_with_tab() {
    let dir = scratch("settings-tab-scroll");
    let sh = shared(&dir);
    let mut s = crate::settings_ui::SettingsWindow::new();
    s.show_section(crate::settings_ui::Section::Hotkeys);
    let size = (900.0, 520.0);
    let mut h = harness(sh, Box::new(s), size);
    settle(&mut h);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0, size.1));
    let mut scrolled = false;
    for i in 0..60 {
        let before = h.ctx.memory(|m| m.focused());
        h.key_press(egui::Key::Tab);
        h.run_steps(20);
        let Some(id) = h.ctx.memory(|m| m.focused()) else {
            continue;
        };
        let Some(r) = h.ctx.read_response(id) else {
            continue;
        };
        assert!(
            screen.contains_rect(r.rect.shrink(1.0)),
            "Tab {i} focused {:?}, off screen (from {before:?})",
            r.rect
        );
        scrolled |= r.rect.top() > 300.0;
    }
    assert!(scrolled, "Tab never got down the page");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Details are in the log" points at Help > File Locations: searching Settings for the log
/// finds that row.
#[test]
fn settings_search_finds_the_log() {
    let dir = scratch("settings-search-log");
    let sh = shared(&dir);
    let s = crate::settings_ui::SettingsWindow::new();
    let mut h = harness(sh, Box::new(s), (1040.0, 760.0));
    settle(&mut h);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::F);
    settle(&mut h);
    h.event(egui::Event::Text("log".into()));
    settle(&mut h);
    assert!(
        h.query_all_by_role(egui::accesskit::Role::Button).any(|n| n
            .accesskit_node()
            .label()
            .as_deref()
            == Some("Show")),
        "no Show button for the log file"
    );
    // Ctrl+F again selects the text: typing replaces it.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::F);
    settle(&mut h);
    h.event(egui::Event::Text("zzzz".into()));
    settle(&mut h);
    assert!(
        h.query_all_by_label_contains("zzzz").count() == 0
            && h.query_by_label(crate::l10n::tr!("settings.search.none"))
                .is_some(),
        "the new search did not replace the old one"
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Trim window on a recording whose sound is silence.
#[cfg(windows)]
#[test]
fn trim_plays_the_recording_and_lets_go_of_it() {
    use stinkshot_record::testing::{Clip, Tone};

    let dir = scratch("trim-play");
    let path = dir.join("take.mp4");
    let clip = Clip {
        width: 320,
        height: 180,
        fps: 30,
        frames: 60,
        sound: Some(Tone {
            samples: 96_000,
            loudness: 0,
        }),
    };
    clip.write(&path, |i| [i as u8 * 4, 120, 60, 255].repeat(320 * 180))
        .unwrap();
    use_trim(&dir, &path);
    let _ = std::fs::remove_dir_all(&dir);
}

/// X cuts a part out at the playhead, playing goes around it, and Delete puts it back.
#[cfg(windows)]
#[test]
fn trim_cuts_a_part_out() {
    use egui::accesskit::Role;
    use std::time::Instant;
    use stinkshot_record::testing::Clip;

    fn value(h: &Harness<'_, Rig>, name: &str) -> f64 {
        let slider = h.get_by_role_and_label(Role::Slider, name);
        slider.accesskit_node().numeric_value().expect("a value")
    }
    let dir = scratch("trim-cut");
    let path = dir.join("take.mp4");
    let clip = Clip {
        width: 320,
        height: 180,
        fps: 30,
        frames: 60,
        sound: None,
    };
    clip.write(&path, |i| [i as u8 * 4, 120, 60, 255].repeat(320 * 180))
        .unwrap();
    let info = stinkshot_record::probe(&path).unwrap();
    let length = info.duration.as_secs_f64();
    let surface = crate::record_ui::TrimWindow::new(path, info);
    let mut h = harness(shared(&dir), Box::new(surface), (560.0, 600.0));
    settle(&mut h);
    // To 0.5 s, then the end of the cut to 1.5 s.
    for _ in 0..5 {
        h.key_press(egui::Key::ArrowRight);
        h.step();
    }
    h.key_press(egui::Key::X);
    settle(&mut h);
    let from = value(&h, "Cut Start");
    assert!((from - 0.5).abs() < 1e-6, "cut at {from}");
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowRight);
    settle(&mut h);
    let to = value(&h, "Cut End");
    assert!(to > 1.5, "the cut ends at {to}");
    let mut missing = Vec::new();
    unnamed(&h, "Trim", &mut missing);
    assert!(missing.is_empty(), "unnamed controls: {missing:?}");

    // Twice around: never in the cut, on both sides of it.
    h.key_press(egui::Key::Space);
    let (mut last, mut rounds, mut before, mut after) = (f64::MAX, 0, false, false);
    let give_up = Instant::now() + Duration::from_secs(20);
    while rounds < 3 {
        assert!(Instant::now() < give_up, "waited too long");
        std::thread::sleep(Duration::from_millis(5));
        h.step();
        let at = value(&h, "Playhead");
        assert!(!(from..to - 0.06).contains(&at), "played {at} in the cut");
        before |= at < from;
        after |= at >= to - 0.06;
        rounds += i32::from(at < last - 0.2);
        last = at;
    }
    assert!(before && after);
    h.key_press(egui::Key::Space);
    settle(&mut h);

    h.key_press(egui::Key::Enter);
    h.step();
    match h.state().shared.outbox.as_slice() {
        [crate::state::Command::TrimDone { keep, .. }] => {
            let secs = |t: Duration| t.as_secs_f64();
            assert_eq!(keep.len(), 2);
            assert!(keep[0].start.is_zero() && (secs(keep[0].end) - from).abs() < 1e-3);
            assert!((secs(keep[1].start) - to).abs() < 1e-3);
            assert!((secs(keep[1].end) - length).abs() < 1e-3);
        }
        other => panic!("Enter asked for {other:?}"),
    }
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Put Back button on the strip, and Delete.
#[test]
fn trim_puts_a_part_back() {
    use egui::accesskit::Role;
    let dir = scratch("trim-back");
    let info = stinkshot_record::MediaInfo {
        duration: Duration::from_secs(42),
        width: 1280,
        height: 720,
        fps: 30.0,
        has_audio: false,
    };
    let surface = crate::record_ui::TrimWindow::new(dir.join("missing.mp4"), info);
    let mut h = harness(shared(&dir), Box::new(surface), (560.0, 600.0));
    settle(&mut h);
    let cuts = |h: &Harness<'_, Rig>| {
        h.query_all_by_role_and_label(Role::Button, "Put Back")
            .count()
    };
    h.get_by_role_and_label(Role::Button, "Cut Out").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::Button, "Cut Out").click();
    settle(&mut h);
    assert_eq!(cuts(&h), 2);
    h.get_all_by_role_and_label(Role::Button, "Put Back")
        .next()
        .unwrap()
        .click();
    settle(&mut h);
    assert_eq!(cuts(&h), 1);
    h.get_by_role_and_label(Role::Slider, "Cut End").focus();
    settle(&mut h);
    h.key_press(egui::Key::Delete);
    settle(&mut h);
    assert_eq!(cuts(&h), 0);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same on a copy of the recording named by `STINKSHOT_CLIP`, such as the one `av_harness`
/// keeps. Its sound is played.
#[cfg(windows)]
#[test]
#[ignore = "plays the recording named by STINKSHOT_CLIP"]
fn trim_plays_a_real_recording() {
    let clip = std::env::var("STINKSHOT_CLIP").expect("STINKSHOT_CLIP");
    let dir = scratch("trim-real");
    let path = dir.join("take.mp4");
    std::fs::copy(clip, &path).unwrap();
    use_trim(&dir, &path);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Space plays the kept part over and over, M mutes it, and once Enter saves, nothing in the
/// window has the file open.
#[cfg(windows)]
fn use_trim(dir: &std::path::Path, path: &std::path::Path) {
    use egui::accesskit::Role;
    use std::time::Instant;

    /// Frames in real time until `done`: the player runs on its own clock.
    fn until(
        h: &mut Harness<'_, Rig>,
        what: &str,
        mut done: impl FnMut(&Harness<'_, Rig>) -> bool,
    ) {
        let give_up = Instant::now() + Duration::from_secs(20);
        while !done(h) {
            assert!(Instant::now() < give_up, "waited too long: {what}");
            std::thread::sleep(Duration::from_millis(10));
            h.step();
        }
    }
    fn playhead(h: &Harness<'_, Rig>) -> f64 {
        let slider = h.get_by_role_and_label(Role::Slider, "Playhead");
        slider.accesskit_node().numeric_value().expect("a value")
    }
    fn has_button(h: &Harness<'_, Rig>, name: &str) -> bool {
        h.query_by_role_and_label(Role::Button, name).is_some()
    }

    let info = stinkshot_record::probe(path).unwrap();
    assert!(info.has_audio);
    let length = info.duration.as_secs_f64();
    let surface = crate::record_ui::TrimWindow::new(path.to_path_buf(), info);
    let mut h = harness(shared(dir), Box::new(surface), (560.0, 600.0));
    settle(&mut h);
    let mut missing = Vec::new();
    unnamed(&h, "Trim", &mut missing);
    assert!(missing.is_empty(), "unnamed controls: {missing:?}");
    assert!(has_button(&h, "Play") && has_button(&h, "Mute"));

    h.key_press(egui::Key::Space);
    until(&mut h, "it plays", |h| playhead(h) > 0.4);
    assert!(has_button(&h, "Pause"));
    h.key_press(egui::Key::M);
    until(&mut h, "it is muted", |h| has_button(h, "Unmute"));
    assert!(has_button(&h, "Pause"), "muting stopped it");

    // O ends the kept part here: that stops it, and Space plays from the start, around.
    h.key_press(egui::Key::O);
    until(&mut h, "O stops it", |h| has_button(h, "Play"));
    let end = playhead(&h);
    assert!((0.4..length - 0.05).contains(&end), "stopped at {end}");
    h.key_press(egui::Key::Space);
    let (mut last, mut rounds) = (f64::MAX, 0);
    until(&mut h, "it goes around", |h| {
        let at = playhead(h);
        assert!(at <= end, "played {at}, past the end at {end}");
        rounds += i32::from(at < last - 0.2);
        last = at;
        rounds == 2
    });

    h.key_press(egui::Key::Enter);
    h.step();
    match h.state().shared.outbox.as_slice() {
        [
            crate::state::Command::TrimDone {
                keep,
                as_mp4: true,
                as_gif: false,
            },
        ] => {
            assert_eq!(keep.len(), 1);
            assert_eq!(keep[0].start, Duration::ZERO);
            assert!((keep[0].end.as_secs_f64() - end).abs() < 1e-3);
        }
        other => panic!("Enter asked for {other:?}"),
    }
    // The shell moves the file; the window goes on drawing meanwhile.
    let saved = dir.join("saved.mp4");
    until(&mut h, "the file is free", |_| {
        std::fs::rename(path, &saved).is_ok()
    });
    drop(h);
}
