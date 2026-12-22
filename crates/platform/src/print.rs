//! Printing a picture: the Windows print dialog, then the pages through GDI. comdlg32 is
//! loaded on first use, so it costs nothing at startup.

use anyhow::{Context, ensure};
use stinkshot_core::paper::{Page, Paper, layout};
use stinkshot_core::{PxRect, Rgba};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DEVMODEW, DIB_RGB_COLORS, DM_ORIENTATION, DeleteDC,
    GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, SRCCOPY, SetBrushOrgEx,
    SetStretchBltMode, StretchDIBits, VERTRES,
};
use windows::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    PD_NOCURRENTPAGE, PD_NOPAGENUMS, PD_NOSELECTION, PD_RESULT_PRINT, PD_RETURNDC,
    PD_RETURNDEFAULT, PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGEX_FLAGS, PRINTDLGEXW,
    START_PAGE_GENERAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SetForegroundWindow, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, s, w};

/// Pictures can be printed.
pub const SUPPORTED: bool = true;

type PrintDlgEx = unsafe extern "system" fn(*mut PRINTDLGEXW) -> HRESULT;

/// Ask for a printer and print `img` on it, under `title` in the print queue. Blocks until
/// the dialog is answered and the pages are handed over. False when it was cancelled.
pub fn print(img: &Rgba, title: &str) -> anyhow::Result<bool> {
    ensure!(img.width > 0 && img.height > 0, "nothing to print");
    // The dialog needs a single-threaded apartment, and the caller's thread may have joined
    // the other kind.
    std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: a successful init is balanced on this thread.
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
                let r = ask_and_print(img, title);
                CoUninitialize();
                r
            }
        })
        .join()
        .unwrap_or_else(|_| Err(anyhow::anyhow!("printing panicked")))
    })
}

fn ask_and_print(img: &Rgba, title: &str) -> anyhow::Result<bool> {
    let Some(printer) = ask(img.width > img.height)? else {
        return Ok(false);
    };
    print_on(printer.0, img, title, PCWSTR::null())?;
    Ok(true)
}

/// A printer's device context.
struct Printer(HDC);

impl Drop for Printer {
    fn drop(&mut self) {
        // SAFETY: made for us by the dialog (or a test) and used nowhere else.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// An empty window for the dialog to belong to (it insists on one), in the middle of the
/// monitor with the pointer and above the overlay.
struct Owner(HWND);

impl Owner {
    fn new() -> anyhow::Result<Self> {
        let at = crate::input::cursor_pos();
        let area = crate::monitors::at_point(at).map_or(PxRect::new(at.x, at.y, 0, 0), |m| m.rect);
        // SAFETY: a plain window of this thread, destroyed on drop.
        unsafe {
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_VISIBLE,
                area.x + area.w / 2,
                area.y + area.h / 2,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .context("print dialog owner")?;
            let _ = SetForegroundWindow(h);
            Ok(Self(h))
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: made by `new` on this thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Memory the dialog gave back.
struct Settings(HGLOBAL);

impl Drop for Settings {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the dialog leaves freeing it to the caller, and nothing uses it now.
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

/// The print dialog; `landscape` turns the paper before it opens. None when cancelled.
fn ask(landscape: bool) -> anyhow::Result<Option<Printer>> {
    let show = crate::util::system_fn(w!("comdlg32.dll"), s!("PrintDlgExW"))?;
    // SAFETY: the documented signature of that function.
    let show: PrintDlgEx = unsafe { std::mem::transmute(show) };
    let owner = Owner::new()?;
    let dialog = |flags: PRINTDLGEX_FLAGS| PRINTDLGEXW {
        lStructSize: size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner.0,
        Flags: flags | PD_RETURNDC | PD_USEDEVMODECOPIESANDCOLLATE,
        nCopies: 1,
        nStartPage: START_PAGE_GENERAL,
        ..Default::default()
    };
    let pages = PD_NOPAGENUMS | PD_NOSELECTION | PD_NOCURRENTPAGE;

    let mut d = dialog(pages);
    // The default printer's settings, to start with the paper the right way around. Without a
    // default printer the dialog opens with its own idea.
    let mut start = dialog(PD_RETURNDEFAULT);
    start.Flags &= !PD_RETURNDC;
    // SAFETY: a complete structure; the settings it gives back are freed below.
    if landscape && unsafe { show(&mut start) }.is_ok() {
        turn_paper(start.hDevMode);
        (d.hDevMode, d.hDevNames) = (start.hDevMode, start.hDevNames);
    }
    // SAFETY: as above. The dialog may replace the two settings: only its last ones are ours.
    let r = unsafe { show(&mut d) };
    let _settings = (Settings(d.hDevMode), Settings(d.hDevNames));
    let printer = (!d.hDC.is_invalid()).then_some(Printer(d.hDC));
    r.ok().context("print dialog")?;
    if d.dwResultAction != PD_RESULT_PRINT {
        return Ok(None);
    }
    printer.context("the dialog gave no printer").map(Some)
}

/// Set landscape in the settings at `mode`, for a printer that has a choice.
fn turn_paper(mode: HGLOBAL) {
    const LANDSCAPE: i16 = 2;
    // SAFETY: the dialog's block holds a DEVMODEW, locked while it is written.
    unsafe {
        let dm = GlobalLock(mode).cast::<DEVMODEW>();
        if dm.is_null() {
            return;
        }
        if (*dm).dmFields.contains(DM_ORIENTATION) {
            (*dm).Anonymous1.Anonymous1.dmOrientation = LANDSCAPE;
        }
        let _ = GlobalUnlock(mode);
    }
}

/// Print on `dc`, into the file `output` where the printer writes files (null: its own way).
fn print_on(dc: HDC, img: &Rgba, title: &str, output: PCWSTR) -> anyhow::Result<()> {
    // SAFETY: queries on a live device context.
    let paper = unsafe {
        Paper {
            w: GetDeviceCaps(Some(dc), HORZRES),
            h: GetDeviceCaps(Some(dc), VERTRES),
            dpi_x: GetDeviceCaps(Some(dc), LOGPIXELSX) as f32,
            dpi_y: GetDeviceCaps(Some(dc), LOGPIXELSY) as f32,
        }
    };
    let pages = layout(img, paper);
    ensure!(!pages.is_empty(), "no room on the paper: {paper:?}");
    log::info!("printing on {} page(s) of {paper:?}", pages.len());
    let name = HSTRING::from(title);
    let doc = DOCINFOW {
        cbSize: size_of::<DOCINFOW>() as i32,
        lpszDocName: PCWSTR(name.as_ptr()),
        lpszOutput: output,
        ..Default::default()
    };
    // SAFETY: the strings outlive the calls; a document that was started is ended or aborted.
    unsafe {
        let os = |what: &'static str| {
            anyhow::Error::from(windows::core::Error::from_thread()).context(what)
        };
        if StartDocW(dc, &doc) <= 0 {
            return Err(os("start printing"));
        }
        for page in &pages {
            let ok = StartPage(dc) > 0 && draw_page(dc, img, page) && EndPage(dc) > 0;
            if !ok {
                let e = os("print a page");
                AbortDoc(dc);
                return Err(e);
            }
        }
        if EndDoc(dc) <= 0 {
            return Err(os("finish printing"));
        }
    }
    Ok(())
}

/// Draw the page's part of `img` on `dc`, transparent parts white.
fn draw_page(dc: HDC, img: &Rgba, page: &Page) -> bool {
    let (w, rows) = (img.width as usize, page.rows.len());
    // Bottom row first: some printer drivers get the other order wrong.
    let stride = (w * 3).next_multiple_of(4);
    let mut bits = vec![0u8; stride * rows];
    for (y, out) in page.rows.clone().rev().zip(bits.chunks_exact_mut(stride)) {
        let row = &img.data[y as usize * w * 4..][..w * 4];
        for (px, o) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<3>().0)
        {
            let [r, g, b] = Rgba::on_white(*px);
            *o = [b, g, r];
        }
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: rows as i32,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `bits` holds the rows `info` describes; the brush origin is written to a local.
    unsafe {
        SetStretchBltMode(dc, HALFTONE);
        let mut before = POINT::default();
        let _ = SetBrushOrgEx(dc, 0, 0, Some(&mut before));
        StretchDIBits(
            dc,
            page.x,
            page.y,
            page.w,
            page.h,
            0,
            0,
            w as i32,
            rows as i32,
            Some(bits.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        ) > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteObject, GdiFlush, HBITMAP, SelectObject,
    };

    /// What `draw_page` puts on a `w` x `h` sheet that starts gray (BGRA, top row first).
    fn sheet(img: &Rgba, page: &Page, w: i32, h: i32) -> Vec<[u8; 4]> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: a memory bitmap of this test, read after GDI is done and freed at the end.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut at = std::ptr::null_mut();
            let bmp: HBITMAP =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut at, None, 0).unwrap();
            let px = std::slice::from_raw_parts_mut(at.cast::<[u8; 4]>(), (w * h) as usize);
            px.fill([128, 128, 128, 0]);
            let old = SelectObject(dc, bmp.into());
            assert!(draw_page(dc, img, page));
            let _ = GdiFlush();
            let out = px.to_vec();
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            out
        }
    }

    fn picture() -> Rgba {
        let mut img = Rgba::new(5, 6);
        for (i, px) in img.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [i as u8, 100 + i as u8, 200 - i as u8, 255];
        }
        // Row 2 starts with an empty pixel.
        img.data[2 * 5 * 4..][..4].fill(0);
        img
    }

    #[test]
    fn a_page_shows_its_rows_the_right_way_up() {
        let page = Page {
            rows: 2..6,
            x: 1,
            y: 1,
            w: 5,
            h: 4,
        };
        let out = sheet(&picture(), &page, 8, 7);
        let at = |x: usize, y: usize| out[y * 8 + x];
        assert_eq!(at(0, 0)[..3], [128; 3], "around it stays empty");
        assert_eq!(at(7, 6)[..3], [128; 3]);
        assert_eq!(at(1, 1)[..3], [255; 3], "transparent is white");
        for (x, y) in [(1, 0), (4, 0), (0, 3), (4, 3), (2, 2)] {
            let i = ((2 + y) * 5 + x) as u8;
            let want = [200 - i, 100 + i, i];
            assert_eq!(at(1 + x, 1 + y)[..3], want, "pixel {x},{y}");
        }
    }

    #[test]
    fn nothing_is_not_printed() {
        assert!(print(&Rgba::new(0, 0), "x").is_err());
    }

    /// The dialog opens and Cancel prints nothing. Only on a desktop of its own
    /// (stinkshot-bench `events/hidden.ps1`), where nobody sees it.
    #[test]
    #[ignore = "shows the print dialog: needs a desktop of its own"]
    fn the_dialog_can_be_cancelled() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, GetWindowThreadProcessId, IDCANCEL, PostMessageW, WM_COMMAND,
        };
        assert!(
            crate::util::on_test_desktop(),
            "not on the desktop people use"
        );
        let closer = std::thread::spawn(|| {
            for _ in 0..100 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let mut last = None;
                // SAFETY: window queries, and a Cancel for a dialog of this process.
                unsafe {
                    while let Ok(h) = FindWindowExW(None, last, w!("#32770"), None) {
                        let mut pid = 0;
                        GetWindowThreadProcessId(h, Some(&mut pid));
                        if pid == std::process::id() {
                            // Give it a moment to finish opening.
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            let cancel = WPARAM(IDCANCEL.0 as usize);
                            let _ = PostMessageW(Some(h), WM_COMMAND, cancel, LPARAM(0));
                            return true;
                        }
                        last = Some(h);
                    }
                }
            }
            false
        });
        let r = print(&picture(), "Stinkshot Test");
        assert!(closer.join().unwrap(), "no dialog came up: {r:?}");
        assert!(!r.unwrap());
    }

    /// Through a real driver, into a file instead of onto paper.
    #[test]
    #[ignore = "needs the Microsoft Print to PDF printer"]
    fn a_long_picture_prints_on_two_pages() {
        use windows::Win32::Graphics::Gdi::CreateDCW;
        let mut img = Rgba::new(600, 1600);
        for (i, px) in img.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let y = i / 600;
            *px = if y % 40 < 20 {
                [30, 90, 200, 255]
            } else {
                [255; 4]
            };
        }
        let file = std::env::temp_dir().join(format!("stinkshot-print-{}.pdf", std::process::id()));
        let to = HSTRING::from(file.as_os_str());
        // SAFETY: the names are NUL-terminated; the context is freed on drop.
        let printer = Printer(unsafe { CreateDCW(None, w!("Microsoft Print to PDF"), None, None) });
        assert!(!printer.0.is_invalid(), "no such printer");
        print_on(printer.0, &img, "Stinkshot Test", PCWSTR(to.as_ptr())).unwrap();
        drop(printer);
        // The queue writes the file a moment later.
        let mut pdf = Vec::new();
        for _ in 0..100 {
            pdf = std::fs::read(&file).unwrap_or_default();
            if pdf.trim_ascii_end().ends_with(b"%%EOF") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = std::fs::remove_file(&file);
        assert!(pdf.starts_with(b"%PDF"), "{} bytes", pdf.len());
        let pages = pdf.windows(8).filter(|w| w == b"/Count 2").count();
        assert_eq!(pages, 1);
    }
}
