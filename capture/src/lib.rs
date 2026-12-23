//! Screen capture (DXGI desktop duplication) and hardware video encoding for the Windows host.

#[macro_use]
extern crate lidlink_core;

mod annexb;
mod cpu;
mod desktop;
mod encoder;
mod gpu;
mod monitors;
mod still;
mod stream;

pub use desktop::{attach_input_desktop, follow_input_desktop};
pub use monitors::{display_bounds, displays, init_dpi_awareness, locate};
pub use still::{still, still_with_cursor};
pub use stream::{StreamStats, VideoStream};
