//! Frames on one link: 1 byte type, 4 bytes big-endian length, payload.

use serde::{Deserialize, Serialize};

pub const LIMIT: usize = 8_000_000;
pub const SERVICE_TYPE: &str = "_lidlink._tcp";
pub const TAILNET_PORT: u16 = 49431;

#[allow(dead_code)]
pub mod frame {
    pub const HELLO: u8 = 1;
    pub const INFO: u8 = 2;
    pub const VIDEO: u8 = 3;
    pub const WATCH: u8 = 4;
    pub const INPUT: u8 = 5;
    pub const KEYFRAME: u8 = 6;
    pub const CLIPBOARD: u8 = 7;
    pub const CURSOR: u8 = 8;
    pub const CURSOR_IMAGE: u8 = 9;
    pub const DENIED: u8 = 10;
    pub const AWAY: u8 = 11;
    pub const MEDIA: u8 = 12;
    pub const MEDIA_PATH: u8 = 13;
    pub const FEEDBACK: u8 = 14;
    pub const EXTEND: u8 = 15;
    pub const AUDIO: u8 = 16;
    pub const PING: u8 = 17;
    pub const THUMBNAIL: u8 = 18;
    pub const CLIPBOARD_IMAGE: u8 = 19;
    pub const FILE: u8 = 20;
    pub const PICK_FILES: u8 = 21;
    pub const CURTAIN: u8 = 22;
    pub const WAKE: u8 = 23;
    pub const SCREENSHOT: u8 = 24;
    pub const PAIR_COMMIT: u8 = 25;
    pub const PAIR_OFFER: u8 = 26;
    pub const PAIR_REVEAL: u8 = 27;
    pub const PAIR_GRANT: u8 = 28;
    pub const POWER: u8 = 29;
    pub const TEXT_FOCUS: u8 = 32;
    pub const FILES: u8 = 33;
    pub const FILES_REPLY: u8 = 34;
    pub const APP_ICON: u8 = 38;
    pub const COPIED_OFFER: u8 = 40;
    pub const CLIP_KINDS: u8 = 41;
    pub const REKEY: u8 = 42;
    pub const DESKTOP: u8 = 43;
}

pub fn encode(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(5 + payload.len());
    data.push(kind);
    data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    data.extend_from_slice(payload);
    data
}

/// The type and body length from a 5-byte header; None when the length is over the limit.
pub fn header(bytes: [u8; 5]) -> Option<(u8, usize)> {
    let length = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
    (length <= LIMIT).then_some((bytes[0], length))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub device: String,
    pub name: String,
    pub build: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<bool>,
    #[serde(default, with = "crate::b64::option", skip_serializing_if = "Option::is_none")]
    pub proof: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    pub id: u32,
    pub name: String,
    /// Points: pixels divided by `scale`.
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub x: f64,
    pub y: f64,
    pub main: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_in: Option<bool>,
    /// The sizes it can be set to, in pixels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<[u32; 2]>,
}

/// App streams take ids above every display's: this plus the process id.
pub const APP_BASE: u32 = 0xA000_0000;

/// One app, shown as its frontmost window. The place is on the desktop, in points as displays are.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub id: u32,
    pub name: String,
    /// The program's file name; the phone asks for its icon by it.
    pub bundle: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wake {
    pub hardware: String,
    pub broadcast: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    /// Programs with a window on screen, each watched on its own under its id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<App>,
    pub name: String,
    pub model: String,
    pub displays: Vec<Display>,
    pub can_capture: bool,
    pub can_control: bool,
    pub build: i64,
    /// Lidlink's own version ("0.1.7"), for the phone to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<Wake>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rekey: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Watch {
    pub displays: Vec<u32>,
    pub max_width: i64,
    pub fps: i64,
    pub bitrate: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_mac: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcm: Option<bool>,
}

/// `strict` and `time` have defaults in Swift but its synthesized decoder still requires them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AwayAddress {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub strict: bool,
    #[serde(default = "crate::swift_now")]
    pub time: f64,
}

impl AwayAddress {
    pub fn new(host: String, port: u16) -> Self {
        AwayAddress { host, port, strict: false, time: crate::swift_now() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaOffer {
    pub port: u16,
    pub local: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<AwayAddress>,
    #[serde(with = "crate::b64")]
    pub key: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaPath {
    pub udp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<AwayAddress>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaFeedback {
    pub received: i64,
    pub lost: i64,
    pub repaired: i64,
    pub frames: i64,
    pub dropped: i64,
    pub spread: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Extend {
    pub width: i64,
    pub height: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<u32>,
}

/// The desktop size a phone asks of a display while it watches: the pane showing it, in points, or an `exact` size in
/// pixels. Zero: the PC's own.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Desktop {
    pub display: u32,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub exact: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rekey {
    #[serde(default, with = "crate::b64::option", skip_serializing_if = "Option::is_none")]
    pub key: Option<Vec<u8>>,
    pub generation: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AwayKeys {
    #[serde(with = "crate::b64")]
    pub fingerprint: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<String>,
}

pub mod clip_kinds {
    pub const TEXT: u8 = 1;
    pub const IMAGES: u8 = 2;
    pub const FILES: u8 = 4;
    pub const STANDARD: u8 = TEXT | IMAGES;
}

/// Where the pointer is, as shares of one display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorState {
    pub display: u32,
    pub x: f32,
    pub y: f32,
    pub visible: bool,
}

impl CursorState {
    pub fn encoded(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(13);
        data.extend_from_slice(&self.display.to_be_bytes());
        data.extend_from_slice(&self.x.to_bits().to_be_bytes());
        data.extend_from_slice(&self.y.to_bits().to_be_bytes());
        data.push(self.visible as u8);
        data
    }
}

/// The pointer's picture: PNG at 2x, hot spot in points from the top left.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorImage {
    pub hot_x: f32,
    pub hot_y: f32,
    pub png: Vec<u8>,
}

impl CursorImage {
    pub fn encoded(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(8 + self.png.len());
        data.extend_from_slice(&self.hot_x.to_bits().to_be_bytes());
        data.extend_from_slice(&self.hot_y.to_bits().to_be_bytes());
        data.extend_from_slice(&self.png);
        data
    }
}

/// One encoded frame. `parameter_sets`: SPS PPS (H.264) or VPS SPS PPS (HEVC), keyframes only, without start codes.
/// `sample`: the frame's NAL units, each with a 4-byte big-endian length (no start codes).
#[derive(Debug, Clone)]
pub struct VideoPacket {
    pub keyframe: bool,
    pub hevc: bool,
    /// Microseconds.
    pub time: i64,
    pub parameter_sets: Vec<Vec<u8>>,
    pub sample: Vec<u8>,
}

impl VideoPacket {
    pub fn encoded(&self, display: u32) -> Vec<u8> {
        let mut data = Vec::with_capacity(14 + self.sample.len() + self.parameter_sets.iter().map(|p| p.len() + 2).sum::<usize>());
        data.extend_from_slice(&display.to_be_bytes());
        data.push((self.keyframe as u8) | ((self.hevc as u8) << 1));
        data.extend_from_slice(&(self.time as u64).to_be_bytes());
        if self.keyframe {
            data.push(self.parameter_sets.len() as u8);
            for part in &self.parameter_sets {
                data.extend_from_slice(&(part.len() as u16).to_be_bytes());
                data.extend_from_slice(part);
            }
        }
        data.extend_from_slice(&self.sample);
        data
    }

    pub fn decode(data: &[u8]) -> Option<(u32, VideoPacket)> {
        let mut r = Reader::new(data);
        let display = r.u32()?;
        let flags = r.u8()?;
        let time = r.u64()? as i64;
        let keyframe = flags & 1 == 1;
        let mut parameter_sets = Vec::new();
        if keyframe {
            let count = r.u8()?;
            if !(2..=3).contains(&count) {
                return None;
            }
            for _ in 0..count {
                let length = r.u16()? as usize;
                parameter_sets.push(r.bytes(length)?.to_vec());
            }
        }
        let sample = r.rest().to_vec();
        if sample.is_empty() {
            return None;
        }
        Some((display, VideoPacket { keyframe, hevc: flags & 2 == 2, time, parameter_sets, sample }))
    }
}

/// Annex B (start codes) to the NAL units it holds.
pub fn annex_b_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::new();
    for (n, &(_, body)) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map(|&(code, _)| code).unwrap_or(stream.len());
        // A 4-byte start code's leading zero belongs to it, not to the unit before.
        while end > body && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > body {
            units.push(&stream[body..end]);
        }
    }
    units
}

pub mod modifiers {
    pub const SHIFT: u32 = 1;
    pub const CONTROL: u32 = 2;
    pub const OPTION: u32 = 4;
    pub const COMMAND: u32 = 8;
    pub const FUNCTION: u32 = 16;
    pub const CAPS_LOCK: u32 = 32;
    pub const ALL: u32 = 63;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Magnify,
    Rotate,
    SmartZoom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stroke {
    Down,
    Drag,
    Up,
}

/// What the phone's fingers and keys do. Positions are shares (0-1) of one display.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Move { display: u32, x: f32, y: f32 },
    Button { display: u32, x: f32, y: f32, button: Button, down: bool, clicks: u8 },
    /// Points to scroll (Mac pixel scrolling: positive dy scrolls up); phase 1 began, 2 changed, 4 ended, 0 none.
    Scroll { dx: f32, dy: f32, phase: u8 },
    /// A Mac virtual key code (`kVK_*`), or 0x400 + an NX media key type, with `modifiers` bits.
    Key { code: u16, down: bool, modifiers: u32 },
    Text(String),
    Gesture { kind: Gesture, amount: f32, phase: u8 },
    Pen { display: u32, x: f32, y: f32, pressure: f32, tilt_x: f32, tilt_y: f32, stroke: Stroke },
}

impl InputEvent {
    /// Parsed and clamped exactly as the Mac host does it.
    pub fn decode(data: &[u8]) -> Option<InputEvent> {
        let mut r = Reader::new(data);
        let unit = |v: Option<u32>| -> Option<f32> {
            let f = f32::from_bits(v?);
            f.is_finite().then(|| f.clamp(0.0, 1.0))
        };
        let amount = |v: Option<u32>| -> Option<f32> {
            let f = f32::from_bits(v?);
            f.is_finite().then(|| f.clamp(-10_000.0, 10_000.0))
        };
        Some(match r.u8()? {
            1 => InputEvent::Move { display: r.u32()?, x: unit(r.u32())?, y: unit(r.u32())? },
            2 => {
                let display = r.u32()?;
                let x = unit(r.u32())?;
                let y = unit(r.u32())?;
                let button = match r.u8()? {
                    0 => Button::Left,
                    1 => Button::Right,
                    2 => Button::Middle,
                    _ => return None,
                };
                let down = r.u8()? == 1;
                let clicks = r.u8()?.clamp(1, 3);
                InputEvent::Button { display, x, y, button, down, clicks }
            }
            3 => InputEvent::Scroll { dx: amount(r.u32())?, dy: amount(r.u32())?, phase: r.u8()? },
            4 => {
                let code = r.u16()?;
                if !(code < 0x80 || (0x400..0x420).contains(&code)) {
                    return None;
                }
                let down = r.u8()? == 1;
                let modifiers = r.u32()? & modifiers::ALL;
                InputEvent::Key { code, down, modifiers }
            }
            5 => {
                let text = std::str::from_utf8(r.rest()).ok()?;
                if text.is_empty() {
                    return None;
                }
                InputEvent::Text(text.to_string())
            }
            6 => {
                let kind = match r.u8()? {
                    0 => Gesture::Magnify,
                    1 => Gesture::Rotate,
                    2 => Gesture::SmartZoom,
                    _ => return None,
                };
                let value = amount(r.u32())?;
                let amount = if kind == Gesture::Magnify { value.clamp(-1.0, 1.0) } else { value.clamp(-90.0, 90.0) };
                InputEvent::Gesture { kind, amount, phase: r.u8()? }
            }
            7 => {
                let display = r.u32()?;
                let x = unit(r.u32())?;
                let y = unit(r.u32())?;
                let pressure = unit(r.u32())?;
                let tilt_x = amount(r.u32())?.clamp(-1.0, 1.0);
                let tilt_y = amount(r.u32())?.clamp(-1.0, 1.0);
                let stroke = match r.u8()? {
                    0 => Stroke::Down,
                    1 => Stroke::Drag,
                    2 => Stroke::Up,
                    _ => return None,
                };
                InputEvent::Pen { display, x, y, pressure, tilt_x, tilt_y, stroke }
            }
            _ => return None,
        })
    }

    /// The phone's encoding, for the test client.
    pub fn encoded(&self) -> Vec<u8> {
        let mut d = Vec::new();
        let f = |d: &mut Vec<u8>, v: f32| d.extend_from_slice(&v.to_bits().to_be_bytes());
        match self {
            InputEvent::Move { display, x, y } => {
                d.push(1);
                d.extend_from_slice(&display.to_be_bytes());
                f(&mut d, *x);
                f(&mut d, *y);
            }
            InputEvent::Button { display, x, y, button, down, clicks } => {
                d.push(2);
                d.extend_from_slice(&display.to_be_bytes());
                f(&mut d, *x);
                f(&mut d, *y);
                d.push(match button {
                    Button::Left => 0,
                    Button::Right => 1,
                    Button::Middle => 2,
                });
                d.push(*down as u8);
                d.push(*clicks);
            }
            InputEvent::Scroll { dx, dy, phase } => {
                d.push(3);
                f(&mut d, *dx);
                f(&mut d, *dy);
                d.push(*phase);
            }
            InputEvent::Key { code, down, modifiers } => {
                d.push(4);
                d.extend_from_slice(&code.to_be_bytes());
                d.push(*down as u8);
                d.extend_from_slice(&modifiers.to_be_bytes());
            }
            InputEvent::Text(text) => {
                d.push(5);
                d.extend_from_slice(text.as_bytes());
            }
            InputEvent::Gesture { kind, amount, phase } => {
                d.push(6);
                d.push(match kind {
                    Gesture::Magnify => 0,
                    Gesture::Rotate => 1,
                    Gesture::SmartZoom => 2,
                });
                f(&mut d, *amount);
                d.push(*phase);
            }
            InputEvent::Pen { display, x, y, pressure, tilt_x, tilt_y, stroke } => {
                d.push(7);
                d.extend_from_slice(&display.to_be_bytes());
                for v in [*x, *y, *pressure, *tilt_x, *tilt_y] {
                    f(&mut d, v);
                }
                d.push(match stroke {
                    Stroke::Down => 0,
                    Stroke::Drag => 1,
                    Stroke::Up => 2,
                });
            }
        }
        d
    }
}

/// The Mac's sound: 48 kHz stereo, one packet per 480 samples (10 ms), on its own media track.
pub mod audio {
    pub const SAMPLE_RATE: u32 = 48_000;
    pub const CHANNELS: u32 = 2;
    pub const FRAMES: usize = 480;
    pub const TRACK: u32 = 0xFFFF_FFFF;
    /// Marks plain 16-bit little-endian samples instead of AAC-ELD.
    pub const PCM_COOKIE: &[u8] = b"pcm16";

    /// [cookie length][cookie][payload]
    pub fn packet(cookie: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut data = Vec::with_capacity(1 + cookie.len() + payload.len());
        data.push(cookie.len() as u8);
        data.extend_from_slice(cookie);
        data.extend_from_slice(payload);
        data
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, index: 0 }
    }

    pub fn u8(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.index)?;
        self.index += 1;
        Some(b)
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Option<u64> {
        self.bytes(8).map(|b| u64::from_be_bytes(b.try_into().unwrap()))
    }

    pub fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.index.checked_add(count)?;
        let slice = self.bytes.get(self.index..end)?;
        self.index = end;
        Some(slice)
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.index.min(self.bytes.len())..];
        self.index = self.bytes.len();
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_packet_round_trip() {
        let packet = VideoPacket { keyframe: true, hevc: true, time: 16_666, parameter_sets: vec![vec![1, 2], vec![3], vec![4, 5, 6]], sample: vec![0, 0, 0, 2, 9, 9] };
        let (display, back) = VideoPacket::decode(&packet.encoded(7)).unwrap();
        assert_eq!(display, 7);
        assert!(back.keyframe && back.hevc);
        assert_eq!(back.parameter_sets, packet.parameter_sets);
        assert_eq!(back.sample, packet.sample);
    }

    #[test]
    fn annex_b_split_handles_three_and_four_byte_codes() {
        let stream = [0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 2, 2, 0, 0, 0, 1, 0x26, 3];
        let units = annex_b_units(&stream);
        assert_eq!(units, vec![&[0x40, 1][..], &[0x42, 2, 2][..], &[0x26, 3][..]]);
    }

    #[test]
    fn input_round_trip_and_clamps() {
        let event = InputEvent::Key { code: 0x08, down: true, modifiers: modifiers::COMMAND | 0x100 };
        assert_eq!(InputEvent::decode(&event.encoded()), Some(InputEvent::Key { code: 0x08, down: true, modifiers: modifiers::COMMAND }));
        assert_eq!(InputEvent::decode(&InputEvent::Key { code: 0x90, down: true, modifiers: 0 }.encoded()), None);
        let click = InputEvent::Button { display: 1, x: 1.5, y: 0.5, button: Button::Left, down: true, clicks: 9 };
        assert_eq!(InputEvent::decode(&click.encoded()), Some(InputEvent::Button { display: 1, x: 1.0, y: 0.5, button: Button::Left, down: true, clicks: 3 }));
    }

    #[test]
    fn json_matches_swift_shapes() {
        let watch: Watch = serde_json::from_str(r#"{"displays":[1],"maxWidth":1920,"fps":60,"bitrate":20000000,"audio":true,"pcm":true}"#).unwrap();
        assert_eq!(watch.max_width, 1920);
        assert_eq!(watch.quiet_mac, None);
        let offer: MediaOffer = serde_json::from_str(r#"{"port":5000,"local":["192.168.1.2"],"address":{"host":"1.2.3.4","port":9,"strict":false,"time":787000000.5},"key":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="}"#).unwrap();
        assert_eq!(offer.key.len(), 32);
        let path = serde_json::to_string(&MediaPath { udp: false, port: Some(5), address: Some(AwayAddress { host: "h".into(), port: 5, strict: false, time: 1.0 }) }).unwrap();
        assert_eq!(path, r#"{"udp":false,"port":5,"address":{"host":"h","port":5,"strict":false,"time":1.0}}"#);
    }
}
