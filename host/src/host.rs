//! Everything one running host knows: its id, its phones and the pairing code on screen, and the linked sessions.

use crate::helper::InputJob;
use crate::session::Session;
use crate::store::{State, Store};
use crate::tls::PskTable;
use lidlink_core::pairing::{self, Pairing};
use lidlink_core::wire::{frame, clip_kinds, HostInfo};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CODE_LIFETIME: Duration = Duration::from_secs(3 * 60);
/// Under the one minute a screen saver can be set to.
const NUDGE_AFTER: Duration = Duration::from_secs(30);
pub const BUILD: i64 = 1;

#[derive(Debug, Clone)]
pub struct Options {
    /// Fixed loopback port for scripted runs: no Bonjour, no firewall prompt.
    pub port: Option<u16>,
    /// A fixed pairing code (tests).
    pub pair_url: Option<String>,
    /// Log input instead of injecting it, and leave the clipboard alone.
    pub dry_input: bool,
    pub store: PathBuf,
}

impl Options {
    pub fn loopback(&self) -> bool {
        self.port.is_some()
    }
}

#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub name: String,
    pub pair_url: String,
    pub expires_in: u64,
    pub devices: Vec<UiDevice>,
    /// A newer release, once the update check has found one.
    pub update: Option<UiUpdate>,
    pub away_enabled: bool,
    pub update_check: bool,
    pub no_lock: bool,
}

#[derive(Debug, Clone)]
pub struct UiUpdate {
    pub version: String,
    pub url: String,
}

#[derive(Debug, Clone, Default)]
pub struct UiDevice {
    pub slot: String,
    pub name: String,
    pub online: bool,
    /// Seconds since 2001, as in `Pairing::added`.
    pub added: f64,
    pub tablet: bool,
}

struct Codes {
    pending: Pairing,
    until: Instant,
    /// When the code was last on screen or copied: its mailbox is open only within a code's lifetime of that. A new
    /// code every three minutes opened a new mailbox all day, about 480 worker requests a day per computer (2026-12-22).
    seen: Option<Instant>,
    mailbox: bool,
}

pub struct Host {
    pub id: String,
    pub name: String,
    pub options: Options,
    store: Store,
    state: Mutex<State>,
    codes: Mutex<Codes>,
    pub psk: PskTable,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    next_session: AtomicU64,
    pub port: AtomicU16,
    /// Keys are paced, so they go in on a thread of their own.
    injector: Mutex<Option<std::sync::mpsc::Sender<InputJob>>>,
    /// The apps last told to the phones.
    apps: Mutex<Vec<lidlink_core::wire::App>>,
    cursor: Mutex<Option<lidlink_input::CursorWatch>>,
    clipboard: Mutex<Option<Arc<lidlink_audio::Clipboard>>>,
    text_focus: Mutex<Option<lidlink_input::TextFocus>>,
    thumbnails: Mutex<Option<crate::thumbnails::Thumbnails>>,
    awake: crate::power::KeepAwake,
    curtain: Mutex<crate::curtain::Curtain>,
    desktop: Mutex<lidlink_capture::DesktopSizes>,
    pub files: Arc<lidlink_files::FileService>,
    pub received: lidlink_files::FileReceiver,
    pub away: Mutex<Option<lidlink_away::Away>>,
    /// Held while the away link is being started or stopped, so quick switch flips settle on the last one.
    pub away_turn: tokio::sync::Mutex<()>,
    /// The async runtime, for work the UI thread starts.
    pub runtime: std::sync::OnceLock<tokio::runtime::Handle>,
    pub ui: tokio::sync::watch::Sender<UiState>,
}

pub fn computer_name() -> String {
    pairing::clean_name(&std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into()))
}

impl Host {
    pub fn new(options: Options) -> Result<Arc<Host>, String> {
        let store = Store::new(options.store.clone());
        let mut state = store.load()?;
        if state.host_id.len() != 10 {
            state.host_id = pairing::code(10);
            store.save(&state);
        }
        let name = computer_name();
        let fixed = options.pair_url.as_deref().and_then(Pairing::from_url);
        let pending = fixed.clone().unwrap_or_else(|| Pairing::new(&state.host_id, &name));
        let id = fixed.map(|p| p.host).unwrap_or_else(|| state.host_id.clone());
        let inbox = if options.dry_input { options.store.with_file_name("inbox") } else { lidlink_files::downloads_folder() };
        let show = !options.dry_input;
        let received = lidlink_files::FileReceiver::new(inbox, Box::new(move |path| {
            eprintln!("file: received {}", path.display());
            if show {
                let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", path.display())).spawn();
            }
        }));
        let injector = (!options.dry_input).then(|| crate::helper::input_thread(false));
        let host = Arc::new(Host {
            id,
            name,
            options,
            store,
            state: Mutex::new(state),
            codes: Mutex::new(Codes { pending, until: Instant::now() + CODE_LIFETIME, seen: None, mailbox: false }),
            psk: Default::default(),
            sessions: Mutex::new(HashMap::new()),
            next_session: AtomicU64::new(1),
            port: AtomicU16::new(0),
            injector: Mutex::new(injector),
            apps: Mutex::new(Vec::new()),
            cursor: Mutex::new(None),
            clipboard: Mutex::new(None),
            text_focus: Mutex::new(None),
            thumbnails: Mutex::new(None),
            awake: crate::power::KeepAwake::new(),
            curtain: Mutex::new(crate::curtain::Curtain::new()),
            desktop: Default::default(),
            files: Arc::new(lidlink_files::FileService::new()),
            received,
            away: Mutex::new(None),
            away_turn: tokio::sync::Mutex::new(()),
            runtime: std::sync::OnceLock::new(),
            ui: tokio::sync::watch::channel(UiState::default()).0,
        });
        host.keys_changed();
        if !host.options.dry_input {
            let weak = Arc::downgrade(&host);
            let clipboard = lidlink_audio::Clipboard::start(Box::new(move |change| {
                if let Some(host) = weak.upgrade() {
                    host.clipboard_changed(change);
                }
            }));
            *host.clipboard.lock().unwrap() = Some(Arc::new(clipboard));
            let weak = Arc::downgrade(&host);
            let focus = lidlink_input::TextFocus::start(Box::new(move |typing| {
                if let Some(host) = weak.upgrade() {
                    host.broadcast_if(frame::TEXT_FOCUS, &[typing as u8], |_| true);
                }
            }));
            *host.text_focus.lock().unwrap() = Some(focus);
        }
        Ok(host)
    }

    pub fn next_session_id(&self) -> u64 {
        self.next_session.fetch_add(1, Ordering::Relaxed)
    }

    /// Paired phones plus the code on screen.
    pub fn pairings(&self) -> Vec<Pairing> {
        let mut list = self.state.lock().unwrap().devices.clone();
        list.push(self.codes.lock().unwrap().pending.clone());
        list
    }

    /// The mailboxes to hold: every paired phone's, and the code's only while it can be in use.
    fn away_pairings(&self) -> Vec<Pairing> {
        let mut list = self.state.lock().unwrap().devices.clone();
        let mut codes = self.codes.lock().unwrap();
        codes.mailbox = self.options.pair_url.is_some() || codes.seen.is_some_and(|seen| seen.elapsed() < CODE_LIFETIME);
        if codes.mailbox {
            list.push(codes.pending.clone());
        }
        list
    }

    /// The window shows the code, or it was copied.
    pub fn code_seen(&self) {
        let opened = {
            let mut codes = self.codes.lock().unwrap();
            codes.seen = Some(Instant::now());
            !codes.mailbox
        };
        if opened {
            self.away_refresh();
        }
    }

    fn away_refresh(&self) {
        if let Some(away) = self.away.lock().unwrap().as_ref() {
            away.update(self.away_pairings());
        }
    }

    fn keys_changed(&self) {
        let mut table = HashMap::new();
        for pairing in self.pairings() {
            for (identity, psk) in pairing.psk_entries() {
                table.insert(identity, psk);
            }
        }
        *self.psk.write().unwrap() = table;
        if let Some(away) = self.away.lock().unwrap().as_ref() {
            away.update(self.away_pairings());
        }
        self.refresh_ui();
    }

    /// The away link's certificate, made once and kept, since phones pin its fingerprint.
    pub fn away_identity(&self) -> (lidlink_away::Identity, u16) {
        let mut state = self.state.lock().unwrap();
        let identity = match (&state.cert, &state.key) {
            (Some(cert), Some(key)) => lidlink_away::Identity { cert_der: cert.clone(), key_der: key.clone() },
            _ => {
                let identity = lidlink_away::Identity::generate();
                state.cert = Some(identity.cert_der.clone());
                state.key = Some(identity.key_der.clone());
                self.store.save(&state);
                identity
            }
        };
        (identity, state.away_port)
    }

    /// Before quitting: the router's port mapping is given back and held keys are let go.
    pub fn shutdown(&self) {
        self.curtain.lock().unwrap().set(false);
        self.desktop.lock().unwrap().restore_all();
        drop(self.away.lock().unwrap().take());
        self.release_input();
    }

    pub fn set_away(&self, away: lidlink_away::Away) {
        {
            let mut state = self.state.lock().unwrap();
            if state.away_port != away.port() {
                state.away_port = away.port();
                self.store.save(&state);
            }
        }
        away.update(self.away_pairings());
        *self.away.lock().unwrap() = Some(away);
        self.refresh_ui();
    }

    pub fn away_enabled(&self) -> bool {
        self.state.lock().unwrap().away_enabled
    }

    pub fn update_check_enabled(&self) -> bool {
        self.state.lock().unwrap().update_check
    }

    /// Saves a switch; false (and nothing changed) if it can't reach the disk, so a switch the user turned off never comes back on at restart.
    fn save_switch(&self, field: fn(&mut State) -> &mut bool, on: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        let before = std::mem::replace(field(&mut state), on);
        if self.store.save(&state) {
            return true;
        }
        *field(&mut state) = before;
        false
    }

    /// Off stops new away connections at once (sessions already open may go on); on starts the link again.
    pub fn set_away_enabled(self: &Arc<Self>, on: bool) {
        if !self.save_switch(|s| &mut s.away_enabled, on) {
            return;
        }
        if !on {
            drop(self.away.lock().unwrap().take());
        }
        self.refresh_ui();
        if let Some(runtime) = self.runtime.get().filter(|_| !self.options.loopback()) {
            let host = self.clone();
            runtime.spawn(async move { crate::sync_away(&host).await });
        }
    }

    pub fn set_update_check(&self, on: bool) {
        if self.save_switch(|s| &mut s.update_check, on) {
            self.refresh_ui();
        }
    }

    pub fn no_lock(&self) -> bool {
        self.state.lock().unwrap().no_lock
    }

    pub fn set_no_lock(&self, on: bool) {
        if self.save_switch(|s| &mut s.no_lock, on) {
            self.refresh_ui();
        }
    }

    /// The display request does not hold back a screen saver or the idle lock; input does.
    fn keep_unlocked(&self) {
        if self.options.dry_input || !self.awake.is_held() || !self.no_lock() || lidlink_input::idle() < NUDGE_AFTER {
            return;
        }
        if crate::desktop_link::nudge() {
            return;
        }
        if let Some(injector) = self.injector.lock().unwrap().as_ref() {
            let _ = injector.send(InputJob::Nudge);
        }
    }

    pub fn fingerprint(&self) -> Option<[u8; 32]> {
        self.state.lock().unwrap().cert.as_ref().map(|c| pairing::sha256(&[c]))
    }

    pub fn tailnet(&self) -> Option<String> {
        let port = self.port.load(Ordering::Relaxed);
        if port == 0 || self.options.loopback() {
            return None;
        }
        crate::netif::tailnet().map(|ip| format!("{ip}:{port}"))
    }

    pub fn pair_url(&self) -> String {
        let pending = self.codes.lock().unwrap().pending.clone();
        pending.url(self.tailnet().as_deref(), self.fingerprint().as_ref().map(|f| &f[..]))
    }

    /// Once a second: a code past its lifetime is replaced.
    pub fn tick(self: &Arc<Self>) {
        self.apps_changed();
        self.keep_unlocked();
        if self.desktop_pending() {
            self.update_desktop();
        }
        let learned = self.away.lock().unwrap().as_ref().map(|a| a.take_learned()).unwrap_or_default();
        for (device, fingerprint) in learned {
            self.set_fingerprint(&device, &fingerprint);
        }
        let expired = {
            let mut codes = self.codes.lock().unwrap();
            if self.options.pair_url.is_none() && Instant::now() > codes.until {
                codes.pending = Pairing::new(&self.id, &self.name);
                codes.until = Instant::now() + CODE_LIFETIME;
                true
            } else {
                false
            }
        };
        let lapsed = {
            let codes = self.codes.lock().unwrap();
            codes.mailbox && self.options.pair_url.is_none() && codes.seen.map_or(true, |seen| seen.elapsed() >= CODE_LIFETIME)
        };
        if lapsed && !expired {
            self.away_refresh();
        }
        if expired {
            self.keys_changed();
        } else {
            self.refresh_ui();
        }
    }

    /// A phone nearby that its owner allowed: a device of its own, and the link it pairs with.
    pub fn grant_nearby(&self, phone_name: &str) -> Option<String> {
        let online: Vec<String> = self.sessions.lock().unwrap().values().filter_map(|s| s.device_slot()).collect();
        let pairing = Pairing::new(&self.id, &self.name);
        {
            let mut state = self.state.lock().unwrap();
            let mut added = pairing.clone();
            added.device_name = Some(phone_name.to_string());
            added.added = lidlink_core::swift_now();
            // The same phone paired again (it forgot this PC): its old, unused row and key go.
            let before = state.devices.clone();
            state.devices.retain(|d| d.device_name.as_deref() != Some(phone_name) || online.contains(&d.device));
            state.devices.push(added);
            // A phone given a link this PC forgets on restart could never connect.
            if !self.store.save(&state) {
                state.devices = before;
                return None;
            }
        }
        self.keys_changed();
        Some(pairing.url(self.tailnet().as_deref(), self.fingerprint().as_ref().map(|f| &f[..])))
    }

    /// The screen stays awake while a phone watches it, and wakes when one starts.
    pub fn watching_changed(&self) {
        let watching = self.sessions.lock().unwrap().values().any(|s| s.device_slot().is_some() && s.watching());
        if watching && !self.awake.is_held() {
            crate::power::wake_display();
        }
        self.awake.hold(watching);
    }

    pub fn new_code(&self) {
        {
            let mut codes = self.codes.lock().unwrap();
            if self.options.pair_url.is_some() {
                return;
            }
            codes.pending = Pairing::new(&self.id, &self.name);
            codes.until = Instant::now() + CODE_LIFETIME;
        }
        self.keys_changed();
    }

    pub fn refresh_ui(&self) {
        let online: Vec<String> = self.sessions.lock().unwrap().values().filter_map(|s| s.device_slot()).collect();
        let devices = self
            .state
            .lock()
            .unwrap()
            .devices
            .iter()
            .map(|d| {
                let name = d.device_name.clone().unwrap_or_else(|| d.device.clone());
                UiDevice { slot: d.device.clone(), online: online.contains(&d.device), added: d.added, tablet: name.starts_with("iPad"), name }
            })
            .collect();
        let expires_in = self.codes.lock().unwrap().until.saturating_duration_since(Instant::now()).as_secs();
        let pair_url = self.pair_url();
        let (away_enabled, update_check, no_lock) = {
            let state = self.state.lock().unwrap();
            (state.away_enabled, state.update_check, state.no_lock)
        };
        self.ui.send_modify(|ui| {
            ui.name = self.name.clone();
            ui.pair_url = pair_url;
            ui.expires_in = expires_in;
            ui.devices = devices;
            ui.away_enabled = away_enabled;
            ui.update_check = update_check;
            ui.no_lock = no_lock;
        });
    }

    pub fn set_update(&self, version: String, url: String) {
        self.ui.send_modify(|ui| ui.update = Some(UiUpdate { version, url }));
    }

    pub fn info(&self) -> HostInfo {
        HostInfo {
            name: self.name.clone(),
            model: "Windows PC".into(),
            displays: lidlink_capture::displays(),
            apps: if self.options.dry_input { Vec::new() } else { lidlink_capture::apps() },
            can_capture: true,
            can_control: true,
            build: BUILD,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            tailnet: self.tailnet(),
            wake: crate::wake::own(),
            rekey: Some(true),
        }
    }

    /// The pairing a Hello belongs to and whether it came on the current key; None if refused.
    pub fn check_hello(&self, device: &str, proof: &[u8]) -> Option<(Pairing, bool)> {
        let pairing = self.pairings().into_iter().find(|p| p.device == device)?;
        let current = pairing.check_hello(proof)?;
        Some((pairing, current))
    }

    /// A phone linked: a known one gets its name updated; the code on screen becomes a device and is replaced.
    pub fn paired(&self, device: &Pairing, phone_name: &str, confirmed_new_key: bool) {
        let online: Vec<String> = self.sessions.lock().unwrap().values().filter_map(|s| s.device_slot()).collect();
        let used_code = {
            let mut state = self.state.lock().unwrap();
            let used_code = if let Some(known) = state.devices.iter_mut().find(|d| d.device == device.device) {
                known.device_name = Some(phone_name.to_string());
                if confirmed_new_key {
                    known.previous = None;
                }
                false
            } else {
                let mut added = device.clone();
                added.device_name = Some(phone_name.to_string());
                added.added = lidlink_core::swift_now();
                // The same phone paired again (it forgot this PC): its old, unused row and key go.
                state.devices.retain(|d| d.device_name.as_deref() != Some(phone_name) || online.contains(&d.device));
                state.devices.push(added);
                true
            };
            self.store.save(&state);
            used_code
        };
        if used_code {
            self.new_code();
        } else {
            self.keys_changed();
        }
    }

    pub fn rekey(&self, device: &str, key: &[u8], generation: i64, from: i64) -> Option<Pairing> {
        let mut state = self.state.lock().unwrap();
        let index = state.devices.iter().position(|d| d.device == device)?;
        let next = state.devices[index].rekeyed(key, generation, from)?;
        let before = std::mem::replace(&mut state.devices[index], next.clone());
        // A new key the phone is told about but this PC forgets on restart would lock the phone out.
        if !self.store.save(&state) {
            state.devices[index] = before;
            return None;
        }
        drop(state);
        self.keys_changed();
        Some(next)
    }

    pub fn set_fingerprint(&self, device: &str, fingerprint: &[u8]) {
        let mut state = self.state.lock().unwrap();
        if let Some(d) = state.devices.iter_mut().find(|d| d.device == device) {
            if d.fingerprint.as_deref() != Some(fingerprint) {
                d.fingerprint = Some(fingerprint.to_vec());
                self.store.save(&state);
            }
        }
    }

    /// Removes a phone; its links are told and dropped.
    pub fn remove(&self, device: &str) {
        {
            let mut state = self.state.lock().unwrap();
            state.devices.retain(|d| d.device != device);
            self.store.save(&state);
        }
        self.keys_changed();
        let sessions: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().filter(|s| s.device_slot().as_deref() == Some(device)).cloned().collect();
        for session in sessions {
            session.deny();
        }
    }

    pub fn add_session(&self, session: Arc<Session>) {
        self.sessions.lock().unwrap().insert(session.id, session);
    }

    /// A phone that came back on a new link replaces its old one, which may not know it dropped.
    pub fn replace_older(&self, session: &Arc<Session>) {
        let slot = session.device_slot();
        let files = session.files_app();
        // One pairing link used on two devices: they closed each other's link many times a second, for good (2026-12-24).
        let phone = session.phone();
        let old: Vec<Arc<Session>> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.id != session.id && s.device_slot() == slot && s.files_app() == files && s.phone() == phone)
            .cloned()
            .collect();
        for s in old {
            s.close();
        }
    }

    pub fn remove_session(self: &Arc<Self>, id: u64) {
        let removed = self.sessions.lock().unwrap().remove(&id);
        if let Some(session) = removed {
            session.stop();
        }
        self.online_changed();
    }

    /// A phone just linked: pictures of the screens for its home tiles, now and then every minute.
    pub fn linked(self: &Arc<Self>) {
        let mut thumbnails = self.thumbnails.lock().unwrap();
        match thumbnails.as_ref() {
            Some(running) => running.send_now(),
            None => {
                let weak = Arc::downgrade(self);
                *thumbnails = Some(crate::thumbnails::Thumbnails::start(Box::new(move |display, jpeg| {
                    if let Some(host) = weak.upgrade() {
                        host.broadcast_if(frame::THUMBNAIL, &crate::thumbnails::packet(display, &jpeg), |_| true);
                    }
                })));
            }
        }
    }

    /// Dark while any linked phone asks for it.
    pub fn update_curtain(&self) {
        let curtain = self.curtain.lock().unwrap();
        let on = self.sessions.lock().unwrap().values().any(|s| s.wants_curtain() && s.device_slot().is_some());
        // A scripted run on someone's own PC does not black out their screens.
        if on && self.options.dry_input {
            eprintln!("curtain: would go up");
            return;
        }
        if !curtain.set(on) {
            eprintln!("curtain: could not go up; trying once more");
            if !curtain.set(on) {
                eprintln!("curtain: not up");
            }
        }
        drop(curtain);
        self.refresh_ui();
    }

    /// Sets each display to the size the last phone asked for, and back once no phone wants it. Off the link's thread:
    /// a mode change takes a second or two.
    pub fn update_desktop(self: &Arc<Self>) {
        if self.options.dry_input {
            return;
        }
        let host = self.clone();
        std::thread::spawn(move || {
            let mut sizes = host.desktop.lock().unwrap();
            // Read after the lock is held, so the last request wins whichever thread comes first.
            let mut asked: Vec<_> = host.sessions.lock().unwrap().values().filter(|s| s.device_slot().is_some()).filter_map(|s| s.desktop()).collect();
            asked.sort_by_key(|(at, _)| *at);
            let wanted = asked.into_iter().map(|(_, d)| (d.display, d)).collect();
            let changed = sizes.apply(&wanted);
            drop(sizes);
            if changed {
                if let Ok(json) = serde_json::to_vec(&host.info()) {
                    host.broadcast(frame::INFO, &json);
                }
            }
        });
    }

    /// Tells the phones when an app's window opened, closed or moved, while one is linked.
    fn apps_changed(self: &Arc<Self>) {
        if self.options.dry_input || !self.sessions.lock().unwrap().values().any(|s| s.device_slot().is_some() && !s.files_app()) {
            return;
        }
        let host = self.clone();
        std::thread::spawn(move || {
            let Ok(mut last) = host.apps.try_lock() else { return };
            let now = lidlink_capture::apps();
            if *last != now {
                *last = now;
                if let Ok(json) = serde_json::to_vec(&host.info()) {
                    host.broadcast(frame::INFO, &json);
                }
            }
        });
    }

    /// A size set for a phone that has left still waits to be undone.
    fn desktop_pending(&self) -> bool {
        self.desktop.try_lock().is_ok_and(|sizes| sizes.is_changed())
    }

    pub fn curtain_up(&self) -> bool {
        self.curtain.lock().unwrap().is_up()
    }

    /// From this PC: lifted for good, not until the next phone comes or goes.
    pub fn lift_curtain(&self) {
        for s in self.sessions.lock().unwrap().values() {
            s.clear_curtain();
        }
        self.update_curtain();
    }

    /// Something changed about who is linked: the pointer watch runs only while a phone is, held keys are let go.
    pub fn online_changed(self: &Arc<Self>) {
        let any = self.sessions.lock().unwrap().values().any(|s| s.device_slot().is_some());
        self.update_curtain();
        self.watching_changed();
        if !any {
            drop(self.thumbnails.lock().unwrap().take());
            self.received.abort_all();
            self.release_input();
            *self.cursor.lock().unwrap() = None;
        } else {
            let mut cursor = self.cursor.lock().unwrap();
            if cursor.is_none() {
                let (a, b) = (Arc::downgrade(self), Arc::downgrade(self));
                *cursor = Some(lidlink_input::CursorWatch::start(
                    Box::new(lidlink_capture::locate),
                    Box::new(move |state| {
                        if let Some(h) = a.upgrade() {
                            h.broadcast(frame::CURSOR, &state.encoded());
                        }
                    }),
                    Box::new(move |image| {
                        if let Some(h) = b.upgrade() {
                            h.broadcast(frame::CURSOR_IMAGE, &image.encoded());
                        }
                    }),
                ));
            } else if let Some(cursor) = cursor.as_ref() {
                cursor.resend();
            }
        }
        self.refresh_ui();
    }

    /// Lets go of every key and button held for the phones, here and in the desktop helper.
    fn release_input(&self) {
        crate::desktop_link::release();
        if let Some(injector) = self.injector.lock().unwrap().as_mut() {
            let _ = injector.send(InputJob::Release);
        }
    }

    pub fn input(&self, event: &lidlink_core::wire::InputEvent) {
        // Another window came over the app on show: the click is meant for the app.
        if let lidlink_core::wire::InputEvent::Button { display, down: true, .. } = event {
            if *display >= lidlink_core::wire::APP_BASE && !self.options.dry_input {
                lidlink_capture::raise(*display);
            }
        }
        if !self.options.dry_input && crate::desktop_link::input(event) {
            return;
        }
        match self.injector.lock().unwrap().as_mut() {
            Some(injector) => {
                let _ = injector.send(InputJob::Event(event.clone()));
            }
            None => {
                if !matches!(event, lidlink_core::wire::InputEvent::Move { .. }) {
                    eprintln!("input: {event:?}");
                }
            }
        }
    }

    fn clipboard_changed(&self, change: lidlink_audio::ClipChange) {
        use lidlink_audio::ClipChange;
        match change {
            ClipChange::Text(text) => self.broadcast_if(frame::CLIPBOARD, text.as_bytes(), |s| s.clip_kinds() & clip_kinds::TEXT != 0),
            ClipChange::Image(png) => self.broadcast_if(frame::CLIPBOARD_IMAGE, &png, |s| s.clip_kinds() & clip_kinds::IMAGES != 0),
            ClipChange::Files { small, large } => {
                // Only what the phone could browse to anyway: no hidden files or paths outside the shared folders.
                let small: Vec<_> = small.into_iter().filter(|p| self.files.offer(p).is_some()).collect();
                if !small.is_empty() {
                    let sessions: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
                    for s in sessions.iter().filter(|s| {
                        s.device_slot().is_some() && !s.files_app() && s.streaming() && s.clip_kinds() & clip_kinds::FILES != 0
                    }) {
                        s.send_files(small.clone());
                    }
                }
                let large: Vec<_> = large.iter().filter_map(|p| self.files.offer(p)).collect();
                if !large.is_empty() {
                    if let Ok(json) = serde_json::to_vec(&large) {
                        self.broadcast_if(frame::COPIED_OFFER, &json, |s| s.clip_kinds() & clip_kinds::FILES != 0);
                    }
                }
            }
        }
    }

    pub fn set_clipboard_image(&self, png: &[u8]) {
        // Not under the lock: a large picture takes a while to convert, and text keeps flowing meanwhile.
        let clipboard = self.clipboard.lock().unwrap().clone();
        match clipboard {
            Some(clipboard) => clipboard.set_image(png),
            None => eprintln!("clipboard: {} byte picture from the phone", png.len()),
        }
    }

    pub fn set_clipboard(&self, text: &str) {
        match self.clipboard.lock().unwrap().as_ref() {
            Some(clipboard) => clipboard.set(text),
            None => eprintln!("clipboard: {} bytes from the phone", text.len()),
        }
    }

    pub fn text_focused(&self) -> bool {
        self.text_focus.lock().unwrap().as_ref().is_some_and(|f| f.current())
    }

    pub fn current_clipboard(&self) -> Option<String> {
        self.clipboard.lock().unwrap().as_ref().and_then(|c| c.current())
    }

    pub fn broadcast(&self, kind: u8, payload: &[u8]) {
        self.broadcast_if(kind, payload, |_| true);
    }

    /// The file chooser on this PC; what is picked goes to every connected phone.
    pub fn pick_and_send(self: &Arc<Self>) {
        let host = self.clone();
        std::thread::spawn(move || {
            let paths = lidlink_files::pick_files();
            let sessions: Vec<Arc<Session>> = host.sessions.lock().unwrap().values().filter(|s| s.device_slot().is_some()).cloned().collect();
            for session in sessions {
                session.send_files(paths.clone());
            }
        });
    }

    pub fn broadcast_if(&self, kind: u8, payload: &[u8], wants: impl Fn(&Session) -> bool) {
        let sessions: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
        for s in sessions.iter().filter(|s| s.device_slot().is_some() && wants(s)) {
            s.send(kind, payload);
        }
    }
}
