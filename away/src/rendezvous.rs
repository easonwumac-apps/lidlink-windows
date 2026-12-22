//! Calls through Lidlink's own mailbox: one WebSocket per pairing key,
//! this computer's sealed address kept in it, calls handed up. The worker only ever sees opaque blobs.

use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use futures_util::{SinkExt, StreamExt};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::sync::{watch, Notify};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue, Message};
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

use lidlink_core::pairing::sha256;
use lidlink_core::wire::AwayAddress;

pub const BASE: &str = "wss://lidlink-ai.easonwumac.workers.dev/v1/rv/";
const PING_EVERY: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where a device can be reached (`Cloud.Reach`); this is what gets sealed. Swift's synthesized decoder requires `time`
/// and omits nil keys, so `time` is always written and the options are skipped when empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reach {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<AwayAddress>,
    pub local: Vec<String>,
    pub port: u16,
    #[serde(default, with = "lidlink_core::b64::option", skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Vec<u8>>,
    pub time: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, with = "lidlink_core::b64::option", skip_serializing_if = "Option::is_none")]
    pub proof: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped: Option<AwayAddress>,
}

impl Reach {
    /// Local addresses first (same network, or global IPv6), then the mapped and the public one.
    pub fn candidates(&self) -> Vec<std::net::SocketAddr> {
        let local = self.local.iter().map(|host| (host.as_str(), self.port));
        let outside = [&self.mapped, &self.address].into_iter().flatten().map(|a| (a.host.as_str(), a.port));
        local
            .chain(outside)
            .filter(|(_, port)| *port != 0)
            .filter_map(|(host, port)| host.parse::<std::net::IpAddr>().ok().map(|ip| std::net::SocketAddr::new(ip, port)))
            .collect()
    }

    /// The same address whenever it was seen: only a change in it is worth publishing again.
    pub fn same_place(&self, other: &Reach) -> bool {
        let strip = |a: &Option<AwayAddress>| a.as_ref().map(|a| AwayAddress { time: 0.0, ..a.clone() });
        let strip = |reach: &Reach| Reach { time: 0.0, address: strip(&reach.address), mapped: strip(&reach.mapped), ..reach.clone() };
        strip(self) == strip(other)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn mailbox(key: &[u8]) -> String {
    hex(&sha256(&[b"lidlink-mailbox", key]))
}

/// Proves the computer on a mailbox holds its key; the worker keeps only a hash of it.
pub fn host_token(key: &[u8]) -> String {
    hex(&sha256(&[b"lidlink-mailbox-host", key]))
}

fn seal_cipher(key: &[u8]) -> ChaCha20Poly1305 {
    let mut okm = [0u8; 32];
    Hkdf::<Sha256>::new(None, key).expand(b"lidlink rendezvous", &mut okm).expect("32 bytes");
    ChaCha20Poly1305::new(Key::from_slice(&okm))
}

/// base64 of nonce (12) + ciphertext + tag (16), CryptoKit's `ChaChaPoly` combined form.
pub fn seal(reach: &Reach, key: &[u8]) -> Option<String> {
    seal_bytes(&serde_json::to_vec(reach).ok()?, key, lidlink_core::random_bytes())
}

fn seal_bytes(plain: &[u8], key: &[u8], nonce: [u8; 12]) -> Option<String> {
    let sealed = seal_cipher(key).encrypt(Nonce::from_slice(&nonce), plain).ok()?;
    Some(STANDARD.encode([nonce.as_slice(), &sealed].concat()))
}

pub fn open(blob: &str, key: &[u8]) -> Option<Reach> {
    let data = STANDARD.decode(blob).ok()?;
    if data.len() < 28 {
        return None;
    }
    let (nonce, sealed) = data.split_at(12);
    let plain = seal_cipher(key).decrypt(Nonce::from_slice(nonce), sealed).ok()?;
    serde_json::from_slice(&plain).ok()
}

/// What a mailbox task needs from its owner.
pub(crate) struct Mailbox {
    pub id: String,
    pub key: Vec<u8>,
    pub base: String,
    pub tls: Arc<rustls::ClientConfig>,
    pub reach: watch::Receiver<Option<Reach>>,
    /// Notified to drop the socket and connect again at once (wake from sleep).
    pub kick: Arc<Notify>,
    pub on_call: Arc<dyn Fn(Reach, Vec<u8>) + Send + Sync>,
}

pub(crate) fn tls_config() -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = rustls::ClientConfig::builder_with_provider(crate::identity::ring_provider())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
}

impl Mailbox {
    /// Holds the socket for this mailbox until the task is aborted, reconnecting after a growing pause.
    pub async fn run(mut self) {
        let mut tries = 0u32;
        loop {
            let reason = self.session(&mut tries).await;
            eprintln!("mailbox {}: {:?}, try {}", &self.id[..8], reason, tries + 1);
            if reason == Ended::Kicked {
                tries = 0;
                continue;
            }
            tries += 1;
            // Pushed off by another computer holding this mailbox's key: it has the calls now. Two copies that kept
            // taking it from each other every two seconds used 19,351 worker requests in one morning (2026-12-22).
            let pause = if reason == Ended::Replaced {
                Duration::from_secs(900)
            } else {
                Duration::from_secs((u64::from(tries) * u64::from(tries) * 2).min(120))
            };
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = self.kick.notified() => tries = 0,
            }
        }
    }

    async fn session(&mut self, tries: &mut u32) -> Ended {
        let Ok(url) = format!("{}{}/host", self.base, self.id).into_client_request() else { return Ended::Dropped };
        let mut request = url;
        request.headers_mut().insert("x-host-token", HeaderValue::from_str(&host_token(&self.key)).expect("hex"));
        let connector = Some(Connector::Rustls(self.tls.clone()));
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, connect_async_tls_with_config(request, None, false, connector));
        let mut socket = match connected.await {
            Ok(Ok((socket, _))) => socket,
            _ => return Ended::Dropped,
        };
        if self.send_endpoint(&mut socket).await.is_err() {
            return Ended::Dropped;
        }
        // The backoff is forgiven only after a minute connected, not on the first answer.
        let opened = tokio::time::Instant::now();
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        let mut awaiting = false;
        loop {
            tokio::select! {
                frame = socket.next() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        awaiting = false;
                        if opened.elapsed() > SETTLED { *tries = 0; }
                        if let Some(call) = self.call_in(text.as_str()) {
                            (self.on_call)(call, self.key.clone());
                        }
                    }
                    Some(Ok(Message::Close(Some(close)))) if close.reason.as_str() == "replaced" => return Ended::Replaced,
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Ended::Dropped,
                    Some(Ok(_)) => {
                        awaiting = false;
                        if opened.elapsed() > SETTLED { *tries = 0; }
                    }
                },
                _ = ping.tick() => {
                    // A ping that went unanswered for a whole period: the socket is half-dead, start again.
                    if awaiting || socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                        return Ended::Dropped;
                    }
                    awaiting = true;
                }
                changed = self.reach.changed() => {
                    if changed.is_err() || self.send_endpoint(&mut socket).await.is_err() {
                        return Ended::Dropped;
                    }
                }
                _ = self.kick.notified() => return Ended::Kicked,
            }
        }
    }

    async fn send_endpoint<S>(&mut self, socket: &mut S) -> Result<(), ()>
    where
        S: futures_util::Sink<Message> + Unpin,
    {
        let reach = self.reach.borrow_and_update().clone();
        let Some(blob) = reach.and_then(|reach| seal(&reach, &self.key)) else { return Ok(()) };
        let text = serde_json::json!({ "endpoint": blob }).to_string();
        socket.send(Message::Text(text.into())).await.map_err(|_| ())
    }

    fn call_in(&self, text: &str) -> Option<Reach> {
        let message: std::collections::HashMap<String, String> = serde_json::from_str(text).ok()?;
        open(message.get("call")?, &self.key)
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Ended {
    Dropped,
    Kicked,
    Replaced,
}

const SETTLED: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Vec<u8> {
        (0u8..32).collect()
    }

    fn sample() -> Reach {
        Reach {
            address: Some(AwayAddress { host: "203.0.113.9".into(), port: 50000, strict: false, time: 1.5 }),
            local: vec!["192.168.1.20".into(), "2001:db8::1".into()],
            port: 47000,
            fingerprint: Some(vec![7; 32]),
            time: 788_000_000.25,
            device: None,
            proof: None,
            mapped: None,
        }
    }

    #[test]
    fn mailbox_and_token_hash_the_key_with_their_labels() {
        let mailbox = mailbox(&key());
        let token = host_token(&key());
        assert_eq!(mailbox.len(), 64);
        assert_ne!(mailbox, token);
        assert_eq!(mailbox, hex(&sha256(&[b"lidlink-mailbox", &key()])));
        assert_eq!(token, hex(&sha256(&[b"lidlink-mailbox-host", &key()])));
        assert!(mailbox.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }

    #[test]
    fn seal_round_trips_and_rejects_other_keys_and_damage() {
        let blob = seal(&sample(), &key()).unwrap();
        assert!(blob.len() <= 4096);
        assert_eq!(open(&blob, &key()), Some(sample()));
        assert_eq!(open(&blob, &[9; 32]), None);
        let mut damaged = STANDARD.decode(&blob).unwrap();
        *damaged.last_mut().unwrap() ^= 1;
        assert_eq!(open(&STANDARD.encode(damaged), &key()), None);
    }

    /// HKDF-SHA256 (RFC 5869) and ChaCha20-Poly1305 done by hand from HMAC, as CryptoKit would; the ciphertext of this
    /// fixed input was also produced by Python's `cryptography` (see `KNOWN_BLOB`).
    #[test]
    fn blob_matches_the_swift_algorithm_independently() {
        use lidlink_core::pairing::hmac;
        let prk = hmac(&[0u8; 32], &[&key()]);
        let okm = hmac(&prk, &[b"lidlink rendezvous", &[1u8]]);
        let nonce = [3u8; 12];
        let blob = seal_bytes(b"hello away", &key(), nonce).unwrap();
        let raw = STANDARD.decode(&blob).unwrap();
        assert_eq!(&raw[..12], &nonce);
        assert_eq!(raw.len(), 12 + 10 + 16);
        let plain = ChaCha20Poly1305::new(Key::from_slice(&okm)).decrypt(Nonce::from_slice(&raw[..12]), &raw[12..]).unwrap();
        assert_eq!(plain, b"hello away");
        assert_eq!(blob, KNOWN_BLOB);
    }

    const KNOWN_BLOB: &str = "AwMDAwMDAwMDAwMDz7fXG89pgv+lgqCjJ4kqhm6Xa0KYZSv1c68=";

    #[test]
    fn reach_json_has_swifts_keys() {
        let json: serde_json::Value = serde_json::to_value(sample()).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["address", "fingerprint", "local", "port", "time"]);
        assert_eq!(json["address"], serde_json::json!({"host": "203.0.113.9", "port": 50000, "strict": false, "time": 1.5}));
        assert_eq!(json["fingerprint"], STANDARD.encode([7u8; 32]));
        assert_eq!(json["time"], 788_000_000.25);

        let mut empty = sample();
        empty.address = None;
        empty.fingerprint = None;
        let json = serde_json::to_value(empty).unwrap();
        assert!(json.get("address").is_none() && json.get("fingerprint").is_none() && json.get("mapped").is_none());
    }

    #[test]
    fn reach_reads_what_a_phone_sends() {
        let text = r#"{"address":{"host":"198.51.100.4","port":41234,"strict":true,"time":788000001.5},"local":["10.0.0.5"],"port":50111,
            "fingerprint":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=","time":788000002.75,"device":"abcd2345","proof":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="}"#;
        let reach: Reach = serde_json::from_str(text).unwrap();
        assert_eq!(reach.device.as_deref(), Some("abcd2345"));
        assert_eq!(reach.proof.as_ref().unwrap().len(), 32);
        let addresses: Vec<String> = reach.candidates().iter().map(|a| a.to_string()).collect();
        assert_eq!(addresses, ["10.0.0.5:50111", "198.51.100.4:41234"]);
    }

    #[test]
    fn same_place_ignores_time() {
        let mut other = sample();
        other.time += 60.0;
        other.address.as_mut().unwrap().time += 60.0;
        assert!(sample().same_place(&other));
        other.address.as_mut().unwrap().port += 1;
        assert!(!sample().same_place(&other));
    }
}
