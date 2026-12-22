//! Files either way over the control link: each FILE payload is 1 byte kind, a 16-byte
//! transfer id, then a JSON `FileOffer` (start) or the next bytes (chunk).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, SyncSender};
#[cfg(test)]
use std::sync::mpsc::{channel, Sender};

use serde::{Deserialize, Serialize};

use crate::winfs;

pub const CHUNK_SIZE: usize = 256 * 1024;
/// Open incoming files at once; each holds a temporary file and a handle.
const MAX_OPEN: usize = 16;
/// Free space kept on the disk whatever the phone sends.
const SPARE: i64 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePart {
    Start = 0,
    Chunk = 1,
    End = 2,
    Cancel = 3,
}

pub type TransferId = [u8; 16];

impl FilePart {
    pub fn encode(self, id: &TransferId, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(17 + body.len());
        out.push(self as u8);
        out.extend_from_slice(id);
        out.extend_from_slice(body);
        out
    }

    pub fn decode(data: &[u8]) -> Option<(FilePart, TransferId, &[u8])> {
        if data.len() < 17 {
            return None;
        }
        let kind = match data[0] {
            0 => FilePart::Start,
            1 => FilePart::Chunk,
            2 => FilePart::End,
            3 => FilePart::Cancel,
            _ => return None,
        };
        Some((kind, data[1..17].try_into().ok()?, &data[17..]))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct FileOffer {
    name: String,
    size: i64,
}

/// Swift's `uuidString`: upper-case hex in 8-4-4-4-12 groups, bytes in RFC 4122 order.
fn uuid_string(id: &TransferId) -> String {
    let hex: String = id.iter().map(|b| format!("{b:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

fn temp_path(id: &TransferId) -> PathBuf {
    std::env::temp_dir().join(format!("lidlink-{}", uuid_string(id)))
}

pub fn downloads_folder() -> PathBuf {
    use windows::Win32::UI::Shell::FOLDERID_Downloads;
    winfs::known_folder(&FOLDERID_Downloads).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Downloads")
    })
}

/// Format (Cf) characters: direction overrides, zero-width marks, BOM and the like.
pub(crate) fn is_format(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x8E2 | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E
        | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

/// Device names ("CON", "nul.txt") that the disk takes as devices, not files.
pub(crate) fn is_reserved(name: &str) -> bool {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
        "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    RESERVED.contains(&name.split('.').next().unwrap_or("").trim_end().to_uppercase().as_str())
}

/// A name from the other side never reaches outside the folder, and stays a name the disk takes.
pub fn safe(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or("");
    let mut cleaned: String = last
        .chars()
        .map(|c| if matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*') { '-' } else { c })
        .filter(|c| !c.is_control() && !is_format(*c))
        .collect();
    while cleaned.len() > 200 {
        cleaned.remove(0);
    }
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() {
        return "File".into();
    }
    if is_reserved(&cleaned) {
        return format!("_{cleaned}");
    }
    cleaned
}

/// Creates (empty) the first free "Report.pdf", "Report 2.pdf", ... in `folder`, so the name is ours from here on.
fn reserve_unique(name: &str, folder: &Path) -> std::io::Result<PathBuf> {
    let (base, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => (&name[..dot], &name[dot + 1..]),
        _ => (name, ""),
    };
    let mut n = 1;
    loop {
        let candidate = match (n, ext.is_empty()) {
            (1, _) => folder.join(name),
            (_, true) => folder.join(format!("{base} {n}")),
            (_, false) => folder.join(format!("{base} {n}.{ext}")),
        };
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

struct Incoming {
    file: File,
    temp: PathBuf,
    name: String,
    size: i64,
    done: i64,
}

impl Incoming {
    fn discard(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.temp);
    }
}

enum Message {
    Part(FilePart, TransferId, Vec<u8>),
    Abort,
    #[cfg(test)]
    Flush(Sender<()>),
}

/// Incoming files from the phone (FILE frames), written on a worker thread so the link's reader never waits on disk.
pub struct FileReceiver {
    queue: SyncSender<Message>,
}

impl FileReceiver {
    /// `on_saved` gets each completed file's final path.
    pub fn new(folder: PathBuf, on_saved: Box<dyn Fn(PathBuf) + Send + Sync>) -> FileReceiver {
        // Bounded: the phone sends its next chunk without waiting, and a slow disk must slow the link, not fill memory.
        let (queue, inbox) = sync_channel(32);
        std::thread::spawn(move || {
            let mut open: HashMap<TransferId, Incoming> = HashMap::new();
            for message in inbox {
                match message {
                    Message::Part(kind, id, body) => apply(&mut open, &folder, &*on_saved, kind, id, &body),
                    Message::Abort => open.drain().for_each(|(_, entry)| entry.discard()),
                    #[cfg(test)]
                    Message::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
            open.drain().for_each(|(_, entry)| entry.discard());
        });
        FileReceiver { queue }
    }

    /// One FILE frame payload; waits while the disk is behind.
    pub fn handle(&self, payload: &[u8]) {
        if let Some((kind, id, body)) = FilePart::decode(payload) {
            let _ = self.queue.send(Message::Part(kind, id, body.to_vec()));
        }
    }

    /// The link dropped mid-file: partial files go.
    pub fn abort_all(&self) {
        // Called on the link's thread: behind a full queue it waits on a thread of its own.
        if let Err(std::sync::mpsc::TrySendError::Full(message)) = self.queue.try_send(Message::Abort) {
            let queue = self.queue.clone();
            std::thread::spawn(move || queue.send(message));
        }
    }

    #[cfg(test)]
    fn flush(&self) {
        let (done, wait) = channel();
        self.queue.send(Message::Flush(done)).unwrap();
        wait.recv().unwrap();
    }
}

fn apply(
    open: &mut HashMap<TransferId, Incoming>,
    folder: &Path,
    on_saved: &(dyn Fn(PathBuf) + Send + Sync),
    kind: FilePart,
    id: TransferId,
    body: &[u8],
) {
    match kind {
        FilePart::Start => {
            let Ok(offer) = serde_json::from_slice::<FileOffer>(body) else { return };
            if offer.size < 0 || (open.len() >= MAX_OPEN && !open.contains_key(&id)) {
                return;
            }
            if let Some(old) = open.remove(&id) {
                old.discard();
            }
            let temp = temp_path(&id);
            if offer.size >= winfs::free_space(&std::env::temp_dir()).saturating_sub(SPARE) {
                return;
            }
            if let Ok(file) = File::create(&temp) {
                open.insert(id, Incoming { file, temp, name: safe(&offer.name), size: offer.size, done: 0 });
            }
        }
        FilePart::Chunk => {
            let Some(entry) = open.get_mut(&id) else { return };
            // A sender that couldn't read the size offers 0: then a generous cap.
            let ceiling = if entry.size > 0 { entry.size } else { 64 << 30 };
            let after = entry.done + body.len() as i64;
            // Every 256 MB the disk is asked again, so several files at once still leave SPARE free.
            let roomy = after >> 28 == entry.done >> 28 || winfs::free_space(&std::env::temp_dir()) > SPARE;
            if after > ceiling || !roomy || entry.file.write_all(body).is_err() {
                if let Some(entry) = open.remove(&id) {
                    entry.discard();
                }
                return;
            }
            entry.done = after;
        }
        FilePart::End => {
            let Some(entry) = open.remove(&id) else { return };
            if entry.done != entry.size {
                return entry.discard();
            }
            let Incoming { file, temp, name, .. } = entry;
            drop(file);
            let saved = std::fs::create_dir_all(folder)
                .and_then(|_| reserve_unique(&name, folder))
                .and_then(|destination| match move_file(&temp, &destination) {
                    Ok(()) => Ok(destination),
                    Err(e) => {
                        let _ = std::fs::remove_file(&destination);
                        Err(e)
                    }
                });
            match saved {
                Ok(destination) => {
                    winfs::mark_downloaded(&destination);
                    on_saved(destination);
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&temp);
                }
            }
        }
        FilePart::Cancel => {
            if let Some(entry) = open.remove(&id) {
                entry.discard();
            }
        }
    }
}

/// Sends one file to the phone on a background thread. `send` puts one FILE frame payload on the link and returns
/// once it has left (false: the link is gone); the next chunk goes only after that, so a big file never queues up.
pub fn send_file(path: PathBuf, send: Box<dyn Fn(Vec<u8>) -> bool + Send>) {
    std::thread::spawn(move || run_send(&path, &*send));
}

/// Several files one after another on one thread: the phone keeps at most 16 open and drops the rest.
pub fn send_files(paths: Vec<PathBuf>, send: Box<dyn Fn(Vec<u8>) -> bool + Send>) {
    std::thread::spawn(move || {
        for path in &paths {
            run_send(path, &*send);
        }
    });
}

fn run_send(path: &Path, send: &dyn Fn(Vec<u8>) -> bool) {
    let Ok(mut file) = File::open(path) else { return };
    let mut id: TransferId = lidlink_core::random_bytes();
    id[6] = id[6] & 0x0F | 0x40;
    id[8] = id[8] & 0x3F | 0x80;
    let size = file.metadata().map(|m| m.len().min(i64::MAX as u64) as i64).unwrap_or(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Ok(offer) = serde_json::to_vec(&FileOffer { name, size }) else { return };
    if !send(FilePart::Start.encode(&id, &offer)) {
        return;
    }
    let mut buffer = vec![0u8; CHUNK_SIZE];
    loop {
        let mut filled = 0;
        while filled < buffer.len() {
            match file.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                // A failed read is not the end of the file: the other end drops what it has.
                Err(_) => {
                    send(FilePart::Cancel.encode(&id, &[]));
                    return;
                }
            }
        }
        if filled == 0 {
            send(FilePart::End.encode(&id, &[]));
            return;
        }
        if !send(FilePart::Chunk.encode(&id, &buffer[..filled])) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const ID: TransferId = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

    fn receiver(dir: &TempDir) -> (FileReceiver, Arc<Mutex<Vec<PathBuf>>>) {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let sink = saved.clone();
        (FileReceiver::new(dir.path.clone(), Box::new(move |p| sink.lock().unwrap().push(p))), saved)
    }

    fn start(r: &FileReceiver, id: TransferId, name: &str, size: i64) {
        r.handle(&FilePart::Start.encode(&id, format!(r#"{{"name":"{name}","size":{size}}}"#).as_bytes()));
    }

    #[test]
    fn part_encoding_matches_swift_uuid_order() {
        let frame = FilePart::Chunk.encode(&ID, b"xy");
        assert_eq!(frame[0], 1);
        assert_eq!(&frame[1..17], &ID);
        assert_eq!(&frame[17..], b"xy");
        let (kind, id, body) = FilePart::decode(&frame).unwrap();
        assert_eq!((kind, id, body), (FilePart::Chunk, ID, &b"xy"[..]));
        assert_eq!(uuid_string(&ID), "01020304-0506-0708-090A-0B0C0D0E0F10");
        assert!(FilePart::decode(&frame[..16]).is_none());
        assert!(FilePart::decode(&[9; 20]).is_none());
        assert!(FilePart::decode(&FilePart::Cancel.encode(&ID, &[])).is_some());
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe("a/b/c.txt"), "c.txt");
        assert_eq!(safe(r"..\..\evil.exe"), "evil.exe");
        assert_eq!(safe("dir/"), "dir");
        assert_eq!(safe("a:b.txt"), "a-b.txt");
        assert_eq!(safe("a\u{0}b\u{7}.txt"), "ab.txt");
        assert_eq!(safe("invoice\u{202E}fdp.exe"), "invoicefdp.exe");
        assert_eq!(safe(".."), "File");
        assert_eq!(safe("."), "File");
        assert_eq!(safe(""), "File");
        assert_eq!(safe("///"), "File");
        assert_eq!(safe("name. . "), "name");
        assert_eq!(safe("NUL.txt"), "_NUL.txt");
        let long = safe(&format!("{}.pdf", "a".repeat(300)));
        assert_eq!(long.len(), 200);
        assert!(long.ends_with(".pdf"));
    }

    #[test]
    fn receives_a_file_and_keeps_names_unique() {
        let dir = TempDir::new();
        let (r, saved) = receiver(&dir);
        for expected in ["Report.pdf", "Report 2.pdf"] {
            let id = lidlink_core::random_bytes();
            start(&r, id, "Report.pdf", 5);
            r.handle(&FilePart::Chunk.encode(&id, b"he"));
            r.handle(&FilePart::Chunk.encode(&id, b"llo"));
            r.handle(&FilePart::End.encode(&id, &[]));
            r.flush();
            let path = saved.lock().unwrap().last().cloned().unwrap();
            assert_eq!(path, dir.path.join(expected));
            assert_eq!(std::fs::read(&path).unwrap(), b"hello");
            assert!(!temp_path(&id).exists());
        }
        let mut stream = dir.path.join("Report.pdf").into_os_string();
        stream.push(":Zone.Identifier");
        assert!(std::fs::read_to_string(stream).unwrap().contains("ZoneId=3"));
    }

    #[test]
    fn rejects_short_and_oversize_and_cleans_on_cancel() {
        let dir = TempDir::new();
        let (r, saved) = receiver(&dir);
        let short = [9u8; 16];
        start(&r, short, "short.bin", 10);
        r.handle(&FilePart::Chunk.encode(&short, b"abc"));
        r.handle(&FilePart::End.encode(&short, &[]));
        let over = [8u8; 16];
        start(&r, over, "over.bin", 3);
        r.handle(&FilePart::Chunk.encode(&over, b"abcd"));
        r.handle(&FilePart::End.encode(&over, &[]));
        let cancelled = [7u8; 16];
        start(&r, cancelled, "gone.bin", 3);
        r.handle(&FilePart::Chunk.encode(&cancelled, b"ab"));
        r.flush();
        assert!(temp_path(&cancelled).exists());
        r.handle(&FilePart::Cancel.encode(&cancelled, &[]));
        let dropped = [6u8; 16];
        start(&r, dropped, "link.bin", 3);
        r.flush();
        assert!(temp_path(&dropped).exists());
        r.abort_all();
        r.flush();
        assert!(saved.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&dir.path).unwrap().count(), 0);
        for id in [short, over, cancelled, dropped] {
            assert!(!temp_path(&id).exists());
        }
    }

    #[test]
    fn sender_and_receiver_round_trip() {
        let dir = TempDir::new();
        let data: Vec<u8> = (0..CHUNK_SIZE * 2 + 1234).map(|i| (i % 251) as u8).collect();
        let source = dir.path.join("source.bin");
        std::fs::write(&source, &data).unwrap();
        let inbox = TempDir::new();
        let (r, saved) = receiver(&inbox);
        let (frames, finished) = channel();
        send_file(source, Box::new(move |payload| frames.send(payload).is_ok()));
        let mut kinds = Vec::new();
        while let Ok(payload) = finished.recv_timeout(Duration::from_secs(10)) {
            kinds.push(payload[0]);
            r.handle(&payload);
        }
        assert_eq!(kinds, [0, 1, 1, 1, 2]);
        r.flush();
        let path = saved.lock().unwrap()[0].clone();
        assert_eq!(std::fs::read(path).unwrap(), data);
    }
}
