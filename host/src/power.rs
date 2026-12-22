//! Sleep, restart and shut down (POWER frame), and keeping the PC awake while a phone watches, as the Mac does:
//! restart and shut down ask apps with unsaved work (only hung ones are forced), like the Start menu.

use std::sync::Mutex;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    TOKEN_QUERY,
};
use windows::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest, SetSuspendState,
    SetThreadExecutionState, ES_DISPLAY_REQUIRED,
};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_FORCEIFHUNG, EWX_POWEROFF, EWX_REBOOT, EWX_SHUTDOWN, EXIT_WINDOWS_FLAGS, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_OTHER, SHTDN_REASON_MINOR_OTHER, SHUTDOWN_REASON,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};

/// `PowerAction` on the wire: 1 sleep, 2 restart, 3 shut down, 4 lock (a phone's Windows+L, which Windows ignores from SendInput).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Sleep,
    Restart,
    ShutDown,
    Lock,
}

impl Action {
    pub fn from_wire(value: u8) -> Option<Action> {
        match value {
            1 => Some(Action::Sleep),
            2 => Some(Action::Restart),
            3 => Some(Action::ShutDown),
            4 => Some(Action::Lock),
            _ => None,
        }
    }

    /// What `ExitWindowsEx` is called with; None for sleep.
    fn exit(self) -> Option<(EXIT_WINDOWS_FLAGS, SHUTDOWN_REASON)> {
        let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
        match self {
            Action::Sleep | Action::Lock => None,
            Action::Restart => Some((EWX_REBOOT | EWX_FORCEIFHUNG, reason)),
            Action::ShutDown => Some((EWX_SHUTDOWN | EWX_POWEROFF | EWX_FORCEIFHUNG, reason)),
        }
    }
}

/// Performs a wire `PowerAction`; unknown values are ignored. Returns at once (sleep waits for the resume on its own thread).
pub fn act(action: u8) {
    let Some(action) = Action::from_wire(action) else { return };
    eprintln!("power: {action:?}");
    if action == Action::Lock {
        if let Err(error) = unsafe { LockWorkStation() } {
            eprintln!("power: LockWorkStation {error}");
        }
        return;
    }
    match action.exit() {
        None => {
            std::thread::spawn(|| {
                enable_shutdown_privilege();
                if !unsafe { SetSuspendState(false, false, false) } {
                    eprintln!("power: SetSuspendState failed");
                }
            });
        }
        Some((flags, reason)) => {
            if !enable_shutdown_privilege() {
                eprintln!("power: SeShutdownPrivilege not granted");
            }
            if let Err(error) = unsafe { ExitWindowsEx(flags, reason) } {
                eprintln!("power: ExitWindowsEx {error}");
            }
        }
    }
}

fn enable_shutdown_privilege() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut privileges = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: Default::default(), Attributes: SE_PRIVILEGE_ENABLED }] };
        let name: Vec<u16> = "SeShutdownPrivilege\0".encode_utf16().collect();
        let mut ok = LookupPrivilegeValueW(None, windows::core::PCWSTR(name.as_ptr()), &mut privileges.Privileges[0].Luid).is_ok();
        // Succeeds even when the privilege was not assigned; the last error tells.
        ok = ok && AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None).is_ok() && GetLastError().0 == 0;
        let _ = CloseHandle(token);
        ok
    }
}

struct Request(HANDLE);

unsafe impl Send for Request {}

/// Keeps the PC and its display on while a phone is watching, and wakes the display when the hold begins.
pub struct KeepAwake {
    request: Mutex<Option<Request>>,
}

impl KeepAwake {
    pub const fn new() -> KeepAwake {
        KeepAwake { request: Mutex::new(None) }
    }

    pub fn hold(&self, on: bool) {
        let mut request = self.request.lock().unwrap();
        if on && request.is_none() {
            wake_display();
            let mut reason: Vec<u16> = "Lidlink remote session\0".encode_utf16().collect();
            let context = REASON_CONTEXT {
                Version: 0,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(reason.as_mut_ptr()) },
            };
            if let Ok(handle) = unsafe { PowerCreateRequest(&context) } {
                unsafe {
                    let _ = PowerSetRequest(handle, PowerRequestDisplayRequired);
                    let _ = PowerSetRequest(handle, PowerRequestSystemRequired);
                }
                *request = Some(Request(handle));
            }
        } else if !on {
            if let Some(Request(handle)) = request.take() {
                unsafe {
                    let _ = PowerClearRequest(handle, PowerRequestDisplayRequired);
                    let _ = PowerClearRequest(handle, PowerRequestSystemRequired);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    pub fn is_held(&self) -> bool {
        self.request.lock().unwrap().is_some()
    }
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.hold(false);
    }
}

/// Turns the display on if it is off and restarts its idle timer.
pub fn wake_display() {
    unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_values() {
        assert_eq!(Action::from_wire(1), Some(Action::Sleep));
        assert_eq!(Action::from_wire(2), Some(Action::Restart));
        assert_eq!(Action::from_wire(3), Some(Action::ShutDown));
        assert_eq!(Action::from_wire(0), None);
        assert_eq!(Action::from_wire(4), Some(Action::Lock));
        assert_eq!(Action::from_wire(5), None);
    }

    #[test]
    fn exit_arguments() {
        // EWX_REBOOT 0x2, EWX_SHUTDOWN 0x1, EWX_POWEROFF 0x8, EWX_FORCEIFHUNG 0x10; "Other (Planned)" is 0x8000_0000.
        let reason = 0x8000_0000;
        let (flags, why) = Action::Restart.exit().unwrap();
        assert_eq!((flags.0, why.0), (0x12, reason));
        let (flags, why) = Action::ShutDown.exit().unwrap();
        assert_eq!((flags.0, why.0), (0x19, reason));
        assert!(Action::Sleep.exit().is_none());
    }

    #[test]
    fn keep_awake_toggles() {
        let awake = KeepAwake::new();
        awake.hold(true);
        assert!(awake.is_held());
        awake.hold(true);
        awake.hold(false);
        assert!(!awake.is_held());
    }
}
