//! What the pairing code carries and the keys derived from it.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
/// A key in use this long is changed on the next link.
pub const REKEY_AGE_SECS: f64 = 30.0 * 86_400.0;

pub fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

pub fn code(length: usize) -> String {
    use rand::Rng;
    let mut rng = rand::rngs::OsRng;
    (0..length).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char).collect()
}

/// One phone's pairing with this computer. Each phone gets its own key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    /// This computer's Bonjour name (10 characters of `ALPHABET`).
    pub host: String,
    /// The phone's slot here (8 characters).
    pub device: String,
    #[serde(with = "crate::b64")]
    pub key: Vec<u8>,
    /// This computer's name, as the phone lists it.
    pub name: String,
    /// The phone's name, as this computer lists it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// The phone's away-link certificate fingerprint, once a link swapped them.
    #[serde(default, with = "crate::b64::option", skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    /// The key before the last change, still let in until the phone comes back with the new one.
    #[serde(default, with = "crate::b64::option", skip_serializing_if = "Option::is_none")]
    pub previous: Option<Vec<u8>>,
    /// Seconds since 2001 (Swift's reference date).
    #[serde(default = "crate::swift_now")]
    pub added: f64,
}

impl Pairing {
    pub fn new(host: &str, name: &str) -> Pairing {
        Pairing {
            host: host.to_string(),
            device: code(8),
            key: crate::random_bytes::<32>().to_vec(),
            name: name.to_string(),
            device_name: None,
            fingerprint: None,
            generation: None,
            previous: None,
            added: crate::swift_now(),
        }
    }

    pub fn id(&self) -> String {
        format!("{}.{}", self.host, self.device)
    }

    pub fn tls_identity(id: &str, generation: i64) -> String {
        if generation > 0 { format!("{id}#{generation}") } else { id.to_string() }
    }

    /// The TLS pre-shared keys this pairing opens a link with: (identity, psk), current key first.
    pub fn psk_entries(&self) -> Vec<(String, [u8; 32])> {
        let generation = self.generation.unwrap_or(0);
        let mut entries = Vec::new();
        let identity = Self::tls_identity(&self.id(), generation);
        entries.push((identity.clone(), hmac(&self.key, &[identity.as_bytes()])));
        if let Some(previous) = &self.previous {
            let identity = Self::tls_identity(&self.id(), generation - 1);
            entries.push((identity.clone(), hmac(previous, &[identity.as_bytes()])));
        }
        entries
    }

    pub fn hello_proof(&self, key: &[u8]) -> [u8; 32] {
        hmac(key, &[b"lidlink-hello", self.device.as_bytes()])
    }

    /// Whether a Hello's proof matches; Some(true) on the current key, Some(false) on the previous one.
    pub fn check_hello(&self, proof: &[u8]) -> Option<bool> {
        if proof_matches(proof, &self.hello_proof(&self.key)) {
            return Some(true);
        }
        match &self.previous {
            Some(previous) if proof_matches(proof, &self.hello_proof(previous)) => Some(false),
            _ => None,
        }
    }

    /// An away call's signature over the phone's certificate fingerprint.
    pub fn proof_of(&self, fingerprint: &[u8], key: &[u8]) -> [u8; 32] {
        hmac(key, &[fingerprint, self.device.as_bytes()])
    }

    /// The phone's next key after a link opened on generation `from`; None if the numbers don't follow.
    pub fn rekeyed(&self, key: &[u8], generation: i64, from: i64) -> Option<Pairing> {
        let current = self.generation.unwrap_or(0);
        if key.len() != 32 || generation != from + 1 || !(from == current || (from == current - 1 && self.previous.is_some())) {
            return None;
        }
        let mut next = self.clone();
        if from == current {
            next.previous = Some(self.key.clone());
        }
        next.key = key.to_vec();
        next.generation = Some(generation);
        Some(next)
    }

    /// A pairing link as `url` writes it (tests pin the pairing code with one).
    pub fn from_url(url: &str) -> Option<Pairing> {
        let query = url.strip_prefix("lidlink://pair?")?;
        let mut pairing = Pairing { host: String::new(), device: String::new(), key: Vec::new(), name: "PC".into(), device_name: None, fingerprint: None, generation: None, previous: None, added: crate::swift_now() };
        for item in query.split('&') {
            let (name, value) = item.split_once('=')?;
            match name {
                "h" => pairing.host = value.to_string(),
                "d" => pairing.device = value.to_string(),
                "k" => pairing.key = URL_SAFE_NO_PAD.decode(value.trim_end_matches('=')).ok()?,
                "n" => pairing.name = clean_name(&query_unescape(value)),
                _ => {}
            }
        }
        let valid = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| ALPHABET.contains(&b));
        (valid(&pairing.host, 10) && valid(&pairing.device, 8) && pairing.key.len() == 32).then_some(pairing)
    }

    /// The link the phone scans: `lidlink://pair?h=…&d=…&k=…&n=…[&t=…][&f=…]`.
    pub fn url(&self, tailnet: Option<&str>, fingerprint: Option<&[u8]>) -> String {
        let mut url = format!(
            "lidlink://pair?h={}&d={}&k={}&n={}",
            self.host,
            self.device,
            URL_SAFE_NO_PAD.encode(&self.key),
            query_escape(&self.name)
        );
        if let Some(tailnet) = tailnet {
            url.push_str(&format!("&t={}", query_escape(tailnet)));
        }
        if let Some(fingerprint) = fingerprint {
            url.push_str(&format!("&f={}", URL_SAFE_NO_PAD.encode(fingerprint)));
        }
        url
    }
}

/// Percent-encoding as URLComponents does for a query value: unreserved and a few sub-delims stay.
fn query_escape(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'\'' | b'(' | b')' | b'*'
            | b',' | b';' | b':' | b'@' | b'/' | b'?' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn query_unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A computer name as the phone accepts it: no control characters, slashes or colons, at most 60 characters.
pub fn clean_name(text: &str) -> String {
    let kept: String = text.chars().filter(|c| !c.is_control() && *c != '/' && *c != ':' && !is_format(*c)).collect();
    let trimmed = kept.trim();
    let name = if trimmed.is_empty() { "PC" } else { trimmed };
    name.chars().take(60).collect()
}

fn is_format(c: char) -> bool {
    matches!(c as u32, 0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF)
}

/// Compares in constant time, so the time taken says nothing about how much of a proof was right.
pub fn proof_matches(proof: &[u8], expected: &[u8; 32]) -> bool {
    proof.len() == 32 && proof.iter().zip(expected).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed() -> Pairing {
        Pairing {
            host: "e2etesthst".into(),
            device: "e2edevce".into(),
            key: (0u8..32).collect(),
            name: "My PC".into(),
            device_name: None,
            fingerprint: None,
            generation: None,
            previous: None,
            added: 0.0,
        }
    }

    #[test]
    fn identity_and_psk_follow_generation() {
        let mut p = fixed();
        assert_eq!(p.psk_entries()[0].0, "e2etesthst.e2edevce");
        p.generation = Some(2);
        p.previous = Some(vec![7; 32]);
        let entries = p.psk_entries();
        assert_eq!(entries[0].0, "e2etesthst.e2edevce#2");
        assert_eq!(entries[1].0, "e2etesthst.e2edevce#1");
        assert_eq!(entries[0].1, hmac(&p.key, &[b"e2etesthst.e2edevce#2"]));
    }

    #[test]
    fn hello_proof_checks_current_and_previous() {
        let mut p = fixed();
        let old = p.hello_proof(&p.key);
        p = p.rekeyed(&[9; 32], 1, 0).unwrap();
        assert_eq!(p.check_hello(&old), Some(false));
        assert_eq!(p.check_hello(&p.hello_proof(&p.key)), Some(true));
        assert_eq!(p.check_hello(&[0; 32]), None);
        assert!(p.rekeyed(&[1; 32], 3, 1).is_none());
    }

    #[test]
    fn url_uses_unpadded_url_safe_key() {
        let url = fixed().url(Some("100.64.1.2:49431"), None);
        assert_eq!(url, "lidlink://pair?h=e2etesthst&d=e2edevce&k=AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8&n=My%20PC&t=100.64.1.2:49431");
        let back = Pairing::from_url(&url).unwrap();
        assert_eq!((back.host.as_str(), back.device.as_str(), back.name.as_str()), ("e2etesthst", "e2edevce", "My PC"));
        assert_eq!(back.key, fixed().key);
        assert!(Pairing::from_url("lidlink://pair?h=short&d=e2edevce&k=AA").is_none());
    }

    #[test]
    fn known_hmac_vector() {
        // RFC 4231 test case 2.
        let mac = hmac(b"Jefe", &[b"what do ya want ", b"for nothing?"]);
        assert_eq!(mac[..4], [0x5b, 0xdc, 0xc1, 0x46]);
    }
}
