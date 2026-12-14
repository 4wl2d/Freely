#[cfg(target_os = "macos")]
mod timing;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    timing::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("The AMI product timing benchmark requires macOS Core ML.");
}
