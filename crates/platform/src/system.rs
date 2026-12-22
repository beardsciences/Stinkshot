use std::cell::RefCell;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW,
    GetMessageW, HWND_MESSAGE, MSG, PBT_APMRESUMEAUTOMATIC, PostMessageW, RegisterClassW,
    SMTO_ABORTIFHUNG, SW_SHOWNORMAL, SendMessageTimeoutW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_COPYDATA, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP, WTS_CONSOLE_CONNECT, WTS_SESSION_UNLOCK,
};
use windows::core::{PCWSTR, w};

use crate::util::{
    reg_delete_tree, reg_delete_value, reg_get_dword, reg_get_first_byte, reg_set_dword,
    reg_set_string, reg_value_exists, wide, wide_os,
};

pub use crate::portable::system::{EndSessionPhase, Forwarded, SessionEvent};
use crate::portable::system::{decode_args, encode_args};

// What works on this OS (the stand-ins say false).
/// `set_autostart` and `autostart_enabled` (Start with Windows).
pub const AUTOSTART_SUPPORTED: bool = true;
/// `take_over_printscreen`.
pub const PRINTSCREEN_SUPPORTED: bool = true;
/// `acquire_single_instance`, `send_to_running_instance` and `start_ipc_listener`.
pub const SINGLE_INSTANCE_SUPPORTED: bool = true;
/// `start_session_watcher` and `set_end_session_handler`.
pub const SESSION_EVENTS_SUPPORTED: bool = true;
/// `reveal_in_explorer` and `open_path`.
pub const OPEN_SUPPORTED: bool = true;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
fn run_value() -> String {
    format!("StinkShot{}", stinkshot_core::config::profile_suffix())
}
const KEYBOARD_KEY: &str = r"Control Panel\Keyboard";
const PRTSC_VALUE: &str = "PrintScreenKeyForSnippingEnabled";
const APP_KEY: &str = r"Software\StinkShot";
/// Where `take_over_printscreen` keeps the Windows value it replaced, suffixed with the dev
/// profile so a dev instance never restores (or keeps) the release instance's saved value.
fn prtsc_prev_value() -> String {
    format!(
        "PrevPrintScreenSnipping{}",
        stinkshot_core::config::profile_suffix()
    )
}
/// The release (no profile) instance's saved value.
const PRTSC_PREV_RELEASE: &str = "PrevPrintScreenSnipping";

/// Whether a takeover restore may write the one global Windows value. Only while it is still
/// the 0 a takeover set: anything else was chosen in Windows since. A dev profile also leaves
/// it alone while the release instance holds a takeover, so a test profile never hands the
/// real instance's PrintScreen back to Snipping Tool.
fn may_restore_global(dev_profile: bool, release_saved: bool, current: Option<u32>) -> bool {
    current == Some(0) && !(dev_profile && release_saved)
}

/// Stored in `PrevPrintScreenSnipping` when the Windows value did not exist.
const PREV_ABSENT: u32 = u32::MAX;
const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// IPC window names, suffixed with the dev profile so profiles never talk to each other.
fn ipc_class() -> String {
    format!(
        "StinkShot.IPC.Window{}",
        stinkshot_core::config::profile_suffix()
    )
}
fn ipc_title() -> String {
    format!("StinkShot.IPC{}", stinkshot_core::config::profile_suffix())
}
/// Tag in `COPYDATASTRUCT::dwData` so stray WM_COPYDATA is ignored.
const IPC_MAGIC: usize = 0x5354_4B53;

/// The package family name when running from an MSIX package (the Microsoft Store build),
/// None for the installer and portable builds. Checked once.
pub fn package_family() -> Option<&'static str> {
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
    static FAMILY: OnceLock<Option<String>> = OnceLock::new();
    FAMILY
        .get_or_init(|| {
            let mut len = 0u32;
            // SAFETY: a size query first (null buffer), then a buffer of that many wide chars.
            unsafe {
                let _ = GetCurrentPackageFamilyName(&mut len, None);
                if len == 0 {
                    return None;
                }
                let mut buf = vec![0u16; len as usize];
                GetCurrentPackageFamilyName(&mut len, Some(windows::core::PWSTR(buf.as_mut_ptr())))
                    .ok()
                    .ok()?;
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                Some(String::from_utf16_lossy(&buf[..end]))
            }
        })
        .as_deref()
}

/// True in the Microsoft Store build: Windows installs, updates and starts it as a package.
pub fn is_packaged() -> bool {
    package_family().is_some()
}

/// Store build: point `APPDATA` and `LOCALAPPDATA` (for this process and its children) at
/// the package's own folders, `%LOCALAPPDATA%\Packages\<family>\LocalCache\Roaming` and
/// `...\Local`. Those are the folders Windows redirects the package's AppData writes to
/// anyway, so nothing moves; but paths handed to Explorer or shown in Settings are then the
/// real ones (Explorer runs outside the package and would not find the virtual
/// `%APPDATA%\Stinkshot`). Does nothing outside a package. Call before any other thread
/// starts.
pub fn use_package_data_folders() {
    let Some(family) = package_family() else {
        return;
    };
    let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) else {
        return;
    };
    let cache = Path::new(&local)
        .join("Packages")
        .join(family)
        .join("LocalCache");
    if !cache.is_dir() {
        return;
    }
    // SAFETY: called at the top of main, before any other thread exists.
    unsafe {
        std::env::set_var("APPDATA", cache.join("Roaming"));
        std::env::set_var("LOCALAPPDATA", cache.join("Local"));
    }
}

/// Whether Windows sends PrintScreen to the Snipping Tool (Settings > Accessibility >
/// Keyboard). The Store build cannot change that setting (its registry writes are
/// virtualized) and takes PrtSc with `snip::PrtScHook` instead; this tells whether a failed
/// hook matters. Missing value: on, the Windows 11 default since 22H2.
pub fn printscreen_opens_snipping() -> bool {
    reg_get_dword(KEYBOARD_KEY, PRTSC_VALUE) != Some(0)
}

/// Store build only: true when Windows started this process through the startup task
/// (start with Windows). A startup task cannot pass `--tray`, so the caller treats this the
/// same way. Always false outside a package.
pub fn launched_at_startup() -> bool {
    if !is_packaged() {
        return false;
    }
    use windows::ApplicationModel::Activation::ActivationKind;
    windows::ApplicationModel::AppInstance::GetActivatedEventArgs()
        .and_then(|a| a.Kind())
        .is_ok_and(|k| k == ActivationKind::StartupTask)
}

/// The startup task declared in the package manifest (packaging/msix/AppxManifest.xml).
const STARTUP_TASK_ID: &str = "StinkshotStartup";

fn startup_task() -> anyhow::Result<windows::ApplicationModel::StartupTask> {
    Ok(
        windows::ApplicationModel::StartupTask::GetAsync(&windows::core::HSTRING::from(
            STARTUP_TASK_ID,
        ))?
        .join()?,
    )
}

/// Start with Windows. Installer and portable builds: HKCU Run value
/// `StinkShot = "<exe>" --tray`. Store build: the package's startup task (a Run value from a
/// package would outlive an uninstall and point at a folder users cannot run from).
pub fn set_autostart(enabled: bool, exe: &Path) -> anyhow::Result<()> {
    if is_packaged() {
        let task = startup_task()?;
        if enabled {
            let state = task.RequestEnableAsync()?.join()?;
            use windows::ApplicationModel::StartupTaskState as S;
            anyhow::ensure!(
                matches!(state, S::Enabled | S::EnabledByPolicy),
                "Windows did not allow starting with Windows (turned off in Task Manager or by policy)"
            );
        } else {
            task.Disable()?;
        }
        return Ok(());
    }
    if enabled {
        let value = format!("\"{}\" --tray", exe.display());
        reg_set_string(RUN_KEY, &run_value(), &value)
    } else {
        reg_delete_value(RUN_KEY, &run_value())
    }
}

pub fn autostart_enabled() -> bool {
    if is_packaged() {
        use windows::ApplicationModel::StartupTaskState as S;
        return startup_task()
            .and_then(|t| Ok(t.State()?))
            .is_ok_and(|s| matches!(s, S::Enabled | S::EnabledByPolicy));
    }
    reg_value_exists(RUN_KEY, &run_value())
}

/// Explorer's right-click entry for picture files.
fn edit_verb_key() -> String {
    format!(
        r"Software\Classes\SystemFileAssociations\image\shell\Stinkshot{}",
        stinkshot_core::config::profile_suffix()
    )
}

/// Whether Explorer's right-click menu can get an entry: not from the Store build, whose
/// registry writes Explorer does not see.
pub fn edit_verb_supported() -> bool {
    !is_packaged()
}

/// Add `label` to the right-click menu of picture files (it runs `<exe> edit "<file>"`), or
/// take it out again.
pub fn set_edit_verb(label: Option<&str>, exe: &Path) -> anyhow::Result<()> {
    let key = edit_verb_key();
    let Some(label) = label else {
        return reg_delete_tree(&key);
    };
    reg_set_string(&key, "", label)?;
    reg_set_string(&key, "Icon", &format!("\"{}\"", exe.display()))?;
    let run = format!("\"{}\" edit \"%1\"", exe.display());
    reg_set_string(&format!(r"{key}\command"), "", &run)
}

/// Where Windows notes which Run values the user turned off.
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Whether Windows skips Start with Windows because it was turned off in Task Manager or in
/// Settings > Apps > Startup (`STARTUP_APPS_URI`), where only the user can turn it on again.
/// May take a moment in the Store build: not for the UI thread.
pub fn autostart_blocked() -> bool {
    if is_packaged() {
        use windows::ApplicationModel::StartupTaskState as S;
        return startup_task()
            .and_then(|t| Ok(t.State()?))
            .is_ok_and(|s| matches!(s, S::DisabledByUser | S::DisabledByPolicy));
    }
    // 2 or 6: on; 3 or 7: off (the bytes after it say since when).
    autostart_enabled()
        && reg_get_first_byte(APPROVED_KEY, &run_value()).is_some_and(|state| state & 1 == 1)
}

/// Windows 11 routes PrintScreen to Snipping Tool when
/// HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled = 1, which steals the key
/// from RegisterHotKey. `take_over(true)` sets it to 0 (remembering the previous value in
/// HKCU\Software\StinkShot\PrevPrintScreenSnipping, plus the dev profile suffix);
/// `take_over(false)` restores it, and does nothing when no value was saved, so calling it
/// at startup repairs a takeover a crashed or killed instance left behind. Takes effect
/// without sign-out on current builds; returns whether a change was made.
pub fn take_over_printscreen(take: bool) -> anyhow::Result<bool> {
    // Store build: the package's registry writes are virtualized, so the change would never
    // reach Windows. The hotkeys take PrtSc with `snip::PrtScHook` instead.
    if is_packaged() {
        return Ok(false);
    }
    let current = reg_get_dword(KEYBOARD_KEY, PRTSC_VALUE);
    let prev_value = prtsc_prev_value();
    let saved = reg_get_dword(APP_KEY, &prev_value);
    if take {
        if saved.is_none() {
            reg_set_dword(APP_KEY, &prev_value, current.unwrap_or(PREV_ABSENT))?;
        }
        if current == Some(0) {
            return Ok(false);
        }
        reg_set_dword(KEYBOARD_KEY, PRTSC_VALUE, 0)?;
        Ok(true)
    } else {
        let Some(prev) = saved else { return Ok(false) };
        let dev_profile = !stinkshot_core::config::profile_suffix().is_empty();
        let release_saved = reg_get_dword(APP_KEY, PRTSC_PREV_RELEASE).is_some();
        if !may_restore_global(dev_profile, release_saved, current) {
            // Leave it to the user, or to the instance that still holds the takeover, and
            // only forget this profile's saved value.
            log::info!("PrintScreen left as is: changed since, or held by another profile");
            reg_delete_value(APP_KEY, &prev_value)?;
            return Ok(false);
        }
        let changed = if prev == PREV_ABSENT {
            let had = current.is_some();
            reg_delete_value(KEYBOARD_KEY, PRTSC_VALUE)?;
            had
        } else {
            reg_set_dword(KEYBOARD_KEY, PRTSC_VALUE, prev)?;
            current != Some(prev)
        };
        reg_delete_value(APP_KEY, &prev_value)?;
        Ok(changed)
    }
}

/// Explorer window with the file selected.
pub fn reveal_in_explorer(path: &Path) -> anyhow::Result<()> {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !abs.exists() {
        anyhow::bail!("path does not exist: {}", abs.display());
    }
    let (tx, rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();
    let p = abs.clone();
    // COM work happens on a private thread so a caller on the UI (STA) thread is never blocked
    // by the shell or has its apartment altered.
    std::thread::Builder::new()
        .name("stinkshot-reveal".into())
        .spawn(move || {
            crate::util::ensure_com();
            let _ = tx.send(reveal_blocking(&p));
        })
        .map_err(|e| anyhow::anyhow!("spawn reveal thread: {e}"))?;
    match rx.recv_timeout(std::time::Duration::from_secs(4)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            log::warn!(
                "SHOpenFolderAndSelectItems failed ({e}); falling back to explorer.exe /select"
            );
            std::process::Command::new(explorer_exe())
                .arg(format!("/select,{}", abs.display()))
                .spawn()
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!("explorer.exe: {e}"))
        }
        // Explorer is slow to answer; the window will still appear.
        Err(_) => Ok(()),
    }
}

/// `%SystemRoot%\explorer.exe` by full path, so an `explorer.exe` in the working directory
/// or on PATH is never the one started.
fn explorer_exe() -> std::path::PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer is a live local; the call writes at most its length.
    let n =
        unsafe { windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut buf)) }
            as usize;
    let root = if n > 0 && n < buf.len() {
        std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    } else {
        std::path::PathBuf::from(r"C:\Windows")
    };
    root.join("explorer.exe")
}

fn reveal_blocking(path: &Path) -> anyhow::Result<()> {
    let w = wide_os(path.as_os_str());
    // SAFETY: `w` is NUL-terminated and outlives the calls; the PIDL is freed below.
    unsafe {
        let mut pidl = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None)?;
        let r = SHOpenFolderAndSelectItems(pidl, None, 0);
        windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const _));
        r?;
    }
    Ok(())
}

/// ShellExecute "open".
pub fn open_path(path: &Path) -> anyhow::Result<()> {
    // Callers may be fresh worker threads; ShellExecute wants a COM apartment.
    crate::util::ensure_com();
    let w = wide_os(path.as_os_str());
    // SAFETY: `w` is NUL-terminated and outlives the call.
    let r: HINSTANCE = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(w.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success with a value greater than 32.
    if (r.0 as isize) > 32 {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "ShellExecute failed for {} (code {})",
            path.display(),
            r.0 as isize
        ))
    }
}

/// True if Windows apps use dark mode (AppsUseLightTheme == 0).
pub fn system_dark_mode() -> bool {
    reg_get_dword(PERSONALIZE_KEY, "AppsUseLightTheme") == Some(0)
}

/// Windows accent color, if available.
pub fn system_accent() -> Option<[u8; 4]> {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    if let Ok(ui) = UISettings::new()
        && let Ok(c) = ui.GetColorValue(UIColorType::Accent)
    {
        return Some([c.R, c.G, c.B, c.A]);
    }
    // DWM stores ABGR in a DWORD.
    reg_get_dword(r"Software\Microsoft\Windows\DWM", "AccentColor").map(|v| {
        [
            (v & 0xff) as u8,
            ((v >> 8) & 0xff) as u8,
            ((v >> 16) & 0xff) as u8,
            0xff,
        ]
    })
}

/// Single-instance guard: named mutex "Local\StinkShot.Instance". Returns None if another
/// instance owns it. Keep the guard alive for the process lifetime.
pub struct InstanceGuard {
    #[allow(dead_code)]
    handle: isize,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: handle came from CreateMutexW and is closed exactly once.
        unsafe {
            let _ = CloseHandle(HANDLE(self.handle as *mut _));
        }
    }
}

pub fn acquire_single_instance() -> Option<InstanceGuard> {
    let mutex_name = wide(&format!(
        "Local\\StinkShot.Instance{}",
        stinkshot_core::config::profile_suffix()
    ));
    // SAFETY: valid NUL-terminated name; GetLastError is read immediately after the call.
    unsafe {
        let h = match CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("CreateMutexW failed: {e}");
                return None;
            }
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return None;
        }
        Some(InstanceGuard {
            handle: h.0 as isize,
        })
    }
}

/// The full image path of process `pid`, if it can be queried.
fn process_image(pid: u32) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    // SAFETY: the handle is closed below; the buffer and length are live locals.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 32 * 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(h);
        r.ok()?;
        Some(std::path::PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }
}

/// The IPC window of this profile's running instance and its process id, only when that
/// process runs this same exe. Another program can create a mutex and window with these
/// names; it must not receive forwarded command lines or be waited on as Stinkshot.
fn find_ipc_window() -> Option<(HWND, u32)> {
    let title = wide(&ipc_title());
    // SAFETY: the title is NUL-terminated and outlives the call; the pid out pointer is a
    // live local.
    let (hwnd, pid) = unsafe {
        let hwnd = FindWindowExW(Some(HWND_MESSAGE), None, None, PCWSTR(title.as_ptr())).ok()?;
        let mut pid = 0u32;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (hwnd, pid)
    };
    if pid == 0 {
        return None;
    }
    if pid == std::process::id() {
        return Some((hwnd, pid));
    }
    let ours = std::env::current_exe().ok();
    let theirs = process_image(pid);
    match (&ours, &theirs) {
        (Some(a), Some(b)) if crate::portable::system::same_exe_path(a, b) => Some((hwnd, pid)),
        _ => {
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                log::error!(
                    "the IPC window belongs to process {pid} ({}), not this exe ({}); not forwarding",
                    theirs
                        .as_deref()
                        .map_or("unknown".into(), |p| p.display().to_string()),
                    ours.as_deref()
                        .map_or("unknown".into(), |p| p.display().to_string()),
                );
            }
            None
        }
    }
}

/// Process id of this profile's running instance (its IPC window's owner), only when it
/// runs this same exe.
pub fn running_instance_pid() -> Option<u32> {
    find_ipc_window().map(|(_, pid)| pid)
}

/// Forward CLI args to the running instance via WM_COPYDATA to the hidden window titled
/// "StinkShot.IPC". No answer when no instance window was found, or the window belongs to a
/// process that does not run this exe.
pub fn send_to_running_instance(args: &[String]) -> Forwarded {
    let Some((target, pid)) = find_ipc_window() else {
        return Forwarded::NoAnswer;
    };
    // SAFETY: the payload buffer outlives the synchronous send.
    unsafe {
        // This process was just started by the user, so Windows lets it come to the front;
        // the running one may only do so (show History, say) when that is passed on.
        let _ = AllowSetForegroundWindow(pid);
        let payload = encode_args(args);
        let cds = COPYDATASTRUCT {
            dwData: IPC_MAGIC,
            cbData: payload.len() as u32,
            lpData: if payload.is_empty() {
                std::ptr::null_mut()
            } else {
                payload.as_ptr() as *mut _
            },
        };
        let mut result = 0usize;
        let r = SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut result),
        );
        match (r.0, result as isize) {
            (0, _) => Forwarded::NoAnswer,
            (_, IPC_CLOSING) => Forwarded::Closing,
            _ => Forwarded::Taken,
        }
    }
}

/// `ipc_wndproc`'s answers.
const IPC_TAKEN: isize = 1;
const IPC_CLOSING: isize = 2;

static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This instance is closing: tell senders so instead of taking arguments nobody will act on.
pub fn refuse_forwarded() {
    CLOSING.store(true, Ordering::SeqCst);
}

thread_local! {
    static IPC_TX: RefCell<Option<Sender<Vec<String>>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn ipc_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA && lparam.0 != 0 {
        // SAFETY: for WM_COPYDATA, lparam points to a COPYDATASTRUCT valid during the call.
        let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
        if cds.dwData == IPC_MAGIC && CLOSING.load(Ordering::SeqCst) {
            return LRESULT(IPC_CLOSING);
        }
        if cds.dwData == IPC_MAGIC {
            let bytes: &[u8] = if cds.lpData.is_null() || cds.cbData == 0 {
                &[]
            } else {
                // SAFETY: the sender guarantees cbData readable bytes at lpData.
                unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }
            };
            let args = decode_args(bytes);
            IPC_TX.with(|t| {
                if let Some(tx) = t.borrow().as_ref() {
                    let _ = tx.send(args);
                }
            });
            return LRESULT(IPC_TAKEN);
        }
    }
    // SAFETY: default processing for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Create the hidden IPC message-only window on a dedicated thread; every WM_COPYDATA
/// payload (UTF-8 args joined by '\0') is sent to `tx`.
pub fn start_ipc_listener(tx: Sender<Vec<String>>) -> anyhow::Result<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();
    std::thread::Builder::new()
        .name("stinkshot-ipc".into())
        .spawn(move || {
            IPC_TX.with(|t| *t.borrow_mut() = Some(tx));
            let class = wide(&ipc_class());
            let title = wide(&ipc_title());
            // SAFETY: standard window class registration and message loop on this thread.
            unsafe {
                let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(ipc_wndproc),
                    hInstance: hinst,
                    lpszClassName: PCWSTR(class.as_ptr()),
                    ..Default::default()
                };
                // A zero atom may just mean the class already exists; CreateWindowExW decides.
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinst),
                    None,
                );
                match hwnd {
                    Ok(_) => {
                        // The default UIPI filter stays: the app runs asInvoker, and lifting
                        // it would let any lower-integrity process send commands.
                        let _ = ready_tx.send(Ok(()));
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(anyhow::anyhow!("create IPC window: {e}")));
                        return;
                    }
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("spawn IPC thread: {e}"))?;
    ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| anyhow::anyhow!("IPC thread did not start: {e}"))?
}

struct EndSessionHandler {
    /// NUL-terminated text Windows shows while it waits for this app.
    reason: Vec<u16>,
    run: Box<dyn Fn(EndSessionPhase) -> bool + Send + Sync>,
}

static END_SESSION: OnceLock<EndSessionHandler> = OnceLock::new();
/// The session watcher window, for `end_session_work_done`.
static SESSION_HWND: AtomicIsize = AtomicIsize::new(0);
/// Posted to the session window to drop its shutdown block reason on its own thread.
const WM_UNBLOCK_SHUTDOWN: u32 = WM_APP + 1;

/// Set what runs when Windows ends the session (`EndSessionPhase`). `run` is called on the
/// session watcher's thread (`start_session_watcher`), inside the window procedure; its
/// return value only matters for `Query`. `reason` is the short text Windows shows while it
/// waits. Only the first call takes effect.
pub fn set_end_session_handler(
    reason: &str,
    run: impl Fn(EndSessionPhase) -> bool + Send + Sync + 'static,
) {
    let _ = END_SESSION.set(EndSessionHandler {
        reason: wide(reason),
        run: Box::new(run),
    });
}

/// The work announced by returning true from `EndSessionPhase::Query` is done: stop holding
/// the shutdown up. Safe from any thread; a no-op when nothing is held.
pub fn end_session_work_done() {
    let hwnd = SESSION_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        // SAFETY: posting to a window of this process; a stale handle only fails the call.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut _)),
                WM_UNBLOCK_SHUTDOWN,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

/// Whether `WM_ENDSESSION`'s wParam says the session is really ending (pure, for tests).
fn session_ending(wparam: usize) -> bool {
    wparam != 0
}

/// Map a window message to a session event (pure, for tests).
fn session_event(msg: u32, wparam: usize) -> Option<SessionEvent> {
    match msg {
        WM_ENDSESSION if session_ending(wparam) => Some(SessionEvent::EndSession),
        WM_WTSSESSION_CHANGE
            if wparam == WTS_SESSION_UNLOCK as usize || wparam == WTS_CONSOLE_CONNECT as usize =>
        {
            Some(SessionEvent::Unlock)
        }
        WM_DISPLAYCHANGE => Some(SessionEvent::DisplayChange),
        WM_POWERBROADCAST if wparam == PBT_APMRESUMEAUTOMATIC as usize => {
            Some(SessionEvent::Resume)
        }
        _ => None,
    }
}

thread_local! {
    static SESSION_TX: RefCell<Option<Sender<SessionEvent>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn session_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => {
            if let Some(h) = END_SESSION.get()
                && (h.run)(EndSessionPhase::Query)
            {
                // SAFETY: called on the thread that owns `hwnd`; the text is NUL-terminated
                // and lives in a static.
                if let Err(e) =
                    unsafe { ShutdownBlockReasonCreate(hwnd, PCWSTR(h.reason.as_ptr())) }
                {
                    log::debug!("ShutdownBlockReasonCreate: {e}");
                }
            }
            // Never veto the shutdown: the reason above only buys time.
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            if let Some(h) = END_SESSION.get() {
                (h.run)(if session_ending(wparam.0) {
                    EndSessionPhase::End
                } else {
                    EndSessionPhase::Cancelled
                });
            }
            // SAFETY: called on the thread that owns `hwnd`; fails harmlessly with no reason.
            let _ = unsafe { ShutdownBlockReasonDestroy(hwnd) };
        }
        WM_UNBLOCK_SHUTDOWN => {
            // SAFETY: as above.
            let _ = unsafe { ShutdownBlockReasonDestroy(hwnd) };
            return LRESULT(0);
        }
        _ => {}
    }
    if let Some(ev) = session_event(msg, wparam.0) {
        SESSION_TX.with(|t| {
            if let Some(tx) = t.borrow().as_ref() {
                let _ = tx.send(ev);
            }
        });
    }
    // SAFETY: default processing (WM_POWERBROADCAST gets TRUE from it).
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Watch for unlock, display changes, resume and the end of the session on a hidden window
/// on its own thread, and send each to `tx`. The end of the session also runs the handler
/// set with `set_end_session_handler` (set it first). A message-only window would not get the
/// broadcast display, power and end-session messages, so this is a never-shown top-level
/// tool window. Failure is logged by the caller; it costs the re-warm-up and the exit work
/// at shutdown.
pub fn start_session_watcher(tx: Sender<SessionEvent>) -> anyhow::Result<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();
    std::thread::Builder::new()
        .name("stinkshot-session".into())
        .spawn(move || {
            SESSION_TX.with(|t| *t.borrow_mut() = Some(tx));
            let class = wide(&format!(
                "StinkShot.Session.Window{}",
                stinkshot_core::config::profile_suffix()
            ));
            // SAFETY: standard window class registration and message loop on this thread.
            unsafe {
                let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(session_wndproc),
                    hInstance: hinst,
                    lpszClassName: PCWSTR(class.as_ptr()),
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let hwnd = match CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    PCWSTR(class.as_ptr()),
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(hinst),
                    None,
                ) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = ready_tx.send(Err(anyhow::anyhow!("create session window: {e}")));
                        return;
                    }
                };
                if let Err(e) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
                    // Display and power events still arrive.
                    log::debug!("session watcher: no lock/unlock notifications: {e}");
                }
                SESSION_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
                let _ = ready_tx.send(Ok(()));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("spawn session watcher thread: {e}"))?;
    ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| anyhow::anyhow!("session watcher did not start: {e}"))?
}

/// Short beep-free shutter sound via PlaySound on a system sound alias, async.
pub fn play_capture_sound() {
    // SND_NODEFAULT: stay silent rather than falling back to the default beep.
    // SAFETY: static alias string; async playback of a system sound.
    let ok = unsafe {
        PlaySoundW(
            w!("Notification.Default"),
            None,
            SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if !ok.as_bool() {
        log::debug!("PlaySound failed");
    }
}

/// Hand this process's working set back to Windows (`SetProcessWorkingSetSizeEx(-1, -1)`):
/// the pages move to the standby list, other programs can use the RAM, and the next touch
/// faults them back in (from RAM while they are still on the standby list). Private bytes
/// (commit) do not change. The shell calls it once per long idle spell.
pub fn trim_working_set() {
    use windows::Win32::System::Memory::{
        SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the pseudo handle of this process; (-1, -1) means "trim".
    if let Err(e) = unsafe {
        SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        )
    } {
        log::debug!("trim working set: {e}");
    }
}

/// CPU time the calling thread has used since it started, or zero when Windows cannot say.
pub fn thread_cpu_time() -> std::time::Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let mut t = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: the pseudo handle of this thread and four live out structs.
    if unsafe { GetThreadTimes(GetCurrentThread(), created, exited, kernel, user) }.is_err() {
        return std::time::Duration::ZERO;
    }
    let hns = |f: &FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    std::time::Duration::from_nanos((hns(&t[2]) + hns(&t[3])) * 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_profiles_leave_the_release_printscreen_alone() {
        // Release instance: restores what it changed, not what the user set since.
        assert!(may_restore_global(false, true, Some(0)));
        assert!(!may_restore_global(false, true, Some(1)));
        assert!(!may_restore_global(false, true, None));
        // Dev profile while the release instance holds the takeover: never.
        assert!(!may_restore_global(true, true, Some(0)));
        // Dev profile alone: only while the value is still its own 0.
        assert!(may_restore_global(true, false, Some(0)));
        assert!(!may_restore_global(true, false, Some(1)));
        assert!(!may_restore_global(true, false, None));
    }

    #[test]
    fn session_events_from_messages() {
        let unlock = WTS_SESSION_UNLOCK as usize;
        assert_eq!(
            session_event(WM_WTSSESSION_CHANGE, unlock),
            Some(SessionEvent::Unlock)
        );
        assert_eq!(
            session_event(WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT as usize),
            Some(SessionEvent::Unlock)
        );
        // Lock (7) is not a reason to re-warm: the secure desktop is still up.
        assert_eq!(session_event(WM_WTSSESSION_CHANGE, 7), None);
        assert_eq!(
            session_event(WM_DISPLAYCHANGE, 0),
            Some(SessionEvent::DisplayChange)
        );
        assert_eq!(
            session_event(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize),
            Some(SessionEvent::Resume)
        );
        // PBT_APMSUSPEND (4).
        assert_eq!(session_event(WM_POWERBROADCAST, 4), None);
        assert_eq!(session_event(WM_COPYDATA, 0), None);
    }

    #[test]
    fn end_session_only_when_the_session_really_ends() {
        assert_eq!(
            session_event(WM_ENDSESSION, 1),
            Some(SessionEvent::EndSession)
        );
        // wParam FALSE: the shutdown was cancelled after the query.
        assert_eq!(session_event(WM_ENDSESSION, 0), None);
        // The query itself is not an event: it can still be cancelled.
        assert_eq!(session_event(WM_QUERYENDSESSION, 0), None);
        assert!(session_ending(1));
        assert!(!session_ending(0));
    }
}
