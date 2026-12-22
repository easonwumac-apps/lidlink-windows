//! Streams the primary display for a few seconds and writes the result as an Annex B elementary stream.
//! `LIDLINK_FORCE_H264=1` forces H.264; `LIDLINK_CAPTURE_LOG=1` logs encoder setup; `LIDLINK_WIDTH`, `LIDLINK_FPS` and
//! `LIDLINK_SECS` set the picture's width, its rate and the length.

use std::{
    fs::File,
    io::Write,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use lidlink_core::wire::VideoPacket;

const START: [u8; 4] = [0, 0, 0, 1];

#[derive(Default)]
struct Totals {
    packets: u64,
    bytes: u64,
    keyframes: u64,
    hevc: bool,
    first_packet_at: Option<Instant>,
    first_was_key: Option<bool>,
    first_key_at: Option<Instant>,
    asked_at: Option<Instant>,
    key_delays: Vec<Duration>,
}

fn main() {
    lidlink_capture::init_dpi_awareness();
    let displays = lidlink_capture::displays();
    for d in &displays {
        println!(
            "display {:#010x} {:?} {}x{} pt at ({}, {}) scale {} main {} built_in {:?}",
            d.id, d.name, d.width, d.height, d.x, d.y, d.scale, d.main, d.built_in
        );
    }
    let secs: u64 = std::env::var("LIDLINK_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let fps: u32 = std::env::var("LIDLINK_FPS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let width: u32 = std::env::var("LIDLINK_WIDTH").ok().and_then(|v| v.parse().ok()).unwrap_or(1920);
    let main = displays.iter().find(|d| d.main).or(displays.first()).expect("no display");
    let dir = std::env::temp_dir().join("lidlink-capture");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("stream.bin");
    let file = Arc::new(Mutex::new(File::create(&path).unwrap()));
    let totals = Arc::new(Mutex::new(Totals::default()));

    let (f, t) = (file.clone(), totals.clone());
    let on_packet = Box::new(move |p: VideoPacket| {
        let mut t = t.lock().unwrap();
        t.first_packet_at.get_or_insert_with(Instant::now);
        t.first_was_key.get_or_insert(p.keyframe);
        if p.keyframe {
            t.first_key_at.get_or_insert_with(Instant::now);
            if let Some(asked) = t.asked_at.take() {
                let delay = asked.elapsed();
                t.key_delays.push(delay);
            }
        }
        t.packets += 1;
        t.bytes += p.sample.len() as u64;
        t.keyframes += p.keyframe as u64;
        t.hevc = p.hevc;
        let mut out = Vec::with_capacity(p.sample.len() + 64);
        for set in &p.parameter_sets {
            out.extend_from_slice(&START);
            out.extend_from_slice(set);
        }
        let mut rest = &p.sample[..];
        while rest.len() >= 4 {
            let n = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            out.extend_from_slice(&START);
            out.extend_from_slice(&rest[4..4 + n]);
            rest = &rest[4 + n..];
        }
        f.lock().unwrap().write_all(&out).unwrap();
        true
    });
    let stopped = Arc::new(Mutex::new(false));
    let s = stopped.clone();
    let started = Instant::now();
    let stream = lidlink_capture::VideoStream::start(main.id, width, fps, 20_000_000, on_packet, Box::new(move || *s.lock().unwrap() = true))
        .expect("start");
    println!("started in {:?}", started.elapsed());

    thread::sleep(Duration::from_millis(500));
    totals.lock().unwrap().asked_at = Some(Instant::now());
    stream.request_keyframe();
    let mut before = (0u64, 0u64, 0u64);
    let mut last = lidlink_capture::VideoStream::stats(&stream);
    for second in 1..=secs {
        thread::sleep(Duration::from_secs(1));
        if second == 2 {
            totals.lock().unwrap().asked_at = Some(Instant::now());
            stream.request_keyframe();
        }
        let now = stream.stats();
        let t = totals.lock().unwrap();
        let packets = now.packets - last.packets;
        let latency = if packets > 0 { (now.latency_us - last.latency_us) as f64 / packets as f64 / 1000.0 } else { 0.0 };
        let encode = if packets > 0 { (now.encode_us - last.encode_us) as f64 / packets as f64 / 1000.0 } else { 0.0 };
        println!(
            "t={second}s fps {} bytes {} ({:.1} Mbps) keyframes {} codec {} {:?} capture->packet {latency:.2} ms, encode {encode:.2} ms, skipped {}",
            t.packets - before.0,
            t.bytes - before.1,
            (t.bytes - before.1) as f64 * 8.0 / 1e6,
            t.keyframes - before.2,
            if t.hevc { "hevc" } else { "h264" },
            now.size,
            now.skipped - last.skipped,
        );
        before = (t.packets, t.bytes, t.keyframes);
        last = now;
    }
    let stats = stream.stats();
    stream.stop();
    let t = totals.lock().unwrap();
    println!(
        "done: {} packets, {} keyframes, {} bytes, encoder {:?}, avg capture->packet {:.2} ms, avg encode {:.2} ms, stopped_by_itself {}",
        t.packets,
        t.keyframes,
        t.bytes,
        stats.encoder,
        stats.latency_us as f64 / stats.packets.max(1) as f64 / 1000.0,
        stats.encode_us as f64 / stats.packets.max(1) as f64 / 1000.0,
        stopped.lock().unwrap()
    );
    println!(
        "first packet is keyframe: {:?}; start -> first keyframe {:?}; request -> keyframe delays (request at 0.5 s and 2 s) {:?}",
        t.first_was_key,
        t.first_key_at.map(|k| k.duration_since(started)),
        t.key_delays
    );
    println!("wrote {}", path.display());
}
