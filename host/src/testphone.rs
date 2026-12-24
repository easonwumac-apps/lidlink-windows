//! A stand-in for the iPhone app over loopback: pairs with a fixed code, watches the first display over UDP, sends
//! input, and prints what arrived. Proves the host against its own reading of the protocol, not against the real app.

#[allow(dead_code)]
mod tls;

use lidlink_core::media::{Assembly, Header, Kind, Sealer};
use lidlink_core::pairing::{hmac, Pairing};
use lidlink_core::wire::{self, audio, frame, Button, Hello, HostInfo, InputEvent, MediaFeedback, MediaOffer, MediaPath, VideoPacket, Watch};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Stats {
    udp_frames: AtomicUsize,
    udp_keyframes: AtomicUsize,
    tcp_frames: AtomicUsize,
    audio_packets: AtomicUsize,
    hevc: AtomicUsize,
    bad_packets: AtomicUsize,
    size: Mutex<Option<(u32, u32)>>,
}

#[tokio::main]
async fn main() {
    let mut port = 47999u16;
    let mut url = String::new();
    let mut seconds = 8u64;
    // `--app notepad.exe`: that app's window instead of the first display.
    let mut app = String::new();
    // `--send 4:22:01`: at 4 s, frame 22 with payload 01 (hex; empty for none).
    let mut sends: Vec<(f64, u8, Vec<u8>)> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().unwrap().parse().unwrap(),
            "--pair-url" => url = args.next().unwrap(),
            "--seconds" => seconds = args.next().unwrap().parse().unwrap(),
            "--app" => app = args.next().unwrap(),
            "--send" => {
                let spec = args.next().unwrap();
                let mut parts = spec.splitn(3, ':');
                let at: f64 = parts.next().unwrap().parse().unwrap();
                let kind: u8 = parts.next().unwrap().parse().unwrap();
                let hex = parts.next().unwrap_or("");
                let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
                sends.push((at, kind, bytes));
            }
            _ => panic!("unknown argument {a}"),
        }
    }
    let pairing = Pairing::from_url(&url).expect("pairing url");
    let identity = Pairing::tls_identity(&pairing.id(), 0);
    let psk = hmac(&pairing.key, &[identity.as_bytes()]);
    let context = tls::client_context(identity, psk).unwrap();
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let ssl = openssl::ssl::Ssl::new(&context).unwrap();
    let mut stream = tokio_openssl::SslStream::new(ssl, tcp).unwrap();
    Pin::new(&mut stream).connect().await.expect("tls handshake");
    println!("tls: {}", stream.ssl().current_cipher().map(|c| c.name()).unwrap_or("?"));
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let send = move |kind: u8, payload: &[u8]| {
        let _ = tx.send(wire::encode(kind, payload));
    };
    let hello = Hello { device: pairing.device.clone(), name: "Test Phone".into(), build: 1, files: None, proof: Some(pairing.hello_proof(&pairing.key).to_vec()) };
    send(frame::HELLO, &serde_json::to_vec(&hello).unwrap());

    let key = lidlink_core::random_bytes::<32>();
    let sealer = Arc::new(Sealer::new(&key, false).unwrap());
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    udp.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    socket2::SockRef::from(&*udp).set_recv_buffer_size(4 << 20).unwrap();
    let stats = Arc::new(Stats::default());
    let keyframe_asks = Arc::new(Mutex::new(Vec::<u32>::new()));
    {
        let (udp, sealer, stats, asks) = (udp.clone(), sealer.clone(), stats.clone(), keyframe_asks.clone());
        std::thread::spawn(move || {
            // As the phone does: a frame still incomplete after 250 ms is given up and a keyframe asked for.
            let mut assemblies: HashMap<(u32, u32), (Assembly, Instant)> = HashMap::new();
            let mut delivered: HashMap<u32, u32> = HashMap::new();
            let mut buffer = [0u8; 2048];
            loop {
                let now = Instant::now();
                assemblies.retain(|&(display, _), (_, started)| {
                    let stale = now.duration_since(*started) > Duration::from_millis(250);
                    if stale && display != audio::TRACK {
                        asks.lock().unwrap().push(display);
                    }
                    !stale
                });
                let Ok((n, from)) = udp.recv_from(&mut buffer) else { continue };
                let Some((header, body)) = sealer.open(&buffer[..n]) else {
                    stats.bad_packets.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                match header.kind {
                    Kind::Probe => {
                        let answer = sealer.seal(&Header::signal(Kind::Answer, header.frame), &[0; 4]);
                        let _ = udp.send_to(&answer, from);
                    }
                    Kind::Data | Kind::Parity => {
                        if delivered.get(&header.display).is_some_and(|&d| header.frame <= d) {
                            continue;
                        }
                        let (entry, _) = assemblies.entry((header.display, header.frame)).or_insert_with(|| (Assembly::new(header.data_count as usize), Instant::now()));
                        entry.add(&header, body);
                        if let Some(payload) = entry.payload() {
                            assemblies.remove(&(header.display, header.frame));
                            delivered.insert(header.display, header.frame);
                            if header.display == audio::TRACK {
                                if payload.len() == 1 + 5 + 1920 && &payload[1..6] == audio::PCM_COOKIE {
                                    stats.audio_packets.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    stats.bad_packets.fetch_add(1, Ordering::Relaxed);
                                }
                            } else if let Some((_, packet)) = VideoPacket::decode(&payload) {
                                count_video(&stats, &packet, true);
                            } else {
                                stats.bad_packets.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    Kind::Answer => {}
                }
            }
        });
    }

    let started = Instant::now();
    let mut info: Option<HostInfo> = None;
    let mut watched = false;
    let mut inputs_sent = false;
    let mut feedback_at = Instant::now();
    let mut header = [0u8; 5];
    while started.elapsed() < Duration::from_secs(seconds) {
        for display in keyframe_asks.lock().unwrap().drain(..) {
            send(frame::KEYFRAME, &display.to_be_bytes());
        }
        sends.retain(|(at, kind, bytes)| {
            if started.elapsed().as_secs_f64() < *at {
                return true;
            }
            println!("sent frame {kind}: {} bytes", bytes.len());
            send(*kind, bytes);
            false
        });
        if feedback_at.elapsed() > Duration::from_millis(250) {
            feedback_at = Instant::now();
            let feedback = MediaFeedback { received: 10, lost: 0, repaired: 0, frames: 2, dropped: 0, spread: 3.0 };
            send(frame::FEEDBACK, &serde_json::to_vec(&feedback).unwrap());
        }
        if !inputs_sent && started.elapsed() > Duration::from_secs(2) {
            if let Some(display) = info.as_ref().and_then(|i| i.displays.first()).map(|d| d.id) {
                inputs_sent = true;
                for event in [
                    InputEvent::Move { display, x: 0.5, y: 0.5 },
                    InputEvent::Button { display, x: 0.5, y: 0.5, button: Button::Left, down: true, clicks: 1 },
                    InputEvent::Button { display, x: 0.5, y: 0.5, button: Button::Left, down: false, clicks: 1 },
                    InputEvent::Key { code: 0x08, down: true, modifiers: wire::modifiers::COMMAND },
                    InputEvent::Key { code: 0x08, down: false, modifiers: wire::modifiers::COMMAND },
                    InputEvent::Text("héllo 👋".into()),
                    InputEvent::Scroll { dx: 0.0, dy: -40.0, phase: 1 },
                ] {
                    send(frame::INPUT, &event.encoded());
                }
                send(frame::PING, &1234u64.to_be_bytes());
            }
        }
        let read = tokio::time::timeout(Duration::from_millis(100), reader.read_exact(&mut header)).await;
        let Ok(result) = read else { continue };
        if result.is_err() {
            println!("link closed by host");
            break;
        }
        let (kind, length) = wire::header(header).expect("frame header");
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).await.expect("frame body");
        match kind {
            frame::INFO => {
                let parsed: HostInfo = serde_json::from_slice(&body).expect("host info json");
                println!("info: {} / {} / version {:?} / displays {:?}", parsed.name, parsed.model, parsed.version, parsed.displays.iter().map(|d| (d.id, d.width, d.height, d.scale)).collect::<Vec<_>>());
                for a in &parsed.apps {
                    println!("app: {} / {} / {} at {},{} {}x{}", a.id, a.name, a.bundle, a.x, a.y, a.width, a.height);
                }
                info = Some(parsed);
                if !watched {
                    watched = true;
                    let offer = MediaOffer { port: udp.local_addr().unwrap().port(), local: vec!["127.0.0.1".into()], address: None, key: key.to_vec() };
                    send(frame::MEDIA, &serde_json::to_vec(&offer).unwrap());
                    let first = info.as_ref().unwrap().displays.first().map(|d| d.id).unwrap_or(0);
                    let first = match info.as_ref().unwrap().apps.iter().find(|a| a.bundle.eq_ignore_ascii_case(&app)) {
                        Some(a) => {
                            send(frame::APP_ICON, a.bundle.as_bytes());
                            a.id
                        }
                        None if app.is_empty() => first,
                        None => panic!("no window of {app}"),
                    };
                    let watch = Watch { displays: vec![first], max_width: 1280, fps: 60, bitrate: 8_000_000, audio: Some(true), quiet_mac: None, pcm: Some(true) };
                    send(frame::WATCH, &serde_json::to_vec(&watch).unwrap());
                }
            }
            frame::APP_ICON => println!("icon: {} bytes, png {}", body.len(), body[1 + body[0] as usize..].starts_with(b"\x89PNG")),
            frame::MEDIA_PATH => {
                let path: MediaPath = serde_json::from_slice(&body).expect("media path json");
                println!("media path: {}", String::from_utf8_lossy(&body));
                if let (Some(address), Some(port)) = (path.address, path.port) {
                    for i in 0..4u32 {
                        let answer = sealer.seal(&Header::signal(Kind::Answer, i), &[0; 4]);
                        let _ = udp.send_to(&answer, (address.host.as_str(), port));
                    }
                }
            }
            frame::VIDEO => {
                if let Some((_, packet)) = VideoPacket::decode(&body) {
                    count_video(&stats, &packet, false);
                }
            }
            frame::AUDIO => {
                stats.audio_packets.fetch_add(1, Ordering::Relaxed);
            }
            frame::CURSOR => {}
            frame::CURSOR_IMAGE => println!("cursor image: {} bytes", body.len()),
            frame::AWAY => println!("away keys: {}", String::from_utf8_lossy(&body)),
            frame::CLIPBOARD => println!("clipboard: {} bytes", body.len()),
            frame::DENIED => {
                println!("denied");
                break;
            }
            frame::PING => {}
            other => println!("frame {other}: {} bytes", body.len()),
        }
    }
    let secs = started.elapsed().as_secs_f64().max(1.0);
    let udp_frames = stats.udp_frames.load(Ordering::Relaxed);
    println!(
        "summary: udp frames {udp_frames} ({:.1}/s over the run), keyframes {}, tcp frames {}, hevc frames {}, audio packets {}, bad {}, size {:?}",
        udp_frames as f64 / secs,
        stats.udp_keyframes.load(Ordering::Relaxed),
        stats.tcp_frames.load(Ordering::Relaxed),
        stats.hevc.load(Ordering::Relaxed),
        stats.audio_packets.load(Ordering::Relaxed),
        stats.bad_packets.load(Ordering::Relaxed),
        stats.size.lock().unwrap()
    );
    std::process::exit(if udp_frames > 0 && stats.bad_packets.load(Ordering::Relaxed) == 0 { 0 } else { 1 });
}

fn count_video(stats: &Stats, packet: &VideoPacket, udp: bool) {
    if udp {
        stats.udp_frames.fetch_add(1, Ordering::Relaxed);
    } else {
        stats.tcp_frames.fetch_add(1, Ordering::Relaxed);
    }
    if packet.hevc {
        stats.hevc.fetch_add(1, Ordering::Relaxed);
    }
    if packet.keyframe {
        stats.udp_keyframes.fetch_add(1, Ordering::Relaxed);
        if let Some(size) = sps_size(packet) {
            *stats.size.lock().unwrap() = Some(size);
        }
    }
    let mut r = wire::Reader::new(&packet.sample);
    while let Some(length) = r.u32() {
        if r.bytes(length as usize).is_none() {
            stats.bad_packets.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
}

/// Only checks the parameter sets are there; dimensions are left to a real decoder.
fn sps_size(packet: &VideoPacket) -> Option<(u32, u32)> {
    (packet.parameter_sets.len() >= 2).then_some((packet.parameter_sets.len() as u32, packet.parameter_sets.iter().map(|p| p.len() as u32).sum()))
}
