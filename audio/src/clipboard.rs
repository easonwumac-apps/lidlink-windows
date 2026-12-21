//! Clipboard sync (text, pictures, copied files), with the same privacy rules as the Mac host.

use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::image;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const POLL: Duration = Duration::from_millis(500);
const LIMIT: usize = 1_000_000;
/// Files up to this size (bytes) are sent at once by the Mac; bigger ones are offered and fetched if the person says yes.
pub const OFFER_FROM: u64 = 10_000_000;
const MAX_FILES: usize = 20;

/// One local copy, in the order the Mac reports them: files, else text, else a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipChange {
    Text(String),
    /// PNG bytes, at most `image::MAX_PNG` long.
    Image(Vec<u8>),
    /// Regular files that were copied (at most 20): `small` ones (up to `OFFER_FROM` bytes) are for sending at once,
    /// `large` ones (COPIED_OFFER) for offering. Hidden or outside-home paths are for the file service to refuse.
    Files { small: Vec<PathBuf>, large: Vec<PathBuf> },
}

struct Snapshot {
    text: Option<String>,
    private: bool,
    /// Regular files from CF_HDROP with their sizes.
    files: Vec<(PathBuf, u64)>,
    png: Option<Vec<u8>>,
}

trait Board {
    fn sequence(&self) -> u32;
    /// `None` when the clipboard could not be read now (another program holds it).
    /// A picture is only looked for (and converted) when `image` is set and there is no text or file.
    fn read(&self, image: bool) -> Option<Snapshot>;
    fn write(&self, text: &str) -> bool;
    /// The picture in the form `write_image` puts beside the PNG; None for one that can't be used.
    fn prepare_image(&self, png: &[u8]) -> Option<Vec<u8>>;
    fn write_image(&self, png: &[u8], prepared: &[u8]) -> bool;
}

fn sendable(snapshot: Snapshot) -> Option<ClipChange> {
    if snapshot.private || snapshot.text.as_deref().is_some_and(|t| t.starts_with("lidlink://pair")) {
        return None;
    }
    if !snapshot.files.is_empty() {
        let chosen = &snapshot.files[..snapshot.files.len().min(MAX_FILES)];
        let pick = |large: bool| chosen.iter().filter(|(_, size)| (*size > OFFER_FROM) == large).map(|(p, _)| p.clone()).collect();
        return Some(ClipChange::Files { small: pick(false), large: pick(true) });
    }
    if let Some(text) = snapshot.text {
        return (!text.is_empty() && text.len() < LIMIT).then_some(ClipChange::Text(text));
    }
    snapshot.png.filter(|p| p.len() <= image::MAX_PNG).map(ClipChange::Image)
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

    fn poll(&self) -> Option<ClipChange> {
        let mut seen = self.seen.lock().unwrap();
        let sequence = self.board.sequence();
        if sequence == *seen {
            return None;
        }
        let snapshot = self.board.read(true)?;
        *seen = sequence;
        sendable(snapshot)
    }

    fn set(&self, text: &str) {
        let mut seen = self.seen.lock().unwrap();
        if self.board.write(text) {
            *seen = self.board.sequence();
        }
    }

    fn set_image(&self, png: &[u8]) {
        // Converted before the lock: a large picture takes a while, and text from the phone keeps flowing meanwhile.
        let Some(prepared) = self.board.prepare_image(png) else { return };
        let mut seen = self.seen.lock().unwrap();
        if self.board.write_image(png, &prepared) {
            *seen = self.board.sequence();
        }
    }

    /// The text on the clipboard now, if it is what a new copy of it would send (files hide it, as on the Mac).
    fn current(&self) -> Option<String> {
        match sendable(self.board.read(false)?)? {
            ClipChange::Text(text) => Some(text),
            _ => None,
        }
    }
}

pub struct Clipboard {
    core: Arc<Core<Win32Board>>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Clipboard {
    pub fn start(on_change: Box<dyn Fn(ClipChange) + Send + Sync>) -> Clipboard {
        let core = Arc::new(Core::new(Win32Board));
        let (stop, wait) = mpsc::channel::<()>();
        let thread = {
            let core = core.clone();
            thread::Builder::new()
                .name("lidlink-clipboard".into())
                .spawn(move || {
                    while let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(POLL) {
                        if let Some(change) = core.poll() {
                            on_change(change);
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

    /// Puts a picture (PNG) on the clipboard as "PNG" and CF_DIB; refused if it is not a PNG or is over 8000 pixels a side.
    pub fn set_image(&self, png: &[u8]) {
        self.core.set_image(png);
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

/// Bytes of a global clipboard block, copied out; `None` when it is bigger than `max`. Needs the clipboard to be open.
fn global_bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    unsafe {
        let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(handle);
        if size > max {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle).ok();
        Some(bytes)
    }
}

/// The paths in a CF_HDROP block (a DROPFILES header, then NUL-separated UTF-16 names ended by an empty one).
fn parse_hdrop(bytes: &[u8]) -> Vec<PathBuf> {
    let word = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(start), Some(wide)) = (word(0), word(16)) else { return Vec::new() };
    if wide == 0 || start < 20 {
        return Vec::new();
    }
    let units: Vec<u16> = bytes.get(start as usize..).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    units.split(|&u| u == 0).take_while(|name| !name.is_empty()).map(|name| PathBuf::from(std::ffi::OsString::from_wide(name))).collect()
}

fn regular_files(paths: Vec<PathBuf>) -> Vec<(PathBuf, u64)> {
    paths.into_iter().filter_map(|p| std::fs::metadata(&p).ok().filter(|m| m.is_file()).map(|m| (p, m.len()))).collect()
}

impl Board for Win32Board {
    fn sequence(&self) -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn read(&self, image: bool) -> Option<Snapshot> {
        let _open = Open::new()?;
        unsafe {
            let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
            let cloud = RegisterClipboardFormatW(w!("CanUploadToCloudClipboard"));
            let available = |format: u32| IsClipboardFormatAvailable(format).is_ok();
            let zero = |format: u32| {
                available(format) && global_bytes(format, usize::MAX).is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0)
            };
            let private = available(exclude) || zero(history) || zero(cloud);
            if private {
                return Some(Snapshot { text: None, private, files: Vec::new(), png: None });
            }
            let text = if available(CF_UNICODETEXT) {
                global_bytes(CF_UNICODETEXT, usize::MAX).map(|b| {
                    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
                    String::from_utf16_lossy(&units)
                })
            } else {
                None
            };
            let files = if available(CF_HDROP) {
                global_bytes(CF_HDROP, usize::MAX).map(|b| regular_files(parse_hdrop(&b))).unwrap_or_default()
            } else {
                Vec::new()
            };
            let png = if image && text.is_none() && files.is_empty() {
                let png_format = RegisterClipboardFormatW(w!("PNG"));
                if available(png_format) {
                    global_bytes(png_format, image::MAX_PNG).filter(|b| image::is_png(b))
                } else if available(CF_DIBV5) {
                    global_bytes(CF_DIBV5, image::MAX_DIB).and_then(|b| image::dib_to_png(&b))
                } else if available(CF_DIB) {
                    global_bytes(CF_DIB, image::MAX_DIB).and_then(|b| image::dib_to_png(&b))
                } else {
                    None
                }
            } else {
                None
            };
            Some(Snapshot { text, private, files, png })
        }
    }

    fn write(&self, text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
        put(&[(CF_UNICODETEXT, &bytes)])
    }

    fn prepare_image(&self, png: &[u8]) -> Option<Vec<u8>> {
        // Converted before the clipboard is emptied, so a bad picture leaves what was there.
        image::png_to_dib(png)
    }

    fn write_image(&self, png: &[u8], dib: &[u8]) -> bool {
        let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        put(&[(png_format, png), (CF_DIB, dib)])
    }
}

/// Replaces the clipboard with these formats.
fn put(formats: &[(u32, &[u8])]) -> bool {
    let Some(_open) = Open::new() else { return false };
    unsafe {
        if EmptyClipboard().is_err() {
            return false;
        }
        for (format, bytes) in formats {
            let Ok(handle) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else { return false };
            let ptr = GlobalLock(handle) as *mut u8;
            if ptr.is_null() {
                GlobalFree(Some(handle)).ok();
                return false;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(handle).ok();
            if SetClipboardData(*format, Some(HANDLE(handle.0))).is_err() {
                GlobalFree(Some(handle)).ok();
                return false;
            }
        }
        true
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
        files: RefCell<Vec<(PathBuf, u64)>>,
        png: RefCell<Option<Vec<u8>>>,
        private: Cell<bool>,
        busy: Cell<bool>,
    }

    impl Fake {
        fn copy(&self, text: &str, private: bool) {
            self.sequence.set(self.sequence.get() + 1);
            *self.text.borrow_mut() = Some(text.into());
            self.private.set(private);
        }
        fn copy_picture(&self, png: &[u8]) {
            self.sequence.set(self.sequence.get() + 1);
            *self.text.borrow_mut() = None;
            *self.png.borrow_mut() = Some(png.to_vec());
        }
    }

    impl Board for &Fake {
        fn sequence(&self) -> u32 {
            self.sequence.get()
        }
        fn read(&self, image: bool) -> Option<Snapshot> {
            (!self.busy.get()).then(|| Snapshot {
                text: self.text.borrow().clone(),
                private: self.private.get(),
                files: self.files.borrow().clone(),
                png: if image { self.png.borrow().clone() } else { None },
            })
        }
        fn write(&self, text: &str) -> bool {
            // Emptying and setting each change the sequence number.
            self.sequence.set(self.sequence.get() + 2);
            *self.text.borrow_mut() = Some(text.into());
            self.private.set(false);
            true
        }
        fn prepare_image(&self, _png: &[u8]) -> Option<Vec<u8>> {
            Some(Vec::new())
        }

        fn write_image(&self, png: &[u8], _prepared: &[u8]) -> bool {
            self.sequence.set(self.sequence.get() + 3);
            *self.text.borrow_mut() = None;
            *self.png.borrow_mut() = Some(png.to_vec());
            true
        }
    }

    fn snap(text: Option<&str>, private: bool) -> Snapshot {
        Snapshot { text: text.map(Into::into), private, files: Vec::new(), png: None }
    }

    fn text(s: &str) -> Option<ClipChange> {
        Some(ClipChange::Text(s.into()))
    }

    #[test]
    fn filter_rules() {
        assert_eq!(sendable(snap(Some("hello"), false)), text("hello"));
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
    fn files_beat_text_beat_pictures_and_privacy_beats_all() {
        let file = |name: &str, size: u64| (PathBuf::from(name), size);
        let mut s = snap(Some("a.txt"), false);
        s.png = Some(vec![1]);
        s.files = vec![file("a.txt", 5), file("big.mov", OFFER_FROM + 1), file("edge.bin", OFFER_FROM)];
        assert_eq!(
            sendable(s),
            Some(ClipChange::Files { small: vec!["a.txt".into(), "edge.bin".into()], large: vec!["big.mov".into()] })
        );
        let mut s = snap(Some("words"), false);
        s.png = Some(vec![1]);
        assert_eq!(sendable(s), text("words"));
        let mut s = snap(None, false);
        s.png = Some(vec![1, 2]);
        assert_eq!(sendable(s), Some(ClipChange::Image(vec![1, 2])));
        let mut s = snap(None, false);
        s.png = Some(vec![0; image::MAX_PNG + 1]);
        assert_eq!(sendable(s), None);
        let mut s = snap(Some("lidlink://pair?x"), false);
        s.files = vec![file("a.txt", 1)];
        assert_eq!(sendable(s), None);
        let mut s = snap(None, true);
        s.files = vec![file("a.txt", 1)];
        s.png = Some(vec![1]);
        assert_eq!(sendable(s), None);
    }

    #[test]
    fn at_most_twenty_files() {
        let mut s = snap(None, false);
        s.files = (0..25).map(|i| (PathBuf::from(format!("f{i}")), 1)).collect();
        let Some(ClipChange::Files { small, large }) = sendable(s) else { panic!() };
        assert_eq!((small.len(), large.len()), (20, 0));
        assert_eq!(small[19], PathBuf::from("f19"));
    }

    #[test]
    fn hdrop_names_are_read() {
        let mut block = Vec::new();
        block.extend_from_slice(&20u32.to_le_bytes());
        block.extend_from_slice(&[0; 12]);
        block.extend_from_slice(&1i32.to_le_bytes());
        for name in ["C:\\a b\\x.txt", "D:\\é.bin"] {
            block.extend(name.encode_utf16().chain(Some(0)).flat_map(|u| u.to_le_bytes()));
        }
        block.extend_from_slice(&[0, 0]);
        assert_eq!(parse_hdrop(&block), vec![PathBuf::from("C:\\a b\\x.txt"), PathBuf::from("D:\\é.bin")]);
        // Not wide, or truncated: nothing.
        block[16] = 0;
        assert!(parse_hdrop(&block).is_empty());
        assert!(parse_hdrop(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn regular_files_drop_folders_and_missing_paths() {
        let dir = std::env::temp_dir().join(format!("lidlink-clip-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.txt");
        std::fs::write(&file, b"abc").unwrap();
        let got = regular_files(vec![file.clone(), dir.clone(), dir.join("missing")]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(got, vec![(file, 3)]);
    }

    #[test]
    fn reports_each_copy_once_and_not_the_one_present_at_start() {
        let fake = Fake::default();
        fake.copy("before", false);
        let core = Core::new(&fake);
        assert_eq!(core.poll(), None);
        assert_eq!(core.current().as_deref(), Some("before"));
        fake.copy("one", false);
        assert_eq!(core.poll(), text("one"));
        assert_eq!(core.poll(), None);
        fake.copy("one", false);
        assert_eq!(core.poll(), text("one"));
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
        assert_eq!(core.poll(), text("local"));
    }

    #[test]
    fn a_picture_from_the_phone_does_not_come_back_but_a_local_one_is_reported() {
        let fake = Fake::default();
        let core = Core::new(&fake);
        core.set_image(&[9, 9]);
        assert_eq!(core.poll(), None);
        assert_eq!(core.current(), None);
        fake.copy_picture(&[7]);
        assert_eq!(core.poll(), Some(ClipChange::Image(vec![7])));
    }

    #[test]
    fn a_busy_clipboard_is_retried_at_the_next_poll() {
        let fake = Fake::default();
        let core = Core::new(&fake);
        fake.copy("late", false);
        fake.busy.set(true);
        assert_eq!(core.poll(), None);
        fake.busy.set(false);
        assert_eq!(core.poll(), text("late"));
    }
}
