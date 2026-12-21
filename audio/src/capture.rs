use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

use crate::convert::{Converter, Format, Sample};

const POLL: Duration = Duration::from_millis(5);
const DEVICE_CHECK: Duration = Duration::from_millis(500);
/// Packets (10 ms each) kept when the reader falls behind.
const KEEP: usize = 10;

type OnPacket = Box<dyn FnMut(Vec<u8>) + Send>;

/// Captures what the default speakers play and hands it out as PCM packets.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioCapture {
    pub fn start(on_packet: Box<dyn FnMut(Vec<u8>) + Send>) -> Result<AudioCapture, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let thread = {
            let stop = stop.clone();
            thread::Builder::new()
                .name("lidlink-audio".into())
                .spawn(move || worker(&stop, on_packet, tx))
                .map_err(|e| e.to_string())?
        };
        match rx.recv() {
            Ok(Ok(())) => Ok(AudioCapture { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("audio thread ended before it started".into()),
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn worker(stop: &AtomicBool, mut on_packet: OnPacket, ready: mpsc::Sender<Result<(), String>>) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if com.is_err() {
        let _ = ready.send(Err(format!("CoInitializeEx: {com:?}")));
        return;
    }
    let mut ready = Some(ready);
    let mut failures = 0u32;
    while !stop.load(Ordering::Relaxed) {
        match Session::open() {
            Ok(session) => {
                if let Some(r) = ready.take() {
                    let _ = r.send(Ok(()));
                }
                failures = 0;
                if let Err(e) = session.run(stop, &mut on_packet) {
                    eprintln!("lidlink-audio: capture stopped: {e}");
                }
            }
            Err(e) => {
                if let Some(r) = ready.take() {
                    let _ = r.send(Err(e));
                    break;
                }
                failures += 1;
                if failures <= 3 {
                    eprintln!("lidlink-audio: cannot capture ({failures}): {e}");
                }
            }
        }
        pause(stop, Duration::from_secs(1));
    }
    unsafe { CoUninitialize() };
}

fn pause(stop: &AtomicBool, total: Duration) {
    let end = Instant::now() + total;
    while !stop.load(Ordering::Relaxed) && Instant::now() < end {
        thread::sleep(Duration::from_millis(50));
    }
}

fn default_id(enumerator: &IMMDeviceEnumerator) -> windows::core::Result<String> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = device.GetId()?;
        let text = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const _));
        Ok(text)
    }
}

fn mix_format(wf: *const WAVEFORMATEX) -> Result<Format, String> {
    let (tag, channels, rate, bits) = unsafe {
        let wf = wf.read_unaligned();
        (wf.wFormatTag, wf.nChannels as usize, wf.nSamplesPerSec, wf.wBitsPerSample)
    };
    let kind = if tag == 0xFFFE {
        unsafe { (wf as *const WAVEFORMATEXTENSIBLE).read_unaligned().SubFormat.data1 }
    } else {
        tag as u32
    };
    let sample = match (kind, bits) {
        (3, 32) => Sample::Float32,
        (1, 16) => Sample::Int16,
        (1, 24) => Sample::Int24,
        (1, 32) => Sample::Int32,
        _ => return Err(format!("unsupported mix format: tag {kind}, {bits} bits")),
    };
    if channels == 0 || rate == 0 {
        return Err("empty mix format".into());
    }
    Ok(Format { rate, channels, sample })
}

struct Session {
    enumerator: IMMDeviceEnumerator,
    id: String,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: Format,
}

impl Session {
    fn open() -> Result<Session, String> {
        let e = |what: &'static str| move |err: windows::core::Error| format!("{what}: {err}");
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e("MMDeviceEnumerator"))?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).map_err(e("default render device"))?;
            let id = default_id(&enumerator).map_err(e("device id"))?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(e("IAudioClient"))?;
            let wf = client.GetMixFormat().map_err(e("GetMixFormat"))?;
            let format = mix_format(wf);
            let init = format.as_ref().ok().map(|_| {
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, wf, None)
            });
            CoTaskMemFree(Some(wf as *const _));
            let format = format?;
            if let Some(Err(err)) = init {
                return Err(format!("Initialize: {err}"));
            }
            let capture: IAudioCaptureClient = client.GetService().map_err(e("IAudioCaptureClient"))?;
            eprintln!("lidlink-audio: capturing {format:?}");
            Ok(Session { enumerator, id, client, capture, format })
        }
    }

    /// Runs until `stop` is set or the default device changes (`Ok`), or the device fails (`Err`).
    fn run(self, stop: &AtomicBool, on_packet: &mut OnPacket) -> Result<(), String> {
        let mut converter = Converter::new(self.format);
        let bpf = self.format.bytes_per_frame();
        unsafe { self.client.Start() }.map_err(|e| format!("Start: {e}"))?;
        let mut last_check = Instant::now();
        let result = loop {
            if stop.load(Ordering::Relaxed) {
                break Ok(());
            }
            if let Err(e) = self.drain(&mut converter, bpf) {
                break Err(e);
            }
            for packet in converter.take(KEEP) {
                on_packet(packet);
            }
            if last_check.elapsed() >= DEVICE_CHECK {
                last_check = Instant::now();
                if default_id(&self.enumerator).map(|id| id != self.id).unwrap_or(true) {
                    break Ok(());
                }
            }
            thread::sleep(POLL);
        };
        unsafe { self.client.Stop() }.ok();
        result
    }

    fn drain(&self, converter: &mut Converter, bpf: usize) -> Result<(), String> {
        unsafe {
            while self.capture.GetNextPacketSize().map_err(|e| format!("GetNextPacketSize: {e}"))? > 0 {
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).map_err(|e| format!("GetBuffer: {e}"))?;
                let n = frames as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    converter.push(None, n);
                } else {
                    converter.push(Some(std::slice::from_raw_parts(data, n * bpf)), n);
                }
                self.capture.ReleaseBuffer(frames).map_err(|e| format!("ReleaseBuffer: {e}"))?;
            }
        }
        Ok(())
    }
}
