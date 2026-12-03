#[cfg(target_os = "macos")]
fn main() -> std::io::Result<()> {
    use freely_mac_host::local::{
        runtime_directory, send_request, Request, APPLICATION_NAME, DESKTOP_RELEASE,
    };
    use freely_mac_host::protocol::ShellAction;
    use std::ffi::OsString;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut args = std::env::args().skip(1);
    let flag = args.next();
    let request = match flag.as_deref() {
        Some("--help") => {
            println!(
                "{APPLICATION_NAME}\n\
                 --enable-hotkeys     Request permission for global shortcuts\n\
                 --disable-hotkeys    Stop handling global shortcuts\n\
                 --begin-display-share  Wait for Freely's interface to close before sharing\n\
                 --end-display-share    Unlock after the broadcast stops\n\
                 --show               Open the panel\n\
                 --status             Report host, hotkey and display-share state"
            );
            #[cfg(feature = "desktop-release")]
            println!("--clear-desktop-data  Delete Freely Desktop settings, models and saved credentials");
            return Ok(());
        }
        None | Some("--show") => Request::Action(ShellAction::Show),
        Some("--hide") => Request::Action(ShellAction::Hide),
        Some("--toggle") => Request::Action(ShellAction::Toggle),
        Some("--focus-question") => Request::Action(ShellAction::FocusQuestion),
        Some("--start") => Request::Action(ShellAction::Start),
        Some("--end") => Request::Action(ShellAction::End),
        Some("--ask") => Request::Action(ShellAction::Ask {
            question: args
                .next()
                .ok_or_else(|| io::Error::other("expected a question"))?,
        }),
        Some("--status") => Request::Status,
        Some("--enable-hotkeys") => Request::EnableHotkeys,
        Some("--disable-hotkeys") => Request::DisableHotkeys,
        Some("--begin-display-share") => Request::BeginDisplayShare,
        Some("--end-display-share") => Request::EndDisplayShare,
        Some("--probe-passive") => Request::ProbePassive,
        Some("--quit") => Request::Quit,
        #[cfg(feature = "desktop-release")]
        Some("--clear-desktop-data") => {
            if args.next().is_some() {
                return Err(io::Error::other("unexpected argument"));
            }
            return clear_desktop_data();
        }
        _ => return Err(io::Error::other("unknown Freely command")),
    };
    if args.next().is_some() {
        return Err(io::Error::other("unexpected argument"));
    }

    let directory = runtime_directory()?;
    let mut status = send_request(&directory, &request)?;
    if status.is_none()
        && matches!(
            request,
            Request::EnableHotkeys
                | Request::DisableHotkeys
                | Request::BeginDisplayShare
                | Request::EndDisplayShare
                | Request::ProbePassive
                | Request::Action(
                    ShellAction::Show
                        | ShellAction::Toggle
                        | ShellAction::FocusQuestion
                        | ShellAction::Start
                )
        )
    {
        let executable = std::env::current_exe()?;
        let contents = executable.ancestors().nth(2).ok_or_else(|| {
            io::Error::other(format!(
                "run the launcher from inside {APPLICATION_NAME}.app"
            ))
        })?;
        let log = directory.join("host.log");
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&log)?;
        // LaunchServices registers the nested app as the responsible process
        // for hotkey consent, including launches from a command-line shell.
        let mut launch = Command::new("/usr/bin/open");
        let preview_evidence_id = freely_mac_host::local::preview_evidence_id();
        if preview_evidence_id.is_some() {
            // LaunchServices otherwise reuses a running host with the same bundle identity.
            launch.arg("-n");
        }
        launch
            .args(["-g", "-a"])
            .arg(contents.join("Helpers/FreelyHost.app"))
            .arg("--stderr")
            .arg(&log)
            .stdin(Stdio::null());
        if let Some(fixture) = (!DESKTOP_RELEASE)
            .then(|| std::env::var_os("FREELY_PREVIEW_FIXTURE"))
            .flatten()
        {
            let mut environment = OsString::from("FREELY_PREVIEW_FIXTURE=");
            environment.push(fixture);
            launch.arg("--env").arg(environment);
            if let Some(id) = preview_evidence_id {
                launch.arg("--env").arg(format!(
                    "{}={id}",
                    freely_mac_host::local::PREVIEW_EVIDENCE_ID_ENV
                ));
                if let Some(models) = freely_mac_host::local::preview_evidence_models() {
                    let mut environment = OsString::from(format!(
                        "{}=",
                        freely_mac_host::local::PREVIEW_EVIDENCE_MODELS_ENV
                    ));
                    environment.push(models);
                    launch.arg("--env").arg(environment);
                }
            }
        }
        if let Some(path) = std::env::var_os("FREELY_BENCHMARK_SCENE_DIR")
            .filter(|path| std::path::Path::new(path).is_absolute())
        {
            let mut environment = OsString::from("FREELY_BENCHMARK_SCENE_DIR=");
            environment.push(path);
            launch.arg("--env").arg(environment);
        }
        let exit = launch.status()?;
        if !exit.success() {
            return Err(io::Error::other(format!(
                "LaunchServices exited with {exit}"
            )));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            status = send_request(&directory, &request)?;
            if status.is_some() {
                break;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Freely host did not start. See {}", log.display()),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if flag.is_some() {
        let stdout = io::stdout();
        match &status {
            Some(status) => freely_mac_host::protocol::write_message(&mut stdout.lock(), status)?,
            None => freely_mac_host::protocol::write_message(
                &mut stdout.lock(),
                &serde_json::Value::Null,
            )?,
        }
    }
    if let Some(status) = status {
        let share = status.display_share;
        let failed = match request {
            Request::BeginDisplayShare => !share.ready,
            Request::EndDisplayShare => share.active,
            Request::EnableHotkeys | Request::DisableHotkeys => status.error.is_some(),
            _ => false,
        };
        if failed {
            return Err(io::Error::other(
                status
                    .error
                    .or(share.reason)
                    .unwrap_or_else(|| "Freely did not apply the requested change".into()),
            ));
        }
    }
    Ok(())
}

#[cfg(all(target_os = "macos", feature = "desktop-release"))]
fn clear_desktop_data() -> std::io::Result<()> {
    use freely_mac_host::local::{acquire_desktop_cleanup_lease, runtime_directory};
    use freely_mac_host::protocol::GROK_RETIREMENT_UNCONFIRMED;
    use freely_storage::{
        clear_desktop_files_excluding_grok_runs,
        validate_desktop_cleanup_files_excluding_grok_runs, DesktopSettingsStore,
    };
    use std::fs;
    use std::io;
    use std::os::unix::fs::FileTypeExt;

    let runtime = runtime_directory()?;
    let _lease = acquire_desktop_cleanup_lease(&runtime)?;
    let directory = DesktopSettingsStore::default_directory().map_err(io::Error::other)?;
    let Some(excluded) = freely_llm::mac_grok_cleanup_exclusions(&directory)? else {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            GROK_RETIREMENT_UNCONFIRMED,
        ));
    };
    validate_desktop_cleanup_files_excluding_grok_runs(&directory, &excluded)
        .map_err(io::Error::other)?;

    let runtime_files = [
        (runtime.join("host.log"), false),
        (runtime.join("host.sock"), true),
    ];
    for (path, socket) in &runtime_files {
        match fs::symlink_metadata(path) {
            Ok(meta)
                if (*socket && meta.file_type().is_socket()) || (!*socket && meta.is_file()) => {}
            Ok(_) => return Err(io::Error::other("Unexpected Freely runtime file type")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }

    freely_llm::macos_keychain::delete_desktop_credentials().map_err(io::Error::other)?;
    clear_desktop_files_excluding_grok_runs(&directory, &excluded).map_err(io::Error::other)?;
    for (path, _) in runtime_files {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    println!("Freely Desktop data was cleared.");
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Freely Rust Preview launcher requires macOS.");
}
