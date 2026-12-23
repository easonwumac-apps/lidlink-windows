#![windows_subsystem = "windows"]
//! Lidlink for Windows: lets the Lidlink iPhone app see and control this PC.

#[macro_use]
extern crate lidlink_core;

mod autostart;
mod bonjour;
mod curtain;
mod desktop_link;
mod helper;
mod host;
mod media;
mod nearby;
mod nearby_prompt;
mod netif;
mod power;
mod server;
mod service;
mod session;
mod store;
mod thumbnails;
mod tls;
mod ui;
mod ui_draw;
mod ui_i18n;
mod ui_img;
mod ui_render;
mod update;
mod wake;

use host::{Host, Options};
use session::Session;
use std::sync::Arc;
use std::time::Duration;

fn usage() -> ! {
    std::eprintln!("lidlink [--background] [--port N] [--pair-url URL] [--dry-input] [--store PATH] [--no-ui]");
    std::process::exit(2)
}

fn main() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("panic");
        print(info);
    }));
    // Design check: paints the window into a PNG and exits, before anything touches a running Lidlink.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(at) = args.iter().position(|a| a == "--render-ui") {
        std::process::exit(ui_render::run(&args[at + 1..]));
    }
    // For review: the nearby-pairing question as a phone would raise it.
    if let Some(at) = args.iter().position(|a| a == "--ask-owner") {
        lidlink_capture::init_dpi_awareness();
        let gone = std::sync::atomic::AtomicBool::new(false);
        let allowed = nearby_prompt::ask_owner(args.get(at + 1).map_or("iPhone", |s| s), "123 456", &gone);
        std::process::exit(if allowed { 0 } else { 1 });
    }
    // The service and its helper run as SYSTEM: their logs go to SYSTEM's own folder, where other users cannot
    // plant a link for them to write through.
    for (flag, log, run) in [("--service", "service.log", service::run as fn()), ("--desktop-helper", "helper.log", helper::run)] {
        if args.first().map(String::as_str) == Some(flag) {
            if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
                attach_console(std::path::PathBuf::from(dir).join("Lidlink").join(log));
            }
            run();
            return;
        }
    }
    // For the installer, which runs elevated.
    match args.first().map(String::as_str) {
        Some("--install-service") => std::process::exit(report(service::install())),
        Some("--remove-service") => std::process::exit(report(service::remove())),
        _ => {}
    }
    let mut options = Options { port: None, pair_url: None, dry_input: false, store: store::Store::default_path() };
    let mut show_ui = true;
    let mut background = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => options.port = Some(args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage())),
            "--pair-url" => options.pair_url = Some(args.next().unwrap_or_else(|| usage())),
            "--dry-input" => options.dry_input = true,
            "--store" => options.store = args.next().map(Into::into).unwrap_or_else(|| usage()),
            "--no-ui" => show_ui = false,
            "--background" => background = true,
            _ => usage(),
        }
    }
    attach_console(store::Store::default_path().with_file_name("host.log"));
    if !options.loopback() && already_running() {
        return;
    }
    lidlink_capture::init_dpi_awareness();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio runtime");
    let host = match Host::new(options) {
        Ok(host) => host,
        Err(e) => {
            eprintln!("store: {e}; not starting, so the phones paired with this PC are kept");
            return;
        }
    };
    let _ = host.runtime.set(runtime.handle().clone());
    runtime.spawn(run(host.clone()));
    if show_ui {
        let _guard = runtime.enter();
        ui::run(host, !background);
    } else {
        runtime.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
    }
}

fn report(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// One Lidlink per user session: a second start shows the first one's window instead. The mutexes stay held for the
/// life of the process; the installer looks for them before replacing files.
fn already_running() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, LPARAM, WPARAM};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, PostMessageW, ASFW_ANY};
    unsafe {
        let _ = CreateMutexW(None, false, w!("LidlinkHost"));
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let _ = CreateMutexW(None, false, w!("Global\\LidlinkHost"));
        if exists {
            if let Ok(window) = FindWindowW(ui::CLASS, None) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(window), ui::WM_SHOW, WPARAM(0), LPARAM(0));
            }
        }
        exists
    }
}

async fn run(host: Arc<Host>) {
    let context = match tls::server_context(host.psk.clone()) {
        Ok(context) => context,
        Err(e) => {
            eprintln!("tls setup failed: {e}");
            return;
        }
    };
    let listener = match server::listen(&host) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("listen failed: {e}");
            return;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let advertisement = if host.options.loopback() { None } else { bonjour::Advertisement::start(&host.id, port) };
    if !host.options.loopback() && advertisement.is_none() {
        eprintln!("bonjour: not advertising");
    }
    tokio::spawn(server::serve(host.clone(), listener, context));
    if !host.options.dry_input {
        tokio::spawn(desktop_link::keep());
    }
    let mut nearby = None;
    if !host.options.loopback() {
        sync_away(&host).await;
        nearby = start_nearby(&host);
        if !host.options.dry_input {
            update::start(host.clone());
        }
    }
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut ticks = 0u64;
    loop {
        ticker.tick().await;
        host.tick();
        ticks += 1;
        if nearby.is_none() && !host.options.loopback() && ticks % 30 == 0 {
            nearby = start_nearby(&host);
        }
    }
}

/// Phones nearby can add this PC without its code, once its owner allows them.
fn start_nearby(host: &Arc<Host>) -> Option<nearby::Nearby> {
    let weak = Arc::downgrade(host);
    let grant: nearby::Grant = Arc::new(move |phone| weak.upgrade().and_then(|h| h.grant_nearby(phone)));
    let ask: nearby::Ask = Arc::new(|phone, digits, gone| nearby_prompt::ask_owner(&phone, &digits, &gone));
    let started = nearby::Nearby::start(host.id.clone(), host.name.clone(), ask, grant);
    match &started {
        Some(nearby) => eprintln!("nearby: listening on port {}", nearby.port()),
        None => eprintln!("nearby: not advertising"),
    }
    started
}

/// Makes the away link match its switch: started when on and not running, dropped when off.
pub async fn sync_away(host: &Arc<Host>) {
    let _turn = host.away_turn.lock().await;
    let running = host.away.lock().unwrap().is_some();
    if !host.away_enabled() {
        drop(host.away.lock().unwrap().take());
    } else if !running {
        start_away(host).await;
    }
}

async fn start_away(host: &Arc<Host>) {
    let (identity, port) = host.away_identity();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<lidlink_away::AwayStream>(8);
    let away = match lidlink_away::Away::start(identity.clone(), port, tx.clone()).await {
        Ok(away) => away,
        // The saved port is taken by something else: any port, and phones learn it from the mailbox.
        Err(_) if port != 0 => match lidlink_away::Away::start(identity, 0, tx).await {
            Ok(away) => away,
            Err(e) => return eprintln!("away: {e}"),
        },
        Err(e) => return eprintln!("away: {e}"),
    };
    eprintln!("away: udp port {}", away.port());
    host.set_away(away);
    let host = host.clone();
    tokio::spawn(async move {
        while let Some(stream) = rx.recv().await {
            let host = host.clone();
            tokio::spawn(async move {
                let connection = stream.connection;
                Session::run(host, stream.recv, stream.send, true, Some(stream.remote), None).await;
                connection.close(0u32.into(), b"");
            });
        }
    });
}

/// Logs go to the stderr it was given, else the terminal it was started from, else `path`.
fn attach_console(path: std::path::PathBuf) {
    use std::os::windows::io::IntoRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE};
    let present = || unsafe { GetStdHandle(STD_ERROR_HANDLE).map(|h| !h.is_invalid() && !h.0.is_null()).unwrap_or(false) };
    if present() {
        return;
    }
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    if present() {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let big = std::fs::metadata(&path).map(|m| m.len() > 5_000_000).unwrap_or(false);
    let file = std::fs::OpenOptions::new().create(true).append(!big).write(true).truncate(big).open(&path);
    if let Ok(file) = file {
        unsafe {
            let _ = SetStdHandle(STD_ERROR_HANDLE, HANDLE(file.into_raw_handle()));
        }
    }
}
