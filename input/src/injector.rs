use crate::keys::{self, Key};
use lidlink_core::wire::{Button, Gesture, InputEvent, Stroke};
use lidlink_core::Rect;
use std::collections::HashMap;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_DOWN, POINTER_FLAG_FIRSTBUTTON, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_NEW,
    POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_PEN_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, PT_PEN, PEN_MASK_PRESSURE, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// Mac pixel-scroll points that make one wheel notch.
const POINTS_PER_NOTCH: f32 = 40.0;
const WHEEL_DELTA: f32 = 120.0;
const WHEEL_PER_POINT: f32 = WHEEL_DELTA / POINTS_PER_NOTCH;
/// Wheel units for a magnify amount of 1.0 (a doubling): one notch of Ctrl + wheel is about 10% in most apps.
const ZOOM_WHEEL_PER_UNIT: f32 = WHEEL_DELTA * 10.0;
/// Between characters, and after a key: Windows 11's Notepad reads the character and Ctrl late, so keys sent in one burst
/// came out wrong ("123" as "333", Ctrl+A as "a"; windows11, 2026-12-23, where 5 ms was enough).
const KEY_PAUSE: std::time::Duration = std::time::Duration::from_millis(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseAction {
    Move,
    Down(Button),
    Up(Button),
    Wheel(i32),
    HWheel(i32),
}

/// One event for SendInput, kept apart from the Win32 structs so the logic can be tested without injecting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Key { key: Key, down: bool },
    Unicode { unit: u16, down: bool },
    /// `at`: normalized 0..=65535 over the virtual desktop.
    Mouse { at: Option<(i32, i32)>, action: MouseAction },
}

pub(crate) fn to_input(op: &Op) -> INPUT {
    match *op {
        Op::Key { key, down } => {
            let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
            let (vk, scan) = match key {
                Key::Scan(code) => {
                    flags |= KEYEVENTF_SCANCODE;
                    if code & 0xFF00 == 0xE000 {
                        flags |= KEYEVENTF_EXTENDEDKEY;
                    }
                    (0, code & 0xFF)
                }
                Key::Vk(vk) => {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                    (vk, 0)
                }
            };
            keyboard(VIRTUAL_KEY(vk), scan, flags)
        }
        Op::Unicode { unit, down } => {
            let flags = KEYEVENTF_UNICODE | if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
            keyboard(VIRTUAL_KEY(0), unit, flags)
        }
        Op::Mouse { at, action } => {
            let mut flags = MOUSE_EVENT_FLAGS(0);
            let (mut dx, mut dy, mut data) = (0, 0, 0i32);
            if let Some((x, y)) = at {
                flags |= MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
                dx = x;
                dy = y;
            }
            flags |= match action {
                MouseAction::Move => MOUSE_EVENT_FLAGS(0),
                MouseAction::Down(Button::Left) => MOUSEEVENTF_LEFTDOWN,
                MouseAction::Up(Button::Left) => MOUSEEVENTF_LEFTUP,
                MouseAction::Down(Button::Right) => MOUSEEVENTF_RIGHTDOWN,
                MouseAction::Up(Button::Right) => MOUSEEVENTF_RIGHTUP,
                MouseAction::Down(Button::Middle) => MOUSEEVENTF_MIDDLEDOWN,
                MouseAction::Up(Button::Middle) => MOUSEEVENTF_MIDDLEUP,
                MouseAction::Wheel(n) => {
                    data = n;
                    MOUSEEVENTF_WHEEL
                }
                MouseAction::HWheel(n) => {
                    data = n;
                    MOUSEEVENTF_HWHEEL
                }
            };
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
            }
        }
    }
}

fn keyboard(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(ops: &[Op]) {
    if ops.is_empty() {
        return;
    }
    let inputs: Vec<INPUT> = ops.iter().map(to_input).collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// A pointer move of no distance: restarts the idle time Windows counts for the screen saver and the automatic lock.
pub fn nudge() {
    let still = MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 };
    let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: still } };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

/// How long since anyone used this session's mouse or keyboard, a phone included.
pub fn idle() -> std::time::Duration {
    let mut last = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let known = unsafe { GetLastInputInfo(&mut last) }.as_bool();
    // Both are the low 32 bits of the uptime, which wrap after 49 days.
    let idle = if known { unsafe { GetTickCount() }.wrapping_sub(last.dwTime) } else { 0 };
    std::time::Duration::from_millis(idle.into())
}

/// Makes this thread's coordinates physical pixels until dropped, whatever the process's DPI awareness.
pub(crate) struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    pub(crate) fn enter() -> PhysicalPixels {
        PhysicalPixels(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

fn virtual_screen() -> Rect {
    let _physical = PhysicalPixels::enter();
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// A share (0..1) of a display to a virtual-desktop pixel; 1.0 is the display's last pixel.
pub(crate) fn pixel(rect: Rect, x: f32, y: f32) -> (i32, i32) {
    let at = |origin: i32, size: i32, share: f32| origin + (share.clamp(0.0, 1.0) * (size.max(1) - 1) as f32).round() as i32;
    (at(rect.x, rect.width, x), at(rect.y, rect.height, y))
}

/// A virtual-desktop pixel to SendInput's 0..=65535 range, aimed at the pixel's middle.
pub(crate) fn normalize(screen: Rect, (px, py): (i32, i32)) -> (i32, i32) {
    let at = |p: i32, origin: i32, size: i32| {
        let size = size.max(1) as i64;
        let local = (p - origin).clamp(0, size as i32 - 1) as i64;
        (((2 * local + 1) * 32768) / size) as i32
    };
    (at(px, screen.x, screen.width), at(py, screen.y, screen.height))
}

enum PenMode {
    Untried,
    Device(PenDevice),
    Mouse,
}

struct PenDevice(HSYNTHETICPOINTERDEVICE);

// The handle is only used from the thread that owns the injector.
unsafe impl Send for PenDevice {}

impl Drop for PenDevice {
    fn drop(&mut self) {
        unsafe { DestroySyntheticPointerDevice(self.0) };
    }
}

pub struct Injector {
    bounds: Box<dyn Fn(u32) -> Option<Rect> + Send>,
    screen: Box<dyn Fn() -> Rect + Send>,
    buttons: Vec<Button>,
    held: Vec<Key>,
    /// Modifiers pressed on behalf of a key that arrived with modifier bits, by the key's Mac code.
    synthesized: HashMap<u16, Vec<Key>>,
    scroll_y: f32,
    scroll_x: f32,
    zoom: f32,
    pen: PenMode,
    pen_down: Option<(i32, i32)>,
}

impl Injector {
    /// `bounds`: a display id to its virtual-desktop rectangle in physical pixels (None: unknown display).
    pub fn new(bounds: Box<dyn Fn(u32) -> Option<Rect> + Send>) -> Injector {
        Self::with_screen(bounds, Box::new(virtual_screen))
    }

    pub(crate) fn with_screen(bounds: Box<dyn Fn(u32) -> Option<Rect> + Send>, screen: Box<dyn Fn() -> Rect + Send>) -> Injector {
        Injector {
            bounds,
            screen,
            buttons: Vec::new(),
            held: Vec::new(),
            synthesized: HashMap::new(),
            scroll_y: 0.0,
            scroll_x: 0.0,
            zoom: 0.0,
            pen: PenMode::Untried,
            pen_down: None,
        }
    }

    pub fn handle(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Text(text) => {
                for character in text_batches(text) {
                    send(&character);
                    std::thread::sleep(KEY_PAUSE);
                }
            }
            InputEvent::Pen { display, x, y, pressure, tilt_x, tilt_y, stroke } => {
                self.pen_event(*display, *x, *y, *pressure, *tilt_x, *tilt_y, *stroke)
            }
            InputEvent::Key { .. } => {
                send(&self.build(event));
                std::thread::sleep(KEY_PAUSE);
            }
            _ => send(&self.build(event)),
        }
    }

    /// Let go of every key and button this injector holds (a dropped link must never leave Ctrl or a drag held).
    pub fn release_all(&mut self) {
        if let Some(at) = self.pen_down.take() {
            if let PenMode::Device(device) = &self.pen {
                let info = pen_info(at, 0.0, 0.0, 0.0, Stroke::Up);
                unsafe {
                    let _ = InjectSyntheticPointerInput(device.0, &[info]);
                }
            }
        }
        send(&self.release_ops());
    }

    pub(crate) fn release_ops(&mut self) -> Vec<Op> {
        let mut ops: Vec<Op> = self.buttons.drain(..).rev().map(|b| Op::Mouse { at: None, action: MouseAction::Up(b) }).collect();
        ops.extend(self.held.drain(..).rev().map(|key| Op::Key { key, down: false }));
        self.synthesized.clear();
        ops
    }

    fn position(&self, display: u32, x: f32, y: f32) -> Option<(i32, i32)> {
        (self.bounds)(display).map(|rect| pixel(rect, x, y))
    }

    pub(crate) fn build(&mut self, event: &InputEvent) -> Vec<Op> {
        match *event {
            InputEvent::Move { display, x, y } => match self.position(display, x, y) {
                Some(p) => vec![self.mouse(Some(p), MouseAction::Move)],
                None => vec![],
            },
            // Windows works out double clicks from the timing and position of the downs, so `clicks` is not needed.
            InputEvent::Button { display, x, y, button, down, .. } => {
                let at = self.position(display, x, y);
                if down {
                    let Some(p) = at else { return vec![] };
                    if !self.buttons.contains(&button) {
                        self.buttons.push(button);
                    }
                    vec![self.mouse(Some(p), MouseAction::Down(button))]
                } else {
                    // An up must never be lost, even when the display is gone.
                    self.buttons.retain(|b| *b != button);
                    vec![self.mouse(at, MouseAction::Up(button))]
                }
            }
            InputEvent::Scroll { dx, dy, .. } => {
                let mut ops = Vec::new();
                // Mac: positive dy scrolls up and positive dx scrolls left; Windows: positive wheel is up, positive hwheel is right.
                let v = take_whole(&mut self.scroll_y, dy * WHEEL_PER_POINT);
                let h = take_whole(&mut self.scroll_x, -dx * WHEEL_PER_POINT);
                if v != 0 {
                    ops.push(self.mouse(None, MouseAction::Wheel(v)));
                }
                if h != 0 {
                    ops.push(self.mouse(None, MouseAction::HWheel(h)));
                }
                ops
            }
            InputEvent::Key { code, down, modifiers } => self.key(code, down, modifiers),
            InputEvent::Text(ref text) => text_batches(text).into_iter().flatten().collect(),
            InputEvent::Gesture { kind: Gesture::Magnify, amount, .. } => {
                let n = take_whole(&mut self.zoom, amount * ZOOM_WHEEL_PER_UNIT);
                if n == 0 {
                    return vec![];
                }
                let wheel = self.mouse(None, MouseAction::Wheel(n));
                if self.ctrl_held() {
                    vec![wheel]
                } else {
                    vec![Op::Key { key: keys::CTRL_L, down: true }, wheel, Op::Key { key: keys::CTRL_L, down: false }]
                }
            }
            InputEvent::Gesture { .. } => vec![],
            InputEvent::Pen { display, x, y, stroke, .. } => self.pen_as_mouse(display, x, y, stroke),
        }
    }

    fn mouse(&self, at: Option<(i32, i32)>, action: MouseAction) -> Op {
        let screen = (self.screen)();
        Op::Mouse { at: at.map(|p| normalize(screen, p)), action }
    }

    fn ctrl_held(&self) -> bool {
        self.held.iter().any(|k| *k == keys::CTRL_L || *k == keys::CTRL_R)
    }

    fn modifier_held(&self, family: &[Key; 2]) -> bool {
        self.held.iter().any(|k| family.contains(k))
    }

    fn key(&mut self, code: u16, down: bool, mods: u32) -> Vec<Op> {
        let key = if code >= 0x400 { keys::media_key(code - 0x400) } else { keys::mac_key(code) };
        let Some(key) = key else { return vec![] };
        let mut ops = Vec::new();
        let plain = code >= 0x400 || keys::is_modifier_code(code);
        if down {
            let repeat = self.held.contains(&key);
            if repeat && keys::is_modifier_code(code) {
                return ops;
            }
            if !plain && !repeat {
                let mut synthesized = Vec::new();
                for (bit, family) in keys::MODIFIER_FAMILIES {
                    if mods & bit != 0 && !self.modifier_held(&family) {
                        ops.push(Op::Key { key: family[0], down: true });
                        self.held.push(family[0]);
                        synthesized.push(family[0]);
                    }
                }
                if !synthesized.is_empty() {
                    self.synthesized.insert(code, synthesized);
                }
            }
            ops.push(Op::Key { key, down: true });
            if !repeat {
                self.held.push(key);
            }
        } else {
            if let Some(i) = self.held.iter().position(|k| *k == key) {
                self.held.remove(i);
                ops.push(Op::Key { key, down: false });
            }
            for k in self.synthesized.remove(&code).unwrap_or_default().into_iter().rev() {
                if let Some(i) = self.held.iter().position(|h| *h == k) {
                    self.held.remove(i);
                    ops.push(Op::Key { key: k, down: false });
                }
            }
        }
        ops
    }

    fn pen_as_mouse(&mut self, display: u32, x: f32, y: f32, stroke: Stroke) -> Vec<Op> {
        let (button, action) = match stroke {
            Stroke::Down => (Button::Left, MouseAction::Down(Button::Left)),
            Stroke::Drag => return self.build(&InputEvent::Move { display, x, y }),
            Stroke::Up => (Button::Left, MouseAction::Up(Button::Left)),
        };
        let button_event = InputEvent::Button { display, x, y, button, down: matches!(action, MouseAction::Down(_)), clicks: 1 };
        self.build(&button_event)
    }

    #[allow(clippy::too_many_arguments)]
    fn pen_event(&mut self, display: u32, x: f32, y: f32, pressure: f32, tilt_x: f32, tilt_y: f32, stroke: Stroke) {
        if matches!(self.pen, PenMode::Untried) {
            self.pen = match create_pen() {
                Some(device) => PenMode::Device(device),
                None => PenMode::Mouse,
            };
        }
        if let PenMode::Device(device) = &self.pen {
            let Some(at) = self.position(display, x, y) else { return };
            let info = pen_info(at, pressure, tilt_x, tilt_y, stroke);
            let injected = {
                let _physical = PhysicalPixels::enter();
                unsafe { InjectSyntheticPointerInput(device.0, &[info]) }.is_ok()
            };
            if injected {
                self.pen_down = (stroke != Stroke::Up).then_some(at);
                return;
            }
            if stroke != Stroke::Down {
                if stroke == Stroke::Up {
                    self.pen_down = None;
                }
                return;
            }
            // Injection refused at the start of a stroke: use mouse events from now on.
            self.pen = PenMode::Mouse;
        }
        let ops = self.pen_as_mouse(display, x, y, stroke);
        send(&ops);
    }
}

/// Adds `amount` to the carried remainder and returns the whole part, keeping the rest for the next event.
fn take_whole(carry: &mut f32, amount: f32) -> i32 {
    let total = *carry + amount;
    let whole = total.trunc();
    *carry = total - whole;
    whole as i32
}

fn create_pen() -> Option<PenDevice> {
    unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }.ok().map(PenDevice)
}

pub(crate) fn pen_info(at: (i32, i32), pressure: f32, tilt_x: f32, tilt_y: f32, stroke: Stroke) -> POINTER_TYPE_INFO {
    let flags: POINTER_FLAGS = match stroke {
        Stroke::Down => POINTER_FLAG_NEW | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_FIRSTBUTTON | POINTER_FLAG_DOWN,
        Stroke::Drag => POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_FIRSTBUTTON | POINTER_FLAG_UPDATE,
        Stroke::Up => POINTER_FLAG_UP,
    };
    let mut pen = POINTER_PEN_INFO::default();
    pen.pointerInfo.pointerType = PT_PEN;
    pen.pointerInfo.pointerId = 0;
    pen.pointerInfo.pointerFlags = flags;
    pen.pointerInfo.ptPixelLocation = POINT { x: at.0, y: at.1 };
    pen.pointerInfo.historyCount = 1;
    pen.penMask = PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
    pen.pressure = if stroke == Stroke::Up { 0 } else { (pressure.clamp(0.0, 1.0) * 1024.0).round() as u32 };
    pen.tiltX = (tilt_x.clamp(-1.0, 1.0) * 90.0).round() as i32;
    pen.tiltY = (tilt_y.clamp(-1.0, 1.0) * 90.0).round() as i32;
    POINTER_TYPE_INFO { r#type: PT_PEN, Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen } }
}

/// Key events for the text, a character at a time (a surrogate pair stays together).
pub(crate) fn text_batches(text: &str) -> Vec<Vec<Op>> {
    let mut batches: Vec<Vec<Op>> = Vec::new();
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        if ch == '\r' {
            continue;
        }
        let mut batch = Vec::new();
        if ch == '\n' {
            // A bare Unicode 0x0A is ignored by most controls; Return types a line break.
            batch.push(Op::Key { key: Key::Scan(0x1C), down: true });
            batch.push(Op::Key { key: Key::Scan(0x1C), down: false });
        } else {
            for &unit in encoded.iter() {
                batch.push(Op::Unicode { unit, down: true });
                batch.push(Op::Unicode { unit, down: false });
            }
        }
        batches.push(batch);
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;
    use lidlink_core::wire::modifiers;

    const SCREEN: Rect = Rect { x: -1920, y: 0, width: 3840, height: 1080 };

    fn injector() -> Injector {
        let bounds = |id: u32| match id {
            1 => Some(Rect { x: 0, y: 0, width: 1920, height: 1080 }),
            2 => Some(Rect { x: -1920, y: 0, width: 1920, height: 1080 }),
            _ => None,
        };
        Injector::with_screen(Box::new(bounds), Box::new(|| SCREEN))
    }

    fn key(code: u16, down: bool, modifiers: u32) -> InputEvent {
        InputEvent::Key { code, down, modifiers }
    }

    fn k(key: Key, down: bool) -> Op {
        Op::Key { key, down }
    }

    /// What Windows does with a normalized coordinate: the pixel it lands on.
    fn landing(normalized: i32, origin: i32, size: i32) -> i32 {
        origin + (normalized as i64 * size as i64 / 65536) as i32
    }

    /// Needs a desktop that takes input: set LIDLINK_DISPLAY_TEST, as on the build machine.
    #[test]
    fn a_nudge_restarts_the_idle_time_and_leaves_the_pointer() {
        if std::env::var_os("LIDLINK_DISPLAY_TEST").is_none() {
            return;
        }
        let pointer = || {
            let mut at = POINT::default();
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut at) }.unwrap();
            (at.x, at.y)
        };
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let (before, at) = (idle(), pointer());
        nudge();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while idle() >= before && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        eprintln!("idle {before:?} -> {:?}", idle());
        assert!(before >= std::time::Duration::from_secs(1) && idle() < before);
        assert_eq!(pointer(), at);
    }

    #[test]
    fn secondary_monitor_at_negative_coordinates() {
        let mut inj = injector();
        for (share, expected) in [(0.0, -1920), (0.5, -960), (1.0, -1)] {
            let ops = inj.build(&InputEvent::Move { display: 2, x: share, y: 0.5 });
            let Op::Mouse { at: Some((x, y)), action: MouseAction::Move } = ops[0] else { panic!("{ops:?}") };
            assert_eq!(landing(x, SCREEN.x, SCREEN.width), expected);
            assert_eq!(landing(y, SCREEN.y, SCREEN.height), 540);
        }
        let ops = inj.build(&InputEvent::Move { display: 1, x: 1.0, y: 1.0 });
        let Op::Mouse { at: Some((x, y)), .. } = ops[0] else { panic!() };
        assert_eq!((landing(x, SCREEN.x, SCREEN.width), landing(y, SCREEN.y, SCREEN.height)), (1919, 1079));
        assert!(inj.build(&InputEvent::Move { display: 9, x: 0.5, y: 0.5 }).is_empty());
    }

    #[test]
    fn button_down_needs_a_display_but_up_always_goes_out() {
        let mut inj = injector();
        let down = |display| InputEvent::Button { display, x: 0.5, y: 0.5, button: Button::Left, down: true, clicks: 1 };
        assert!(inj.build(&down(9)).is_empty());
        assert!(inj.release_ops().is_empty());
        assert_eq!(inj.build(&down(1)).len(), 1);
        let up = InputEvent::Button { display: 9, x: 0.5, y: 0.5, button: Button::Left, down: false, clicks: 1 };
        assert_eq!(inj.build(&up), vec![Op::Mouse { at: None, action: MouseAction::Up(Button::Left) }]);
        assert!(inj.release_ops().is_empty());
    }

    #[test]
    fn command_c_sent_as_one_key_wraps_ctrl_around_it() {
        let mut inj = injector();
        assert_eq!(inj.build(&key(0x08, true, modifiers::COMMAND)), vec![k(keys::CTRL_L, true), k(Key::Scan(0x2E), true)]);
        assert_eq!(inj.build(&key(0x08, false, 0)), vec![k(Key::Scan(0x2E), false), k(keys::CTRL_L, false)]);
        assert!(inj.release_ops().is_empty());
    }

    #[test]
    fn modifier_mapping_and_order() {
        let mut inj = injector();
        let all = modifiers::COMMAND | modifiers::CONTROL | modifiers::OPTION | modifiers::SHIFT | modifiers::FUNCTION | modifiers::CAPS_LOCK;
        let down = inj.build(&key(0x00, true, all));
        assert_eq!(down, vec![k(keys::CTRL_L, true), k(keys::WIN_L, true), k(keys::ALT_L, true), k(keys::SHIFT_L, true), k(Key::Scan(0x1E), true)]);
        let up = inj.build(&key(0x00, false, 0));
        assert_eq!(up, vec![k(Key::Scan(0x1E), false), k(keys::SHIFT_L, false), k(keys::ALT_L, false), k(keys::WIN_L, false), k(keys::CTRL_L, false)]);
    }

    #[test]
    fn real_modifier_key_is_not_synthesized_again_and_stays_held() {
        let mut inj = injector();
        assert_eq!(inj.build(&key(0x37, true, modifiers::COMMAND)), vec![k(keys::CTRL_L, true)]);
        assert_eq!(inj.build(&key(0x37, true, modifiers::COMMAND)), vec![]);
        assert_eq!(inj.build(&key(0x08, true, modifiers::COMMAND)), vec![k(Key::Scan(0x2E), true)]);
        assert_eq!(inj.build(&key(0x08, true, modifiers::COMMAND)), vec![k(Key::Scan(0x2E), true)]);
        assert_eq!(inj.build(&key(0x08, false, modifiers::COMMAND)), vec![k(Key::Scan(0x2E), false)]);
        assert_eq!(inj.build(&key(0x08, false, 0)), vec![]);
        assert_eq!(inj.build(&key(0x37, false, 0)), vec![k(keys::CTRL_L, false)]);
        assert_eq!(inj.build(&key(0x3F, true, 0)), vec![]);
    }

    #[test]
    fn release_all_lets_go_of_ctrl_and_the_left_button() {
        let mut inj = injector();
        inj.build(&key(0x37, true, 0));
        inj.build(&InputEvent::Button { display: 1, x: 0.1, y: 0.1, button: Button::Left, down: true, clicks: 1 });
        inj.build(&key(0x06, true, modifiers::SHIFT));
        let ops = inj.release_ops();
        assert_eq!(
            ops,
            vec![
                Op::Mouse { at: None, action: MouseAction::Up(Button::Left) },
                k(Key::Scan(0x2C), false),
                k(keys::SHIFT_L, false),
                k(keys::CTRL_L, false),
            ]
        );
        assert!(inj.release_ops().is_empty());
    }

    #[test]
    fn caps_lock_is_pressed_as_a_real_key_without_synthesis() {
        let mut inj = injector();
        assert_eq!(inj.build(&key(0x39, true, modifiers::SHIFT | modifiers::COMMAND)), vec![k(Key::Scan(0x3A), true)]);
        assert_eq!(inj.build(&key(0x39, false, 0)), vec![k(Key::Scan(0x3A), false)]);
    }

    #[test]
    fn media_keys() {
        let mut inj = injector();
        assert_eq!(inj.build(&key(0x410, true, 0)), vec![k(Key::Vk(VK_MEDIA_PLAY_PAUSE.0), true)]);
        assert_eq!(inj.build(&key(0x410, false, 0)), vec![k(Key::Vk(VK_MEDIA_PLAY_PAUSE.0), false)]);
        assert_eq!(inj.build(&key(0x400, true, 0)), vec![k(Key::Vk(VK_VOLUME_UP.0), true)]);
        assert!(inj.build(&key(0x402, true, 0)).is_empty());
    }

    #[test]
    fn scroll_accumulates_and_flips_horizontal_sign() {
        let mut inj = injector();
        let wheel = |n| Op::Mouse { at: None, action: MouseAction::Wheel(n) };
        let hwheel = |n| Op::Mouse { at: None, action: MouseAction::HWheel(n) };
        assert_eq!(inj.build(&InputEvent::Scroll { dx: 0.0, dy: 40.0, phase: 2 }), vec![wheel(120)]);
        assert_eq!(inj.build(&InputEvent::Scroll { dx: 0.0, dy: -10.0, phase: 2 }), vec![wheel(-30)]);
        assert_eq!(inj.build(&InputEvent::Scroll { dx: 40.0, dy: 0.0, phase: 2 }), vec![hwheel(-120)]);
        let mut sent = 0;
        for _ in 0..10 {
            for op in inj.build(&InputEvent::Scroll { dx: 0.0, dy: 0.1, phase: 2 }) {
                let Op::Mouse { action: MouseAction::Wheel(n), .. } = op else { panic!() };
                sent += n;
            }
        }
        assert_eq!(sent, 3);
    }

    #[test]
    fn magnify_is_ctrl_wheel_unless_ctrl_is_already_down() {
        let mut inj = injector();
        let wheel = |n| Op::Mouse { at: None, action: MouseAction::Wheel(n) };
        let pinch = |amount| InputEvent::Gesture { kind: Gesture::Magnify, amount, phase: 2 };
        assert!(injector().build(&pinch(0.0004)).is_empty());
        assert_eq!(inj.build(&pinch(0.1)), vec![k(keys::CTRL_L, true), wheel(120), k(keys::CTRL_L, false)]);
        assert_eq!(inj.build(&pinch(-0.05)), vec![k(keys::CTRL_L, true), wheel(-60), k(keys::CTRL_L, false)]);
        inj.build(&key(0x37, true, 0));
        assert_eq!(inj.build(&pinch(0.1)), vec![wheel(120)]);
        assert!(inj.build(&InputEvent::Gesture { kind: Gesture::Rotate, amount: 30.0, phase: 2 }).is_empty());
        assert!(inj.build(&InputEvent::Gesture { kind: Gesture::SmartZoom, amount: 0.0, phase: 0 }).is_empty());
    }

    #[test]
    fn text_goes_a_character_at_a_time_with_surrogate_pairs_together() {
        let batches = text_batches("a\u{1F600}");
        assert_eq!(batches.len(), 2);
        let units: Vec<(u16, bool)> = batches.iter().flatten().map(|op| match op { Op::Unicode { unit, down } => (*unit, *down), _ => panic!() }).collect();
        assert_eq!(units, vec![(0x61, true), (0x61, false), (0xD83D, true), (0xD83D, false), (0xDE00, true), (0xDE00, false)]);
        assert_eq!(text_batches("x\r\ny")[1][0], k(Key::Scan(0x1C), true));
    }

    #[test]
    fn pen_is_a_left_button_drag_when_there_is_no_pen_device() {
        let mut inj = injector();
        let pen = |stroke| InputEvent::Pen { display: 1, x: 0.5, y: 0.5, pressure: 0.5, tilt_x: 0.0, tilt_y: 0.0, stroke };
        assert!(matches!(inj.build(&pen(Stroke::Down))[..], [Op::Mouse { action: MouseAction::Down(Button::Left), .. }]));
        assert!(matches!(inj.build(&pen(Stroke::Drag))[..], [Op::Mouse { action: MouseAction::Move, .. }]));
        assert!(matches!(inj.build(&pen(Stroke::Up))[..], [Op::Mouse { action: MouseAction::Up(Button::Left), .. }]));
        assert!(inj.release_ops().is_empty());
    }

    #[test]
    fn pen_info_scales_pressure_and_tilt() {
        let info = pen_info((10, 20), 0.5, -1.0, 0.5, Stroke::Down);
        let pen = unsafe { info.Anonymous.penInfo };
        assert_eq!((pen.pressure, pen.tiltX, pen.tiltY), (512, -90, 45));
        assert_eq!((pen.pointerInfo.ptPixelLocation.x, pen.pointerInfo.ptPixelLocation.y), (10, 20));
        assert!(pen.pointerInfo.pointerFlags.contains(POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT));
        let up = unsafe { pen_info((10, 20), 0.5, 0.0, 0.0, Stroke::Up).Anonymous.penInfo };
        assert_eq!(up.pressure, 0);
        assert_eq!(up.pointerInfo.pointerFlags, POINTER_FLAG_UP);
    }

    #[test]
    fn input_structs_carry_scan_codes_and_absolute_flags() {
        let arrow = to_input(&k(Key::Scan(0xE04B), true));
        let ki = unsafe { arrow.Anonymous.ki };
        assert_eq!((ki.wVk.0, ki.wScan), (0, 0x4B));
        assert_eq!(ki.dwFlags, KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY);
        let plain = unsafe { to_input(&k(Key::Scan(0x1E), false)).Anonymous.ki };
        assert_eq!(plain.dwFlags, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP);
        let unicode = unsafe { to_input(&Op::Unicode { unit: 0xD83D, down: false }).Anonymous.ki };
        assert_eq!((unicode.wScan, unicode.dwFlags), (0xD83D, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        let mouse = unsafe { to_input(&Op::Mouse { at: Some((5, 6)), action: MouseAction::Down(Button::Right) }).Anonymous.mi };
        assert_eq!((mouse.dx, mouse.dy), (5, 6));
        assert_eq!(mouse.dwFlags, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_RIGHTDOWN);
        let wheel = unsafe { to_input(&Op::Mouse { at: None, action: MouseAction::Wheel(-30) }).Anonymous.mi };
        assert_eq!((wheel.mouseData as i32, wheel.dwFlags), (-30, MOUSEEVENTF_WHEEL));
    }
}
