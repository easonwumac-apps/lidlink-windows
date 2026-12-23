//! Injects the phone's input into Windows and watches the pointer for it.

#[macro_use]
extern crate lidlink_core;

mod cursor;
mod injector;
mod keys;
mod textfocus;

pub use cursor::CursorWatch;
pub use injector::Injector;
pub use textfocus::TextFocus;
