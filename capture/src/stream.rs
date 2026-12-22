use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::*},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle, ThreadId},
    time::{Duration, Instant},
};

use lidlink_core::wire::VideoPacket;
use windows::Win32::{
    Media::{timeBeginPeriod, timeEndPeriod},
    System::{
        Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
        Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL},
    },
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};

use crate::{
    encoder::{candidates, log, Counters, Encoder, Frame, Link, Params, Sink},
    gpu::{Acquired, Capture},
};

/// How long the stream waits for a new desktop image when nothing is due, so control calls are noticed.
const KEY_RETRY: Duration = Duration::from_millis(300);
const IDLE_WAIT_MS: u32 = 16;
const RETRY_FOR: Duration = Duration::from_secs(5);
/// An encoder that took textures but gave nothing back for this long gets frames through system memory instead.
const SILENT_FOR: Duration = Duration::from_secs(2);
/// How late a frame may go out without moving the ones after it.
const SLACK: Duration = Duration::from_millis(2);

/// Counters since the stream started; times are sums over `packets`.
#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub submitted: u64,
    pub skipped: u64,
    pub packets: u64,
    pub bytes: u64,
    pub keyframes: u64,
    pub latency_us: u64,
    pub encode_us: u64,
    /// Its name, and whether it takes frames as textures or through system memory.
    pub encoder: String,
    pub hevc: bool,
    pub size: (u32, u32),
}

struct Ctl {
    display: u32,
    stop: AtomicBool,
    link: Arc<Link>,
    counters: Arc<Counters>,
    sink: Arc<Sink>,
    on_stopped: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    bitrate: AtomicU32,
    config: Mutex<(u32, u32)>,
    config_changed: AtomicBool,
    texture_ok: AtomicBool,
    info: Mutex<(String, bool, (u32, u32))>,
    start: Instant,
}

pub struct VideoStream {
    ctl: Arc<Ctl>,
    thread: Mutex<Option<(JoinHandle<()>, ThreadId)>>,
}

impl VideoStream {
    pub fn start(
        display: u32,
        max_width: u32,
        fps: u32,
        bitrate: u32,
        on_packet: Box<dyn FnMut(VideoPacket) -> bool + Send>,
        on_stopped: Box<dyn FnOnce() + Send>,
    ) -> Result<VideoStream, String> {
        let ctl = Arc::new(Ctl {
            display,
            stop: AtomicBool::new(false),
            link: Arc::new(Link::default()),
            counters: Arc::new(Counters::default()),
            sink: Arc::new(Mutex::new(on_packet)),
            on_stopped: Mutex::new(Some(on_stopped)),
            bitrate: AtomicU32::new(bitrate),
            config: Mutex::new((max_width, fps.clamp(1, 240))),
            config_changed: AtomicBool::new(false),
            texture_ok: AtomicBool::new(true),
            info: Mutex::new((String::new(), false, (0, 0))),
            start: Instant::now(),
        });
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let worker = ctl.clone();
        let handle = thread::Builder::new()
            .name("lidlink-capture".into())
            .spawn(move || run(worker, ready_tx))
            .map_err(|e| e.to_string())?;
        let id = handle.thread().id();
        let stream = VideoStream { ctl, thread: Mutex::new(Some((handle, id))) };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(stream),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("capture thread ended".into()),
        }
    }

    pub fn request_keyframe(&self) {
        self.ctl.link.key.store(true, Release);
        self.ctl.link.want.store(true, Release);
    }

    pub fn set_bitrate(&self, bits: u32) {
        self.ctl.bitrate.store(bits, Release);
    }

    pub fn update(&self, max_width: u32, fps: u32) {
        let mut config = self.ctl.config.lock().unwrap_or_else(|e| e.into_inner());
        let new = (max_width, fps.clamp(1, 240));
        if *config != new {
            *config = new;
            self.ctl.config_changed.store(true, Release);
        }
    }

    pub fn stop(&self) {
        self.ctl.stop.store(true, Release);
        let handle = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((handle, id)) = handle {
            if thread::current().id() != id {
                let _ = handle.join();
            }
        }
    }

    pub fn stats(&self) -> StreamStats {
        let c = &self.ctl.counters;
        let (encoder, hevc, size) = self.ctl.info.lock().unwrap_or_else(|e| e.into_inner()).clone();
        StreamStats {
            submitted: c.submitted.load(Relaxed),
            skipped: c.skipped.load(Relaxed),
            packets: c.packets.load(Relaxed),
            bytes: c.bytes.load(Relaxed),
            keyframes: c.keyframes.load(Relaxed),
            latency_us: c.latency_us.load(Relaxed),
            encode_us: c.encode_us.load(Relaxed),
            encoder,
            hevc,
            size,
        }
    }
}

impl Drop for VideoStream {
    fn drop(&mut self) {
        self.stop();
    }
}

enum End {
    Stop,
    Restart,
    Lost(String),
}

fn run(ctl: Arc<Ctl>, ready: mpsc::SyncSender<Result<(), String>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        timeBeginPeriod(1);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let mut ready = Some(ready);
    let mut failing_since: Option<Instant> = None;
    let mut ran = Duration::ZERO;
    while !ctl.stop.load(Acquire) {
        let end = match Session::open(&ctl) {
            Ok(mut session) => {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Ok(()));
                }
                failing_since = None;
                let opened = Instant::now();
                let end = session.run(&ctl);
                ran = opened.elapsed();
                end
            }
            Err(e) => {
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Err(e));
                    break;
                }
                End::Lost(e)
            }
        };
        match end {
            End::Stop => break,
            End::Restart => {}
            End::Lost(reason) => {
                log(format!("capture lost: {reason}"));
                // Switching to the lock screen or an elevation prompt loses a running capture once: be back at once.
                let pause = if std::mem::take(&mut ran) > Duration::from_secs(1) { 20 } else { 250 };
                let since = *failing_since.get_or_insert_with(Instant::now);
                if since.elapsed() > RETRY_FOR {
                    if !ctl.stop.load(Acquire) {
                        if let Some(f) = ctl.on_stopped.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            f();
                        }
                    }
                    break;
                }
                sleep_unless_stopped(&ctl, Duration::from_millis(pause));
            }
        }
    }
    unsafe {
        timeEndPeriod(1);
        let _ = MFShutdown();
        CoUninitialize();
    }
}

fn sleep_unless_stopped(ctl: &Ctl, total: Duration) {
    let end = Instant::now() + total;
    while !ctl.stop.load(Acquire) && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
}

struct Session {
    capture: Capture,
    encoder: Encoder,
    config: (u32, u32),
    last_time: i64,
}

impl Session {
    fn open(ctl: &Arc<Ctl>) -> Result<Session, String> {
        let config = *ctl.config.lock().unwrap_or_else(|e| e.into_inner());
        ctl.config_changed.store(false, Release);
        if crate::desktop::following() {
            crate::desktop::attach_input_desktop();
        }
        let capture = Capture::open(ctl.display, config.0, config.1, ctl.texture_ok.load(Acquire))?;
        let params = Params { width: capture.target.0, height: capture.target.1, fps: config.1, bitrate: ctl.bitrate.load(Acquire) };
        let software_only = capture.cpu_convert();
        let want_texture = capture.takes_textures();
        let mut errors = Vec::new();
        for kind in candidates(software_only) {
            match Encoder::open(kind, &params, &capture.device, capture.luid, want_texture, ctl.link.clone(), ctl.counters.clone(), ctl.sink.clone()) {
                // Better the hardware encoder through system memory than the software one.
                Ok(encoder) if want_texture && !encoder.texture_input => break,
                Ok(encoder) => {
                    log(format!("using {} ({:?}) {}x{}", encoder.name, encoder.kind, params.width, params.height));
                    let name = format!("{}, {}", encoder.name, if encoder.texture_input { "from textures" } else { "through memory" });
                    *ctl.info.lock().unwrap_or_else(|e| e.into_inner()) = (name, encoder.kind.hevc, capture.target);
                    ctl.link.key.store(true, Release);
                    ctl.link.want.store(true, Release);
                    ctl.link.discard.store(true, Release);
                    ctl.link.failed.store(false, Release);
                    return Ok(Session { capture, encoder, config, last_time: -1 });
                }
                Err(e) => errors.push(format!("{kind:?}: {e}")),
            }
        }
        if want_texture {
            log(format!("no encoder takes textures: {}", errors.join("; ")));
            ctl.texture_ok.store(false, Release);
            drop(capture);
            return Self::open(ctl);
        }
        Err(format!("no encoder: {}", errors.join("; ")))
    }

    fn run(&mut self, ctl: &Arc<Ctl>) -> End {
        let interval = Duration::from_micros(1_000_000 / self.config.1 as u64);
        let mut dirty = false;
        let mut last_submit: Option<Instant> = None;
        let mut captured = Instant::now();
        let mut bitrate = ctl.bitrate.load(Acquire);
        let bench = std::env::var_os("LIDLINK_BENCH").is_some();
        let mut forced = Instant::now();
        let before = ctl.counters.outputs.load(Relaxed);
        let mut first_submit: Option<Instant> = None;
        loop {
            if ctl.stop.load(Acquire) {
                return End::Stop;
            }
            if ctl.config_changed.load(Acquire) {
                return End::Restart;
            }
            if ctl.link.failed.load(Acquire) {
                ctl.texture_ok.store(false, Release);
                return End::Lost("encoder failed".into());
            }
            if self.encoder.texture_input
                && first_submit.is_some_and(|t| t.elapsed() > SILENT_FOR)
                && ctl.counters.outputs.load(Relaxed) == before
            {
                ctl.texture_ok.store(false, Release);
                return End::Lost("no output from textures".into());
            }
            let wanted = ctl.bitrate.load(Acquire);
            if wanted != bitrate {
                bitrate = wanted;
                self.encoder.set_bitrate(bitrate);
            }

            // A forced keyframe can be lost (encoder ignored it, or its parameter sets were missing): ask again.
            if ctl.link.want.load(Acquire) && forced.elapsed() >= KEY_RETRY {
                ctl.link.key.store(true, Release);
                forced = Instant::now();
            } else if !ctl.link.want.load(Acquire) {
                forced = Instant::now();
            }

            let wait = match (dirty, last_submit) {
                (true, Some(t)) => {
                    let remaining = (t + interval).saturating_duration_since(Instant::now());
                    remaining.as_micros().div_ceil(1000).min(IDLE_WAIT_MS as u128) as u32
                }
                (true, None) => 0,
                _ => IDLE_WAIT_MS,
            };
            match self.capture.acquire(wait) {
                Ok(Acquired::Updated) => {
                    dirty = true;
                    captured = Instant::now();
                }
                Ok(Acquired::Idle) => {}
                Err(crate::gpu::CaptureError::Lost(e)) => return End::Lost(e),
                Err(crate::gpu::CaptureError::Shared(e)) => {
                    ctl.texture_ok.store(false, Release);
                    return End::Lost(e);
                }
            }

            if bench && self.capture.have_frame {
                dirty = true;
                captured = Instant::now();
            }
            let now = Instant::now();
            let due = dirty && last_submit.map_or(true, |t| now + Duration::from_millis(1) >= t + interval);
            let rekey = !dirty && self.capture.have_frame && ctl.link.key.load(Acquire);
            if due || rekey {
                if rekey {
                    captured = now;
                }
                if let Err(e) = self.submit(ctl, captured) {
                    ctl.texture_ok.store(false, Release);
                    return End::Lost(e);
                }
                dirty = false;
                first_submit.get_or_insert(now);
                last_submit = Some(match last_submit {
                    Some(t) if due => (t + interval).max(now - SLACK),
                    _ => now,
                });
            }
        }
    }

    fn submit(&mut self, ctl: &Ctl, captured: Instant) -> Result<(), String> {
        let sample = self.capture.sample(self.encoder.texture_input)?;
        let micros = (ctl.start.elapsed().as_micros() as i64).max(self.last_time + 1);
        self.last_time = micros;
        let time = micros * 10;
        unsafe {
            sample.SetSampleTime(time).map_err(|e| e.to_string())?;
            sample.SetSampleDuration(10_000_000 / self.config.1 as i64).map_err(|e| e.to_string())?;
        }
        self.encoder.submit(Frame { sample, time, captured })
    }
}
