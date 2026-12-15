//! Screen capture of the monitor(s) a region spans, composited into one GPU texture (the
//! canvas) and read back through a pair of CPU-readable staging textures.
//!
//! Primary backend: Windows.Graphics.Capture (one frame pool per monitor, free threaded,
//! polled by the video thread). Fallback backend: DXGI Desktop Duplication, used when WGC
//! cannot create a session (it errors, or on some systems simply never answers; session
//! creation therefore runs on a helper thread with a timeout).
//!
//! Read-back: mapping a staging texture right after copying into it waits for the GPU
//! (about 2 ms median, 6 ms at p90 for a 4K frame on the dev PC). The recorder therefore
//! asks for a copy a few ms before a frame is due (`precopy`) and maps it at the deadline
//! (`read`), when the copy is done; the two staging textures take turns so the one holding
//! the last converted picture stays readable (`read_shown`).

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use stinkshot_core::PxRect;
use stinkshot_platform::hang::{Hang, HangGate};
use stinkshot_platform::{capture, dpi, hdr};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_INVALIDARG, HMODULE, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{BOOL, Interface};

use crate::mf::{ComGuard, SendCom};
pub use crate::portable::capture::*;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

/// How long WGC gets to create its sessions before we fall back to Desktop Duplication.
const WGC_INIT_TIMEOUT: Duration = Duration::from_secs(3);

/// WGC session creation hangs (not ordinary errors, which may be transient such as a display
/// reconfiguration): while a hung helper is still blocked, and for a while after, recordings
/// skip WGC instead of waiting for the timeout and leaving one more blocked thread (with its
/// D3D11 device) behind each time.
static WGC_GATE: HangGate = HangGate::new(Duration::from_secs(300));

/// A recording skipped WGC because its remembered hang is due for a retry; the retry runs
/// in the background after the recording (`run_wgc_probe_if_due`), never on a start path.
static WGC_PROBE_WANTED: AtomicBool = AtomicBool::new(false);
/// The background probe ran (or is running) in this process.
static WGC_PROBE_STARTED: AtomicBool = AtomicBool::new(false);

/// If a recording skipped WGC because a remembered hang was due for a retry, probe WGC once
/// on a background thread and update the memo for the next recording. Never waits.
pub fn run_wgc_probe_if_due() {
    if !WGC_PROBE_WANTED.load(Ordering::Relaxed) || WGC_PROBE_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("record-wgc-probe".into())
        .spawn(|| {
            let r = WGC_GATE.run("record-wgc-probe-session", WGC_INIT_TIMEOUT, || {
                let _com = ComGuard::new();
                probe_wgc_session().map_err(|e| format!("{e:#}"))
            });
            match r {
                Ok(Ok(())) => {
                    log::info!("WGC probe: session creation works again; next recording uses WGC");
                    stinkshot_platform::wgc_memo::note_ok();
                }
                Ok(Err(e)) => log::info!("WGC probe failed (not a hang): {e}"),
                Err(Hang::TimedOut) => {
                    log::info!("WGC probe: session creation still hangs");
                    stinkshot_platform::wgc_memo::remember_hang();
                }
                Err(e) => log::info!("WGC probe not run: {e}"),
            }
        });
    if let Err(e) = spawned {
        log::warn!("WGC probe thread: {e}");
    }
}

/// Create (and close) a WGC capture session for the primary monitor: the call that hangs.
fn probe_wgc_session() -> Result<()> {
    let primary = enumerate_monitors()
        .into_iter()
        .find(|m| m.rect.x == 0 && m.rect.y == 0)
        .context("no primary monitor")?;
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .context("D3D11CreateDevice")?;
        let dxgi: IDXGIDevice = device.context("no D3D11 device")?.cast()?;
        let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem =
            interop.CreateForMonitor(HMONITOR(primary.handle as *mut _))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            item.Size()?,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.Close();
        let _ = pool.Close();
    }
    Ok(())
}

/// Consecutive duplicated frames in an unsupported pixel format before giving up.
const MAX_BAD_FORMAT_FRAMES: u32 = 30;

/// How long Desktop Duplication gets to deliver a first frame per monitor before the monitor
/// is filled from GDI (it delivers nothing while the screen is static).
const GDI_SEED_AFTER: Duration = Duration::from_millis(150);
/// Duplication silent this long: start checking with GDI whether the screen really is static.
const DUP_SILENT_AFTER: Duration = Duration::from_secs(1);
/// How often a silent duplication is cross-checked with a GDI grab.
const GDI_PROBE_EVERY: Duration = Duration::from_millis(500);

/// How often a recording re-reads each display's HDR state and SDR white level, so turning
/// HDR on or off or moving the SDR brightness slider mid-recording keeps the colors right.
const COLOR_RECHECK: Duration = Duration::from_secs(1);
/// Soonest re-read after a sign that the color state changed (lost duplication, frames in an
/// unexpected format).
const COLOR_RECHECK_URGENT: Duration = Duration::from_millis(100);

/// Monitors in physical pixels regardless of the calling process' DPI awareness.
pub fn enumerate_monitors() -> Vec<MonitorRect> {
    unsafe extern "system" fn cb(hmon: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<MonitorRect>) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
            let r = mi.rcMonitor;
            list.push(MonitorRect {
                handle: hmon.0 as isize,
                rect: PxRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
            });
        }
        TRUE
    }
    let mut list: Vec<MonitorRect> = Vec::new();
    let _dpi = dpi::ThreadPerMonitorAware::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// Primary monitor rectangle (origin 0,0).
pub fn primary_monitor_rect() -> Option<PxRect> {
    enumerate_monitors()
        .into_iter()
        .find(|m| m.rect.x == 0 && m.rect.y == 0)
        .map(|m| m.rect)
}

enum Backend {
    Wgc {
        _item: GraphicsCaptureItem,
        pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        size: SizeInt32,
        /// Set by `GraphicsCaptureItem.Closed` (monitor unplugged, topology change).
        closed: Arc<AtomicBool>,
    },
    Dup {
        output: IDXGIOutput1,
        dup: Option<IDXGIOutputDuplication>,
        /// Consecutive frames delivered in a format other than BGRA8.
        bad_format: u32,
        loss: DupLoss,
    },
}

/// A lost duplication is re-created at most this often (each attempt is a kernel call that
/// fails for as long as the cause lasts).
const DUP_RETRY_EVERY: Duration = Duration::from_millis(250);

/// Bookkeeping for a lost duplication (see `poll_dup`).
struct DupLoss {
    /// The monitor as it was when the capture was planned.
    monitor: MonitorRect,
    /// When the duplication went away; None while it is live.
    since: Option<Instant>,
    retry_at: Instant,
}

impl DupLoss {
    fn new(monitor: MonitorRect) -> Self {
        Self {
            monitor,
            since: None,
            retry_at: Instant::now(),
        }
    }
}

/// `DisplayLost` when the D3D device is gone (driver update, GPU reset or removal), so the
/// recorder builds a new capturer and device; otherwise `e` as it is.
fn device_lost_or(device: &ID3D11Device, e: anyhow::Error) -> anyhow::Error {
    match unsafe { device.GetDeviceRemovedReason() } {
        Ok(()) => e,
        Err(why) => {
            log::warn!("the capture device was removed ({why}); was: {e:#}");
            anyhow::Error::new(DisplayLost)
        }
    }
}

struct MonCap {
    backend: Backend,
    /// A picture of this monitor is in the canvas.
    got_frame: bool,
    /// A picture arrived since the capture started or since `restart_frames`.
    fresh: bool,
    /// CPU-written staging texture for GDI grabs and HDR conversions, copied into the
    /// canvas on the GPU (made on first use).
    upload: Option<ID3D11Texture2D>,
    /// Intersection of this monitor with the region, in monitor-local px.
    src: PxRect,
    /// The monitor's top-left in virtual-desktop px.
    mon_origin: (i32, i32),
    /// DXGI backend: GDI seeding and the fallback for a duplication that stays silent while
    /// the screen changes.
    gdi: GdiWatch,
    /// Where that intersection lands inside the region.
    dst: (u32, u32),
    /// Set for HDR monitors: frames arrive as FP16 scRGB, are copied here and converted to
    /// SDR BGRA into the shared stage on the CPU.
    hdr: Option<HdrStage>,
    /// The display's color state as last read (device name, HDR on, SDR white level).
    color: hdr::DisplayColor,
}

/// FP16 staging copy of one HDR monitor's part of the region.
struct HdrStage {
    tex: ID3D11Texture2D,
    conv: Arc<hdr::ScrgbToSrgb>,
    /// A new frame was copied into `tex` and not yet converted.
    pending: bool,
}

impl HdrStage {
    fn new(device: &ID3D11Device, src: PxRect, color: &hdr::DisplayColor) -> Result<HdrStage> {
        log::info!(
            "{} is HDR (SDR white {} nits); capturing FP16 and converting to SDR",
            color.device,
            color.sdr_white_nits
        );
        let desc = D3D11_TEXTURE2D_DESC {
            Width: src.w as u32,
            Height: src.h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .context("CreateTexture2D(HDR staging)")?;
        Ok(HdrStage {
            tex: tex.context("no HDR staging texture")?,
            conv: hdr::ScrgbToSrgb::shared(color.sdr_white_nits),
            pending: false,
        })
    }

    /// Convert the pending FP16 picture to BGRA8 in `upload` and copy that into the canvas
    /// at `dst`. Runs one poll after the frame was copied into `tex`, so the map does not
    /// wait for the GPU. True when a picture was resolved.
    fn resolve(
        &mut self,
        ctx: &ID3D11DeviceContext,
        upload: &ID3D11Texture2D,
        canvas: &ID3D11Texture2D,
        src: PxRect,
        dst: (u32, u32),
    ) -> Result<bool> {
        if !self.pending {
            return Ok(false);
        }
        self.pending = false;
        let (w, h) = (src.w as usize, src.h as usize);
        unsafe {
            let mut from = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.tex, 0, D3D11_MAP_READ, 0, Some(&mut from))
                .context("Map(HDR staging)")?;
            let mut to = D3D11_MAPPED_SUBRESOURCE::default();
            if let Err(e) = ctx.Map(upload, 0, D3D11_MAP_WRITE, 0, Some(&mut to)) {
                ctx.Unmap(&self.tex, 0);
                return Err(e).context("Map(upload for HDR)");
            }
            let fp = from.RowPitch as usize;
            let tp = to.RowPitch as usize;
            let src_bytes =
                std::slice::from_raw_parts(from.pData as *const u8, fp * (h - 1) + w * 8);
            let dst_bytes =
                std::slice::from_raw_parts_mut(to.pData as *mut u8, tp * (h - 1) + w * 4);
            self.conv
                .convert_parallel(src_bytes, fp, w, h, dst_bytes, tp, true);
            ctx.Unmap(upload, 0);
            ctx.Unmap(&self.tex, 0);
            copy_upload(ctx, canvas, upload, dst, w as u32, h as u32);
        }
        Ok(true)
    }
}

/// A CPU-writable BGRA staging texture of `w` x `h` (GDI grabs and HDR conversions are
/// written here and copied into the canvas on the GPU).
fn create_upload(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .context("CreateTexture2D(upload)")?;
    tex.context("no upload texture")
}

/// Copy the `w` x `h` top-left part of `upload` into the canvas at `dst`.
fn copy_upload(
    ctx: &ID3D11DeviceContext,
    canvas: &ID3D11Texture2D,
    upload: &ID3D11Texture2D,
    dst: (u32, u32),
    w: u32,
    h: u32,
) {
    let b = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: w,
        bottom: h,
        back: 1,
    };
    unsafe { ctx.CopySubresourceRegion(canvas, 0, dst.0, dst.1, 0, upload, 0, Some(&b)) };
}

/// The monitor's upload texture, made on first use.
fn upload_of<'a>(device: &ID3D11Device, m: &'a mut MonCap) -> Result<&'a ID3D11Texture2D> {
    if m.upload.is_none() {
        m.upload = Some(create_upload(device, m.src.w as u32, m.src.h as u32)?);
    }
    m.upload.as_ref().context("no upload texture")
}

pub struct Capturer {
    device: ID3D11Device,
    winrt_device: Option<IDirect3DDevice>,
    ctx: ID3D11DeviceContext,
    mons: Vec<MonCap>,
    /// GPU picture of the region: each monitor's part is copied (or uploaded) here.
    canvas: ID3D11Texture2D,
    /// Bumped on every change of `canvas`.
    canvas_gen: u64,
    /// CPU-readable copies of the canvas, used in turn (see the module docs).
    ring: [Readback; 2],
    /// The ring slot mapped last: the picture the recorder converted last. Copies go to the
    /// other slot so it stays readable.
    shown: Cell<Option<usize>>,
    /// Name of the backend in use, for logs.
    pub backend_name: &'static str,
    /// Region in virtual-desktop px (origin for cursor compositing).
    region: PxRect,
    /// The backend cannot draw the pointer itself and the user wants it: the video loop
    /// composites it with `composite_cursor`.
    cursor_overlay: bool,
    /// When the displays' color state was last read.
    color_checked: Instant,
    /// Something suggests the color state changed: re-read it soon.
    color_due: bool,
    /// DXGI backend: keeps the app's cached capture session off the duplications this
    /// recording owns (one duplication per output per process). Dropped with the capturer.
    _dup_lease: Option<capture::DuplicationLease>,
    /// Frame interval (GDI fallback grabs at most this often).
    frame_interval: Duration,
}

// Used from the single video thread only; moved there once after construction.
unsafe impl Send for Capturer {}

/// One read-back texture and what it holds.
struct Readback {
    tex: ID3D11Texture2D,
    /// The canvas generation copied into it (None: never written).
    generation: Cell<Option<u64>>,
    /// When that copy was issued.
    copied: Cell<Instant>,
}

/// A mapped read-back texture (BGRA, top-down).
pub struct Mapped<'a> {
    cap: &'a Capturer,
    slot: usize,
    pub data: *const u8,
    pub stride: usize,
    /// The canvas generation this picture shows.
    pub generation: u64,
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        unsafe { self.cap.ctx.Unmap(&self.cap.ring[self.slot].tex, 0) };
    }
}

impl Mapped<'_> {
    pub fn bytes(&self, height: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.data, self.stride * height) }
    }
}

type Plan = Vec<(MonitorRect, PxRect, (u32, u32))>;

fn texture_desc(w: u32, h: u32, usage: D3D11_USAGE, cpu: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: 0,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}

/// The canvas (GPU only, opaque black so parts of the region outside every monitor are
/// black) and its two read-back textures.
fn create_canvas(
    device: &ID3D11Device,
    w: u32,
    h: u32,
) -> Result<(ID3D11Texture2D, [Readback; 2])> {
    unsafe {
        let black = vec![0xFF00_0000u32; w as usize * h as usize];
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: black.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut canvas: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(
                &texture_desc(w, h, D3D11_USAGE_DEFAULT, 0),
                Some(&init),
                Some(&mut canvas),
            )
            .context("CreateTexture2D(canvas)")?;
        let readback = || -> Result<Readback> {
            let mut t: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(
                    &texture_desc(w, h, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32),
                    None,
                    Some(&mut t),
                )
                .context("CreateTexture2D(read-back)")?;
            Ok(Readback {
                tex: t.context("no read-back texture")?,
                generation: Cell::new(None),
                copied: Cell::new(Instant::now()),
            })
        };
        Ok((
            canvas.context("no canvas texture")?,
            [readback()?, readback()?],
        ))
    }
}

fn make_plan(region: PxRect, monitors: &[MonitorRect]) -> Plan {
    monitors
        .iter()
        .filter_map(|m| {
            let i = m.rect.intersect(&region)?;
            Some((
                *m,
                PxRect::new(i.x - m.rect.x, i.y - m.rect.y, i.w, i.h),
                ((i.x - region.x) as u32, (i.y - region.y) as u32),
            ))
        })
        .collect()
}

impl Capturer {
    /// `region` in virtual-desktop physical px; width/height must already be even.
    pub fn new(region: PxRect, include_cursor: bool, fps: u32) -> Result<Capturer> {
        if region.is_empty() {
            bail!("recording region is empty");
        }
        let monitors = enumerate_monitors();
        if monitors.is_empty() {
            bail!("no monitors found");
        }
        let plan = make_plan(region, &monitors);
        if plan.is_empty() {
            bail!("region {region:?} does not intersect any monitor");
        }
        let wgc = Self::new_wgc_with_timeout(region, &plan, include_cursor, fps);
        match wgc {
            Ok(c) => Ok(c),
            Err(wgc_err) => {
                log::warn!(
                    "Windows Graphics Capture unavailable ({wgc_err:#}); falling back to DXGI Desktop Duplication"
                );
                Self::new_dxgi(region, &plan, include_cursor, fps)
                    .with_context(|| format!("screen capture failed (WGC: {wgc_err:#})"))
            }
        }
    }

    fn new_wgc_with_timeout(
        region: PxRect,
        plan: &Plan,
        include_cursor: bool,
        fps: u32,
    ) -> Result<Capturer> {
        if stinkshot_platform::wgc_memo::known_hung() {
            bail!("WGC skipped (it hung on this PC recently)");
        }
        if stinkshot_platform::wgc_memo::retry_due() {
            // Retrying here could stall this start for the whole timeout: the retry runs in
            // the background after the recording and decides for the next one.
            WGC_PROBE_WANTED.store(true, Ordering::Relaxed);
            bail!("WGC skipped (it hung on this PC before; retrying in the background)");
        }
        let plan = plan.clone();
        let r = WGC_GATE.run("record-wgc-init", WGC_INIT_TIMEOUT, move || {
            let _com = ComGuard::new();
            Self::new_wgc(region, &plan, include_cursor, fps)
                .map(SendCom)
                .map_err(|e| format!("{e:#}"))
        });
        match r {
            Ok(Ok(c)) => {
                stinkshot_platform::wgc_memo::note_ok();
                Ok(c.0)
            }
            Ok(Err(e)) => Err(anyhow!(e)),
            // A timed-out helper stays blocked inside the OS call; it holds nothing we need.
            Err(Hang::TimedOut) => {
                stinkshot_platform::wgc_memo::remember_hang();
                Err(anyhow!(
                    "WGC session creation did not complete within {WGC_INIT_TIMEOUT:?}"
                ))
            }
            Err(Hang::Skipped(why)) => Err(anyhow!("WGC skipped ({why})")),
            Err(e) => Err(anyhow!("WGC init: {e}")),
        }
    }

    fn new_wgc(region: PxRect, plan: &Plan, include_cursor: bool, fps: u32) -> Result<Capturer> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("D3D11CreateDevice")?;
            let device = device.context("no D3D11 device")?;
            let ctx = ctx.context("no D3D11 context")?;
            let dxgi: IDXGIDevice = device.cast().context("IDXGIDevice")?;
            let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .context("CreateDirect3D11DeviceFromDXGIDevice")?
                .cast()?;
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .context("GraphicsCaptureItem interop factory")?;

            let mut mons = Vec::new();
            for (m, src, dst) in plan {
                let color = hdr::display_for_monitor(m.handle);
                let hdr_stage = if color.advanced_color {
                    Some(HdrStage::new(&device, *src, &color)?)
                } else {
                    None
                };
                let pixel_format = wgc_format(hdr_stage.is_some());
                let item: GraphicsCaptureItem = interop
                    .CreateForMonitor(HMONITOR(m.handle as *mut _))
                    .context("CreateForMonitor")?;
                let size = item.Size()?;
                let closed = Arc::new(AtomicBool::new(false));
                {
                    let flag = Arc::clone(&closed);
                    item.Closed(&windows::Foundation::TypedEventHandler::new(move |_, _| {
                        flag.store(true, Ordering::Relaxed);
                        Ok(())
                    }))
                    .context("GraphicsCaptureItem.Closed")?;
                }
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &winrt_device,
                    pixel_format,
                    3,
                    size,
                )
                .context("CreateFreeThreaded")?;
                let session = pool
                    .CreateCaptureSession(&item)
                    .context("CreateCaptureSession")?;
                let _ = session.SetIsCursorCaptureEnabled(include_cursor);
                let _ = session.SetIsBorderRequired(false);
                if fps > 0 {
                    let _ = session.SetMinUpdateInterval(TimeSpan {
                        Duration: 10_000_000 / fps as i64 / 2,
                    });
                }
                mons.push(MonCap {
                    backend: Backend::Wgc {
                        _item: item,
                        pool,
                        session,
                        size,
                        closed,
                    },
                    got_frame: false,
                    fresh: false,
                    upload: None,
                    src: *src,
                    mon_origin: (m.rect.x, m.rect.y),
                    gdi: GdiWatch::new(),
                    dst: *dst,
                    hdr: hdr_stage,
                    color,
                });
            }
            let (canvas, ring) = create_canvas(&device, region.w as u32, region.h as u32)?;
            for m in &mons {
                if let Backend::Wgc { session, .. } = &m.backend {
                    session.StartCapture().context("StartCapture")?;
                }
            }
            Ok(Capturer {
                device,
                winrt_device: Some(winrt_device),
                ctx,
                mons,
                canvas,
                canvas_gen: 0,
                ring,
                shown: Cell::new(None),
                backend_name: "Windows Graphics Capture",
                region,
                cursor_overlay: false,
                color_checked: Instant::now(),
                color_due: false,
                _dup_lease: None,
                frame_interval: Duration::from_secs(1) / fps.max(1),
            })
        }
    }

    fn new_dxgi(region: PxRect, plan: &Plan, include_cursor: bool, fps: u32) -> Result<Capturer> {
        // Before duplicating: the app's warm capture session holds every output.
        let lease = capture::lend_duplication();
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            // All duplicated monitors must live on one adapter (they share one D3D11 device);
            // pick the adapter that owns the most of the wanted monitors.
            let mut chosen: Option<(IDXGIAdapter1, Vec<(IDXGIOutput1, usize)>)> = None;
            let mut ai = 0;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut outs = Vec::new();
                let mut oi = 0;
                while let Ok(out) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let Ok(desc) = out.GetDesc() else { continue };
                    if let Some(pi) = plan
                        .iter()
                        .position(|(m, _, _)| m.handle == desc.Monitor.0 as isize)
                        && let Ok(o1) = out.cast::<IDXGIOutput1>()
                    {
                        outs.push((o1, pi));
                    }
                }
                if !outs.is_empty() && chosen.as_ref().is_none_or(|c| outs.len() > c.1.len()) {
                    chosen = Some((adapter, outs));
                }
            }
            let (adapter, outs) = chosen.context("no DXGI output matches the recording region")?;
            if outs.len() < plan.len() {
                log::warn!(
                    "only {} of {} monitors are on the capture adapter",
                    outs.len(),
                    plan.len()
                );
            }
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("D3D11CreateDevice(adapter)")?;
            let device = device.context("no D3D11 device")?;
            let ctx = ctx.context("no D3D11 context")?;
            let mut mons = Vec::new();
            for (out, pi) in outs {
                let (m, src, dst) = &plan[pi];
                let color = hdr::display_for_monitor(m.handle);
                let hdr_stage = if color.advanced_color {
                    Some(HdrStage::new(&device, *src, &color)?)
                } else {
                    None
                };
                let dup = duplicate_output_retrying(&out, &device, hdr_stage.is_some())
                    .with_context(|| format!("screen duplication of {}", color.device))?;
                mons.push(MonCap {
                    backend: Backend::Dup {
                        output: out,
                        dup: Some(dup),
                        bad_format: 0,
                        loss: DupLoss::new(*m),
                    },
                    got_frame: false,
                    fresh: false,
                    upload: None,
                    src: *src,
                    mon_origin: (m.rect.x, m.rect.y),
                    gdi: GdiWatch::new(),
                    dst: *dst,
                    hdr: hdr_stage,
                    color,
                });
            }
            let (canvas, ring) = create_canvas(&device, region.w as u32, region.h as u32)?;
            Ok(Capturer {
                device,
                winrt_device: None,
                ctx,
                mons,
                canvas,
                canvas_gen: 0,
                ring,
                shown: Cell::new(None),
                backend_name: "DXGI Desktop Duplication",
                region,
                // Desktop Duplication frames never contain the pointer.
                cursor_overlay: include_cursor,
                color_checked: Instant::now(),
                color_due: false,
                _dup_lease: Some(lease),
                frame_interval: Duration::from_secs(1) / fps.max(1),
            })
        }
    }

    /// True when the caller must draw the pointer onto each frame (`CursorTracker`).
    pub fn needs_cursor_overlay(&self) -> bool {
        self.cursor_overlay
    }

    /// The captured region, virtual-desktop px.
    pub fn region(&self) -> PxRect {
        self.region
    }

    /// Start of the recording proper: from now on a monitor's picture counts as fresh only
    /// once it delivers a new one (`all_fresh`), so nothing captured earlier (such as the
    /// countdown window) is taken for the first frame without need. A static monitor
    /// delivers nothing; the recorder accepts its current picture after a short settle time.
    pub fn restart_frames(&mut self) {
        for m in &mut self.mons {
            m.fresh = false;
        }
    }

    /// True when every monitor delivered a picture since the capture started or since
    /// `restart_frames`.
    pub fn all_fresh(&self) -> bool {
        self.mons.iter().all(|m| m.fresh)
    }

    /// Let go of the display duplications so a replacement capturer can take them: a
    /// process can hold only one duplication of an output at a time.
    pub fn release_displays(&mut self) {
        for m in &mut self.mons {
            if let Backend::Dup { dup, .. } = &mut m.backend {
                *dup = None;
            }
        }
    }

    /// True once every captured monitor has delivered at least one frame.
    pub fn has_all_frames(&self) -> bool {
        self.mons.iter().all(|m| m.got_frame)
    }

    pub fn has_any_frame(&self) -> bool {
        self.mons.iter().any(|m| m.got_frame)
    }

    /// Drain every source; the newest picture of each monitor ends up in the staging texture.
    pub fn poll(&mut self) -> Result<PollStats> {
        // A removed device fails quietly: WGC just stops delivering and a lost duplication
        // never comes back, which would hold the last picture for the rest of the recording.
        if let Err(why) = unsafe { self.device.GetDeviceRemovedReason() } {
            log::warn!("the capture device was removed ({why})");
            return Err(anyhow::Error::new(DisplayLost));
        }
        self.recheck_colors()?;
        let mut stats = PollStats::default();
        let mut hdr_copied = false;
        for m in &mut self.mons {
            // An HDR frame copied by the previous poll: convert it now (the copy is done by
            // now, so the map does not wait), before a new frame overwrites it.
            if m.hdr.as_ref().is_some_and(|h| h.pending) {
                let upload = upload_of(&self.device, m)?.clone();
                if let Some(h) = &mut m.hdr
                    && h.resolve(&self.ctx, &upload, &self.canvas, m.src, m.dst)?
                {
                    m.got_frame = true;
                    m.fresh = true;
                    self.canvas_gen += 1;
                }
            }
            // HDR monitors copy into their FP16 staging texture at its origin instead.
            let target = match &m.hdr {
                Some(h) => CopyTarget {
                    tex: &h.tex,
                    dst: (0, 0),
                    format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                },
                None => CopyTarget {
                    tex: &self.canvas,
                    dst: m.dst,
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                },
            };
            let got = match &mut m.backend {
                Backend::Wgc {
                    pool, size, closed, ..
                } => poll_wgc(
                    &self.ctx,
                    &target,
                    self.winrt_device.as_ref(),
                    pool,
                    size,
                    closed,
                    m.src,
                    &mut stats,
                )?,
                Backend::Dup {
                    output,
                    dup,
                    bad_format,
                    loss,
                } => poll_dup(
                    &self.device,
                    &self.ctx,
                    &target,
                    output,
                    dup,
                    bad_format,
                    loss,
                    m.src,
                    &mut stats,
                )?,
            };
            // A lost duplication (HDR toggles and mode changes cause one) or frames in the
            // other format mean the color state may have changed: re-read it before the
            // duplication is re-created.
            if let Backend::Dup {
                dup, bad_format, ..
            } = &m.backend
                && (dup.is_none() || *bad_format > 0)
            {
                self.color_due = true;
            }
            if got {
                match &mut m.hdr {
                    // Converted by the next poll (it then counts as this monitor's picture).
                    Some(h) => {
                        h.pending = true;
                        hdr_copied = true;
                    }
                    None => {
                        m.got_frame = true;
                        m.fresh = true;
                        self.canvas_gen += 1;
                    }
                }
            }
            if matches!(m.backend, Backend::Dup { .. })
                && gdi_fallback(
                    m,
                    got,
                    &self.device,
                    &self.ctx,
                    &self.canvas,
                    self.frame_interval,
                )
            {
                stats.new_frames += 1;
                self.canvas_gen += 1;
            }
        }
        if hdr_copied {
            // Start the FP16 copies now so they are done by the next poll.
            unsafe { self.ctx.Flush() };
        }
        Ok(stats)
    }

    /// Generation of the canvas: changes whenever a new picture lands in it.
    pub fn latest_gen(&self) -> u64 {
        self.canvas_gen
    }

    /// Re-read each display's HDR state and SDR white level (once a second, sooner when
    /// `color_due`) and follow changes: add or drop the FP16 stage, switch the WGC pool or
    /// duplication format, or swap the converter for a new white level.
    fn recheck_colors(&mut self) -> Result<()> {
        let wait = if self.color_due {
            COLOR_RECHECK_URGENT
        } else {
            COLOR_RECHECK
        };
        if self.color_checked.elapsed() < wait {
            return Ok(());
        }
        self.color_checked = Instant::now();
        self.color_due = false;
        let colors = hdr::displays();
        for m in &mut self.mons {
            // A display missing from the query (it failed, or the display is mid-change)
            // keeps its last known state rather than being taken for SDR.
            let Some(c) = colors.iter().find(|c| {
                !m.color.device.is_empty() && c.device.eq_ignore_ascii_case(&m.color.device)
            }) else {
                continue;
            };
            if c.advanced_color != m.color.advanced_color {
                log::info!(
                    "{} turned HDR {} during the recording",
                    c.device,
                    if c.advanced_color { "on" } else { "off" }
                );
                m.hdr = if c.advanced_color {
                    Some(HdrStage::new(&self.device, m.src, c)?)
                } else {
                    None
                };
                match &mut m.backend {
                    Backend::Wgc { pool, size, .. } => {
                        if let Some(d) = &self.winrt_device {
                            pool.Recreate(d, wgc_format(c.advanced_color), 3, *size)
                                .context("Recreate(capture frame pool) after an HDR change")?;
                        }
                    }
                    Backend::Dup {
                        dup, bad_format, ..
                    } => {
                        // Re-created in the new format by the next poll.
                        *dup = None;
                        *bad_format = 0;
                    }
                }
            } else if c.sdr_white_nits != m.color.sdr_white_nits
                && let Some(h) = &mut m.hdr
            {
                log::info!(
                    "{} SDR white changed to {} nits during the recording",
                    c.device,
                    c.sdr_white_nits
                );
                h.conv = hdr::ScrgbToSrgb::shared(c.sdr_white_nits);
            }
            m.color = c.clone();
        }
        Ok(())
    }

    /// The ring slot holding the newest canvas copy, if any.
    fn newest_slot(&self) -> Option<usize> {
        (0..2)
            .filter(|&i| self.ring[i].generation.get().is_some())
            .max_by_key(|&i| self.ring[i].generation.get())
    }

    /// The slot a new copy goes to: never the shown one.
    fn free_slot(&self) -> usize {
        match self.shown.get() {
            Some(s) => 1 - s,
            None => 0,
        }
    }

    fn copy_canvas_to(&self, slot: usize) {
        let r = &self.ring[slot];
        unsafe { self.ctx.CopyResource(&r.tex, &self.canvas) };
        r.generation.set(Some(self.canvas_gen));
        r.copied.set(Instant::now());
    }

    /// Start copying the canvas for the next frame, unless a copy of it exists already. The
    /// GPU works on it while the caller waits for the deadline; `read` then maps it without
    /// waiting.
    pub fn precopy(&self) {
        let newest = self
            .newest_slot()
            .and_then(|i| self.ring[i].generation.get());
        if newest == Some(self.canvas_gen) {
            return;
        }
        self.copy_canvas_to(self.free_slot());
        unsafe { self.ctx.Flush() };
    }

    /// Map the newest picture for reading. A copy made by `precopy` at most `max_age` ago
    /// is used even when the canvas changed since (those changes go to the next frame);
    /// otherwise the canvas is copied now and the map waits for the GPU.
    pub fn read(&self, max_age: Duration) -> Result<Mapped<'_>> {
        let slot = match self.newest_slot() {
            Some(i) if self.ring[i].generation.get() == Some(self.canvas_gen) => i,
            Some(i)
                if Some(i) != self.shown.get()
                    && self.ring[i].copied.get().elapsed() <= max_age =>
            {
                i
            }
            _ => {
                let f = self.free_slot();
                self.copy_canvas_to(f);
                f
            }
        };
        self.map_slot(slot)
    }

    /// Map the picture `read` returned last again (to redraw parts of the frame over the
    /// same picture); like `read` when there is none.
    pub fn read_shown(&self) -> Result<Mapped<'_>> {
        match self.shown.get() {
            Some(s) => self.map_slot(s),
            None => self.read(Duration::ZERO),
        }
    }

    fn map_slot(&self, slot: usize) -> Result<Mapped<'_>> {
        let r = &self.ring[slot];
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&r.tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("Map(read-back)")
                .map_err(|e| device_lost_or(&self.device, e))?;
            self.shown.set(Some(slot));
            Ok(Mapped {
                cap: self,
                slot,
                data: mapped.pData as *const u8,
                stride: mapped.RowPitch as usize,
                generation: r.generation.get().unwrap_or(0),
            })
        }
    }
}

/// Half the side of the square patch the pointer is drawn into (pointer images are at most
/// a few hundred px).
const CURSOR_HALF: i32 = 160;

/// Draws the pointer for the recorder when the backend cannot include it (Desktop
/// Duplication). The pointer image is rendered once per shape and monitor, not per frame,
/// and the recorder redraws only the part of the frame the pointer covers.
#[derive(Default)]
pub struct CursorTracker {
    cache: Option<CursorPatch>,
}

struct CursorPatch {
    /// Pointer handle and monitor (the image is drawn at the monitor's scale).
    key: (isize, isize),
    /// `2 * CURSOR_HALF` square, straight-alpha RGBA, the hotspot at the center.
    patch: stinkshot_core::Rgba,
    /// Bounding box of the non-transparent pixels in `patch`: x0, y0, x1, y1.
    bbox: Option<(i32, i32, i32, i32)>,
}

/// Where the pointer is drawn in one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorDraw {
    /// Shape, monitor and position: when it changes the frame must be redrawn.
    key: (isize, isize, i32, i32),
    /// The patch's top-left in frame px.
    origin: (i32, i32),
    /// The part of the frame the pointer covers, widened to even coordinates (x, y, w, h;
    /// empty when the pointer is outside the region).
    pub rect: (usize, usize, usize, usize),
}

impl CursorTracker {
    pub fn new() -> CursorTracker {
        CursorTracker::default()
    }

    /// The pointer for this frame of a `w` x `h` capture of `region`, or None while it is
    /// hidden.
    pub fn current(&mut self, region: PxRect, w: usize, h: usize) -> Option<CursorDraw> {
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
        use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetCursorInfo(&mut ci) }.ok()?;
        if ci.flags.0 & CURSOR_SHOWING.0 == 0 || ci.hCursor.is_invalid() {
            return None;
        }
        let pos = ci.ptScreenPos;
        let mon = unsafe { MonitorFromPoint(pos, MONITOR_DEFAULTTONEAREST) }.0 as isize;
        let key = (ci.hCursor.0 as isize, mon);
        if self.cache.as_ref().is_none_or(|c| c.key != key) {
            // A failed render is retried on the next frame instead of being cached.
            let shot = stinkshot_platform::capture::cursor_shot()?;
            let side = CURSOR_HALF as u32 * 2;
            let mut patch = stinkshot_core::Rgba::new(side, side);
            let centered = stinkshot_platform::capture::CursorShot {
                top_left: stinkshot_core::PxPoint {
                    x: CURSOR_HALF - shot.hotspot.x,
                    y: CURSOR_HALF - shot.hotspot.y,
                },
                ..shot
            };
            stinkshot_platform::capture::draw_cursor_shot(
                &mut patch,
                stinkshot_core::PxPoint { x: 0, y: 0 },
                &centered,
            );
            let bbox = alpha_bbox(&patch);
            self.cache = Some(CursorPatch { key, patch, bbox });
        }
        let c = self.cache.as_ref()?;
        let origin = (
            pos.x - CURSOR_HALF - region.x,
            pos.y - CURSOR_HALF - region.y,
        );
        let rect = c
            .bbox
            .and_then(|(x0, y0, x1, y1)| {
                even_rect(
                    origin.0 + x0,
                    origin.1 + y0,
                    origin.0 + x1,
                    origin.1 + y1,
                    w,
                    h,
                )
            })
            .unwrap_or((0, 0, 0, 0));
        Some(CursorDraw {
            key: (key.0, key.1, pos.x, pos.y),
            origin,
            rect,
        })
    }

    /// The pixels of `d.rect` from the clean frame `src` (`stride` bytes per row, frame
    /// coordinates) with the pointer blended in, into `out` (tightly packed BGRA).
    pub fn render_rect(&self, d: &CursorDraw, src: &[u8], stride: usize, out: &mut Vec<u8>) {
        let (rx, ry, rw, rh) = d.rect;
        out.clear();
        for y in ry..ry + rh {
            out.extend_from_slice(&src[y * stride + rx * 4..y * stride + (rx + rw) * 4]);
        }
        self.blend(d, out, rw * 4, (rx, ry, rw, rh));
    }

    /// Blend the pointer into a whole `w` x `h` BGRA frame (tightly packed).
    pub fn blend_full(&self, d: &CursorDraw, bgra: &mut [u8], w: usize) {
        let (rx, ry, rw, rh) = d.rect;
        if rw == 0 || rh == 0 {
            return;
        }
        let start = ry * w * 4 + rx * 4;
        self.blend(d, &mut bgra[start..], w * 4, d.rect);
    }

    /// Blend into `buf`, which starts at frame pixel (`rect.0`, `rect.1`) with `stride`
    /// bytes per row and covers `rect`.
    fn blend(
        &self,
        d: &CursorDraw,
        buf: &mut [u8],
        stride: usize,
        rect: (usize, usize, usize, usize),
    ) {
        let Some(c) = &self.cache else { return };
        let (rx, ry, rw, rh) = rect;
        let pw = c.patch.width as i32;
        let ph = c.patch.height as i32;
        for y in 0..rh {
            let py = (ry + y) as i32 - d.origin.1;
            if py < 0 || py >= ph {
                continue;
            }
            for x in 0..rw {
                let px = (rx + x) as i32 - d.origin.0;
                if px < 0 || px >= pw {
                    continue;
                }
                let s = &c.patch.data[((py * pw + px) * 4) as usize..][..4];
                let a = s[3] as u32;
                if a == 0 {
                    continue;
                }
                let o = &mut buf[y * stride + x * 4..][..4];
                // s is RGBA, o is BGRA.
                for (di, si) in [(0usize, 2usize), (1, 1), (2, 0)] {
                    o[di] = ((s[si] as u32 * a + o[di] as u32 * (255 - a)) / 255) as u8;
                }
                o[3] = 255;
            }
        }
    }
}

/// Bounding box (x0, y0, x1, y1) of the pixels with alpha in an RGBA image.
fn alpha_bbox(img: &stinkshot_core::Rgba) -> Option<(i32, i32, i32, i32)> {
    let (w, h) = (img.width as i32, img.height as i32);
    let mut b: Option<(i32, i32, i32, i32)> = None;
    for y in 0..h {
        for x in 0..w {
            if img.data[((y * w + x) * 4 + 3) as usize] != 0 {
                b = Some(match b {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    b
}

/// The rect (x0, y0)-(x1, y1) clipped to a `w` x `h` frame and widened to even coordinates
/// (`w` and `h` are even); None when nothing is left.
fn even_rect(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    w: usize,
    h: usize,
) -> Option<(usize, usize, usize, usize)> {
    let x0 = x0.max(0) & !1;
    let y0 = y0.max(0) & !1;
    let x1 = (x1.min(w as i32) + 1) & !1;
    let y1 = (y1.min(h as i32) + 1) & !1;
    (x1 > x0 && y1 > y0).then(|| {
        (
            x0 as usize,
            y0 as usize,
            (x1 - x0) as usize,
            (y1 - y0) as usize,
        )
    })
}

/// Where a monitor's frames are copied: the shared BGRA stage, or an HDR monitor's FP16
/// staging texture.
struct CopyTarget<'a> {
    tex: &'a ID3D11Texture2D,
    dst: (u32, u32),
    /// The frame format this target expects.
    format: DXGI_FORMAT,
}

/// WGC pool format for a monitor: FP16 scRGB on HDR monitors (converted on the CPU with the
/// display's SDR white level), BGRA8 otherwise.
fn wgc_format(hdr: bool) -> DirectXPixelFormat {
    if hdr {
        DirectXPixelFormat::R16G16B16A16Float
    } else {
        DirectXPixelFormat::B8G8R8A8UIntNormalized
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_wgc(
    ctx: &ID3D11DeviceContext,
    target: &CopyTarget,
    winrt_device: Option<&IDirect3DDevice>,
    pool: &Direct3D11CaptureFramePool,
    size: &mut SizeInt32,
    closed: &AtomicBool,
    src: PxRect,
    stats: &mut PollStats,
) -> Result<bool> {
    if closed.load(Ordering::Relaxed) {
        return Err(anyhow::Error::new(DisplayLost));
    }
    let mut latest: Option<windows::Graphics::Capture::Direct3D11CaptureFrame> = None;
    let mut delivered = 0u32;
    while let Ok(frame) = pool.TryGetNextFrame() {
        delivered += 1;
        if let Some(old) = latest.replace(frame) {
            let _ = old.Close();
        }
    }
    let Some(frame) = latest else {
        return Ok(false);
    };
    stats.dropped += delivered.saturating_sub(1);
    unsafe {
        let content = frame.ContentSize().unwrap_or(*size);
        if content.Width != size.Width || content.Height != size.Height {
            log::info!(
                "monitor capture size changed to {}x{}",
                content.Width,
                content.Height
            );
            *size = content;
            let _ = frame.Close();
            if let Some(d) = winrt_device {
                let hdr = target.format == DXGI_FORMAT_R16G16B16A16_FLOAT;
                let _ = pool.Recreate(d, wgc_format(hdr), 3, content);
            }
            return Ok(false);
        }
        let surface = frame.Surface().context("frame surface")?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let tex: ID3D11Texture2D = access.GetInterface().context("frame texture")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        if desc.Format != target.format {
            // Queued before the pool switched format for an HDR change.
            let _ = frame.Close();
            return Ok(false);
        }
        copy_region(
            ctx,
            target.tex,
            &tex,
            src,
            target.dst,
            content.Width,
            content.Height,
        );
        let _ = frame.Close();
    }
    stats.new_frames += 1;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn poll_dup(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    target: &CopyTarget,
    output: &IDXGIOutput1,
    dup: &mut Option<IDXGIOutputDuplication>,
    bad_format: &mut u32,
    loss: &mut DupLoss,
    src: PxRect,
    stats: &mut PollStats,
) -> Result<bool> {
    let mut got = false;
    let hdr = target.format == DXGI_FORMAT_R16G16B16A16_FLOAT;
    if dup.is_none() {
        // Lost earlier (mode change, HDR toggle, UAC desktop): re-establish it quietly, a
        // few times a second rather than on every poll.
        let now = Instant::now();
        let since = *loss.since.get_or_insert(now);
        if now < loss.retry_at {
            return Ok(false);
        }
        loss.retry_at = now + DUP_RETRY_EVERY;
        // The mode or arrangement changed: the crop planned for this monitor is stale even
        // if the output can be duplicated again.
        if !monitor_unchanged(&loss.monitor, &enumerate_monitors()) {
            return Err(anyhow::Error::new(DisplayLost));
        }
        match duplicate_output(output, device, hdr) {
            Ok(d) => {
                *dup = Some(d);
                loss.since = None;
            }
            Err(e) => {
                let secure = dup_hresult(&e) == Some(E_ACCESSDENIED);
                if dup_loss_is_final(now.duration_since(since), secure) {
                    log::warn!("screen duplication did not come back: {e:#}");
                    return Err(anyhow::Error::new(DisplayLost));
                }
                return Ok(false);
            }
        }
    }
    let Some(d) = dup.as_ref() else {
        return Ok(false);
    };
    loop {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        let r = unsafe { d.AcquireNextFrame(0, &mut info, &mut res) };
        match r {
            Ok(()) => {
                // LastPresentTime 0: only the pointer changed, the desktop image did not (and
                // a new duplication's very first surface can be an uninitialized
                // placeholder), so there is nothing to copy.
                if info.LastPresentTime != 0
                    && let Some(res) = res
                    && let Ok(tex) = res.cast::<ID3D11Texture2D>()
                {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut desc) };
                    if desc.Format != target.format {
                        // Copying e.g. an HDR (FP16) surface into the BGRA8 stage fails
                        // silently and would record black (and an 8-bit frame of an HDR
                        // monitor is blown out).
                        *bad_format += 1;
                        let fatal = *bad_format > MAX_BAD_FORMAT_FRAMES;
                        unsafe {
                            let _ = d.ReleaseFrame();
                        }
                        if fatal {
                            bail!(
                                "the display is delivering {:?} frames (HDR or another format the fallback capture cannot record)",
                                desc.Format
                            );
                        }
                        continue;
                    }
                    *bad_format = 0;
                    copy_region(
                        ctx,
                        target.tex,
                        &tex,
                        src,
                        target.dst,
                        desc.Width as i32,
                        desc.Height as i32,
                    );
                    if got {
                        stats.dropped += 1;
                    }
                    got = true;
                }
                unsafe {
                    let _ = d.ReleaseFrame();
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => break,
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                *dup = None;
                break;
            }
            Err(e) => {
                return Err(device_lost_or(
                    device,
                    anyhow!("AcquireNextFrame failed: {e}"),
                ));
            }
        }
    }
    if got {
        stats.new_frames += 1;
    }
    Ok(got)
}

/// Attempts and pause for `duplicate_output_retrying`: duplication is briefly unavailable
/// while the desktop switches (UAC, lock screen, mode change) or another capture is still
/// letting go of the display.
const DUP_ATTEMPTS: u32 = 4;
const DUP_RETRY_PAUSE: Duration = Duration::from_millis(150);

/// `duplicate_output`, retried a few times for errors that are usually transient.
fn duplicate_output_retrying(
    output: &IDXGIOutput1,
    device: &ID3D11Device,
    hdr: bool,
) -> Result<IDXGIOutputDuplication> {
    let mut attempt = 1;
    loop {
        match duplicate_output(output, device, hdr) {
            Ok(d) => return Ok(d),
            Err(e) if attempt < DUP_ATTEMPTS && is_transient_dup_error(&e) => {
                log::debug!("duplication attempt {attempt} failed ({e:#}); retrying");
                attempt += 1;
                std::thread::sleep(DUP_RETRY_PAUSE);
            }
            Err(e) => return Err(e),
        }
    }
}

fn dup_hresult(e: &anyhow::Error) -> Option<windows::core::HRESULT> {
    e.chain()
        .find_map(|c| c.downcast_ref::<windows::core::Error>())
        .map(|w| w.code())
}

fn is_transient_dup_error(e: &anyhow::Error) -> bool {
    dup_hresult(e).is_some_and(|c| {
        c == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
            || c == DXGI_ERROR_SESSION_DISCONNECTED
            || c == E_ACCESSDENIED
            || c == E_INVALIDARG
    })
}

/// Why a `DuplicateOutput(1)` failed, by HRESULT.
fn explain_dup_error(code: windows::core::HRESULT) -> &'static str {
    if code == E_INVALIDARG {
        "this process already duplicates the display (another capture is still holding it)"
    } else if code == DXGI_ERROR_UNSUPPORTED {
        "Desktop Duplication does not support this display mode or a DPI-unaware caller"
    } else if code == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE {
        "too many applications are duplicating the display right now"
    } else if code == E_ACCESSDENIED {
        "the secure desktop (UAC or lock screen) is showing"
    } else if code == DXGI_ERROR_SESSION_DISCONNECTED {
        "the session is disconnected (remote desktop)"
    } else {
        "Desktop Duplication is unavailable"
    }
}

/// Duplicate `output` as BGRA8, or as FP16 scRGB for an HDR output (an 8-bit duplication of
/// an HDR output is clipped without the SDR white scaling, so it looks blown out), and refuse
/// rotated outputs (the duplicated surface is unrotated, so the crop would be wrong; WGC
/// handles those).
///
/// Runs Per-Monitor-V2 DPI aware: `DuplicateOutput1` returns `DXGI_ERROR_UNSUPPORTED` to a
/// DPI-unaware caller on a display scaled above 100% (test binaries have no manifest).
fn duplicate_output(
    output: &IDXGIOutput1,
    device: &ID3D11Device,
    hdr: bool,
) -> Result<IDXGIOutputDuplication> {
    let _dpi = dpi::ThreadPerMonitorAware::new();
    let explain = |e: windows::core::Error, what: &str| {
        let why = explain_dup_error(e.code());
        anyhow::Error::new(e).context(format!("{what}: {why}"))
    };
    unsafe {
        let dup = if hdr {
            output
                .cast::<IDXGIOutput5>()
                .and_then(|o5| o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT]))
                .map_err(|e| explain(e, "DuplicateOutput1(FP16) for an HDR display"))?
        } else {
            match output
                .cast::<IDXGIOutput5>()
                .and_then(|o5| o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]))
            {
                Ok(d) => d,
                Err(_) => output
                    .DuplicateOutput(device)
                    .map_err(|e| explain(e, "DuplicateOutput"))?,
            }
        };
        let rot = dup.GetDesc().Rotation;
        if rot != DXGI_MODE_ROTATION_IDENTITY && rot != DXGI_MODE_ROTATION_UNSPECIFIED {
            bail!("the display is rotated ({rot:?}), which the fallback capture does not support");
        }
        Ok(dup)
    }
}

/// GDI help for one duplicated monitor.
///
/// - Seed: Desktop Duplication delivers nothing until the screen changes, so a static
///   desktop would record no frames at all; after `GDI_SEED_AFTER` without a frame the
///   monitor is filled from GDI (which returns correct SDR colors on HDR displays too).
/// - Fallback: a duplication can also stay silent while the screen does change (measured
///   Nov 7 2026 with the displays idle-off: DWM stops feeding duplications, GDI still sees
///   windows repaint). After `DUP_SILENT_AFTER` of silence a GDI grab is taken every
///   `GDI_PROBE_EVERY`. The first grab of a silent period is written to the stage (the
///   screen may have changed after the duplication's last frame), and later grabs are
///   compared in full with the previous one; when they differ the monitor is captured with
///   GDI at the frame rate, every grab written, until the duplication delivers again.
struct GdiWatch {
    created: Instant,
    last_dup: Instant,
    next_probe: Instant,
    /// The last GDI grab, which is also what the stage shows for this monitor (every grab
    /// that is kept here was written). None after a duplication frame.
    prev: Option<Vec<u8>>,
    active: bool,
    last_grab: Instant,
    /// After a failed grab no new attempt before this (secure desktop, mode change).
    retry_at: Instant,
    /// A failure streak is in progress (logged once).
    failing: bool,
    /// Pictures taken from the duplication / from GDI (logged when the capture ends).
    dup_frames: u64,
    gdi_frames: u64,
}

impl GdiWatch {
    fn new() -> GdiWatch {
        let now = Instant::now();
        GdiWatch {
            created: now,
            last_dup: now,
            next_probe: now,
            prev: None,
            active: false,
            last_grab: now,
            retry_at: now,
            failing: false,
            dup_frames: 0,
            gdi_frames: 0,
        }
    }
}

/// Runs the seed / fallback logic for `m` after a duplication poll. True when the stage
/// received a new picture from GDI.
fn gdi_fallback(
    m: &mut MonCap,
    got: bool,
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    canvas: &ID3D11Texture2D,
    interval: Duration,
) -> bool {
    let now = Instant::now();
    let g = &mut m.gdi;
    if got {
        g.dup_frames += 1;
        g.last_dup = now;
        g.prev = None;
        if g.active {
            g.active = false;
            log::info!(
                "{}: duplication frames again; GDI fallback off",
                m.color.device
            );
        }
        return false;
    }
    let grab_now = if now < g.retry_at {
        false
    } else if !m.got_frame {
        now.duration_since(g.created) >= GDI_SEED_AFTER && now >= g.next_probe
    } else if g.active {
        // The video loop wakes about once per frame deadline; a full interval would miss
        // every other one to timer jitter.
        now.duration_since(g.last_grab) >= interval / 2
    } else {
        now.duration_since(g.last_dup) >= DUP_SILENT_AFTER && now >= g.next_probe
    };
    if !grab_now {
        return false;
    }
    let rect = PxRect::new(
        m.mon_origin.0 + m.src.x,
        m.mon_origin.1 + m.src.y,
        m.src.w,
        m.src.h,
    );
    g.last_grab = now;
    g.next_probe = now + GDI_PROBE_EVERY;
    let failure = match capture::capture_rect(rect, false) {
        Ok(i) if i.width == rect.w as u32 && i.height == rect.h as u32 => Ok(i),
        Ok(i) => Err(format!("got {}x{}", i.width, i.height)),
        Err(e) => Err(format!("failed: {e:#}")),
    };
    let img = match failure {
        Ok(i) => {
            if g.failing {
                g.failing = false;
                log::info!("GDI grab of {} works again", m.color.device);
            }
            i
        }
        Err(why) => {
            // Back off and log once per streak, not on every poll.
            g.retry_at = now + GDI_PROBE_EVERY;
            if !g.failing {
                g.failing = true;
                log::warn!(
                    "GDI grab of {} {why}; retrying every {} ms",
                    m.color.device,
                    GDI_PROBE_EVERY.as_millis()
                );
            }
            return false;
        }
    };
    let step = gdi_step(m.got_frame, g.active, g.prev.as_deref(), &img.data);
    match step {
        GdiStep::Skip => return false,
        GdiStep::Write => {
            if !m.got_frame {
                log::debug!(
                    "{} delivered no duplication frame yet (static screen); seeded from GDI",
                    m.color.device
                );
            }
        }
        GdiStep::Activate => {
            g.active = true;
            log::info!(
                "{}: duplication silent while the screen changes; capturing with GDI",
                m.color.device
            );
        }
    }
    let dst = m.dst;
    let written = upload_of(device, m).and_then(|up| write_rgba(ctx, up, canvas, dst, &img));
    let g = &mut m.gdi;
    if let Err(e) = written {
        log::warn!("GDI grab of {}: {e:#}", m.color.device);
        // The canvas may not show this grab: compare the next one against nothing.
        g.prev = None;
        return false;
    }
    g.prev = Some(img.data);
    g.gdi_frames += 1;
    m.got_frame = true;
    m.fresh = true;
    true
}

/// Write an RGBA image into the canvas at `dst` (through the monitor's upload texture).
fn write_rgba(
    ctx: &ID3D11DeviceContext,
    upload: &ID3D11Texture2D,
    canvas: &ID3D11Texture2D,
    dst: (u32, u32),
    img: &stinkshot_core::Rgba,
) -> Result<()> {
    let (w, h) = (img.width as usize, img.height as usize);
    unsafe {
        let mut to = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(upload, 0, D3D11_MAP_WRITE, 0, Some(&mut to))
            .context("Map(upload for GDI)")?;
        let tp = to.RowPitch as usize;
        for y in 0..h {
            let row = std::slice::from_raw_parts_mut((to.pData as *mut u8).add(y * tp), w * 4);
            rgba_row_to_bgra(&img.data[y * w * 4..(y + 1) * w * 4], row);
        }
        ctx.Unmap(upload, 0);
        copy_upload(ctx, canvas, upload, dst, w as u32, h as u32);
    }
    Ok(())
}

/// Copy one row of RGBA pixels into BGRA (opaque).
fn rgba_row_to_bgra(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = 255;
    }
}

fn copy_region(
    ctx: &ID3D11DeviceContext,
    stage: &ID3D11Texture2D,
    tex: &ID3D11Texture2D,
    src: PxRect,
    dst: (u32, u32),
    tex_w: i32,
    tex_h: i32,
) {
    let b = D3D11_BOX {
        left: src.x as u32,
        top: src.y as u32,
        front: 0,
        right: (src.x + src.w).min(tex_w) as u32,
        bottom: (src.y + src.h).min(tex_h) as u32,
        back: 1,
    };
    if b.right > b.left && b.bottom > b.top {
        unsafe { ctx.CopySubresourceRegion(stage, 0, dst.0, dst.1, 0, tex, 0, Some(&b)) };
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        for m in &self.mons {
            match &m.backend {
                Backend::Wgc { session, pool, .. } => {
                    let _ = session.Close();
                    let _ = pool.Close();
                }
                Backend::Dup { .. } => log::info!(
                    "{}: {} pictures from the duplication, {} from GDI",
                    m.color.device,
                    m.gdi.dup_frames,
                    m.gdi.gdi_frames
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(device: &ID3D11Device, w: u32, h: u32, staging: bool) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: 0,
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }.unwrap();
        t.unwrap()
    }

    /// GPU -> CPU read-back of a 4K frame: map right after the copy (old) against mapping
    /// the copy made one frame earlier. Offscreen textures only (no screen capture).
    /// `cargo test -p stinkshot-record --release --lib bench_readback -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; prints timings"]
    fn bench_readback() {
        let (w, h) = (3840u32, 2160u32);
        let mut device = None;
        let mut ctx = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .unwrap();
        }
        let (device, ctx) = (device.unwrap(), ctx.unwrap());
        let frame = texture(&device, w, h, false);
        let canvas = texture(&device, w, h, false);
        let st = [texture(&device, w, h, true), texture(&device, w, h, true)];
        let touch = |t: &ID3D11Texture2D| unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(t, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let p = m.pData as *const u8;
            let mut sum = 0u64;
            for y in 0..h as usize {
                sum += *p.add(y * m.RowPitch as usize) as u64;
            }
            ctx.Unmap(t, 0);
            sum
        };
        let mut sync = Vec::new();
        let mut piped = Vec::new();
        for i in 0..120 {
            let t = Instant::now();
            unsafe {
                ctx.CopyResource(&canvas, &frame);
                ctx.CopyResource(&st[0], &canvas);
            }
            std::hint::black_box(touch(&st[0]));
            sync.push(t.elapsed().as_secs_f64() * 1000.0);
            std::thread::sleep(Duration::from_millis(8));
            let t = Instant::now();
            unsafe {
                ctx.CopyResource(&canvas, &frame);
                ctx.CopyResource(&st[i % 2], &canvas);
                ctx.Flush();
            }
            if i > 0 {
                std::hint::black_box(touch(&st[(i + 1) % 2]));
            }
            piped.push(t.elapsed().as_secs_f64() * 1000.0);
            std::thread::sleep(Duration::from_millis(8));
        }
        for v in [&mut sync, &mut piped] {
            v.sort_by(|a, b| a.total_cmp(b));
        }
        println!(
            "4K read-back: copy+map same texture median {:.2} ms (p90 {:.2}); \
             map the previous copy median {:.2} ms (p90 {:.2})",
            sync[60], sync[108], piped[60], piped[108]
        );
    }
}
