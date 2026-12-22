//! The Windows service (`--service`, run as LocalSystem in session 0). It does one thing: keep a desktop helper
//! (`--desktop-helper`) running as SYSTEM in the session at the console, the only kind of process that can see and
//! click the lock screen and elevation prompts.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, NO_ERROR, WAIT_TIMEOUT};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId, TOKEN_ALL_ACCESS,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::Storage::FileSystem::DELETE;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, OpenProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject,
    CREATE_NO_WINDOW, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE, STARTUPINFOW,
};

pub const NAME: PCWSTR = w!("LidlinkDesktop");

static STOP: AtomicBool = AtomicBool::new(false);
static mut STATUS: SERVICE_STATUS_HANDLE = SERVICE_STATUS_HANDLE(std::ptr::null_mut());

/// Hands the process to the service control manager; returns when the service has stopped.
pub fn run() {
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(NAME.0 as *mut u16), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe {
        if let Err(e) = StartServiceCtrlDispatcherW(table.as_ptr()) {
            eprintln!("service: not started by the service manager: {e}");
        }
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let Ok(handle) = RegisterServiceCtrlHandlerExW(NAME, Some(control), None) else { return };
    STATUS = handle;
    report(SERVICE_RUNNING);
    keep_helper();
    report(SERVICE_STOPPED);
}

unsafe extern "system" fn control(code: u32, _kind: u32, _data: *mut c_void, _context: *mut c_void) -> u32 {
    if code == SERVICE_CONTROL_STOP {
        STOP.store(true, Release);
        report(SERVICE_STOP_PENDING);
    }
    NO_ERROR.0
}

unsafe fn report(state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP } else { 0 },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING { 5000 } else { 0 },
    };
    let _ = SetServiceStatus(*std::ptr::addr_of!(STATUS), &status);
}

struct Helper {
    process: HANDLE,
    session: u32,
}

impl Drop for Helper {
    fn drop(&mut self) {
        unsafe {
            if WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT {
                let _ = TerminateProcess(self.process, 0);
                // Gone before the service reports stopped, so an update can replace the program file.
                WaitForSingleObject(self.process, 5000);
            }
            let _ = CloseHandle(self.process);
        }
    }
}

/// Every second: the helper runs in the console's session; a new one when the session changes or it ended.
fn keep_helper() {
    let mut helper: Option<Helper> = None;
    let mut last_error = String::new();
    while !STOP.load(Acquire) {
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        let alive = helper.as_ref().is_some_and(|h| h.session == session && unsafe { WaitForSingleObject(h.process, 0) } == WAIT_TIMEOUT);
        if !alive {
            helper = None;
            if session != u32::MAX {
                match launch(session) {
                    Ok(process) => {
                        helper = Some(Helper { process, session });
                        last_error.clear();
                    }
                    Err(e) if e != last_error => {
                        eprintln!("service: helper in session {session}: {e}");
                        last_error = e;
                    }
                    Err(_) => {}
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Starts this program with `--desktop-helper` as SYSTEM in `session`.
fn launch(session: u32) -> Result<HANDLE, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command: Vec<u16> = format!("\"{}\" --desktop-helper", exe.display()).encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own).map_err(|e| format!("token: {e}"))?;
        let mut token = HANDLE::default();
        let duplicated = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut token);
        let _ = CloseHandle(own);
        duplicated.map_err(|e| format!("duplicate token: {e}"))?;
        let result = (|| {
            SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const c_void, 4).map_err(|e| format!("session: {e}"))?;
            let startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(w!("winsta0\\default").0 as *mut u16),
                ..Default::default()
            };
            let mut info = PROCESS_INFORMATION::default();
            CreateProcessAsUserW(
                Some(token),
                None,
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                None,
                &startup,
                &mut info,
            )
            .map_err(|e| format!("start: {e}"))?;
            let _ = CloseHandle(info.hThread);
            Ok(info.hProcess)
        })();
        let _ = CloseHandle(token);
        result
    }
}

/// Installs the service to start with Windows and starts it; one already there is replaced.
pub fn install() -> Result<(), String> {
    remove()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let command: Vec<u16> = format!("\"{}\" --service", exe.display()).encode_utf16().chain(Some(0)).collect();
    let description: Vec<u16> =
        "Lets the Lidlink app on your phone see and use the lock screen and administrator prompts of this PC."
            .encode_utf16()
            .chain(Some(0))
            .collect();
    unsafe {
        let scm = Scm(OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS).map_err(|e| format!("service manager: {e}"))?);
        let service = Scm(CreateServiceW(
            scm.0,
            NAME,
            w!("Lidlink Desktop"),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(command.as_ptr()),
            None,
            None,
            None,
            None,
            None,
        )
        .map_err(|e| format!("create service: {e}"))?);
        let text = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(description.as_ptr() as *mut u16) };
        let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some(&text as *const _ as *const c_void));
        let mut restart = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 }; 3];
        let actions = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: restart.len() as u32,
            lpsaActions: restart.as_mut_ptr(),
        };
        let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some(&actions as *const _ as *const c_void));
        StartServiceW(service.0, None).map_err(|e| format!("start service: {e}"))
    }
}

/// Stops the service, waits for its process to end, and deletes it; nothing to do when it is not installed.
pub fn remove() -> Result<(), String> {
    unsafe {
        let scm = Scm(OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS).map_err(|e| format!("service manager: {e}"))?);
        let Ok(service) = OpenServiceW(scm.0, NAME, SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE.0) else { return Ok(()) };
        let service = Scm(service);
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        let bytes = std::slice::from_raw_parts_mut(&mut status as *mut _ as *mut u8, std::mem::size_of::<SERVICE_STATUS_PROCESS>());
        let process = QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(bytes), &mut needed)
            .ok()
            .filter(|_| status.dwProcessId != 0)
            .and_then(|_| OpenProcess(PROCESS_SYNCHRONIZE, false, status.dwProcessId).ok());
        let mut plain = SERVICE_STATUS::default();
        let _ = ControlService(service.0, SERVICE_CONTROL_STOP, &mut plain);
        if let Some(process) = process {
            WaitForSingleObject(process, 15_000);
            let _ = CloseHandle(process);
        }
        DeleteService(service.0).map_err(|e| format!("delete service: {e}"))
    }
}

struct Scm(SC_HANDLE);

impl Drop for Scm {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}
