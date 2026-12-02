#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The Freely panel helper is available on macOS.");
}

#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/api_answers.rs"]
mod api_answers;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/api_key_field.rs"]
mod api_key_field;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/appearance.rs"]
mod appearance;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/export_dialog.rs"]
mod export_dialog;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/local_answers.rs"]
mod local_answers;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/model.rs"]
mod model;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/native.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/placement.rs"]
mod placement;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/preparation.rs"]
mod preparation;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/settings_window.rs"]
mod settings_window;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/view.rs"]
mod view;
#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/welcome.rs"]
mod welcome;

#[cfg(target_os = "macos")]
#[path = "freely_mac_panel/run.rs"]
mod run;
#[cfg(target_os = "macos")]
use run::{Message, EDITOR_HEIGHT};

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    run::run()
}
