//! Shared contracts for the macOS launcher, resident host and desktop helpers.
//!
//! The [protocol] module contains wire types and framing only. On macOS the
//! local module owns the Unix socket, private runtime directories and process
//! leases. The host binary coordinates those resources on its main thread.
//! GPUI rendering and meeting processing live in the freely-desktop package.
//!
//! The desktop-release feature selects the installed app's profile and
//! authenticated helpers. Preview retains its own runtime and fixture paths.

pub mod protocol;

#[cfg(target_os = "macos")]
pub mod local;
#[doc(hidden)]
pub mod plan_owner;
