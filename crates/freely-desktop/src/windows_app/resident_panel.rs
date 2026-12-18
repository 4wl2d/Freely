//! The resident process owns the display-sharing lease and recovery hotkeys
//! even when no panel is visible. `process` supervises the GPUI Job,
//! `child` runs inside it, and `transport` defines their private messages.
mod child;
mod process;
mod transport;

use super::{
    close_trace,
    display_share::RecoveryAction,
    display_share_control::{
        Command, ControlFailure, ControlRequest, DisplayShareControl, HiddenIdleStatus, Reply,
        Status,
    },
    display_share_owner::{recovery_hotkeys, report_reply, without_owner},
    session::grok_workspace,
    startup,
};
use anyhow::{ensure, Context, Result};
pub(super) use child::{run_child, PanelStartup};
use freely_storage::{DesktopSettingsStore, DisplayShareMode, DisplayShareStore, PreferencesError};
use process::{show_cold_panel, ResidentPanel};
use std::ffi::OsString;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::sync::mpsc;
use tokio::time::interval;
pub(super) use transport::Retirement;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub(super) const RESIDENT_FLAG: &str = "--resident-panel";
pub(super) const RETIRED_EXIT_CODE: u8 = 44;
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(25);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT_DELAY: Duration = Duration::from_millis(100);

struct Owner {
    control: DisplayShareControl,
    executable: PathBuf,
    panel: Option<ResidentPanel>,
    retired: Option<RetiredPanel>,
    capture_privacy: bool,
    canceled_startup_show: Option<ControlFailure>,
}

struct RetiredPanel {
    proof: Option<HiddenIdleStatus>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Startup {
    Ordinary,
    ExplicitOwner,
    Show,
}

pub(super) fn launch() -> Result<()> {
    open_owner(Startup::Ordinary)
}

pub(super) fn run_owner(extra: Option<OsString>) -> Result<()> {
    ensure!(extra.is_none(), "--resident-panel takes no arguments");
    open_owner(Startup::ExplicitOwner)
}

fn open_owner(startup: Startup) -> Result<()> {
    close_trace::start_for_resident_smoke(close_trace::Role::Owner);
    let directory = DesktopSettingsStore::default_directory()?;
    let owner = match DisplayShareStore::open(&directory) {
        Ok(owner) => owner,
        Err(PreferencesError::SettingsInUse) if startup == Startup::Ordinary => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    run(&directory, owner, startup)
}

pub(super) fn show_after_unlock(directory: &Path, owner: DisplayShareStore) -> Result<()> {
    if owner.mode() != DisplayShareMode::AwaitingShow {
        return report_reply(Err(ControlFailure::Rejected));
    }
    close_trace::start_for_resident_smoke(close_trace::Role::Owner);
    run(directory, owner, Startup::Show)
}

fn run(directory: &Path, owner: DisplayShareStore, startup: Startup) -> Result<()> {
    close_trace::mark("owner-profile-lease-acquired");
    grok_workspace::reclaim(directory, None);
    let executable = std::env::current_exe()?.canonicalize()?;
    let _image = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&executable)?;
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let (control, mut requests) = DisplayShareControl::bind(directory, owner, runtime.handle())?;
    close_trace::mark("owner-public-endpoint-bound");
    let (hotkeys, keys) = recovery_hotkeys();
    runtime.block_on(async {
        let mut owner = Owner::new(control, executable);
        let mut keys = keys;
        let mut requests_open = true;
        let mut observed_status = [false; 2];
        let shortcuts_available = || hotkeys.as_ref().is_some_and(|hotkeys| hotkeys.is_active());
        owner.start(startup, shortcuts_available(), &mut requests, &mut requests_open).await?;
        let mut reap = interval(Duration::from_millis(100));
        loop {
            ensure!(
                requests_open || keys.is_some() || owner.panel.is_some(),
                "resident owner has no recovery channel"
            );
            tokio::select! {
                request = requests.recv(), if requests_open => {
                    // Losing the endpoint must never stop a live child.
                    let Some(request) = request else {
                        requests_open = false;
                        continue;
                    };
                    if !request.pending() {
                        continue;
                    }
                    let reply = owner
                        .apply_command(request.command, Some(&request), shortcuts_available())
                        .await;
                    if request.command == Command::Status {
                        let returned = reply.is_ok();
                        if !std::mem::replace(&mut observed_status[returned as usize], true) {
                            close_trace::mark(if returned {
                                "owner-status-returned"
                            } else {
                                "owner-status-failed"
                            });
                        }
                    }
                    let _ = request.reply.send(reply);
                }
                action = async {
                    match keys.as_mut() {
                        Some(keys) => keys.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(action) = action else {
                        keys = None;
                        continue;
                    };
                    let command = match action {
                        RecoveryAction::Unlock => Command::Unlock,
                        RecoveryAction::Show => Command::Show,
                    };
                    let cold_show = command == Command::Show && owner.panel.is_none()
                        && owner.control.store().mode() == DisplayShareMode::AwaitingShow;
                    let operation = owner.apply_command(command, None, shortcuts_available());
                    if cold_show {
                        let _ = wait_for_panel_start(operation, &mut requests, &mut requests_open).await;
                    } else {
                        let _ = operation.await;
                    }
                }
                _ = reap.tick(), if owner.panel.is_some() => {
                    if owner.reap(directory)? {
                        return Ok(());
                    }
                }
            }
        }
    })
}

impl Owner {
    fn new(control: DisplayShareControl, executable: PathBuf) -> Self {
        Self {
            control,
            executable,
            panel: None,
            retired: None,
            capture_privacy: false,
            canceled_startup_show: None,
        }
    }

    async fn start(
        &mut self,
        startup: Startup,
        shortcuts_available: bool,
        requests: &mut mpsc::Receiver<ControlRequest>,
        requests_open: &mut bool,
    ) -> Result<()> {
        if startup == Startup::Show {
            let reply = wait_for_panel_start(
                show_cold_panel(
                    &mut self.panel,
                    &self.executable,
                    shortcuts_available,
                    self.capture_privacy,
                    None,
                ),
                requests,
                requests_open,
            )
            .await;
            if let Err(failure) = reply {
                match &self.panel {
                    None => return report_reply(Err(failure)),
                    Some(panel) if panel.provisional() => {
                        self.canceled_startup_show = Some(failure)
                    }
                    Some(_) => {
                        // The Show may already be visible. Keep its owner and Job alive.
                        if let Err(error) = report_reply(Err(failure)) {
                            eprintln!("{error:#}");
                        }
                    }
                }
            }
        } else if self.control.store().mode() == DisplayShareMode::Inactive {
            let panel = wait_for_panel_start(
                ResidentPanel::start(&self.executable, shortcuts_available),
                requests,
                requests_open,
            )
            .await
            .inspect_err(|error| {
                if startup == Startup::Ordinary {
                    // The guarded panel never received RUN and the inactive lease is still held.
                    startup::show_startup_error(error);
                }
            })?;
            self.panel = Some(panel);
        }
        Ok(())
    }

    /// Exit only after the exact panel and all its descendants have exited.
    /// A hidden panel may retire while this owner stays available for Show.
    fn reap(&mut self, directory: &Path) -> Result<bool> {
        let Some(code) = self.panel.as_ref().and_then(ResidentPanel::finished) else {
            return Ok(false);
        };
        close_trace::panel_exit("owner-reaped", code);
        let mut exited = self.panel.take().context("resident panel disappeared")?;
        grok_workspace::reclaim(directory, Some(exited.process.process_handle()));
        self.control.store_mut().reload()?;
        close_trace::mark("owner-profile-reloaded");
        if exited.provisional() {
            ensure!(
                self.control.store().mode() == DisplayShareMode::AwaitingShow,
                "the provisional panel changed display-sharing mode"
            );
            if let Some(failure) = self.canceled_startup_show.take() {
                report_reply(Err(failure))?;
                return Ok(true);
            }
            return Ok(false);
        }
        if code == u32::from(RETIRED_EXIT_CODE) {
            ensure!(
                self.control.store().mode() == DisplayShareMode::Active,
                "the panel retired without an active display-sharing lock"
            );
            self.remember_retirement(exited.take_retirement());
            return Ok(false);
        }
        ensure!(code == 0, "the resident panel exited with status {code}");
        Ok(true)
    }

    fn remember_retirement(&mut self, receipt: Option<Retirement>) {
        // A lost receipt must not silently expose a previously excluded
        // panel on Show. Leave the independent hide proof unavailable.
        self.capture_privacy = receipt.is_none_or(|r| r.capture_privacy);
        self.retired = Some(RetiredPanel {
            proof: receipt.map(|r| r.proof),
        });
    }

    async fn apply_command(
        &mut self,
        command: Command,
        request: Option<&ControlRequest>,
        shortcuts_available: bool,
    ) -> Reply {
        let Self {
            executable,
            control,
            panel,
            retired,
            capture_privacy,
            ..
        } = self;
        if command == Command::Show && panel.is_none() {
            if control.store().mode() != DisplayShareMode::AwaitingShow {
                return Err(ControlFailure::Rejected);
            }
            *retired = None;
            return show_cold_panel(
                panel,
                executable,
                shortcuts_available,
                *capture_privacy,
                request,
            )
            .await;
        }
        if let Some(panel) = panel {
            if request.is_some_and(|request| !request.pending()) {
                return Err(ControlFailure::Rejected);
            }
            let deadline = match request {
                Some(request) => request.deadline_ns,
                None => command.deadline(),
            };
            let reply = panel.command(command, deadline).await;
            if command != Command::HiddenIdleStatus {
                return reply;
            }
            let mut status = match reply {
                // The exact panel can be exiting while its Job is still live.
                Err(ControlFailure::Unavailable) => return Err(ControlFailure::Busy),
                reply => reply?,
            };
            let proof = status
                .hidden_idle
                .as_mut()
                .filter(|proof| proof.owner_pid == panel.process.pid())
                .ok_or(ControlFailure::Unavailable)?;
            proof.owner_pid = std::process::id();
            // The audit must wait for the exact child and its Job to finish.
            status.ready = false;
            return Ok(status);
        }
        if command == Command::HiddenIdleStatus
            && control.store().mode() == DisplayShareMode::AwaitingShow
        {
            return Err(ControlFailure::Busy);
        }
        if let Some(retired) = retired.as_ref().filter(|_| {
            control.store().mode() == DisplayShareMode::Active
                && matches!(command, Command::Status | Command::HiddenIdleStatus)
        }) {
            return retired.status(command);
        }
        let reply = without_owner(command, control.store_mut());
        if command == Command::Unlock && reply.is_ok() {
            *retired = None;
        }
        reply
    }
}

impl RetiredPanel {
    fn status(&self, command: Command) -> Reply {
        let hidden_idle = if command == Command::HiddenIdleStatus {
            let mut proof = self.proof.ok_or(ControlFailure::Unavailable)?;
            proof.owner_pid = std::process::id();
            Some(proof)
        } else {
            None
        };
        Ok(Status {
            active: true,
            ready: true,
            mode: DisplayShareMode::Active,
            reason: None,
            visible_windows: 0,
            hidden_idle,
        })
    }
}

async fn wait_for_panel_start<T>(
    start: impl std::future::Future<Output = T>,
    requests: &mut mpsc::Receiver<ControlRequest>,
    requests_open: &mut bool,
) -> T {
    tokio::pin!(start);
    loop {
        tokio::select! {
            biased;
            result = &mut start => return result,
            request = requests.recv(), if *requests_open => {
                if let Some(request) = request {
                    let _ = request.reply.send(Err(ControlFailure::Busy));
                } else {
                    *requests_open = false;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{sync::oneshot, time::timeout};

    #[tokio::test]
    async fn resident_audit_waits_between_unlock_and_show() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = DisplayShareStore::open(directory.path()).unwrap();
        assert!(store.begin().unwrap());
        let (control, _requests) =
            DisplayShareControl::bind(directory.path(), store, &tokio::runtime::Handle::current())
                .unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut owner = Owner::new(control, executable);
        let status = owner
            .apply_command(Command::HiddenIdleStatus, None, false)
            .await;
        assert_eq!(status, Err(ControlFailure::Unavailable));
        assert!(!owner.capture_privacy);
        owner.remember_retirement(None);
        assert!(owner.capture_privacy);
        assert!(owner.retired.as_ref().unwrap().proof.is_none());
        let mut receipt = Retirement {
            proof: HiddenIdleStatus {
                owner_pid: 123,
                capture_end_tick: Some(7_000),
                hide_generation: 1,
                verified_at_ns: Some(8_000_000_000),
            },
            capture_privacy: false,
        };
        owner.remember_retirement(Some(receipt));
        assert!(!owner.capture_privacy);
        receipt.capture_privacy = true;
        owner.remember_retirement(Some(receipt));
        let unlocked = owner
            .apply_command(Command::Unlock, None, false)
            .await
            .unwrap();
        assert_eq!(unlocked.mode, DisplayShareMode::AwaitingShow);
        assert!(owner.retired.is_none());
        assert!(owner.capture_privacy);
        let status = owner
            .apply_command(Command::HiddenIdleStatus, None, false)
            .await;
        assert_eq!(status, Err(ControlFailure::Busy));
    }

    #[tokio::test]
    async fn hotkey_show_returns_busy_while_its_cold_panel_is_starting() {
        let (request, mut requests) = mpsc::channel(1);
        let (finish_show, show_result) = oneshot::channel::<Result<(), ControlFailure>>();
        let mut requests_open = true;
        let show = wait_for_panel_start(
            async { show_result.await.unwrap() },
            &mut requests,
            &mut requests_open,
        );
        let observer = async {
            let (reply, status) = oneshot::channel();
            let sent = request
                .send(ControlRequest {
                    command: Command::HiddenIdleStatus,
                    reply,
                    deadline_ns: None,
                })
                .await;
            assert!(sent.is_ok());
            assert_eq!(status.await.unwrap(), Err(ControlFailure::Busy));
            finish_show.send(Err(ControlFailure::Rejected)).unwrap();
        };
        let (result, ()) = timeout(COMMAND_TIMEOUT, async { tokio::join!(show, observer) })
            .await
            .unwrap();
        assert_eq!(result, Err(ControlFailure::Rejected));
    }

    #[test]
    fn retired_status_preserves_a_missing_capture_end_and_withholds_missing_proof() {
        let original = HiddenIdleStatus {
            owner_pid: 123,
            capture_end_tick: None,
            hide_generation: 1,
            verified_at_ns: Some(5_000),
        };
        let retired = RetiredPanel {
            proof: Some(original),
        };
        let status = retired.status(Command::HiddenIdleStatus).unwrap();
        assert_eq!(
            status.hidden_idle,
            Some(HiddenIdleStatus {
                owner_pid: std::process::id(),
                ..original
            })
        );
        assert_eq!(retired.status(Command::Status).unwrap().hidden_idle, None);
        assert_eq!(
            RetiredPanel { proof: None }.status(Command::HiddenIdleStatus),
            Err(ControlFailure::Unavailable)
        );
    }
}
