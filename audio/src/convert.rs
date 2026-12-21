//! Turns whatever the audio engine mixes into 48 kHz stereo packets of 480 frames, 16-bit little endian.

use lidlink_core::wire::audio::{self, CHANNELS, FRAMES, PCM_COOKIE, SAMPLE_RATE};

/// Same 1.4 dB of headroom as the Mac host, so loud passages stay clear of the clamp.
const HEADROOM: f32 = 0.85;
const CENTER: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    Float32,
    Int16,
    Int24,
    Int32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub rate: u32,
    pub channels: usize,
    pub sample: Sample,
}

impl Format {
    pub fn bytes_per_frame(&self) -> usize {
        self.channels
            * match self.sample {
                Sample::Int16 => 2,
                Sample::Int24 => 3,
                Sample::Float32 | Sample::Int32 => 4,
            }
    }

    fn frame(&self, bytes: &[u8], out: &mut Vec<f32>) {
        let step = self.bytes_per_frame() / self.channels;
        out.clear();
        for c in 0..self.channels {
            let b = &bytes[c * step..(c + 1) * step];
            out.push(match self.sample {
                Sample::Float32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                Sample::Int16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0,
                Sample::Int24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
                Sample::Int32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            });
        }
    }

    fn stereo(&self, s: &[f32]) -> [f32; 2] {
        match self.channels {
            1 => [s[0], s[0]],
            2 => [s[0], s[1]],
            4 => [s[0] + CENTER * s[2], s[1] + CENTER * s[3]],
            n if n >= 6 => {
                // FL FR FC LFE BL BR [SL SR]; the LFE channel is left out.
                let (mut l, mut r) = (s[0] + CENTER * s[2] + CENTER * s[4], s[1] + CENTER * s[2] + CENTER * s[5]);
                if n >= 8 {
                    l += CENTER * s[6];
                    r += CENTER * s[7];
                }
                [l, r]
            }
            _ => [s[0], s[1]],
        }
    }
}

pub struct Converter {
    format: Format,
    /// Stereo frames waiting for the resampler; the first one is the frame before `pos`.
    input: Vec<[f32; 2]>,
    pos: f64,
    pcm: Vec<u8>,
    scratch: Vec<f32>,
}

impl Converter {
    pub fn new(format: Format) -> Converter {
        Converter { format, input: Vec::new(), pos: 0.0, pcm: Vec::new(), scratch: Vec::new() }
    }

    /// `data` holds whole frames in the mix format; `None` means a silent buffer of `frames` frames.
    pub fn push(&mut self, data: Option<&[u8]>, frames: usize) {
        let f = self.format;
        let bpf = f.bytes_per_frame();
        for i in 0..frames {
            let st = match data {
                Some(d) => {
                    f.frame(&d[i * bpf..(i + 1) * bpf], &mut self.scratch);
                    f.stereo(&self.scratch)
                }
                None => [0.0, 0.0],
            };
            if f.rate == SAMPLE_RATE {
                self.emit(st);
            } else {
                self.input.push(st);
            }
        }
        if f.rate != SAMPLE_RATE {
            self.resample();
        }
    }

    fn resample(&mut self) {
        let step = self.format.rate as f64 / SAMPLE_RATE as f64;
        while self.pos + 1.0 < self.input.len() as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (self.input[i], self.input[i + 1]);
            self.emit([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            self.pos += step;
        }
        let used = (self.pos as usize).min(self.input.len().saturating_sub(1));
        self.input.drain(..used);
        self.pos -= used as f64;
    }

    fn emit(&mut self, frame: [f32; 2]) {
        for v in frame {
            let v = (v * HEADROOM).clamp(-1.0, 1.0);
            self.pcm.extend_from_slice(&((v * 32_767.0) as i16).to_le_bytes());
        }
    }

    /// Complete packets so far. More than `keep` of them means the reader fell behind: the oldest are dropped.
    pub fn take(&mut self, keep: usize) -> Vec<Vec<u8>> {
        let size = FRAMES * CHANNELS as usize * 2;
        let count = self.pcm.len() / size;
        let skip = count.saturating_sub(keep);
        let packets = self.pcm[skip * size..count * size].chunks(size).map(|c| audio::packet(PCM_COOKIE, c)).collect();
        self.pcm.drain(..count * size);
        packets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F32_STEREO: Format = Format { rate: 48_000, channels: 2, sample: Sample::Float32 };

    fn f32_bytes(frames: &[[f32; 2]]) -> Vec<u8> {
        frames.iter().flatten().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn samples(packet: &[u8]) -> Vec<i16> {
        packet[1 + PCM_COOKIE.len()..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
    }

    #[test]
    fn float_stereo_gets_headroom_and_clamp() {
        let mut c = Converter::new(F32_STEREO);
        let mut frames = vec![[0.0f32, 0.0]; FRAMES];
        frames[0] = [1.0, -1.0];
        frames[1] = [4.0, -4.0];
        frames[2] = [0.5, 0.0];
        c.push(Some(&f32_bytes(&frames)), FRAMES);
        let packets = c.take(10);
        assert_eq!(packets.len(), 1);
        let p = &packets[0];
        assert_eq!(p.len(), 1 + 5 + 1920);
        assert_eq!(&p[..6], b"\x05pcm16");
        let s = samples(p);
        assert_eq!(s[0], (0.85f32 * 32_767.0) as i16);
        assert_eq!(s[1], -(0.85f32 * 32_767.0) as i16);
        assert_eq!((s[2], s[3]), (32_767, -32_767));
        assert_eq!(s[4], (0.425f32 * 32_767.0) as i16);
    }

    #[test]
    fn full_scale_int16_stays_in_range() {
        let mut c = Converter::new(Format { sample: Sample::Int16, ..F32_STEREO });
        let bytes: Vec<u8> = (0..FRAMES * 2).flat_map(|_| i16::MIN.to_le_bytes()).collect();
        c.push(Some(&bytes), FRAMES);
        assert!(samples(&c.take(1)[0]).iter().all(|&v| v == -27_851));
    }

    #[test]
    fn mono_44100_becomes_stereo_48000() {
        let mut c = Converter::new(Format { rate: 44_100, channels: 1, sample: Sample::Int16 });
        let input = 44_100;
        let bytes: Vec<u8> = (0..input).flat_map(|_| 16_384i16.to_le_bytes()).collect();
        c.push(Some(&bytes), input);
        let packets = c.take(usize::MAX);
        // One second in is about one second out, less the frame the resampler keeps back.
        assert!((99..=100).contains(&packets.len()), "{}", packets.len());
        let s = samples(&packets[50]);
        let expected = (0.5f32 * 0.85 * 32_767.0) as i16;
        assert!(s.iter().all(|&v| v == expected));
    }

    #[test]
    fn resampling_across_chunks_matches_one_chunk() {
        let format = Format { rate: 44_100, channels: 1, sample: Sample::Int16 };
        let wave: Vec<u8> = (0..4410).map(|i| (((i as f32) * 0.05).sin() * 20_000.0) as i16).flat_map(|v| v.to_le_bytes()).collect();
        let mut whole = Converter::new(format);
        whole.push(Some(&wave), 4410);
        let mut parts = Converter::new(format);
        for chunk in wave.chunks(2 * 441 + 6) {
            parts.push(Some(chunk), chunk.len() / 2);
        }
        let (a, b) = (whole.take(usize::MAX), parts.take(usize::MAX));
        assert_eq!(a, b);
        assert_eq!(a.len(), 9);
    }

    #[test]
    fn packets_are_exact_across_uneven_chunks() {
        let mut c = Converter::new(F32_STEREO);
        let mut total = 0;
        for n in [100usize, 379, 1, 960, 481, 33] {
            c.push(Some(&f32_bytes(&vec![[0.1, 0.2]; n])), n);
            for p in c.take(100) {
                assert_eq!(p.len(), 1 + 5 + 1920);
                total += 1;
            }
        }
        assert_eq!(total, (100 + 379 + 1 + 960 + 481 + 33) / FRAMES);
    }

    #[test]
    fn silent_buffers_are_zeros() {
        let mut c = Converter::new(F32_STEREO);
        c.push(None, FRAMES);
        assert!(samples(&c.take(1)[0]).iter().all(|&v| v == 0));
    }

    #[test]
    fn surround_is_folded_down() {
        let mut c = Converter::new(Format { rate: 48_000, channels: 6, sample: Sample::Float32 });
        let frame = [0.2f32, 0.1, 0.4, 0.9, 0.0, 0.0];
        let bytes: Vec<u8> = (0..FRAMES).flat_map(|_| frame).flat_map(|v| v.to_le_bytes()).collect();
        c.push(Some(&bytes), FRAMES);
        let s = samples(&c.take(1)[0]);
        assert_eq!(s[0], ((0.2 + CENTER * 0.4) * 0.85 * 32_767.0) as i16);
        assert_eq!(s[1], ((0.1 + CENTER * 0.4) * 0.85 * 32_767.0) as i16);
    }

    #[test]
    fn int24_and_int32_scale_to_full_range() {
        let mut c = Converter::new(Format { rate: 48_000, channels: 2, sample: Sample::Int24 });
        let bytes: Vec<u8> = (0..FRAMES * 2).flat_map(|_| [0x00, 0x00, 0x40]).collect();
        c.push(Some(&bytes), FRAMES);
        assert_eq!(samples(&c.take(1)[0])[0], (0.5f32 * 0.85 * 32_767.0) as i16);
        let mut c = Converter::new(Format { rate: 48_000, channels: 2, sample: Sample::Int32 });
        let bytes: Vec<u8> = (0..FRAMES * 2).flat_map(|_| 0x4000_0000i32.to_le_bytes()).collect();
        c.push(Some(&bytes), FRAMES);
        assert_eq!(samples(&c.take(1)[0])[0], (0.5f32 * 0.85 * 32_767.0) as i16);
    }

    #[test]
    fn backlog_keeps_the_newest_packets() {
        let mut c = Converter::new(F32_STEREO);
        for k in 0..30 {
            let v = k as f32 / 100.0;
            c.push(Some(&f32_bytes(&vec![[v, v]; FRAMES])), FRAMES);
        }
        let packets = c.take(10);
        assert_eq!(packets.len(), 10);
        assert_eq!(samples(&packets[9])[0], (0.29f32 * 0.85 * 32_767.0) as i16);
        assert_eq!(samples(&packets[0])[0], (0.20f32 * 0.85 * 32_767.0) as i16);
        assert!(c.take(10).is_empty());
    }
}
