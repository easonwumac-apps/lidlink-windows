//! Writes a JPEG still of every display: still [out dir] [max width] [quality].

fn main() {
    lidlink_capture::init_dpi_awareness();
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let width: u32 = args.next().and_then(|v| v.parse().ok()).unwrap_or(640);
    let quality: f32 = args.next().and_then(|v| v.parse().ok()).unwrap_or(0.6);
    std::fs::create_dir_all(&dir).expect("output dir");
    for display in lidlink_capture::displays() {
        for (name, cursor) in [("plain", false), ("cursor", true)] {
            let start = std::time::Instant::now();
            let jpeg = if cursor {
                lidlink_capture::still_with_cursor(display.id, width, quality)
            } else {
                lidlink_capture::still(display.id, width, quality)
            };
            match jpeg {
                Some(jpeg) => {
                    let path = dir.join(format!("{}-{name}-{width}.jpg", display.id));
                    std::fs::write(&path, &jpeg).expect("write");
                    println!("{} {name}: {} bytes in {:?} -> {}", display.name, jpeg.len(), start.elapsed(), path.display());
                }
                None => println!("{} {name}: none", display.name),
            }
        }
    }
}
