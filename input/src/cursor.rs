use lidlink_core::wire::{CursorImage, CursorState};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetObjectW, MonitorFromPoint, ReleaseDC, SelectObject,
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON, ICONINFO,
};

const TICK: Duration = Duration::from_micros(16_667);
/// The shape is checked every this many ticks (about 10 a second).
const IMAGE_EVERY: u32 = 6;

pub struct CursorWatch {
    stop: Arc<AtomicBool>,
    resend: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CursorWatch {
    /// Polls the pointer ~60 times a second on its own thread. `locate`: a virtual-desktop pixel to (display id, x share, y share).
    /// `on_state` only when the state changes; `on_image` when the shape changes (checked ~10 times a second).
    pub fn start(
        locate: Box<dyn Fn(i32, i32) -> Option<(u32, f32, f32)> + Send>,
        on_state: Box<dyn FnMut(CursorState) + Send>,
        on_image: Box<dyn FnMut(CursorImage) + Send>,
    ) -> CursorWatch {
        let stop = Arc::new(AtomicBool::new(false));
        let resend = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, resend) = (stop.clone(), resend.clone());
            std::thread::Builder::new()
                .name("cursor-watch".into())
                .spawn(move || run(stop, resend, locate, on_state, on_image))
                .ok()
        };
        CursorWatch { stop, resend, thread }
    }

    /// Send the current state and shape again on the next tick (a phone just joined).
    pub fn resend(&self) {
        self.resend.store(true, Ordering::SeqCst);
    }
}

impl Drop for CursorWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    stop: Arc<AtomicBool>,
    resend: Arc<AtomicBool>,
    locate: Box<dyn Fn(i32, i32) -> Option<(u32, f32, f32)> + Send>,
    mut on_state: Box<dyn FnMut(CursorState) + Send>,
    mut on_image: Box<dyn FnMut(CursorImage) + Send>,
) {
    unsafe {
        timeBeginPeriod(1);
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut last_state: Option<CursorState> = None;
    let mut last_cursor: Option<isize> = None;
    let mut ticks = 0u32;
    let mut next = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let forced = resend.swap(false, Ordering::SeqCst);
        if forced {
            last_state = None;
            last_cursor = None;
            ticks = 0;
        }
        let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        // Fails on the secure desktop; the next tick tries again.
        if unsafe { GetCursorInfo(&mut info) }.is_ok() {
            if let Some((display, x, y)) = locate(info.ptScreenPos.x, info.ptScreenPos.y) {
                let state = CursorState { display, x, y, visible: info.flags.0 & CURSOR_SHOWING.0 != 0 };
                if last_state != Some(state) {
                    last_state = Some(state);
                    on_state(state);
                }
            }
            if ticks % IMAGE_EVERY == 0 && !info.hCursor.is_invalid() {
                let handle = info.hCursor.0 as isize;
                if last_cursor != Some(handle) {
                    if let Some(image) = render(info.hCursor.0, info.ptScreenPos) {
                        last_cursor = Some(handle);
                        on_image(image);
                    }
                }
            }
        }
        ticks = ticks.wrapping_add(1);
        next += TICK;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
    unsafe { timeEndPeriod(1) };
}

struct Dib {
    dc: windows::Win32::Graphics::Gdi::HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Dib {
    fn new(width: i32, height: i32) -> Option<Dib> {
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            let header = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap.into());
            Some(Dib { dc, bitmap, old, bits: bits as *mut u8, width, height })
        }
    }

    fn fill(&mut self, value: u8) {
        unsafe { std::ptr::write_bytes(self.bits, value, (self.width * self.height * 4) as usize) };
    }

    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.width * self.height * 4) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The cursor's pixel size and hot spot, from its mask bitmap (a monochrome cursor's mask holds AND over XOR).
fn cursor_geometry(icon: HICON) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let color = !info.hbmColor.is_invalid();
        let measured = if color { info.hbmColor } else { info.hbmMask };
        let mut bitmap = BITMAP::default();
        let got = GetObjectW(measured.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bitmap as *mut _ as *mut c_void));
        if color {
            let _ = DeleteObject(info.hbmColor.into());
        }
        let _ = DeleteObject(info.hbmMask.into());
        if got == 0 {
            return None;
        }
        let height = if color { bitmap.bmHeight } else { bitmap.bmHeight / 2 };
        Some((bitmap.bmWidth, height, info.xHotspot as i32, info.yHotspot as i32))
    }
}

fn dpi_scale(at: POINT) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(96) as f32 / 96.0
}

fn render(cursor: *mut c_void, at: POINT) -> Option<CursorImage> {
    let icon = HICON(cursor);
    let (width, height, hot_x, hot_y) = cursor_geometry(icon)?;
    if width <= 0 || height <= 0 || width > 512 || height > 512 {
        return None;
    }
    let mut over_black = Dib::new(width, height)?;
    let mut over_white = Dib::new(width, height)?;
    over_black.fill(0x00);
    over_white.fill(0xFF);
    unsafe {
        for dib in [&over_black, &over_white] {
            DrawIconEx(dib.dc, 0, 0, icon, width, height, 0, None, DI_NORMAL).ok()?;
        }
    }
    let rgba = matte(over_black.pixels(), over_white.pixels());
    let scale = dpi_scale(at);
    let factor = 2.0 / scale;
    let out_w = ((width as f32 * factor).round() as u32).max(1);
    let out_h = ((height as f32 * factor).round() as u32).max(1);
    let scaled = resize(&rgba, width as u32, height as u32, out_w, out_h);
    let png = encode_png(&scaled, out_w, out_h)?;
    Some(CursorImage { hot_x: hot_x as f32 / scale, hot_y: hot_y as f32 / scale, png })
}

/// Straight-alpha RGBA from the same cursor drawn on black and on white (BGRA in, RGBA out).
/// This covers alpha cursors and AND/XOR cursors alike; a pixel that inverts the screen comes out black.
pub(crate) fn matte(black: &[u8], white: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(black.len());
    for (b, w) in black.chunks_exact(4).zip(white.chunks_exact(4)) {
        let spread = (0..3).map(|i| w[i] as i32 - b[i] as i32).sum::<i32>() as f32 / 3.0;
        if spread < -64.0 {
            out.extend_from_slice(&[0, 0, 0, 255]);
            continue;
        }
        let alpha = (1.0 - spread / 255.0).clamp(0.0, 1.0);
        if alpha < 1.0 / 512.0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let colour = |v: u8| ((v as f32 / alpha).round().clamp(0.0, 255.0)) as u8;
        out.extend_from_slice(&[colour(b[2]), colour(b[1]), colour(b[0]), (alpha * 255.0).round() as u8]);
    }
    out
}

/// Bilinear resize of straight-alpha RGBA, averaging in premultiplied space.
pub(crate) fn resize(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut out = Vec::with_capacity((dw * dh * 4) as usize);
    let pixel = |x: i32, y: i32| -> [f32; 4] {
        let x = x.clamp(0, sw as i32 - 1) as usize;
        let y = y.clamp(0, sh as i32 - 1) as usize;
        let p = &src[(y * sw as usize + x) * 4..][..4];
        let a = p[3] as f32 / 255.0;
        [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a]
    };
    for dy in 0..dh {
        let sy = (dy as f32 + 0.5) * sh as f32 / dh as f32 - 0.5;
        let y0 = sy.floor();
        let fy = sy - y0;
        for dx in 0..dw {
            let sx = (dx as f32 + 0.5) * sw as f32 / dw as f32 - 0.5;
            let x0 = sx.floor();
            let fx = sx - x0;
            let mut acc = [0f32; 4];
            for (ox, oy, weight) in [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)] {
                let p = pixel(x0 as i32 + ox, y0 as i32 + oy);
                for i in 0..4 {
                    acc[i] += p[i] * weight;
                }
            }
            let a = acc[3];
            if a <= 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let c = |v: f32| (v / a).round().clamp(0.0, 255.0) as u8;
                out.extend_from_slice(&[c(acc[0]), c(acc[1]), c(acc[2]), (a * 255.0).round() as u8]);
            }
        }
    }
    out
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matte_recovers_alpha_colour_and_inversion() {
        // BGRA pixels: opaque red, half-transparent white, nothing, inverting.
        let black = [0, 0, 255, 0, 128, 128, 128, 0, 0, 0, 0, 0, 255, 255, 255, 0];
        let white = [0, 0, 255, 0, 255, 255, 255, 0, 255, 255, 255, 0, 0, 0, 0, 0];
        let out = matte(&black, &white);
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);
        assert_eq!(out[7], 128);
        assert!(out[4] >= 254);
        assert_eq!(&out[8..12], &[0, 0, 0, 0]);
        assert_eq!(&out[12..16], &[0, 0, 0, 255]);
    }

    #[test]
    fn resize_doubles_and_keeps_transparency() {
        let src = [255, 0, 0, 255, 0, 0, 0, 0];
        let out = resize(&src, 2, 1, 4, 2);
        assert_eq!(out.len(), 4 * 2 * 4);
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);
        assert_eq!(&out[12..16], &[0, 0, 0, 0]);
        assert!(out.chunks(4).all(|p| p[3] == 0 || p[0] == 255));
    }
}
