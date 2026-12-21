//! Screen capture (DXGI desktop duplication) and hardware video encoding for the Windows host.

mod annexb;
mod encoder;
mod gpu;
mod monitors;
mod stream;

pub use monitors::{display_bounds, displays, init_dpi_awareness, locate};
pub use stream::{StreamStats, VideoStream};
