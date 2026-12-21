//! The picture's own UDP path: 16-byte header (also authenticated), then the
//! ChaCha20-Poly1305 sealed shard as CryptoKit's `combined` (12-byte nonce, ciphertext, 16-byte tag).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SHARD_SIZE: usize = 1100;
pub const GROUP_SIZE: usize = 8;
pub const HEADER_SIZE: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Data = 1,
    Parity = 2,
    Probe = 3,
    Answer = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub display: u32,
    pub frame: u32,
    pub index: u16,
    pub data_count: u16,
    pub parity_count: u8,
    pub keyframe: bool,
}

impl Header {
    pub fn signal(kind: Kind, frame: u32) -> Header {
        Header { kind, display: 0, frame, index: 0, data_count: 0, parity_count: 0, keyframe: false }
    }

    pub fn encoded(&self) -> [u8; HEADER_SIZE] {
        let mut d = [0u8; HEADER_SIZE];
        d[0] = 0x4C;
        d[1] = self.kind as u8;
        d[2..6].copy_from_slice(&self.display.to_be_bytes());
        d[6..10].copy_from_slice(&self.frame.to_be_bytes());
        d[10..12].copy_from_slice(&self.index.to_be_bytes());
        d[12..14].copy_from_slice(&self.data_count.to_be_bytes());
        d[14] = self.parity_count;
        d[15] = self.keyframe as u8;
        d
    }

    pub fn decode(d: &[u8]) -> Option<Header> {
        if d.len() < HEADER_SIZE || d[0] != 0x4C {
            return None;
        }
        let kind = match d[1] {
            1 => Kind::Data,
            2 => Kind::Parity,
            3 => Kind::Probe,
            4 => Kind::Answer,
            _ => return None,
        };
        Some(Header {
            kind,
            display: u32::from_be_bytes(d[2..6].try_into().unwrap()),
            frame: u32::from_be_bytes(d[6..10].try_into().unwrap()),
            index: u16::from_be_bytes(d[10..12].try_into().unwrap()),
            data_count: u16::from_be_bytes(d[12..14].try_into().unwrap()),
            parity_count: d[14],
            keyframe: d[15] & 1 == 1,
        })
    }
}

/// Seals with the link's session key; the nonce is the sender's direction byte, three zeros and a counter.
pub struct Sealer {
    cipher: ChaCha20Poly1305,
    direction: u8,
    counter: AtomicU64,
}

impl Sealer {
    /// `sender`: the computer's side (direction 1); the phone seals with 2.
    pub fn new(key: &[u8], sender: bool) -> Option<Sealer> {
        (key.len() == 32).then(|| Sealer {
            cipher: ChaCha20Poly1305::new(Key::from_slice(key)),
            direction: if sender { 1 } else { 2 },
            counter: AtomicU64::new(0),
        })
    }

    pub fn seal(&self, header: &Header, body: &[u8]) -> Vec<u8> {
        let count = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        let mut nonce = [0u8; 12];
        nonce[0] = self.direction;
        nonce[4..].copy_from_slice(&count.to_be_bytes());
        let aad = header.encoded();
        let sealed = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: body, aad: &aad })
            .expect("chacha20poly1305 seals any length");
        let mut packet = Vec::with_capacity(HEADER_SIZE + 12 + sealed.len());
        packet.extend_from_slice(&aad);
        packet.extend_from_slice(&nonce);
        packet.extend_from_slice(&sealed);
        packet
    }

    pub fn open(&self, packet: &[u8]) -> Option<(Header, Vec<u8>)> {
        if packet.len() <= HEADER_SIZE + 28 {
            return None;
        }
        let header = Header::decode(packet)?;
        let (aad, rest) = packet.split_at(HEADER_SIZE);
        let (nonce, sealed) = rest.split_at(12);
        let body = self.cipher.decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad }).ok()?;
        Some((header, body))
    }
}

/// One frame as data shards (a 4-byte length prefix, then the payload, zero-padded), then one XOR parity shard per
/// `GROUP_SIZE` data shards.
pub fn shards(payload: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut framed = Vec::with_capacity(payload.len() + 4);
    framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    framed.extend_from_slice(payload);
    let data: Vec<Vec<u8>> = framed
        .chunks(SHARD_SIZE)
        .map(|chunk| {
            let mut shard = chunk.to_vec();
            shard.resize(SHARD_SIZE, 0);
            shard
        })
        .collect();
    let parity = data.chunks(GROUP_SIZE).map(|group| xor(group.iter())).collect();
    (data, parity)
}

pub fn xor<'a>(shards: impl Iterator<Item = &'a Vec<u8>>) -> Vec<u8> {
    let mut out = vec![0u8; SHARD_SIZE];
    for shard in shards {
        for (o, b) in out.iter_mut().zip(shard.iter()) {
            *o ^= b;
        }
    }
    out
}

/// Collects one frame's shards (the phone's side, for the test client).
pub struct Assembly {
    pub data_count: usize,
    pub data: std::collections::HashMap<usize, Vec<u8>>,
    pub parity: std::collections::HashMap<usize, Vec<u8>>,
}

impl Assembly {
    pub fn new(data_count: usize) -> Self {
        Assembly { data_count, data: Default::default(), parity: Default::default() }
    }

    pub fn add(&mut self, header: &Header, body: Vec<u8>) {
        let index = header.index as usize;
        if index < self.data_count {
            self.data.insert(index, body);
        } else {
            self.parity.insert(index - self.data_count, body);
        }
    }

    pub fn payload(&mut self) -> Option<Vec<u8>> {
        if self.data.len() < self.data_count {
            for group in 0..self.data_count.div_ceil(GROUP_SIZE) {
                let range = group * GROUP_SIZE..((group + 1) * GROUP_SIZE).min(self.data_count);
                let missing: Vec<usize> = range.clone().filter(|i| !self.data.contains_key(i)).collect();
                if missing.len() != 1 {
                    continue;
                }
                let Some(parity) = self.parity.get(&group) else { continue };
                let present: Vec<&Vec<u8>> = range.filter_map(|i| self.data.get(&i)).chain(std::iter::once(parity)).collect();
                let rebuilt = xor(present.into_iter());
                self.data.insert(missing[0], rebuilt);
            }
        }
        if self.data.len() != self.data_count {
            return None;
        }
        let mut framed = Vec::with_capacity(self.data_count * SHARD_SIZE);
        for i in 0..self.data_count {
            framed.extend_from_slice(&self.data[&i]);
        }
        let length = u32::from_be_bytes(framed.get(..4)?.try_into().ok()?) as usize;
        (length <= framed.len() - 4).then(|| framed[4..4 + length].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_and_direction() {
        let key = [3u8; 32];
        let mac = Sealer::new(&key, true).unwrap();
        let phone = Sealer::new(&key, false).unwrap();
        let header = Header::signal(Kind::Probe, 5);
        let packet = mac.seal(&header, &[0; 4]);
        assert_eq!(packet.len(), 16 + 12 + 4 + 16);
        assert_eq!(packet[16], 1);
        let (h, body) = phone.open(&packet).unwrap();
        assert_eq!(h, header);
        assert_eq!(body, vec![0; 4]);
        let mut tampered = packet.clone();
        tampered[6] ^= 1;
        assert!(phone.open(&tampered).is_none());
    }

    #[test]
    fn parity_rebuilds_one_lost_shard_per_group() {
        let payload: Vec<u8> = (0..20_000u32).map(|i| (i * 7) as u8).collect();
        let (data, parity) = shards(&payload);
        assert_eq!(parity.len(), data.len().div_ceil(GROUP_SIZE));
        let mut a = Assembly::new(data.len());
        for (i, shard) in data.iter().enumerate() {
            if i == 3 || i == 9 {
                continue;
            }
            let h = Header { kind: Kind::Data, display: 1, frame: 1, index: i as u16, data_count: data.len() as u16, parity_count: parity.len() as u8, keyframe: false };
            a.add(&h, shard.clone());
        }
        for (g, shard) in parity.iter().enumerate() {
            let h = Header { kind: Kind::Parity, display: 1, frame: 1, index: (data.len() + g) as u16, data_count: data.len() as u16, parity_count: parity.len() as u8, keyframe: false };
            a.add(&h, shard.clone());
        }
        assert_eq!(a.payload().unwrap(), payload);
    }
}
