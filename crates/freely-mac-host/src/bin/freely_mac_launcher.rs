//! Finder and command-line entry point. The launcher starts the resident
//! host through LaunchServices only when the requested action needs one.

#[cfg(target_os = "macos")]
fn main() -> std::io::Result<()> {
    launcher::run()
}

#[cfg(target_os = "macos")]
mod launcher {
    use freely_mac_host::local::{
        runtime_directory, send_request, HostStatus, Request, APPLICATION_NAME, DESKTOP_RELEASE,
    };
    use freely_mac_host::protocol::{write_message, ShellAction};
    use std::ffi::OsString;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    pub(super) fn run() -> io::Result<()> {
        let mut args = std::env::args().skip(1);
        let flag = args.next();
        match flag.as_deref() {
            Some("--help") => {
                print_help();
                return Ok(());
            }
            #[cfg(feature = "desktop-release")]
            Some("--clear-desktop-data") => {
                if args.next().is_some() {
                    return Err(io::Error::other("unexpected argument"));
                }
                return super::clear_desktop_data();
            }
            _ => {}
        }
        let request = parse_host_request(flag.as_deref(), args)?;
        let status = dispatch(&runtime_directory()?, &request)?;
        if flag.is_some() {
            // Explicit commands return one JSON frame, including null if there is
            // no host. Opening the bundle through Finder remains silent.
            write_message(&mut io::stdout().lock(), &status)?;
        }
        if let Some(status) = status {
            check_result(request, status)?;
        }
        Ok(())
    }

    fn parse_host_request(
        flag: Option<&str>,
        mut args: impl Iterator<Item = String>,
    ) -> io::Result<Request> {
        let request = match flag {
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
            _ => return Err(io::Error::other("unknown Freely command")),
        };
        if args.next().is_some() {
            return Err(io::Error::other("unexpected argument"));
        }
        Ok(request)
    }

    fn starts_host(request: &Request) -> bool {
        matches!(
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
    }

    fn dispatch(directory: &Path, request: &Request) -> io::Result<Option<HostStatus>> {
        // Retry only when no socket accepted the request. A read failure after
        // sending may already have changed the host, especially for Toggle.
        let status = send_request(directory, request)?;
        if status.is_some() || !starts_host(request) {
            return Ok(status);
        }
        let log = launch_host(directory)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = send_request(directory, request)? {
                return Ok(Some(status));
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

    fn launch_host(directory: &Path) -> io::Result<PathBuf> {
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
        forward_environment(&mut launch, preview_evidence_id);
        let exit = launch.status()?;
        if !exit.success() {
            return Err(io::Error::other(format!(
                "LaunchServices exited with {exit}"
            )));
        }
        Ok(log)
    }

    fn forward_environment(launch: &mut Command, preview_evidence_id: Option<String>) {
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
            .filter(|path| Path::new(path).is_absolute())
        {
            let mut environment = OsString::from("FREELY_BENCHMARK_SCENE_DIR=");
            environment.push(path);
            launch.arg("--env").arg(environment);
        }
    }

    fn check_result(request: Request, status: HostStatus) -> io::Result<()> {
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
        Ok(())
    }

    fn print_help() {
        println!(
            "{APPLICATION_NAME}\n\
             --show                 Open the panel\n\
             --hide                 Hide the panel\n\
             --toggle               Toggle panel visibility\n\
             --focus-question       Show the panel and focus the question field\n\
             --start                Prepare a desktop meeting or start Preview capture\n\
             --end                  End the meeting\n\
             --ask QUESTION         Ask in the running meeting (visible in process arguments)\n\
             --enable-hotkeys       Request permission for global shortcuts\n\
             --disable-hotkeys      Stop handling global shortcuts\n\
             --begin-display-share  Wait for Freely's interface to close before sharing\n\
             --end-display-share    Unlock after the broadcast stops\n\
             --probe-passive        Check that the panel preserves focus\n\
             --status               Report host, hotkey and display-share state\n\
             --quit                 End the meeting and exit the host"
        );
        #[cfg(feature = "desktop-release")]
        println!(
            "--clear-desktop-data   Delete Freely Desktop settings, models and saved credentials"
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn opening_the_app_and_show_share_the_same_request() {
            for flag in [None, Some("--show")] {
                let request = parse_host_request(flag, std::iter::empty()).unwrap();
                assert!(matches!(request, Request::Action(ShellAction::Show)));
                assert!(starts_host(&request));
            }
        }

        #[test]
        fn status_and_session_only_actions_leave_an_absent_host_stopped() {
            for flag in ["--status", "--hide", "--end", "--quit"] {
                assert!(!starts_host(
                    &parse_host_request(Some(flag), std::iter::empty()).unwrap()
                ));
            }
            let ask =
                parse_host_request(Some("--ask"), std::iter::once("one question".into())).unwrap();
            assert!(!starts_host(&ask));
            assert!(
                matches!(ask, Request::Action(ShellAction::Ask { question }) if question == "one question")
            );
        }

        #[test]
        fn reject_missing_or_extra_arguments_before_touching_the_host() {
            assert!(parse_host_request(Some("--ask"), std::iter::empty()).is_err());
            assert!(parse_host_request(Some("--quit"), std::iter::once("extra".into())).is_err());
            assert!(parse_host_request(Some("--unknown"), std::iter::empty()).is_err());
            // Data removal is local to the launcher and must never cross IPC.
            assert!(parse_host_request(Some("--clear-desktop-data"), std::iter::empty()).is_err());
        }

        #[test]
        fn display_share_is_successful_only_after_readiness() {
            let mut status = HostStatus::default();
            status.display_share.active = true;
            assert!(check_result(Request::BeginDisplayShare, status).is_err());
            let mut ready = HostStatus::default();
            ready.display_share.active = true;
            ready.display_share.ready = true;
            assert!(check_result(Request::BeginDisplayShare, ready).is_ok());
        }
    }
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
    eprintln!("The Freely launcher requires macOS.");
}
