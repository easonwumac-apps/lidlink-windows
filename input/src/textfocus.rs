//! Tells whether the focused element on this PC takes typing, so the phone can bring its keyboard up (the Mac's
//! `AppWatcher.textFocus`, which reads Accessibility; this reads UI Automation).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::{implement, Ref};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationFocusChangedEventHandler, IUIAutomationFocusChangedEventHandler_Impl,
    IUIAutomationTextPattern, IUIAutomationValuePattern, UIA_IsReadOnlyAttributeId, UIA_TextPatternId, UIA_ValuePatternId,
};

const UIA_EDIT: i32 = 50004;
/// Focus often passes through several elements in a row (a click, a window coming up); only where it settles counts.
const QUIET: Duration = Duration::from_millis(200);
const TICK: Duration = Duration::from_millis(50);

/// What UI Automation says about the focused element. `None` where the element has no such pattern.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Facts {
    control_type: i32,
    enabled: bool,
    has_keyboard_focus: bool,
    /// ValuePattern.IsReadOnly.
    value_read_only: Option<bool>,
    /// The document range's read-only attribute, when there is a TextPattern and it is not mixed.
    text_read_only: Option<bool>,
}

/// Edit boxes (password boxes too, as on the Mac: the phone's keyboard is how it gets typed), and anything else
/// with keyboard focus whose value or text can be changed (a contenteditable box, a chat composer, a document).
fn editable(f: &Facts) -> bool {
    if !f.enabled {
        return false;
    }
    if f.control_type == UIA_EDIT {
        return f.value_read_only != Some(true);
    }
    f.has_keyboard_focus && (f.value_read_only == Some(false) || f.text_read_only == Some(false))
}

/// Passes on a decision only when it differs from the last one passed on; focus starts as "not typing".
struct Changes {
    last: bool,
}

impl Changes {
    fn observe(&mut self, now: bool) -> Option<bool> {
        (now != self.last).then(|| {
            self.last = now;
            now
        })
    }
}

#[implement(IUIAutomationFocusChangedEventHandler)]
struct FocusHandler {
    facts: Mutex<mpsc::Sender<Facts>>,
}

impl IUIAutomationFocusChangedEventHandler_Impl for FocusHandler_Impl {
    fn HandleFocusChangedEvent(&self, sender: Ref<'_, IUIAutomationElement>) -> windows::core::Result<()> {
        if let Some(element) = sender.as_ref() {
            // A element that went away mid-read is not an error worth reporting: it just reads as "not typing".
            let facts = read_facts(element).unwrap_or_default();
            let _ = self.facts.lock().unwrap().send(facts);
        }
        Ok(())
    }
}

fn read_facts(element: &IUIAutomationElement) -> Option<Facts> {
    unsafe {
        let control_type = element.CurrentControlType().ok()?.0;
        let enabled = element.CurrentIsEnabled().ok()?.as_bool();
        let has_keyboard_focus = element.CurrentHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false);
        let value_read_only = element
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .and_then(|p| p.CurrentIsReadOnly().ok())
            .map(|b| b.as_bool());
        let text_read_only = if control_type != UIA_EDIT && value_read_only != Some(false) {
            element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok()
                .and_then(|p| p.DocumentRange().ok())
                .and_then(|range| range.GetAttributeValue(UIA_IsReadOnlyAttributeId).ok())
                .and_then(|v| bool::try_from(&v).ok())
        } else {
            None
        };
        Some(Facts { control_type, enabled, has_keyboard_focus, value_read_only, text_read_only })
    }
}

pub struct TextFocus {
    stop: Arc<AtomicBool>,
    typing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TextFocus {
    /// Watches focus on its own thread (an MTA one) and calls `on_change` from it, only when the answer changes.
    /// It starts as "not typing", so a field that already has focus is reported once at the start.
    pub fn start(on_change: Box<dyn Fn(bool) + Send + Sync>) -> TextFocus {
        let stop = Arc::new(AtomicBool::new(false));
        let typing = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, typing) = (stop.clone(), typing.clone());
            std::thread::Builder::new()
                .name("text-focus".into())
                .spawn(move || run(stop, typing, on_change))
                .map_err(|e| eprintln!("lidlink-input: text focus thread: {e}"))
                .ok()
        };
        TextFocus { stop, typing, thread }
    }

    /// The last answer reported, for a phone that has just joined.
    pub fn current(&self) -> bool {
        self.typing.load(Ordering::SeqCst)
    }
}

impl Drop for TextFocus {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(stop: Arc<AtomicBool>, typing: Arc<AtomicBool>, on_change: Box<dyn Fn(bool) + Send + Sync>) {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        watch(&stop, &typing, &*on_change);
        if com {
            CoUninitialize();
        }
    }
}

unsafe fn watch(stop: &AtomicBool, typing: &AtomicBool, on_change: &(dyn Fn(bool) + Send + Sync)) {
    let Ok(automation) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) else {
        eprintln!("lidlink-input: UI Automation is not available");
        return;
    };
    let (send, facts) = mpsc::channel::<Facts>();
    let handler: IUIAutomationFocusChangedEventHandler = FocusHandler { facts: Mutex::new(send.clone()) }.into();
    if automation.AddFocusChangedEventHandler(None, &handler).is_err() {
        eprintln!("lidlink-input: focus events are not available");
        return;
    }
    if let Some(initial) = automation.GetFocusedElement().ok().and_then(|e| read_facts(&e)) {
        let _ = send.send(initial);
    }
    let mut changes = Changes { last: false };
    while !stop.load(Ordering::SeqCst) {
        let mut latest = match facts.recv_timeout(TICK) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Wait until focus has been still for a moment, but answer within a second even if it never is.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < until && !stop.load(Ordering::SeqCst) {
            match facts.recv_timeout(QUIET) {
                Ok(next) => latest = next,
                Err(_) => break,
            }
        }
        if let Some(now) = changes.observe(editable(&latest)) {
            typing.store(now, Ordering::SeqCst);
            on_change(now);
        }
    }
    let _ = automation.RemoveFocusChangedEventHandler(&handler);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(control_type: i32) -> Facts {
        Facts { control_type, enabled: true, has_keyboard_focus: true, ..Facts::default() }
    }

    #[test]
    fn edit_boxes_take_typing_unless_disabled_or_read_only() {
        assert!(editable(&facts(UIA_EDIT)));
        assert!(editable(&Facts { value_read_only: Some(false), ..facts(UIA_EDIT) }));
        assert!(!editable(&Facts { value_read_only: Some(true), ..facts(UIA_EDIT) }));
        assert!(!editable(&Facts { enabled: false, ..facts(UIA_EDIT) }));
        // Focus reported on an edit box before the window has keyboard focus still counts.
        assert!(editable(&Facts { has_keyboard_focus: false, ..facts(UIA_EDIT) }));
    }

    #[test]
    fn other_elements_need_keyboard_focus_and_a_writable_value_or_text() {
        let document = 50030;
        assert!(!editable(&facts(document)));
        assert!(editable(&Facts { value_read_only: Some(false), ..facts(document) }));
        assert!(editable(&Facts { text_read_only: Some(false), ..facts(document) }));
        assert!(!editable(&Facts { text_read_only: Some(true), value_read_only: Some(true), ..facts(document) }));
        assert!(!editable(&Facts { text_read_only: Some(false), has_keyboard_focus: false, ..facts(document) }));
        assert!(!editable(&Facts { text_read_only: Some(false), enabled: false, ..facts(document) }));
        // Unreadable element (it vanished mid-read).
        assert!(!editable(&Facts::default()));
    }

    #[test]
    fn only_changes_are_reported() {
        let mut changes = Changes { last: false };
        assert_eq!(changes.observe(false), None);
        assert_eq!(changes.observe(true), Some(true));
        assert_eq!(changes.observe(true), None);
        assert_eq!(changes.observe(false), Some(false));
        assert_eq!(changes.observe(false), None);
    }
}
