//! Dispatch executable roles before starting GPUI. Only the resident panel and
//! the smoke fixture need a window. Workers and owner commands stay headless.
use super::{
    data_cleanup, display_share_control, display_share_owner, hidden_idle, panel_host,
    panel_process, resident_panel, session, smoke, window,
};
use anyhow::{bail, Context as _, Result};
use display_share_control::Command as PrivacyCommand;
use freely_platform_win::{
    run_ort_worker, run_ort_worker_with_cropped_actual_mel,
    run_ort_worker_with_cropped_partial_actual_mel, run_ort_worker_without_intra_op_spinning,
    ORT_CROP_ACTUAL_MEL_WORKER_FLAG, ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG,
    ORT_NO_SPINNING_WORKER_FLAG, ORT_WORKER_FLAG,
};
#[cfg(feature = "whisper-local")]
use freely_platform_win::{run_whisper_worker, WHISPER_WORKER_FLAG};
use freely_storage::{
    DesktopSettingsStore, DisplayShareStore, InterfaceLanguage, PreferencesError,
};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use tokio::runtime::Builder;
use windows::core::{w, PCWSTR};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<ExitCode> {
    let Some(flag) = args.next() else {
        resident_panel::launch()?;
        return Ok(ExitCode::SUCCESS);
    };
    match flag.to_str().context("unrecognized startup argument")? {
        "--smoke-test" => {
            let output = PathBuf::from(args.next().context("missing smoke result path")?);
            if args.next().is_some() || !output.is_absolute() || output.file_name().is_none() {
                bail!("--smoke-test requires exactly one absolute result path");
            }
            let _deadline = smoke::start_deadline()?;
            run_direct_smoke(output)?;
        }
        panel_host::HOSTED_SMOKE_FLAG => panel_host::run_host(args)?,
        panel_process::HOSTED_SMOKE_CHILD_FLAG => panel_host::run_child(args)?,
        session::isolated::CHILD_FLAG => session::isolated::run_child(args)?,
        resident_panel::RESIDENT_FLAG => resident_panel::run_owner(args.next())?,
        panel_process::RESIDENT_CHILD_FLAG => {
            if resident_panel::run_child(args)? {
                return Ok(ExitCode::from(resident_panel::RETIRED_EXIT_CODE));
            }
        }
        "--speech-soak" => crate::speech_soak::run(args)?,
        "--hidden-idle-audit" => hidden_idle::run(args)?,
        ORT_WORKER_FLAG => run_speech_worker(args, run_ort_worker)?,
        ORT_NO_SPINNING_WORKER_FLAG => {
            run_speech_worker(args, run_ort_worker_without_intra_op_spinning)?
        }
        ORT_CROP_ACTUAL_MEL_WORKER_FLAG => {
            run_speech_worker(args, run_ort_worker_with_cropped_actual_mel)?
        }
        ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG => {
            run_speech_worker(args, run_ort_worker_with_cropped_partial_actual_mel)?
        }
        #[cfg(feature = "whisper-local")]
        WHISPER_WORKER_FLAG => run_whisper(args)?,
        "--clear-desktop-data" => data_cleanup::run(args.next())?,
        "--display-share-status" => headless_privacy_command(PrivacyCommand::Status, args.next())?,
        "--end-display-share" => headless_privacy_command(PrivacyCommand::Unlock, args.next())?,
        "--show" => headless_privacy_command(PrivacyCommand::Show, args.next())?,
        _ => bail!("unrecognized startup argument"),
    }
    Ok(ExitCode::SUCCESS)
}

fn run_speech_worker(
    mut args: impl Iterator<Item = OsString>,
    run: fn(PathBuf) -> Result<(), freely_stt::SttError>,
) -> Result<()> {
    let root = PathBuf::from(args.next().context("missing speech model path")?);
    if args.next().is_some() || !root.is_absolute() {
        bail!("local speech worker requires exactly one absolute model directory");
    }
    run(root).context("running local speech worker")
}

#[cfg(feature = "whisper-local")]
fn run_whisper(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let root = PathBuf::from(args.next().context("missing Whisper model root")?);
    let model = args
        .next()
        .context("missing bundled Whisper model ID")?
        .into_string()
        .map_err(|_| anyhow::anyhow!("Whisper model ID must be UTF-8"))?;
    let language = args
        .next()
        .map(|value| {
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("Whisper language must be UTF-8"))
        })
        .transpose()?;
    if args.next().is_some() || !root.is_absolute() {
        bail!("Whisper worker requires an absolute model root, a bundled model ID, and an optional language");
    }
    run_whisper_worker(root, &model, language.as_deref()).context("running Whisper worker")
}

pub(super) fn show_startup_error(error: &anyhow::Error) {
    // Use the saved interface language when a committed profile exists. A
    // missing or unreadable profile falls back to English.
    let russian = DesktopSettingsStore::default_directory()
        .ok()
        .and_then(|directory| {
            DesktopSettingsStore::new(directory)
                .read_with_revision()
                .ok()
        })
        .is_some_and(|(settings, revision)| {
            revision.is_some() && settings.interface_language == InterfaceLanguage::Russian
        });
    let message: Vec<u16> = format!("{}\0", startup_error_text(russian, error))
        .encode_utf16()
        .collect();
    // MessageBoxW uses both null-terminated strings only for the duration of the call.
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            w!("Freely"),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// What happened, what to do next, then the technical detail for support.
fn startup_error_text(russian: bool, error: &anyhow::Error) -> String {
    let (summary, next, details) = if russian {
        (
            "Не удалось открыть Freely.",
            "Откройте Freely ещё раз. Если он снова не откроется, перезагрузите компьютер и попробуйте ещё раз.",
            "Подробности",
        )
    } else {
        (
            "Freely could not open.",
            "Open Freely again. If it still does not open, restart your PC and try once more.",
            "Details",
        )
    };
    format!("{summary}\n\n{next}\n\n{details}: {error:#}")
}

fn run_direct_smoke(output: PathBuf) -> Result<()> {
    let directory = DesktopSettingsStore::default_directory()?;
    let owner = DisplayShareStore::open(&directory)?;
    if owner.mode().is_hidden() {
        bail!("Display sharing prevents the visible Windows smoke test");
    }
    // Keep the owner's lease through GPUI teardown. The smoke path never loads a meeting.
    window::run_smoke(output, None)
}

fn headless_privacy_command(
    command: PrivacyCommand,
    extra: Option<std::ffi::OsString>,
) -> Result<()> {
    if extra.is_some() {
        bail!("Unexpected display sharing command argument");
    }
    let directory = DesktopSettingsStore::default_directory()?;
    match DisplayShareStore::open(&directory) {
        Ok(mut owner) => {
            if matches!(command, PrivacyCommand::Show) {
                return resident_panel::show_after_unlock(&directory, owner);
            }
            display_share_owner::report_reply(display_share_owner::without_owner(
                command, &mut owner,
            ))
        }
        Err(PreferencesError::SettingsInUse) => {
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let reply = runtime.block_on(display_share_control::request(&directory, command))?;
            display_share_owner::report_reply(reply)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::startup_error_text;

    #[test]
    fn startup_failure_says_what_to_do_and_keeps_the_detail() {
        let error = anyhow::anyhow!("panel start timed out").context("starting the panel");
        for russian in [false, true] {
            let text = startup_error_text(russian, &error);
            let mut paragraphs = text.split("\n\n");
            let summary = paragraphs.next().unwrap();
            assert!(summary.contains("Freely"));
            assert!(paragraphs.next().is_some_and(|next| !next.is_empty()));
            assert!(text.ends_with("starting the panel: panel start timed out"));
        }
        assert!(startup_error_text(true, &error).starts_with("Не удалось открыть Freely."));
        assert!(startup_error_text(false, &error).starts_with("Freely could not open."));
    }
}
