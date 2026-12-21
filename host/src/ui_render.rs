//! `lidlink.exe --render-ui <out.png> [--state empty|two|many] [--scale 1.5] [--lang en|zh] [--scroll N] [--wallpaper none|<file>]`:
//! paints the window with sample phones into a PNG and exits, so the design can be checked without showing a window or
//! starting the host.

use crate::host::UiDevice;
use crate::ui_draw::{self, Art, Cache, Gfx, View, HEIGHT, WIDTH};
use crate::ui_i18n::Lang;
use crate::ui_img;
use lidlink_core::pairing::Pairing;
use windows::core::HSTRING;
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_FEATURE_LEVEL_DEFAULT};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;

pub fn run(args: &[String]) -> i32 {
    match render(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("render-ui: {e}");
            1
        }
    }
}

fn render(args: &[String]) -> windows::core::Result<()> {
    let Some(out) = args.first() else { return Err(windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, "missing output path")) };
    let option = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let scale: f32 = option("--scale").and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let lang = if option("--lang").as_deref() == Some("zh") { Lang::ZhHant } else { Lang::En };
    let state = option("--state").unwrap_or_else(|| "two".into());
    let now = lidlink_core::swift_now();
    let day = 86_400.0;
    let phone = |name: &str, online: bool, ago: f64| UiDevice { slot: name.into(), name: name.into(), online, added: now - ago * day, tablet: name.starts_with("iPad") };
    let devices = match state.as_str() {
        "empty" => vec![],
        "many" => vec![
            phone("iPhone 17 Pro Max", true, 0.0),
            phone("iPad Pro", true, 4.0),
            phone("Eason's iPhone", false, 12.0),
            phone("iPad mini", false, 30.0),
            phone("iPhone Air", false, 41.0),
            phone("iPad Air", false, 60.0),
            phone("Kitchen iPad", false, 90.0),
        ],
        _ => vec![phone("iPhone 17 Pro Max", true, 0.0), phone("iPad Pro", false, 4.0)],
    };
    let sample = Pairing::new("abcdefghjk", "Studio PC");
    let url = sample.url(Some("100.101.102.103:49152"), Some(&[7u8; 32]));
    let wallpaper = match option("--wallpaper").as_deref() {
        Some("none") => None,
        Some(file) => ui_img::wallpaper_file(file),
        None => ui_img::wallpaper(),
    };
    let art = Art { icon: ui_img::icon(), wallpaper };
    let gfx = Gfx::new(lang)?;
    let factory = ui_img::factory()?;
    let (pw, ph) = ((WIDTH * scale).ceil() as u32, (HEIGHT * scale).ceil() as u32);
    unsafe {
        let bitmap = factory.CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = gfx.d2d.CreateWicBitmapRenderTarget(&bitmap, &props)?;
        let view = View {
            name: "Studio PC",
            pair_url: &url,
            expires_in: 170,
            devices: &devices,
            lang,
            date_locale: Some(lang.words().locale),
            copied: option("--copied").is_some(),
            autostart: option("--autostart").is_some(),
            away_enabled: option("--away-off").is_none(),
            scroll: option("--scroll").and_then(|v| v.parse().ok()).unwrap_or(0.0),
            hover: None,
            scale,
        };
        ui_draw::paint(&gfx, &rt, &mut Cache::default(), &art, &view)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(out.as_str()), GENERIC_WRITE.0)?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        frame.Initialize(None)?;
        frame.SetSize(pw, ph)?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&bitmap, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}
