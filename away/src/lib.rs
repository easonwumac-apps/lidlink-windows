//! The "away from home" link of the Windows host: the public address
//! of one fixed UDP port from STUN, swapped with the phone through Lidlink's mailbox, a QUIC endpoint on that port
//! that dials the calling phone (punching both routers) and listens for it, trusted by certificate fingerprint.

mod identity;
mod portmap;
mod rendezvous;
mod stun;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::AbortHandle;

use lidlink_core::pairing::Pairing;
use lidlink_core::wire::AwayAddress;

pub use identity::Identity;
use identity::{client_config, peer_fingerprint, server_config, Fingerprint, Trusts};
use rendezvous::{Mailbox, Reach};
use stun::StunSocket;

/// A frame header with no payload: `Frame.encode(.hello, Data())`. A QUIC stream reaches the other side only once it
/// carries data, so the dialing side opens its stream with it, and the listening side reads it off before the link.
const HELLO: [u8; 5] = [1, 0, 0, 0, 0];
const DIAL_FOR: Duration = Duration::from_secs(20);
const DIAL_EVERY: Duration = Duration::from_secs(4);
const DIAL_TIMEOUT: Duration = Duration::from_secs(6);
const CALL_MAX_AGE: f64 = 120.0;

/// One phone reached from away: the control link's byte stream (same 5-byte-header frames as the LAN link).
pub struct AwayStream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
    pub peer_fingerprint: [u8; 32],
    pub remote: SocketAddr,
    /// Keep alive while the session lives.
    pub connection: quinn::Connection,
}

pub struct Away {
    core: Arc<Core>,
}

struct Core {
    identity: Identity,
    fingerprint: Fingerprint,
    endpoint: quinn::Endpoint,
    stun: Arc<StunSocket>,
    streams: mpsc::Sender<AwayStream>,
    handle: Handle,
    port: u16,
    rendezvous: String,
    /// Off in tests that must not reach the public STUN servers or the router.
    online: bool,
    tls: Arc<rustls::ClientConfig>,
    /// Read by the QUIC verifiers on the endpoint's own tasks, so apart from `state`.
    trust: Arc<RwLock<HashSet<Fingerprint>>>,
    state: Mutex<State>,
    /// Through for this call: no more dials (a late dial took the packets meant for the new link).
    reached: AtomicBool,
    reach_tx: watch::Sender<Option<Reach>>,
    /// The router's forward of the away port, when it granted one a phone can use.
    mapped: Mutex<Option<AwayAddress>>,
    lease: Mutex<Option<portmap::Lease>>,
    remap: Notify,
    publishing: tokio::sync::Mutex<Option<Reach>>,
    tasks: Mutex<Vec<AbortHandle>>,
}

#[derive(Default)]
struct State {
    pairings: Vec<Pairing>,
    /// Fingerprints trusted through a call's proof, and whose pairing it was.
    learned: HashMap<Fingerprint, String>,
    unreported: Vec<(String, Fingerprint)>,
    calls: VecDeque<u64>,
    mailboxes: HashMap<String, Slot>,
}

struct Slot {
    task: AbortHandle,
    kick: Arc<Notify>,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Trusted,
    /// Not known, but signed with this pairing's key.
    Vouched(String),
    Rejected,
}

fn proof_matches(proof: &[u8], expected: &[u8; 32]) -> bool {
    proof.len() == 32 && proof.iter().zip(expected).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// A call is let in for a trusted fingerprint, or when it comes with `Pairing.proof` of its own fingerprint under the
/// key of the pairing it names (and, from a mailbox, the one that mailbox belongs to).
fn verify_call(pairings: &[Pairing], trusted: &HashSet<Fingerprint>, call: &Reach, key: Option<&[u8]>) -> Verdict {
    let Some(fingerprint) = call.fingerprint.as_deref().filter(|f| f.len() == 32) else { return Verdict::Rejected };
    if trusted.contains(fingerprint) {
        return Verdict::Trusted;
    }
    let (Some(device), Some(proof)) = (&call.device, &call.proof) else { return Verdict::Rejected };
    let pairing = pairings
        .iter()
        .find(|p| &p.device == device && key.is_none_or(|k| p.key == k || p.previous.as_deref() == Some(k)));
    let Some(pairing) = pairing else { return Verdict::Rejected };
    let current = proof_matches(proof, &pairing.proof_of(fingerprint, &pairing.key));
    let previous = pairing.previous.as_ref().is_some_and(|old| proof_matches(proof, &pairing.proof_of(fingerprint, old)));
    if current || previous { Verdict::Vouched(device.clone()) } else { Verdict::Rejected }
}

/// This computer's addresses on its own networks: IPv4, and global IPv6 (2000::/3) as `AwayPeer.localHosts`.
fn local_hosts() -> Vec<String> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else { return Vec::new() };
    let mut hosts = Vec::new();
    for interface in interfaces.iter().filter(|i| !i.is_loopback()) {
        let keep = match interface.ip() {
            IpAddr::V4(_) => true,
            IpAddr::V6(ip) => ip.octets()[0] & 0xE0 == 0x20,
        };
        let text = interface.ip().to_string();
        if keep && !hosts.contains(&text) {
            hosts.push(text);
        }
    }
    hosts
}

impl Away {
    /// Binds the away UDP port (`port`: the last one used, 0 for any; reuse it across restarts so routers keep it),
    /// starts the QUIC endpoint (client and server on one socket), STUN, the mailboxes, and answering calls.
    /// Each phone link that opens is sent on `streams`.
    pub async fn start(identity: Identity, port: u16, streams: mpsc::Sender<AwayStream>) -> Result<Away, String> {
        let core = Core::new(identity, port, streams, rendezvous::BASE.to_string(), true)?;
        core.run();
        Ok(Away { core })
    }

    pub fn port(&self) -> u16 {
        self.core.port
    }

    /// The pairings (paired phones plus the pairing code on screen): their keys pick the mailboxes; their fingerprints are
    /// trusted; a call from an unknown fingerprint is accepted only with a valid proof under one of these keys.
    pub fn update(&self, pairings: Vec<Pairing>) {
        self.core.update(pairings);
    }

    /// Publish our reach again now (network change, wake from sleep).
    pub fn republish(&self) {
        let core = self.core.clone();
        for slot in core.state.lock().unwrap().mailboxes.values() {
            slot.kick.notify_one();
        }
        core.remap.notify_one();
        let handle = core.handle.clone();
        handle.spawn(core.publish(true));
    }

    /// A fingerprint was trusted via a call proof (so the host can save it on that pairing): (device, fingerprint).
    pub fn take_learned(&self) -> Vec<(String, [u8; 32])> {
        std::mem::take(&mut self.core.state.lock().unwrap().unreported)
    }
}

impl Drop for Away {
    fn drop(&mut self) {
        self.core.endpoint.close(0u32.into(), b"");
        for task in self.core.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
        for slot in self.core.state.lock().unwrap().mailboxes.values() {
            slot.task.abort();
        }
        if let Some(lease) = self.core.lease.lock().unwrap().take() {
            let port = self.core.port;
            self.core.handle.spawn(portmap::unmap(lease, port));
        }
    }
}

fn bind(port: u16) -> Result<std::net::UdpSocket, String> {
    use socket2::{Domain, Protocol, Socket, Type};
    let dual = || -> std::io::Result<Socket> {
        let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_only_v6(false)?;
        socket.bind(&SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
        Ok(socket)
    };
    // Dual-stack, so global IPv6 candidates can be dialed from the same port; plain IPv4 where IPv6 is off.
    let socket = dual().or_else(|_| -> std::io::Result<Socket> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())?;
        Ok(socket)
    });
    let socket = socket.map_err(|e| format!("away port {port}: {e}"))?;
    socket.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(socket.into())
}

impl Core {
    fn new(identity: Identity, port: u16, streams: mpsc::Sender<AwayStream>, rendezvous: String, online: bool) -> Result<Arc<Core>, String> {
        let trust: Arc<RwLock<HashSet<Fingerprint>>> = Arc::default();
        let trusted = trust.clone();
        let trusts: Trusts = Arc::new(move |fingerprint| trusted.read().unwrap().contains(fingerprint));
        let runtime = quinn::default_runtime().ok_or("no tokio runtime")?;
        let socket = bind(port)?;
        let udp: Arc<dyn quinn::AsyncUdpSocket> = Arc::from(runtime.wrap_udp_socket(socket).map_err(|e| e.to_string())?);
        let stun = StunSocket::new(udp);
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(server_config(&identity, trusts)?),
            stun.clone(),
            runtime,
        )
        .map_err(|e| e.to_string())?;
        let port = endpoint.local_addr().map_err(|e| e.to_string())?.port();
        Ok(Arc::new(Core {
            fingerprint: identity.fingerprint(),
            identity,
            endpoint,
            stun,
            streams,
            handle: Handle::current(),
            port,
            rendezvous,
            online,
            tls: rendezvous::tls_config(),
            trust,
            state: Mutex::default(),
            reached: AtomicBool::new(false),
            reach_tx: watch::channel(None).0,
            mapped: Mutex::new(None),
            lease: Mutex::new(None),
            remap: Notify::new(),
            publishing: tokio::sync::Mutex::new(None),
            tasks: Mutex::default(),
        }))
    }

    fn run(self: &Arc<Self>) {
        let core = self.clone();
        let accept = self.handle.spawn(async move {
            while let Some(incoming) = core.endpoint.accept().await {
                tokio::spawn(core.clone().inbound(incoming));
            }
        });
        let core = self.clone();
        // The address is kept fresh: asked again every five minutes, published when it changed.
        let timer = self.handle.spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(300));
            loop {
                every.tick().await;
                core.clone().publish(false).await;
            }
        });
        self.tasks.lock().unwrap().extend([accept.abort_handle(), timer.abort_handle()]);
        if self.online {
            let core = self.clone();
            let mapping = self.handle.spawn(async move { core.keep_mapped().await });
            self.tasks.lock().unwrap().push(mapping.abort_handle());
        }
    }

    /// Keeps the router's forward alive: renewed halfway through the lease, tried again later when refused, and
    /// published whenever the outside address it gives changes.
    async fn keep_mapped(self: Arc<Self>) {
        loop {
            let lease = portmap::map(self.port).await;
            let (found, wait) = match &lease {
                Some(lease) => (portmap::outside(lease.ip, lease.port), portmap::renew_after(lease.lifetime)),
                None => (None, Duration::from_secs(300)),
            };
            *self.lease.lock().unwrap() = lease;
            let changed = {
                let mut mapped = self.mapped.lock().unwrap();
                let changed = mapped.as_ref().map(|a| (&a.host, a.port)) != found.as_ref().map(|a| (&a.host, a.port));
                if changed {
                    *mapped = found;
                }
                changed
            };
            if changed {
                self.clone().publish(false).await;
            }
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.remap.notified() => {}
            }
        }
    }

    fn update(self: &Arc<Self>, pairings: Vec<Pairing>) {
        let mut wanted: HashMap<String, Vec<u8>> = HashMap::new();
        for pairing in &pairings {
            for key in std::iter::once(&pairing.key).chain(pairing.previous.as_ref()) {
                wanted.entry(rendezvous::mailbox(key)).or_insert_with(|| key.clone());
            }
        }
        let mut state = self.state.lock().unwrap();
        let devices: HashSet<&String> = pairings.iter().map(|p| &p.device).collect();
        state.learned.retain(|_, device| devices.contains(device));
        let mut trusted: HashSet<Fingerprint> = state.learned.keys().copied().collect();
        trusted.extend(pairings.iter().filter_map(|p| Fingerprint::try_from(p.fingerprint.as_deref()?).ok()));
        *self.trust.write().unwrap() = trusted;
        state.pairings = pairings;

        state.mailboxes.retain(|id, slot| {
            let keep = wanted.contains_key(id);
            if !keep {
                slot.task.abort();
            }
            keep
        });
        for (id, key) in wanted {
            if state.mailboxes.contains_key(&id) {
                continue;
            }
            let kick = Arc::new(Notify::new());
            let weak: Weak<Core> = Arc::downgrade(self);
            let mailbox = Mailbox {
                id: id.clone(),
                key,
                base: self.rendezvous.clone(),
                tls: self.tls.clone(),
                reach: self.reach_tx.subscribe(),
                kick: kick.clone(),
                on_call: Arc::new(move |call, key| {
                    if let Some(core) = weak.upgrade() {
                        let handle = core.handle.clone();
                        handle.spawn(async move { core.answer(call, key).await });
                    }
                }),
            };
            let task = self.handle.spawn(mailbox.run()).abort_handle();
            state.mailboxes.insert(id, Slot { task, kick });
        }
    }

    /// Asks STUN for the address of the away port and hands the mailboxes this computer's reach if it changed.
    fn publish(self: Arc<Self>, force: bool) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move { self.publish_now(force).await })
    }

    async fn publish_now(self: &Arc<Self>, force: bool) {
        let mut last = self.publishing.lock().await;
        let mut address = if self.online { self.stun.locate().await } else { None };
        if address.is_none() && self.online {
            // No answer (just woken, the network not up yet): the last known address stays, and it is asked again soon.
            address = last.as_ref().and_then(|reach| reach.address.clone());
            let core = self.clone();
            self.handle.spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                if core.stun.locate().await.is_some() {
                    core.publish(false).await;
                }
            });
        }
        let reach = Reach {
            address,
            local: local_hosts(),
            port: self.port,
            fingerprint: Some(self.fingerprint.to_vec()),
            time: lidlink_core::swift_now(),
            device: None,
            proof: None,
            mapped: self.mapped.lock().unwrap().clone(),
        };
        if !force && last.as_ref().is_some_and(|before| before.same_place(&reach)) {
            return;
        }
        *last = Some(reach.clone());
        self.reach_tx.send_replace(Some(reach));
    }

    /// A phone away from home asked to be called: dial it from the away port (its router lets an answer in).
    /// `key`: the pairing key of the mailbox the call came through, which already shows the phone holds it.
    async fn answer(self: Arc<Self>, call: Reach, key: Vec<u8>) {
        if (lidlink_core::swift_now() - call.time).abs() >= CALL_MAX_AGE {
            return;
        }
        let Some(fingerprint) = call.fingerprint.as_deref().and_then(|f| Fingerprint::try_from(f).ok()) else { return };
        {
            let mut state = self.state.lock().unwrap();
            let seen = call.time.to_bits();
            if state.calls.contains(&seen) {
                return;
            }
            state.calls.push_back(seen);
            if state.calls.len() > 16 {
                state.calls.pop_front();
            }
            let trusted = self.trust.read().unwrap().clone();
            match verify_call(&state.pairings, &trusted, &call, Some(&key)) {
                Verdict::Trusted => {}
                Verdict::Vouched(device) => {
                    self.trust.write().unwrap().insert(fingerprint);
                    state.learned.insert(fingerprint, device.clone());
                    state.unreported.push((device, fingerprint));
                }
                Verdict::Rejected => return,
            }
        }
        self.clone().publish(false).await;
        self.reach(call.candidates(), fingerprint);
    }

    /// Dials every candidate from the away port, again every few seconds, until one link opens or the time is up.
    fn reach(self: &Arc<Self>, candidates: Vec<SocketAddr>, peer: Fingerprint) {
        self.reached.store(false, Ordering::SeqCst);
        let core = self.clone();
        self.handle.spawn(async move {
            let deadline = tokio::time::Instant::now() + DIAL_FOR;
            while tokio::time::Instant::now() < deadline && !core.reached.load(Ordering::SeqCst) {
                for address in &candidates {
                    let core = core.clone();
                    let address = *address;
                    tokio::spawn(async move {
                        let Ok(stream) = core.dial(address, peer).await else { return };
                        if core.reached.swap(true, Ordering::SeqCst) {
                            stream.connection.close(0u32.into(), b"");
                        } else {
                            let _ = core.streams.send(stream).await;
                        }
                    });
                }
                tokio::time::sleep(DIAL_EVERY).await;
            }
        });
    }

    /// One connection to a phone that must show this fingerprint, opened with the empty hello.
    async fn dial(&self, address: SocketAddr, peer: Fingerprint) -> Result<AwayStream, String> {
        let config = client_config(&self.identity, peer)?;
        let connecting = self.endpoint.connect_with(config, address, "lidlink").map_err(|e| e.to_string())?;
        let connection = tokio::time::timeout(DIAL_TIMEOUT, connecting).await.map_err(|_| "timeout")?.map_err(|e| e.to_string())?;
        let seen = peer_fingerprint(&connection).ok_or("no certificate")?;
        if seen != peer {
            return Err("wrong certificate".into());
        }
        let (mut send, recv) = connection.open_bi().await.map_err(|e| e.to_string())?;
        send.write_all(&HELLO).await.map_err(|e| e.to_string())?;
        Ok(AwayStream { send, recv, peer_fingerprint: peer, remote: SocketAddr::new(address.ip().to_canonical(), address.port()), connection })
    }

    /// A trusted phone dialed this computer: its link is the stream that opens with the empty hello. One dial can show
    /// up as several streams; the others are left alone (closing one closed the whole connection on the phone).
    async fn inbound(self: Arc<Self>, incoming: quinn::Incoming) {
        let remote = incoming.remote_address();
        let Ok(connecting) = incoming.accept() else { return };
        let Ok(Ok(connection)) = tokio::time::timeout(DIAL_TIMEOUT, connecting).await else { return };
        let Some(peer) = peer_fingerprint(&connection) else { return };
        let adopted = Arc::new(AtomicBool::new(false));
        let mut others = Vec::new();
        while let Ok((send, mut recv)) = connection.accept_bi().await {
            let (core, connection, adopted) = (self.clone(), connection.clone(), adopted.clone());
            let opened = tokio::spawn(async move {
                let mut header = [0u8; 5];
                let read = tokio::time::timeout(Duration::from_secs(10), recv.read_exact(&mut header)).await;
                if !matches!(read, Ok(Ok(()))) || header != HELLO || adopted.swap(true, Ordering::SeqCst) {
                    return Some((send, recv));
                }
                core.reached.store(true, Ordering::SeqCst);
                let remote = SocketAddr::new(remote.ip().to_canonical(), remote.port());
                let _ = core.streams.send(AwayStream { send, recv, peer_fingerprint: peer, remote, connection }).await;
                None
            });
            others.push(opened);
        }
    }
}

#[cfg(test)]
mod tests;
