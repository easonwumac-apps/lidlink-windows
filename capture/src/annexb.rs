//! Annex B access units from a Media Foundation encoder to the phone's `VideoPacket`.

use lidlink_core::wire::{annex_b_units, VideoPacket};

pub(crate) struct Converter {
    hevc: bool,
    /// VPS (HEVC only), SPS, PPS as last seen.
    sets: [Option<Vec<u8>>; 3],
}

impl Converter {
    pub fn new(hevc: bool) -> Self {
        Converter { hevc, sets: [None, None, None] }
    }

    fn kind(&self, unit: &[u8]) -> u8 {
        if self.hevc {
            (unit[0] >> 1) & 0x3f
        } else {
            unit[0] & 0x1f
        }
    }

    fn slot(&self, kind: u8) -> Option<usize> {
        match (self.hevc, kind) {
            (true, 32) => Some(0),
            (true, 33) | (false, 7) => Some(1),
            (true, 34) | (false, 8) => Some(2),
            _ => None,
        }
    }

    /// Remembers parameter sets from an encoder's sequence header.
    pub fn seed(&mut self, annex_b: &[u8]) {
        for unit in annex_b_units(annex_b) {
            if let Some(slot) = self.slot(self.kind(unit)) {
                self.sets[slot] = Some(unit.to_vec());
            }
        }
    }

    /// None when the access unit holds no picture, or it is a keyframe and a parameter set was never seen.
    pub fn convert(&mut self, annex_b: &[u8], time: i64) -> Option<VideoPacket> {
        let mut keyframe = false;
        let mut sample = Vec::with_capacity(annex_b.len());
        for unit in annex_b_units(annex_b) {
            let kind = self.kind(unit);
            if let Some(slot) = self.slot(kind) {
                self.sets[slot] = Some(unit.to_vec());
                continue;
            }
            let (aud, filler, idr) = if self.hevc { (35, 38, (16..=21).contains(&kind)) } else { (9, 12, kind == 5) };
            if kind == aud || kind == filler {
                continue;
            }
            keyframe |= idr;
            sample.extend_from_slice(&(unit.len() as u32).to_be_bytes());
            sample.extend_from_slice(unit);
        }
        if sample.is_empty() {
            return None;
        }
        let mut parameter_sets = Vec::new();
        if keyframe {
            let needed = if self.hevc { 0..3 } else { 1..3 };
            for slot in needed {
                match self.sets[slot].clone() {
                    Some(set) => parameter_sets.push(set),
                    None => {
                        crate::encoder::log("keyframe without parameter sets dropped");
                        return None;
                    }
                }
            }
        }
        Some(VideoPacket { keyframe, hevc: self.hevc, time, parameter_sets, sample })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: [u8; 4] = [0, 0, 0, 1];

    fn stream(units: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in units {
            out.extend_from_slice(&START);
            out.extend_from_slice(unit);
        }
        out
    }

    fn length_prefixed(units: &[&[u8]]) -> Vec<u8> {
        units.iter().flat_map(|u| (u.len() as u32).to_be_bytes().into_iter().chain(u.iter().copied())).collect()
    }

    #[test]
    fn h264_keyframe_carries_sets_and_drops_aud_and_filler() {
        let (aud, sps, pps, idr, sei) = (&[0x09, 0xf0][..], &[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9, 9][..], &[0x06, 5, 5][..]);
        let filler = &[0x0c, 0xff, 0xff][..];
        let mut c = Converter::new(false);
        let p = c.convert(&stream(&[aud, sps, pps, sei, idr, filler]), 42).unwrap();
        assert!(p.keyframe && !p.hevc);
        assert_eq!(p.time, 42);
        assert_eq!(p.parameter_sets, vec![sps.to_vec(), pps.to_vec()]);
        assert_eq!(p.sample, length_prefixed(&[sei, idr]));

        let slice = &[0x41, 7, 7][..];
        let p = c.convert(&stream(&[aud, slice]), 43).unwrap();
        assert!(!p.keyframe && p.parameter_sets.is_empty());
        assert_eq!(p.sample, length_prefixed(&[slice]));
    }

    #[test]
    fn hevc_keyframe_without_sets_reuses_the_cached_ones() {
        let (vps, sps, pps, idr, trail) = (&[0x40, 1, 1][..], &[0x42, 1, 2][..], &[0x44, 1, 3][..], &[0x26, 1, 4][..], &[0x02, 1, 5][..]);
        let mut c = Converter::new(true);
        assert!(c.convert(&stream(&[idr]), 0).is_none(), "keyframe before any parameter set");
        let p = c.convert(&stream(&[vps, sps, pps, idr]), 1).unwrap();
        assert!(p.keyframe && p.hevc);
        assert_eq!(p.parameter_sets, vec![vps.to_vec(), sps.to_vec(), pps.to_vec()]);
        let p = c.convert(&stream(&[trail]), 2).unwrap();
        assert!(!p.keyframe && p.parameter_sets.is_empty());
        let p = c.convert(&stream(&[idr]), 3).unwrap();
        assert_eq!(p.parameter_sets.len(), 3);
    }

    #[test]
    fn seed_supplies_sets_the_encoder_emits_once() {
        let (sps, pps, idr) = (&[0x67, 1][..], &[0x68, 2][..], &[0x65, 3][..]);
        let mut c = Converter::new(false);
        c.seed(&stream(&[sps, pps]));
        let p = c.convert(&stream(&[idr]), 0).unwrap();
        assert_eq!(p.parameter_sets, vec![sps.to_vec(), pps.to_vec()]);
    }
}
