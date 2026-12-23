//! The part of a screen an app's window covers, through Windows.Graphics.Capture: a screen can be duplicated only once,
//! and the whole desktop may be on show beside the app. Also the whole screen, for the second phone watching it.

use std::sync::{mpsc, Mutex, Once};
use std::time::{Duration, Instant};

use lidlink_core::Rect;
use windows::{
    core::{factory, IInspectable, Interface},
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Graphics::{
            Direct3D11::*,
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
};

use crate::{
    apps,
    monitors::{monitors, Monitor},
};

/// Where the app's window, or the screen itself, is now.
fn place(id: u32) -> Option<(Rect, Monitor)> {
    if id >= lidlink_core::wire::APP_BASE {
        return apps::place(id);
    }
    monitors().into_iter().find(|m| m.id == id).map(|m| (m.rect, m))
}

pub(crate) struct Region {
    id: u32,
    monitor: Monitor,
    pub rect: Rect,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived: mpsc::Receiver<()>,
    looked: Instant,
}

/// Windows 11 draws a border around what is captured unless asked not to.
fn no_border(session: &GraphicsCaptureSession) {
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        if let Ok(asked) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) {
            let _ = asked.get();
        }
    });
    let _ = session.SetIsBorderRequired(false);
}

impl Region {
    pub fn open(id: u32, device: &ID3D11Device) -> Result<Region, String> {
        let (rect, monitor) = place(id).ok_or("nothing of it on screen")?;
        let e = |e: windows::core::Error| format!("app capture: {e}");
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(e)?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(HMONITOR(monitor.handle as *mut _)).map_err(e)?;
            let dxgi: IDXGIDevice = device.cast().map_err(e)?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).and_then(|d| d.cast()).map_err(e)?;
            let size = SizeInt32 { Width: monitor.rect.width, Height: monitor.rect.height };
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size).map_err(e)?;
            let (tell, arrived) = mpsc::sync_channel(1);
            let tell = Mutex::new(tell);
            pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let _ = tell.lock().unwrap_or_else(|e| e.into_inner()).try_send(());
                Ok(())
            }))
            .map_err(e)?;
            let session = pool.CreateCaptureSession(&item).map_err(e)?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            no_border(&session);
            session.StartCapture().map_err(e)?;
            Ok(Region { id, monitor, rect, pool, session, arrived, looked: Instant::now() })
        }
    }

    /// Copies the newest image of the window into `latest`, if one came within `timeout_ms`. An error when the
    /// window went, changed size or moved to another screen: everything is made anew for it.
    pub fn acquire(&mut self, timeout_ms: u32, context: &ID3D11DeviceContext, latest: &ID3D11Texture2D) -> Result<bool, String> {
        let _ = self.arrived.recv_timeout(Duration::from_millis(timeout_ms as u64));
        let mut newest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        // Looked at with each image, so a window being dragged stays in place, and now and then without one.
        if newest.is_some() || self.looked.elapsed() > Duration::from_millis(250) {
            self.looked = Instant::now();
            let (rect, monitor) = place(self.id).ok_or("the app's window is gone")?;
            if monitor.handle != self.monitor.handle || monitor.rect != self.monitor.rect || (rect.width, rect.height) != (self.rect.width, self.rect.height) {
                return Err("the app's window changed".into());
            }
            self.rect = rect;
        }
        let Some(frame) = newest else { return Ok(false) };
        let e = |e: windows::core::Error| format!("app capture: {e}");
        let size = frame.ContentSize().map_err(e)?;
        let (left, top) = ((self.rect.x - self.monitor.rect.x) as u32, (self.rect.y - self.monitor.rect.y) as u32);
        let part = D3D11_BOX { left, top, front: 0, right: left + self.rect.width as u32, bottom: top + self.rect.height as u32, back: 1 };
        if part.right > size.Width as u32 || part.bottom > size.Height as u32 {
            return Err("the screen changed".into());
        }
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface().and_then(|s| s.cast()).map_err(e)?;
            let texture: ID3D11Texture2D = access.GetInterface().map_err(e)?;
            context.CopySubresourceRegion(latest, 0, 0, 0, 0, &texture, 0, Some(&part));
        }
        Ok(true)
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
