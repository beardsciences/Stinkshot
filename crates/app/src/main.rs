//! Stinkshot entry point. Startup order:
//! 1. `platform::dpi::init()`.
//! 2. Parse CLI (`cli::parse`). Headless jobs (`stinkshot full -o x.png`) run and exit
//!    without UI.
//! 3. Single instance: if another instance runs, forward args over IPC and exit. Otherwise
//!    start the IPC listener at once (commands queue until the shell runs) and warm up the
//!    screen capture session on a worker.
//! 4. Load config, fonts, history, OCR engine; take over PrintScreen if configured.
//! 5. Run eframe with an invisible 1x1 root viewport (never shown); every visible window is
//!    a `Surface` shown as an immediate viewport by `shell::Shell`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod a11y;
mod actions;
mod app_icon;
mod capture_ops;
mod cli;
mod clip_pin;
mod diagnostics;
mod edit_save;
mod errors;
mod filedialog;
mod gpu;
mod help;
mod history_player;
mod history_ui;
mod hotkeys;
mod icon_gen;
mod idle_watch;
mod l10n;
mod logger;
mod logo_anim;
mod overlay;
mod pin;
mod recompress;
mod record_ui;
mod settings_search;
mod settings_ui;
mod shell;
mod state;
#[cfg(test)]
mod surface_shots;
#[cfg(test)]
mod ui_tests;
// Win32 helpers; other systems get a stand-in with the same API.
#[cfg_attr(not(windows), path = "unsupported/sysutil.rs")]
mod sysutil;
mod theme;
mod timing;
mod toast;
mod tour;
mod tray;
mod update;
mod wake;
mod workers;

fn main() -> anyhow::Result<()> {
    restrict_dll_search();
    // Store build: real paths for the package's AppData, before anything reads them.
    stinkshot_platform::system::use_package_data_folders();
    // Before `shell::run` reads the profile: the smoke test switches to a temporary one.
    if cli::smoke_test_requested() {
        shell::smoke::run();
    }
    shell::run()
}

/// DLLs loaded by bare name (wgpu loads `d3dcompiler_47.dll` that way) come from System32
/// only, never from the folder the portable exe was unpacked into, where another program
/// could have planted one. Stinkshot ships no DLLs of its own. The DLLs the exe imports
/// directly are covered by the linker flag in `build.rs`.
#[cfg(not(windows))]
fn restrict_dll_search() {}

#[cfg(windows)]
fn restrict_dll_search() {
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };
    // SAFETY: a process-wide setting made before any other thread exists; no pointers.
    // The logger is not up yet, and a failure only leaves the default search order.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}
