//! The computer's end of the picture's UDP path: finds which of the
//! phone's addresses answers a probe (or takes the phone's own punch), then sends each frame as sealed shards.

use lidlink_away::stun;
use lidlink_core::media::{self, Header, Kind, Sealer};
use lidlink_core::wire::AwayAddress;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const KEEP_EVERY: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(10) };

pub struct MediaSender {
    sealer: Sealer,
    v4: Option<Arc<UdpSocket>>,
    v6: Option<Arc<UdpSocket>>,
    path: Mutex<Option<(Arc<UdpSocket>, SocketAddr)>>,
    frames: Mutex<HashMap<u32, u32>>,
    sent: AtomicUsize,
    /// The STUN question in flight: its transaction, and where the answer goes.
    asked: Mutex<Option<([u8; 12], mpsc::Sender<stun::Mapped>)>>,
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
            sent: AtomicUsize::new(0),
            asked: Mutex::new(None),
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
                        let Some((header, _)) = sender.sealer.open(&buffer[..n]) else {
                            if let Some((transaction, answer)) = &*sender.asked.lock().unwrap() {
                                if let Some(mapped) = stun::parse(&buffer[..n], transaction) {
                                    let _ = answer.send(mapped);
                                }
                            }
                            continue;
                        };
                        if header.kind == Kind::Answer {
                            let mut path = sender.path.lock().unwrap();
                            if path.is_none() && !sender.decided.swap(true, Ordering::SeqCst) {
                                *path = Some((socket.clone(), from));
                                drop(path);
                                eprintln!("media: udp path {from}");
                                (sender.on_path)(true);
                                Self::keep(Arc::downgrade(&sender));
                            }
                        }
                    }
                })
                .ok()?;
        }
        Some(sender)
    }

    /// Keeps the path open in the routers on the way while there is nothing to send (one closed it after two minutes,
    /// and the picture went into nothing, 2026-12-23); the phone answers each.
    fn keep(sender: std::sync::Weak<MediaSender>) {
        let _ = std::thread::Builder::new().name("media-keep".into()).spawn(move || loop {
            std::thread::sleep(KEEP_EVERY);
            let Some(sender) = sender.upgrade() else { return };
            let Some((socket, to)) = sender.path.lock().unwrap().clone() else { return };
            let _ = socket.send_to(&sender.sealer.seal(&Header::signal(Kind::Probe, 0), &[0; 4]), to);
        });
    }

    /// The port a phone can punch toward for an address of this family.
    pub fn port(&self, v6: bool) -> Option<u16> {
        let socket = if v6 { self.v6.as_ref() } else { self.v4.as_ref() }?;
        socket.local_addr().ok().map(|a| a.port())
    }

    /// Probes every candidate every 150 ms for up to 4 s. `wait`: lets the phone's packets go first, since some routers shut a port
    /// for good when ours reach it before any went out.
    pub fn connect(self: &Arc<Self>, candidates: Vec<SocketAddr>, wait: Duration) {
        let this = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("media-probe".into()).spawn(move || {
            std::thread::sleep(wait);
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

    /// Asks the servers in turn what address the router gives the picture's own socket, for a phone away to punch toward.
    /// `found` is not called when none answers, or once a path is up or the sender stopped.
    pub fn locate(self: &Arc<Self>, servers: Vec<String>, found: impl FnOnce(AwayAddress) + Send + 'static) {
        let this = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("media-stun".into()).spawn(move || {
            let (request, transaction) = stun::request();
            let (tx, rx) = mpsc::channel();
            if let Some(sender) = this.upgrade() {
                *sender.asked.lock().unwrap() = Some((transaction, tx));
            }
            for server in servers {
                let Some(to) = server.to_socket_addrs().ok().and_then(|mut list| list.find(SocketAddr::is_ipv4)) else { continue };
                for _ in 0..2 {
                    let Some(sender) = this.upgrade() else { return };
                    if sender.stopped.load(Ordering::Relaxed) || sender.decided.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Some(socket) = &sender.v4 {
                        let _ = socket.send_to(&request, to);
                    }
                    drop(sender);
                    if let Ok(mapped) = rx.recv_timeout(Duration::from_millis(300)) {
                        eprintln!("media: public address {}:{}", mapped.host, mapped.port);
                        return found(AwayAddress::new(mapped.host, mapped.port));
                    }
                }
            }
            eprintln!("media: no STUN server answered");
        });
    }

    /// Bytes sent since the last call.
    pub fn take_sent(&self) -> usize {
        self.sent.swap(0, Ordering::Relaxed)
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
            let packet = self.sealer.seal(&header, shard);
            if socket.send_to(&packet, to).is_err() {
                return false;
            }
            self.sent.fetch_add(packet.len(), Ordering::Relaxed);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A server answering with the address it saw, as STUN does.
    fn stun_server() -> String {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 64];
            while let Ok((_, SocketAddr::V4(from))) = server.recv_from(&mut buffer) {
                let mut answer = vec![1, 1, 0, 12, 0x21, 0x12, 0xA4, 0x42];
                answer.extend_from_slice(&buffer[8..20]);
                answer.extend_from_slice(&[0, 0x20, 0, 8, 0, 1]);
                answer.extend_from_slice(&(from.port() ^ 0x2112).to_be_bytes());
                answer.extend(from.ip().octets().iter().zip([0x21, 0x12, 0xA4, 0x42]).map(|(a, b)| a ^ b));
                server.send_to(&answer, from).unwrap();
            }
        });
        address
    }

    // A router closes a path nobody uses (2026-12-23): with no picture to send, probes keep coming.
    #[test]
    fn an_idle_path_is_kept_open() {
        let key = [9u8; 32];
        let (tx, rx) = mpsc::channel();
        let sender = MediaSender::start(&key, true, move |ok| tx.send(ok).unwrap()).unwrap();
        let phone = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        sender.connect(vec![phone.local_addr().unwrap()], Duration::ZERO);
        let opener = Sealer::new(&key, false).unwrap();
        let mut buffer = [0u8; 2048];
        let (n, from) = phone.recv_from(&mut buffer).unwrap();
        assert!(opener.open(&buffer[..n]).is_some());
        phone.send_to(&opener.seal(&Header::signal(Kind::Answer, 0), &[0; 4]), from).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)), Ok(true));
        // What the search for the path had already sent.
        phone.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        while phone.recv_from(&mut buffer).is_ok() {}
        phone.set_read_timeout(Some(KEEP_EVERY * 4)).unwrap();
        for _ in 0..3 {
            let (n, _) = phone.recv_from(&mut buffer).expect("nothing kept the path open");
            assert!(matches!(opener.open(&buffer[..n]), Some((header, _)) if header.kind == Kind::Probe));
        }
    }

    // A phone whose router drops every probe: only its own packet, to the address it was told, can open the path.
    #[test]
    fn phone_behind_a_strict_router_opens_the_path_to_the_located_address() {
        let key = [7u8; 32];
        let (tx, rx) = mpsc::channel();
        let sender = MediaSender::start(&key, true, move |ok| tx.send(ok).unwrap()).unwrap();
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.connect(vec![silent.local_addr().unwrap()], Duration::ZERO);
        let dead = UdpSocket::bind("127.0.0.1:0").unwrap();
        let servers = vec![dead.local_addr().unwrap().to_string(), stun_server()];
        sender.locate(servers, move |address| {
            assert_eq!(address.host, "127.0.0.1");
            let answer = Sealer::new(&key, false).unwrap().seal(&Header::signal(Kind::Answer, 0), &[0; 4]);
            silent.send_to(&answer, (address.host.as_str(), address.port)).unwrap();
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)), Ok(true));
    }
}
