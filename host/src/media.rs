//! The computer's end of the picture's UDP path: finds which of the
//! phone's addresses answers a probe (or takes the phone's own punch), then sends each frame as sealed shards.

use lidlink_core::media::{self, Header, Kind, Sealer};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct MediaSender {
    sealer: Sealer,
    v4: Option<Arc<UdpSocket>>,
    v6: Option<Arc<UdpSocket>>,
    path: Mutex<Option<(Arc<UdpSocket>, SocketAddr)>>,
    frames: Mutex<HashMap<u32, u32>>,
    stopped: AtomicBool,
    decided: AtomicBool,
    on_path: Box<dyn Fn(bool) + Send + Sync>,
}

fn socket(domain: Domain, any: SocketAddr) -> Option<Arc<UdpSocket>> {
    let s = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    if domain == Domain::IPV6 {
        s.set_only_v6(true).ok()?;
    }
    let _ = s.set_send_buffer_size(4 << 20);
    s.bind(&any.into()).ok()?;
    let udp: UdpSocket = s.into();
    udp.set_read_timeout(Some(Duration::from_millis(200))).ok()?;
    Some(Arc::new(udp))
}

impl MediaSender {
    /// Binds the sockets; `on_path` is called once: true when a path answered, false when none did within 4 s.
    pub fn start(key: &[u8], loopback_only: bool, on_path: impl Fn(bool) + Send + Sync + 'static) -> Option<Arc<MediaSender>> {
        let sealer = Sealer::new(key, true)?;
        let v4_any: SocketAddr = if loopback_only { "127.0.0.1:0" } else { "0.0.0.0:0" }.parse().unwrap();
        let sender = Arc::new(MediaSender {
            sealer,
            v4: socket(Domain::IPV4, v4_any),
            v6: if loopback_only { None } else { socket(Domain::IPV6, "[::]:0".parse().unwrap()) },
            path: Mutex::new(None),
            frames: Mutex::new(HashMap::new()),
            stopped: AtomicBool::new(false),
            decided: AtomicBool::new(false),
            on_path: Box::new(on_path),
        });
        for socket in [sender.v4.clone(), sender.v6.clone()].into_iter().flatten() {
            let this = Arc::downgrade(&sender);
            std::thread::Builder::new()
                .name("media-recv".into())
                .spawn(move || {
                    let mut buffer = [0u8; 2048];
                    loop {
                        let Some(sender) = this.upgrade() else { return };
                        if sender.stopped.load(Ordering::Relaxed) {
                            return;
                        }
                        let Ok((n, from)) = socket.recv_from(&mut buffer) else { continue };
                        let Some((header, _)) = sender.sealer.open(&buffer[..n]) else { continue };
                        if header.kind == Kind::Answer {
                            let mut path = sender.path.lock().unwrap();
                            if path.is_none() && !sender.decided.swap(true, Ordering::SeqCst) {
                                *path = Some((socket.clone(), from));
                                drop(path);
                                eprintln!("media: udp path {from}");
                                (sender.on_path)(true);
                            }
                        }
                    }
                })
                .ok()?;
        }
        Some(sender)
    }

    /// The port a phone can punch toward for an address of this family.
    pub fn port(&self, v6: bool) -> Option<u16> {
        let socket = if v6 { self.v6.as_ref() } else { self.v4.as_ref() }?;
        socket.local_addr().ok().map(|a| a.port())
    }

    /// Probes every candidate every 150 ms for up to 4 s.
    pub fn connect(self: &Arc<Self>, candidates: Vec<SocketAddr>) {
        let this = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("media-probe".into()).spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut number = 0u32;
            loop {
                let Some(sender) = this.upgrade() else { return };
                if sender.stopped.load(Ordering::Relaxed) || sender.path.lock().unwrap().is_some() {
                    return;
                }
                if Instant::now() > deadline {
                    if !sender.decided.swap(true, Ordering::SeqCst) {
                        eprintln!("media: no udp answer from {candidates:?}");
                        (sender.on_path)(false);
                    }
                    return;
                }
                number += 1;
                let probe = sender.sealer.seal(&Header::signal(Kind::Probe, number), &[0; 4]);
                for to in &candidates {
                    let socket = if to.is_ipv6() { sender.v6.as_ref() } else { sender.v4.as_ref() };
                    if let Some(socket) = socket {
                        let _ = socket.send_to(&probe, to);
                    }
                }
                drop(sender);
                std::thread::sleep(Duration::from_millis(150));
            }
        });
    }


    /// False when there is no path or the frame was too big (the caller then asks for a keyframe).
    pub fn send(&self, payload: &[u8], display: u32, keyframe: bool) -> bool {
        let Some((socket, to)) = self.path.lock().unwrap().clone() else { return false };
        let (data, parity) = media::shards(payload);
        if data.len() > u16::MAX as usize || parity.len() > u8::MAX as usize {
            return false;
        }
        let number = {
            let mut frames = self.frames.lock().unwrap();
            let n = frames.entry(display).or_insert(0);
            *n = n.wrapping_add(1);
            *n
        };
        let count = data.len() as u16;
        for (index, shard) in data.iter().chain(parity.iter()).enumerate() {
            let header = Header {
                kind: if index < data.len() { Kind::Data } else { Kind::Parity },
                display,
                frame: number,
                index: index as u16,
                data_count: count,
                parity_count: parity.len() as u8,
                keyframe,
            };
            if socket.send_to(&self.sealer.seal(&header, shard), to).is_err() {
                return false;
            }
        }
        true
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        *self.path.lock().unwrap() = None;
    }
}

impl Drop for MediaSender {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}
