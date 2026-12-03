#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
#[path = "bin/phase2_soak/replay.rs"]
mod speech_replay;
#[cfg(target_os = "windows")]
#[path = "bin/phase2_soak/quality.rs"]
mod speech_soak;
#[cfg(target_os = "windows")]
mod windows_app;

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    windows_app::main()
}

#[cfg(not(target_os = "windows"))]
fn main() {
    println!("freely-desktop");
}
