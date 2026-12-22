//! A Media Foundation video encoder MFT (hardware HEVC/H.264, or the software H.264 one) driving `Converter`.

use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::*},
        Arc, Mutex, MutexGuard,
    },
    time::Instant,
};

use lidlink_core::wire::VideoPacket;
use windows::{
    core::{implement, Interface, GUID},
    Win32::{
        Foundation::{LUID, S_OK},
        Graphics::Direct3D11::ID3D11Device,
        Media::MediaFoundation::*,
        System::{Com::CoTaskMemFree, Variant::VARIANT},
    },
};

use crate::annexb::Converter;

pub(crate) fn log(message: impl AsRef<str>) {
    if std::env::var_os("LIDLINK_CAPTURE_LOG").is_some() {
        eprintln!("[capture] {}", message.as_ref());
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Kind {
    pub hevc: bool,
    pub hardware: bool,
}

/// Preference order; `LIDLINK_FORCE_H264` skips HEVC. Frames in system memory only suit the software encoder.
pub(crate) fn candidates(software_only: bool) -> Vec<Kind> {
    let mut list = Vec::new();
    if software_only {
        list.push(Kind { hevc: false, hardware: false });
        return list;
    }
    if std::env::var_os("LIDLINK_FORCE_H264").is_none() {
        list.push(Kind { hevc: true, hardware: true });
    }
    list.push(Kind { hevc: false, hardware: true });
    list.push(Kind { hevc: false, hardware: false });
    list
}

#[derive(Clone, Copy)]
pub(crate) struct Params {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

/// Flags shared between the stream thread, the encoder callbacks and the user's calls.
#[derive(Default)]
pub(crate) struct Link {
    /// The next frame fed to the encoder is a keyframe.
    pub key: AtomicBool,
    /// A keyframe was asked for and none has been delivered yet.
    pub want: AtomicBool,
    /// A packet was refused: drop output until the next keyframe.
    pub discard: AtomicBool,
    /// The encoder reported an unrecoverable error.
    pub failed: AtomicBool,
}

#[derive(Default)]
pub(crate) struct Counters {
    pub submitted: AtomicU64,
    pub skipped: AtomicU64,
    pub packets: AtomicU64,
    pub bytes: AtomicU64,
    pub keyframes: AtomicU64,
    /// Acquire-to-packet, microseconds, summed.
    pub latency_us: AtomicU64,
    /// Encoder input to packet, microseconds, summed.
    pub encode_us: AtomicU64,
    /// Everything the encoder gave back, delivered or not.
    pub outputs: AtomicU64,
}

pub(crate) type Sink = Mutex<Box<dyn FnMut(VideoPacket) -> bool + Send>>;

pub(crate) struct Frame {
    pub sample: IMFSample,
    pub time: i64,
    pub captured: Instant,
}

struct Inflight {
    time: i64,
    captured: Instant,
    submitted: Instant,
}

struct Inner {
    mft: Option<IMFTransform>,
    activate: Option<IMFActivate>,
    events: Option<IMFMediaEventGenerator>,
    callback: Option<IMFAsyncCallback>,
    codec: Option<ICodecAPI>,
    _manager: Option<IMFDXGIDeviceManager>,
    asynchronous: bool,
    provides_samples: bool,
    output_size: u32,
    need: u32,
    pending: Option<Frame>,
    converter: Converter,
    inflight: VecDeque<Inflight>,
}

struct Shared {
    inner: Mutex<Inner>,
    closed: AtomicBool,
    link: Arc<Link>,
    counters: Arc<Counters>,
    sink: Arc<Sink>,
}

pub(crate) struct Encoder {
    shared: Arc<Shared>,
    pub kind: Kind,
    pub name: String,
    pub texture_input: bool,
}

fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

fn set_u32(codec: &ICodecAPI, key: &GUID, value: u32) -> bool {
    unsafe { codec.SetValue(key, &VARIANT::from(value)) }.is_ok()
}

fn set_bool(codec: &ICodecAPI, key: &GUID, value: bool) -> bool {
    unsafe { codec.SetValue(key, &VARIANT::from(value)) }.is_ok()
}

fn lock(shared: &Shared) -> MutexGuard<'_, Inner> {
    shared.inner.lock().unwrap_or_else(|e| e.into_inner())
}

fn media_type(subtype: &GUID, p: &Params, output: bool, kind: Kind) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(subtype_key(), subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(p.width, p.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(p.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        if output {
            t.SetUINT32(&MF_MT_AVG_BITRATE, p.bitrate)?;
            // eAVEncH264VProfile_High / eAVEncH265VProfile_Main_420_8
            let _ = t.SetUINT32(&MF_MT_MPEG2_PROFILE, if kind.hevc { 1 } else { 100 });
        }
        Ok(t)
    }
}

fn subtype_key() -> &'static GUID {
    &MF_MT_SUBTYPE
}

fn enumerate(kind: Kind, luid: LUID) -> windows::core::Result<Vec<IMFActivate>> {
    unsafe {
        let attributes = {
            let mut a = None;
            MFCreateAttributes(&mut a, 1)?;
            a.unwrap()
        };
        let mut flags = MFT_ENUM_FLAG_SORTANDFILTER.0;
        if kind.hardware {
            flags |= MFT_ENUM_FLAG_HARDWARE.0;
            let bytes = std::slice::from_raw_parts(&luid as *const LUID as *const u8, std::mem::size_of::<LUID>());
            attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)?;
        } else {
            flags |= MFT_ENUM_FLAG_SYNCMFT.0;
        }
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: if kind.hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 },
        };
        let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG(flags), None, Some(&output), &attributes, &mut array, &mut count)?;
        let mut list = Vec::new();
        for i in 0..count as usize {
            if let Some(a) = (*array.add(i)).take() {
                list.push(a);
            }
        }
        CoTaskMemFree(Some(array as *const _));
        Ok(list)
    }
}

impl Encoder {
    pub fn open(
        kind: Kind,
        p: &Params,
        device: &ID3D11Device,
        luid: LUID,
        want_texture: bool,
        link: Arc<Link>,
        counters: Arc<Counters>,
        sink: Arc<Sink>,
    ) -> Result<Encoder, String> {
        let activates = enumerate(kind, luid).map_err(|e| format!("enumerate: {e}"))?;
        if activates.is_empty() {
            return Err("no such encoder".into());
        }
        let mut last = String::new();
        for activate in activates {
            match Self::configure(&activate, kind, p, device, want_texture, &link, &counters, &sink) {
                Ok(encoder) => return Ok(encoder),
                Err(e) => {
                    log(format!("{kind:?}: {e}"));
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn configure(
        activate: &IMFActivate,
        kind: Kind,
        p: &Params,
        device: &ID3D11Device,
        want_texture: bool,
        link: &Arc<Link>,
        counters: &Arc<Counters>,
        sink: &Arc<Sink>,
    ) -> Result<Encoder, String> {
        let e = |what: &'static str| move |err: windows::core::Error| format!("{what}: {err}");
        unsafe {
            let mut name_buf = [0u16; 128];
            let mut name_len = 0u32;
            let _ = activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name_buf, Some(&mut name_len));
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);

            let mft: IMFTransform = activate.ActivateObject().map_err(e("activate"))?;
            let attributes = mft.GetAttributes().ok();
            let asynchronous = attributes.as_ref().is_some_and(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1);
            if asynchronous {
                attributes.as_ref().unwrap().SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(e("async unlock"))?;
            }

            let mut manager = None;
            if kind.hardware && want_texture {
                let mut token = 0u32;
                let mut m = None;
                MFCreateDXGIDeviceManager(&mut token, &mut m).map_err(e("device manager"))?;
                let m: IMFDXGIDeviceManager = m.ok_or("device manager")?;
                m.ResetDevice(device, token).map_err(e("reset device"))?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize).map_err(e("set d3d manager"))?;
                manager = Some(m);
            }

            let codec: Option<ICodecAPI> = mft.cast().ok();
            if let Some(c) = &codec {
                let low_latency = set_bool(c, &CODECAPI_AVLowLatencyMode, true) | set_bool(c, &CODECAPI_AVEncCommonLowLatency, true);
                let rc = set_u32(c, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_LowDelayVBR.0 as u32)
                    || set_u32(c, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR.0 as u32);
                let _ = set_u32(c, &CODECAPI_AVEncCommonMeanBitRate, p.bitrate);
                let _ = set_u32(c, &CODECAPI_AVEncCommonMaxBitRate, p.bitrate.saturating_add(p.bitrate / 2));
                let _ = set_u32(c, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                let _ = set_u32(c, &CODECAPI_AVEncMPVGOPSize, p.fps.saturating_mul(20));
                let _ = set_bool(c, &CODECAPI_AVEncCommonRealTime, true);
                log(format!("{name}: low-latency {low_latency}, rate control {rc}"));
            }

            let subtype = if kind.hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
            mft.SetOutputType(0, &media_type(&subtype, p, true, kind).map_err(e("output type"))?, 0).map_err(e("set output type"))?;
            mft.SetInputType(0, &media_type(&MFVideoFormat_NV12, p, false, kind).map_err(e("input type"))?, 0).map_err(e("set input type"))?;

            let info = mft.GetOutputStreamInfo(0).map_err(e("stream info"))?;
            let provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            let converter = Converter::new(kind.hevc);
            let initial_type = mft.GetOutputCurrentType(0).ok();

            let shared = Arc::new(Shared {
                inner: Mutex::new(Inner {
                    mft: Some(mft.clone()),
                    events: None,
                    callback: None,
                    activate: Some(activate.clone()),
                    codec,
                    _manager: manager.clone(),
                    asynchronous,
                    provides_samples,
                    output_size: info.cbSize,
                    need: 0,
                    pending: None,
                    converter,
                    inflight: VecDeque::new(),
                }),
                closed: AtomicBool::new(false),
                link: link.clone(),
                counters: counters.clone(),
                sink: sink.clone(),
            });

            if let Some(t) = &initial_type {
                lock(&shared).seed(t);
            }
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(e("begin streaming"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(e("start of stream"))?;

            if asynchronous {
                let events: IMFMediaEventGenerator = mft.cast().map_err(e("event generator"))?;
                let callback: IMFAsyncCallback = Events(shared.clone()).into();
                events.BeginGetEvent(&callback, None).map_err(e("begin get event"))?;
                let mut inner = lock(&shared);
                inner.events = Some(events);
                inner.callback = Some(callback);
            }

            log(format!("encoder {name}: async {asynchronous}, d3d {}, provides samples {provides_samples}", manager.is_some()));
            Ok(Encoder { shared, kind, name, texture_input: manager.is_some() })
        }
    }

    pub fn submit(&self, frame: Frame) -> Result<(), String> {
        let shared = &self.shared;
        if shared.closed.load(Acquire) {
            return Ok(());
        }
        let mut packets = Vec::new();
        {
            let mut inner = lock(shared);
            if inner.mft.is_none() {
                return Ok(());
            }
            if inner.asynchronous {
                if inner.need > 0 {
                    inner.need -= 1;
                    inner.feed(frame, &shared.link, &shared.counters)?;
                } else if inner.pending.replace(frame).is_some() {
                    shared.counters.skipped.fetch_add(1, Relaxed);
                }
            } else {
                inner.feed(frame, &shared.link, &shared.counters)?;
                while let Some(packet) = inner.output(&shared.counters)? {
                    packets.push(packet);
                }
            }
        }
        deliver(shared, packets);
        Ok(())
    }

    pub fn set_bitrate(&self, bits: u32) {
        let inner = lock(&self.shared);
        if let Some(c) = &inner.codec {
            let _ = set_u32(c, &CODECAPI_AVEncCommonMeanBitRate, bits);
            let _ = set_u32(c, &CODECAPI_AVEncCommonMaxBitRate, bits.saturating_add(bits / 2));
        }
    }

    pub fn close(&self) {
        let shared = &self.shared;
        shared.closed.store(true, Release);
        let mut inner = lock(shared);
        if let Some(mft) = inner.mft.take() {
            unsafe {
                let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                if let Ok(shutdown) = mft.cast::<IMFShutdown>() {
                    let _ = shutdown.Shutdown();
                }
            }
        }
        if let Some(activate) = inner.activate.take() {
            unsafe {
                let _ = activate.ShutdownObject();
            }
        }
        // Dropping these breaks the cycle callback -> shared -> callback.
        inner.callback = None;
        inner.events = None;
        inner.codec = None;
        inner._manager = None;
        inner.pending = None;
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.close();
    }
}

impl Inner {
    fn feed(&mut self, frame: Frame, link: &Link, counters: &Counters) -> Result<(), String> {
        let (Some(mft), codec) = (&self.mft, &self.codec) else { return Ok(()) };
        if link.key.swap(false, AcqRel) {
            if let Some(c) = codec {
                set_u32(c, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }
        self.inflight.push_back(Inflight { time: frame.time, captured: frame.captured, submitted: Instant::now() });
        while self.inflight.len() > 64 {
            self.inflight.pop_front();
        }
        counters.submitted.fetch_add(1, Relaxed);
        unsafe { mft.ProcessInput(0, &frame.sample, 0) }.map_err(|e| format!("process input: {e}"))
    }

    /// One converted packet, or None when the encoder needs more input (or produced nothing usable).
    fn output(&mut self, counters: &Counters) -> Result<Option<VideoPacket>, String> {
        let Some(mft) = self.mft.clone() else { return Ok(None) };
        unsafe {
            for _ in 0..2 {
                let mut data = MFT_OUTPUT_DATA_BUFFER::default();
                if !self.provides_samples {
                    let sample = MFCreateSample().map_err(|e| e.to_string())?;
                    sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size.max(1 << 20)).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                    data.pSample = ManuallyDrop::new(Some(sample));
                }
                let mut status = 0u32;
                let result = mft.ProcessOutput(0, std::slice::from_mut(&mut data), &mut status);
                let sample = ManuallyDrop::take(&mut data.pSample);
                drop(ManuallyDrop::take(&mut data.pEvents));
                match result {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let t = mft.GetOutputAvailableType(0, 0).map_err(|e| format!("output type after change: {e}"))?;
                        mft.SetOutputType(0, &t, 0).map_err(|e| format!("set output type after change: {e}"))?;
                        self.seed(&t);
                        if self.asynchronous {
                            return Ok(None);
                        }
                        continue;
                    }
                    Err(e) => return Err(format!("process output: {e}")),
                }
                let Some(sample) = sample else { return Ok(None) };
                counters.outputs.fetch_add(1, Relaxed);
                let time = sample.GetSampleTime().unwrap_or(0);
                let buffer = sample.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
                let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| e.to_string())?;
                let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                let _ = buffer.Unlock();

                let now = Instant::now();
                while self.inflight.front().is_some_and(|f| f.time < time) {
                    self.inflight.pop_front();
                }
                if let Some(f) = self.inflight.front().filter(|f| f.time == time) {
                    counters.latency_us.fetch_add(now.duration_since(f.captured).as_micros() as u64, Relaxed);
                    counters.encode_us.fetch_add(now.duration_since(f.submitted).as_micros() as u64, Relaxed);
                    self.inflight.pop_front();
                }
                return Ok(self.converter.convert(&bytes, time / 10));
            }
        }
        Ok(None)
    }

    fn seed(&mut self, media_type: &IMFMediaType) {
        unsafe {
            let size = media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).unwrap_or(0);
            if size > 0 {
                let mut header = vec![0u8; size as usize];
                if media_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None).is_ok() {
                    self.converter.seed(&header);
                }
            }
        }
    }
}

fn deliver(shared: &Shared, packets: Vec<VideoPacket>) {
    if packets.is_empty() || shared.closed.load(Acquire) {
        return;
    }
    let mut sink = shared.sink.lock().unwrap_or_else(|e| e.into_inner());
    for packet in packets {
        if shared.link.discard.load(Acquire) {
            if !packet.keyframe {
                continue;
            }
            shared.link.discard.store(false, Release);
        }
        if packet.keyframe {
            shared.link.want.store(false, Release);
        }
        let (bytes, keyframe) = (packet.sample.len() as u64, packet.keyframe);
        shared.counters.packets.fetch_add(1, Relaxed);
        shared.counters.bytes.fetch_add(bytes, Relaxed);
        shared.counters.keyframes.fetch_add(keyframe as u64, Relaxed);
        if !sink(packet) {
            shared.link.discard.store(true, Release);
            shared.link.key.store(true, Release);
            shared.link.want.store(true, Release);
        }
    }
}

#[implement(IMFAsyncCallback)]
struct Events(Arc<Shared>);

impl IMFAsyncCallback_Impl for Events_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn Invoke(&self, result: windows::core::Ref<'_, IMFAsyncResult>) -> windows::core::Result<()> {
        let shared = &self.0;
        let generator = match lock(shared).events.clone() {
            Some(g) if !shared.closed.load(Acquire) => g,
            _ => return Ok(()),
        };
        let event = unsafe { generator.EndGetEvent(result.ok()?) };
        let mut packets = Vec::new();
        match event {
            Ok(event) => {
                let kind = unsafe { event.GetType() }.unwrap_or(0);
                if kind == METransformNeedInput.0 as u32 {
                    let mut inner = lock(shared);
                    match inner.pending.take() {
                        Some(frame) => {
                            if let Err(e) = inner.feed(frame, &shared.link, &shared.counters) {
                                log(e);
                                shared.link.failed.store(true, Release);
                            }
                        }
                        None => inner.need += 1,
                    }
                } else if kind == METransformHaveOutput.0 as u32 {
                    let mut inner = lock(shared);
                    match inner.output(&shared.counters) {
                        Ok(packet) => packets.extend(packet),
                        Err(e) => {
                            log(e);
                            shared.link.failed.store(true, Release);
                        }
                    }
                } else if kind == MEError.0 as u32 {
                    log(format!("encoder error event {:?}", unsafe { event.GetStatus() }.unwrap_or(S_OK)));
                    shared.link.failed.store(true, Release);
                    return Ok(());
                }
            }
            Err(e) => {
                log(format!("get event: {e}"));
                shared.link.failed.store(true, Release);
                return Ok(());
            }
        }
        deliver(shared, packets);
        let inner = lock(shared);
        if let (Some(g), Some(cb), false) = (&inner.events, &inner.callback, shared.closed.load(Acquire)) {
            if let Err(e) = unsafe { g.BeginGetEvent(cb, None) } {
                log(format!("begin get event: {e}"));
                shared.link.failed.store(true, Release);
            }
        }
        Ok(())
    }
}
