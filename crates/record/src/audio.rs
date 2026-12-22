//! WASAPI capture (system loopback and microphone) feeding `SourceQueue`s with 48 kHz
//! stereo float.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::GUID;

use crate::dsp::{OUT_RATE, Resampler, SampleFormat, SourceQueue, decode_to_stereo};
use crate::mf::{AudioPriority, ComGuard};
pub use crate::portable::audio::*;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

struct Format {
    rate: u32,
    channels: usize,
    sample: SampleFormat,
}

unsafe fn parse_format(p: *const WAVEFORMATEX) -> Result<Format> {
    unsafe {
        let wf = std::ptr::read_unaligned(p);
        let tag = wf.wFormatTag;
        let bits = wf.wBitsPerSample;
        let mut kind = tag as u32; // 1 = PCM, 3 = float
        if tag == 0xFFFE && wf.cbSize >= 22 {
            // WAVEFORMATEXTENSIBLE: SubFormat GUID follows 8 more bytes after the header
            let sub = std::ptr::read_unaligned(
                (p as *const u8).add(std::mem::size_of::<WAVEFORMATEX>() + 6) as *const GUID,
            );
            kind = sub.data1;
        }
        let sample = match (kind, bits) {
            (3, 32) => SampleFormat::F32,
            (1, 16) => SampleFormat::I16,
            (1, 24) => SampleFormat::I24,
            (1, 32) => SampleFormat::I32,
            _ => return Err(anyhow!("unsupported audio format tag {kind} / {bits} bits")),
        };
        Ok(Format {
            rate: wf.nSamplesPerSec,
            channels: wf.nChannels as usize,
            sample,
        })
    }
}

fn device_name(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let v = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let s = v.to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Friendly names of active capture endpoints.
pub fn list_capture_devices() -> Vec<String> {
    let _com = ComGuard::new();
    let mut out = Vec::new();
    unsafe {
        let Ok(en) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return out;
        };
        let Ok(coll) = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
            return out;
        };
        let n = coll.GetCount().unwrap_or(0);
        for i in 0..n {
            if let Ok(d) = coll.Item(i)
                && let Some(name) = device_name(&d)
            {
                out.push(name);
            }
        }
    }
    out
}

/// The endpoint's id, which names it while it exists (the friendly name need not be unique).
pub fn device_id(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let p = dev.GetId().ok()?;
        let id = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        id
    }
}

/// Id of the device Windows plays on now.
pub fn default_output_id(en: &IMMDeviceEnumerator) -> Option<String> {
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
    device_id(&dev)
}

/// The device to record `source` from now, and whether it stands in for a named microphone
/// that is not there.
fn pick_device(en: &IMMDeviceEnumerator, source: &Source) -> Result<(IMMDevice, bool)> {
    unsafe {
        let default_mic = || {
            en.GetDefaultAudioEndpoint(eCapture, eConsole)
                .context("no default microphone")
        };
        match source {
            Source::Loopback => en
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("no default playback device")
                .map(|d| (d, false)),
            Source::Microphone(None) => Ok((default_mic()?, false)),
            Source::Microphone(Some(name)) => {
                let coll = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
                for i in 0..coll.GetCount()? {
                    let d = coll.Item(i)?;
                    if device_name(&d).as_deref() == Some(name.as_str()) {
                        return Ok((d, false));
                    }
                }
                Ok((default_mic()?, true))
            }
        }
    }
}

/// Start a capture thread. Returns after the device is initialised (or failed to). `lost` is
/// set while the source has no device to record from.
pub fn spawn(
    source: Source,
    queue: Arc<Mutex<SourceQueue>>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
) -> Result<JoinHandle<()>> {
    let (tx, rx) = mpsc::channel::<Result<()>>();
    let handle = std::thread::Builder::new()
        .name(format!("record-audio-{source:?}"))
        .spawn(move || {
            let _com = ComGuard::new();
            let _priority = AudioPriority::new();
            run(&source, &queue, &stop, &lost, &tx);
        })
        .context("spawn audio thread")?;
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(e)
        }
        // The thread ends by itself when the device opens after all (nobody listens).
        Err(_) => Err(anyhow!("audio device initialisation timed out")),
    }
}

/// How often a lost audio device is looked for again.
const REOPEN_EVERY: Duration = Duration::from_millis(500);
/// How often to check that Windows still plays on (or records from) the stream's device.
const CHECK_DEVICE_EVERY: Duration = Duration::from_secs(1);

/// A started capture stream.
struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    fmt: Format,
    devices: IMMDeviceEnumerator,
    id: Option<String>,
    stand_in: bool,
}

impl Stream {
    /// Whether `source` is another device by now: the default was changed (headphones
    /// plugged in), or the chosen microphone is back. The stream of the old device goes on
    /// without an error, but silent.
    fn moved(&self, source: &Source) -> bool {
        if matches!(source, Source::Microphone(Some(_))) && !self.stand_in {
            return false;
        }
        let now = pick_device(&self.devices, source).ok();
        let id = now.and_then(|(d, _)| device_id(&d));
        id.is_some() && self.id.is_some() && id != self.id
    }
}

fn open(source: &Source) -> Result<Stream> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .context("MMDeviceEnumerator")?;
        let (dev, stand_in) = pick_device(&devices, source)?;
        if stand_in {
            log::warn!("{source:?} not found, using the default device");
        }
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
        let mix = client.GetMixFormat().context("GetMixFormat")?;
        let fmt = parse_format(mix);
        let flags = if matches!(source, Source::Loopback) {
            AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, mix, None);
        CoTaskMemFree(Some(mix as *const _));
        let fmt = fmt?;
        init.context("IAudioClient::Initialize")?;
        let capture: IAudioCaptureClient = client.GetService().context("IAudioCaptureClient")?;
        client.Start().context("IAudioClient::Start")?;
        log::info!(
            "audio capture {source:?}: {} Hz, {} ch, {:?}",
            fmt.rate,
            fmt.channels,
            fmt.sample
        );
        Ok(Stream {
            client,
            capture,
            fmt,
            devices,
            id: device_id(&dev),
            stand_in,
        })
    }
}

/// Why `pump` returned.
enum End {
    Stopped,
    Moved,
}

/// Capture until `stop`. Failing to open the device at the start is an error (reported
/// through `ready`); once capture has begun, losing the device (unplugged, disabled) is
/// not: that source goes silent and the device is looked for again, so the recording goes
/// on. A new default device is switched to.
fn run(
    source: &Source,
    queue: &Mutex<SourceQueue>,
    stop: &AtomicBool,
    lost: &AtomicBool,
    ready: &mpsc::Sender<Result<()>>,
) {
    let mut stream = match open(source) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    loop {
        match pump(&stream, source, queue, stop) {
            Ok(End::Stopped) => return,
            Ok(End::Moved) => log::info!("audio capture {source:?}: changing the device"),
            Err(e) => log::warn!("audio capture {source:?} lost its device: {e:#}"),
        }
        drop(stream);
        stream = loop {
            match open(source) {
                Ok(s) => break s,
                Err(e) => log::debug!("audio capture {source:?} unavailable: {e:#}"),
            }
            lost.store(true, Ordering::Relaxed);
            std::thread::sleep(REOPEN_EVERY);
            if stop.load(Ordering::Relaxed) {
                return;
            }
        };
        lost.store(false, Ordering::Relaxed);
    }
}

fn pump(
    stream: &Stream,
    source: &Source,
    queue: &Mutex<SourceQueue>,
    stop: &AtomicBool,
) -> Result<End> {
    let Stream {
        client,
        capture,
        fmt,
        ..
    } = stream;
    let mut checked = Instant::now();
    unsafe {
        let mut resampler = Resampler::new(fmt.rate, OUT_RATE);
        let frame_bytes = fmt.sample.bytes() * fmt.channels;
        let mut stereo = Vec::<f32>::new();
        let mut resampled = Vec::<f32>::new();
        let silent_flag = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;
        while !stop.load(Ordering::Relaxed) {
            if checked.elapsed() >= CHECK_DEVICE_EVERY {
                checked = Instant::now();
                if stream.moved(source) {
                    let _ = client.Stop();
                    return Ok(End::Moved);
                }
            }
            let mut got_any = false;
            loop {
                let pending = capture.GetNextPacketSize().context("GetNextPacketSize")?;
                if pending == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .context("GetBuffer")?;
                stereo.clear();
                if frames > 0 {
                    if flags & silent_flag != 0 || data.is_null() {
                        stereo.resize(frames as usize * 2, 0.0);
                    } else {
                        let bytes = std::slice::from_raw_parts(data, frames as usize * frame_bytes);
                        decode_to_stereo(bytes, fmt.sample, fmt.channels, &mut stereo);
                    }
                }
                capture.ReleaseBuffer(frames).context("ReleaseBuffer")?;
                if !stereo.is_empty() {
                    resampled.clear();
                    resampler.process(&stereo, &mut resampled);
                    if let Ok(mut q) = queue.lock() {
                        q.push(&resampled);
                    }
                    got_any = true;
                }
            }
            if !got_any {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let _ = client.Stop();
    }
    Ok(End::Stopped)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the default playback device's loopback for a moment (nothing is kept). Passes
    /// without a device too, as on CI.
    #[test]
    fn loopback_opens_stays_and_stops() {
        let queue = Arc::new(Mutex::new(SourceQueue::default()));
        let (stop, lost) = (Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
        let handle = match spawn(Source::Loopback, queue, stop.clone(), lost.clone()) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("no loopback here: {e:#}");
                return;
            }
        };
        // Long enough for one look at the default device.
        std::thread::sleep(CHECK_DEVICE_EVERY + Duration::from_millis(200));
        assert!(!handle.is_finished());
        assert!(!lost.load(Ordering::Relaxed));
        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn a_stream_on_the_default_device_has_not_moved() {
        let _com = ComGuard::new();
        let Ok(s) = open(&Source::Loopback) else {
            eprintln!("no loopback here");
            return;
        };
        assert!(s.id.is_some());
        assert!(!s.moved(&Source::Loopback));
        let elsewhere = Stream {
            id: Some("another device".into()),
            ..s
        };
        assert!(elsewhere.moved(&Source::Loopback));
        // A microphone chosen by name is kept as long as it works.
        let named = Source::Microphone(Some("no such microphone".into()));
        assert!(!elsewhere.moved(&named));
    }
}
