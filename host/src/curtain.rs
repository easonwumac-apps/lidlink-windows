//! Black over every monitor of this PC while someone works on it from a phone: people in the room see nothing.
//! The windows are left out of screen capture, so the phone still sees the desktop, and they let mouse input
//! through to the apps underneath. Each covers its monitor's work area, not the taskbar: a window over a whole
//! monitor counts as full screen and pushes the taskbar under it, and the tray icon is how to lift the curtain here.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Mutex;
use std::thread::JoinHandle;

use windows::{
    core::{w, BOOL, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::{DwmSetWindowAttribute, DWMWA_EXCLUDED_FROM_PEEK},
            Gdi::*,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ},
            Threading::{GetCurrentProcessId, GetCurrentThreadId},
        },
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: PCWSTR = w!("LidlinkCurtain");
const RELAYOUT: u32 = WM_APP + 1;
/// Distance from the bottom of the usable area to the message, in 96-dpi pixels.
const MARGIN: i32 = 48;

pub struct Curtain {
    running: Mutex<Option<Running>>,
}

struct Running {
    thread_id: u32,
    join: JoinHandle<()>,
}

impl Curtain {
    pub fn new() -> Curtain {
        Curtain { running: Mutex::new(None) }
    }

    /// Raises or lifts the curtain and returns whether it now is as asked. Raising fails (and stays down) when
    /// this Windows cannot keep the curtain out of capture (before 10 version 2004): the phone would see black.
    pub fn set(&self, up: bool) -> bool {
        let mut running = self.running.lock().unwrap();
        reap(&mut running);
        if up == running.is_some() {
            return true;
        }
        if !up {
            if let Some(running) = running.take() {
                unsafe {
                    let _ = PostThreadMessageW(running.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                let _ = running.join.join();
            }
            return true;
        }
        let (ready, started) = mpsc::channel();
        let join = std::thread::Builder::new().name("curtain".into()).spawn(move || run(ready));
        let Ok(join) = join else { return false };
        // Waits however long it takes: a thread given up on could still black out the screens with no way to lift them.
        match started.recv() {
            Ok(Ok(thread_id)) => {
                *running = Some(Running { thread_id, join });
                true
            }
            Ok(Err(reason)) => {
                eprintln!("curtain: not raised: {reason}");
                let _ = join.join();
                false
            }
            Err(_) => {
                eprintln!("curtain: not raised: the window thread ended");
                let _ = join.join();
                false
            }
        }
    }

    pub fn is_up(&self) -> bool {
        let mut running = self.running.lock().unwrap();
        reap(&mut running);
        running.is_some()
    }
}

/// The window thread ends by itself when a monitor cannot be covered safely.
fn reap(running: &mut Option<Running>) {
    if running.as_ref().is_some_and(|r| r.join.is_finished()) {
        if let Some(r) = running.take() {
            let _ = r.join.join();
        }
    }
}

impl Drop for Curtain {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Place {
    key: String,
    rect: RECT,
    work: RECT,
}

/// What to do to a set of windows keyed by monitor so that it matches the monitors now present.
#[derive(Debug, PartialEq)]
struct Plan {
    remove: Vec<String>,
    place: Vec<Place>,
}

fn plan(existing: &[String], wanted: &[Place]) -> Plan {
    Plan {
        remove: existing.iter().filter(|key| !wanted.iter().any(|p| &p.key == *key)).cloned().collect(),
        place: wanted.to_vec(),
    }
}

/// The message's box inside a window that covers `rect`: centred on the usable area, its bottom `MARGIN` above it.
fn message_box(rect: &RECT, work: &RECT, dpi: u32) -> RECT {
    let margin = (MARGIN as i64 * dpi as i64 / 96) as i32;
    RECT { left: work.left - rect.left, top: 0, right: work.right - rect.left, bottom: work.bottom - rect.top - margin }
}

fn monitors() -> Vec<Place> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(monitor);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    let mut places = Vec::new();
    for handle in handles {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            continue;
        }
        let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
        let place = Place { key: String::from_utf16_lossy(&info.szDevice[..end]), rect: info.monitorInfo.rcMonitor, work: info.monitorInfo.rcWork };
        // A full-screen window pushes the taskbar down, and what is behind its place would show.
        if taskbar_on(&place.rect).is_none_or(|tray| !topmost(tray)) {
            places.extend(strips(&place));
        }
        places.push(place);
    }
    places
}

/// The parts of a monitor outside its usable area: where its taskbar normally is.
fn strips(place: &Place) -> Vec<Place> {
    let (m, w) = (place.rect, place.work);
    [
        ("top", RECT { bottom: w.top, ..m }),
        ("bottom", RECT { top: w.bottom, ..m }),
        ("left", RECT { right: w.left, top: w.top, bottom: w.bottom, ..m }),
        ("right", RECT { left: w.right, top: w.top, bottom: w.bottom, ..m }),
    ]
    .into_iter()
    .filter(|(_, r)| r.right > r.left && r.bottom > r.top)
    .map(|(edge, r)| Place { key: format!("{}#{edge}", place.key), rect: r, work: r })
    .collect()
}

fn topmost(window: HWND) -> bool {
    unsafe { GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Windows 10 before version 2004 accepts WDA_EXCLUDEFROMCAPTURE but captures the window as black.
fn excludes_from_capture() -> bool {
    let mut text = [0u16; 16];
    let mut size = std::mem::size_of_val(&text) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    read.is_ok() && String::from_utf16_lossy(&text[..end]).parse::<u32>().is_ok_and(|build| build >= 19041)
}

/// The taskbar window overlapping `rect`: a window there sits directly behind the taskbar, not over it.
fn taskbar_on(rect: &RECT) -> Option<HWND> {
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut after = None;
        while let Ok(tray) = unsafe { FindWindowExW(None, after, class, PCWSTR::null()) } {
            let mut at = RECT::default();
            if unsafe { GetWindowRect(tray, &mut at) }.is_ok()
                && at.left < rect.right
                && at.right > rect.left
                && at.top < rect.bottom
                && at.bottom > rect.top
                && unsafe { IsWindowVisible(tray) }.as_bool()
            {
                return Some(tray);
            }
            after = Some(tray);
        }
    }
    None
}

/// `keep_order`: move and size only, so a menu or question already above the curtain stays above it.
fn cover(window: HWND, rect: &RECT, keep_order: bool) {
    let insert_after = taskbar_on(rect).filter(|&tray| topmost(tray)).unwrap_or(HWND_TOPMOST);
    let order = if keep_order { SWP_NOZORDER } else { SET_WINDOW_POS_FLAGS(0) };
    unsafe {
        let _ = SetWindowPos(window, Some(insert_after), rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, SWP_NOACTIVATE | SWP_SHOWWINDOW | order);
        let _ = InvalidateRect(Some(window), None, true);
    }
}

fn create(place: &Place) -> Result<HWND, String> {
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let window = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            CLASS,
            w!("Lidlink curtain"),
            WS_POPUP,
            place.work.left,
            place.work.top,
            place.work.right - place.work.left,
            place.work.bottom - place.work.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        let hidden = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE).is_ok();
        // Peek at a window from the taskbar would otherwise turn the curtain to glass.
        let _ = DwmSetWindowAttribute(window, DWMWA_EXCLUDED_FROM_PEEK, (&BOOL(1) as *const BOOL).cast(), 4);
        let opaque = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA).is_ok();
        if !hidden || !opaque {
            let _ = DestroyWindow(window);
            return Err(if hidden { "layered window failed".into() } else { "this Windows cannot exclude a window from capture (needs 10 version 2004)".into() });
        }
        cover(window, &place.work, false);
        Ok(window)
    }
}

/// Makes the windows match the monitors now present. Err when one could not be made safely.
fn relayout(windows: &mut HashMap<String, HWND>, keep_order: bool) -> Result<(), String> {
    let wanted = monitors();
    let existing: Vec<String> = windows.keys().cloned().collect();
    let plan = plan(&existing, &wanted);
    for key in plan.remove {
        if let Some(window) = windows.remove(&key) {
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
    }
    for place in plan.place {
        match windows.get(&place.key) {
            Some(&window) => cover(window, &place.work, keep_order),
            None => {
                windows.insert(place.key.clone(), create(&place)?);
            }
        }
    }
    Ok(())
}

fn run(ready: mpsc::Sender<Result<u32, String>>) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            let _ = ready.send(Err("no module handle".into()));
            return;
        };
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        // Registered by an earlier raise: the class stays.
        RegisterClassExW(&class);
        let mut windows = HashMap::new();
        if !excludes_from_capture() {
            let _ = ready.send(Err("this Windows cannot exclude a window from capture (needs 10 version 2004)".into()));
            return;
        }
        if let Err(reason) = relayout(&mut windows, false) {
            windows.values().for_each(|&w| {
                let _ = DestroyWindow(w);
            });
            let _ = ready.send(Err(reason));
            return;
        }
        // The thread's queue must exist before anyone posts to it.
        let mut message = MSG::default();
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(Ok(GetCurrentThreadId()));
        // A window made always-on-top after the curtain went up would show above it: stay on top of those too.
        SetTimer(None, 0, 1000, None);
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.hwnd.0.is_null() && (message.message == RELAYOUT || message.message == WM_TIMER) {
                let hold = ours_or_shell_on_top();
                if hold && message.message == WM_TIMER {
                    continue;
                }
                if relayout(&mut windows, hold).is_err() {
                    // A monitor that cannot be covered safely: better no curtain than a black stream.
                    break;
                }
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        windows.values().for_each(|&w| {
            let _ = DestroyWindow(w);
        });
    }
}

/// Lidlink's own menu or question, or the taskbar's panels, are up: how someone at the PC lifts the curtain or
/// answers a phone, so the curtain must not cover them.
fn ours_or_shell_on_top() -> bool {
    unsafe {
        let shell = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok().map(|tray| {
            let mut pid = 0;
            GetWindowThreadProcessId(tray, Some(&mut pid));
            pid
        });
        // The taskbar's own topmost panels, not the desktop or a File Explorer window of the same process.
        let front = GetForegroundWindow();
        let mut foreground = 0;
        GetWindowThreadProcessId(front, Some(&mut foreground));
        if foreground != 0 && shell == Some(foreground) && topmost(front) && !is_taskbar(front) {
            return true;
        }
        let mut found = false;
        let _ = EnumWindows(Some(ours_on_top), LPARAM(&mut found as *mut bool as isize));
        found
    }
}

/// The bar itself lies outside the curtain; its panels open over it.
fn is_taskbar(window: HWND) -> bool {
    let mut class = [0u16; 32];
    let n = unsafe { GetClassNameW(window, &mut class) } as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd"
}

unsafe extern "system" fn ours_on_top(window: HWND, found: LPARAM) -> BOOL {
    let mut pid = 0;
    GetWindowThreadProcessId(window, Some(&mut pid));
    if pid != GetCurrentProcessId() || !IsWindowVisible(window).as_bool() || GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
        return BOOL(1);
    }
    let mut class = [0u16; 64];
    let n = GetClassNameW(window, &mut class) as usize;
    if class[..n] == CLASS.as_wide()[..] {
        return BOOL(1);
    }
    *(found.0 as *mut bool) = true;
    BOOL(0)
}

unsafe extern "system" fn proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DPICHANGED => {
            let _ = unsafe { PostThreadMessageW(GetCurrentThreadId(), RELAYOUT, WPARAM(0), LPARAM(0)) };
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            unsafe { paint(window) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

unsafe fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    let dc = BeginPaint(window, &mut paint);
    let mut client = RECT::default();
    let _ = GetClientRect(window, &mut client);
    FillRect(dc, &client, HBRUSH(GetStockObject(BLACK_BRUSH).0));
    let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut at_window = RECT::default();
    let _ = GetWindowRect(window, &mut at_window);
    if GetMonitorInfoW(monitor, &mut info).as_bool() && at_window == info.rcWork {
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let dpi = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() { dpi_x } else { GetDpiForWindow(window).max(96) };
        let mut at = message_box(&info.rcWork, &info.rcWork, dpi);
        let font = CreateFontW(-(15 * dpi as i32 / 96), 0, 0, 0, 500, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        let previous = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        // White at 35% over black.
        SetTextColor(dc, COLORREF(0x0059_5959));
        let mut text: Vec<u16> = crate::ui_i18n::Lang::detect().words().curtain.replace('\n', "\r\n").encode_utf16().collect();
        let mut measured = at;
        DrawTextW(dc, &mut text, &mut measured, DT_CENTER | DT_NOPREFIX | DT_CALCRECT);
        at.top = at.bottom - (measured.bottom - measured.top);
        DrawTextW(dc, &mut text, &mut at, DT_CENTER | DT_NOPREFIX);
        SelectObject(dc, previous);
        let _ = DeleteObject(font.into());
    }
    let _ = EndPaint(window, &paint);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(key: &str, left: i32, top: i32, right: i32, bottom: i32) -> Place {
        let rect = RECT { left, top, right, bottom };
        Place { key: key.into(), rect, work: RECT { bottom: bottom - 40, ..rect } }
    }

    #[test]
    fn message_sits_above_the_taskbar_in_window_coordinates() {
        // A second monitor left of the primary: negative virtual-desktop coordinates, taskbar 40 px high, 150% scale.
        let at = place("\\\\.\\DISPLAY2", -1920, 100, 0, 1180);
        let b = message_box(&at.rect, &at.work, 144);
        assert_eq!((b.left, b.right), (0, 1920));
        assert_eq!(b.bottom, (1180 - 40 - 100) - 72);
    }

    #[test]
    fn strips_cover_where_the_taskbar_sits() {
        let at = place("D", 0, 0, 1920, 1080);
        let strips = strips(&at);
        assert_eq!(strips.len(), 1);
        assert_eq!((strips[0].key.as_str(), strips[0].rect), ("D#bottom", RECT { left: 0, top: 1040, right: 1920, bottom: 1080 }));
        assert!(super::strips(&Place { work: at.rect, ..at }).is_empty());
    }

    #[test]
    fn plan_removes_gone_monitors_and_places_the_rest() {
        let existing = vec!["A".to_string(), "B".to_string()];
        let wanted = vec![place("B", 0, 0, 10, 10), place("C", 10, 0, 20, 10)];
        let plan = plan(&existing, &wanted);
        assert_eq!(plan.remove, vec!["A".to_string()]);
        assert_eq!(plan.place, wanted);
    }
}
