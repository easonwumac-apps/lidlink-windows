//! Software scaling and BGRA to NV12 conversion (BT.709, studio range) for hosts without a GPU video processor.

/// Box-averages a BGRA image down to the target size and writes NV12.
pub(crate) struct Scaler {
    src: (usize, usize),
    dst: (usize, usize),
    xs: Vec<(u32, u32)>,
    ys: Vec<(u32, u32)>,
    /// `recip[n]` is 65536 / n, for averaging a box of n pixels.
    recip: Vec<u32>,
    /// Per-channel sums of the current source rows, 4 entries per source pixel.
    columns: Vec<u32>,
    /// Two scaled RGB rows.
    rows: Vec<u8>,
}

/// Source range covering each of `count` target cells; adjacent ranges may overlap by one pixel.
fn spans(source: usize, count: usize) -> Vec<(u32, u32)> {
    (0..count)
        .map(|i| {
            let first = (i * source / count).min(source - 1);
            let last = ((i + 1) * source).div_ceil(count).clamp(first + 1, source);
            (first as u32, last as u32)
        })
        .collect()
}

impl Scaler {
    /// `dst` must have even sides and not exceed `src` (see `gpu::target_size`).
    pub fn new(src: (u32, u32), dst: (u32, u32)) -> Scaler {
        let (src, dst) = ((src.0 as usize, src.1 as usize), (dst.0 as usize, dst.1 as usize));
        let xs = spans(src.0, dst.0);
        let ys = spans(src.1, dst.1);
        let widest = xs.iter().map(|&(a, b)| b - a).max().unwrap_or(1) as usize;
        let tallest = ys.iter().map(|&(a, b)| b - a).max().unwrap_or(1) as usize;
        let recip = (0..=widest * tallest).map(|n| if n == 0 { 0 } else { (65536 + n as u32 / 2) / n as u32 }).collect();
        Scaler { src, dst, xs, ys, recip, columns: vec![0; src.0 * 4], rows: vec![0; dst.0 * 3 * 2] }
    }

    pub fn source_width(&self) -> usize {
        self.src.0
    }

    pub fn source_height(&self) -> usize {
        self.src.1
    }

    /// `bgra` holds `src.1` rows of `pitch` bytes; `nv12` is `dst.0 * dst.1 * 3 / 2` bytes, chroma stride `dst.0`.
    pub fn convert(&mut self, bgra: &[u8], pitch: usize, nv12: &mut [u8]) {
        let (dw, dh) = self.dst;
        debug_assert!(dw % 2 == 0 && dh % 2 == 0 && nv12.len() == dw * dh * 3 / 2);
        debug_assert!(pitch >= self.src.0 * 4 && bgra.len() >= pitch * (self.src.1 - 1) + self.src.0 * 4);
        let (luma, chroma) = nv12.split_at_mut(dw * dh);
        for pair in 0..dh / 2 {
            for k in 0..2 {
                self.scale_row(pair * 2 + k, bgra, pitch, k);
            }
            let (top, bottom) = self.rows.split_at(dw * 3);
            let luma_pair = &mut luma[pair * 2 * dw..(pair * 2 + 2) * dw];
            let (luma_top, luma_bottom) = luma_pair.split_at_mut(dw);
            for x in 0..dw {
                luma_top[x] = luma_of(&top[x * 3..x * 3 + 3]);
                luma_bottom[x] = luma_of(&bottom[x * 3..x * 3 + 3]);
            }
            let out = &mut chroma[pair * dw..(pair + 1) * dw];
            for x in (0..dw).step_by(2) {
                let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
                for p in [&top[x * 3..x * 3 + 6], &bottom[x * 3..x * 3 + 6]] {
                    r += p[0] as i32 + p[3] as i32;
                    g += p[1] as i32 + p[4] as i32;
                    b += p[2] as i32 + p[5] as i32;
                }
                let cb = (-6596 * r - 22189 * g + 28784 * b + (1 << 17)) >> 18;
                let cr = (28784 * r - 26145 * g - 2639 * b + (1 << 17)) >> 18;
                out[x] = (cb + 128).clamp(0, 255) as u8;
                out[x + 1] = (cr + 128).clamp(0, 255) as u8;
            }
        }
    }

    fn scale_row(&mut self, y: usize, bgra: &[u8], pitch: usize, slot: usize) {
        let (first, last) = self.ys[y];
        self.columns.fill(0);
        for r in first as usize..last as usize {
            let row = &bgra[r * pitch..r * pitch + self.src.0 * 4];
            for (sum, &v) in self.columns.iter_mut().zip(row) {
                *sum += v as u32;
            }
        }
        let height = last - first;
        let out = &mut self.rows[slot * self.dst.0 * 3..(slot + 1) * self.dst.0 * 3];
        for (x, &(a, b)) in self.xs.iter().enumerate() {
            let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
            for p in self.columns[a as usize * 4..b as usize * 4].chunks_exact(4) {
                sb += p[0];
                sg += p[1];
                sr += p[2];
            }
            let k = self.recip[((b - a) * height) as usize];
            out[x * 3] = ((sr * k + 32768) >> 16) as u8;
            out[x * 3 + 1] = ((sg * k + 32768) >> 16) as u8;
            out[x * 3 + 2] = ((sb * k + 32768) >> 16) as u8;
        }
    }
}

fn luma_of(rgb: &[u8]) -> u8 {
    ((11966 * rgb[0] as u32 + 40254 * rgb[1] as u32 + 4064 * rgb[2] as u32 + 32768) >> 16) as u8 + 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        (16.0 + 219.0 / 255.0 * y, 128.0 + 224.0 / 255.0 * (b - y) / 1.8556, 128.0 + 224.0 / 255.0 * (r - y) / 1.5748)
    }

    fn solid(w: usize, h: usize, pitch: usize, (r, g, b): (u8, u8, u8)) -> Vec<u8> {
        let mut data = vec![0xAB; pitch * h];
        for row in data.chunks_mut(pitch) {
            for p in row[..w * 4].chunks_exact_mut(4) {
                p.copy_from_slice(&[b, g, r, 255]);
            }
        }
        data
    }

    fn near(actual: u8, expected: f64) -> bool {
        (actual as f64 - expected).abs() <= 2.0
    }

    fn check(src: (u32, u32), dst: (u32, u32), pitch: usize) {
        for rgb in [(0, 0, 0), (255, 255, 255), (255, 0, 0), (0, 255, 0), (0, 0, 255), (200, 120, 30)] {
            let data = solid(src.0 as usize, src.1 as usize, pitch, rgb);
            let mut out = vec![0u8; (dst.0 * dst.1 * 3 / 2) as usize];
            Scaler::new(src, dst).convert(&data, pitch, &mut out);
            let (y, u, v) = reference(rgb.0 as f64, rgb.1 as f64, rgb.2 as f64);
            let (dw, dh) = (dst.0 as usize, dst.1 as usize);
            assert!(out[..dw * dh].iter().all(|&p| near(p, y)), "{src:?}->{dst:?} {rgb:?} Y expected {y}, got {}", out[0]);
            for pair in out[dw * dh..].chunks_exact(2) {
                assert!(near(pair[0], u) && near(pair[1], v), "{src:?}->{dst:?} {rgb:?} UV expected {u},{v}, got {pair:?}");
            }
        }
    }

    #[test]
    fn known_colours() {
        check((64, 48), (64, 48), 64 * 4);
        check((1920, 1080), (1280, 720), 1920 * 4);
    }

    #[test]
    fn odd_source_sizes_and_row_pitch() {
        check((1921, 1081), (1280, 720), 1921 * 4 + 52);
        check((101, 77), (50, 38), 101 * 4 + 12);
        check((7, 5), (6, 4), 7 * 4 + 4);
    }

    #[test]
    fn averages_and_keeps_regions_apart() {
        // Left half white, right half black, scaled 2:1: the halves stay white and black, the middle is not mixed.
        let (w, h, pitch) = (16usize, 8usize, 16 * 4 + 8);
        let mut data = vec![0u8; pitch * h];
        for row in data.chunks_mut(pitch) {
            for (x, p) in row[..w * 4].chunks_exact_mut(4).enumerate() {
                let v = if x < w / 2 { 255 } else { 0 };
                p.copy_from_slice(&[v, v, v, 255]);
            }
        }
        let mut out = vec![0u8; 8 * 4 * 3 / 2];
        Scaler::new((16, 8), (8, 4)).convert(&data, pitch, &mut out);
        assert_eq!(&out[..8], &[235, 235, 235, 235, 16, 16, 16, 16]);
        assert_eq!(&out[32..36], &[128, 128, 128, 128]);
    }

    #[test]
    fn fractional_ratio_averages_a_checkerboard() {
        let (w, h) = (30usize, 30usize);
        let mut data = vec![0u8; w * h * 4];
        for (i, p) in data.chunks_exact_mut(4).enumerate() {
            let v = if (i % w + i / w) % 2 == 0 { 255 } else { 0 };
            p.copy_from_slice(&[v, v, v, 255]);
        }
        let mut out = vec![0u8; 20 * 20 * 3 / 2];
        Scaler::new((30, 30), (20, 20)).convert(&data, w * 4, &mut out);
        let (mean, y) = (16.0 + 219.0 / 2.0, &out[..400]);
        let average = y.iter().map(|&p| p as f64).sum::<f64>() / 400.0;
        assert!((average - mean).abs() < 3.0, "average luma {average}");
        assert!(y.iter().all(|&p| (p as f64 - mean).abs() < 90.0));
    }
}
