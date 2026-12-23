//! Sound and clipboard of the Windows host.

#[macro_use]
extern crate lidlink_core;

mod capture;
mod clipboard;
mod convert;
mod image;

pub use capture::AudioCapture;
pub use clipboard::{ClipChange, Clipboard, OFFER_FROM};
