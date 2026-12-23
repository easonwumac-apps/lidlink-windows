use std::mem::size_of;

use lidlink_core::{wire::Display, Rect};
use windows::{
    core::BOOL,
    Win32::{
        Devices::Display::*,
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::*,
        UI::{
            HiDpi::*,
            WindowsAndMessaging::MONITORINFOF_PRIMARY,
        },
    },
};

#[derive(Clone)]
pub(crate) struct Monitor {
    pub handle: isize,
    pub id: u32,
    pub device: String,
    pub rect: Rect,
    pub scale: f64,
    pub main: bool,
    pub name: String,
    pub built_in: Option<bool>,
}

/// FNV-1a 32-bit of the GDI device name, bit 31 cleared, never 0.
pub(crate) fn display_id(device: &str) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for byte in device.bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    hash &= 0x7fff_ffff;
    if hash == 0 {
        1
    } else {
        hash
    }
}

pub(crate) fn wide_to_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

struct PathInfo {
    device: String,
    friendly: String,
    built_in: bool,
}

fn display_paths() -> Vec<PathInfo> {
    let mut paths = Vec::new();
    unsafe {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) != windows::Win32::Foundation::WIN32_ERROR(0) {
            return paths;
        }
        let mut infos = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, infos.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None)
            != windows::Win32::Foundation::WIN32_ERROR(0)
        {
            return paths;
        }
        for path in &infos[..path_count as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                continue;
            }
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            };
            let friendly = if DisplayConfigGetDeviceInfo(&mut target.header) == 0 { wide_to_string(&target.monitorFriendlyDeviceName) } else { String::new() };
            let tech = path.targetInfo.outputTechnology;
            let built_in = tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS;
            paths.push(PathInfo { device: wide_to_string(&source.viewGdiDeviceName), friendly, built_in });
        }
    }
    paths
}

pub(crate) fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(monitor);
        BOOL(1)
    }

    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    let paths = display_paths();
    let mut found = Vec::new();
    for handle in handles {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            continue;
        }
        let device = wide_to_string(&info.szDevice);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let dpi = unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let scale = if dpi.is_ok() && dpi_x >= 48 { dpi_x as f64 / 96.0 } else { 1.0 };
        let r = info.monitorInfo.rcMonitor;
        let path = paths.iter().find(|p| p.device.eq_ignore_ascii_case(&device));
        let name = match path {
            Some(p) if !p.friendly.is_empty() => p.friendly.clone(),
            _ => device.trim_start_matches(r"\\.\").to_string(),
        };
        found.push(Monitor {
            handle: handle.0 as isize,
            id: display_id(&device),
            device,
            rect: Rect { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top },
            scale,
            main: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            name,
            built_in: path.and_then(|p| p.built_in.then_some(true)),
        });
    }
    found
}

pub fn init_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn displays() -> Vec<Display> {
    monitors()
        .into_iter()
        .map(|m| Display {
            id: m.id,
            name: m.name,
            width: m.rect.width as f64 / m.scale,
            height: m.rect.height as f64 / m.scale,
            scale: m.scale,
            x: m.rect.x as f64 / m.scale,
            y: m.rect.y as f64 / m.scale,
            main: m.main,
            built_in: m.built_in,
            modes: crate::modes::sizes(&m.device),
        })
        .collect()
}

/// A display's rectangle, or an app's window.
pub fn display_bounds(id: u32) -> Option<Rect> {
    if id >= lidlink_core::wire::APP_BASE {
        return crate::apps::place(id).map(|(rect, _)| rect);
    }
    monitors().into_iter().find(|m| m.id == id).map(|m| m.rect)
}

pub fn locate(x: i32, y: i32) -> Option<(u32, f32, f32)> {
    monitors().into_iter().find_map(|m| {
        let r = m.rect;
        (x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
            .then(|| (m.id, (x - r.x) as f32 / r.width as f32, (y - r.y) as f32 / r.height as f32))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_stable_and_below_limit() {
        let id = display_id(r"\\.\DISPLAY1");
        assert_eq!(id, display_id(r"\\.\DISPLAY1"));
        assert!(id != 0 && id < 0x8000_0000);
        assert_ne!(id, display_id(r"\\.\DISPLAY2"));
    }
}
