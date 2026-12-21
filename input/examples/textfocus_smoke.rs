//! Passive check: prints whether the focused element takes typing, for 5 seconds (click around to see it change).
use lidlink_input::TextFocus;
use std::time::Duration;

fn main() {
    let watch = TextFocus::start(Box::new(|typing| println!("typing: {typing}")));
    std::thread::sleep(Duration::from_secs(5));
    println!("current: {}", watch.current());
}
