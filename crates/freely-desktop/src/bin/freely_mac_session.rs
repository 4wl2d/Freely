#[cfg(target_os = "macos")]
#[path = "freely_mac_session/chatgpt_settings.rs"]
mod chatgpt_settings;

#[cfg(target_os = "macos")]
#[path = "freely_mac_session/grok_build_settings.rs"]
mod grok_build_settings;

#[cfg(target_os = "macos")]
#[path = "freely_mac_session/service.rs"]
mod service;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match args.next() {
        None => service::run(),
        Some(flag) if flag == "--chatgpt-settings" => {
            anyhow::ensure!(
                args.next().is_none(),
                "unexpected ChatGPT settings arguments"
            );
            chatgpt_settings::run()
        }
        Some(flag) if flag == "--grok-build-settings" => {
            anyhow::ensure!(
                args.next().is_none(),
                "unexpected Grok Build settings arguments"
            );
            grok_build_settings::run()
        }
        Some(flag) if flag == "--coreml-worker" => {
            let model = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("Core ML worker needs a model directory"))?;
            anyhow::ensure!(args.next().is_none(), "unexpected Core ML worker arguments");
            Ok(freely_platform_mac::run_coreml_worker(model)?)
        }
        _ => anyhow::bail!("unexpected session service arguments"),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Freely's macOS session service requires macOS.");
    std::process::exit(1);
}
