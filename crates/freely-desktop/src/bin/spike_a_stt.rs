#[cfg(target_os = "macos")]
#[path = "spike_a/replay.rs"]
mod replay;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    replay::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The direct Core ML replay requires macOS.");
    std::process::exit(2);
}
