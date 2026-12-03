#[cfg(target_os = "macos")]
#[path = "freely_mac_host/host.rs"]
mod host;

#[cfg(target_os = "macos")]
fn main() -> std::io::Result<()> {
    host::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Freely Rust Preview host requires macOS.");
}
