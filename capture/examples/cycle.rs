//! Starts and stops a stream repeatedly and prints the process handle count, thread count and private memory.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    sync::Arc,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::HANDLE,
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{GetCurrentProcess, GetProcessHandleCount},
    },
};


fn usage() -> (u32, usize) {
    unsafe {
        let process: HANDLE = GetCurrentProcess();
        let mut handles = 0u32;
        let _ = GetProcessHandleCount(process, &mut handles);
        let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
        let _ = GetProcessMemoryInfo(process, &mut mem as *mut _ as *mut _, std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32);
        (handles, mem.PrivateUsage / (1 << 20))
    }
}

fn main() {
    lidlink_capture::init_dpi_awareness();
    let display = lidlink_capture::displays().into_iter().find(|d| d.main).expect("no display").id;
    let cycles: u32 = std::env::var("LIDLINK_CYCLES").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    println!("before: handles {} private MB {}", usage().0, usage().1);
    for i in 1..=cycles {
        let packets = Arc::new(AtomicU64::new(0));
        let p = packets.clone();
        let t = Instant::now();
        let stream = lidlink_capture::VideoStream::start(
            display,
            1920,
            60,
            10_000_000,
            Box::new(move |_| {
                p.fetch_add(1, Ordering::Relaxed);
                true
            }),
            Box::new(|| {}),
        )
        .expect("start");
        std::thread::sleep(Duration::from_millis(300));
        stream.stop();
        drop(stream);
        let (handles, mb) = usage();
        println!("cycle {i}: started in {:?}, packets {}, handles {handles}, private MB {mb}", t.elapsed(), packets.load(Ordering::Relaxed));
    }
    let keys = Arc::new(AtomicU64::new(0));
    let k = keys.clone();
    let stream = lidlink_capture::VideoStream::start(
        display,
        1920,
        60,
        10_000_000,
        Box::new(move |p| {
            k.fetch_add(p.keyframe as u64, Ordering::Relaxed);
            true
        }),
        Box::new(|| {}),
    )
    .expect("start");
    std::thread::sleep(Duration::from_millis(500));
    println!("before update: {:?}, keyframes {}", stream.stats().size, keys.load(Ordering::Relaxed));
    stream.set_bitrate(4_000_000);
    stream.update(1280, 30);
    std::thread::sleep(Duration::from_millis(2000));
    let s = stream.stats();
    println!("after update(1280, 30) and set_bitrate: {:?}, packets {}, keyframes {}", s.size, s.packets, keys.load(Ordering::Relaxed));
}
