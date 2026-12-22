//! Command line. `stinkshot` with no args starts the tray app.
//!
//!   stinkshot [--tray]                      start (tray only, no window)
//!   stinkshot region|window|full|scroll|ocr|repeat|text|record
//!   stinkshot gif                           old name of record (MP4 or GIF is picked when saving)
//!   stinkshot region --delay N              wait N seconds (1-30), then select a region
//!   stinkshot text --paragraph              capture the selected text's paragraphs
//!                                           trigger in the running instance (starts it if needed)
//!   stinkshot edit <picture>                open a picture file in the editor
//!   stinkshot history|settings              open windows
//!   stinkshot settings --page help          open Settings on a page (help, about, ...)
//!   stinkshot full --out <file> [--monitor N] [--cursor]
//!   stinkshot window --out <file>           (foreground window)  headless: no UI, exits
//!   stinkshot ocr --file <image>            print recognized text to stdout, exits
//!   stinkshot quit                          ask the running instance to exit and wait (installers)
//!   stinkshot --version

use std::path::PathBuf;

use anyhow::{Context, anyhow};
use clap::{Parser, Subcommand};
use stinkshot_core::Rgba;

use crate::state::Command;

#[derive(Debug)]
pub enum CliAction {
    /// Start (or forward to) the app; optionally run a command right away.
    RunApp {
        initial: Option<Command>,
        forward_args: Vec<String>,
    },
    Headless(HeadlessJob),
    /// Ask the running instance (if any) to quit and wait until it has. Never starts one.
    QuitRunning,
}

#[derive(Debug)]
pub enum HeadlessJob {
    Full {
        out: PathBuf,
        monitor: Option<usize>,
        cursor: bool,
    },
    Window {
        out: PathBuf,
        cursor: bool,
    },
    OcrFile {
        file: PathBuf,
    },
}

#[derive(Parser, Debug)]
#[command(
    name = "stinkshot",
    version,
    about = "Private screenshots and screen recording for Windows",
    long_about = "Private screenshots and screen recording for Windows.\n\nWith no arguments Stinkshot starts in the tray. Subcommands act on the running instance and start it if needed. `full --out`, `window --out` and `ocr --file` run headless and exit."
)]
struct Cli {
    /// Start in the tray only (used by start-with-Windows).
    #[arg(long)]
    tray: bool,
    /// CI start-up check (`shell::smoke`): Settings in a temporary profile, a few frames, exit.
    #[arg(long, hide = true, exclusive = true)]
    smoke_test: bool,
    #[command(subcommand)]
    cmd: Option<Sub>,
}

#[derive(Subcommand, Debug)]
enum Sub {
    /// Capture a region.
    Region {
        /// Wait this many seconds (1-30) first, to capture menus and tooltips.
        #[arg(short, long, value_parser = clap::value_parser!(u32).range(1..=30))]
        delay: Option<u32>,
    },
    /// Capture the foreground window. With --out, runs headless.
    Window {
        /// Write the capture to this file (png, jpg, webp or pdf by extension) and exit.
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Include the mouse cursor (with --out).
        #[arg(long, requires = "out")]
        cursor: bool,
    },
    /// Capture a full monitor. With --out, runs headless.
    Full {
        /// Write the capture to this file (png, jpg, webp or pdf by extension) and exit.
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Monitor number, 1-based, in system order (with --out). Default: the monitor
        /// under the cursor.
        #[arg(short, long, value_parser = monitor_number, requires = "out")]
        monitor: Option<usize>,
        /// Include the mouse cursor (with --out).
        #[arg(long, requires = "out")]
        cursor: bool,
    },
    /// Scrolling capture.
    Scroll,
    /// Select a region and copy its text. With --file, print an image's text and exit.
    Ocr {
        #[arg(short, long)]
        file: Option<PathBuf>,
    },
    /// Capture the last region again.
    Repeat,
    /// Capture the text selected in the focused app.
    Text {
        /// Grow the selection to whole paragraphs first.
        #[arg(short, long)]
        paragraph: bool,
    },
    /// Pick a color anywhere on screen and copy it (hex, RGB or HSL).
    PickColor,
    /// Pin the picture, picture file or text on the clipboard to the screen.
    Pin,
    /// Record the screen; save as MP4 or GIF after. Run again to stop.
    #[command(alias = "gif")]
    Record,
    /// Open a picture file in the editor. The file itself is never changed.
    Edit {
        /// Any picture Windows can read.
        file: PathBuf,
    },
    /// Open the history window.
    History,
    /// Open the settings window.
    Settings {
        /// Page to open, e.g. help or about.
        #[arg(long)]
        page: Option<String>,
    },
    /// Check for a newer release and install it. Needs Check for Updates on in Settings >
    /// Privacy.
    Update,
    /// Save a diagnostics report (log, PC and display details) to the Desktop for a bug
    /// report.
    Diagnostics,
    /// Ask the running instance to exit and wait for it (used by the installer).
    Quit,
    /// Soak test driver commands (`soak` feature builds only).
    #[cfg(feature = "soak")]
    #[command(hide = true)]
    Soak {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn command_of(sub: &Sub) -> Command {
    match sub {
        Sub::Region { delay: None } => Command::CaptureRegion,
        Sub::Region { delay: Some(s) } => Command::CaptureRegionDelayed { secs: Some(*s) },
        Sub::Window { .. } => Command::CaptureWindow,
        Sub::Full { .. } => Command::CaptureFullscreen,
        Sub::Scroll => Command::CaptureScrolling,
        Sub::Ocr { .. } => Command::OcrRegion,
        Sub::Repeat => Command::RepeatLastRegion,
        Sub::Text { paragraph } => Command::CaptureSelectedText {
            paragraph: *paragraph,
        },
        Sub::PickColor => Command::PickColor,
        Sub::Pin => Command::PinClipboard,
        Sub::Record => Command::Record,
        Sub::Edit { file } => Command::OpenPicture(file.clone()),
        Sub::History => Command::OpenHistory,
        Sub::Settings { page } => match page
            .as_deref()
            .and_then(crate::settings_ui::Section::from_name)
        {
            Some(s) => Command::OpenSettingsAt(s),
            None => Command::OpenSettings,
        },
        Sub::Update => Command::UpdateNow,
        Sub::Diagnostics => Command::SaveDiagnostics,
        Sub::Quit => Command::Quit,
        #[cfg(feature = "soak")]
        Sub::Soak { args } => Command::Soak(args.clone()),
    }
}

/// `--monitor` counts from 1: 0 is an error, not another name for the first monitor.
fn monitor_number(s: &str) -> Result<usize, String> {
    match s.trim().parse::<usize>() {
        Ok(0) => Err("monitor numbers start at 1".into()),
        Ok(n) => Ok(n),
        Err(_) => Err("expected a monitor number (1, 2, ...)".into()),
    }
}

fn headless_of(sub: &Sub) -> Option<HeadlessJob> {
    match sub {
        Sub::Window {
            out: Some(out),
            cursor,
        } => Some(HeadlessJob::Window {
            out: out.clone(),
            cursor: *cursor,
        }),
        Sub::Full {
            out: Some(out),
            monitor,
            cursor,
        } => Some(HeadlessJob::Full {
            out: out.clone(),
            monitor: monitor.map(|m| m.saturating_sub(1)),
            cursor: *cursor,
        }),
        Sub::Ocr { file: Some(file) } => Some(HeadlessJob::OcrFile { file: file.clone() }),
        _ => None,
    }
}

fn into_action(mut cli: Cli, mut raw_args: Vec<String>) -> CliAction {
    if let Some(Sub::Edit { file }) = &mut cli.cmd {
        // The running instance has another current folder.
        if let Ok(full) = std::path::absolute(&*file) {
            *file = full;
        }
        raw_args = ["edit", "--"].map(String::from).to_vec();
        raw_args.push(file.to_string_lossy().into_owned());
    }
    if let Some(sub) = &cli.cmd {
        if matches!(sub, Sub::Quit) {
            return CliAction::QuitRunning;
        }
        if let Some(job) = headless_of(sub) {
            return CliAction::Headless(job);
        }
        return CliAction::RunApp {
            initial: Some(command_of(sub)),
            forward_args: raw_args,
        };
    }
    // Plain `stinkshot` (not `--tray`) launched again by the user: open History in the
    // running instance instead of silently doing nothing.
    let forward_args = if cli.tray {
        Vec::new()
    } else {
        vec!["history".to_string()]
    };
    CliAction::RunApp {
        initial: None,
        forward_args,
    }
}

/// Parse the process arguments. Prints help/version/usage errors and exits as clap does.
pub fn parse() -> CliAction {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut cli = parse_from(std::env::args()).unwrap_or_else(|e| e.exit());
    // The Store build's startup task cannot pass `--tray`: a startup launch is a tray launch.
    if stinkshot_platform::system::launched_at_startup() {
        cli.tray = true;
    }
    into_action(cli, raw)
}

/// `Cli::try_parse_from`, plus the one rule clap cannot express: `--smoke-test` takes no
/// subcommand (`exclusive` only covers arguments).
fn parse_from(argv: impl IntoIterator<Item = String>) -> Result<Cli, clap::Error> {
    let cli = Cli::try_parse_from(argv)?;
    if cli.smoke_test && cli.cmd.is_some() {
        return Err(<Cli as clap::CommandFactory>::command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "--smoke-test cannot be used with a subcommand",
        ));
    }
    Ok(cli)
}

/// `stinkshot --smoke-test`. Anything else (including a usage error) is left to `parse`.
pub fn smoke_test_requested() -> bool {
    is_smoke_test(std::env::args())
}

fn is_smoke_test(argv: impl IntoIterator<Item = String>) -> bool {
    parse_from(argv).is_ok_and(|c| c.smoke_test)
}

/// Map forwarded IPC args (same grammar as `parse`) to a command.
pub fn command_from_args(args: &[String]) -> Option<Command> {
    let argv = std::iter::once("stinkshot".to_string()).chain(args.iter().cloned());
    let cli = Cli::try_parse_from(argv).ok()?;
    cli.cmd.as_ref().map(command_of)
}

fn save_to(img: &Rgba, out: &std::path::Path) -> anyhow::Result<()> {
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    crate::filedialog::encode_for_path(img, out, 90)
        .and_then(|bytes| stinkshot_core::image::write_atomic(out, &bytes))
        .with_context(|| format!("write {}", out.display()))
}

pub fn run_headless(job: HeadlessJob) -> anyhow::Result<()> {
    use stinkshot_platform::{capture, input, monitors, windows_enum};
    match job {
        HeadlessJob::Full {
            out,
            monitor,
            cursor,
        } => {
            let mons = monitors::list();
            let rect = match monitor {
                Some(i) => {
                    mons.get(i)
                        .ok_or_else(|| {
                            anyhow!("monitor {} not found ({} connected)", i + 1, mons.len())
                        })?
                        .rect
                }
                None => monitors::at_point(input::cursor_pos())
                    .map(|m| m.rect)
                    .unwrap_or_else(monitors::virtual_bounds),
            };
            // One shot: GDI for just this monitor. A duplication session (what the running
            // app keeps warm) would cost far more to build than it saves here.
            let img = capture::capture_rect_once(rect, cursor)?;
            if img.width == 0 || img.height == 0 {
                return Err(anyhow!("monitor rectangle is outside the captured desktop"));
            }
            save_to(&img, &out)
        }
        HeadlessJob::Window { out, cursor } => {
            let (cfg, _) = stinkshot_core::config::Config::load();
            let win = windows_enum::foreground().ok_or_else(|| anyhow!("no foreground window"))?;
            let img = crate::capture_ops::capture_window_image(&cfg, &win, cursor)?;
            save_to(&img, &out)
        }
        HeadlessJob::OcrFile { file } => {
            let img = Rgba::load(&file).with_context(|| format!("read {}", file.display()))?;
            let engine =
                stinkshot_platform::ocr::WindowsOcr::new().context("no OCR language installed")?;
            use stinkshot_platform::ocr::OcrEngine;
            let result = engine.recognize(&img)?;
            println!("{}", result.text);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn cli(a: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("stinkshot").chain(a.iter().copied())).unwrap()
    }

    /// The soak test driver's commands exist only in `--features soak` builds.
    #[test]
    #[cfg(not(feature = "soak"))]
    fn soak_commands_are_not_in_normal_builds() {
        assert!(command_from_args(&args(&["soak", "window", "1"])).is_none());
        assert!(
            Cli::try_parse_from(["stinkshot", "soak", "search", "x"]).is_err(),
            "soak must not parse"
        );
    }

    #[test]
    fn smoke_test_flag_is_alone_and_hidden() {
        assert!(is_smoke_test(args(&["stinkshot", "--smoke-test"])));
        assert!(!is_smoke_test(args(&["stinkshot"])));
        assert!(!is_smoke_test(args(&["stinkshot", "--tray"])));
        for bad in [&["--smoke-test", "--tray"][..], &["--smoke-test", "region"]] {
            let argv = args(&[&["stinkshot"], bad].concat());
            assert!(!is_smoke_test(argv.clone()));
            assert!(parse_from(argv).is_err(), "{bad:?} must not parse");
        }
        // Forwarded to a running instance it is no command.
        assert!(command_from_args(&args(&["--smoke-test"])).is_none());
        let help = <Cli as clap::CommandFactory>::command()
            .render_long_help()
            .to_string();
        assert!(!help.contains("smoke"), "{help}");
    }

    #[test]
    fn region_delay_is_bounded() {
        assert!(matches!(
            command_from_args(&args(&["region", "--delay", "5"])),
            Some(Command::CaptureRegionDelayed { secs: Some(5) })
        ));
        assert!(matches!(
            command_from_args(&args(&["region", "-d", "30"])),
            Some(Command::CaptureRegionDelayed { secs: Some(30) })
        ));
        for bad in ["0", "31", "x"] {
            assert!(Cli::try_parse_from(["stinkshot", "region", "--delay", bad]).is_err());
        }
    }

    #[test]
    fn maps_simple_commands() {
        assert!(matches!(
            command_from_args(&args(&["region"])),
            Some(Command::CaptureRegion)
        ));
        assert!(matches!(
            command_from_args(&args(&["scroll"])),
            Some(Command::CaptureScrolling)
        ));
        assert!(matches!(
            command_from_args(&args(&["repeat"])),
            Some(Command::RepeatLastRegion)
        ));
        assert!(matches!(
            command_from_args(&args(&["text"])),
            Some(Command::CaptureSelectedText { paragraph: false })
        ));
        assert!(matches!(
            command_from_args(&args(&["text", "--paragraph"])),
            Some(Command::CaptureSelectedText { paragraph: true })
        ));
        assert!(matches!(
            command_from_args(&args(&["pick-color"])),
            Some(Command::PickColor)
        ));
        assert!(matches!(
            command_from_args(&args(&["pin"])),
            Some(Command::PinClipboard)
        ));
        assert!(matches!(
            command_from_args(&args(&["record"])),
            Some(Command::Record)
        ));
        assert!(matches!(
            command_from_args(&args(&["gif"])),
            Some(Command::Record)
        ));
        assert!(matches!(
            command_from_args(&args(&["history"])),
            Some(Command::OpenHistory)
        ));
        assert!(matches!(
            command_from_args(&args(&["settings"])),
            Some(Command::OpenSettings)
        ));
        assert!(matches!(
            command_from_args(&args(&["diagnostics"])),
            Some(Command::SaveDiagnostics)
        ));
        assert!(matches!(
            command_from_args(&args(&["settings", "--page", "help"])),
            Some(Command::OpenSettingsAt(crate::settings_ui::Section::Help))
        ));
        assert!(matches!(
            command_from_args(&args(&["ocr"])),
            Some(Command::OcrRegion)
        ));
        assert!(matches!(
            command_from_args(&args(&["full"])),
            Some(Command::CaptureFullscreen)
        ));
        assert!(matches!(
            command_from_args(&args(&["window"])),
            Some(Command::CaptureWindow)
        ));
    }

    #[test]
    fn edit_hands_over_a_full_path() {
        let file = std::path::absolute("some picture.png").unwrap();
        let CliAction::RunApp {
            initial,
            forward_args,
        } = into_action(
            cli(&["edit", "some picture.png"]),
            args(&["edit", "some picture.png"]),
        )
        else {
            panic!("edit is a command");
        };
        assert!(matches!(initial, Some(Command::OpenPicture(f)) if f == file));
        // What the running instance gets means the same file from any folder.
        assert!(matches!(
            command_from_args(&forward_args),
            Some(Command::OpenPicture(f)) if f == file
        ));
        // A name that looks like an option is still a file.
        let odd = args(&["edit", "--", "--odd.png"]);
        assert!(matches!(
            command_from_args(&odd),
            Some(Command::OpenPicture(f)) if f.ends_with("--odd.png")
        ));
        assert!(Cli::try_parse_from(["stinkshot", "edit"]).is_err());
    }

    #[test]
    fn no_command_for_tray_or_garbage() {
        assert!(command_from_args(&[]).is_none());
        assert!(command_from_args(&args(&["--tray"])).is_none());
        assert!(command_from_args(&args(&["frobnicate"])).is_none());
    }

    #[test]
    fn monitor_zero_is_rejected() {
        assert_eq!(monitor_number("1"), Ok(1));
        assert_eq!(monitor_number("3"), Ok(3));
        assert!(monitor_number("0").is_err());
        assert!(monitor_number("-1").is_err());
        assert!(monitor_number("two").is_err());
        let argv = ["stinkshot", "full", "--out", "a.png", "--monitor", "0"];
        let err = Cli::try_parse_from(argv).expect_err("--monitor 0 is an error");
        assert!(err.to_string().contains("start at 1"), "{err}");
    }

    #[test]
    fn headless_jobs() {
        match into_action(
            cli(&["full", "--out", "a.png", "--monitor", "2", "--cursor"]),
            vec![],
        ) {
            CliAction::Headless(HeadlessJob::Full {
                out,
                monitor,
                cursor,
            }) => {
                assert_eq!(out, PathBuf::from("a.png"));
                assert_eq!(monitor, Some(1));
                assert!(cursor);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            into_action(cli(&["window", "-o", "w.jpg"]), vec![]),
            CliAction::Headless(HeadlessJob::Window { cursor: false, .. })
        ));
        assert!(matches!(
            into_action(cli(&["ocr", "--file", "x.png"]), vec![]),
            CliAction::Headless(HeadlessJob::OcrFile { .. })
        ));
    }

    #[test]
    fn trigger_without_out_runs_app_and_forwards() {
        match into_action(cli(&["full"]), args(&["full"])) {
            CliAction::RunApp {
                initial: Some(Command::CaptureFullscreen),
                forward_args,
            } => {
                assert_eq!(forward_args, args(&["full"]));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn bare_launch_forwards_history_but_tray_does_not() {
        match into_action(cli(&[]), vec![]) {
            CliAction::RunApp {
                initial: None,
                forward_args,
            } => assert_eq!(forward_args, args(&["history"])),
            other => panic!("unexpected {other:?}"),
        }
        match into_action(cli(&["--tray"]), args(&["--tray"])) {
            CliAction::RunApp {
                initial: None,
                forward_args,
            } => assert!(forward_args.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn quit_never_starts_an_instance() {
        assert!(matches!(
            into_action(cli(&["quit"]), args(&["quit"])),
            CliAction::QuitRunning
        ));
        // What the running instance does with the forwarded args.
        assert!(matches!(
            command_from_args(&args(&["quit"])),
            Some(Command::Quit)
        ));
    }
}
