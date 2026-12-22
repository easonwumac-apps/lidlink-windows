//! Following the desktop that gets input: the user's, or the secure one of the lock screen and elevation prompts.
//! Only a process running as SYSTEM may open the secure one; for any other the attach fails and nothing changes.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK,
};

static FOLLOW: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ATTACHED: Cell<Option<HDESK>> = const { Cell::new(None) };
}

/// From now on, each capture attaches its thread to the input desktop before it opens.
pub fn follow_input_desktop() {
    FOLLOW.store(true, Relaxed);
}

pub(crate) fn following() -> bool {
    FOLLOW.load(Relaxed)
}

/// Moves this thread to the desktop that gets input now; false when it cannot be opened. Fails on a thread that owns
/// a window or a hook.
pub fn attach_input_desktop() -> bool {
    unsafe {
        // GENERIC_ALL: enumerate, read and write objects, hook, journal playback.
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x1000_0000)) else { return false };
        if SetThreadDesktop(desk).is_err() {
            let _ = CloseDesktop(desk);
            return false;
        }
        if let Some(old) = ATTACHED.replace(Some(desk)) {
            let _ = CloseDesktop(old);
        }
        true
    }
}
