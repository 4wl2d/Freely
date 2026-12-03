#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() -> std::process::ExitCode {
    eprintln!("This soak supports macOS Core ML and Windows ONNX Runtime.");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--coreml-worker")) {
        use anyhow::Context as _;
        let model = args.next().context("missing Core ML model directory")?;
        anyhow::ensure!(args.next().is_none(), "unexpected worker argument");
        return Ok(freely_platform_mac::run_coreml_worker(model)?);
    }
    replay::run(std::env::args_os().skip(1))
}

#[cfg(target_os = "macos")]
#[path = "phase2_soak/replay.rs"]
mod replay;

#[cfg(target_os = "windows")]
fn main() -> anyhow::Result<()> {
    use anyhow::{ensure, Context as _};
    use std::ffi::OsStr;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    let mut args = std::env::args_os().skip(1);
    ensure!(
        args.next().as_deref() == Some(OsStr::new("--installed-freely")),
        "pass --installed-freely with the absolute path to the installed freely-desktop.exe"
    );
    let installed = PathBuf::from(args.next().context("missing installed Freely path")?);
    ensure!(
        installed.is_absolute()
            && installed.is_file()
            && installed
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("freely-desktop.exe")),
        "expected an absolute path to the installed freely-desktop.exe"
    );
    let status = Command::new(installed)
        .arg("--speech-soak")
        .args(args)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("run the installed Freely headless speech replay")?;
    ensure!(
        status.success(),
        "installed Freely speech replay failed ({status})"
    );
    Ok(())
}
