//! Desktop duplication of one output and the GPU conversion to scaled NV12.

use std::{
    mem::ManuallyDrop,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        OnceLock,
    },
};

use windows::{
    core::Interface,
    Win32::{
        Foundation::{E_INVALIDARG, HMODULE, LUID, RECT, S_OK},
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::*,
    },
};

use crate::{
    cpu::Scaler,
    encoder::log,
    monitors::{display_id, wide_to_string},
    region::Region,
};

pub(crate) enum Acquired {
    Updated,
    Idle,
}

pub(crate) enum CaptureError {
    /// Duplication lost: recreate everything.
    Lost(String),
    /// The image shared between the two devices failed: recreate without it.
    Shared(String),
}

pub(crate) struct Capture {
    /// Converts frames, and is the encoder's device when it takes textures.
    pub device: ID3D11Device,
    pub luid: LUID,
    context: ID3D11DeviceContext,
    source: Source,
    pub target: (u32, u32),
    /// The latest desktop image, on `device`.
    latest: ID3D11Texture2D,
    shared: Option<Shared>,
    path: Path,
    pub have_frame: bool,
}

enum Source {
    Screen(IDXGIOutputDuplication),
    App(Region),
}

/// Duplication on a device of its own: waiting for a new image holds that device's lock, and an encoder that shared
/// it would wait along. `texture` is `latest` as that device sees it; the keyed mutex orders the two GPUs' queues.
struct Shared {
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    writer: IDXGIKeyedMutex,
    reader: IDXGIKeyedMutex,
}

enum Path {
    Gpu(Video),
    Cpu(Cpu),
}

/// The D3D11 video processor that scales and converts on the GPU.
struct Video {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    staging: Option<ID3D11Texture2D>,
    pool: Vec<ID3D11Texture2D>,
    next: usize,
}

/// Reads the desktop image back and converts it with `Scaler`.
struct Cpu {
    staging: ID3D11Texture2D,
    scaler: Scaler,
}

const POOL: usize = 12;
const INPUT_BIND: u32 = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
/// Both sides run on the capture thread, so only a hung GPU makes one wait for the other.
const SYNC_MS: u32 = 1000;

fn even(value: u32) -> u32 {
    (value & !1).max(2)
}

/// Fit within `max_width` keeping the aspect ratio, even sides, never larger than the source.
pub(crate) fn target_size(source: (u32, u32), max_width: u32) -> (u32, u32) {
    let (w, h) = source;
    if max_width == 0 || w <= max_width {
        return (even(w), even(h));
    }
    let width = even(max_width);
    (width, even((h as u64 * width as u64 / w as u64) as u32))
}

fn find_output(id: u32) -> Option<(IDXGIAdapter1, IDXGIOutput)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(desc) = output.GetDesc() {
                    if desc.AttachedToDesktop.as_bool() && display_id(&wide_to_string(&desc.DeviceName)) == id {
                        return Some((adapter, output));
                    }
                }
                o += 1;
            }
            a += 1;
        }
    }
    None
}

/// `LIDLINK_CPU_CONVERT=1` forces the CPU path.
fn force_cpu() -> bool {
    static FORCE: OnceLock<bool> = OnceLock::new();
    *FORCE.get_or_init(|| std::env::var_os("LIDLINK_CPU_CONVERT").is_some())
}

/// Textures instead of a copy through system memory halve the delay on Intel (UHD 770: 10 to 5 ms at 1080p60);
/// other makers' encoders are not measured yet. `LIDLINK_TEXTURE` = 1 or 0 overrides.
fn textures_suit(vendor: u32) -> bool {
    const INTEL: u32 = 0x8086;
    match std::env::var("LIDLINK_TEXTURE").as_deref() {
        Ok("0") => false,
        Ok(_) => true,
        Err(_) => vendor == INTEL,
    }
}

fn region(id: u32, device: &ID3D11Device) -> Result<(Source, (u32, u32)), String> {
    let region = Region::open(id, device)?;
    let size = (region.rect.width as u32, region.rect.height as u32);
    Ok((Source::App(region), size))
}

fn create_device(adapter: &IDXGIAdapter, flags: D3D11_CREATE_DEVICE_FLAG, levels: &[D3D_FEATURE_LEVEL]) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, Some(levels), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
            .map_err(|e| format!("create device: {e}"))?;
    }
    Ok((device.ok_or("no device")?, context.ok_or("no context")?))
}

impl Video {
    fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, latest: &ID3D11Texture2D, source: (u32, u32), target: (u32, u32), fps: u32) -> Result<Video, String> {
        unsafe {
            let video_device: ID3D11VideoDevice = device.cast().map_err(|e| format!("video device: {e}"))?;
            let video_context: ID3D11VideoContext = context.cast().map_err(|e| format!("video context: {e}"))?;
            let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: source.0,
                InputHeight: source.1,
                OutputFrameRate: rate,
                OutputWidth: target.0,
                OutputHeight: target.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content).map_err(|e| format!("vp enumerator: {e}"))?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0).map_err(|e| format!("vp: {e}"))?;
            let src_rect = RECT { left: 0, top: 0, right: source.0 as i32, bottom: source.1 as i32 };
            let dst_rect = RECT { left: 0, top: 0, right: target.0 as i32, bottom: target.1 as i32 };
            video_context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if let Ok(vc1) = context.cast::<ID3D11VideoContext1>() {
                vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                vc1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            }
            let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut input = None;
            video_device
                .CreateVideoProcessorInputView(latest, &enumerator, &view_desc, Some(&mut input))
                .map_err(|e| format!("vp input view: {e}"))?;
            Ok(Video { video_device, video_context, enumerator, processor, input: input.ok_or("vp input view")?, staging: None, pool: Vec::new(), next: 0 })
        }
    }
}

impl Capture {
    /// `textures`: may hand the encoder textures, where that is known to be faster; see `takes_textures`.
    pub fn open(display: u32, max_width: u32, fps: u32, textures: bool) -> Result<Capture, String> {
        let app = if display >= lidlink_core::wire::APP_BASE {
            Some(crate::apps::place(display).ok_or("the app has no window on screen")?)
        } else {
            None
        };
        let (adapter, output) = find_output(app.as_ref().map_or(display, |(_, m)| m.id)).ok_or("display not found")?;
        unsafe {
            let desc = adapter.GetDesc1().map_err(|e| e.to_string())?;
            let luid = desc.AdapterLuid;
            let base: IDXGIAdapter = adapter.cast().map_err(|e| e.to_string())?;
            let cpu_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let mut reason = String::from("LIDLINK_CPU_CONVERT set");
            let mut created = None;
            if !force_cpu() {
                let video_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
                match create_device(&base, cpu_flags | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, &video_levels) {
                    Ok(pair) => created = Some(pair),
                    Err(e) => reason = e,
                }
            }
            let (device, context) = match created {
                Some(pair) => pair,
                None => {
                    let levels = [
                        D3D_FEATURE_LEVEL_11_1,
                        D3D_FEATURE_LEVEL_11_0,
                        D3D_FEATURE_LEVEL_10_1,
                        // Not 9_x: its textures stop at 2048 or 4096 pixels, smaller than many screens.
                        D3D_FEATURE_LEVEL_10_0,
                    ];
                    create_device(&base, cpu_flags, &levels)?
                }
            };
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let separate = if app.is_none() && textures && !force_cpu() && textures_suit(desc.VendorId) {
                create_device(&base, cpu_flags, &[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]).ok()
            } else {
                None
            };
            let (from, source) = match app {
                Some(_) => region(display, &device)?,
                None => {
                    let output1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
                    match output1.DuplicateOutput(separate.as_ref().map_or(&device, |(d, _)| d)) {
                        Ok(duplication) => {
                            let mode = duplication.GetDesc().ModeDesc;
                            (Source::Screen(duplication), (mode.Width, mode.Height))
                        }
                        // Another phone watches this screen, and a program can duplicate it only once: the second one's
                        // picture stayed black (windows11, 2026-12-24).
                        Err(e) if e.code() == E_INVALIDARG && separate.is_some() => return Self::open(display, max_width, fps, false),
                        Err(e) if e.code() == E_INVALIDARG => region(display, &device)?,
                        Err(e) => return Err(format!("duplicate output: {e}")),
                    }
                }
            };
            let target = target_size(source, max_width);

            let mut shared = None;
            let video = if force_cpu() {
                None
            } else {
                let two_devices = separate.is_some();
                let latest = match separate {
                    Some((other, other_context)) => share_texture(&other, other_context, &device, source).map(|(s, latest)| {
                        shared = Some(s);
                        latest
                    }),
                    None => create_texture(&device, source, DXGI_FORMAT_B8G8R8A8_UNORM, INPUT_BIND),
                };
                match latest.and_then(|latest| Video::new(&device, &context, &latest, source, target, fps).map(|video| (latest, video))) {
                    Ok(pair) => Some(pair),
                    Err(e) if two_devices => {
                        log(e);
                        // Dropped first: an output can be duplicated once at a time.
                        drop(from);
                        return Self::open(display, max_width, fps, false);
                    }
                    Err(e) => {
                        reason = e;
                        None
                    }
                }
            };
            let (latest, path) = match video {
                Some((latest, video)) => (latest, Path::Gpu(video)),
                None => {
                    let latest = create_texture(&device, source, DXGI_FORMAT_B8G8R8A8_UNORM, 0)?;
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: source.0,
                        Height: source.1,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut staging = None;
                    device.CreateTexture2D(&desc, None, Some(&mut staging)).map_err(|e| format!("staging: {e}"))?;
                    let cpu = Cpu { staging: staging.ok_or("staging")?, scaler: Scaler::new(source, target) };
                    (latest, Path::Cpu(cpu))
                }
            };
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Relaxed) {
                match &path {
                    Path::Gpu(_) => log("video path: GPU video processor"),
                    Path::Cpu(_) => log(format!("video path: CPU scale and convert ({reason})")),
                }
            }

            Ok(Capture { device, luid, context, source: from, target, latest, shared, path, have_frame: false })
        }
    }

    /// Whether the encoder can take this capture's textures.
    pub fn takes_textures(&self) -> bool {
        self.shared.is_some() && matches!(self.path, Path::Gpu(_))
    }

    pub fn cpu_convert(&self) -> bool {
        matches!(self.path, Path::Cpu(_))
    }

    /// Waits up to `timeout_ms` for a new desktop image and keeps it as the latest one.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Acquired, CaptureError> {
        let duplication = match &mut self.source {
            Source::Screen(duplication) => duplication,
            Source::App(region) => {
                let updated = region.acquire(timeout_ms, &self.context, &self.latest).map_err(CaptureError::Lost)?;
                self.have_frame |= updated;
                return Ok(if updated { Acquired::Updated } else { Acquired::Idle });
            }
        };
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquired::Idle),
                Err(e) => return Err(CaptureError::Lost(e.to_string())),
            }
            // A pointer-only update leaves the desktop image unchanged.
            let updated = info.LastPresentTime != 0;
            if updated {
                if let Some(texture) = resource.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                    match &self.shared {
                        Some(s) => {
                            acquire_sync(&s.writer).map_err(CaptureError::Shared)?;
                            s.context.CopyResource(&s.texture, &texture);
                            s.writer.ReleaseSync(0).map_err(|e| CaptureError::Shared(format!("shared image: {e}")))?;
                        }
                        None => self.context.CopyResource(&self.latest, &texture),
                    }
                    self.have_frame = true;
                }
            }
            let released = duplication.ReleaseFrame();
            if let Err(e) = released {
                return Err(CaptureError::Lost(e.to_string()));
            }
            Ok(if updated { Acquired::Updated } else { Acquired::Idle })
        }
    }

    /// The next frame as an encoder input sample.
    pub fn sample(&mut self, texture_input: bool) -> Result<IMFSample, String> {
        if self.cpu_convert() {
            return self.cpu_sample();
        }
        let texture = self.convert()?;
        if texture_input {
            self.texture_sample(&texture)
        } else {
            self.memory_sample(&texture)
        }
    }

    /// Scales and converts the latest desktop image into a new NV12 texture.
    fn convert(&mut self) -> Result<ID3D11Texture2D, String> {
        let Path::Gpu(video) = &mut self.path else { return Err("no video processor".into()) };
        unsafe {
            if video.pool.len() < POOL {
                let t = create_texture(&self.device, self.target, DXGI_FORMAT_NV12, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
                video.pool.push(t);
            }
            let nv12 = video.pool[video.next % video.pool.len()].clone();
            video.next += 1;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut view = None;
            video
                .video_device
                .CreateVideoProcessorOutputView(&nv12, &video.enumerator, &desc, Some(&mut view))
                .map_err(|e| format!("vp output view: {e}"))?;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(video.input.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let streams = [stream];
            if let Some(s) = &self.shared {
                acquire_sync(&s.reader)?;
            }
            let blt = video.video_context.VideoProcessorBlt(&video.processor, &view.ok_or("vp output view")?, 0, &streams);
            let [stream] = streams;
            drop(ManuallyDrop::into_inner(stream.pInputSurface));
            if let Some(s) = &self.shared {
                s.reader.ReleaseSync(0).map_err(|e| format!("shared image: {e}"))?;
            }
            blt.map_err(|e| format!("vp blt: {e}"))?;
            self.context.Flush();
            Ok(nv12)
        }
    }

    fn texture_sample(&self, texture: &ID3D11Texture2D) -> Result<IMFSample, String> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false).map_err(|e| format!("surface buffer: {e}"))?;
            let sample = MFCreateSample().map_err(|e| e.to_string())?;
            sample.AddBuffer(&buffer).map_err(|e| e.to_string())?;
            Ok(sample)
        }
    }

    /// NV12 pixels in system memory, for encoders that cannot take textures.
    fn memory_sample(&mut self, texture: &ID3D11Texture2D) -> Result<IMFSample, String> {
        let Path::Gpu(video) = &mut self.path else { return Err("no video processor".into()) };
        let (w, h) = (self.target.0 as usize, self.target.1 as usize);
        unsafe {
            if video.staging.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut t = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut t)).map_err(|e| format!("staging: {e}"))?;
                video.staging = t;
            }
            let staging = video.staging.as_ref().unwrap();
            self.context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("map: {e}"))?;
            let sample = memory_buffer_sample(w * h * 3 / 2, |out| {
                let src = mapped.pData as *const u8;
                let pitch = mapped.RowPitch as usize;
                for row in 0..h {
                    std::ptr::copy_nonoverlapping(src.add(row * pitch), out.add(row * w), w);
                }
                // The chroma plane follows the luma plane in the mapped surface.
                for row in 0..h / 2 {
                    std::ptr::copy_nonoverlapping(src.add((h + row) * pitch), out.add(w * h + row * w), w);
                }
            });
            self.context.Unmap(staging, 0);
            sample
        }
    }

    /// Reads the latest desktop image back and scales and converts it on the CPU.
    fn cpu_sample(&mut self) -> Result<IMFSample, String> {
        let Path::Cpu(cpu) = &mut self.path else { return Err("no CPU converter".into()) };
        let (w, h) = (self.target.0 as usize, self.target.1 as usize);
        unsafe {
            self.context.CopyResource(&cpu.staging, &self.latest);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&cpu.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("map: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let source = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (cpu.scaler.source_height() - 1) + cpu.scaler.source_width() * 4);
            let sample = memory_buffer_sample(w * h * 3 / 2, |out| {
                cpu.scaler.convert(source, pitch, std::slice::from_raw_parts_mut(out, w * h * 3 / 2));
            });
            self.context.Unmap(&cpu.staging, 0);
            sample
        }
    }
}

/// A sample whose buffer of `size` bytes is filled by `fill`.
fn memory_buffer_sample(size: usize, fill: impl FnOnce(*mut u8)) -> Result<IMFSample, String> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(size as u32).map_err(|e| e.to_string())?;
        let mut out = std::ptr::null_mut();
        buffer.Lock(&mut out, None, None).map_err(|e| e.to_string())?;
        fill(out);
        let _ = buffer.Unlock();
        buffer.SetCurrentLength(size as u32).map_err(|e| e.to_string())?;
        let sample = MFCreateSample().map_err(|e| e.to_string())?;
        sample.AddBuffer(&buffer).map_err(|e| e.to_string())?;
        Ok(sample)
    }
}

/// A wait that times out is a success code, which the wrapper method does not tell apart.
fn acquire_sync(mutex: &IDXGIKeyedMutex) -> Result<(), String> {
    let result = unsafe { (Interface::vtable(mutex).AcquireSync)(mutex.as_raw(), 0, SYNC_MS) };
    if result == S_OK { Ok(()) } else { Err(format!("shared image: {result:?}")) }
}

/// One desktop-sized image on two devices: written through the returned `Shared`, read on `device`.
fn share_texture(from: &ID3D11Device, context: ID3D11DeviceContext, device: &ID3D11Device, size: (u32, u32)) -> Result<(Shared, ID3D11Texture2D), String> {
    let e = |e: windows::core::Error| format!("shared image: {e}");
    unsafe {
        let texture = create_texture_with(from, size, DXGI_FORMAT_B8G8R8A8_UNORM, INPUT_BIND, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32)?;
        let handle = texture.cast::<IDXGIResource>().and_then(|r| r.GetSharedHandle()).map_err(e)?;
        let mut opened: Option<ID3D11Texture2D> = None;
        device.OpenSharedResource(handle, &mut opened).map_err(e)?;
        let latest = opened.ok_or("shared image")?;
        let (writer, reader) = (texture.cast().map_err(e)?, latest.cast().map_err(e)?);
        Ok((Shared { context, texture, writer, reader }, latest))
    }
}

fn create_texture(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D, String> {
    create_texture_with(device, size, format, bind, 0)
}

fn create_texture_with(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT, bind: u32, misc: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: misc,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(|e| format!("create texture: {e}"))?;
    texture.ok_or_else(|| "create texture".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_down_only_with_even_sides() {
        assert_eq!(target_size((3840, 2160), 1920), (1920, 1080));
        assert_eq!(target_size((1920, 1080), 3840), (1920, 1080));
        assert_eq!(target_size((2560, 1600), 1000), (1000, 625 & !1));
        assert_eq!(target_size((1921, 1081), 0), (1920, 1080));
    }
}
