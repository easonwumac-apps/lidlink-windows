//! The host's window and tray icon: the pairing code as a QR code to scan with the iPhone app, and the paired phones.
//! Closing the window leaves Lidlink running in the notification area, where phones can still reach it.
//! The window is drawn by `ui_draw` (Direct2D); this file owns the Win32 side: messages, tray, clipboard, dialogs.

use crate::host::{Host, UiState};
use crate::ui_draw::{self, Art, Cache, Gfx, Hit, Layout, View, HEIGHT, WIDTH};
use crate::ui_i18n::Lang;
use crate::ui_img;
use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::core::BOOL;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::{ID2D1HwndRenderTarget, ID2D1RenderTarget, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Controls::{TaskDialogIndirect, WM_MOUSELEAVE, TASKDIALOGCONFIG, TASKDIALOG_BUTTON};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE};
use windows::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("LidlinkHost");
/// Posted by a second copy of Lidlink: show the window of the one already running.
pub const WM_SHOW: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 1;
const WM_WALLPAPER: u32 = WM_APP + 3;

const ID_MENU_SHOW: usize = 200;
const ID_MENU_AUTOSTART: usize = 201;
const ID_MENU_QUIT: usize = 202;
const ID_MENU_SEND_FILES: usize = 203;
const ID_MENU_LIFT: usize = 204;
const ID_MENU_UPDATE: usize = 205;
const ID_MENU_AWAY: usize = 206;
const ID_MENU_UPDATE_CHECK: usize = 207;
const ID_MENU_NO_LOCK: usize = 208;
const TIMER_REFRESH: usize = 1;
const TIMER_COPIED: usize = 2;
const TIMER_CLIPBOARD: usize = 3;
const REMOVE_BUTTON: i32 = 100;
const CF_UNICODETEXT: u32 = 13;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

static HOST: OnceLock<Arc<Host>> = OnceLock::new();
static WALLPAPER: Mutex<Option<ui_draw::Image>> = Mutex::new(None);
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// Everything the window remembers between messages. Never borrow it across a call that can pump messages
/// (ShowWindow, SetWindowPos, a dialog, a menu): the window procedure would re-enter and find it borrowed.
struct Ui {
    gfx: Gfx,
    art: Art,
    cache: Cache,
    target: Option<ID2D1HwndRenderTarget>,
    scale: f32,
    lang: Lang,
    copied: bool,
    autostart: bool,
    scroll: f32,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    layout: Layout,
    tracking: bool,
    /// The clipboard change that put the pairing link there; cleared with the code unless something else was copied.
    link_sequence: u32,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|cell| cell.try_borrow_mut().ok().and_then(|mut ui| ui.as_mut().map(f)))
}

fn words() -> &'static crate::ui_i18n::Words {
    with(|u| u.lang).unwrap_or(Lang::En).words()
}

fn icon(size: i32) -> HICON {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(Some(instance.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).map(|h| HICON(h.0)).unwrap_or_default()
    }
}

/// `show`: open the window now (false when started at sign-in, so only the tray icon appears).
pub fn run(host: Arc<Host>, show: bool) {
    let _ = HOST.set(host);
    unsafe {
        let lang = Lang::detect();
        let Ok(gfx) = Gfx::new(lang) else { return };
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: icon(GetSystemMetrics(SM_CXICON)),
            hIconSm: icon(GetSystemMetrics(SM_CXSMICON)),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let Ok(window) = CreateWindowExW(Default::default(), CLASS, w!("Lidlink"), STYLE, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, None, None, Some(instance.into()), None)
        else {
            return;
        };
        UI.with(|cell| {
            *cell.borrow_mut() = Some(Ui {
                gfx,
                art: Art { icon: ui_img::icon(), wallpaper: None },
                cache: Cache::default(),
                target: None,
                scale: 1.0,
                lang,
                copied: false,
                autostart: crate::autostart::enabled(),
                scroll: 0.0,
                hover: None,
                pressed: None,
                layout: Layout::default(),
                tracking: false,
                link_sequence: 0,
            });
        });
        dark_title_bar(window);
        layout(window, None);
        let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        add_tray(window);
        // Decoding a large wallpaper takes a moment: off the UI thread, then the window repaints.
        let handle = window.0 as isize;
        std::thread::spawn(move || {
            let image = ui_img::wallpaper();
            if image.is_some() {
                *WALLPAPER.lock().unwrap() = image;
                let _ = PostMessageW(Some(HWND(handle as *mut _)), WM_WALLPAPER, WPARAM(0), LPARAM(0));
            }
        });
        if show {
            bring_up(window);
        }
        SetTimer(Some(window), TIMER_REFRESH, 1000, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// A dark title bar that takes the window's own colour on Windows 11 (older versions ignore the colour).
unsafe fn dark_title_bar(window: HWND) {
    let dark = BOOL(1);
    let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const BOOL).cast(), 4);
    let caption = ui_draw::canvas_colorref();
    let _ = DwmSetWindowAttribute(window, DWMWA_CAPTION_COLOR, (&caption as *const u32).cast(), 4);
    let text = 0x00E8F0F5u32;
    let _ = DwmSetWindowAttribute(window, DWMWA_TEXT_COLOR, (&text as *const u32).cast(), 4);
}

/// Sizes the window for its monitor's DPI; `suggested` comes with WM_DPICHANGED.
unsafe fn layout(window: HWND, suggested: Option<&RECT>) {
    let dpi = GetDpiForWindow(window).max(96);
    let scale = dpi as f32 / 96.0;
    with(|u| {
        u.scale = scale;
        u.target = None;
        u.cache = Cache::default();
    });
    let mut outer = RECT { left: 0, top: 0, right: (WIDTH * scale).round() as i32, bottom: (HEIGHT * scale).round() as i32 };
    let _ = AdjustWindowRectExForDpi(&mut outer, STYLE, false, Default::default(), dpi);
    let (w, h) = (outer.right - outer.left, outer.bottom - outer.top);
    match suggested {
        Some(r) => {
            let _ = SetWindowPos(window, None, r.left, r.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        None => {
            let _ = SetWindowPos(window, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE);
        }
    }
    let _ = InvalidateRect(Some(window), None, false);
}

unsafe fn add_tray(window: HWND) {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon(GetSystemMetrics(SM_CXSMICON)),
        ..Default::default()
    };
    for (slot, unit) in data.szTip.iter_mut().zip(concat!("Lidlink ", env!("CARGO_PKG_VERSION")).encode_utf16()) {
        *slot = unit;
    }
    let _ = Shell_NotifyIconW(NIM_ADD, &data);
}

unsafe fn bring_up(window: HWND) {
    with(|u| {
        u.autostart = crate::autostart::enabled();
        u.scroll = 0.0;
    });
    let _ = ShowWindow(window, SW_SHOWNORMAL);
    let _ = SetForegroundWindow(window);
    let _ = InvalidateRect(Some(window), None, false);
}

unsafe fn quit(window: HWND) -> ! {
    let data = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: 1, ..Default::default() };
    let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    if let Some(host) = HOST.get() {
        host.shutdown();
    }
    std::process::exit(0)
}

unsafe fn tray_menu(window: HWND) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let words = words();
    let state = state();
    let online: Vec<&str> = state.devices.iter().filter(|d| d.online).map(|d| d.name.as_str()).collect();
    if online.is_empty() {
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(words.tray_none));
    } else {
        for name in &online {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(format!("{}{name}", words.tray_connected)));
        }
        let _ = AppendMenuW(menu, MF_STRING, ID_MENU_SEND_FILES, &HSTRING::from(words.tray_send_files));
    }
    if HOST.get().is_some_and(|h| h.curtain_up()) {
        let _ = AppendMenuW(menu, MF_STRING, ID_MENU_LIFT, &HSTRING::from(words.tray_lift));
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    if let Some(update) = &state.update {
        let text = crate::ui_i18n::fill(words.tray_update, &[&update.version]);
        let _ = AppendMenuW(menu, MF_STRING, ID_MENU_UPDATE, &HSTRING::from(text));
    }
    let _ = AppendMenuW(menu, MF_STRING, ID_MENU_SHOW, &HSTRING::from(words.tray_show));
    let checked = if crate::autostart::enabled() { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, MF_STRING | checked, ID_MENU_AUTOSTART, &HSTRING::from(words.open_at_login));
    let checked = if state.away_enabled { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, MF_STRING | checked, ID_MENU_AWAY, &HSTRING::from(words.away_switch));
    let checked = if state.no_lock { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, MF_STRING | checked, ID_MENU_NO_LOCK, &HSTRING::from(words.no_lock_switch));
    let checked = if state.update_check { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, MF_STRING | checked, ID_MENU_UPDATE_CHECK, &HSTRING::from(words.updates_switch));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, ID_MENU_QUIT, &HSTRING::from(words.tray_quit));
    let mut point = POINT::default();
    let _ = GetCursorPos(&mut point);
    // Without this the menu stays open after a click elsewhere.
    let _ = SetForegroundWindow(window);
    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, point.x, point.y, None, window, None);
    let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

fn state() -> UiState {
    HOST.get().map(|h| h.ui.borrow().clone()).unwrap_or_default()
}

impl Ui {
    fn paint(&mut self, window: HWND, state: &UiState) {
        unsafe {
            if self.target.is_none() {
                let mut client = RECT::default();
                let _ = GetClientRect(window, &mut client);
                let size = D2D_SIZE_U { width: (client.right - client.left).max(1) as u32, height: (client.bottom - client.top).max(1) as u32 };
                let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd: window, pixelSize: size, presentOptions: D2D1_PRESENT_OPTIONS_NONE };
                match self.gfx.d2d.CreateHwndRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES::default(), &hwnd_props) {
                    Ok(target) => {
                        target.SetDpi(96.0 * self.scale, 96.0 * self.scale);
                        self.target = Some(target);
                    }
                    Err(_) => return,
                }
            }
            let Some(target) = self.target.clone() else { return };
            if let Some(image) = WALLPAPER.lock().unwrap().take() {
                self.art.wallpaper = Some(image);
                self.cache = Cache::default();
            }
            let view = View {
                name: &state.name,
                pair_url: &state.pair_url,
                expires_in: state.expires_in,
                devices: &state.devices,
                lang: self.lang,
                date_locale: None,
                copied: self.copied,
                autostart: self.autostart,
                away_enabled: state.away_enabled,
                scroll: self.scroll,
                hover: self.hover.clone(),
                scale: self.scale,
            };
            let Ok(rt) = target.cast::<ID2D1RenderTarget>() else { return };
            match ui_draw::paint(&self.gfx, &rt, &mut self.cache, &self.art, &view) {
                Ok(layout) => {
                    self.scroll = self.scroll.clamp(0.0, layout.max_scroll);
                    self.layout = layout;
                }
                // D2DERR_RECREATE_TARGET: the device was lost; start over on the next paint.
                Err(_) => {
                    self.target = None;
                    self.cache = Cache::default();
                }
            }
        }
    }
}

unsafe fn paint(window: HWND) {
    let state = state();
    with(|u| u.paint(window, &state));
    // Valid again even when drawing failed, or the message would repeat without end.
    let _ = ValidateRect(Some(window), None);
}

fn point(lparam: LPARAM) -> (f32, f32) {
    let (x, y) = ((lparam.0 & 0xFFFF) as i16, ((lparam.0 >> 16) & 0xFFFF) as i16);
    let scale = with(|u| u.scale).unwrap_or(1.0);
    (x as f32 / scale, y as f32 / scale)
}

unsafe fn hover(window: HWND, hit: Option<Hit>) {
    let changed = with(|u| {
        let changed = u.hover != hit;
        u.hover = hit;
        changed
    });
    if changed == Some(true) {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// A clipboard block that the clipboard owns after SetClipboardData.
unsafe fn put(format: u32, bytes: &[u8]) -> bool {
    let Ok(handle) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else { return false };
    let ptr = GlobalLock(handle) as *mut u8;
    if ptr.is_null() {
        let _ = GlobalFree(Some(handle));
        return false;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    let _ = GlobalUnlock(handle);
    if SetClipboardData(format, Some(HANDLE(handle.0))).is_err() {
        let _ = GlobalFree(Some(HGLOBAL(handle.0)));
        return false;
    }
    true
}

unsafe fn open_clipboard(window: HWND) -> bool {
    for _ in 0..10 {
        if OpenClipboard(Some(window)).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

/// Copies the pairing link, marked so clipboard history, cloud clipboard and Lidlink's own phone clipboard sync leave it
/// alone; it is taken back when the code runs out unless something else was copied since.
unsafe fn copy_link(window: HWND, url: &str, expires_in: u64) {
    if !open_clipboard(window) {
        return;
    }
    let _ = EmptyClipboard();
    let units: Vec<u8> = url.encode_utf16().chain(Some(0)).flat_map(|u| u.to_le_bytes()).collect();
    let done = put(CF_UNICODETEXT, &units);
    for name in [w!("ExcludeClipboardContentFromMonitorProcessing")] {
        put(RegisterClipboardFormatW(name), &[0; 4]);
    }
    for name in [w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
        put(RegisterClipboardFormatW(name), &0u32.to_le_bytes());
    }
    let _ = CloseClipboard();
    if !done {
        return;
    }
    let sequence = GetClipboardSequenceNumber();
    with(|u| {
        u.link_sequence = sequence;
        u.copied = true;
    });
    SetTimer(Some(window), TIMER_COPIED, 2000, None);
    SetTimer(Some(window), TIMER_CLIPBOARD, ((expires_in + 1) * 1000).min(u32::MAX as u64) as u32, None);
    let _ = InvalidateRect(Some(window), None, false);
}

unsafe fn clear_link(window: HWND) {
    let Some(sequence) = with(|u| u.link_sequence) else { return };
    if sequence != 0 && GetClipboardSequenceNumber() == sequence && open_clipboard(window) {
        let _ = EmptyClipboard();
        let _ = CloseClipboard();
    }
    with(|u| u.link_sequence = 0);
}

/// Asks before cutting a phone off; true when the user chose Remove.
unsafe fn confirm_remove(window: HWND, name: &str) -> bool {
    let words = words();
    let title = HSTRING::from("Lidlink");
    let heading = HSTRING::from(crate::ui_i18n::fill(words.remove_question, &[name]));
    let detail = HSTRING::from(words.remove_detail);
    let (remove, cancel) = (HSTRING::from(words.remove), HSTRING::from(words.cancel));
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: REMOVE_BUTTON, pszButtonText: PCWSTR(remove.as_ptr()) },
        TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: PCWSTR(cancel.as_ptr()) },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: window,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(detail.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    let mut pressed = 0;
    match TaskDialogIndirect(&config, Some(&mut pressed), None, None) {
        Ok(()) => pressed == REMOVE_BUTTON,
        Err(_) => MessageBoxW(Some(window), &heading, &title, MB_OKCANCEL | MB_ICONQUESTION) == IDOK,
    }
}

unsafe fn activate(window: HWND, hit: Hit) {
    match hit {
        Hit::CopyLink => {
            let state = state();
            copy_link(window, &state.pair_url, state.expires_in);
            if let Some(host) = HOST.get() {
                host.code_seen();
            }
        }
        Hit::OpenAtLogin => {
            crate::autostart::set(!crate::autostart::enabled());
            with(|u| u.autostart = crate::autostart::enabled());
            let _ = InvalidateRect(Some(window), None, false);
        }
        Hit::Remove(slot) => {
            let Some(name) = state().devices.iter().find(|d| d.slot == slot).map(|d| d.name.clone()) else { return };
            if confirm_remove(window, &name) {
                if let Some(host) = HOST.get() {
                    host.remove(&slot);
                    host.refresh_ui();
                }
                let _ = InvalidateRect(Some(window), None, false);
            }
        }
    }
}

unsafe extern "system" fn proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_TIMER => {
            match wparam.0 {
                TIMER_REFRESH => {
                    if IsWindowVisible(window).as_bool() {
                        if let Some(host) = HOST.get() {
                            host.code_seen();
                        }
                        with(|u| u.autostart = crate::autostart::enabled());
                        let _ = InvalidateRect(Some(window), None, false);
                    }
                }
                TIMER_COPIED => {
                    let _ = KillTimer(Some(window), TIMER_COPIED);
                    with(|u| u.copied = false);
                    let _ = InvalidateRect(Some(window), None, false);
                }
                TIMER_CLIPBOARD => {
                    let _ = KillTimer(Some(window), TIMER_CLIPBOARD);
                    clear_link(window);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY => {
            match lparam.0 as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => bring_up(window),
                WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(window),
                _ => {}
            }
            LRESULT(0)
        }
        WM_SHOW => {
            bring_up(window);
            LRESULT(0)
        }
        WM_WALLPAPER => {
            let _ = InvalidateRect(Some(window), None, false);
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                ID_MENU_SHOW => bring_up(window),
                ID_MENU_AUTOSTART => {
                    crate::autostart::set(!crate::autostart::enabled());
                    with(|u| u.autostart = crate::autostart::enabled());
                    let _ = InvalidateRect(Some(window), None, false);
                }
                ID_MENU_AWAY => {
                    if let Some(host) = HOST.get() {
                        host.set_away_enabled(!host.away_enabled());
                    }
                    let _ = InvalidateRect(Some(window), None, false);
                }
                ID_MENU_UPDATE_CHECK => {
                    if let Some(host) = HOST.get() {
                        host.set_update_check(!host.update_check_enabled());
                    }
                }
                ID_MENU_NO_LOCK => {
                    if let Some(host) = HOST.get() {
                        host.set_no_lock(!host.no_lock());
                    }
                }
                ID_MENU_QUIT => quit(window),
                ID_MENU_LIFT => {
                    if let Some(host) = HOST.get() {
                        host.lift_curtain();
                    }
                }
                ID_MENU_SEND_FILES => {
                    if let Some(host) = HOST.get() {
                        host.pick_and_send();
                    }
                }
                ID_MENU_UPDATE => {
                    if let Some(update) = state().update {
                        ShellExecuteW(None, w!("open"), &HSTRING::from(update.url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(window);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = point(lparam);
            let hit = with(|u| u.layout.hit_at(x, y)).flatten();
            let track = with(|u| std::mem::replace(&mut u.tracking, true)) == Some(false);
            if track {
                let mut event = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: window, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut event);
            }
            hover(window, hit);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|u| u.tracking = false);
            hover(window, None);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && with(|u| u.hover.is_some()) == Some(true) {
                SetCursor(LoadCursorW(None, IDC_HAND).ok());
                return LRESULT(1);
            }
            DefWindowProcW(window, message, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point(lparam);
            let pressed = with(|u| {
                u.pressed = u.layout.hit_at(x, y);
                u.pressed.is_some()
            });
            if pressed == Some(true) {
                SetCapture(window);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let (x, y) = point(lparam);
            let hit = with(|u| {
                let pressed = u.pressed.take();
                pressed.filter(|p| u.layout.hit_at(x, y).as_ref() == Some(p))
            })
            .flatten();
            if let Some(hit) = hit {
                activate(window, hit);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            with(|u| u.scroll = (u.scroll - delta / 120.0 * 48.0).clamp(0.0, u.layout.max_scroll));
            let _ = InvalidateRect(Some(window), None, false);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            let _ = ShowWindow(window, SW_HIDE);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            layout(window, Some(&*(lparam.0 as *const RECT)));
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(window, SW_HIDE);
            LRESULT(0)
        }
        // Sign-out, shutdown, or an installer replacing this copy (Restart Manager).
        WM_ENDSESSION if wparam.0 != 0 => quit(window),
        WM_DESTROY => quit(window),
        m if Some(&m) == TASKBAR_CREATED.get() && m != 0 => {
            add_tray(window);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}
