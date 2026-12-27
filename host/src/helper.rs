//! The desktop helper (`--desktop-helper`): started by the service as SYSTEM in the console session, so it can see
//! and click the lock screen and elevation prompts. It serves one Lidlink of its own session over a named pipe and
//! does only screen capture, encoding and input; links, pairing, files and the clipboard stay in that Lidlink.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{mpsc, Arc, Mutex};

use lidlink_core::wire::{self, InputEvent, VideoPacket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES,
};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Lidlink to helper: [`START`] id display max_width fps bitrate; [`STOP`], [`KEYFRAME`] id; [`BITRATE`] id bits;
/// [`UPDATE`] id max_width fps; [`INPUT`] an encoded input event; [`RELEASE`], [`NUDGE`] nothing.
/// Helper to Lidlink: [`STARTED`] id and the encoder's name once its capture runs; [`VIDEO`] id and an encoded video
/// packet; [`STOPPED`] id when it could not start or stopped.
pub mod msg {
    pub const START: u8 = 1;
    pub const STOP: u8 = 2;
    pub const KEYFRAME: u8 = 3;
    pub const BITRATE: u8 = 4;
    pub const UPDATE: u8 = 5;
    pub const INPUT: u8 = 6;
    pub const RELEASE: u8 = 7;
    pub const NUDGE: u8 = 8;
    pub const VIDEO: u8 = 10;
    pub const STOPPED: u8 = 11;
    pub const STARTED: u8 = 12;
}

/// Packets waiting for the pipe; when it falls behind, the stream drops to the next keyframe.
const BACKLOG: usize = 32;

pub fn pipe_name(session: u32) -> String {
    format!(r"\\.\pipe\LidlinkDesktop-{session}")
}

pub fn own_session() -> u32 {
    let mut session = 0;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
    }
    session
}

fn in_own_session(pid: u32) -> bool {
    let mut session = u32::MAX;
    unsafe { ProcessIdToSessionId(pid, &mut session).is_ok() && session == own_session() }
}

/// Checked by Lidlink before it sends anything: the pipe belongs to SYSTEM (or administrators), which a program
/// running as the user cannot fake. The name carries the session, so that is the helper of this one.
pub fn genuine_helper(pipe: HANDLE) -> Result<(), String> {
    unsafe {
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let got = GetSecurityInfo(pipe, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut descriptor));
        if got.is_err() {
            return Err(format!("owner unreadable ({})", got.0));
        }
        let trusted = IsWellKnownSid(owner, WinLocalSystemSid).as_bool() || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        if trusted { Ok(()) } else { Err("owned by a user".into()) }
    }
}

/// Checked by the helper: the client is this same program, in this same session.
fn same_program(pipe: HANDLE) -> bool {
    let mut pid = 0u32;
    unsafe {
        if GetNamedPipeClientProcessId(pipe, &mut pid).is_err() || !in_own_session(pid) {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        if named.is_err() {
            return false;
        }
        let theirs = String::from_utf16_lossy(&buf[..len as usize]);
        std::env::current_exe().is_ok_and(|ours| ours.to_string_lossy().eq_ignore_ascii_case(&theirs))
    }
}

pub fn run() {
    lidlink_capture::init_dpi_awareness();
    lidlink_capture::follow_input_desktop();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    runtime.block_on(serve());
}

async fn serve() {
    let name = pipe_name(own_session());
    eprintln!("helper: serving {name}");
    let mut first = true;
    loop {
        let pipe = match create(&name, first) {
            Ok(pipe) => pipe,
            Err(e) => {
                eprintln!("helper: pipe: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
        };
        first = false;
        if pipe.connect().await.is_err() {
            continue;
        }
        use std::os::windows::io::AsRawHandle;
        if !same_program(HANDLE(pipe.as_raw_handle())) {
            eprintln!("helper: refused a client that is not Lidlink in this session");
            continue;
        }
        eprintln!("helper: Lidlink connected");
        Client::default().run(pipe).await;
        eprintln!("helper: Lidlink left");
    }
}

/// The pipe only SYSTEM and signed-in users may open, the latter to read and write but not to add instances of their
/// own; the first instance fails if anything else made the name first.
fn create(name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(w!("D:P(A;;GA;;;SY)(A;;0x12018b;;;IU)"), SDDL_REVISION_1, &mut descriptor, None)
            .map_err(std::io::Error::other)?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let created = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, &mut attributes as *mut _ as *mut c_void);
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        created
    }
}

/// Streams by the id Lidlink gave them; `None` while one is still opening.
type Streams = Arc<Mutex<HashMap<u32, Option<lidlink_capture::VideoStream>>>>;

#[derive(Default)]
struct Client {
    streams: Streams,
}

impl Client {
    fn with(&self, id: u32, f: impl FnOnce(&lidlink_capture::VideoStream)) {
        if let Some(Some(stream)) = self.streams.lock().unwrap().get(&id) {
            f(stream);
        }
    }

    async fn run(self, pipe: NamedPipeServer) {
        let (mut reader, mut writer) = tokio::io::split(pipe);
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(BACKLOG);
        let write = tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                if writer.write_all(&frame).await.is_err() {
                    break;
                }
            }
        });
        let input = input_thread(true);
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
            self.handle(kind, &body, &out_tx, &input);
        }
        let _ = input.send(InputJob::Release);
        // The writer goes first: a capture thread waiting to queue a message is let go before it is joined.
        write.abort();
        let _ = write.await;
        let streams: Vec<_> = self.streams.lock().unwrap().drain().filter_map(|(_, s)| s).collect();
        tokio::task::spawn_blocking(move || drop(streams)).await.ok();
    }

    fn handle(&self, kind: u8, body: &[u8], out: &tokio::sync::mpsc::Sender<Vec<u8>>, input: &mpsc::Sender<InputJob>) {
        let mut r = wire::Reader::new(body);
        match kind {
            msg::INPUT => {
                if let Some(event) = InputEvent::decode(body) {
                    let _ = input.send(InputJob::Event(event));
                }
            }
            msg::RELEASE => {
                let _ = input.send(InputJob::Release);
            }
            msg::NUDGE => {
                let _ = input.send(InputJob::Nudge);
            }
            msg::START => {
                let (Some(id), Some(display), Some(width), Some(fps), Some(bitrate)) = (r.u32(), r.u32(), r.u32(), r.u32(), r.u32()) else {
                    return;
                };
                self.streams.lock().unwrap().insert(id, None);
                self.start(id, display, width, fps, bitrate, out.clone());
            }
            msg::STOP => {
                if let Some(id) = r.u32() {
                    let stream = self.streams.lock().unwrap().remove(&id);
                    // Joining the capture thread takes a moment: not on the pipe's task.
                    std::thread::spawn(move || drop(stream));
                }
            }
            msg::KEYFRAME => {
                if let Some(id) = r.u32() {
                    self.with(id, |s| s.request_keyframe());
                }
            }
            msg::BITRATE => {
                if let (Some(id), Some(bits)) = (r.u32(), r.u32()) {
                    self.with(id, |s| s.set_bitrate(bits));
                }
            }
            msg::UPDATE => {
                if let (Some(id), Some(width), Some(fps)) = (r.u32(), r.u32(), r.u32()) {
                    self.with(id, |s| s.update(width, fps));
                }
            }
            _ => {}
        }
    }

    /// Opening a capture waits for its thread: done aside, and a failure reads as the stream stopping.
    fn start(&self, id: u32, display: u32, width: u32, fps: u32, bitrate: u32, out: tokio::sync::mpsc::Sender<Vec<u8>>) {
        let streams = self.streams.clone();
        std::thread::spawn(move || {
            let packets = out.clone();
            let on_packet = Box::new(move |packet: VideoPacket| -> bool {
                let mut body = id.to_be_bytes().to_vec();
                body.extend_from_slice(&packet.encoded(display));
                packets.try_send(wire::encode(msg::VIDEO, &body)).is_ok()
            });
            let stopped = out.clone();
            let on_stopped = Box::new(move || {
                let _ = stopped.blocking_send(wire::encode(msg::STOPPED, &id.to_be_bytes()));
            });
            match lidlink_capture::VideoStream::start(display, width, fps, bitrate, on_packet, on_stopped) {
                Ok(stream) => {
                    let started = [&id.to_be_bytes()[..], stream.stats().encoder.as_bytes()].concat();
                    // Stopped, or Lidlink left, while it opened: let it go.
                    let mut streams = streams.lock().unwrap();
                    match streams.get_mut(&id) {
                        Some(slot) => {
                            *slot = Some(stream);
                            drop(streams);
                            let _ = out.blocking_send(wire::encode(msg::STARTED, &started));
                        }
                        None => {
                            drop(streams);
                            drop(stream);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("helper: capture {display}: {e}");
                    streams.lock().unwrap().remove(&id);
                    let _ = out.blocking_send(wire::encode(msg::STOPPED, &id.to_be_bytes()));
                }
            }
        });
    }
}

pub enum InputJob {
    Event(InputEvent),
    /// Lets go of every held key and button.
    Release,
    /// Restarts the idle time.
    Nudge,
}

/// Input goes through one thread that moves to whichever desktop gets input before each event.
pub fn input_thread(follow_desktop: bool) -> mpsc::Sender<InputJob> {
    let (tx, rx) = mpsc::channel::<InputJob>();
    std::thread::spawn(move || {
        let mut injector = lidlink_input::Injector::new(Box::new(lidlink_capture::display_bounds));
        while let Ok(event) = rx.recv() {
            if follow_desktop {
                lidlink_capture::attach_input_desktop();
            }
            match event {
                InputJob::Event(event) => injector.handle(&event),
                InputJob::Release => injector.release_all(),
                InputJob::Nudge => lidlink_input::nudge(),
            }
        }
        injector.release_all();
    });
    tx
}
