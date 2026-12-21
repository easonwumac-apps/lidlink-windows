//! What the host keeps between runs, encrypted for this Windows user with DPAPI: its id, its phones and its away identity.

use lidlink_core::pairing::Pairing;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

    /// The saved state, or a new one. A file that exists but can't be read is moved aside, never overwritten.
    pub fn load(&self) -> State {
        let Ok(sealed) = std::fs::read(&self.path) else { return State::default() };
        match unprotect(&sealed).and_then(|plain| serde_json::from_slice::<State>(&plain).ok()) {
            Some(state) => state,
            None => {
                let aside = self.path.with_extension(format!("unreadable-{}", std::process::id()));
                let _ = std::fs::rename(&self.path, &aside);
                eprintln!("store: unreadable state moved to {}", aside.display());
                State::default()
            }
        }
    }

    pub fn save(&self, state: &State) {
        let Ok(plain) = serde_json::to_vec(state) else { return };
        let Some(sealed) = protect(&plain) else {
            eprintln!("store: DPAPI refused to seal");
            return;
        };
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let temp = self.path.with_extension("tmp");
        if std::fs::write(&temp, &sealed).is_ok() {
            if let Err(e) = std::fs::rename(&temp, &self.path) {
                eprintln!("store: save failed: {e}");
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
        let back = store.load();
        assert_eq!(back.host_id, "abcdefghjk");
        assert_eq!(back.devices, state.devices);
        std::fs::write(dir.join("state.bin"), b"garbage").unwrap();
        assert!(store.load().host_id.is_empty());
        assert!(!dir.join("state.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
