//! The question the owner answers when a phone asks to be added without scanning the code.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TASKDIALOG_FLAGS, TASKDIALOG_NOTIFICATIONS, TDF_ALLOW_DIALOG_CANCELLATION,
    TDF_CALLBACK_TIMER, TDM_CLICK_BUTTON, TDN_CREATED, TDN_TIMER,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, SetForegroundWindow, SetWindowPos, HWND_TOPMOST, IDCANCEL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE};

const ALLOW: i32 = 1001;
const DENY: i32 = 1002;
const TIMEOUT_MS: u32 = 60_000;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn callback(hwnd: HWND, message: TASKDIALOG_NOTIFICATIONS, wparam: WPARAM, _lparam: LPARAM, data: isize) -> HRESULT {
    let gone = &*(data as *const AtomicBool);
    if message == TDN_CREATED {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(hwnd);
    } else if message == TDN_TIMER && !gone.load(Ordering::Acquire) && (wparam.0 as u32) < TIMEOUT_MS {
        // Above the curtain, should it be raised or laid out again while the question is up.
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    } else if message == TDN_TIMER && (wparam.0 as u32 >= TIMEOUT_MS || gone.load(Ordering::Acquire)) {
        SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(IDCANCEL.0 as usize)), None);
    }
    HRESULT(0)
}

/// Blocks until the owner chooses (true only for Allow); a minute without an answer, closing the window, or the
/// phone leaving (`gone`) is no.
/// Allow is never the default button, so a stray Enter cannot let a phone in.
pub fn ask_owner(phone: &str, digits: &str, gone: &AtomicBool) -> bool {
    let title = wide("Lidlink");
    let heading = wide(digits);
    let words = crate::ui_i18n::Lang::detect().words();
    let content = wide(&format!("{}\n\n{}", crate::ui_i18n::fill(words.ask_title, &[phone]), words.ask_detail));
    let allow = wide(words.ask_allow);
    let deny = wide(words.ask_deny);
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: ALLOW, pszButtonText: PCWSTR(allow.as_ptr()) },
        TASKDIALOG_BUTTON { nButtonID: DENY, pszButtonText: PCWSTR(deny.as_ptr()) },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TASKDIALOG_FLAGS(TDF_ALLOW_DIALOG_CANCELLATION.0 | TDF_CALLBACK_TIMER.0),
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: DENY,
        pfCallback: Some(callback),
        lpCallbackData: gone as *const AtomicBool as isize,
        ..Default::default()
    };
    let mut pressed = 0i32;
    let shown = unsafe { TaskDialogIndirect(&config, Some(&mut pressed), None, None) };
    shown.is_ok() && pressed == ALLOW
}
