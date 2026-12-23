//! One JPEG of a display: GDI BitBlt from the screen (no GPU, runs beside a VideoStream), WIC for scaling and encoding.

use std::mem::size_of;

use windows::{
    core::{w, GUID, PWSTR},
    Win32::{
        Foundation::{HGLOBAL, POINT},
        Graphics::{
            Gdi::*,
            Imaging::*,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, IStream, StructuredStorage::{CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2},
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STATFLAG_NONAME, STREAM_SEEK_SET,
            },
            Variant::VARIANT,
        },
        UI::WindowsAndMessaging::{DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON, ICONINFO},
    },
};

use crate::monitors::display_bounds;

/// Size after shrinking to at most `max_width` across, keeping the shape; never enlarged.
pub(crate) fn scaled_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    let max_width = max_width.max(1);
    if width <= max_width {
        return (width.max(1), height.max(1));
    }
    (max_width, ((height as u64 * max_width as u64 + width as u64 / 2) / width as u64).max(1) as u32)
}

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(None, self.0);
        }
    }
}

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

/// Tightly packed top-down BGRA of the rectangle, with the pointer drawn in when asked.
fn grab(x: i32, y: i32, width: i32, height: i32, cursor: bool) -> Option<Vec<u8>> {
    unsafe {
        let screen = ScreenDc(GetDC(None));
        if screen.0.is_invalid() {
            return None;
        }
        let memory = Dc(CreateCompatibleDC(Some(screen.0)));
        if memory.0.is_invalid() {
            return None;
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = Bitmap(CreateDIBSection(Some(screen.0), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?);
        if bits.is_null() {
            return None;
        }
        let previous = SelectObject(memory.0, bitmap.0.into());
        let copied = BitBlt(memory.0, 0, 0, width, height, Some(screen.0), x, y, SRCCOPY | CAPTUREBLT).is_ok();
        if copied && cursor {
            draw_cursor(memory.0, x, y);
        }
        SelectObject(memory.0, previous);
        if !copied {
            return None;
        }
        let _ = GdiFlush();
        Some(std::slice::from_raw_parts(bits as *const u8, width as usize * height as usize * 4).to_vec())
    }
}

unsafe fn draw_cursor(dc: HDC, origin_x: i32, origin_y: i32) {
    let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    if GetCursorInfo(&mut cursor).is_err() || cursor.flags != CURSOR_SHOWING {
        return;
    }
    let mut icon = ICONINFO::default();
    if GetIconInfo(cursor.hCursor.into(), &mut icon).is_err() {
        return;
    }
    let POINT { x, y } = cursor.ptScreenPos;
    let _ = DrawIconEx(dc, x - icon.xHotspot as i32 - origin_x, y - icon.yHotspot as i32 - origin_y, cursor.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
    let _ = DeleteObject(icon.hbmMask.into());
    let _ = DeleteObject(icon.hbmColor.into());
}

fn encode(bgra: &[u8], width: u32, height: u32, max_width: u32, quality: f32) -> windows::core::Result<Vec<u8>> {
    unsafe {
        // Already initialised in another mode is fine; the result is not needed.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = factory.CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat32bppBGR, width * 4, bgra)?;
        let (out_w, out_h) = scaled_size(width, height, max_width);
        let mut source: IWICBitmapSource = bitmap.into();
        if (out_w, out_h) != (width, height) {
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, out_w, out_h, WICBitmapInterpolationModeFant)?;
            source = scaler.into();
        }
        let stream: IStream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null::<GUID>())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        if let Some(options) = &options {
            let mut name = PROPBAG2 { pstrName: PWSTR(w!("ImageQuality").as_ptr() as *mut u16), ..Default::default() };
            let _ = options.Write(1, &mut name, &VARIANT::from(quality.clamp(0.0, 1.0)));
        }
        frame.Initialize(options.as_ref())?;
        frame.SetSize(out_w, out_h)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        read_all(&stream)
    }
}

pub(crate) fn icon_png(icon: HICON) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = factory.CreateBitmapFromHICON(icon)?;
        let stream: IStream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null::<GUID>())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        frame.Initialize(None)?;
        frame.WriteSource(&bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        read_all(&stream)
    }
}

unsafe fn read_all(stream: &IStream) -> windows::core::Result<Vec<u8>> {
    let mut stat = Default::default();
    stream.Stat(&mut stat, STATFLAG_NONAME)?;
    stream.Seek(0, STREAM_SEEK_SET, None)?;
    let mut bytes = vec![0u8; stat.cbSize as usize];
    let mut read = 0u32;
    stream.Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut read)).ok()?;
    bytes.truncate(read as usize);
    Ok(bytes)
}

fn still_with(display: u32, max_width: u32, quality: f32, cursor: bool) -> Option<Vec<u8>> {
    let rect = display_bounds(display)?;
    if rect.width <= 0 || rect.height <= 0 {
        return None;
    }
    let bgra = grab(rect.x, rect.y, rect.width, rect.height, cursor)?;
    encode(&bgra, rect.width as u32, rect.height as u32, max_width, quality).ok().filter(|jpeg| !jpeg.is_empty())
}

/// A JPEG of the display, at most `max_width` pixels across (never enlarged), without the pointer.
/// `quality` is 0.0 to 1.0. The process must be per-monitor DPI aware (`init_dpi_awareness`) for the rectangle to be right.
pub fn still(display: u32, max_width: u32, quality: f32) -> Option<Vec<u8>> {
    still_with(display, max_width, quality, false)
}

/// Like `still`, with the mouse pointer drawn in (the phone's screenshot for the assistant).
pub fn still_with_cursor(display: u32, max_width: u32, quality: f32) -> Option<Vec<u8>> {
    still_with(display, max_width, quality, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinks_keeping_shape() {
        assert_eq!(scaled_size(2560, 1440, 640), (640, 360));
        assert_eq!(scaled_size(1920, 1200, 640), (640, 400));
        assert_eq!(scaled_size(3440, 1440, 640), (640, 268));
    }

    #[test]
    fn never_enlarges() {
        assert_eq!(scaled_size(500, 300, 640), (500, 300));
        assert_eq!(scaled_size(640, 480, 640), (640, 480));
    }

    #[test]
    fn degenerate_sizes_stay_positive() {
        assert_eq!(scaled_size(10_000, 1, 640), (640, 1));
        assert_eq!(scaled_size(100, 100, 0), (1, 1));
    }
}
