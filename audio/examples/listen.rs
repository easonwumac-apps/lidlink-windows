//! Listens to the PC's sound for a few seconds and checks the packets. Usage: listen [seconds] [wav path]
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lidlink_audio::{AudioCapture, Clipboard};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seconds: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(3);
    let wav = args.get(2).cloned();

    let packets: Arc<Mutex<Vec<(Instant, Vec<u8>)>>> = Arc::default();
    let sink = packets.clone();
    let capture = match AudioCapture::start(Box::new(move |p| sink.lock().unwrap().push((Instant::now(), p)))) {
        Ok(c) => c,
        Err(e) => return eprintln!("start failed: {e}"),
    };
    std::thread::sleep(Duration::from_secs(seconds));
    drop(capture);

    let packets = packets.lock().unwrap();
    let bad = packets.iter().filter(|(_, p)| p.len() != 1 + 5 + 1920 || &p[..6] != b"\x05pcm16").count();
    let pcm: Vec<u8> = packets.iter().flat_map(|(_, p)| p[6..].to_vec()).collect();
    let peak = pcm.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap_or(0);
    let gaps: Vec<u128> = packets.windows(2).map(|w| (w[1].0 - w[0].0).as_millis()).collect();
    println!(
        "{} packets in {seconds} s ({:.1}/s), {bad} malformed, peak {peak}, max gap {} ms",
        packets.len(),
        packets.len() as f64 / seconds as f64,
        gaps.iter().max().unwrap_or(&0)
    );
    if let Some(path) = wav {
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        let mut out = Vec::new();
        let len = pcm.len() as u32;
        out.extend(b"RIFF");
        out.extend((36 + len).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(48_000u32.to_le_bytes());
        out.extend((48_000u32 * 4).to_le_bytes());
        out.extend(4u16.to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend(len.to_le_bytes());
        out.extend(&pcm);
        std::fs::write(&path, out).unwrap();
        println!("wrote {path}");
    }

    let clipboard = Clipboard::start(Box::new(|_| {}));
    println!("clipboard text length: {:?}", clipboard.current().map(|t| t.len()));
}
