//! Adding this PC from a phone nearby without scanning the code (the Mac's `NearbyPairServer`): the phone finds
//! `<name>._lidlink-pair._tcp.local` over Bonjour, both sides swap one-time X25519 keys and show the same six digits,
//! the owner chooses Allow here, and the pairing link goes back sealed with the shared key. The phone commits to its
//! key before it sees ours, so a machine in the middle cannot pick keys that make the digits match.

use lidlink_core::pairing::clean_name;
use lidlink_core::wire::{self, frame};
use lidlink_core::{b64, random_bytes};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use std::ffi::c_void;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::NetworkManagement::Dns::{
    DnsServiceConstructInstance, DnsServiceDeRegister, DnsServiceFreeInstance, DnsServiceRegister, DNS_QUERY_REQUEST_VERSION1,
    DNS_SERVICE_INSTANCE, DNS_SERVICE_REGISTER_REQUEST,
};
use x25519_dalek::{PublicKey, StaticSecret};

const SERVICE_TYPE: &str = "_lidlink-pair._tcp";
const HKDF_INFO: &[u8] = b"lidlink nearby pair";
/// A phone has a minute in all, and ten seconds to reveal its key; one that connects and idles must not hold the only place.
const SESSION: Duration = Duration::from_secs(60);
const REVEAL: Duration = Duration::from_secs(10);
/// A phone sends its commitment as soon as it connects; a connection that sends nothing gives the place up soon.
const COMMIT: Duration = Duration::from_secs(3);
/// Connections from one address in ten minutes, answered or not, so one machine cannot hold the place by reconnecting.
const CONNECTS_PER_ADDRESS: usize = 10;
/// After a phone's key was revealed (its question was asked) and after the owner declined.
const QUIET_AFTER_ASK: Duration = Duration::from_secs(15);
const QUIET_AFTER_DECLINE: Duration = Duration::from_secs(30);
/// At most this many questions an hour, and per address, so a stranger cannot keep the dialog coming.
const ASKS_PER_HOUR: usize = 12;
const ASKS_PER_ADDRESS: usize = 3;
/// Every offer counts, answered or not: a machine posing as the phone could otherwise try keys until its digits
/// matched, dropping each before it reveals.
const OFFERS_PER_HOUR: usize = 30;
/// So one machine alone cannot use up the hour's offers for everyone.
const OFFERS_PER_ADDRESS: usize = 5;
const MAX_FRAME: usize = 4096;

/// (phone name, digits, set once the phone has left: the question should close).
pub type Ask = Arc<dyn Fn(String, String, Arc<AtomicBool>) -> bool + Send + Sync>;
pub type Grant = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Serialize, Deserialize)]
struct Commit {
    name: String,
    #[serde(with = "b64")]
    commit: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Offer {
    name: String,
    host: String,
    #[serde(with = "b64")]
    key: Vec<u8>,
    #[serde(with = "b64")]
    nonce: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Reveal {
    #[serde(with = "b64")]
    key: Vec<u8>,
    #[serde(with = "b64")]
    nonce: Vec<u8>,
}

fn commitment(key: &[u8], nonce: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update(key).chain_update(nonce).finalize().into()
}

fn salt(reveal: &Reveal, offer: &Offer) -> Vec<u8> {
    [&reveal.key[..], &offer.key, &reveal.nonce, &offer.nonce].concat()
}

/// What both screens show; the same only when neither key was swapped on the way.
fn code(reveal: &Reveal, offer: &Offer) -> String {
    let digest = Sha256::new().chain_update(b"code").chain_update(salt(reveal, offer)).finalize();
    let number = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03} {:03}", number / 1000, number % 1000)
}

fn seal_key(secret: &[u8; 32], reveal: &Reveal, offer: &Offer) -> [u8; 32] {
    let mut key = [0u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(&salt(reveal, offer)), secret).expand(HKDF_INFO, &mut key).expect("32 bytes is a valid length");
    key
}

/// CryptoKit's `ChaChaPoly.seal(...).combined`: nonce, ciphertext, tag.
fn seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    let nonce: [u8; 12] = random_bytes();
    let sealed = ChaCha20Poly1305::new(Key::from_slice(key)).encrypt(Nonce::from_slice(&nonce), plain).expect("chacha20poly1305 seals any length");
    [&nonce[..], &sealed].concat()
}

async fn read_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    reader.read_exact(&mut head).await?;
    let (kind, length) = wire::header(head).filter(|(_, length)| *length <= MAX_FRAME).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    Ok((kind, body))
}

fn bad() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

#[derive(Default)]
struct State {
    busy: bool,
    asking: bool,
    quiet_until: Option<Instant>,
    asks: Vec<(Instant, IpAddr)>,
    offers: Vec<(Instant, IpAddr)>,
    connects: Vec<(Instant, IpAddr)>,
}

struct Shared {
    host_id: String,
    name: String,
    ask: Ask,
    grant: Grant,
    state: Mutex<State>,
}

/// The one place: held while a phone is connected.
struct Slot(Arc<Shared>);

impl Slot {
    fn take(shared: &Arc<Shared>, from: IpAddr) -> Option<Slot> {
        let mut state = shared.state.lock().unwrap();
        let now = Instant::now();
        state.asks.retain(|(time, _)| now.duration_since(*time) < Duration::from_secs(3600));
        state.offers.retain(|(time, _)| now.duration_since(*time) < Duration::from_secs(3600));
        state.connects.retain(|(time, _)| now.duration_since(*time) < Duration::from_secs(600));
        if state.connects.iter().filter(|(_, a)| *a == from).count() >= CONNECTS_PER_ADDRESS {
            return None;
        }
        if state.offers.len() >= OFFERS_PER_HOUR || state.offers.iter().filter(|(_, a)| *a == from).count() >= OFFERS_PER_ADDRESS {
            return None;
        }
        let quiet = state.quiet_until.is_some_and(|until| now < until);
        if state.busy || state.asking || quiet || state.asks.len() >= ASKS_PER_HOUR || state.asks.iter().filter(|(_, a)| *a == from).count() >= ASKS_PER_ADDRESS {
            return None;
        }
        state.busy = true;
        state.connects.push((now, from));
        Some(Slot(shared.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().busy = false;
    }
}

/// Held by the owner's question for as long as its dialog may be up, even after the phone left, so two dialogs never stack.
struct Asking(Arc<Shared>);

impl Asking {
    fn new(shared: &Arc<Shared>) -> Asking {
        shared.state.lock().unwrap().asking = true;
        Asking(shared.clone())
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().asking = false;
    }
}

/// Closes the owner's question however the session ends: the phone leaving, or the session's time running out.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Phones nearby only: a private, link-local or unique-local address, not one from across the internet.
fn nearby(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_unicast_link_local() || v6.is_unique_local() || v6.is_loopback(),
    }
}

async fn until_closed(reader: &mut OwnedReadHalf) {
    while read_frame(reader).await.is_ok() {}
}

async fn session(stream: TcpStream, shared: &Arc<Shared>, from: IpAddr) -> io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let mine = StaticSecret::from(random_bytes::<32>());
    let offer = Offer {
        name: shared.name.clone(),
        host: shared.host_id.clone(),
        key: PublicKey::from(&mine).as_bytes().to_vec(),
        nonce: random_bytes::<32>().to_vec(),
    };
    let exchange = async {
        let first = async {
            loop {
                let (kind, body) = read_frame(&mut reader).await?;
                if kind == frame::PAIR_COMMIT {
                    break serde_json::from_slice::<Commit>(&body).map_err(|_| bad());
                }
            }
        };
        let commit = tokio::time::timeout(COMMIT, first).await.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        shared.state.lock().unwrap().offers.push((Instant::now(), from));
        writer.write_all(&wire::encode(frame::PAIR_OFFER, &serde_json::to_vec(&offer).map_err(|_| bad())?)).await?;
        let reveal = loop {
            let (kind, body) = read_frame(&mut reader).await?;
            if kind == frame::PAIR_REVEAL {
                break serde_json::from_slice::<Reveal>(&body).map_err(|_| bad())?;
            }
        };
        io::Result::Ok((commit, reveal))
    };
    let (commit, reveal) = tokio::time::timeout(REVEAL, exchange).await.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let theirs: [u8; 32] = reveal.key[..].try_into().map_err(|_| bad())?;
    if commitment(&reveal.key, &reveal.nonce)[..] != commit.commit[..] {
        return Err(bad());
    }
    let secret = mine.diffie_hellman(&PublicKey::from(theirs));
    if !secret.was_contributory() {
        return Err(bad());
    }
    {
        let mut state = shared.state.lock().unwrap();
        let now = Instant::now();
        state.asks.push((now, from));
        state.quiet_until = Some(now + QUIET_AFTER_ASK);
    }
    let key = seal_key(secret.as_bytes(), &reveal, &offer);
    // A name that cannot pose as other words in the dialog.
    let phone = clean_name(&commit.name);
    let digits = code(&reveal, &offer);

    let asking = Asking::new(shared);
    let ask = shared.ask.clone();
    let name = phone.clone();
    let gone = Gone(Arc::new(AtomicBool::new(false)));
    let left = gone.0.clone();
    let mut question = tokio::task::spawn_blocking(move || {
        let _asking = asking;
        ask(name, digits, left)
    });
    // A phone that leaves while the owner decides gets no answer: nothing is granted to a phone that is gone.
    let allowed = tokio::select! {
        answer = &mut question => answer.unwrap_or(false),
        _ = until_closed(&mut reader) => return Ok(()),
    };
    let grant = shared.grant.clone();
    let url = if allowed { tokio::task::spawn_blocking(move || grant(&phone)).await.ok().flatten() } else { None };
    match url {
        Some(url) => {
            writer.write_all(&wire::encode(frame::PAIR_GRANT, &seal(&key, url.as_bytes()))).await?;
        }
        None => {
            if !allowed {
                shared.state.lock().unwrap().quiet_until = Some(Instant::now() + QUIET_AFTER_DECLINE);
            }
            writer.write_all(&wire::encode(frame::DENIED, &[])).await?;
        }
    }
    let _ = writer.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), until_closed(&mut reader)).await;
    Ok(())
}

async fn serve(listener: TcpListener, shared: Arc<Shared>) {
    let mut sessions = JoinSet::new();
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        while sessions.try_join_next().is_some() {}
        let from = peer.ip().to_canonical();
        if !nearby(from) {
            continue;
        }
        let Some(slot) = Slot::take(&shared, from) else { continue };
        let _ = stream.set_nodelay(true);
        let shared = shared.clone();
        sessions.spawn(async move {
            let _slot = slot;
            let _ = tokio::time::timeout(SESSION, session(stream, &shared, from)).await;
        });
    }
}

fn bind(address: SocketAddr, dual: bool) -> io::Result<TcpListener> {
    let domain = if address.is_ipv6() { Domain::IPV6 } else { Domain::IPV4 };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    if dual {
        socket.set_only_v6(false)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(8)?;
    TcpListener::from_std(socket.into())
}

fn listen() -> io::Result<TcpListener> {
    bind(SocketAddr::from(([0u16; 8], 0)), true).or_else(|_| bind(SocketAddr::from(([0, 0, 0, 0], 0)), false))
}

/// DNS_REQUEST_PENDING (winerror.h).
const DNS_REQUEST_PENDING: u32 = 9506;

struct Advertisement {
    instance: *mut DNS_SERVICE_INSTANCE,
}

unsafe impl Send for Advertisement {}

unsafe extern "system" fn registered(status: u32, _context: *const c_void, _instance: *const DNS_SERVICE_INSTANCE) {
    if status != 0 {
        eprintln!("nearby: register status {status}");
    }
}

impl Advertisement {
    /// `<name>._lidlink-pair._tcp.local` with the host ID as TXT `h`, which the phone matches the Mac against.
    fn start(name: &str, host_id: &str, port: u16) -> Option<Advertisement> {
        let computer = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "lidlink-pc".into());
        // A dot would split the instance name when Windows parses the full name.
        let label: String = name.replace('.', "-").chars().take(40).collect();
        let service = HSTRING::from(format!("{label}.{SERVICE_TYPE}.local"));
        let hostname = HSTRING::from(format!("{computer}.local"));
        let (key, value) = (HSTRING::from("h"), HSTRING::from(host_id));
        let (keys, values) = ([PCWSTR(key.as_ptr())], [PCWSTR(value.as_ptr())]);
        let instance = unsafe {
            DnsServiceConstructInstance(PCWSTR(service.as_ptr()), PCWSTR(hostname.as_ptr()), None, None, port, 0, 0, 1, keys.as_ptr(), values.as_ptr())
        };
        if instance.is_null() {
            return None;
        }
        let status = unsafe { DnsServiceRegister(&request(instance), None) };
        if status != DNS_REQUEST_PENDING {
            eprintln!("nearby: DnsServiceRegister {status}");
            unsafe { DnsServiceFreeInstance(instance) };
            return None;
        }
        Some(Advertisement { instance })
    }
}

fn request(instance: *mut DNS_SERVICE_INSTANCE) -> DNS_SERVICE_REGISTER_REQUEST {
    DNS_SERVICE_REGISTER_REQUEST {
        Version: DNS_QUERY_REQUEST_VERSION1.0,
        InterfaceIndex: 0,
        pServiceInstance: instance,
        pRegisterCompletionCallback: Some(registered),
        pQueryContext: std::ptr::null_mut(),
        hCredentials: Default::default(),
        unicastEnabled: false.into(),
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        unsafe {
            DnsServiceDeRegister(&request(self.instance), None);
            DnsServiceFreeInstance(self.instance);
        }
    }
}

/// Listens for phones nearby and advertises itself until dropped.
pub struct Nearby {
    port: u16,
    task: JoinHandle<()>,
    _advertisement: Option<Advertisement>,
}

impl Nearby {
    /// Must be called inside the tokio runtime. `ask(phone name, "123 456")` blocks until the owner answers (it runs
    /// on a blocking thread); `grant(phone name)` makes the phone a device and returns its pairing link.
    /// None when nothing could listen or advertise (the caller may try again later).
    pub fn start(host_id: String, name: String, ask: Ask, grant: Grant) -> Option<Nearby> {
        Self::launch(host_id, name, ask, grant, true)
    }

    fn launch(host_id: String, name: String, ask: Ask, grant: Grant, advertise: bool) -> Option<Nearby> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let _enter = handle.enter();
        let listener = listen().ok()?;
        let port = listener.local_addr().ok()?.port();
        let advertisement = if advertise { Some(Advertisement::start(&name, &host_id, port)?) } else { None };
        let shared = Arc::new(Shared { host_id, name, ask, grant, state: Mutex::new(State::default()) });
        let task = handle.spawn(serve(listener, shared));
        Some(Nearby { port, task, _advertisement: advertisement })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Nearby {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    use hkdf::Hkdf;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn one_address_cannot_hold_the_place_by_reconnecting() {
        let (ask, grant, _, _) = callbacks(true, None);
        let shared = Arc::new(Shared { host_id: "h".into(), name: "PC".into(), ask, grant, state: Mutex::new(State::default()) });
        let (one, other): (IpAddr, IpAddr) = ("192.168.1.5".parse().unwrap(), "192.168.1.6".parse().unwrap());
        for _ in 0..CONNECTS_PER_ADDRESS {
            drop(Slot::take(&shared, one).expect("under the limit"));
        }
        assert!(Slot::take(&shared, one).is_none());
        assert!(Slot::take(&shared, other).is_some());
    }

    #[test]
    fn only_nearby_addresses_are_let_in() {
        for near in ["192.168.1.5", "10.0.0.2", "172.20.1.1", "169.254.3.4", "127.0.0.1", "fe80::1", "fd12::5", "::1"] {
            assert!(nearby(near.parse().unwrap()), "{near}");
        }
        for far in ["8.8.8.8", "100.64.1.1", "2001:db8::1", "2606:4700::1111"] {
            assert!(!nearby(far.parse().unwrap()), "{far}");
        }
    }

    // Computed with Python's hashlib and `cryptography` (X25519, HKDF-SHA256), the way CryptoKit derives them.
    #[test]
    fn code_and_key_match_independent_values() {
        let phone: Vec<u8> = (1..=32).collect();
        let mac: Vec<u8> = (101..=132).collect();
        let reveal = Reveal {
            key: PublicKey::from(&StaticSecret::from(<[u8; 32]>::try_from(&phone[..]).unwrap())).as_bytes().to_vec(),
            nonce: (201..=232).collect(),
        };
        let mine = StaticSecret::from(<[u8; 32]>::try_from(&mac[..]).unwrap());
        let offer = Offer { name: "PC".into(), host: "h".into(), key: PublicKey::from(&mine).as_bytes().to_vec(), nonce: (33..=64).collect() };
        assert_eq!(reveal.key, hex("07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c"));
        assert_eq!(offer.key, hex("5714769d116bf76436ae74bc793d2c30ad1903c59ac5273805c7e2698b410c36"));
        assert_eq!(commitment(&reveal.key, &reveal.nonce).to_vec(), hex("91077bd73960ee104c2f6ffc3d141c3830134db5d379690eefbbb66c37b84c71"));
        let secret = mine.diffie_hellman(&PublicKey::from(<[u8; 32]>::try_from(&reveal.key[..]).unwrap()));
        assert_eq!(secret.as_bytes().to_vec(), hex("c9ea6a3f79a000b60b076d4afc990b272f3f0b5aaa3f0b8713c209273e363863"));
        assert_eq!(code(&reveal, &offer), "096 123");
        assert_eq!(seal_key(secret.as_bytes(), &reveal, &offer).to_vec(), hex("7cd9d4f6d795ea1b30b43b73a17b6b176e85c16e99f37a8badc81cc6d0dc5cef"));
    }

    struct Phone {
        stream: TcpStream,
        secret: StaticSecret,
        reveal: Reveal,
    }

    impl Phone {
        async fn connect(port: u16) -> Phone {
            let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let secret = StaticSecret::from(random_bytes::<32>());
            let reveal = Reveal { key: PublicKey::from(&secret).as_bytes().to_vec(), nonce: random_bytes::<32>().to_vec() };
            Phone { stream, secret, reveal }
        }

        async fn send(&mut self, kind: u8, json: &impl Serialize) {
            self.stream.write_all(&wire::encode(kind, &serde_json::to_vec(json).unwrap())).await.unwrap();
        }

        /// Plays the phone up to the six digits: returns them, the Mac's offer and the shared secret.
        async fn exchange(&mut self, name: &str) -> (Offer, [u8; 32]) {
            let commit = Commit { name: name.into(), commit: commitment(&self.reveal.key, &self.reveal.nonce).to_vec() };
            self.send(frame::PAIR_COMMIT, &commit).await;
            let (kind, body) = read_frame(&mut self.stream).await.unwrap();
            assert_eq!(kind, frame::PAIR_OFFER);
            let offer: Offer = serde_json::from_slice(&body).unwrap();
            let theirs = PublicKey::from(<[u8; 32]>::try_from(&offer.key[..]).unwrap());
            let secret = *self.secret.diffie_hellman(&theirs).as_bytes();
            let reveal = Reveal { key: self.reveal.key.clone(), nonce: self.reveal.nonce.clone() };
            self.send(frame::PAIR_REVEAL, &reveal).await;
            (offer, secret)
        }
    }

    /// The digits and key worked out again from the primitives, one step at a time, not through this module's helpers.
    fn reference(reveal: &Reveal, offer: &Offer, secret: &[u8; 32]) -> (String, [u8; 32]) {
        let mut mixed = Vec::new();
        mixed.extend_from_slice(&reveal.key);
        mixed.extend_from_slice(&offer.key);
        mixed.extend_from_slice(&reveal.nonce);
        mixed.extend_from_slice(&offer.nonce);
        let mut hash = Sha256::new();
        hash.update(b"code");
        hash.update(&mixed);
        let digest = hash.finalize();
        let n = ((digest[0] as u64) << 24 | (digest[1] as u64) << 16 | (digest[2] as u64) << 8 | digest[3] as u64) % 1_000_000;
        let digits = format!("{:03} {:03}", n / 1000, n % 1000);
        let mut okm = [0u8; 32];
        Hkdf::<Sha256>::new(Some(&mixed), secret).expand(b"lidlink nearby pair", &mut okm).unwrap();
        (digits, okm)
    }

    type Calls<T> = Arc<Mutex<Vec<T>>>;

    fn callbacks(allow: bool, url: Option<&str>) -> (Ask, Grant, Calls<(String, String)>, Calls<String>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let granted = Arc::new(Mutex::new(Vec::new()));
        let (a, g) = (asked.clone(), granted.clone());
        let url = url.map(str::to_string);
        let ask: Ask = Arc::new(move |name, digits, _| {
            a.lock().unwrap().push((name, digits));
            allow
        });
        let grant: Grant = Arc::new(move |name| {
            g.lock().unwrap().push(name.to_string());
            url.clone()
        });
        (ask, grant, asked, granted)
    }

    #[tokio::test]
    async fn allowed_phone_gets_the_sealed_link() {
        let link = "lidlink://pair?h=abc&d=def&k=xyz&n=Test%20PC";
        let (ask, grant, asked, granted) = callbacks(true, Some(link));
        let nearby = Nearby::launch("hostid1234".into(), "Test PC".into(), ask, grant, false).unwrap();
        let mut phone = Phone::connect(nearby.port()).await;
        let (offer, secret) = phone.exchange("Eason\u{202E}'s phone\n").await;
        assert_eq!((offer.name.as_str(), offer.host.as_str()), ("Test PC", "hostid1234"));
        let reveal = Reveal { key: phone.reveal.key.clone(), nonce: phone.reveal.nonce.clone() };
        let (digits, key) = reference(&reveal, &offer, &secret);
        let (kind, body) = read_frame(&mut phone.stream).await.unwrap();
        assert_eq!(kind, frame::PAIR_GRANT);
        assert!(body.len() > 12 + 16);
        let plain = ChaCha20Poly1305::new(Key::from_slice(&key)).decrypt(Nonce::from_slice(&body[..12]), &body[12..]).unwrap();
        assert_eq!(plain, link.as_bytes());
        assert_eq!(*asked.lock().unwrap(), vec![("Eason's phone".to_string(), digits)]);
        assert_eq!(*granted.lock().unwrap(), vec!["Eason's phone".to_string()]);
    }

    #[tokio::test]
    async fn declined_phone_is_denied_and_must_wait() {
        let (ask, grant, _, granted) = callbacks(false, Some("lidlink://pair?x"));
        let nearby = Nearby::launch("h".into(), "PC".into(), ask, grant, false).unwrap();
        let mut phone = Phone::connect(nearby.port()).await;
        phone.exchange("Phone").await;
        let (kind, body) = read_frame(&mut phone.stream).await.unwrap();
        assert_eq!((kind, body.len()), (frame::DENIED, 0));
        assert!(granted.lock().unwrap().is_empty());
        // The next try is closed at once.
        let mut second = Phone::connect(nearby.port()).await;
        let mut buffer = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(2), second.stream.read(&mut buffer)).await.unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)));
    }

    #[tokio::test]
    async fn wrong_commitment_is_dropped_without_asking() {
        let (ask, grant, asked, _) = callbacks(true, Some("x"));
        let nearby = Nearby::launch("h".into(), "PC".into(), ask, grant, false).unwrap();
        let mut phone = Phone::connect(nearby.port()).await;
        let commit = Commit { name: "Phone".into(), commit: vec![0; 32] };
        phone.send(frame::PAIR_COMMIT, &commit).await;
        read_frame(&mut phone.stream).await.unwrap();
        let reveal = Reveal { key: phone.reveal.key.clone(), nonce: phone.reveal.nonce.clone() };
        phone.send(frame::PAIR_REVEAL, &reveal).await;
        let closed = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut phone.stream)).await.unwrap();
        assert!(closed.is_err());
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn phone_that_leaves_is_not_granted() {
        let release = Arc::new(AtomicBool::new(false));
        let r = release.clone();
        let ask: Ask = Arc::new(move |_, _, _| {
            while !r.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            true
        });
        let (_, grant, _, granted) = callbacks(true, Some("lidlink://pair?x"));
        let nearby = Nearby::launch("h".into(), "PC".into(), ask, grant, false).unwrap();
        let mut phone = Phone::connect(nearby.port()).await;
        phone.exchange("Phone").await;
        drop(phone);
        tokio::time::sleep(Duration::from_millis(300)).await;
        release.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(granted.lock().unwrap().is_empty());
    }
}
