//! Native Save As and Open dialogs. Call from a worker thread: they initialize COM (STA) for
//! the calling thread and block until the user chooses or cancels.

use std::path::{Path, PathBuf};

#[cfg(windows)]
use anyhow::Context;
use stinkshot_core::Rgba;
use stinkshot_core::image::ImageFormat;
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT,
    FOS_PATHMUSTEXIST, FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog,
    IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
#[cfg(windows)]
use windows::core::{HRESULT, HSTRING, PCWSTR, w};

#[cfg(windows)]
use crate::l10n::tr;

/// HRESULT_FROM_WIN32(ERROR_CANCELLED)
#[cfg(windows)]
const CANCELLED: HRESULT = HRESULT(0x800704C7u32 as i32);

/// Show a Save As dialog for an image. `default_stem` is the suggested file name without
/// extension; `format` selects the initial filter. Returns None if the user cancelled. The
/// returned path always carries an extension matching one of the offered filters.
#[cfg(windows)]
pub fn save_image(
    default_stem: &str,
    format: ImageFormat,
    start_dir: Option<&Path>,
) -> anyhow::Result<Option<PathBuf>> {
    // SAFETY: COM calls on a thread we initialized; all string buffers outlive the calls.
    with_com(|| unsafe { show(default_stem, format, start_dir) })
}

/// Run a dialog on this thread, which gets a COM apartment for it.
#[cfg(windows)]
fn with_com<T>(dialog: impl FnOnce() -> T) -> T {
    // SAFETY: a successful init is balanced on the same thread.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = dialog();
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Every picture extension the Open Picture dialog lists (HEIC, AVIF and JPEG XL need their
/// Store extension; the dialog cannot tell).
#[cfg(windows)]
const PICTURES: PCWSTR = w!(
    "*.png;*.jpg;*.jpeg;*.jfif;*.webp;*.gif;*.bmp;*.dib;*.tif;*.tiff;*.ico;*.heic;*.heif;*.avif;*.jxl;*.jxr"
);

/// Ask for a picture file. Returns None if the user cancelled.
#[cfg(windows)]
pub fn open_picture() -> anyhow::Result<Option<PathBuf>> {
    // SAFETY: COM calls on a thread `with_com` initialized; the strings outlive the calls.
    with_com(|| unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .context("create open dialog")?;
        let names = [
            HSTRING::from(tr!("shell.open_picture.pictures")),
            HSTRING::from(tr!("shell.open_picture.all_files")),
        ];
        dlg.SetFileTypes(&[
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(names[0].as_ptr()),
                pszSpec: PICTURES,
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(names[1].as_ptr()),
                pszSpec: w!("*.*"),
            },
        ])?;
        dlg.SetTitle(&HSTRING::from(tr!("shell.open_picture")))?;
        let opts = dlg.GetOptions()?;
        dlg.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR)?;
        show_and_get(&dlg, "show open dialog")
    })
}

/// No Open dialog off Windows yet.
#[cfg(not(windows))]
pub fn open_picture() -> anyhow::Result<Option<PathBuf>> {
    Err(stinkshot_platform::unsupported("the Open dialog"))
}

/// Show a dialog and wait for the path it gives, None when it was cancelled.
#[cfg(windows)]
unsafe fn show_and_get(dlg: &IFileDialog, what: &'static str) -> anyhow::Result<Option<PathBuf>> {
    // SAFETY: a live dialog on its own thread; the name is copied before it is freed.
    unsafe {
        match dlg.Show(Some(HWND::default())) {
            Ok(()) => {}
            Err(e) if e.code() == CANCELLED => return Ok(None),
            Err(e) => return Err(e).context(what),
        }
        let name = dlg.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name
            .to_string()
            .context("the dialog returned a non-UTF-16 path");
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(Some(PathBuf::from(path?)))
    }
}

#[cfg(windows)]
unsafe fn show(
    default_stem: &str,
    format: ImageFormat,
    start_dir: Option<&Path>,
) -> anyhow::Result<Option<PathBuf>> {
    unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)
            .context("create save dialog")?;
        let names = [
            HSTRING::from(tr!("shell.save_as.png")),
            HSTRING::from(tr!("shell.save_as.jpeg")),
            HSTRING::from(tr!("shell.save_as.webp")),
            HSTRING::from(tr!("shell.save_as.pdf")),
        ];
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(names[0].as_ptr()),
                pszSpec: w!("*.png"),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(names[1].as_ptr()),
                pszSpec: w!("*.jpg;*.jpeg"),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(names[2].as_ptr()),
                pszSpec: w!("*.webp"),
            },
            COMDLG_FILTERSPEC {
                pszName: PCWSTR(names[3].as_ptr()),
                pszSpec: w!("*.pdf"),
            },
        ];
        dlg.SetFileTypes(&filters)?;
        let (index, ext): (u32, PCWSTR) = match format {
            ImageFormat::Png => (1, w!("png")),
            ImageFormat::Jpeg => (2, w!("jpg")),
            ImageFormat::Webp => (3, w!("webp")),
        };
        dlg.SetFileTypeIndex(index)?;
        dlg.SetDefaultExtension(ext)?;
        dlg.SetTitle(&HSTRING::from(tr!("shell.save_as.title")))?;
        dlg.SetFileName(&HSTRING::from(default_stem))?;
        let opts = dlg.GetOptions()?;
        dlg.SetOptions(
            opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR,
        )?;
        if let Some(dir) = start_dir
            && dir.is_dir()
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(dir.as_os_str()),
                None,
            )
        {
            let _ = dlg.SetFolder(&item);
        }
        show_and_get(&dlg, "show save dialog")
    }
}

/// No Save As dialog off Windows yet: an error, so callers report it like a failed dialog.
#[cfg(not(windows))]
pub fn save_image(
    _default_stem: &str,
    _format: ImageFormat,
    _start_dir: Option<&Path>,
) -> anyhow::Result<Option<PathBuf>> {
    Err(stinkshot_platform::unsupported("the Save As dialog"))
}

/// `img` as the file `path` names: a picture, or a PDF page.
pub fn encode_for_path(img: &Rgba, path: &Path, jpeg_quality: u8) -> anyhow::Result<Vec<u8>> {
    if is_pdf(path) {
        stinkshot_core::pdf::from_image(img)
    } else {
        img.encode(format_for_path(path), jpeg_quality)
    }
}

fn is_pdf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// The image format implied by a file extension (png default).
pub fn format_for_path(path: &Path) -> ImageFormat {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => ImageFormat::Jpeg,
        Some("webp") => ImageFormat::Webp,
        _ => ImageFormat::Png,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_maps_to_format() {
        assert_eq!(format_for_path(Path::new("C:/x/a.PNG")), ImageFormat::Png);
        assert_eq!(format_for_path(Path::new("a.jpeg")), ImageFormat::Jpeg);
        assert_eq!(format_for_path(Path::new("a.webp")), ImageFormat::Webp);
        assert_eq!(format_for_path(Path::new("a")), ImageFormat::Png);
    }

    #[test]
    fn the_file_is_what_its_name_says() {
        let mut img = Rgba::new(4, 4);
        img.data.fill(255);
        let head = |name: &str| encode_for_path(&img, Path::new(name), 90).unwrap()[..4].to_vec();
        assert_eq!(head("a.png"), b"\x89PNG");
        assert_eq!(head("a.JPG")[..2], [0xff, 0xd8]);
        assert_eq!(head("a.webp"), b"RIFF");
        assert_eq!(head("a.Pdf"), b"%PDF");
        assert_eq!(head("a"), b"\x89PNG");
    }
}
