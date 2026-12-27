//! What the host keeps between runs, encrypted for this Windows user with DPAPI: its id, its phones and its away identity.

use lidlink_core::pairing::Pairing;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub devices: Vec<Pairing>,
    #[serde(default, with = "lidlink_core::b64::option", skip_serializing_if = "Option::is_none")]
    pub cert: Option<Vec<u8>>,
    #[serde(default, with = "lidlink_core::b64::option", skip_serializing_if = "Option::is_none")]
    pub key: Option<Vec<u8>>,
    #[serde(default)]
    pub away_port: u16,
    /// Away-from-home link: contacts the author's rendezvous server and public STUN servers.
    #[serde(default = "yes")]
    pub away_enabled: bool,
    /// The daily check for a newer release.
    #[serde(default = "yes")]
    pub update_check: bool,
    /// No screen saver or automatic lock while a phone watches: off until the owner asks for it.
    #[serde(default)]
    pub no_lock: bool,
}

fn yes() -> bool {
    true
}

impl Default for State {
    fn default() -> State {
        State { host_id: String::new(), devices: Vec::new(), cert: None, key: None, away_port: 0, away_enabled: true, update_check: true, no_lock: false }
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: PathBuf) -> Store {
        Store { path }
    }

    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("Lidlink").join("state.bin")
    }

    /// The saved state, or a new one when there is none. A file that exists but can't be decoded is moved aside,
    /// never overwritten; one that can't be read at all (held by a scanner or a backup at sign-in) is an error.
    pub fn load(&self) -> Result<State, String> {
        let mut tries = 0;
        let sealed = loop {
            match std::fs::read(&self.path) {
                Ok(sealed) => break sealed,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
                Err(e) if tries < 20 => {
                    tries += 1;
                    eprintln!("store: {e}, trying again");
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                Err(e) => return Err(format!("can't read {}: {e}", self.path.display())),
            }
        };
        // DPAPI can refuse for a moment early in a sign-in; only a lasting refusal counts as unreadable.
        let mut plain = unprotect(&sealed);
        for _ in 0..10 {
            if plain.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            plain = unprotect(&sealed);
        }
        match plain.and_then(|plain| serde_json::from_slice::<State>(&plain).ok()) {
            Some(state) => Ok(state),
            None => {
                let aside = self.path.with_extension(format!("unreadable-{}", std::process::id()));
                std::fs::rename(&self.path, &aside).map_err(|e| format!("can't move aside unreadable {}: {e}", self.path.display()))?;
                eprintln!("store: unreadable state moved to {}", aside.display());
                Ok(State::default())
            }
        }
    }

    /// Whether it reached the disk.
    pub fn save(&self, state: &State) -> bool {
        let Ok(plain) = serde_json::to_vec(state) else { return false };
        let Some(sealed) = protect(&plain) else {
            eprintln!("store: DPAPI refused to seal");
            return false;
        };
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let temp = self.path.with_extension("tmp");
        match std::fs::write(&temp, &sealed).and_then(|()| std::fs::rename(&temp, &self.path)) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("store: save failed: {e}");
                false
            }
        }
    }
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
    }
    bytes
}

fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    let input = blob(plain);
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) }.ok()?;
    Some(take(out))
}

fn unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
    let input = blob(sealed);
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) }.ok()?;
    Some(take(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_dpapi() {
        let dir = std::env::temp_dir().join(format!("lidlink-store-test-{}", std::process::id()));
        let store = Store::new(dir.join("state.bin"));
        let mut state = State { host_id: "abcdefghjk".into(), ..Default::default() };
        state.devices.push(Pairing::new("abcdefghjk", "PC"));
        store.save(&state);
        let back = store.load().unwrap();
        assert_eq!(back.host_id, "abcdefghjk");
        assert_eq!(back.devices, state.devices);
        std::fs::write(dir.join("state.bin"), b"garbage").unwrap();
        assert!(store.load().unwrap().host_id.is_empty());
        assert!(!dir.join("state.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switches_default_to_on_and_survive_a_round_trip() {
        let old: State = serde_json::from_str(r#"{"hostId":"abcdefghjk","devices":[],"awayPort":4000}"#).unwrap();
        assert!(old.away_enabled && old.update_check);
        assert!(State::default().away_enabled && State::default().update_check);
        let off = State { away_enabled: false, update_check: false, ..Default::default() };
        let back: State = serde_json::from_slice(&serde_json::to_vec(&off).unwrap()).unwrap();
        assert!(!back.away_enabled && !back.update_check);
        let mixed: State = serde_json::from_str(r#"{"updateCheck":false}"#).unwrap();
        assert!(mixed.away_enabled && !mixed.update_check);
    }

    #[test]
    fn no_lock_is_off_until_chosen() {
        let old: State = serde_json::from_str(r#"{"hostId":"abcdefghjk","devices":[]}"#).unwrap();
        assert!(!old.no_lock && !State::default().no_lock);
        let on = State { no_lock: true, ..Default::default() };
        let back: State = serde_json::from_slice(&serde_json::to_vec(&on).unwrap()).unwrap();
        assert!(back.no_lock);
    }
}
