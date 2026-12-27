//! One phone's link: reads its frames, streams the displays it watches,
//! applies its input.

use crate::host::Host;
use crate::media::MediaSender;
use lidlink_away::stun;
use lidlink_core::media::SHARD_SIZE;
use lidlink_core::pairing::Pairing;
use lidlink_core::wire::{self, audio, clip_kinds, frame, AwayAddress, AwayKeys, Hello, InputEvent, MediaFeedback, MediaOffer, MediaPath, Rekey, VideoPacket, Watch};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

/// Video over the control link is skipped, never queued, while this much is unsent.
const VIDEO_BACKLOG: usize = 1_500_000;
/// App streams take ids above every display's.

enum Out {
    Frame(Vec<u8>),
    Video(Vec<u8>),
    /// Reports once written, so a file goes a chunk at a time behind everything else.
    Acked(Vec<u8>, std::sync::mpsc::Sender<bool>),
    Close,
}

enum Event {
    StreamStopped(u32),
    Retry(u32),
}

struct Rate {
    bitrate: i64,
    quickest: f64,
    /// Until the picture's path is known it goes over the link itself: at the full rate a slow line queued seconds of
    /// it, with every answer behind (first picture after 10 s at 3 Mbit/s, 2026-12-24).
    searching: bool,
    heard: std::time::Instant,
}

impl Rate {
    fn share(&self, displays: usize) -> u32 {
        let bitrate = if self.searching { self.bitrate.min(4_000_000) } else { self.bitrate };
        (bitrate / displays.max(1) as i64) as u32
    }

    /// Lower fast when frames are lost, raise slowly while they all arrive (the Mac's rule).
    fn adapt(&mut self, feedback: &MediaFeedback, sent: usize, ceiling: i64, elapsed: f64) {
        let total = feedback.received + feedback.lost;
        let loss = if total > 0 { feedback.lost as f64 / total as f64 } else { 0.0 };
        if feedback.frames > 0 {
            self.quickest = self.quickest.min(feedback.spread);
        }
        // Only while much is sent: over a still picture the phone's Wi-Fi dozes between packets, which is no queue (2026-12-26).
        let queueing = feedback.frames > 0
            && feedback.spread > (self.quickest * 2.0).max(self.quickest + 15.0)
            && (sent * 8) as f64 / elapsed.max(0.2) > self.bitrate as f64 * 0.3;
        let rate = |shards: i64| (shards * SHARD_SIZE as i64 * 8) as f64 / elapsed.max(0.2);
        let bitrate = self.bitrate as f64;
        self.bitrate = if feedback.dropped > 0 && loss > 0.1 && rate(total) > bitrate / 2.0 {
            // Far over what the line carries: straight to what came through.
            ((bitrate * 0.7).min(rate(feedback.received) * 0.8) as i64).max(1_500_000)
        } else if feedback.dropped > 0 || loss > 0.02 {
            ((bitrate * 0.7) as i64).max(1_500_000)
        } else if queueing {
            ((bitrate * 0.85) as i64).max(1_500_000)
        } else if loss < 0.005 && feedback.frames > 0 {
            ((bitrate * 1.05) as i64).min(ceiling)
        } else {
            self.bitrate
        };
    }
}

pub struct Session {
    pub id: u64,
    host: Weak<Host>,
    out: mpsc::UnboundedSender<Out>,
    events: mpsc::UnboundedSender<Event>,
    closing: tokio::sync::Notify,
    video_pending: Arc<AtomicUsize>,
    pub away: bool,
    remote: Option<SocketAddr>,
    local: Option<SocketAddr>,
    device: Mutex<Option<Pairing>>,
    /// The name the phone gave.
    phone: Mutex<String>,
    files_app: AtomicBool,
    generation: Mutex<i64>,
    clip_kinds: AtomicU8,
    watch: Mutex<Option<Watch>>,
    rate: Mutex<Rate>,
    udp: AtomicBool,
    media: Mutex<Option<Arc<MediaSender>>>,
    streams: Mutex<HashMap<u32, crate::desktop_link::Stream>>,
    restarts: Mutex<HashMap<u32, u32>>,
    sound: Mutex<Option<lidlink_audio::AudioCapture>>,
    curtain: AtomicBool,
    desktop: Mutex<Option<(u64, wire::Desktop)>>,
    shooting: Arc<AtomicBool>,
}

impl Session {
    /// Runs one link until it ends. `reader`/`writer`: the TLS stream's halves (home) or a QUIC stream's (away).
    pub async fn run<R, W>(host: Arc<Host>, reader: R, writer: W, away: bool, remote: Option<SocketAddr>, local: Option<SocketAddr>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let session = Arc::new(Session {
            id: host.next_session_id(),
            host: Arc::downgrade(&host),
            out: out_tx,
            events: event_tx,
            closing: tokio::sync::Notify::new(),
            video_pending: Arc::new(AtomicUsize::new(0)),
            away,
            remote,
            local,
            device: Mutex::new(None),
            phone: Mutex::new(String::new()),
            files_app: AtomicBool::new(false),
            generation: Mutex::new(0),
            clip_kinds: AtomicU8::new(clip_kinds::STANDARD | clip_kinds::FILES),
            watch: Mutex::new(None),
            rate: Mutex::new(Rate { bitrate: 20_000_000, quickest: f64::INFINITY, searching: false, heard: std::time::Instant::now() }),
            udp: AtomicBool::new(false),
            media: Mutex::new(None),
            streams: Mutex::new(HashMap::new()),
            restarts: Mutex::new(HashMap::new()),
            sound: Mutex::new(None),
            curtain: AtomicBool::new(false),
            desktop: Mutex::new(None),
            shooting: Arc::new(AtomicBool::new(false)),
        });
        host.add_session(session.clone());
        eprintln!("session {}: open from {remote:?} away={away}", session.id);
        let writer_task = tokio::spawn(write_loop(writer, out_rx, session.video_pending.clone()));
        let (frame_tx, mut frame_rx) = mpsc::channel::<(u8, Vec<u8>)>(64);
        let reader_task = tokio::spawn(read_loop(reader, frame_tx));
        let hello_deadline = tokio::time::sleep(Duration::from_secs(10));
        tokio::pin!(hello_deadline);
        loop {
            tokio::select! {
                incoming = frame_rx.recv() => match incoming {
                    Some((kind, data)) => session.frame(&host, kind, data),
                    None => break,
                },
                Some(event) = event_rx.recv() => session.event(event),
                _ = &mut hello_deadline, if session.device_slot().is_none() => {
                    eprintln!("session {}: no hello", session.id);
                    break;
                }
                _ = session.closing.notified() => break,
            }
        }
        reader_task.abort();
        let _ = session.out.send(Out::Close);
        let _ = tokio::time::timeout(Duration::from_secs(2), writer_task).await;
        eprintln!("session {}: closed", session.id);
        host.remove_session(session.id);
    }

    pub fn device_slot(&self) -> Option<String> {
        self.device.lock().unwrap().as_ref().map(|d| d.device.clone())
    }

    pub fn wants_curtain(&self) -> bool {
        self.curtain.load(Ordering::Relaxed)
    }

    /// The desktop size this phone wants and when it asked; None while it doesn't watch that display.
    pub fn desktop(&self) -> Option<(u64, wire::Desktop)> {
        let asked = (*self.desktop.lock().unwrap())?;
        let watching = self.watch.lock().unwrap().as_ref().is_some_and(|w| w.displays.contains(&asked.1.display));
        watching.then_some(asked)
    }

    pub fn clear_curtain(&self) {
        self.curtain.store(false, Ordering::Relaxed);
    }

    /// Asked for at least one display, whether or not its capture runs yet.
    pub fn watching(&self) -> bool {
        self.watch.lock().unwrap().as_ref().is_some_and(|w| !w.displays.is_empty())
    }

    pub fn streaming(&self) -> bool {
        !self.streams.lock().unwrap().is_empty()
    }

    pub fn phone(&self) -> String {
        self.phone.lock().unwrap().clone()
    }

    pub fn files_app(&self) -> bool {
        self.files_app.load(Ordering::Relaxed)
    }

    pub fn clip_kinds(&self) -> u8 {
        self.clip_kinds.load(Ordering::Relaxed)
    }

    pub fn send(&self, kind: u8, payload: &[u8]) {
        let _ = self.out.send(Out::Frame(wire::encode(kind, payload)));
    }

    fn send_json<T: serde::Serialize>(&self, kind: u8, value: &T) {
        if let Ok(data) = serde_json::to_vec(value) {
            self.send(kind, &data);
        }
    }

    fn send_video(&self, payload: &[u8]) -> bool {
        let framed = wire::encode(frame::VIDEO, payload);
        let size = framed.len();
        if self.video_pending.fetch_add(size, Ordering::SeqCst) > VIDEO_BACKLOG {
            self.video_pending.fetch_sub(size, Ordering::SeqCst);
            return false;
        }
        self.out.send(Out::Video(framed)).is_ok()
    }

    /// Files to this phone one after another, a chunk at a time.
    pub fn send_files(self: &Arc<Self>, paths: Vec<std::path::PathBuf>) {
        let out = self.out.clone();
        lidlink_files::send_files(
            paths,
            Box::new(move |payload| {
                let (ack, written) = std::sync::mpsc::channel();
                out.send(Out::Acked(wire::encode(frame::FILE, &payload), ack)).is_ok() && written.recv().unwrap_or(false)
            }),
        );
    }

    pub fn close(&self) {
        self.closing.notify_one();
    }

    /// This phone was removed here: it is told, then dropped.
    pub fn deny(self: &Arc<Self>) {
        self.send(frame::DENIED, &[]);
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            this.close();
        });
    }

    fn frame(self: &Arc<Self>, host: &Arc<Host>, kind: u8, data: Vec<u8>) {
        let Some(device) = self.device.lock().unwrap().clone() else {
            if kind == frame::HELLO {
                match serde_json::from_slice::<Hello>(&data) {
                    Ok(hello) => self.greet(host, hello),
                    Err(e) => eprintln!("session {}: bad hello: {e}", self.id),
                }
            }
            return;
        };
        match kind {
            frame::WATCH => {
                if let Ok(watch) = serde_json::from_slice::<Watch>(&data) {
                    self.apply(watch);
                    host.watching_changed();
                }
            }
            frame::DESKTOP => {
                if let Ok(desktop) = serde_json::from_slice::<wire::Desktop>(&data) {
                    *self.desktop.lock().unwrap() = Some((host.next_session_id(), desktop));
                    host.update_desktop();
                }
            }
            frame::INPUT => {
                if let Some(event) = InputEvent::decode(&data) {
                    host.input(&event);
                }
            }
            frame::KEYFRAME => {
                if let Some(display) = wire::Reader::new(&data).u32() {
                    if let Some(stream) = self.streams.lock().unwrap().get(&display) {
                        stream.request_keyframe();
                    }
                }
            }
            frame::CLIPBOARD => {
                if let Ok(text) = std::str::from_utf8(&data) {
                    if text.chars().count() < 1_000_000 {
                        host.set_clipboard(text);
                    }
                }
            }
            frame::CLIPBOARD_IMAGE => {
                // Decoding a large picture takes a while: not on the link's thread.
                let host = host.clone();
                std::thread::spawn(move || host.set_clipboard_image(&data));
            }
            frame::CLIP_KINDS => {
                if let Some(&kinds) = data.first() {
                    self.clip_kinds.store(kinds, Ordering::Relaxed);
                }
            }
            frame::MEDIA => {
                if let Ok(offer) = serde_json::from_slice::<MediaOffer>(&data) {
                    if offer.key.len() == 32 {
                        self.start_media(offer, host.options.loopback());
                    }
                }
            }
            frame::PING => self.send(frame::PING, &data[..data.len().min(8)]),
            frame::POWER => {
                if let Some(&action) = data.first() {
                    if host.options.dry_input {
                        eprintln!("power: would do {action}");
                    } else {
                        std::thread::spawn(move || crate::power::act(action));
                    }
                }
            }
            frame::WAKE => {
                std::thread::spawn(move || {
                    crate::wake::handle(&data);
                });
            }
            frame::CURTAIN => {
                self.curtain.store(data.first() == Some(&1), Ordering::Relaxed);
                host.update_curtain();
            }
            frame::SCREENSHOT => {
                let mut reader = wire::Reader::new(&data);
                if let (Some(display), Some(width)) = (reader.u32(), reader.u32()) {
                    // One at a time: each is a full-screen grab.
                    if !self.shooting.swap(true, Ordering::AcqRel) {
                        let session = self.clone();
                        std::thread::spawn(move || {
                            if let Some(reply) = crate::thumbnails::screenshot(display, width) {
                                session.send(frame::SCREENSHOT, &reply);
                            }
                            session.shooting.store(false, Ordering::Release);
                        });
                    }
                }
            }
            frame::APP_ICON => {
                let session = self.clone();
                tokio::task::spawn_blocking(move || {
                    let Some(file) = std::str::from_utf8(&data).ok().filter(|f| !f.is_empty() && f.len() < 200) else { return };
                    if let Some(png) = lidlink_capture::icon(file) {
                        session.send(frame::APP_ICON, &[&[file.len() as u8], file.as_bytes(), &png].concat());
                    }
                });
            }
            frame::FEEDBACK => {
                if let Ok(feedback) = serde_json::from_slice::<MediaFeedback>(&data) {
                    self.adapt(feedback);
                }
            }
            frame::AWAY => {
                if let Ok(keys) = serde_json::from_slice::<AwayKeys>(&data) {
                    if keys.fingerprint.len() == 32 {
                        host.set_fingerprint(&device.device, &keys.fingerprint);
                    }
                }
            }
            frame::REKEY => {
                if self.files_app() {
                    return;
                }
                let Ok(request) = serde_json::from_slice::<Rekey>(&data) else { return };
                let Some(key) = request.key.filter(|k| k.len() == 32) else { return };
                let from = *self.generation.lock().unwrap();
                if let Some(saved) = host.rekey(&device.device, &key, request.generation, from) {
                    let generation = saved.generation.unwrap_or(0);
                    *self.generation.lock().unwrap() = generation;
                    self.send_json(frame::REKEY, &Rekey { key: None, generation });
                }
            }
            frame::FILE => tokio::task::block_in_place(|| host.received.handle(&data)),
            frame::FILES => {
                let (files, this) = (host.files.clone(), self.clone());
                tokio::task::spawn_blocking(move || {
                    let reply = files.handle(&data);
                    if !reply.is_empty() {
                        this.send(frame::FILES_REPLY, &reply);
                    }
                });
            }
            frame::PICK_FILES => {
                let this = self.clone();
                tokio::task::spawn_blocking(move || this.send_files(lidlink_files::pick_files()));
            }
            frame::EXTEND => {
                // Not on Windows yet: the phone is told no display could be made.
                self.send_json(frame::EXTEND, &wire::Extend { width: 0, height: 0, display: None });
            }
            _ => {}
        }
    }

    fn greet(self: &Arc<Self>, host: &Arc<Host>, hello: Hello) {
        let checked = hello.proof.as_deref().and_then(|proof| host.check_hello(&hello.device, proof));
        let Some((pairing, current)) = checked else {
            eprintln!("session {}: hello refused for {}", self.id, hello.device);
            self.deny();
            return;
        };
        *self.generation.lock().unwrap() = pairing.generation.unwrap_or(0) - if current { 0 } else { 1 };
        let files = hello.files == Some(true);
        self.files_app.store(files, Ordering::Relaxed);
        let phone: String = hello.name.chars().take(60).collect();
        *self.phone.lock().unwrap() = phone.clone();
        *self.device.lock().unwrap() = Some(pairing.clone());
        eprintln!("session {}: hello from {} ({})", self.id, pairing.device, phone);
        host.replace_older(self);
        host.paired(&pairing, &phone, current && pairing.previous.is_some() && !files);
        self.send_json(frame::INFO, &host.info());
        if let Some(fingerprint) = host.fingerprint() {
            self.send_json(frame::AWAY, &AwayKeys { fingerprint: fingerprint.to_vec(), cloud: None });
        }
        if let Some(text) = host.current_clipboard() {
            self.send(frame::CLIPBOARD, text.as_bytes());
        }
        if host.text_focused() {
            self.send(frame::TEXT_FOCUS, &[1]);
        }
        host.linked();
        host.online_changed();
    }

    fn apply(self: &Arc<Self>, watch: Watch) {
        let fps = watch.fps.clamp(15, 120) as u32;
        let max_width = watch.max_width.clamp(640, 7680) as u32;
        let ceiling = watch.bitrate.clamp(1_000_000, 150_000_000);
        let displays: Vec<u32> = watch.displays.iter().copied().take(8).collect();
        let audio_on = watch.audio == Some(true) && !displays.is_empty();
        let previous = self.watch.lock().unwrap().replace(Watch { displays: displays.clone(), max_width: max_width as i64, fps: fps as i64, bitrate: ceiling, audio: Some(audio_on), quiet_mac: watch.quiet_mac, pcm: watch.pcm });
        self.apply_audio(audio_on);
        let share = {
            let mut rate = self.rate.lock().unwrap();
            if previous.as_ref().map(|p| p.bitrate) != Some(ceiling) {
                rate.bitrate = ceiling.min(if self.away { 8_000_000 } else { 25_000_000 });
            }
            rate.share(displays.len())
        };
        let stale: Vec<crate::desktop_link::Stream> = {
            let mut streams = self.streams.lock().unwrap();
            let gone: Vec<u32> = streams.keys().copied().filter(|d| !displays.contains(d)).collect();
            gone.into_iter().filter_map(|d| streams.remove(&d)).collect()
        };
        drop(stale);
        for &display in &displays {
            if let Some(stream) = self.streams.lock().unwrap().get(&display) {
                stream.update(max_width, fps);
                stream.set_bitrate(share);
                continue;
            }
            self.start_stream(display, max_width, fps, share);
        }
    }

    fn start_stream(self: &Arc<Self>, display: u32, max_width: u32, fps: u32, bitrate: u32) {
        let weak = Arc::downgrade(self);
        let on_packet = Box::new(move |packet: VideoPacket| -> bool {
            let Some(session) = weak.upgrade() else { return false };
            let payload = packet.encoded(display);
            if session.udp.load(Ordering::Relaxed) {
                let media = session.media.lock().unwrap().clone();
                media.map(|m| m.send(&payload, display, packet.keyframe)).unwrap_or(false)
            } else {
                session.send_video(&payload)
            }
        });
        let events = self.events.clone();
        let on_stopped = Box::new(move || {
            let _ = events.send(Event::StreamStopped(display));
        });
        match crate::desktop_link::Stream::start(display, max_width, fps, bitrate, on_packet, on_stopped) {
            Ok(stream) => {
                self.streams.lock().unwrap().insert(display, stream);
                self.restarts.lock().unwrap().remove(&display);
            }
            Err(e) => {
                if self.restarts.lock().unwrap().get(&display).copied().unwrap_or(0) <= 3 {
                    eprintln!("session {}: capture {display}: {e}", self.id);
                }
                self.retry(display);
            }
        }
    }

    /// A display's capture stopped or never started: a few quick tries, then fresh info tells the phone what is
    /// there and tries go on slowly, since a lock screen or an elevation prompt holds capture for as long as it shows.
    fn retry(&self, display: u32) {
        let count = {
            let mut restarts = self.restarts.lock().unwrap();
            let count = restarts.entry(display).or_insert(0);
            *count += 1;
            *count
        };
        if count == 4 {
            if let Some(host) = self.host.upgrade() {
                self.send_json(frame::INFO, &host.info());
            }
        }
        // A display that was off refuses the first try while it wakes.
        let wait = if count > 3 { 5000 } else { 500 * count as u64 };
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let _ = events.send(Event::Retry(display));
        });
    }

    fn event(self: &Arc<Self>, event: Event) {
        match event {
            Event::StreamStopped(display) => {
                let stream = self.streams.lock().unwrap().remove(&display);
                drop(stream);
                self.retry(display);
            }
            Event::Retry(display) => {
                let watch = self.watch.lock().unwrap().clone();
                if let Some(watch) = watch {
                    if watch.displays.contains(&display) && !self.streams.lock().unwrap().contains_key(&display) {
                        let share = self.rate.lock().unwrap().share(watch.displays.len());
                        self.start_stream(display, watch.max_width as u32, watch.fps as u32, share);
                    }
                }
            }
        }
    }

    fn apply_audio(self: &Arc<Self>, on: bool) {
        let mut sound = self.sound.lock().unwrap();
        if on == sound.is_some() {
            return;
        }
        if !on {
            *sound = None;
            return;
        }
        let weak = Arc::downgrade(self);
        match lidlink_audio::AudioCapture::start(Box::new(move |packet| {
            let Some(session) = weak.upgrade() else { return };
            if session.udp.load(Ordering::Relaxed) {
                if let Some(media) = session.media.lock().unwrap().clone() {
                    media.send(&packet, audio::TRACK, true);
                }
            } else {
                session.send(frame::AUDIO, &packet);
            }
        })) {
            Ok(capture) => *sound = Some(capture),
            Err(e) => eprintln!("session {}: audio: {e}", self.id),
        }
    }

    fn start_media(self: &Arc<Self>, offer: MediaOffer, loopback: bool) {
        if let Some(old) = self.media.lock().unwrap().take() {
            old.stop();
        }
        self.udp.store(false, Ordering::Relaxed);
        self.rate.lock().unwrap().searching = true;
        self.share_rate();
        let weak = Arc::downgrade(self);
        let Some(sender) = MediaSender::start(&offer.key, loopback, move |ok| {
            let Some(session) = weak.upgrade() else { return };
            session.udp.store(ok, Ordering::Relaxed);
            session.rate.lock().unwrap().searching = false;
            session.share_rate();
            session.send_json(frame::MEDIA_PATH, &MediaPath { udp: ok, port: None, address: None });
            for stream in session.streams.lock().unwrap().values() {
                stream.request_keyframe();
            }
        }) else {
            self.rate.lock().unwrap().searching = false;
            self.share_rate();
            return;
        };
        let mut candidates: Vec<SocketAddr> = Vec::new();
        if let Some(mut remote) = self.remote {
            remote.set_port(offer.port);
            candidates.push(remote);
        }
        for text in offer.local.iter().take(8) {
            if let Some(ip) = parse_host(text) {
                candidates.push(SocketAddr::new(ip, offer.port));
            }
        }
        if let Some(address) = &offer.address {
            if let Some(ip) = parse_host(&address.host) {
                candidates.push(SocketAddr::new(ip, address.port));
            }
        }
        candidates.dedup();
        *self.media.lock().unwrap() = Some(sender.clone());
        let away = self.local.is_none() && !loopback;
        sender.connect(candidates, std::time::Duration::from_millis(if away { 700 } else { 0 }));
        if let Some(local) = self.local {
            let ip = match local.ip() {
                IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
                ip => ip,
            };
            if let Some(port) = sender.port(ip.is_ipv6()) {
                self.send_json(frame::MEDIA_PATH, &MediaPath { udp: false, port: Some(port), address: Some(AwayAddress::new(ip.to_string(), port)) });
            }
        } else if !loopback {
            // Away: a router that lets in only what this PC sent to first drops the phone's packets until both know where to send.
            let weak = Arc::downgrade(self);
            let servers = stun::LITERALS.iter().chain(&stun::SERVERS).map(|s| s.to_string()).collect();
            sender.locate(servers, move |address| {
                if let Some(session) = weak.upgrade() {
                    session.send_json(frame::MEDIA_PATH, &MediaPath { udp: false, port: Some(address.port), address: Some(address) });
                }
            });
        }
    }

    fn adapt(&self, feedback: MediaFeedback) {
        let Some(ceiling) = self.watch.lock().unwrap().as_ref().map(|w| w.bitrate) else { return };
        let sent = self.media.lock().unwrap().as_ref().map_or(0, |media| media.take_sent());
        {
            let mut rate = self.rate.lock().unwrap();
            let elapsed = rate.heard.elapsed().as_secs_f64();
            rate.heard = std::time::Instant::now();
            rate.adapt(&feedback, sent, ceiling, elapsed);
        }
        self.share_rate();
    }

    fn share_rate(&self) {
        let streams = self.streams.lock().unwrap();
        let share = self.rate.lock().unwrap().share(streams.len());
        for stream in streams.values() {
            stream.set_bitrate(share);
        }
    }

    pub fn stop(&self) {
        let streams: Vec<crate::desktop_link::Stream> = self.streams.lock().unwrap().drain().map(|(_, s)| s).collect();
        drop(streams);
        *self.sound.lock().unwrap() = None;
        if let Some(media) = self.media.lock().unwrap().take() {
            media.stop();
        }
    }
}

/// An address from the phone's list; a scope ("%en0") means nothing here and is dropped.
fn parse_host(text: &str) -> Option<IpAddr> {
    let bare = text.split('%').next()?;
    let ip: IpAddr = bare.parse().ok()?;
    match ip {
        IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80 => None,
        ip => Some(ip),
    }
}

async fn read_loop<R: AsyncRead + Unpin>(mut reader: R, frames: mpsc::Sender<(u8, Vec<u8>)>) {
    loop {
        let mut header = [0u8; 5];
        if reader.read_exact(&mut header).await.is_err() {
            return;
        }
        let Some((kind, length)) = wire::header(header) else { return };
        let mut body = vec![0u8; length];
        if reader.read_exact(&mut body).await.is_err() {
            return;
        }
        if frames.send((kind, body)).await.is_err() {
            return;
        }
    }
}

async fn write_loop<W: AsyncWrite + Unpin>(mut writer: W, mut out: mpsc::UnboundedReceiver<Out>, pending: Arc<AtomicUsize>) {
    while let Some(item) = out.recv().await {
        let (bytes, video, ack) = match item {
            Out::Frame(bytes) => (bytes, false, None),
            Out::Video(bytes) => (bytes, true, None),
            Out::Acked(bytes, ack) => (bytes, false, Some(ack)),
            Out::Close => break,
        };
        let result = writer.write_all(&bytes).await;
        if let Some(ack) = ack {
            let _ = ack.send(result.is_ok());
        }
        if video {
            pending.fetch_sub(bytes.len(), Ordering::SeqCst);
        }
        if result.is_err() {
            break;
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    // 25 Mbit/s into a 3 Mbit/s line: down to what arrives in one step, not seven; a little loss only trims it.
    #[test]
    fn a_flooded_line_goes_straight_to_what_it_carries() {
        let mut rate = Rate { bitrate: 25_000_000, quickest: f64::INFINITY, searching: true, heard: std::time::Instant::now() };
        assert_eq!(rate.share(2), 2_000_000);
        rate.searching = false;
        let flooded = MediaFeedback { received: 85, lost: 620, repaired: 0, frames: 1, dropped: 14, spread: 40.0 };
        rate.adapt(&flooded, 780_000, 25_000_000, 0.25);
        assert_eq!(rate.bitrate, 2_393_600);
        rate.bitrate = 25_000_000;
        rate.adapt(&MediaFeedback { received: 700, lost: 20, repaired: 20, frames: 15, dropped: 0, spread: 5.0 }, 780_000, 25_000_000, 0.25);
        assert_eq!(rate.bitrate, 17_500_000);
    }

    #[test]
    fn a_still_picture_is_no_full_line() {
        let mut rate = Rate { bitrate: 20_000_000, quickest: 1.0, searching: false, heard: std::time::Instant::now() };
        let slow = MediaFeedback { received: 9, lost: 0, repaired: 0, frames: 2, dropped: 0, spread: 30.0 };
        rate.adapt(&slow, 10_000, 25_000_000, 0.25);
        assert_eq!(rate.bitrate, 21_000_000);
        rate.adapt(&slow, 600_000, 25_000_000, 0.25);
        assert_eq!(rate.bitrate, 17_850_000);
    }
}
