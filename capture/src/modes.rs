//! A display's sizes, and one set for as long as a phone watches it. The change is never saved (`CDS_FULLSCREEN`), so
//! Windows itself puts the PC's own size back if this process dies.

use std::collections::HashMap;
use std::mem::size_of;
use std::time::{Duration, Instant};

use lidlink_core::wire::Desktop;
use windows::{core::PCWSTR, Win32::Graphics::Gdi::*};

use crate::monitors::monitors;

/// A phone that dropped may be back in a moment: the size stays this long, so the PC's screen does not blink twice.
pub(crate) const GRACE: Duration = Duration::from_secs(10);
/// Smaller desktops do not fit Windows' own windows.
const LEAST: (u32, u32) = (1024, 600);
/// An adaptive desktop, for a phone held sideways too, keeps at least this much room at 100 % text size.
const ROOM: (f64, f64) = (1280.0, 720.0);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn blank() -> DEVMODEW {
    DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() }
}

fn read(device: &[u16], mode: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let mut found = blank();
    unsafe { EnumDisplaySettingsW(PCWSTR(device.as_ptr()), mode, &mut found) }.as_bool().then_some(found)
}

fn modes(device: &[u16]) -> Vec<DEVMODEW> {
    (0..).map_while(|i| read(device, ENUM_DISPLAY_SETTINGS_MODE(i))).filter(|m| m.dmBitsPerPel == 32).collect()
}

fn size(mode: &DEVMODEW) -> (u32, u32) {
    (mode.dmPelsWidth, mode.dmPelsHeight)
}

/// The sizes offered to the phone, widest first.
pub(crate) fn sizes(device: &str) -> Vec<[u32; 2]> {
    let mut list: Vec<[u32; 2]> =
        modes(&wide(device)).iter().map(size).filter(|s| s.0 >= LEAST.0 && s.1 >= LEAST.1).map(|s| [s.0, s.1]).collect();
    list.sort_unstable_by(|a, b| b.cmp(a));
    list.dedup();
    list
}

/// The size nearest a pane of `points` on a PC whose text is at `scale`: its shape counts most (black bars), then how large
/// things come out. The PC's own size always stands.
pub(crate) fn nearest(sizes: &[(u32, u32)], own: (u32, u32), points: (f64, f64), scale: f64) -> Option<(u32, u32)> {
    let want = (points.0 * scale, points.1 * scale);
    if !(want.0.is_finite() && want.1.is_finite() && want.0 >= 1.0 && want.1 >= 1.0) {
        return None;
    }
    let off = |s: &(u32, u32)| {
        let (w, h) = (s.0 as f64, s.1 as f64);
        3.0 * ((w / h) / (want.0 / want.1)).ln().abs() + (w / want.0).max(h / want.1).ln().abs()
    };
    let roomy = |s: &(u32, u32)| s.0 as f64 >= ROOM.0 * scale && s.1 as f64 >= ROOM.1 * scale;
    sizes.iter().copied().filter(roomy).chain([own]).min_by(|a, b| off(a).total_cmp(&off(b)))
}

struct Changed {
    device: Vec<u16>,
    /// The PC's own size and text scale, from before.
    own: (u32, u32),
    scale: f64,
    asked: Desktop,
    left: Option<Instant>,
}

#[derive(Default)]
pub struct DesktopSizes {
    windows: crate::apps::WindowSizes,
    changed: HashMap<u32, Changed>,
}

impl DesktopSizes {
    pub fn is_changed(&self) -> bool {
        !self.changed.is_empty() || self.windows.is_changed()
    }

    /// Makes the displays match `wanted`; true when a size changed.
    pub fn apply(&mut self, wanted: &HashMap<u32, Desktop>) -> bool {
        // An app on show by itself: its window takes the size.
        let mut any = self.windows.apply(wanted);
        let done: Vec<u32> = self
            .changed
            .iter_mut()
            .filter_map(|(&id, changed)| match wanted.get(&id) {
                Some(d) if d.width > 0.0 && d.height > 0.0 => {
                    changed.left = None;
                    None
                }
                Some(_) => Some(id),
                None => (changed.left.get_or_insert_with(Instant::now).elapsed() >= GRACE).then_some(id),
            })
            .collect();
        for id in done {
            any |= self.restore(id);
        }
        for (&id, desktop) in wanted {
            if id < lidlink_core::wire::APP_BASE && desktop.width > 0.0 && desktop.height > 0.0 && self.changed.get(&id).map(|c| c.asked) != Some(*desktop) {
                any |= self.set(id, *desktop);
            }
        }
        any
    }

    fn set(&mut self, id: u32, desktop: Desktop) -> bool {
        if !self.changed.contains_key(&id) {
            let Some(monitor) = monitors().into_iter().find(|m| m.id == id) else { return false };
            let device = wide(&monitor.device);
            let own = (monitor.rect.width as u32, monitor.rect.height as u32);
            self.changed.insert(id, Changed { device, own, scale: monitor.scale, asked: desktop, left: None });
        }
        let Some(changed) = self.changed.get_mut(&id) else { return false };
        changed.asked = desktop;
        let Some(now) = read(&changed.device, ENUM_CURRENT_SETTINGS) else { return false };
        let all = modes(&changed.device);
        let mut sizes: Vec<(u32, u32)> = all.iter().map(size).filter(|s| s.0 >= LEAST.0 && s.1 >= LEAST.1).collect();
        sizes.push(changed.own);
        let target = if desktop.exact {
            let exact = (desktop.width as u32, desktop.height as u32);
            sizes.contains(&exact).then_some(exact)
        } else {
            nearest(&sizes, changed.own, (desktop.width, desktop.height), changed.scale)
        };
        let Some(target) = target else { return false };
        if target == size(&now) {
            return false;
        }
        if target == changed.own {
            return reset(&changed.device);
        }
        // Its own refresh rate where that size has it, else the fastest.
        let rate = now.dmDisplayFrequency;
        let Some(mode) = all.iter().filter(|m| size(m) == target).max_by_key(|m| (m.dmDisplayFrequency == rate, m.dmDisplayFrequency)) else {
            return false;
        };
        let result = unsafe { ChangeDisplaySettingsExW(PCWSTR(changed.device.as_ptr()), Some(mode), None, CDS_FULLSCREEN, None) };
        eprintln!("desktop: {id} {}x{} at {} Hz: {}", target.0, target.1, mode.dmDisplayFrequency, result.0);
        result == DISP_CHANGE_SUCCESSFUL
    }

    fn restore(&mut self, id: u32) -> bool {
        self.changed.remove(&id).is_some_and(|changed| {
            read(&changed.device, ENUM_CURRENT_SETTINGS).is_some_and(|now| size(&now) != changed.own) && reset(&changed.device)
        })
    }

    pub fn restore_all(&mut self) {
        self.windows.restore_all();
        for id in self.changed.keys().copied().collect::<Vec<_>>() {
            self.restore(id);
        }
    }
}

impl Drop for DesktopSizes {
    fn drop(&mut self) {
        self.restore_all();
    }
}

/// Back to the size saved in Windows' settings.
fn reset(device: &[u16]) -> bool {
    let result = unsafe { ChangeDisplaySettingsExW(PCWSTR(device.as_ptr()), None, None, CDS_TYPE(0), None) };
    eprintln!("desktop: the PC's own size again: {}", result.0);
    result == DISP_CHANGE_SUCCESSFUL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_keeps_the_shape_then_the_size() {
        let usual = [(1024, 768), (1280, 720), (1280, 800), (1600, 900), (1920, 1080), (1920, 1200), (2560, 1440), (2560, 1600)];
        let own = (2560, 1440);
        assert_eq!(nearest(&usual, own, (1500.0, 844.0), 1.0), Some((1600, 900)));
        assert_eq!(nearest(&usual, own, (1180.0, 820.0), 1.0), Some((1280, 800)));
        assert_eq!(nearest(&usual, own, (1500.0, 937.0), 1.5), Some((2560, 1600)));
        assert_eq!(nearest(&usual, own, (0.0, 768.0), 1.0), None);
        assert_eq!(nearest(&usual, own, (f64::NAN, 768.0), 1.0), None);
        assert_eq!(nearest(&[], own, (1024.0, 768.0), 1.0), Some(own));
    }

    /// A phone held sideways: a desktop Windows' windows fit, never the widest but lowest one.
    #[test]
    fn a_small_screen_keeps_room() {
        let sizes = [(1024, 768), (1280, 600), (1280, 720), (1366, 768), (1600, 900), (1920, 1080), (2560, 1440)];
        assert_eq!(nearest(&sizes, (2560, 1440), (1560.0, 720.0), 1.0), Some((1280, 720)));
        assert_eq!(nearest(&sizes, (2560, 1440), (852.0, 393.0), 1.0), Some((1280, 720)));
        assert_eq!(nearest(&sizes, (2560, 1440), (1560.0, 720.0), 1.5), Some((1920, 1080)));
        assert_eq!(nearest(&sizes[..4], (1366, 768), (1560.0, 720.0), 2.0), Some((1366, 768)));
    }

    /// Changes this machine's real screen, so only CI runs it (`LIDLINK_DISPLAY_TEST=1`): a size is set and undone when
    /// asked, a phone that left keeps it for a moment, and a process that is killed leaves nothing changed.
    #[test]
    fn a_real_display_changes_and_comes_back() {
        let Ok(role) = std::env::var("LIDLINK_DISPLAY_TEST") else { return };
        crate::init_dpi_awareness();
        let main = || crate::displays().into_iter().find(|d| d.main).expect("a display");
        let now = || {
            let r = crate::display_bounds(main().id).unwrap();
            [r.width as u32, r.height as u32]
        };
        let (id, own) = (main().id, now());
        let modes = main().modes;
        std::eprintln!("own {own:?}, modes {modes:?}");
        let other = *modes.iter().find(|m| **m != own).expect("a second size");
        let ask = |s: [u32; 2]| HashMap::from([(id, Desktop { display: id, width: s[0] as f64, height: s[1] as f64, exact: true })]);
        let mut sizes = DesktopSizes::default();
        if role == "child" {
            assert!(sizes.apply(&ask(other)));
            println!("set");
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        assert!(sizes.apply(&ask(other)));
        assert_eq!(now(), other);
        assert!(!sizes.apply(&ask(other)), "asked again: nothing to do");
        assert!(!sizes.apply(&HashMap::new()), "left just now: kept");
        assert_eq!(now(), other);
        assert!(sizes.apply(&ask([0, 0])));
        assert_eq!(now(), own);
        assert!(!sizes.is_changed());

        assert!(sizes.apply(&ask(other)));
        drop(sizes);
        assert_eq!(now(), own, "quitting");

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "modes::tests::a_real_display_changes_and_comes_back", "--nocapture"])
            .env("LIDLINK_DISPLAY_TEST", "child")
            .spawn()
            .unwrap();
        let until = |want: [u32; 2]| (0..100).any(|_| now() == want || { std::thread::sleep(Duration::from_millis(100)); false });
        let set = until(other);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(set, "the child set it");
        assert!(until(own), "killed: Windows puts the size back");
    }
}
