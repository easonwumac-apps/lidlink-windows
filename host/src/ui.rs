//! The host's window and tray icon: the pairing code as a QR code to scan with the iPhone app, and the paired phones.
//! Closing the window leaves Lidlink running in the notification area, where phones can still reach it.

use crate::host::{Host, UiState};
use std::sync::{Arc, OnceLock};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER, DT_SINGLELINE, DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, PAINTSTRUCT,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("LidlinkHost");
/// Posted by a second copy of Lidlink: show the window of the one already running.
pub const WM_SHOW: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 1;

static HOST: OnceLock<Arc<Host>> = OnceLock::new();
static mut LIST: HWND = HWND(std::ptr::null_mut());
static mut NEW_CODE: HWND = HWND(std::ptr::null_mut());
static mut REMOVE: HWND = HWND(std::ptr::null_mut());
static mut FONT: HFONT = HFONT(std::ptr::null_mut());
/// Pixels per layout unit: the window's DPI over 96.
static mut SCALE: f32 = 1.0;
static mut SHOWN: Vec<String> = Vec::new();
static mut TASKBAR_CREATED: u32 = 0;

/// Layout in units of 1/96 inch, scaled by `px`.
const WIDTH: i32 = 420;
const HEIGHT: i32 = 672;
const QR_TOP: i32 = 76;
const QR_SIZE: i32 = 300;
const ID_LIST: usize = 100;
const ID_REMOVE: usize = 101;
const ID_NEW_CODE: usize = 102;
const ID_MENU_SHOW: usize = 200;
const ID_MENU_AUTOSTART: usize = 201;
const ID_MENU_QUIT: usize = 202;

fn px(units: i32) -> i32 {
    unsafe { (units as f32 * SCALE).round() as i32 }
}

fn font(size: i32, bold: bool) -> HFONT {
    unsafe {
        CreateFontW(px(size), 0, 0, 0, if bold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 }, 0, 0, 0, DEFAULT_CHARSET, Default::default(), Default::default(), CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
    }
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
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(0x00FFFFFF)),
            hIcon: icon(GetSystemMetrics(SM_CXICON)),
            hIconSm: icon(GetSystemMetrics(SM_CXSMICON)),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let Ok(window) = CreateWindowExW(
            Default::default(),
            CLASS,
            w!("Lidlink"),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        let make = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, id: usize| {
            CreateWindowExW(Default::default(), class, text, WS_CHILD | WS_VISIBLE | style, 0, 0, 0, 0, Some(window), Some(HMENU(id as *mut _)), Some(instance.into()), None)
                .unwrap_or_default()
        };
        NEW_CODE = make(w!("BUTTON"), w!("New Code"), WINDOW_STYLE(BS_PUSHBUTTON as u32), ID_NEW_CODE);
        LIST = make(w!("LISTBOX"), w!(""), WS_BORDER | WS_VSCROLL | WINDOW_STYLE(LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32), ID_LIST);
        REMOVE = make(w!("BUTTON"), w!("Remove Phone"), WINDOW_STYLE(BS_PUSHBUTTON as u32), ID_REMOVE);
        layout(window, None);
        TASKBAR_CREATED = RegisterWindowMessageW(w!("TaskbarCreated"));
        add_tray(window);
        if show {
            bring_up(window);
        }
        SetTimer(Some(window), 1, 1000, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

/// Sizes the window and places its controls for its monitor's DPI; `suggested` comes with WM_DPICHANGED.
unsafe fn layout(window: HWND, suggested: Option<&RECT>) {
    SCALE = GetDpiForWindow(window).max(96) as f32 / 96.0;
    let mut outer = RECT { left: 0, top: 0, right: px(WIDTH), bottom: px(HEIGHT) };
    let _ = AdjustWindowRectExForDpi(&mut outer, STYLE, false, Default::default(), GetDpiForWindow(window));
    let (w, h) = (outer.right - outer.left, outer.bottom - outer.top);
    match suggested {
        Some(r) => {
            let _ = SetWindowPos(window, None, r.left, r.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        None => {
            let _ = SetWindowPos(window, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE);
        }
    }
    if !FONT.0.is_null() {
        let _ = DeleteObject(FONT.into());
    }
    FONT = font(17, false);
    for (child, x, y, cw, ch) in [
        (NEW_CODE, WIDTH / 2 - 60, QR_TOP + QR_SIZE + 52, 120, 30),
        (LIST, 20, QR_TOP + QR_SIZE + 124, WIDTH - 40, 124),
        (REMOVE, WIDTH - 140, QR_TOP + QR_SIZE + 256, 120, 30),
    ] {
        let _ = SetWindowPos(child, None, px(x), px(y), px(cw), px(ch), SWP_NOZORDER | SWP_NOACTIVATE);
        SendMessageW(child, WM_SETFONT, Some(WPARAM(FONT.0 as usize)), Some(LPARAM(1)));
    }
    let _ = InvalidateRect(Some(window), None, true);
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
    for (slot, unit) in data.szTip.iter_mut().zip("Lidlink".encode_utf16()) {
        *slot = unit;
    }
    let _ = Shell_NotifyIconW(NIM_ADD, &data);
}

unsafe fn bring_up(window: HWND) {
    let _ = ShowWindow(window, SW_SHOWNORMAL);
    let _ = SetForegroundWindow(window);
    refresh_list(&state());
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
    let _ = AppendMenuW(menu, MF_STRING, ID_MENU_SHOW, w!("Show Pairing Code"));
    let checked = if crate::autostart::enabled() { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, MF_STRING | checked, ID_MENU_AUTOSTART, w!("Start with Windows"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, ID_MENU_QUIT, w!("Quit Lidlink"));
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

unsafe fn refresh_list(state: &UiState) {
    let wanted: Vec<String> = state.devices.iter().map(|(_, name, online)| if *online { format!("{name}  ·  connected") } else { name.clone() }).collect();
    #[allow(static_mut_refs)]
    if SHOWN == wanted {
        return;
    }
    SendMessageW(LIST, LB_RESETCONTENT, None, None);
    for line in &wanted {
        let text = HSTRING::from(line.as_str());
        SendMessageW(LIST, LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
    }
    SHOWN = wanted;
}

unsafe extern "system" fn proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_TIMER => {
            if IsWindowVisible(window).as_bool() {
                refresh_list(&state());
                let _ = InvalidateRect(Some(window), Some(&RECT { left: 0, top: 0, right: px(WIDTH), bottom: px(QR_TOP + QR_SIZE + 50) }), true);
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
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let host = HOST.get();
            match id {
                ID_NEW_CODE => {
                    if let Some(host) = host {
                        host.new_code();
                    }
                }
                ID_REMOVE => {
                    let index = SendMessageW(LIST, LB_GETCURSEL, None, None).0;
                    let state = state();
                    if index >= 0 {
                        if let (Some(host), Some((device, name, _))) = (host, state.devices.get(index as usize)) {
                            let question = HSTRING::from(format!("Remove {name}? It will need the code to connect again."));
                            if MessageBoxW(Some(window), &question, w!("Lidlink"), MB_OKCANCEL | MB_ICONQUESTION) == IDOK {
                                host.remove(device);
                            }
                        }
                    }
                }
                ID_MENU_SHOW => bring_up(window),
                ID_MENU_AUTOSTART => crate::autostart::set(!crate::autostart::enabled()),
                ID_MENU_QUIT => quit(window),
                _ => {}
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            paint_code(dc, &state());
            let _ = EndPaint(window, &paint);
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
        m if m == TASKBAR_CREATED && m != 0 => {
            add_tray(window);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

unsafe fn text(dc: HDC, line: &str, top: i32, height: i32, size: i32, bold: bool, color: u32) {
    let font = font(size, bold);
    let old = SelectObject(dc, font.into());
    SetTextColor(dc, COLORREF(color));
    SetBkMode(dc, TRANSPARENT);
    let mut wide: Vec<u16> = line.encode_utf16().collect();
    let mut rect = RECT { left: px(16), top: px(top), right: px(WIDTH - 16), bottom: px(top + height) };
    DrawTextW(dc, &mut wide, &mut rect, DT_CENTER | DT_WORDBREAK | if height <= size + 8 { DT_SINGLELINE } else { Default::default() });
    SelectObject(dc, old);
    let _ = DeleteObject(font.into());
}

unsafe fn paint_code(dc: HDC, state: &UiState) {
    text(dc, &state.name, 16, 32, 24, true, 0x00202020);
    text(dc, "Scan with the Lidlink app on your iPhone or iPad", 48, 22, 16, false, 0x00606060);
    if let Ok(code) = qrcode::QrCode::new(state.pair_url.as_bytes()) {
        let modules = code.width() as i32;
        let colors = code.to_colors();
        // Whole pixels per module keep the code sharp; it is centred in its square.
        let cell = (px(QR_SIZE) / modules).max(1);
        let origin_x = (px(WIDTH) - cell * modules) / 2;
        let origin_y = px(QR_TOP) + (px(QR_SIZE) - cell * modules) / 2;
        let black = CreateSolidBrush(COLORREF(0x00000000));
        for (i, color) in colors.iter().enumerate() {
            if *color == qrcode::Color::Dark {
                let (x, y) = ((i as i32) % modules, (i as i32) / modules);
                let rect = RECT { left: origin_x + x * cell, top: origin_y + y * cell, right: origin_x + (x + 1) * cell, bottom: origin_y + (y + 1) * cell };
                FillRect(dc, &rect, black);
            }
        }
        let _ = DeleteObject(black.into());
    }
    text(dc, &format!("The code changes in {}:{:02}", state.expires_in / 60, state.expires_in % 60), QR_TOP + QR_SIZE + 22, 22, 15, false, 0x00808080);
    text(dc, "Phones", QR_TOP + QR_SIZE + 98, 22, 16, true, 0x00202020);
}
