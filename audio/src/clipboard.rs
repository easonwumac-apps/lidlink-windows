//! Plain-text clipboard sync, with the same privacy rules as the Mac host.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

const CF_UNICODETEXT: u32 = 13;
const POLL: Duration = Duration::from_millis(500);
const LIMIT: usize = 1_000_000;

struct Snapshot {
    text: Option<String>,
    private: bool,
}

trait Board {
    fn sequence(&self) -> u32;
    /// `None` when the clipboard could not be read now (another program holds it).
    fn read(&self) -> Option<Snapshot>;
    fn write(&self, text: &str) -> bool;
}

fn sendable(snapshot: Snapshot) -> Option<String> {
    let text = snapshot.text?;
    if snapshot.private || text.is_empty() || text.len() >= LIMIT || text.starts_with("lidlink://pair") {
        return None;
    }
    Some(text)
}

struct Core<B: Board> {
    board: B,
    /// The clipboard change that was already looked at (or written by `set`).
    seen: Mutex<u32>,
}

impl<B: Board> Core<B> {
    fn new(board: B) -> Core<B> {
        let seen = Mutex::new(board.sequence());
        Core { board, seen }
    }

    fn poll(&self) -> Option<String> {
        let mut seen = self.seen.lock().unwrap();
        let sequence = self.board.sequence();
        if sequence == *seen {
            return None;
        }
        let snapshot = self.board.read()?;
        *seen = sequence;
        sendable(snapshot)
    }

    fn set(&self, text: &str) {
        let mut seen = self.seen.lock().unwrap();
        if self.board.write(text) {
            *seen = self.board.sequence();
        }
    }

    fn current(&self) -> Option<String> {
        sendable(self.board.read()?)
    }
}

pub struct Clipboard {
    core: Arc<Core<Win32Board>>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Clipboard {
    pub fn start(mut on_text: Box<dyn FnMut(String) + Send>) -> Clipboard {
        let core = Arc::new(Core::new(Win32Board));
        let (stop, wait) = mpsc::channel::<()>();
        let thread = {
            let core = core.clone();
            thread::Builder::new()
                .name("lidlink-clipboard".into())
                .spawn(move || {
                    while let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(POLL) {
                        if let Some(text) = core.poll() {
                            on_text(text);
                        }
                    }
                })
                .map_err(|e| eprintln!("lidlink-audio: clipboard thread: {e}"))
                .ok()
        };
        Clipboard { core, stop: Some(stop), thread }
    }

    pub fn set(&self, text: &str) {
        self.core.set(text);
    }

    pub fn current(&self) -> Option<String> {
        self.core.current()
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Win32Board;

struct Open;

impl Open {
    fn new() -> Option<Open> {
        for _ in 0..10 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Open);
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe { CloseClipboard() }.ok();
    }
}

/// Bytes of a global clipboard block, copied out. Needs the clipboard to be open.
fn global_bytes(format: u32) -> Option<Vec<u8>> {
    unsafe {
        let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(handle);
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle).ok();
        Some(bytes)
    }
}

impl Board for Win32Board {
    fn sequence(&self) -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn read(&self) -> Option<Snapshot> {
        let _open = Open::new()?;
        unsafe {
            let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
            let cloud = RegisterClipboardFormatW(w!("CanUploadToCloudClipboard"));
            let zero = |format: u32| {
                IsClipboardFormatAvailable(format).is_ok()
                    && global_bytes(format).is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0)
            };
            let private = IsClipboardFormatAvailable(exclude).is_ok() || zero(history) || zero(cloud);
            let text = if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
                global_bytes(CF_UNICODETEXT).map(|b| {
                    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
                    String::from_utf16_lossy(&units)
                })
            } else {
                None
            };
            Some(Snapshot { text, private })
        }
    }

    fn write(&self, text: &str) -> bool {
        let Some(_open) = Open::new() else { return false };
        let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let Ok(handle) = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) else { return false };
            let ptr = GlobalLock(handle) as *mut u16;
            if ptr.is_null() {
                GlobalFree(Some(handle)).ok();
                return false;
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
            GlobalUnlock(handle).ok();
            if EmptyClipboard().is_err() || SetClipboardData(CF_UNICODETEXT, Some(HANDLE(handle.0))).is_err() {
                GlobalFree(Some(handle)).ok();
                return false;
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Fake {
        sequence: Cell<u32>,
        text: RefCell<Option<String>>,
        private: Cell<bool>,
        busy: Cell<bool>,
    }

    impl Fake {
        fn copy(&self, text: &str, private: bool) {
            self.sequence.set(self.sequence.get() + 1);
            *self.text.borrow_mut() = Some(text.into());
            self.private.set(private);
        }
    }

    impl Board for &Fake {
        fn sequence(&self) -> u32 {
            self.sequence.get()
        }
        fn read(&self) -> Option<Snapshot> {
            (!self.busy.get()).then(|| Snapshot { text: self.text.borrow().clone(), private: self.private.get() })
        }
        fn write(&self, text: &str) -> bool {
            // Emptying and setting each change the sequence number.
            self.sequence.set(self.sequence.get() + 2);
            *self.text.borrow_mut() = Some(text.into());
            self.private.set(false);
            true
        }
    }

    fn snap(text: Option<&str>, private: bool) -> Snapshot {
        Snapshot { text: text.map(Into::into), private }
    }

    #[test]
    fn filter_rules() {
        assert_eq!(sendable(snap(Some("hello"), false)).as_deref(), Some("hello"));
        assert_eq!(sendable(snap(Some("secret"), true)), None);
        assert_eq!(sendable(snap(None, false)), None);
        assert_eq!(sendable(snap(Some(""), false)), None);
        assert_eq!(sendable(snap(Some("lidlink://pair?code=1"), false)), None);
        assert!(sendable(snap(Some("see lidlink://pair"), false)).is_some());
        assert!(sendable(snap(Some(&"a".repeat(LIMIT - 1)), false)).is_some());
        assert_eq!(sendable(snap(Some(&"a".repeat(LIMIT)), false)), None);
        // The limit is in UTF-8 bytes, not characters.
        assert_eq!(sendable(snap(Some(&"é".repeat(LIMIT / 2)), false)), None);
    }

    #[test]
    fn reports_each_copy_once_and_not_the_one_present_at_start() {
        let fake = Fake::default();
        fake.copy("before", false);
        let core = Core::new(&fake);
        assert_eq!(core.poll(), None);
        assert_eq!(core.current().as_deref(), Some("before"));
        fake.copy("one", false);
        assert_eq!(core.poll().as_deref(), Some("one"));
        assert_eq!(core.poll(), None);
        fake.copy("one", false);
        assert_eq!(core.poll().as_deref(), Some("one"));
        fake.copy("hunter2", true);
        assert_eq!(core.poll(), None);
        assert_eq!(core.current(), None);
    }

    #[test]
    fn text_from_the_phone_does_not_come_back() {
        let fake = Fake::default();
        let core = Core::new(&fake);
        core.set("from phone");
        assert_eq!(core.poll(), None);
        assert_eq!(core.current().as_deref(), Some("from phone"));
        fake.copy("local", false);
        assert_eq!(core.poll().as_deref(), Some("local"));
    }

    #[test]
    fn a_busy_clipboard_is_retried_at_the_next_poll() {
        let fake = Fake::default();
        let core = Core::new(&fake);
        fake.copy("late", false);
        fake.busy.set(true);
        assert_eq!(core.poll(), None);
        fake.busy.set(false);
        assert_eq!(core.poll().as_deref(), Some("late"));
    }
}
