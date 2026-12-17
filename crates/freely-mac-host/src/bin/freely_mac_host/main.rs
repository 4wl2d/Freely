#[cfg(target_os = "macos")]
mod host;

#[cfg(target_os = "macos")]
fn main() -> std::io::Result<()> {
    #[cfg(feature = "desktop-release")]
    if std::env::args_os()
        .skip(1)
        .eq([freely_llm::macos_plan_admission::probe::FLAG])
    {
        return freely_llm::macos_plan_admission::probe::host();
    }
    host::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("The Freely host requires macOS.");
}
