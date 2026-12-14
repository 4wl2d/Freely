#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
#[path = "tools/speech_replay/replay.rs"]
mod speech_replay;
#[cfg(target_os = "windows")]
#[path = "tools/speech_replay/quality.rs"]
mod speech_soak;
#[cfg(target_os = "windows")]
mod windows_app;

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    windows_app::main()
}

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    eprintln!("Use ./script/build_and_run.sh to build and launch the macOS app bundle.");
    #[cfg(not(target_os = "macos"))]
    eprintln!("Freely Desktop runs on macOS and Windows.");
    std::process::ExitCode::FAILURE
}
