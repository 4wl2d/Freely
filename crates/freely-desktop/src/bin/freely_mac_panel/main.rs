//! macOS panel helper. The host sends a Show command over stdin and receives
//! PanelEvent messages on stdout. Keep diagnostics on stderr.
//!
//! `runtime` owns the windows and drains host, user and worker messages in order
//! on the GPUI thread. `view` owns the state shared by the panel and Settings.
//! `native` bridges AppKit input, positioning, accessibility and focus.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The Freely panel helper is available on macOS.");
}

#[cfg(target_os = "macos")]
mod appearance;
#[cfg(target_os = "macos")]
mod export_dialog;
#[cfg(target_os = "macos")]
mod message;
#[cfg(target_os = "macos")]
mod model;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
mod official_page;
#[cfg(target_os = "macos")]
mod placement;
#[cfg(target_os = "macos")]
mod preparation;
#[cfg(target_os = "macos")]
mod provider_store;
#[cfg(target_os = "macos")]
mod runtime;
#[cfg(target_os = "macos")]
mod settings_window;
#[cfg(target_os = "macos")]
mod view;
#[cfg(target_os = "macos")]
mod worker;

#[cfg(target_os = "macos")]
use message::Message;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    runtime::run()
}
