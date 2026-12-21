//! Checks GitHub once a day for a newer Lidlink release; the tray menu then offers its download page.
//! Nothing is sent but the app's version in the User-Agent, and nothing is downloaded or installed here.

use crate::host::Host;
use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

const API_HOST: PCWSTR = w!("api.github.com");
const API_PATH: PCWSTR = w!("/repos/easonwumac-apps/lidlink-windows/releases/latest");
const RELEASES: &str = "https://github.com/easonwumac-apps/lidlink-windows/releases/";
const FIRST_CHECK: Duration = Duration::from_secs(30);
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const TIMEOUT_MS: i32 = 15_000;
const MAX_BODY: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Offer {
    pub version: String,
    pub url: String,
}

/// Looks for a newer release shortly after start and then daily, while its switch is on; failures are logged and retried at the next check.
pub fn start(host: Arc<Host>) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if host.update_check_enabled() {
                match tokio::task::spawn_blocking(check).await {
                    Ok(Ok(Some(offer))) => {
                        eprintln!("update: {} is available", offer.version);
                        host.set_update(offer.version, offer.url);
                    }
                    Ok(Ok(None)) => eprintln!("update: up to date"),
                    Ok(Err(e)) => eprintln!("update: check failed: {e}"),
                    Err(e) => eprintln!("update: check failed: {e}"),
                }
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

fn check() -> Result<Option<Offer>, String> {
    let body = fetch()?;
    offer(&body, env!("CARGO_PKG_VERSION")).map_err(str::to_string)
}

/// The release in a GitHub "latest release" reply, if it is strictly newer than `current`.
fn offer(body: &[u8], current: &str) -> Result<Option<Offer>, &'static str> {
    let json: serde_json::Value = serde_json::from_slice(body).map_err(|_| "unreadable reply")?;
    let tag = json.get("tag_name").and_then(|v| v.as_str()).ok_or("reply has no tag_name")?;
    let (Some(latest), Some(current)) = (parse_version(tag), parse_version(current)) else { return Ok(None) };
    if latest <= current {
        return Ok(None);
    }
    // The page is built from the parsed version, never taken from the reply.
    let version = format!("{}.{}.{}", latest.0, latest.1, latest.2);
    Ok(Some(Offer { url: format!("{RELEASES}tag/v{version}"), version }))
}

/// `v1.2.3` or `1.2.3`; anything else, pre-release tags included, is not a version to offer.
fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = tag.split('.').map(|p| if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) { p.parse::<u64>().ok() } else { None });
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn open(handle: *mut c_void, what: &str) -> Result<Handle, String> {
    if handle.is_null() {
        Err(format!("{what}: {}", windows::core::Error::from_win32()))
    } else {
        Ok(Handle(handle))
    }
}

fn fetch() -> Result<Vec<u8>, String> {
    let agent = windows::core::HSTRING::from(concat!("Lidlink-Windows/", env!("CARGO_PKG_VERSION")));
    let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n".encode_utf16().collect();
    unsafe {
        let session = open(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0), "open")?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS).map_err(|e| format!("timeouts: {e}"))?;
        let connection = open(WinHttpConnect(session.0, API_HOST, INTERNET_DEFAULT_HTTPS_PORT, 0), "connect")?;
        let request = open(
            WinHttpOpenRequest(connection.0, w!("GET"), API_PATH, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
            "request",
        )?;
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|e| format!("send: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| format!("receive: {e}"))?;
        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("status: {e}"))?;
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let mut body = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read).map_err(|e| format!("read: {e}"))?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > MAX_BODY {
                return Err("reply too large".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_as_numbers() {
        assert_eq!(parse_version("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("1.10.3"), Some((1, 10, 3)));
        for bad in ["", "v", "0.2", "0.2.0.1", "v0.2.0-beta", "0.2.0-beta.1", "0.2.0+5", "v.1.2", "a.b.c", "1.-2.3", "1.2.99999999999999999999"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_a_strictly_newer_release_is_offered() {
        let reply = |tag: &str| format!(r#"{{"tag_name":"{tag}","html_url":"{RELEASES}tag/{tag}"}}"#);
        let offered = |tag: &str, current: &str| offer(reply(tag).as_bytes(), current).unwrap();
        assert_eq!(offered("v0.10.0", "0.9.5"), Some(Offer { version: "0.10.0".into(), url: format!("{RELEASES}tag/v0.10.0") }));
        assert_eq!(offered("v0.2.0", "0.1.0").map(|o| o.version), Some("0.2.0".into()));
        assert_eq!(offered("v0.1.0", "0.1.0"), None);
        assert_eq!(offered("v0.1.0", "0.2.0"), None);
        assert_eq!(offered("v0.3.0-beta", "0.1.0"), None);
    }

    #[test]
    fn replies_that_are_not_releases_are_errors() {
        assert!(offer(b"not json", "0.1.0").is_err());
        assert!(offer(br#"{"message":"Not Found"}"#, "0.1.0").is_err());
    }

    #[test]
    fn page_is_built_from_the_version_alone() {
        let body = br#"{"tag_name":"v9.0.0","html_url":"https://github.com/easonwumac-apps/lidlink-windows/releases/../../../x/y"}"#;
        assert_eq!(offer(body, "0.1.0").unwrap().unwrap().url, format!("{RELEASES}tag/v9.0.0"));
    }

    /// Manual: `cargo test -p lidlink-host update::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live() {
        println!("{:?}", check());
    }
}
