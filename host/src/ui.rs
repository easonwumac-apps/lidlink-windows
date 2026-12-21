//! The host's window: the pairing code as a QR code to scan with the iPhone app, and the paired phones.

use crate::host::{Host, UiState};
use std::sync::{Arc, OnceLock};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER, DT_SINGLELINE, DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HFONT, PAINTSTRUCT,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

static HOST: OnceLock<Arc<Host>> = OnceLock::new();
static mut LIST: HWND = HWND(std::ptr::null_mut());
static mut SHOWN: Vec<String> = Vec::new();

const WIDTH: i32 = 440;
const HEIGHT: i32 = 680;
const QR_TOP: i32 = 70;
const QR_SIZE: i32 = 300;
const ID_LIST: usize = 100;
const ID_REMOVE: usize = 101;
const ID_NEW_CODE: usize = 102;

fn font(size: i32, bold: bool) -> HFONT {
    unsafe {
        CreateFontW(size, 0, 0, 0, if bold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 }, 0, 0, 0, DEFAULT_CHARSET, Default::default(), Default::default(), CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
    }
}

pub fn run(host: Arc<Host>) {
    let _ = HOST.set(host);
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: w!("LidlinkHost"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(0x00FFFFFF)),
            ..Default::default()
        };
        RegisterClassW(&class);
        let Ok(window) = CreateWindowExW(
            Default::default(),
            w!("LidlinkHost"),
            w!("Lidlink"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WIDTH,
            HEIGHT,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        let small = font(17, false);
        let make = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, x, y, w, h, id: usize| {
            let child = CreateWindowExW(Default::default(), class, text, WS_CHILD | WS_VISIBLE | style, x, y, w, h, Some(window), Some(HMENU(id as *mut _)), Some(instance.into()), None)
                .unwrap_or_default();
            SendMessageW(child, WM_SETFONT, Some(WPARAM(small.0 as usize)), Some(LPARAM(1)));
            child
        };
        make(w!("BUTTON"), w!("New Code"), WINDOW_STYLE(BS_PUSHBUTTON as u32), WIDTH / 2 - 60, QR_TOP + QR_SIZE + 62, 120, 28, ID_NEW_CODE);
        LIST = make(w!("LISTBOX"), w!(""), WS_BORDER | WS_VSCROLL | WINDOW_STYLE(LBS_NOTIFY as u32), 20, QR_TOP + QR_SIZE + 130, WIDTH - 56, 120, ID_LIST);
        make(w!("BUTTON"), w!("Remove Phone"), WINDOW_STYLE(BS_PUSHBUTTON as u32), WIDTH - 156, QR_TOP + QR_SIZE + 255, 120, 28, ID_REMOVE);
        SetTimer(Some(window), 1, 1000, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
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
            refresh_list(&state());
            let _ = InvalidateRect(Some(window), Some(&RECT { left: 0, top: 0, right: WIDTH, bottom: QR_TOP + QR_SIZE + 60 }), true);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let host = HOST.get();
            if id == ID_NEW_CODE {
                if let Some(host) = host {
                    host.new_code();
                }
            } else if id == ID_REMOVE {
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
            LRESULT(0)
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            paint_code(dc, &state());
            let _ = EndPaint(window, &paint);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            std::process::exit(0);
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

unsafe fn text(dc: windows::Win32::Graphics::Gdi::HDC, line: &str, top: i32, height: i32, size: i32, bold: bool, color: u32) {
    let font = font(size, bold);
    let old = SelectObject(dc, font.into());
    SetTextColor(dc, COLORREF(color));
    SetBkMode(dc, TRANSPARENT);
    let mut wide: Vec<u16> = line.encode_utf16().collect();
    let mut rect = RECT { left: 16, top, right: WIDTH - 32, bottom: top + height };
    DrawTextW(dc, &mut wide, &mut rect, DT_CENTER | DT_WORDBREAK | if height <= size + 6 { DT_SINGLELINE } else { Default::default() });
    SelectObject(dc, old);
    let _ = DeleteObject(font.into());
}

unsafe fn paint_code(dc: windows::Win32::Graphics::Gdi::HDC, state: &UiState) {
    text(dc, &state.name, 16, 30, 24, true, 0x00202020);
    text(dc, "Scan with the Lidlink app on your iPhone or iPad", 44, 22, 16, false, 0x00606060);
    if let Ok(code) = qrcode::QrCode::new(state.pair_url.as_bytes()) {
        let modules = code.width() as i32;
        let colors = code.to_colors();
        let quiet = 2;
        let cell = QR_SIZE / (modules + quiet * 2);
        let origin_x = (WIDTH - 16 - cell * (modules + quiet * 2)) / 2 + cell * quiet;
        let origin_y = QR_TOP + cell * quiet;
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
    text(dc, &format!("The code changes in {}:{:02}", state.expires_in / 60, state.expires_in % 60), QR_TOP + QR_SIZE + 30, 22, 15, false, 0x00808080);
    text(dc, "Phones", QR_TOP + QR_SIZE + 104, 22, 16, true, 0x00202020);
}
