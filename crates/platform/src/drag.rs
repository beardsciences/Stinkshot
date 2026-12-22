//! Drag files out of one of our windows into another app (Explorer, a chat, a mail).
//!
//! The data object is the shell's own (the one Explorer hands out for the same files), so a
//! drop target sees every format it would see for a drag from Explorer: `CF_HDROP`, the shell
//! ID list, file descriptors. Only a copy is offered; a capture never leaves the history
//! folder by being dragged.
//!
//! `DoDragDrop` runs its own message loop until the button goes up. [`start_drag`] queues
//! the drag so that loop starts between window messages, not inside a frame, and the app's
//! windows keep drawing during the drag. OLE takes the mouse capture and the button release
//! with it, so the window never hears that the button went up: it is told afterwards
//! ([`release_button`]).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;

use anyhow::Context;
use windows::Win32::Foundation::{
    COLORREF, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HINSTANCE, HWND,
    LPARAM, LRESULT, POINT, RECT, S_OK, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HBITMAP,
    ScreenToClient,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl,
    OleInitialize, OleUninitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, IDragSourceHelper, ILFree, IShellItemArray,
    SHCreateShellItemArrayFromIDLists, SHDRAGIMAGE, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetCursorPos, HWND_MESSAGE, PostMessageW,
    RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_LBUTTONUP, WM_MOUSEMOVE, WNDCLASSW,
};
use windows::core::{BOOL, HRESULT, PCWSTR};

use crate::util::wide_os;
use crate::{Hwnd, Rgba};

/// Implemented on this OS.
pub const SUPPORTED: bool = true;

/// How a drag ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOutcome {
    /// Another app (or Explorer) took the files.
    Dropped,
    /// Esc, or let go over something that takes no files.
    Cancelled,
}

#[windows::core::implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Frees the ID lists `SHParseDisplayName` allocated.
struct IdLists(Vec<*mut ITEMIDLIST>);

impl Drop for IdLists {
    fn drop(&mut self) {
        for p in self.0.drain(..) {
            // SAFETY: each pointer came from SHParseDisplayName and is freed once.
            unsafe { ILFree(Some(p)) };
        }
    }
}

/// `OleInitialize` for the length of one drag. The UI thread is already an STA with OLE
/// started (the window toolkit does it), so this only adds and removes a reference.
struct Ole;

impl Ole {
    fn start() -> anyhow::Result<Ole> {
        // SAFETY: plain init call on the current thread, balanced by `drop`.
        unsafe { OleInitialize(None) }.context("OleInitialize (drag needs an STA thread)")?;
        Ok(Ole)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: balances the successful OleInitialize in `start` on this thread.
        unsafe { OleUninitialize() };
    }
}

/// The shell's data object for `paths` (absolute, existing files).
fn data_object(paths: &[PathBuf]) -> anyhow::Result<IDataObject> {
    let mut lists = IdLists(Vec::with_capacity(paths.len()));
    for path in paths {
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        let wide = wide_os(abs.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: `wide` is NUL terminated and outlives the call; `pidl` receives an
        // allocation that `IdLists` frees.
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }
            .with_context(|| format!("no such file to drag: {}", abs.display()))?;
        lists.0.push(pidl);
    }
    let consts: Vec<*const ITEMIDLIST> = lists.0.iter().map(|p| *p as *const _).collect();
    // SAFETY: `consts` holds valid ID lists for the length of both calls; the array copies
    // them.
    unsafe {
        let array: IShellItemArray =
            SHCreateShellItemArrayFromIDLists(&consts).context("shell item array")?;
        array
            .BindToHandler(None, &BHID_DataObject)
            .context("shell data object")
    }
}

/// Straight RGBA to the premultiplied BGRA a 32-bit DIB holds.
fn premultiplied_bgra(img: &Rgba) -> Vec<u8> {
    let mut out = Vec::with_capacity(img.data.len());
    for px in img.data.as_chunks::<4>().0 {
        let a = px[3] as u32;
        let mul = |c: u8| ((c as u32 * a + 127) / 255) as u8;
        out.extend_from_slice(&[mul(px[2]), mul(px[1]), mul(px[0]), px[3]]);
    }
    out
}

/// A top-down 32-bit bitmap of `img`. The caller owns it.
fn bitmap_of(img: &Rgba) -> Option<HBITMAP> {
    if img.width == 0 || img.height == 0 || img.data.len() != (img.width * img.height * 4) as usize
    {
        return None;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img.width as i32,
            biHeight: -(img.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `info` describes a 32-bit DIB; on success `bits` points at width*height*4
    // writable bytes owned by the bitmap, which is exactly what is copied in.
    unsafe {
        let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(bmp.into());
            return None;
        }
        let px = premultiplied_bgra(img);
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
        Some(bmp)
    }
}

/// Show `img` under the pointer while dragging. Cosmetic: a failure only loses the picture.
fn set_drag_image(data: &IDataObject, img: &Rgba) {
    let Some(bmp) = bitmap_of(img) else { return };
    let shdi = SHDRAGIMAGE {
        sizeDragImage: SIZE {
            cx: img.width as i32,
            cy: img.height as i32,
        },
        // The pointer holds the picture a little below its middle, so the drop target
        // under the pointer stays visible.
        ptOffset: POINT {
            x: img.width as i32 / 2,
            y: img.height as i32 * 3 / 4,
        },
        hbmpDragImage: bmp,
        crColorKey: COLORREF(0xFFFF_FFFF),
    };
    // SAFETY: plain COM calls; the helper owns the bitmap once InitializeFromBitmap
    // succeeds, and it is deleted here when it does not.
    unsafe {
        let helper: windows::core::Result<IDragSourceHelper> =
            CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER);
        let ok = match helper {
            Ok(h) => h.InitializeFromBitmap(&shdi, data).is_ok(),
            Err(_) => false,
        };
        if !ok {
            let _ = DeleteObject(bmp.into());
        }
    }
}

/// OLE swallowed the button release: tell the window, or it believes the button is still down
/// and nothing in it reacts to the pointer until the next click. The window heard the pointer
/// leave when OLE took the mouse, and egui ignores a release while the pointer is away, so the
/// pointer comes back first. If it ended up outside the window it leaves again.
fn release_button(hwnd: Hwnd) {
    if hwnd == 0 {
        return;
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain window calls on our own window; the messages carry no pointers.
    unsafe {
        let mut pt = POINT::default();
        let mut client = RECT::default();
        if GetCursorPos(&mut pt).is_err()
            || !ScreenToClient(h, &mut pt).as_bool()
            || GetClientRect(h, &mut client).is_err()
        {
            pt = POINT { x: -1, y: -1 };
        }
        let post = |msg: u32, x: i32| {
            let at = ((pt.y as u16 as u32) << 16) | (x as u16 as u32);
            let _ = PostMessageW(Some(h), msg, WPARAM(0), LPARAM(at as isize));
        };
        // Two moves: winit passes one on only when the position changed.
        post(WM_MOUSEMOVE, pt.x - 1);
        post(WM_MOUSEMOVE, pt.x);
        post(WM_LBUTTONUP, pt.x);
        let inside = pt.x >= client.left
            && pt.x < client.right
            && pt.y >= client.top
            && pt.y < client.bottom;
        if !inside {
            let _ = PostMessageW(Some(h), WM_MOUSELEAVE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Whether a mouse button is physically down. Both are checked, so swapped buttons need no
/// special case.
fn button_down() -> bool {
    #[cfg(test)]
    if tests::PRETEND_BUTTON.get() {
        return true;
    }
    // SAFETY: plain key-state reads.
    unsafe {
        GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0
    }
}

/// Drag `paths` out of the window `hwnd`. Blocks, running a message loop, until the button
/// goes up or Esc is pressed. `image` is shown under the pointer.
fn drag_files(hwnd: Hwnd, paths: &[PathBuf], image: Option<&Rgba>) -> anyhow::Result<DragOutcome> {
    anyhow::ensure!(!paths.is_empty(), "no files to drag");
    let run = || -> anyhow::Result<DragOutcome> {
        // A flick: the button went up before the drag could start. Starting now would
        // drop at once on whatever is under the pointer.
        if !button_down() {
            return Ok(DragOutcome::Cancelled);
        }
        let _ole = Ole::start()?;
        let data = data_object(paths)?;
        if let Some(img) = image {
            set_drag_image(&data, img);
        }
        let source: IDropSource = DropSource.into();
        let mut effect = DROPEFFECT_NONE;
        // SAFETY: both objects are alive for the call, which returns when the drag ends.
        let hr = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
        if hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE {
            Ok(DragOutcome::Dropped)
        } else if hr == DRAGDROP_S_DROP || hr == DRAGDROP_S_CANCEL {
            Ok(DragOutcome::Cancelled)
        } else {
            Err(windows::core::Error::from(hr)).context("DoDragDrop")
        }
    };
    let out = run();
    // Also after a failure: the button is up by now either way, or will be soon.
    release_button(hwnd);
    out
}

// ---------------------------------------------------------------------------------------
// Starting a drag between window messages
//
// A drag must not start from inside the window toolkit's event handler (a frame): the
// toolkit cannot run its handler again while it is busy, so for the whole drag no window
// would repaint, and its WM_PAINT handling re-requests the paint it could not deliver, which
// spins a core. So `start_drag` only queues the drag and posts a message to a message-only
// window of ours; the thread's message loop dispatches it once the handler has returned,
// and the drag's own loop then delivers events to the toolkit normally.

struct Job {
    hwnd: Hwnd,
    paths: Vec<PathBuf>,
    image: Option<Rgba>,
}

thread_local! {
    static JOBS: RefCell<VecDeque<Job>> = const { RefCell::new(VecDeque::new()) };
    /// This thread's message-only window (0: not made yet).
    static PUMP: Cell<isize> = const { Cell::new(0) };
    /// A drag is running on this thread; a second request waits for it.
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
}

const WM_RUN_DRAGS: u32 = WM_APP + 0x51;

unsafe extern "system" fn pump_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg != WM_RUN_DRAGS {
        // SAFETY: forwarding the message this procedure was called with.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // The drag's message loop can deliver this message again: the running drag picks up
    // whatever was queued when it ends.
    if DRAGGING.replace(true) {
        return LRESULT(0);
    }
    while let Some(job) = JOBS.with(|j| j.borrow_mut().pop_front()) {
        match drag_files(job.hwnd, &job.paths, job.image.as_ref()) {
            Ok(outcome) => log::debug!("drag out: {} file(s), {outcome:?}", job.paths.len()),
            Err(e) => log::warn!("drag out failed: {e:#}"),
        }
    }
    DRAGGING.set(false);
    LRESULT(0)
}

/// This thread's message-only window, made on first use.
fn pump_window() -> anyhow::Result<HWND> {
    let existing = PUMP.get();
    if existing != 0 {
        return Ok(HWND(existing as *mut core::ffi::c_void));
    }
    let class = windows::core::w!("StinkShot.DragPump");
    // SAFETY: registers a window class whose procedure lives for the whole process, and
    // creates a message-only window on this thread.
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pump_proc),
            hInstance: hinst,
            lpszClassName: class,
            ..Default::default()
        };
        // Fails when another thread registered it first, which is fine.
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst),
            None,
        )
        .context("create the drag message window")?;
        PUMP.set(hwnd.0 as isize);
        Ok(hwnd)
    }
}

/// Start dragging `paths` out of the window `hwnd`, whose mouse button is down right now.
/// Returns at once: the drag begins when this thread's message loop next runs, and lasts
/// until the button goes up or Esc is pressed. `image` is shown under the pointer.
///
/// Call it on the UI thread (the thread that owns `hwnd` and runs a message loop).
pub fn start_drag(hwnd: Hwnd, paths: Vec<PathBuf>, image: Option<Rgba>) -> anyhow::Result<()> {
    anyhow::ensure!(!paths.is_empty(), "no files to drag");
    let pump = pump_window()?;
    JOBS.with(|j| j.borrow_mut().push_back(Job { hwnd, paths, image }));
    // SAFETY: posts a message without pointers to our own window.
    if let Err(e) = unsafe { PostMessageW(Some(pump), WM_RUN_DRAGS, WPARAM(0), LPARAM(0)) } {
        JOBS.with(|j| j.borrow_mut().pop_back());
        return Err(e).context("queue the drag");
    }
    Ok(())
}

/// The paths a drop target would read from the drag's file list. For tests: the same
/// request Explorer and chat apps make (`CF_HDROP`).
#[doc(hidden)]
pub fn dragged_paths_for_test(paths: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    let _ole = Ole::start()?;
    let data = data_object(paths)?;
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: the medium is an HGLOBAL holding a DROPFILES, read through the shell's own
    // accessor and released afterwards.
    unsafe {
        let mut medium = data.GetData(&format).context("CF_HDROP")?;
        let drop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(drop, i, Some(&mut buf));
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        ReleaseStgMedium(&mut medium);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The button counts as held when a drag is about to start on this thread.
        pub(super) static PRETEND_BUTTON: Cell<bool> = const { Cell::new(false) };
    }

    #[test]
    fn premultiplies_and_swaps_channels() {
        let img = Rgba {
            width: 2,
            height: 1,
            data: vec![255, 128, 0, 255, 200, 100, 50, 128],
        };
        assert_eq!(
            premultiplied_bgra(&img),
            vec![0, 128, 255, 255, 25, 50, 100, 128]
        );
    }

    #[test]
    fn bitmap_rejects_a_bad_buffer() {
        let img = Rgba {
            width: 4,
            height: 4,
            data: vec![0; 8],
        };
        assert!(bitmap_of(&img).is_none());
    }

    #[test]
    fn data_object_lists_the_files_in_order() {
        let dir = std::env::temp_dir().join(format!("stinkshot-drag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("first capture.png");
        let b = dir.join("second.gif");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        // Own thread: OLE wants an STA, and the test harness thread may already be an MTA.
        let (a2, b2) = (a.clone(), b.clone());
        let got = std::thread::spawn(move || dragged_paths_for_test(&[a2, b2]))
            .join()
            .unwrap()
            .unwrap();
        // Compare the files, not the text: TEMP can hold a short 8.3 name (CI's `RUNNER~1`),
        // and the shell hands paths back long.
        let real = |p: &PathBuf| std::fs::canonicalize(p).unwrap();
        let got: Vec<PathBuf> = got.iter().map(real).collect();
        let want = vec![real(&a), real(&b)];
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, want);
    }

    #[test]
    fn a_drag_image_goes_onto_the_data_object() {
        let file =
            std::env::temp_dir().join(format!("stinkshot-drag-img-{}.png", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let f2 = file.clone();
        // The helper stores the picture on the data object under its own formats.
        let stored = std::thread::spawn(move || -> anyhow::Result<bool> {
            let _ole = Ole::start()?;
            let data = data_object(&[f2])?;
            let img = Rgba {
                width: 8,
                height: 6,
                data: vec![200; 8 * 6 * 4],
            };
            set_drag_image(&data, &img);
            let name = crate::util::wide("DragImageBits");
            // SAFETY: registers a clipboard format name and asks the data object for it.
            unsafe {
                let id = windows::Win32::System::DataExchange::RegisterClipboardFormatW(PCWSTR(
                    name.as_ptr(),
                ));
                let format = windows::Win32::System::Com::FORMATETC {
                    cfFormat: id as u16,
                    ptd: std::ptr::null_mut(),
                    dwAspect: windows::Win32::System::Com::DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32,
                };
                Ok(data.QueryGetData(&format).is_ok())
            }
        })
        .join()
        .unwrap()
        .unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(stored, "the drag picture is not on the data object");
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let missing = std::env::temp_dir().join("stinkshot-drag-missing-7c1e.png");
        let got = std::thread::spawn(move || dragged_paths_for_test(&[missing]))
            .join()
            .unwrap();
        assert!(got.is_err());
    }

    #[test]
    fn nothing_to_drag_is_an_error() {
        assert!(drag_files(0, &[], None).is_err());
        assert!(start_drag(0, Vec::new(), None).is_err());
    }

    /// A window out of the pointer's reach hears: here is the pointer, the button went up, the
    /// pointer left. A release alone is ignored while the pointer is away.
    #[test]
    fn the_release_comes_with_the_pointer() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, MSG, PM_REMOVE, PeekMessageW, WS_POPUP,
        };
        let heard = std::thread::spawn(|| {
            // SAFETY: a hidden, empty window of this thread, gone at the end; the messages read
            // from its queue are not dispatched.
            unsafe {
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    windows::core::w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP,
                    -32000,
                    -32000,
                    10,
                    10,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                release_button(hwnd.0 as isize);
                let mut heard = Vec::new();
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    if [WM_MOUSEMOVE, WM_LBUTTONUP, WM_MOUSELEAVE].contains(&msg.message) {
                        heard.push((msg.message, msg.lParam.0));
                    }
                }
                let _ = DestroyWindow(hwnd);
                heard
            }
        })
        .join()
        .unwrap();
        let kinds: Vec<u32> = heard.iter().map(|(m, _)| *m).collect();
        assert_eq!(
            kinds,
            [WM_MOUSEMOVE, WM_MOUSEMOVE, WM_LBUTTONUP, WM_MOUSELEAVE]
        );
        assert_ne!(heard[0].1, heard[1].1, "the second move goes nowhere");
        assert_eq!(heard[1].1, heard[2].1, "released where the pointer is");
    }

    /// The real thing: Windows' own drag, let go at once. It drops on whatever is under the
    /// pointer, so it runs only on a desktop that holds nothing but a test window waiting for
    /// the files (stinkshot-bench `events/drop.ps1`), and refuses the one people use.
    #[test]
    #[ignore = "drops two files: needs a desktop of its own"]
    fn a_real_drop() {
        use windows::Win32::System::StationsAndDesktops::{
            GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
        };
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GUITHREADINFO, GetGUIThreadInfo, MSG, PM_REMOVE, PeekMessageW,
            WS_POPUP,
        };

        let dir = std::env::temp_dir().join(format!("stinkshot-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = [dir.join("one.png"), dir.join("two words.gif")];
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        let sent = files.to_vec();
        let (outcome, heard) = std::thread::spawn(move || {
            // SAFETY: names this thread's desktop, then runs a drag and a message loop for a
            // window made here.
            unsafe {
                let mut name = [0u16; 64];
                let desk = GetThreadDesktop(GetCurrentThreadId()).unwrap();
                GetUserObjectInformationW(
                    windows::Win32::Foundation::HANDLE(desk.0),
                    UOI_NAME,
                    Some(name.as_mut_ptr().cast()),
                    std::mem::size_of_val(&name) as u32,
                    None,
                )
                .unwrap();
                let end = name.iter().position(|c| *c == 0).unwrap();
                let name = String::from_utf16_lossy(&name[..end]);
                assert_eq!(name, "stinkshot-test", "not on the desktop people use");

                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    windows::core::w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    10,
                    10,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                PRETEND_BUTTON.set(true);
                // No mouse here: what it would say goes to the window OLE takes it with.
                let me = GetCurrentThreadId();
                std::thread::spawn(move || {
                    let mut gui = GUITHREADINFO {
                        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                        ..Default::default()
                    };
                    for step in 0..100 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        if GetGUIThreadInfo(me, &mut gui).is_err() || gui.hwndCapture.0.is_null() {
                            continue;
                        }
                        let at = LPARAM(((60 + step) << 16) | (60 + step));
                        let msg = if step < 5 { WM_MOUSEMOVE } else { WM_LBUTTONUP };
                        println!("mouse: {msg:#x} to {:?}", gui.hwndCapture);
                        let _ = PostMessageW(Some(gui.hwndCapture), msg, WPARAM(0), at);
                    }
                });
                let image = Rgba {
                    width: 64,
                    height: 40,
                    data: vec![180; 64 * 40 * 4],
                };
                let outcome = drag_files(hwnd.0 as isize, &sent, Some(&image)).unwrap();
                let mut heard = Vec::new();
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if [WM_MOUSEMOVE, WM_LBUTTONUP].contains(&msg.message) && msg.hwnd == hwnd {
                        heard.push(msg.message);
                    }
                    DispatchMessageW(&msg);
                }
                (outcome, heard)
            }
        })
        .join()
        .unwrap();
        println!("sent {files:?}: {outcome:?}");
        assert_eq!(outcome, DragOutcome::Dropped);
        assert_eq!(heard, [WM_MOUSEMOVE, WM_MOUSEMOVE, WM_LBUTTONUP]);
        // The receiver is given time to look at the files.
        std::thread::sleep(std::time::Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_message_window_is_made_once_per_thread() {
        let (a, b) = std::thread::spawn(|| {
            let a = pump_window().unwrap();
            let b = pump_window().unwrap();
            (a.0 as isize, b.0 as isize)
        })
        .join()
        .unwrap();
        assert_ne!(a, 0);
        assert_eq!(a, b);
    }
}
