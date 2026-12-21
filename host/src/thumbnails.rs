//! A small still of each display for the phone's Mac tiles: one round when the first phone links, then once a minute,
//! and one on demand (each newly linked phone). Same sizes as the Mac: 640 px wide, JPEG quality 0.6.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::Duration;

pub const WIDTH: u32 = 640;
pub const QUALITY: f32 = 0.6;
pub const INTERVAL: Duration = Duration::from_secs(60);

/// What the phone's screenshot request may ask for, and the quality it is answered with.
pub const SHOT_WIDTHS: (u32, u32) = (320, 2560);
pub const SHOT_QUALITY: f32 = 0.8;

struct Shared {
    stop: AtomicBool,
    now: Mutex<bool>,
    wake: Condvar,
}

/// Delivers `(display id, JPEG)` for every display from its own thread. Dropping it stops the rounds.
pub struct Thumbnails {
    shared: Arc<Shared>,
}

impl Thumbnails {
    /// Starts at once with one round, then one every minute. `on_thumb` runs on the worker thread;
    /// put the 4-byte big-endian display id in front of the JPEG with `packet` to make the THUMBNAIL message.
    pub fn start(on_thumb: Box<dyn Fn(u32, Vec<u8>) + Send + Sync>) -> Thumbnails {
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), now: Mutex::new(false), wake: Condvar::new() });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("thumbnails".into())
            .spawn(move || {
                while !worker.stop.load(Ordering::Acquire) {
                    *worker.now.lock().unwrap() = false;
                    for display in lidlink_capture::displays() {
                        if worker.stop.load(Ordering::Acquire) {
                            return;
                        }
                        if let Some(jpeg) = lidlink_capture::still(display.id, WIDTH, QUALITY) {
                            on_thumb(display.id, jpeg);
                        }
                    }
                    let now = worker.now.lock().unwrap();
                    let _ = worker.wake.wait_timeout_while(now, INTERVAL, |now| !*now && !worker.stop.load(Ordering::Acquire));
                }
            })
            .expect("thumbnails thread");
        Thumbnails { shared }
    }

    /// One more round soon (a phone just linked). The callback reaches every phone, not only the new one.
    pub fn send_now(&self) {
        *self.shared.now.lock().unwrap() = true;
        self.shared.wake.notify_one();
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.notify_one();
    }
}

/// [4-byte big-endian display id][JPEG]: the body of THUMBNAIL (18) and of the SCREENSHOT (24) reply.
pub fn packet(display: u32, jpeg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + jpeg.len());
    out.extend_from_slice(&display.to_be_bytes());
    out.extend_from_slice(jpeg);
    out
}

/// The SCREENSHOT (24) reply body for a request `[u32 display][u32 width]`: a sharp still with the pointer drawn in.
/// None when the display is gone or the grab fails (send nothing, as the Mac does).
pub fn screenshot(display: u32, width: u32) -> Option<Vec<u8>> {
    let jpeg = lidlink_capture::still_with_cursor(display, width.clamp(SHOT_WIDTHS.0, SHOT_WIDTHS.1), SHOT_QUALITY)?;
    Some(packet(display, &jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_puts_the_display_first() {
        assert_eq!(packet(0x0102_0304, &[0xff, 0xd8]), vec![1, 2, 3, 4, 0xff, 0xd8]);
    }
}
