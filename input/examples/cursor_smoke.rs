//! Passive check: watches the pointer for 2 seconds, prints what it reports and writes one PNG to the directory given as the argument.
use lidlink_core::Rect;
use lidlink_input::CursorWatch;
use std::sync::{Arc, Mutex};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

fn main() {
    let dir = std::env::args().nth(1).expect("output directory");
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).ok() };
    let screen = unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    };
    println!("virtual desktop {screen:?}");
    let states = Arc::new(Mutex::new(Vec::new()));
    let images = Arc::new(Mutex::new(Vec::new()));
    let watch = {
        let (states, images) = (states.clone(), images.clone());
        CursorWatch::start(
            Box::new(move |x, y| Some((1, (x - screen.x) as f32 / screen.width as f32, (y - screen.y) as f32 / screen.height as f32))),
            Box::new(move |s| states.lock().unwrap().push(s)),
            Box::new(move |i| images.lock().unwrap().push(i)),
        )
    };
    std::thread::sleep(std::time::Duration::from_secs(1));
    watch.resend();
    std::thread::sleep(std::time::Duration::from_secs(1));
    drop(watch);
    let states = states.lock().unwrap();
    let images = images.lock().unwrap();
    println!("{} state reports; first {:?}; last {:?}", states.len(), states.first(), states.last());
    println!("{} image reports", images.len());
    for image in images.iter() {
        let decoder = png::Decoder::new(std::io::Cursor::new(&image.png));
        let reader = decoder.read_info().expect("valid png");
        let info = reader.info();
        println!("png {}x{} {} bytes, hot spot ({}, {})", info.width, info.height, image.png.len(), image.hot_x, image.hot_y);
    }
    if let Some(image) = images.first() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(format!("{dir}/cursor.png"), &image.png).unwrap();
    }
}
