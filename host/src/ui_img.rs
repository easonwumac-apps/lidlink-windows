//! Pictures for the window, decoded with WIC: the app icon (from the embedded .ico) and this PC's desktop wallpaper.

use crate::ui_draw::{Image, Pixels};
use windows::core::{GUID, HSTRING};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};

static ICO: &[u8] = include_bytes!("../../assets/lidlink.ico");
const THUMBNAIL: u32 = 480;

pub fn factory() -> windows::core::Result<IWICImagingFactory> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
    }
}

/// The frame as premultiplied BGRA, shrunk (keeping its shape) to at most `max` pixels across when given.
fn pixels(factory: &IWICImagingFactory, decoder: &IWICBitmapDecoder, max: Option<u32>) -> windows::core::Result<Pixels> {
    unsafe {
        let frame = decoder.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let mut source: IWICBitmapSource = frame.into();
        if let Some(max) = max.filter(|&m| w > m) {
            let (nw, nh) = (max, (h as u64 * max as u64 / w as u64).max(1) as u32);
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, nw, nh, WICBitmapInterpolationModeFant)?;
            source = scaler.into();
            (w, h) = (nw, nh);
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(&source, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut data = vec![0u8; (w * h * 4) as usize];
        converter.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
        Ok(Pixels { w, h, data })
    }
}

/// The largest picture in the .ico (a PNG), for the header.
pub fn icon() -> Option<Image> {
    let word = |at: usize| ICO.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let dword = |at: usize| ICO.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let count = word(4)?;
    // Entry width 0 means 256. (width, offset, size) of the biggest.
    let mut best = (0, 0, 0);
    for i in 0..count {
        let at = 6 + 16 * i;
        let width = match *ICO.get(at)? {
            0 => 256,
            w => w as usize,
        };
        if width > best.0 {
            best = (width, dword(at + 12)?, dword(at + 8)?);
        }
    }
    let (_, offset, size) = best;
    let png = ICO.get(offset..offset + size)?;
    unsafe {
        let factory = factory().ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(png).ok()?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null::<GUID>(), WICDecodeMetadataCacheOnDemand).ok()?;
        pixels(&factory, &decoder, None).ok().map(Image::new)
    }
}

/// The desktop picture as a small thumbnail; None for a solid colour or anything WIC cannot read.
pub fn wallpaper() -> Option<Image> {
    let mut buffer = [0u16; 260];
    unsafe {
        SystemParametersInfoW(SPI_GETDESKWALLPAPER, buffer.len() as u32, Some(buffer.as_mut_ptr().cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).ok()?;
    }
    let length = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    if length == 0 {
        return None;
    }
    wallpaper_file(&String::from_utf16_lossy(&buffer[..length]))
}

pub fn wallpaper_file(path: &str) -> Option<Image> {
    unsafe {
        let factory = factory().ok()?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        pixels(&factory, &decoder, Some(THUMBNAIL)).ok().map(Image::new)
    }
}
