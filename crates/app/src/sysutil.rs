//! Small Win32 helpers the shell needs that `stinkshot-platform` does not provide:
//! console attach for the CLI (the exe uses the GUI subsystem in release), fatal error box,
//! system DPI.

use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    SetStdHandle,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW};
use windows::core::PCWSTR;

/// Make `println!`/`eprintln!` reach the parent console when launched from a terminal.
/// Redirected/piped handles are left untouched. No-op when there is no parent console.
pub fn attach_parent_console() {
    // SAFETY: plain Win32 calls with no pointers into our memory except handles we own.
    unsafe {
        let out_ok = GetStdHandle(STD_OUTPUT_HANDLE)
            .map(|h| !h.is_invalid() && !h.0.is_null())
            .unwrap_or(false);
        let err_ok = GetStdHandle(STD_ERROR_HANDLE)
            .map(|h| !h.is_invalid() && !h.0.is_null())
            .unwrap_or(false);
        if out_ok && err_ok {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        use std::os::windows::io::IntoRawHandle;
        let open = |name: &str| {
            std::fs::OpenOptions::new()
                .write(true)
                .read(true)
                .open(name)
        };
        if !out_ok && let Ok(f) = open("CONOUT$") {
            let h = windows::Win32::Foundation::HANDLE(f.into_raw_handle());
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
        }
        if !err_ok && let Ok(f) = open("CONOUT$") {
            let h = windows::Win32::Foundation::HANDLE(f.into_raw_handle());
            let _ = SetStdHandle(STD_ERROR_HANDLE, h);
        }
    }
}

/// Modal error box for failures before any UI exists.
pub fn fatal_box(title: &str, message: &str) {
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: both buffers are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(m.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

/// Yes/No question box for a choice that cannot wait for a window (quitting with unsaved
/// edits). No is the default button. Blocks the calling thread until answered.
pub fn confirm_box(title: &str, message: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST, MB_YESNO,
    };
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let m: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: both buffers are NUL-terminated and outlive the call.
    let answer = unsafe {
        MessageBoxW(
            None,
            PCWSTR(m.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
    answer == IDYES
}

pub fn system_dpi() -> u32 {
    // SAFETY: no arguments.
    let d = unsafe { GetDpiForSystem() };
    if d == 0 { 96 } else { d }
}

/// Move files to the Recycle Bin in one operation, without UI when they can go there. Where
/// Windows would delete them for good instead (network shares, removable drives, a full or
/// disabled bin) it asks first, once for all of them, and No is an error here. Files that
/// are already gone are skipped. On an error some files may have gone: check which are left.
pub fn recycle(paths: &[std::path::PathBuf]) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    let present: Vec<_> = paths.iter().filter(|p| p.exists()).collect();
    if present.is_empty() {
        return Ok(());
    }
    // pFrom is a list of NUL-terminated paths ending with an extra NUL.
    let mut from: Vec<u16> = Vec::new();
    for p in &present {
        from.extend(p.as_os_str().encode_wide().chain([0]));
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        // FOF_WANTNUKEWARNING overrides FOF_NOCONFIRMATION only when the file cannot be
        // recycled, so a permanent delete is never silent.
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOF_WANTNUKEWARNING)
            .0 as u16,
        ..Default::default()
    };
    // SAFETY: `from` is double-NUL terminated and outlives the call; no other pointers set.
    let rc = unsafe { SHFileOperationW(&mut op) };
    let aborted = op.fAnyOperationsAborted.as_bool();
    if let Some(left) = present.iter().find(|p| p.exists()) {
        anyhow::bail!(
            "could not move {} to the Recycle Bin (code {rc}, aborted: {aborted}, {} files asked for)",
            left.display(),
            present.len()
        );
    }
    Ok(())
}

/// Top-level window of this process with exactly this title, without sending it any message.
///
/// `window_util::find_own_window` asks every window of the process for its text with
/// `WM_GETTEXT` (100 ms timeout each), and windows whose thread is busy or blocked (a worker
/// that owns a hidden helper window while it waits on a channel) cost the full timeout on
/// every call while a new surface is being looked up. `FindWindowExW` compares the caption
/// the window manager stores, so it never blocks.
pub fn find_own_window(title: &str) -> Option<stinkshot_platform::Hwnd> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: trivial query.
    let me = unsafe { GetCurrentProcessId() };
    let mut after: Option<HWND> = None;
    // Bounded: another process can own windows with the same title.
    for _ in 0..64 {
        // SAFETY: `t` is NUL-terminated and outlives the call; `after` is a window handle
        // returned by the previous call (or none).
        let found =
            unsafe { FindWindowExW(None, after, PCWSTR::null(), PCWSTR(t.as_ptr())) }.ok()?;
        let mut pid = 0u32;
        // SAFETY: the out pointer is a live local.
        unsafe { GetWindowThreadProcessId(found, Some(&mut pid)) };
        if pid == me {
            return Some(found.0 as isize);
        }
        after = Some(found);
    }
    None
}

/// Set a window's caption (what Alt+Tab, Task View and the taskbar show). Best effort.
pub fn set_window_text(hwnd: stinkshot_platform::Hwnd, text: &str) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `t` is NUL-terminated and outlives the call; the handle is one of our windows.
    if let Err(e) = unsafe { SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(t.as_ptr())) } {
        log::debug!("SetWindowTextW: {e}");
    }
}

/// A process handle that can only be waited on. Closed on drop.
pub struct ProcessWaiter(windows::Win32::Foundation::HANDLE);

impl ProcessWaiter {
    /// True once the process has exited (or the wait failed); false on timeout.
    pub fn wait(&self, timeout: std::time::Duration) -> bool {
        use windows::Win32::Foundation::WAIT_TIMEOUT;
        use windows::Win32::System::Threading::WaitForSingleObject;
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: the handle is open for SYNCHRONIZE until drop.
        unsafe { WaitForSingleObject(self.0, ms) != WAIT_TIMEOUT }
    }
}

impl Drop for ProcessWaiter {
    fn drop(&mut self) {
        // SAFETY: opened by OpenProcess in `running_instance` and closed exactly once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// The process behind the running instance's IPC window (`StinkShot.IPC<profile>`, a
/// message-only window), so `stinkshot quit` can wait for the process itself to end: it lets go
/// of the single-instance mutex before it has unloaded, and an installer needs the exe free.
/// Only a process running this same exe counts (`running_instance_pid`).
pub fn running_instance() -> Option<ProcessWaiter> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
    let pid = stinkshot_platform::system::running_instance_pid()?;
    // SAFETY: plain open for waiting; the handle is owned by the returned guard.
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok()?;
    Some(ProcessWaiter(h))
}

/// Opt this exe out of Windows Error Reporting for the current user (no admin needed), so
/// Windows does not collect crash or hang dumps of it and offer them to Microsoft: a dump of
/// Stinkshot's memory can hold screen pixels. One registry value under HKCU (`ExcludedApplications`,
/// keyed by the exe's file name); setting it again is harmless. Crashes still reach
/// Stinkshot's own log.
pub fn exclude_from_error_reporting() {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::ErrorReporting::WerAddExcludedApplication;
    let Some(name) = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_owned()))
    else {
        return;
    };
    let w: Vec<u16> = name.encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `w` is NUL-terminated and outlives the call.
    if let Err(e) = unsafe { WerAddExcludedApplication(PCWSTR(w.as_ptr()), false) } {
        log::debug!("WerAddExcludedApplication: {e}");
    }
}

/// Show a window that was created hidden (and activate it).
pub fn show_window(hwnd: stinkshot_platform::Hwnd) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOW, ShowWindow};
    // SAFETY: plain window-management call on a window of this process.
    let _ = unsafe { ShowWindow(HWND(hwnd as *mut core::ffi::c_void), SW_SHOW) };
}

/// Show a window that was created hidden, without activating it.
pub fn show_window_no_activate(hwnd: stinkshot_platform::Hwnd) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNA, ShowWindow};
    // SAFETY: plain window-management call on a window of this process.
    let _ = unsafe { ShowWindow(HWND(hwnd as *mut core::ffi::c_void), SW_SHOWNA) };
}

/// Whether DWM would composite the window now: visible and not cloaked.
pub fn on_screen(hwnd: stinkshot_platform::Hwnd) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    let w = HWND(hwnd as *mut core::ffi::c_void);
    let mut cloaked = 0u32;
    // SAFETY: the pointer and size describe a live u32, which DWMWA_CLOAKED fills.
    let r = unsafe {
        DwmGetWindowAttribute(
            w,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    // SAFETY: plain query.
    let visible = unsafe { IsWindowVisible(w) }.as_bool();
    visible && (r.is_err() || cloaked == 0)
}

/// Frames the desktop compositor (DWM) has composed so far, or None if it will not say.
/// Used to uncloak a window only after a composition has picked up its presented frames.
pub fn dwm_composed_frames() -> Option<u64> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    let mut t = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `t` is a live local with cbSize set; a null HWND asks about the whole
    // desktop composition, the only form supported since Windows 8.1.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut t) }
        .ok()
        .map(|()| t.cFrame)
}

/// DWM cloak: a cloaked window is shown (it gets frames and can take focus) but is not
/// composited on screen.
pub fn set_cloaked(hwnd: stinkshot_platform::Hwnd, cloaked: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows::core::BOOL;
    let v = BOOL::from(cloaked);
    // SAFETY: the pointer and size describe a live BOOL, which DWMWA_CLOAK expects.
    let r = unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut core::ffi::c_void),
            DWMWA_CLOAK,
            &v as *const BOOL as *const core::ffi::c_void,
            std::mem::size_of::<BOOL>() as u32,
        )
    };
    if let Err(e) = r {
        log::debug!("DWMWA_CLOAK({cloaked}): {e}");
    }
}
