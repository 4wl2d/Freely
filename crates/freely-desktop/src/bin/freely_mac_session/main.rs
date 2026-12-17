//! macOS meeting helper and its short-lived worker modes.
//!
//! The host launches the default service once per meeting. Worker flags select
//! separate processes for settings, credential relays and model inference.
//! Adopt inherited descriptors before creating the runtime or any other helper.

#[cfg(target_os = "macos")]
mod chatgpt_settings;

#[cfg(target_os = "macos")]
mod grok_build_settings;

#[cfg(target_os = "macos")]
mod service;

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if let Some(descriptors) = std::env::var_os(freely_mac_host::plan_owner::INHERITED_FDS) {
        anyhow::ensure!(
            args.next().is_none()
                && std::env::var_os(freely_mac_host::plan_owner::SESSION_FD).is_none(),
            "unexpected Plan owner arguments"
        );
        return freely_desktop::chatgpt_plan::relay::run_inherited(&descriptors);
    }
    match args.next() {
        None => service::run(std::env::var_os(freely_mac_host::plan_owner::SESSION_FD).as_deref()),
        Some(flag)
            if flag == freely_llm::macos_plan_admission::probe::FLAG && args.next().is_none() =>
        {
            Ok(freely_llm::macos_plan_admission::probe::session()?)
        }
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
        Some(flag)
            if freely_mac_host::local::DESKTOP_RELEASE
                && flag == freely_llm::MAC_GROK_EXEC_GATE =>
        {
            Ok(freely_llm::run_mac_grok_exec_gate(
                args,
                freely_mac_host::local::verify_grok_launch_role,
            )?)
        }
        Some(flag) if flag == "--coreml-worker" => {
            let model = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("Core ML worker needs a model directory"))?;
            anyhow::ensure!(args.next().is_none(), "unexpected Core ML worker arguments");
            Ok(freely_platform_mac::run_coreml_worker(model)?)
        }
        #[cfg(feature = "whisper-local")]
        Some(flag) if flag == freely_platform_mac::WHISPER_WORKER_FLAG => {
            let model = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("Whisper worker needs a model directory"))?;
            let model_id = args
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(|| anyhow::anyhow!("Whisper worker needs an exact model ID"))?;
            let language = args
                .next()
                .map(|value| {
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Invalid Whisper worker language"))
                })
                .transpose()?;
            anyhow::ensure!(args.next().is_none(), "unexpected Whisper worker arguments");
            Ok(freely_platform_mac::run_whisper_worker(
                model,
                &model_id,
                language.as_deref(),
            )?)
        }
        _ => anyhow::bail!("unexpected session service arguments"),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Freely's macOS session service requires macOS.");
    std::process::exit(1);
}
