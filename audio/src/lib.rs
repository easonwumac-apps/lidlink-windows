//! Sound and clipboard of the Windows host.

mod capture;
mod clipboard;
mod convert;

pub use capture::AudioCapture;
pub use clipboard::Clipboard;
