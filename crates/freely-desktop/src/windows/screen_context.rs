//! Owns picker-granted pixels and revocable screen consent for one meeting.
//!
//! A picker selection is staged and then committed by the coordinator. While the
//! mode is Off, one preview can be reviewed for the frozen recipient. A manual
//! review authorizes its exact pixels once. Automatic mode grants a scope for
//! fresh captures. Changing the scope invalidates pending work and upload gates.

pub mod automatic;

/// Shared limits for the encoder, the panel's frame reader and the child broker.
pub mod limits {
    use std::time::Duration;

    pub use crate::screen_context::PREVIEW_LIFETIME;
    pub const CAPTURE_WAIT: Duration = Duration::from_secs(3);
    pub const MAX_PNG_EDGE: u32 = 2048;
    pub const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
}

// The credit broker runs against injected callbacks and a clock. Its tests
// also run on macOS without linking the Windows picker or capture APIs.
#[cfg(target_os = "windows")]
mod native;
#[cfg(target_os = "windows")]
pub use native::*;
