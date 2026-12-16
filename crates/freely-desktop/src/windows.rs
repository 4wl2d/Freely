//! Services used by Windows process roles. GPUI state lives in windows_app.

pub mod export_file;
#[cfg(any(target_os = "windows", all(test, target_os = "macos")))]
pub mod onboarding;
// The capture credit broker is tested on both hosts.
#[cfg(any(target_os = "windows", all(test, target_os = "macos")))]
pub mod screen_context;
#[cfg(target_os = "windows")]
pub mod session;
