//! PNG <-> Windows DIB, for pictures on the clipboard.

use std::io::Cursor;

/// The Mac host refuses pictures wider or taller than this when putting them on its clipboard.
pub const MAX_SIDE: u32 = 8000;
/// The wire frame limit (8 MB) less the 64 bytes the Mac keeps for framing.
pub const MAX_PNG: usize = 8_000_000 - 64;
/// A DIB bigger than this is not read: 8000 x 8000 x 4 bytes is the most a sendable picture can need.
pub const MAX_DIB: usize = 8000 * 8000 * 4 + 1024;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

pub fn is_png(bytes: &[u8]) -> bool {
    bytes.len() > SIGNATURE.len() && bytes[..8] == SIGNATURE
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    u32_at(b, at).map(|v| v as i32)
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

struct Channel {
    shift: u32,
    max: u32,
}

impl Channel {
    fn new(mask: u32) -> Channel {
        if mask == 0 {
            return Channel { shift: 0, max: 0 };
        }
        let shift = mask.trailing_zeros();
        Channel { shift, max: mask >> shift }
    }

    fn get(&self, pixel: u32) -> u8 {
        match self.max {
            0 => 0,
            255 => (pixel >> self.shift) as u8,
            max => ((((pixel >> self.shift) & max) as u64 * 255 + max as u64 / 2) / max as u64) as u8,
        }
    }
}

/// A packed DIB (header, then optional masks and palette, then bottom-up or top-down rows) as an 8-bit RGBA picture.
/// Only 24 and 32 bits per pixel; `None` for anything else, or a picture over `MAX_SIDE`.
fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header = u32_at(dib, 0)? as usize;
    if header < 40 {
        return None;
    }
    let width = i32_at(dib, 4)?;
    let height = i32_at(dib, 8)?;
    let bits = u16_at(dib, 14)?;
    let compression = u32_at(dib, 16)?;
    let colors = u32_at(dib, 32)? as usize;
    if width <= 0 || height == 0 || width as u32 > MAX_SIDE || height.unsigned_abs() > MAX_SIDE {
        return None;
    }
    if !(bits == 24 || bits == 32) || !matches!(compression, BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS) {
        return None;
    }
    let (w, h) = (width as usize, height.unsigned_abs() as usize);

    // Masks sit inside a V4/V5 header, or right after a plain 40-byte one.
    let mut offset = header;
    let masks = if compression == BI_RGB {
        None
    } else if header >= 52 {
        Some((u32_at(dib, 40)?, u32_at(dib, 44)?, u32_at(dib, 48)?, if header >= 56 { u32_at(dib, 52)? } else { 0 }))
    } else {
        let count = if compression == BI_ALPHABITFIELDS { 4 } else { 3 };
        offset += count * 4;
        Some((u32_at(dib, 40)?, u32_at(dib, 44)?, u32_at(dib, 48)?, if count == 4 { u32_at(dib, 52)? } else { 0 }))
    };
    offset += colors * 4;
    let stride = (w * bits as usize).div_ceil(32) * 4;
    let pixels = dib.get(offset..offset.checked_add(stride.checked_mul(h)?)?)?;

    let (r, g, b, a) = match masks {
        Some((r, g, b, a)) if bits == 32 => (Channel::new(r), Channel::new(g), Channel::new(b), Channel::new(a)),
        // BI_RGB: bytes are B, G, R, and a fourth that only a V4/V5 header can claim as alpha.
        _ => (Channel::new(0xFF0000), Channel::new(0xFF00), Channel::new(0xFF), Channel::new(if header >= 108 { 0xFF00_0000 } else { 0 })),
    };

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        // Bottom-up unless the height is negative.
        let row = &pixels[(if height > 0 { h - 1 - y } else { y }) * stride..][..stride];
        let out = &mut rgba[y * w * 4..][..w * 4];
        for x in 0..w {
            let (px, alpha_here) = if bits == 32 {
                (u32::from_le_bytes([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]), true)
            } else {
                (u32::from_le_bytes([row[x * 3], row[x * 3 + 1], row[x * 3 + 2], 0]), false)
            };
            let o = &mut out[x * 4..x * 4 + 4];
            o[0] = r.get(px);
            o[1] = g.get(px);
            o[2] = b.get(px);
            o[3] = if alpha_here && a.max != 0 { a.get(px) } else { 255 };
        }
    }
    // Programs that fill the fourth byte with zero mean "no alpha", not "invisible".
    if bits == 32 && a.max != 0 && rgba.chunks_exact(4).all(|p| p[3] == 0) {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some((w as u32, h as u32, rgba))
}

/// A clipboard DIB or DIBV5 (without the file header) as a PNG, `None` when unsupported or too big to send.
pub fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    let (w, h, rgba) = dib_to_rgba(dib)?;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgba).ok()?;
    writer.finish().ok()?;
    (out.len() <= MAX_PNG).then_some(out)
}

fn png_to_rgba(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if !is_png(data) {
        return None;
    }
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: MAX_DIB });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    // A small file that claims a huge picture is refused from its header, before decoding.
    let (w, h) = (reader.info().width, reader.info().height);
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let pixels = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => pixels.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => pixels.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some((info.width, info.height, rgba))
}

/// A PNG as a packed bottom-up 32-bit DIB (CF_DIB) for programs that do not read "PNG".
/// Transparent areas are flattened onto white, because a plain CF_DIB has no alpha.
pub fn png_to_dib(data: &[u8]) -> Option<Vec<u8>> {
    let (w, h, rgba) = png_to_rgba(data)?;
    let (wu, hu) = (w as usize, h as usize);
    let size = wu * hu * 4;
    let mut dib = Vec::with_capacity(40 + size);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&(h as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&BI_RGB.to_le_bytes());
    dib.extend_from_slice(&(size as u32).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]);
    for y in (0..hu).rev() {
        for p in rgba[y * wu * 4..][..wu * 4].chunks_exact(4) {
            let a = p[3] as u32;
            let flat = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
            dib.extend_from_slice(&[flat(p[2]), flat(p[1]), flat(p[0]), 255]);
        }
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(color);
        e.set_depth(png::BitDepth::Eight);
        let mut writer = e.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        out
    }

    fn header(size: u32, w: i32, h: i32, bits: u16, compression: u32, colors: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&size.to_le_bytes());
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(&compression.to_le_bytes());
        v.extend_from_slice(&[0; 12]);
        v.extend_from_slice(&colors.to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        v
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        png_to_rgba(png).unwrap()
    }

    #[test]
    fn png_becomes_a_bottom_up_dib_and_back() {
        // Two pixels wide, two tall: red, green / blue, half-transparent white.
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128];
        let dib = png_to_dib(&encode(2, 2, png::ColorType::Rgba, &rgba)).unwrap();
        assert_eq!(&dib[..4], &40u32.to_le_bytes());
        // First stored row is the bottom one, in B, G, R, A order.
        assert_eq!(&dib[40..44], &[255, 0, 0, 255]);
        let back = dib_to_png(&dib).unwrap();
        let (w, h, px) = decode(&back);
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[..12], &rgba[..12]);
        assert_eq!(&px[12..], &[255, 255, 255, 255]);
    }

    #[test]
    fn grey_and_sixteen_bit_pictures_decode() {
        let (_, _, px) = decode(&encode(1, 1, png::ColorType::Grayscale, &[7]));
        assert_eq!(px, [7, 7, 7, 255]);
        let (_, _, px) = decode(&encode(1, 1, png::ColorType::GrayscaleAlpha, &[7, 9]));
        assert_eq!(px, [7, 7, 7, 9]);
    }

    #[test]
    fn plain_24_bit_rows_are_padded_and_top_down_is_honoured() {
        // 1 pixel wide: each row is 3 bytes + 1 padding. Bottom-up: row 0 stored is the bottom row.
        let mut dib = header(40, 1, 2, 24, BI_RGB, 0);
        dib.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        let (_, _, px) = dib_to_rgba(&dib).unwrap();
        assert_eq!(px, [6, 5, 4, 255, 3, 2, 1, 255]);
        let mut dib = header(40, 1, -2, 24, BI_RGB, 0);
        dib.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        let (_, _, px) = dib_to_rgba(&dib).unwrap();
        assert_eq!(px, [3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn bitfields_masks_and_alpha_are_read() {
        // A V5-sized header with BGRA masks, as Windows makes for screenshots.
        let mut dib = header(124, 1, 1, 32, BI_BITFIELDS, 0);
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        dib.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
        dib.resize(124, 0);
        dib.extend_from_slice(&[30, 20, 10, 200]);
        assert_eq!(dib_to_rgba(&dib).unwrap().2, [10, 20, 30, 200]);
        // Masks after a 40-byte header, a 10-bit channel scaled to 8 bits (10 bits of red).
        let mut dib = header(40, 1, 1, 32, BI_BITFIELDS, 0);
        for m in [0x3FFu32 << 22, 0x0000_0000, 0x0000_00FF] {
            dib.extend_from_slice(&m.to_le_bytes());
        }
        dib.extend_from_slice(&(0x3FFu32 << 22).to_le_bytes());
        assert_eq!(dib_to_rgba(&dib).unwrap().2, [255, 0, 0, 255]);
    }

    #[test]
    fn an_all_zero_fourth_byte_means_opaque() {
        let mut dib = header(124, 1, 1, 32, BI_BITFIELDS, 0);
        for m in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            dib.extend_from_slice(&m.to_le_bytes());
        }
        dib.resize(124, 0);
        dib.extend_from_slice(&[3, 2, 1, 0]);
        assert_eq!(dib_to_rgba(&dib).unwrap().2, [1, 2, 3, 255]);
    }

    #[test]
    fn unsupported_and_oversized_input_is_refused() {
        assert!(dib_to_png(&[]).is_none());
        assert!(dib_to_png(&header(40, 1, 1, 8, BI_RGB, 0)).is_none());
        // Pixel data is shorter than the header claims.
        assert!(dib_to_png(&header(40, 2, 2, 32, BI_RGB, 0)).is_none());
        assert!(dib_to_png(&header(40, 8001, 1, 24, BI_RGB, 0)).is_none());
        assert!(png_to_dib(b"not a png at all").is_none());
        // A PNG whose header claims a huge picture is refused before it is decoded.
        let mut big = encode(1, 1, png::ColorType::Grayscale, &[0]);
        big[16..20].copy_from_slice(&9000u32.to_be_bytes());
        assert!(png_to_dib(&big).is_none());
    }
}
