//! The link to the desktop helper the service runs as SYSTEM in this session. While it is up, screen capture and
//! input go through it, so the phone also sees and clicks the lock screen and elevation prompts; without it (no
//! service, or it restarts) they run in this process as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lidlink_core::wire::{self, InputEvent, VideoPacket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeClient;
use windows::Win32::Foundation::HANDLE;

use crate::helper::{genuine_helper, msg, own_session, pipe_name};

static LINK: Mutex<Option<Arc<Link>>> = Mutex::new(None);

struct Slot {
    /// Until the helper says whether the capture opened.
    ready: Option<std::sync::mpsc::SyncSender<bool>>,
    on_packet: Box<dyn FnMut(VideoPacket) -> bool + Send>,
    on_stopped: Option<Box<dyn FnOnce() + Send>>,
    /// The last packet was refused: the rest wait for a keyframe, as a local stream does.
    discard: bool,
}

pub struct Link {
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    slots: Mutex<HashMap<u32, Slot>>,
    next: AtomicU32,
    up: AtomicBool,
}

impl Link {
    fn send(&self, kind: u8, body: &[u8]) {
        let _ = self.out.send(wire::encode(kind, body));
    }
}

fn current() -> Option<Arc<Link>> {
    LINK.lock().unwrap().clone().filter(|l| l.up.load(Acquire))
}

/// Keeps a link to the helper whenever one runs; tries again every two seconds.
pub async fn keep() {
    let name = pipe_name(own_session());
    let mut told = false;
    loop {
        match open(&name) {
            Ok(pipe) => {
                use std::os::windows::io::AsRawHandle;
                match genuine_helper(HANDLE(pipe.as_raw_handle())) {
                    Ok(()) => {
                        eprintln!("desktop helper: linked");
                        told = false;
                        run(pipe).await;
                        eprintln!("desktop helper: link ended");
                    }
                    Err(e) if !told => {
                        told = true;
                        eprintln!("desktop helper: {name} is not Lidlink's ({e}); not using it");
                    }
                    Err(_) => {}
                }
            }
            Err(e) if !told => {
                told = true;
                eprintln!("desktop helper: not running ({e})");
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Opened for reading and writing data only: the pipe does not let users add instances, which plain write access
/// would ask for. Identification only, so whatever answers cannot act as this user.
fn open(name: &str) -> std::io::Result<NamedPipeClient> {
    use windows::Win32::Storage::FileSystem::*;
    unsafe {
        let access = FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_READ_ATTRIBUTES.0 | READ_CONTROL.0 | SYNCHRONIZE.0;
        let handle = CreateFileW(
            &windows::core::HSTRING::from(name),
            access,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
        .map_err(std::io::Error::other)?;
        NamedPipeClient::from_raw_handle(handle.0)
    }
}

async fn run(pipe: NamedPipeClient) {
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let (out, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let link = Arc::new(Link { out, slots: Mutex::new(HashMap::new()), next: AtomicU32::new(1), up: AtomicBool::new(true) });
    *LINK.lock().unwrap() = Some(link.clone());
    let write = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if writer.write_all(&frame).await.is_err() {
                break;
            }
        }
    });
    loop {
        let mut head = [0u8; 5];
        if reader.read_exact(&mut head).await.is_err() {
            break;
        }
        let Some((kind, length)) = wire::header(head) else { break };
        let mut body = vec![0u8; length];
        if reader.read_exact(&mut body).await.is_err() {
            break;
        }
        let mut r = wire::Reader::new(&body);
        let Some(id) = r.u32() else { continue };
        match kind {
            msg::VIDEO => {
                let Some((_, packet)) = VideoPacket::decode(r.rest()) else { continue };
                let mut slots = link.slots.lock().unwrap();
                let Some(slot) = slots.get_mut(&id) else { continue };
                if slot.discard && !packet.keyframe {
                    continue;
                }
                slot.discard = !(slot.on_packet)(packet);
                if slot.discard {
                    link.send(msg::KEYFRAME, &id.to_be_bytes());
                }
            }
            msg::STARTED => {
                if let Some(ready) = link.slots.lock().unwrap().get_mut(&id).and_then(|s| s.ready.take()) {
                    eprintln!("desktop helper: capturing with {}", String::from_utf8_lossy(r.rest()));
                    let _ = ready.send(true);
                }
            }
            msg::STOPPED => {
                let mut slots = link.slots.lock().unwrap();
                let Some(slot) = slots.get_mut(&id) else { continue };
                if let Some(ready) = slot.ready.take() {
                    let _ = ready.send(false);
                } else if let Some(f) = slot.on_stopped.take() {
                    drop(slots);
                    f();
                }
            }
            _ => {}
        }
    }
    link.up.store(false, Release);
    write.abort();
    // Every stream through the helper ends with it; their sessions start them again, here if no helper is back.
    let stopped: Vec<_> = link
        .slots
        .lock()
        .unwrap()
        .values_mut()
        .filter_map(|s| match s.ready.take() {
            Some(ready) => {
                let _ = ready.send(false);
                None
            }
            None => s.on_stopped.take(),
        })
        .collect();
    for f in stopped {
        f();
    }
    let mut slot = LINK.lock().unwrap();
    if slot.as_ref().is_some_and(|l| Arc::ptr_eq(l, &link)) {
        *slot = None;
    }
}

/// Input for the helper to inject; false when no helper is linked.
pub fn input(event: &InputEvent) -> bool {
    current().map(|link| link.send(msg::INPUT, &event.encoded())).is_some()
}

/// Lets go of every key and button the helper holds.
pub fn release() {
    if let Some(link) = current() {
        link.send(msg::RELEASE, &[]);
    }
}

/// False when no helper is linked: the caller sends it itself.
pub fn nudge() -> bool {
    current().map(|link| link.send(msg::NUDGE, &[])).is_some()
}

/// A display's video, captured by the helper when it is linked, else in this process.
pub enum Stream {
    Local(lidlink_capture::VideoStream),
    Helper { link: Arc<Link>, id: u32 },
}

impl Stream {
    pub fn start(
        display: u32,
        max_width: u32,
        fps: u32,
        bitrate: u32,
        on_packet: Box<dyn FnMut(VideoPacket) -> bool + Send>,
        on_stopped: Box<dyn FnOnce() + Send>,
    ) -> Result<Stream, String> {
        // An app's window is this user's, and Windows shows it to this user's programs only.
        let app = display >= wire::APP_BASE;
        if app {
            lidlink_capture::raise(display);
        }
        let Some(link) = current().filter(|_| !app) else {
            let stream = lidlink_capture::VideoStream::start(display, max_width, fps, bitrate, on_packet, on_stopped)?;
            eprintln!("capturing with {}", stream.stats().encoder);
            return Ok(Stream::Local(stream));
        };
        let id = link.next.fetch_add(1, Relaxed);
        let (ready, opened) = std::sync::mpsc::sync_channel(1);
        {
            let mut slots = link.slots.lock().unwrap();
            // `run` clears `up` before it empties the slots: past this check, it answers this one too.
            if !link.up.load(Acquire) {
                return Err("the desktop helper went away".into());
            }
            slots.insert(id, Slot { ready: Some(ready), on_packet, on_stopped: Some(on_stopped), discard: false });
        }
        let mut body = Vec::with_capacity(20);
        for v in [id, display, max_width, fps, bitrate] {
            body.extend_from_slice(&v.to_be_bytes());
        }
        link.send(msg::START, &body);
        // As a local capture does, wait for the capture to open, so failures back off the same way; the reply comes
        // on another task, so this worker steps aside meanwhile.
        let wait = || opened.recv_timeout(Duration::from_secs(10)).unwrap_or(false);
        let ok = match tokio::runtime::Handle::try_current() {
            Ok(_) => tokio::task::block_in_place(wait),
            Err(_) => wait(),
        };
        let stream = Stream::Helper { link, id };
        if ok {
            Ok(stream)
        } else {
            Err("the desktop helper could not capture it".into())
        }
    }

    pub fn request_keyframe(&self) {
        match self {
            Stream::Local(s) => s.request_keyframe(),
            Stream::Helper { link, id } => link.send(msg::KEYFRAME, &id.to_be_bytes()),
        }
    }

    pub fn set_bitrate(&self, bits: u32) {
        match self {
            Stream::Local(s) => s.set_bitrate(bits),
            Stream::Helper { link, id } => link.send(msg::BITRATE, &[id.to_be_bytes(), bits.to_be_bytes()].concat()),
        }
    }

    pub fn update(&self, max_width: u32, fps: u32) {
        match self {
            Stream::Local(s) => s.update(max_width, fps),
            Stream::Helper { link, id } => link.send(msg::UPDATE, &[id.to_be_bytes(), max_width.to_be_bytes(), fps.to_be_bytes()].concat()),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Stream::Helper { link, id } = self {
            link.slots.lock().unwrap().remove(id);
            link.send(msg::STOP, &id.to_be_bytes());
        }
    }
}
