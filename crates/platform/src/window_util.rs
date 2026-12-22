//! Helpers the app uses on its own egui/winit windows (found by unique title, since egui
//! viewports don't expose HWNDs).

use stinkshot_core::PxRect;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GWL_EXSTYLE,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_NOTOPMOST, HWND_TOPMOST, IsHungAppWindow, IsIconic, IsWindowVisible, LWA_ALPHA,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_HIDE, SW_RESTORE, SW_SHOWNA, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_GETTEXT, WS_EX_APPWINDOW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

use crate::Hwnd;
pub use crate::portable::window_util::*;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

fn h(hwnd: Hwnd) -> HWND {
    HWND(hwnd as *mut _)
}

struct FindCtx {
    title: Vec<u16>,
    pid: u32,
    found: Option<isize>,
}

unsafe extern "system" fn find_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the FindCtx owned by `find_own_window` for the duration of the call.
    let ctx = unsafe { &mut *(lparam.0 as *mut FindCtx) };
    let mut pid = 0u32;
    // SAFETY: out pointer is a live local.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != ctx.pid {
        return BOOL(1);
    }
    let mut buf = vec![0u16; ctx.title.len() + 2];
    // SAFETY: buffer is a live Vec of the stated length.
    // GetWindowTextW on a window of this process sends WM_GETTEXT synchronously, which blocks
    // forever on helper windows whose thread never pumps messages (GPU driver and wgpu
    // windows). Ask with a timeout instead and skip windows that do not answer.
    let mut got = 0usize;
    // SAFETY: buf is a live Vec; WM_GETTEXT writes at most buf.len() UTF-16 units including NUL.
    let r = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            100,
            Some(&mut got),
        )
    };
    if r.0 == 0 {
        return BOOL(1);
    }
    let n = got;
    if n == ctx.title.len() && buf[..n] == ctx.title[..] {
        ctx.found = Some(hwnd.0 as isize);
        return BOOL(0);
    }
    BOOL(1)
}

/// Window of THIS process with exactly this title.
pub fn find_own_window(title: &str) -> Option<Hwnd> {
    let mut ctx = FindCtx {
        title: title.encode_utf16().collect(),
        // SAFETY: trivial query.
        pid: unsafe { GetCurrentProcessId() },
        found: None,
    };
    // EnumWindows returns an error when the callback stops enumeration early; that is expected.
    // SAFETY: ctx outlives the call and is only accessed by the callback.
    let _ = unsafe { EnumWindows(Some(find_proc), LPARAM(&mut ctx as *mut FindCtx as isize)) };
    ctx.found
}

/// SetWindowPos in physical px (bypasses winit's logical sizing across mixed-DPI monitors).
pub fn set_rect(hwnd: Hwnd, rect: PxRect) {
    let w = h(hwnd);
    // Moving first puts the window on the destination monitor, so the DPI change (and winit's
    // WM_DPICHANGED resize) happens before the final size is applied.
    // SAFETY: plain window-management calls on a caller-provided handle; failures are logged.
    unsafe {
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if let Err(e) = SetWindowPos(w, None, rect.x, rect.y, 0, 0, flags | SWP_NOSIZE) {
            log::debug!("set_rect move: {e}");
        }
        if let Err(e) = SetWindowPos(w, None, rect.x, rect.y, rect.w, rect.h, flags) {
            log::debug!("set_rect size: {e}");
        }
    }
    // A DPI change during the move can rescale the window after the size above was applied
    // (winit keeps its size in points): apply the exact rect once more if it did not hold.
    if get_rect(hwnd).is_some_and(|r| r != rect) {
        // SAFETY: as above.
        if let Err(e) = unsafe {
            SetWindowPos(
                w,
                None,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        } {
            log::debug!("set_rect again: {e}");
        }
    }
}

/// Move the window's top-left to (`x`, `y`) in physical px, keeping its size.
pub fn move_to(hwnd: Hwnd, x: i32, y: i32) {
    // SAFETY: plain window-management call on a caller-provided handle; failures are logged.
    let r = unsafe {
        SetWindowPos(
            h(hwnd),
            None,
            x,
            y,
            0,
            0,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
        )
    };
    if let Err(e) = r {
        log::debug!("move_to: {e}");
    }
}

/// The window's current outer rect in physical px (GetWindowRect).
pub fn get_rect(hwnd: Hwnd) -> Option<PxRect> {
    let mut r = RECT::default();
    // SAFETY: out pointer is a live local.
    unsafe { GetWindowRect(h(hwnd), &mut r) }.ok()?;
    Some(crate::monitors::rect_from_win(&r))
}

pub fn set_topmost(hwnd: Hwnd, topmost: bool) {
    let after = if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    // SAFETY: plain window-management call.
    if let Err(e) = unsafe {
        SetWindowPos(
            h(hwnd),
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    } {
        log::debug!("set_topmost: {e}");
    }
}

/// Hide from screen capture (WDA_EXCLUDEFROMCAPTURE): recording HUD, toasts, overlays,
/// unless `capture_exclusion_on` says otherwise.
pub fn exclude_from_capture(hwnd: Hwnd, exclude: bool) {
    let exclude = exclude && capture_exclusion_on();
    let aff = if exclude {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    // SAFETY: plain call on a window of this process.
    if let Err(e) = unsafe { SetWindowDisplayAffinity(h(hwnd), aff) } {
        log::warn!("SetWindowDisplayAffinity: {e}");
    }
}

/// Hide from screen capture whatever the setting says: windows that would spoil Stinkshot's
/// own captures (the recording frame at the region's edge, the scrolling capture's bar).
/// Debug builds still honor `STINKSHOT_SHOW_IN_CAPTURE=1` so UI reviews can see them.
pub fn exclude_from_capture_always(hwnd: Hwnd) {
    if cfg!(debug_assertions) && std::env::var("STINKSHOT_SHOW_IN_CAPTURE").is_ok_and(|v| v == "1")
    {
        return;
    }
    // SAFETY: plain call on a window of this process.
    if let Err(e) = unsafe { SetWindowDisplayAffinity(h(hwnd), WDA_EXCLUDEFROMCAPTURE) } {
        log::warn!("SetWindowDisplayAffinity: {e}");
    }
}

/// Cut the middle out of a window, leaving a `border` px ring (SetWindowRgn). The window then
/// does not exist over its interior: nothing is drawn or composited there, whatever the GPU
/// does with transparency. Used by the recording frame, which surrounds the recorded area.
pub fn set_hollow_region(hwnd: Hwnd, border: i32) {
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, RGN_ERROR, SetWindowRgn,
    };
    let Some(r) = get_rect(hwnd) else {
        return;
    };
    let b = border.max(1);
    if r.w <= 2 * b || r.h <= 2 * b {
        return;
    }
    // SAFETY: the regions are created here; SetWindowRgn takes ownership of `outer` when it
    // succeeds, and every other handle is deleted below.
    unsafe {
        let outer = CreateRectRgn(0, 0, r.w, r.h);
        let inner = CreateRectRgn(b, b, r.w - b, r.h - b);
        let ok = CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF) != RGN_ERROR
            && SetWindowRgn(h(hwnd), Some(outer), true) != 0;
        let _ = DeleteObject(inner.into());
        if !ok {
            let _ = DeleteObject(outer.into());
            log::warn!("set_hollow_region failed");
        }
    }
}

/// Limit a window to an ellipse inside `ellipse` plus a rounded rectangle (window px,
/// SetWindowRgn). Outside them the window does not exist, whatever the GPU does with
/// transparency. Used by the countdown where transparent windows come out opaque.
pub fn set_shape_region(hwnd: Hwnd, ellipse: PxRect, round: PxRect, radius: i32) {
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateEllipticRgn, CreateRoundRectRgn, DeleteObject, RGN_ERROR, RGN_OR,
        SetWindowRgn,
    };
    // SAFETY: the regions are created here; SetWindowRgn takes ownership of `shape` when it
    // succeeds, and every other handle is deleted below.
    unsafe {
        let shape = CreateEllipticRgn(ellipse.x, ellipse.y, ellipse.right(), ellipse.bottom());
        let pill = CreateRoundRectRgn(
            round.x,
            round.y,
            round.right(),
            round.bottom(),
            2 * radius,
            2 * radius,
        );
        let ok = CombineRgn(Some(shape), Some(shape), Some(pill), RGN_OR) != RGN_ERROR
            && SetWindowRgn(h(hwnd), Some(shape), true) != 0;
        let _ = DeleteObject(pill.into());
        if !ok {
            let _ = DeleteObject(shape.into());
            log::warn!("set_shape_region failed");
        }
    }
}

fn set_dwm_u32(hwnd: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, v: u32) {
    // SAFETY: pointer/size describe a live u32.
    let r = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attr,
            &v as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        )
    };
    if let Err(e) = r {
        log::debug!("DwmSetWindowAttribute({attr:?}): {e}");
    }
}

/// No Windows 11 frame on a borderless transparent window: no 1 px border and no rounded
/// corners (which outline the window's whole rectangle around content drawn inside it).
pub fn set_no_frame(hwnd: Hwnd) {
    use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWCP_DONOTROUND};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
        SWP_NOZORDER, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
        WS_THICKFRAME,
    };
    let w = h(hwnd);
    // winit keeps WS_CAPTION on undecorated windows (it hides the caption in
    // WM_NCCALCSIZE), and DWM gives any captioned window a frame shadow. A plain popup
    // gets none.
    // SAFETY: plain window-style calls on a live window.
    unsafe {
        let style = GetWindowLongPtrW(w, GWL_STYLE) as u32;
        let frame = (WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME).0;
        let new = (style & !frame) | WS_POPUP.0;
        if new != style {
            SetWindowLongPtrW(w, GWL_STYLE, new as isize);
            let _ = SetWindowPos(
                w,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED
                    | SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_NOACTIVATE,
            );
        }
    }
    set_dwm_u32(w, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE);
    set_dwm_u32(
        w,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_DONOTROUND.0 as u32,
    );
}

/// Dark or light title bar and Mica tint, for a theme change after `apply_mica`.
pub fn set_dark_mode(hwnd: Hwnd, dark: bool) {
    let w = h(hwnd);
    set_dwm_u32(w, DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32);
    // A visible window's caption is not always repainted for the new attribute until the
    // frame changes.
    let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: plain window-management call on a caller-provided handle; failures are logged.
    if let Err(e) = unsafe { SetWindowPos(w, None, 0, 0, 0, 0, flags) } {
        log::debug!("set_dark_mode: {e}");
    }
}

/// Mica backdrop + immersive dark title bar + rounded corners (DWM attributes).
pub fn apply_mica(hwnd: Hwnd, dark: bool) {
    let w = h(hwnd);
    set_dwm_u32(w, DWMWA_USE_IMMERSIVE_DARK_MODE, dark as u32);
    set_dwm_u32(w, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
    let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW;
    set_dwm_u32(w, DWMWA_SYSTEMBACKDROP_TYPE, backdrop.0 as u32);
    // Sheet of glass: lets the backdrop show through wherever the client area is transparent.
    let m = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: m is a live MARGINS.
    if let Err(e) = unsafe { DwmExtendFrameIntoClientArea(w, &m) } {
        log::debug!("DwmExtendFrameIntoClientArea: {e}");
    }
}

/// Bring to foreground reliably (AllowSetForegroundWindow, then the AttachThreadInput dance
/// only when the plain request was refused).
///
/// Attaching to the foreground thread's input queue makes this thread wait on that thread,
/// so it is the fallback, and never used on a foreground app that is not responding (it
/// would block the caller, usually the UI thread, for as long as that app hangs).
pub fn force_foreground(hwnd: Hwnd) {
    let w = h(hwnd);
    // SAFETY: window-management calls; thread attachment is always detached before returning.
    unsafe {
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = BringWindowToTop(w);
        let mut ok = SetForegroundWindow(w).as_bool() && GetForegroundWindow() == w;
        let cur_thread = GetCurrentThreadId();
        let mut attached_to = None;
        if !ok {
            let fg = GetForegroundWindow();
            let fg_thread = if fg.0.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, None)
            };
            if fg_thread != 0
                && fg_thread != cur_thread
                && !IsHungAppWindow(fg).as_bool()
                && AttachThreadInput(cur_thread, fg_thread, true).as_bool()
            {
                attached_to = Some(fg_thread);
                let _ = BringWindowToTop(w);
                ok = SetForegroundWindow(w).as_bool();
            }
        }
        if !ok {
            log::debug!("SetForegroundWindow refused");
        }
        let _ = SetFocus(Some(w));
        if let Some(fg_thread) = attached_to {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
    }
}

/// Let the mouse reach whatever is under the window, or take it again.
pub fn set_click_through(hwnd: Hwnd, on: bool) {
    let w = h(hwnd);
    let bits = WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
    // SAFETY: style read-modify-write on a window handle.
    unsafe {
        let ex = GetWindowLongPtrW(w, GWL_EXSTYLE) as u32;
        let new = if on { ex | bits } else { ex & !bits };
        if new == ex {
            return;
        }
        SetWindowLongPtrW(w, GWL_EXSTYLE, new as isize);
        if on && let Err(e) = SetLayeredWindowAttributes(w, COLORREF(0), 255, LWA_ALPHA) {
            log::warn!("click-through window: {e}");
        }
        let _ = SetWindowPos(
            w,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Remove from taskbar / Alt+Tab (WS_EX_TOOLWINDOW).
pub fn set_tool_window(hwnd: Hwnd, tool: bool) {
    let w = h(hwnd);
    // SAFETY: style read-modify-write on a window handle.
    unsafe {
        let ex = GetWindowLongPtrW(w, GWL_EXSTYLE) as u32;
        let new = if tool {
            (ex | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0
        } else {
            (ex & !WS_EX_TOOLWINDOW.0) | WS_EX_APPWINDOW.0
        };
        if new == ex {
            return;
        }
        let visible = IsWindowVisible(w).as_bool();
        // The shell only re-reads the style when the window is re-shown.
        if visible {
            let _ = ShowWindow(w, SW_HIDE);
        }
        SetWindowLongPtrW(w, GWL_EXSTYLE, new as isize);
        let _ = SetWindowPos(
            w,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if visible {
            let _ = ShowWindow(w, SW_SHOWNA);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two windows on top of each other: a click lands on the upper one unless it lets clicks
    /// through. On a desktop of its own (stinkshot-bench `events/hidden.ps1`).
    #[test]
    #[ignore = "shows windows: needs a desktop of its own"]
    fn clicks_go_through_and_come_back() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, WindowFromPoint,
        };
        use windows::core::{PCWSTR, w};
        assert!(
            crate::util::on_test_desktop(),
            "not on the desktop people use"
        );
        // SAFETY: two plain windows of this thread, destroyed at the end.
        unsafe {
            let make = || {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    w!("Button"),
                    PCWSTR::null(),
                    WS_POPUP | WS_VISIBLE,
                    50,
                    50,
                    100,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let (under, over) = (make(), make());
            let hit = || WindowFromPoint(POINT { x: 90, y: 90 });
            let ex = || GetWindowLongPtrW(over, GWL_EXSTYLE);
            let before = ex();
            assert_eq!(hit(), over);
            set_click_through(over.0 as Hwnd, true);
            assert_eq!(hit(), under);
            assert_ne!(ex() as u32 & WS_EX_TOOLWINDOW.0, 0, "stays a tool window");
            set_click_through(over.0 as Hwnd, false);
            assert_eq!(hit(), over);
            assert_eq!(ex(), before);
            let _ = DestroyWindow(over);
            let _ = DestroyWindow(under);
        }
    }
}
