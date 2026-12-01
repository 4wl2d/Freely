#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The Freely panel helper is available on macOS.");
}

#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/native.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/view.rs"]
mod view;

#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/run.rs"]
mod run;
#[cfg(target_os = "macos")]
use run::{Message, EDITOR_HEIGHT};

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    run::run()
}
