//! One service process owns one meeting. The main thread pumps AppKit while
//! a Tokio task receives host commands, prepares the selected providers, runs
//! the meeting and stops capture. Publish completion only after both sides drain.

mod diagnostics;
mod fixture;
mod meeting;
mod native_capture;
mod plan_relay;
mod power;
mod preparation;
mod presentation;
mod providers;
mod screen_context;
mod screen_sources;
mod snapshot;
mod speech;
mod transcript_export;
mod ui;

use anyhow::{Context, Result};
use freely_desktop::scene_trace;
use freely_mac_host::local::{protect_session_lock, DESKTOP_RELEASE};
use freely_mac_host::protocol::{
    read_message, write_message, SessionCommand, SessionEvent, SessionInitialization,
    SessionSnapshot, SessionStatus, ShellAction, GROK_RETIREMENT_UNCONFIRMED,
};
use freely_platform_mac::panel::set_accessory_activation_policy;
use meeting::{EndReason, Meeting};
use native_capture::AudioAuthorization;
use objc2_app_kit::NSApplication;
use objc2_foundation::MainThreadMarker;
use plan_relay::PlanEndpoint;
use power::{PowerEvent, PowerWatch};
use preparation::PreparedSession;
use providers::SessionGrokRetirement;
use snapshot::{limited, snapshot};
use std::ffi::OsStr;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};
use ui::{DisplayShare, SessionUi};

enum Input {
    Command(SessionCommand),
    Tray(ShellAction),
    Disconnected(io::Result<()>),
}

struct Channels {
    input: mpsc::Receiver<Input>,
    power: mpsc::UnboundedReceiver<PowerEvent>,
    applied: watch::Receiver<Option<DisplayShare>>,
}

pub(super) fn run(plan_fd: Option<&OsStr>) -> Result<()> {
    if DESKTOP_RELEASE {
        protect_session_lock().context("Could not protect the Freely session lease")?;
    }
    let plan_endpoint = plan_fd.map(PlanEndpoint::adopt).transpose()?;
    let mtm = MainThreadMarker::new().context("Session status item requires the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    set_accessory_activation_policy(mtm);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (send, receive) = mpsc::channel(32);
    let (notify_power, power_events) = mpsc::unbounded_channel();
    let _power_watch = PowerWatch::start(notify_power);
    let (did_finish_launching, launch_ready) = oneshot::channel();
    let ui = Arc::new(SessionUi::new());
    let commands = send.clone();
    let authorization = ui.audio_authorization.clone();
    std::thread::Builder::new()
        .name("freely-session-control".into())
        .spawn(move || read_commands(io::stdin().lock(), commands, authorization))?;
    let retirement = Arc::new(SessionGrokRetirement::default());
    let channels = Channels {
        input: receive,
        power: power_events,
        // Subscribe before the initial visibility request can be applied.
        applied: ui.applied_modes(),
    };
    let session = runtime.spawn(serve(
        channels,
        launch_ready,
        ui.clone(),
        retirement.clone(),
        plan_endpoint,
    ));
    ui.run(mtm, &app, &send, did_finish_launching, || {
        session.is_finished()
    });

    // The worker can finish before ScreenCaptureKit and AppKit callbacks drain.
    let session = runtime.block_on(session)?;
    let confirmation = retirement.confirm();
    if let Some(exit) = session? {
        exit.publish(
            &mut io::stdout(),
            &ui.audio_authorization,
            confirmation.is_ok(),
        )?;
    }
    confirmation
}

fn read_commands(
    mut reader: impl io::BufRead,
    send: mpsc::Sender<Input>,
    authorization: Arc<AudioAuthorization>,
) {
    let result = loop {
        let command = match read_message(&mut reader) {
            Ok(Some(command)) => command,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        // Close admission before waiting for service queue capacity.
        // The coordinator still owns teardown and the acknowledged pause.
        match command {
            SessionCommand::End => authorization.stop(),
            SessionCommand::RevokeCloudSpeech => authorization.revoke_cloud_speech(),
            _ => {}
        }
        if send.blocking_send(Input::Command(command)).is_err() {
            authorization.stop();
            return;
        }
    };
    authorization.disconnect();
    let _ = send.blocking_send(Input::Disconnected(result));
}

async fn serve(
    mut channels: Channels,
    launch_ready: oneshot::Receiver<()>,
    ui: Arc<SessionUi>,
    retirement: Arc<SessionGrokRetirement>,
    plan_endpoint: Option<PlanEndpoint>,
) -> Result<Option<SessionExit>> {
    let mut output = io::stdout();
    let Some(request) = channels.initialize(launch_ready, &mut output).await? else {
        return Ok(None);
    };
    ui.initialize(&request)?;
    let Some(prepared) = channels
        .prepare(request, &ui, &retirement, plan_endpoint, &mut output)
        .await?
    else {
        return Ok(None);
    };
    if let Some(power) = power::pending_interruption(&mut channels.power) {
        interrupted_preparation(&mut output, Some(power))?;
        return Ok(None);
    }

    let started = prepared.start();
    let coordinator = &started.coordinator;
    let result = if coordinator.is_active() {
        Meeting::new(&started, &ui)
            .run(&mut channels, &mut output)
            .await
    } else {
        Ok(EndReason::Inactive)
    };
    if result.as_ref().is_err_and(is_broken_pipe) {
        ui.audio_authorization.disconnect();
    }

    // Invalidate native and model acquisition before joining coordinator tasks.
    ui.audio_authorization.stop();
    if let Some(speech) = &started.local_speech {
        speech.cancel_loading();
    }
    let benchmark_session = scene_trace::enabled()
        .then(|| coordinator.slices.session_status.borrow().session_id)
        .flatten();
    coordinator.stop().await;
    if let Some(speech) = &started.local_speech {
        speech.shutdown();
    }
    scene_trace::export_automatic_help(benchmark_session).await;

    let terminal = snapshot(&coordinator.slices, None, false, false);
    let hidden_idle_end = DESKTOP_RELEASE
        && started.local_speech.is_some()
        && started.transcription_only
        && matches!(result, Ok(EndReason::Requested))
        && terminal.capture_ready
        && terminal.status == SessionStatus::Stopped
        && terminal.error.is_none();
    Ok(Some(SessionExit {
        terminal,
        hidden_idle_end,
        command_result: result.map(|_| ()),
    }))
}

impl Channels {
    async fn initialize(
        &mut self,
        launch_ready: oneshot::Receiver<()>,
        output: &mut impl Write,
    ) -> Result<Option<SessionInitialization>> {
        let initial = tokio::select! {
            biased;
            power = power::next_interruption(&mut self.power) => {
                interrupted_preparation(output, power)?;
                return Ok(None);
            }
            initial = async {
                launch_ready.await.ok()?;
                self.input.recv().await
            } => initial,
        };
        let request = match initial {
            Some(Input::Command(SessionCommand::Initialize(start))) => *start,
            Some(Input::Command(SessionCommand::SetDisplayShare { revision, active })) => {
                SessionInitialization {
                    revision,
                    display_share_active: active,
                    ..Default::default()
                }
            }
            None | Some(Input::Command(SessionCommand::End)) => return Ok(None),
            Some(Input::Disconnected(result)) => {
                result?;
                return Ok(None);
            }
            _ => anyhow::bail!("Freely host omitted session initialization"),
        };
        anyhow::ensure!(request.context.is_valid(), "Invalid meeting context");
        Ok(Some(request))
    }

    async fn prepare(
        &mut self,
        request: SessionInitialization,
        ui: &SessionUi,
        retirement: &SessionGrokRetirement,
        plan_endpoint: Option<PlanEndpoint>,
        output: &mut impl Write,
    ) -> Result<Option<PreparedSession>> {
        let speech_route = request
            .cloud_speech
            .as_ref()
            .and_then(|grant| freely_desktop::cloud_speech::speech_route_id(&grant.connection));
        let opening = PreparedSession::open(request, ui, retirement, plan_endpoint);
        tokio::pin!(opening);
        let prepared = loop {
            let interrupted = tokio::select! {
                biased;
                power = power::next_interruption(&mut self.power) => interrupted_preparation(output, power),
                input = self.input.recv() => match input {
                    None | Some(Input::Command(SessionCommand::End)) => Ok(()),
                    Some(Input::Disconnected(result)) => result.map_err(anyhow::Error::from),
                    Some(Input::Command(SessionCommand::SetDisplayShare { revision, active })) => {
                        ui.request(revision, active);
                        continue;
                    }
                    Some(Input::Command(SessionCommand::SetCapturePrivacy(enabled))) => {
                        ui.set_capture_privacy(enabled);
                        continue;
                    }
                    Some(Input::Command(SessionCommand::ToggleShortcutStatus(status))) => {
                        ui.set_toggle(status);
                        continue;
                    }
                    Some(Input::Tray(action)) if !ui.hidden_for_display_share() => {
                        match write_message(output, &SessionEvent::Action(action)) {
                            Ok(()) => continue,
                            Err(error) => Err(error.into()),
                        }
                    }
                    _ => continue,
                },
                result = &mut opening => break result,
            };
            retirement.cancel_preparation(opening.as_mut()).await;
            interrupted?;
            return Ok(None);
        };
        match prepared {
            Ok(prepared) => Ok(Some(prepared)),
            Err(error) => {
                publish(output, preparation_failure(&error, speech_route))?;
                Ok(None)
            }
        }
    }
}

fn preparation_failure(error: &anyhow::Error, speech_route: Option<[u8; 32]>) -> SessionSnapshot {
    use freely_stt::CloudSpeechError;
    let answer_access_denied = error
        .downcast_ref::<freely_desktop::grok_build::DesktopGrokBuildError>()
        .is_some_and(freely_desktop::grok_build::DesktopGrokBuildError::requires_reconnect);
    let rejected_speech_route = speech_route.filter(|_| {
        error.downcast_ref::<CloudSpeechError>() == Some(&CloudSpeechError::Authentication)
    });
    SessionSnapshot {
        status: SessionStatus::Stopped,
        answer_access_denied,
        rejected_speech_route,
        error: Some(limited(&format!("{error:#}"), 2 * 1024).into()),
        ..Default::default()
    }
}

struct SessionExit {
    terminal: SessionSnapshot,
    hidden_idle_end: bool,
    command_result: io::Result<()>,
}

impl SessionExit {
    fn publish(
        mut self,
        output: &mut impl Write,
        authorization: &AudioAuthorization,
        retirement_confirmed: bool,
    ) -> io::Result<()> {
        if !retirement_confirmed {
            self.terminal.status = SessionStatus::Failed;
            self.terminal.error = Some(GROK_RETIREMENT_UNCONFIRMED.into());
            self.hidden_idle_end = false;
        }
        let write = publish(output, self.terminal);
        if write.as_ref().is_err_and(is_broken_pipe) {
            authorization.disconnect();
        }
        if self.hidden_idle_end && self.command_result.is_ok() && write.is_ok() {
            pipe_closed(write_message(output, &SessionEvent::HiddenIdleCaptureEnded))?;
        }
        pipe_closed(self.command_result)?;
        pipe_closed(write)
    }
}

fn interrupted_preparation(output: &mut impl Write, event: Option<PowerEvent>) -> Result<()> {
    let error = if matches!(
        &event,
        Some(PowerEvent::DisplaySleep | PowerEvent::SessionInactive | PowerEvent::ScreenLocked)
    ) {
        "A system event interrupted meeting preparation. Start the meeting again."
    } else {
        "Sleep interrupted meeting preparation. Start the meeting again."
    };
    if let Some(PowerEvent::Sleep(acknowledge)) = event {
        let _ = acknowledge.try_send(());
    }
    publish(
        output,
        SessionSnapshot {
            status: SessionStatus::Stopped,
            error: Some(error.into()),
            ..Default::default()
        },
    )?;
    Ok(())
}

fn pipe_closed(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if is_broken_pipe(&error) => Ok(()),
        result => result,
    }
}

fn is_broken_pipe(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
}

fn publish(output: &mut impl Write, snapshot: SessionSnapshot) -> io::Result<()> {
    write_message(output, &SessionEvent::Snapshot(Box::new(snapshot)))
}

#[cfg(test)]
mod tests;
