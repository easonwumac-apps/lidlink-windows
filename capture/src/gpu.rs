//! Desktop duplication of one output and the GPU conversion to scaled NV12.

use std::mem::ManuallyDrop;

use windows::{
    core::Interface,
    Win32::{
        Foundation::{HMODULE, LUID, RECT},
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::*,
    },
};

use crate::monitors::{display_id, wide_to_string};

pub(crate) enum Acquired {
    Updated,
    Idle,
}

pub(crate) enum CaptureError {
    /// Duplication lost: recreate everything.
    Lost(String),
}

pub(crate) struct Capture {
    pub device: ID3D11Device,
    pub luid: LUID,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    pub target: (u32, u32),
    latest: ID3D11Texture2D,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    staging: Option<ID3D11Texture2D>,
    pool: Vec<ID3D11Texture2D>,
    next: usize,
    pub have_frame: bool,
}

const POOL: usize = 12;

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

impl Capture {
    pub fn open(display: u32, max_width: u32, fps: u32) -> Result<Capture, String> {
        let (adapter, output) = find_output(display).ok_or("display not found")?;
        unsafe {
            let luid = adapter.GetDesc1().map_err(|e| e.to_string())?.AdapterLuid;
            let base: IDXGIAdapter = adapter.cast().map_err(|e| e.to_string())?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &base,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("create device: {e}"))?;
            let (device, context) = (device.ok_or("no device")?, context.ok_or("no context")?);
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let output1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
            let duplication = output1.DuplicateOutput(&device).map_err(|e| format!("duplicate output: {e}"))?;
            let mode = duplication.GetDesc().ModeDesc;
            let source = (mode.Width, mode.Height);
            let target = target_size(source, max_width);

            let latest = create_texture(&device, source, DXGI_FORMAT_B8G8R8A8_UNORM, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;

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
                .CreateVideoProcessorInputView(&latest, &enumerator, &view_desc, Some(&mut input))
                .map_err(|e| format!("vp input view: {e}"))?;

            Ok(Capture {
                device,
                luid,
                context,
                duplication,
                target,
                latest,
                video_device,
                video_context,
                enumerator,
                processor,
                input: input.ok_or("vp input view")?,
                staging: None,
                pool: Vec::new(),
                next: 0,
                have_frame: false,
            })
        }
    }

    /// Waits up to `timeout_ms` for a new desktop image and keeps it as the latest one.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Acquired, CaptureError> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquired::Idle),
                Err(e) => return Err(CaptureError::Lost(e.to_string())),
            }
            // A pointer-only update leaves the desktop image unchanged.
            let updated = info.LastPresentTime != 0;
            if updated {
                if let Some(texture) = resource.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                    self.context.CopyResource(&self.latest, &texture);
                    self.have_frame = true;
                }
            }
            let released = self.duplication.ReleaseFrame();
            if let Err(e) = released {
                return Err(CaptureError::Lost(e.to_string()));
            }
            Ok(if updated { Acquired::Updated } else { Acquired::Idle })
        }
    }

    /// Scales and converts the latest desktop image into a new NV12 texture.
    pub fn convert(&mut self) -> Result<ID3D11Texture2D, String> {
        unsafe {
            if self.pool.len() < POOL {
                let t = create_texture(&self.device, self.target, DXGI_FORMAT_NV12, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
                self.pool.push(t);
            }
            let nv12 = self.pool[self.next % self.pool.len()].clone();
            self.next += 1;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut view = None;
            self.video_device
                .CreateVideoProcessorOutputView(&nv12, &self.enumerator, &desc, Some(&mut view))
                .map_err(|e| format!("vp output view: {e}"))?;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let streams = [stream];
            let blt = self.video_context.VideoProcessorBlt(&self.processor, &view.ok_or("vp output view")?, 0, &streams);
            let [stream] = streams;
            drop(ManuallyDrop::into_inner(stream.pInputSurface));
            blt.map_err(|e| format!("vp blt: {e}"))?;
            self.context.Flush();
            Ok(nv12)
        }
    }

    pub fn texture_sample(&self, texture: &ID3D11Texture2D) -> Result<IMFSample, String> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false).map_err(|e| format!("surface buffer: {e}"))?;
            let sample = MFCreateSample().map_err(|e| e.to_string())?;
            sample.AddBuffer(&buffer).map_err(|e| e.to_string())?;
            Ok(sample)
        }
    }

    /// NV12 pixels in system memory, for encoders that cannot take textures.
    pub fn memory_sample(&mut self, texture: &ID3D11Texture2D) -> Result<IMFSample, String> {
        let (w, h) = (self.target.0 as usize, self.target.1 as usize);
        unsafe {
            if self.staging.is_none() {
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
                self.staging = t;
            }
            let staging = self.staging.as_ref().unwrap();
            self.context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("map: {e}"))?;
            let size = w * h * 3 / 2;
            let buffer = MFCreateMemoryBuffer(size as u32).map_err(|e| e.to_string())?;
            let mut out = std::ptr::null_mut();
            let locked = buffer.Lock(&mut out, None, None);
            if locked.is_ok() {
                let src = mapped.pData as *const u8;
                let pitch = mapped.RowPitch as usize;
                for row in 0..h {
                    std::ptr::copy_nonoverlapping(src.add(row * pitch), out.add(row * w), w);
                }
                // The chroma plane follows the luma plane in the mapped surface.
                for row in 0..h / 2 {
                    std::ptr::copy_nonoverlapping(src.add((h + row) * pitch), out.add(w * h + row * w), w);
                }
                let _ = buffer.Unlock();
            }
            self.context.Unmap(staging, 0);
            locked.map_err(|e| e.to_string())?;
            buffer.SetCurrentLength(size as u32).map_err(|e| e.to_string())?;
            let sample = MFCreateSample().map_err(|e| e.to_string())?;
            sample.AddBuffer(&buffer).map_err(|e| e.to_string())?;
            Ok(sample)
        }
    }
}

fn create_texture(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D, String> {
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
        MiscFlags: 0,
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
