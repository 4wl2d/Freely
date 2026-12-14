#[cfg(target_os = "macos")]
mod host;

#[cfg(target_os = "macos")]
fn main() -> std::io::Result<()> {
    host::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The Freely host requires macOS.");
}
