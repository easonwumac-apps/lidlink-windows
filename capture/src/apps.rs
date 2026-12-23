//! The apps with a window on screen, each as its frontmost one: shown and controlled on its own, as from a Mac.
//! The picture is that part of the screen, so the app's menus and dialogs are in it.

use std::{
    collections::HashMap,
    mem::size_of,
    sync::Mutex,
    time::{Duration, Instant},
};

use lidlink_core::{
    wire::{self, App, Desktop},
    Rect,
};
use windows::{
    core::{BOOL, HSTRING, PWSTR},
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT},
        Graphics::{Dwm::*, Gdi::{GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST}},
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::{Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_MOUSE}, WindowsAndMessaging::*},
    },
};

use crate::monitors::{monitors, wide_to_string, Monitor};

const SMALLEST: (i32, i32) = (120, 80);

#[derive(Clone, Copy)]
struct Window {
    handle: isize,
    pid: u32,
}

impl Window {
    fn hwnd(self) -> HWND {
        HWND(self.handle as *mut _)
    }
}

fn class(window: HWND) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(window, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n])
}

fn owner(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

/// Store apps sit in a frame another process owns: the app is the one that owns the window inside.
fn app_of(window: HWND) -> u32 {
    let pid = owner(window);
    if class(window) != "ApplicationFrameWindow" {
        return pid;
    }
    unsafe extern "system" fn find(child: HWND, data: LPARAM) -> BOOL {
        let found = unsafe { &mut *(data.0 as *mut (u32, u32)) };
        let pid = owner(child);
        if pid != found.0 {
            found.1 = pid;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = (pid, 0);
    unsafe {
        let _ = EnumChildWindows(Some(window), Some(find), LPARAM(&mut found as *mut _ as isize));
    }
    if found.1 == 0 { pid } else { found.1 }
}

/// Where the window shows, without its invisible resize borders.
fn frame(window: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32) }.ok()?;
    Some(Rect { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top })
}

fn is_main(window: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() || GetWindowTextLengthW(window) == 0 {
            return false;
        }
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let owned = GetWindow(window, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        if style & WS_EX_TOOLWINDOW.0 != 0 || (owned && style & WS_EX_APPWINDOW.0 == 0) {
            return false;
        }
        // Hidden by Windows itself: on another virtual desktop, or a suspended Store app.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, size_of::<u32>() as u32);
        cloaked == 0
            && !matches!(class(window).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd")
            && frame(window).is_some_and(|r| r.width >= SMALLEST.0 && r.height >= SMALLEST.1)
    }
}

/// Front to back, one per app.
fn windows_shown() -> Vec<Window> {
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<Window>) };
        if is_main(window) {
            let pid = app_of(window);
            if !list.iter().any(|w| w.pid == pid) {
                list.push(Window { handle: window.0 as isize, pid });
            }
        }
        BOOL(1)
    }
    let mut list = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// The app's frontmost window. Every pointer move asks, so it is looked up twice a second at most.
fn window_of(id: u32) -> Option<HWND> {
    static KNOWN: Mutex<Option<(Instant, Vec<Window>)>> = Mutex::new(None);
    let pid = id.checked_sub(wire::APP_BASE)?;
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if !known.as_ref().is_some_and(|(at, _)| at.elapsed() < Duration::from_millis(500)) {
        *known = Some((Instant::now(), windows_shown()));
    }
    let window = known.as_ref()?.1.iter().find(|w| w.pid == pid)?.hwnd();
    unsafe { IsWindow(Some(window)).as_bool() && !IsIconic(window).as_bool() }.then_some(window)
}

/// The part of `rect` on the screen `on`.
pub(crate) fn clip(rect: Rect, on: Rect) -> Option<Rect> {
    let (left, top) = (rect.x.max(on.x), rect.y.max(on.y));
    let (right, bottom) = ((rect.x + rect.width).min(on.x + on.width), (rect.y + rect.height).min(on.y + on.height));
    (right - left >= 16 && bottom - top >= 16).then_some(Rect { x: left, y: top, width: right - left, height: bottom - top })
}

fn monitor_of(window: HWND, all: &[Monitor]) -> Option<&Monitor> {
    let handle: HMONITOR = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    all.iter().find(|m| m.handle == handle.0 as isize)
}

/// The app's window on its screen, in pixels, and that screen.
pub(crate) fn place(id: u32) -> Option<(Rect, Monitor)> {
    let window = window_of(id)?;
    let all = monitors();
    let monitor = monitor_of(window, &all)?;
    Some((clip(frame(window)?, monitor.rect)?, monitor.clone()))
}

fn path_of(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let read = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length);
        let _ = CloseHandle(process);
        read.ok()?;
        Some(String::from_utf16_lossy(&path[..length as usize]))
    }
}

/// What the program calls itself ("Notepad", "Google Chrome").
fn description(path: &str) -> Option<String> {
    unsafe {
        let file = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, data.as_mut_ptr().cast()).ok()?;
        let query = |name: &str| {
            let (mut at, mut n) = (std::ptr::null_mut(), 0u32);
            VerQueryValueW(data.as_ptr().cast(), &HSTRING::from(name), &mut at, &mut n).as_bool().then_some((at as *const u16, n as usize)).filter(|v| v.1 > 0 && !v.0.is_null())
        };
        let (language, _) = query("\\VarFileInfo\\Translation")?;
        let (text, n) = query(&format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", *language, *language.add(1)))?;
        let name = wide_to_string(std::slice::from_raw_parts(text, n)).trim().to_string();
        (!name.is_empty()).then_some(name)
    }
}

fn title(window: HWND) -> String {
    let mut text = [0u16; 200];
    let n = unsafe { GetWindowTextW(window, &mut text) } as usize;
    String::from_utf16_lossy(&text[..n])
}

/// "notes.txt - Notepad": the program's name comes last.
fn title_name(title: &str) -> &str {
    title.rsplit(" - ").next().filter(|n| !n.trim().is_empty()).unwrap_or(title).trim()
}

/// The program's file name, which is also how the phone asks for its icon.
pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

struct Program {
    path: String,
    name: Option<String>,
}

/// Names come from files on disk: read once per app.
fn program(pid: u32) -> Option<(String, Option<String>)> {
    static KNOWN: Mutex<Option<HashMap<u32, Program>>> = Mutex::new(None);
    let path = path_of(pid)?;
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_with(HashMap::new);
    if known.len() > 200 {
        known.clear();
    }
    let found = known.entry(pid).or_insert_with(|| Program { name: description(&path), path: path.clone() });
    // Windows gives the number of a closed app to a new one.
    if found.path != path {
        *found = Program { name: description(&path), path: path.clone() };
    }
    Some((path, found.name.clone()))
}

pub fn apps() -> Vec<App> {
    let all = monitors();
    let own = std::process::id();
    let mut list: Vec<App> = windows_shown()
        .into_iter()
        .filter(|w| w.pid != own && w.pid < 0x1000_0000)
        .filter_map(|w| {
            let monitor = monitor_of(w.hwnd(), &all)?;
            let rect = clip(frame(w.hwnd())?, monitor.rect)?;
            let (path, name) = program(w.pid).unwrap_or_default();
            // A Store app's file says little; its window's title is its name.
            let store = class(w.hwnd()) == "ApplicationFrameWindow";
            let name = name.filter(|_| !store).unwrap_or_else(|| title_name(&title(w.hwnd())).to_string());
            Some(App {
                id: wire::APP_BASE + w.pid,
                name,
                bundle: file_name(&path).to_string(),
                x: rect.x as f64 / monitor.scale,
                y: rect.y as f64 / monitor.scale,
                width: rect.width as f64 / monitor.scale,
                height: rect.height as f64 / monitor.scale,
            })
        })
        .collect();
    list.sort_by_key(|a| a.name.to_lowercase());
    list
}

/// Brings the app's window in front, so that what is shown and clicked is that app.
pub fn raise(id: u32) {
    let Some(window) = window_of(id) else { return };
    unsafe {
        let front = GetForegroundWindow();
        if front == window || app_of(front) == id - wire::APP_BASE {
            return;
        }
        // Windows lets only the program that had the last input change the front window; an empty one counts.
        SendInput(&[INPUT { r#type: INPUT_MOUSE, ..Default::default() }], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(window);
        let _ = BringWindowToTop(window);
    }
}

/// The icon of a program whose window is on screen, as a PNG.
pub fn icon(file: &str) -> Option<Vec<u8>> {
    let path = windows_shown().into_iter().filter_map(|w| path_of(w.pid)).find(|p| file_name(p) == file)?;
    let mut wide = [0u16; 260];
    let text: Vec<u16> = path.encode_utf16().collect();
    wide.get_mut(..text.len().min(259))?.copy_from_slice(&text[..text.len().min(259)]);
    unsafe {
        let mut icons = [HICON::default()];
        if PrivateExtractIconsW(&wide, 0, 128, 128, Some(&mut icons), None, 0) != 1 || icons[0].is_invalid() {
            return None;
        }
        let png = crate::still::icon_png(icons[0]).ok();
        let _ = DestroyIcon(icons[0]);
        png
    }
}

/// The size in pixels for a window asked to be `want` points: as much of it as the screen has room for, in its shape.
pub(crate) fn window_size(want: (f64, f64), scale: f64, room: (i32, i32)) -> Option<(i32, i32)> {
    if !(want.0 >= 100.0 && want.1 >= 100.0 && want.0 <= 20_000.0 && want.1 <= 20_000.0) {
        return None;
    }
    let (w, h) = (want.0 * scale, want.1 * scale);
    let fit = (room.0 as f64 / w).min(room.1 as f64 / h).min(1.0);
    Some(((w * fit).round() as i32, (h * fit).round() as i32))
}

struct Resized {
    window: isize,
    /// Where it was, and whether it filled the screen.
    own: WINDOWPLACEMENT,
    asked: Desktop,
    left: Option<Instant>,
}

/// Windows given another size for a phone, and put back once none wants it.
#[derive(Default)]
pub(crate) struct WindowSizes {
    changed: HashMap<u32, Resized>,
}

impl WindowSizes {
    pub fn is_changed(&self) -> bool {
        !self.changed.is_empty()
    }

    pub fn apply(&mut self, wanted: &HashMap<u32, Desktop>) -> bool {
        let done: Vec<u32> = self
            .changed
            .iter_mut()
            .filter_map(|(&id, changed)| match wanted.get(&id) {
                Some(d) if d.width > 0.0 && d.height > 0.0 => {
                    changed.left = None;
                    None
                }
                Some(_) => Some(id),
                None => (changed.left.get_or_insert_with(Instant::now).elapsed() >= crate::modes::GRACE).then_some(id),
            })
            .collect();
        let mut any = !done.is_empty();
        for id in done {
            self.restore(id);
        }
        for (&id, desktop) in wanted {
            if id >= wire::APP_BASE && desktop.width > 0.0 && desktop.height > 0.0 && self.changed.get(&id).map(|c| c.asked) != Some(*desktop) {
                any |= self.set(id, *desktop);
            }
        }
        any
    }

    fn set(&mut self, id: u32, desktop: Desktop) -> bool {
        let Some(window) = window_of(id) else { return false };
        let all = monitors();
        let Some(monitor) = monitor_of(window, &all) else { return false };
        unsafe {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(HMONITOR(monitor.handle as *mut _), &mut info).as_bool() {
                return false;
            }
            let work = info.rcWork;
            let room = (work.right - work.left, work.bottom - work.top);
            let Some((width, height)) = window_size((desktop.width, desktop.height), monitor.scale, room) else { return false };
            // Another window of the app may be in front now: the earlier one goes back.
            if self.changed.get(&id).is_some_and(|c| c.window != window.0 as isize) {
                self.restore(id);
            }
            if let Some(changed) = self.changed.get_mut(&id) {
                changed.asked = desktop;
            } else {
                let mut own = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                if GetWindowPlacement(window, &mut own).is_err() {
                    return false;
                }
                self.changed.insert(id, Resized { window: window.0 as isize, own, asked: desktop, left: None });
            }
            if IsZoomed(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            // The size is of what shows; the window itself has invisible borders around that.
            let mut outer = RECT::default();
            let (Some(shown), Ok(())) = (frame(window), GetWindowRect(window, &mut outer)) else { return false };
            let (left, top) = (shown.x - outer.left, shown.y - outer.top);
            let (right, bottom) = (outer.right - shown.x - shown.width, outer.bottom - shown.y - shown.height);
            let x = shown.x.clamp(work.left, work.right - width) - left;
            let y = shown.y.clamp(work.top, work.bottom - height) - top;
            let moved = SetWindowPos(window, None, x, y, width + left + right, height + top + bottom, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
            eprintln!("app window: {id} {width}x{height}: {}", moved.is_ok());
            moved.is_ok()
        }
    }

    fn restore(&mut self, id: u32) {
        let Some(changed) = self.changed.remove(&id) else { return };
        let window = HWND(changed.window as *mut _);
        unsafe {
            // Closed, or its number given to another program's window since: left alone. Minimized since: stays so.
            if !IsWindow(Some(window)).as_bool() || app_of(window) != id - wire::APP_BASE {
                return;
            }
            let mut own = changed.own;
            own.flags |= WPF_ASYNCWINDOWPLACEMENT;
            if IsIconic(window).as_bool() {
                own.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
            } else if own.showCmd == SW_SHOWNORMAL.0 as u32 {
                own.showCmd = SW_SHOWNOACTIVATE.0 as u32;
            }
            eprintln!("app window: {id} its own size again: {}", SetWindowPlacement(window, &own).is_ok());
        }
    }

    pub fn restore_all(&mut self) {
        for id in self.changed.keys().copied().collect::<Vec<_>>() {
            self.restore(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_past_the_edge_is_cut_there() {
        let screen = Rect { x: 1920, y: 0, width: 1280, height: 720 };
        let cut = clip(Rect { x: 1900, y: -8, width: 400, height: 900 }, screen).unwrap();
        assert_eq!((cut.x, cut.y, cut.width, cut.height), (1920, 0, 380, 720));
        assert!(clip(Rect { x: 0, y: 0, width: 400, height: 400 }, screen).is_none());
    }

    #[test]
    fn a_window_takes_the_asked_shape_and_stays_on_the_screen() {
        assert_eq!(window_size((1280.0, 800.0), 1.0, (1920, 1040)), Some((1280, 800)));
        assert_eq!(window_size((1280.0, 800.0), 1.5, (2560, 1400)), Some((1920, 1200)));
        // A phone held upright: as tall as there is room for, still in its shape.
        assert_eq!(window_size((600.0, 1200.0), 1.0, (1920, 1000)), Some((500, 1000)));
        assert_eq!(window_size((0.0, 0.0), 1.0, (1920, 1040)), None);
        assert_eq!(window_size((f64::NAN, 500.0), 1.0, (1920, 1040)), None);
    }

    #[test]
    fn file_names() {
        assert_eq!(file_name("C:\\Windows\\notepad.exe"), "notepad.exe");
        assert_eq!(file_name(""), "");
        assert_eq!(title_name("a - b.txt - Notepad"), "Notepad");
        assert_eq!(title_name("Calculator"), "Calculator");
    }

    #[test]
    fn an_id_that_is_no_app_has_no_place() {
        assert!(place(5).is_none());
        assert!(place(wire::APP_BASE).is_none());
    }
}
