//! Serialize meeting commands, power changes, visual work and host snapshots.
//! Prioritize system interruptions and End over background completion. Only
//! the startup and shutdown code in the parent module owns the audio worker.

mod commands;

use super::power::{PowerEvent, PowerPause};
use super::preparation::StartedSession;
use super::presentation::PresentationSession;
use super::screen_context::ScreenContextSession;
use super::snapshot::{snapshot, stopping};
use super::transcript_export::summary_target;
use super::ui::{DisplayShare, SessionUi};
use super::{publish, Channels, Input};
use freely_app::SessionCoordinator;
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{write_message, SessionEvent, SessionSnapshot};
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);

pub(super) enum EndReason {
    Requested,
    Inactive,
}

pub(super) struct Meeting<'a> {
    coordinator: &'a Arc<SessionCoordinator>,
    ui: &'a SessionUi,
    screen: ScreenContextSession,
    presentation: PresentationSession<'a>,
    power: PowerPause,
    latest: SessionSnapshot,
    cloud_meeting: bool,
    started: SystemTime,
}

impl<'a> Meeting<'a> {
    pub(super) fn new(started: &'a StartedSession, ui: &'a SessionUi) -> Self {
        Self {
            coordinator: &started.coordinator,
            ui,
            screen: ScreenContextSession::new(started.screen_capture.clone()),
            presentation: PresentationSession::new(&ui.presentation),
            power: PowerPause::default(),
            latest: SessionSnapshot {
                transcription_only: started.transcription_only,
                ..SessionSnapshot::default()
            },
            cloud_meeting: started.coordinator.cloud_speech_active(),
            started: SystemTime::now(),
        }
    }

    pub(super) async fn run(
        mut self,
        channels: &mut Channels,
        output: &mut impl Write,
    ) -> io::Result<EndReason> {
        let result = self.drive(channels, output).await;
        self.ui.audio_authorization.stop();
        self.revoke_visuals();
        let reason = result?;
        publish(output, stopping(self.latest))?;
        Ok(reason)
    }

    async fn drive(
        &mut self,
        channels: &mut Channels,
        output: &mut impl Write,
    ) -> io::Result<EndReason> {
        self.refresh(output, true)?;
        let coordinator = self.coordinator;
        let mut source_losses = self.screen.source_losses();
        let mut ticks = tokio::time::interval(SNAPSHOT_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pausing = None;
        let mut sleep_acknowledgement = None;
        loop {
            tokio::select! {
                biased;
                event = channels.power.recv() => {
                    let Some(event) = event else { return Ok(EndReason::Inactive) };
                    if !self.power.apply(&event) {
                        continue;
                    }
                    if let PowerEvent::Sleep(acknowledge) = event {
                        sleep_acknowledgement = Some(acknowledge);
                    }
                    self.revoke_visuals();
                    if pausing.is_none() {
                        pausing = Some(Box::pin(coordinator.pause_for_system_event()));
                    }
                }
                _ = async {
                    if let Some(pause) = &mut pausing {
                        pause.await;
                    }
                }, if pausing.is_some() => {
                    pausing = None;
                    if let Some(acknowledge) = sleep_acknowledgement.take() {
                        let _ = acknowledge.try_send(());
                    }
                }
                input = channels.input.recv() => match input {
                    None => return Ok(EndReason::Inactive),
                    Some(Input::Disconnected(result)) => return result.map(|()| EndReason::Inactive),
                    Some(Input::Tray(action)) => {
                        if !self.ui.hidden_for_display_share() {
                            self.emit(output, SessionEvent::Action(action))?;
                        }
                    }
                    Some(Input::Command(command)) => {
                        if self.command(command, output, pausing.is_none())?.is_break() {
                            return Ok(EndReason::Requested);
                        }
                    }
                },
                result = self.screen.next_work() => {
                    if let Some(event) = self.screen.finish_work(coordinator, result, self.visuals_blocked()) {
                        self.emit(output, event)?;
                    }
                }
                result = self.presentation.next_work() => {
                    if let Some(event) = self.presentation.finish_work(coordinator, result, self.presentation_revision()) {
                        self.emit(output, event)?;
                    }
                }
                changed = source_losses.changed() => {
                    if changed.is_err() {
                        return Ok(EndReason::Inactive);
                    }
                    let loss = source_losses.borrow_and_update().clone();
                    if let Some(event) = self.screen.source_lost(coordinator, loss, self.visuals_blocked()) {
                        self.emit(output, event)?;
                    }
                }
                changed = channels.applied.changed() => {
                    if changed.is_err() {
                        return Ok(EndReason::Inactive);
                    }
                    let mode = *channels.applied.borrow_and_update();
                    if let Some(DisplayShare { revision, active }) = mode {
                        self.emit(output, SessionEvent::DisplayShareApplied { revision, active })?;
                    }
                }
                _ = ticks.tick() => self.refresh(output, pausing.is_none())?,
            }
        }
    }

    fn revoke_visuals(&mut self) {
        self.screen.revoke(self.coordinator);
        self.presentation.revoke();
    }

    fn visuals_blocked(&self) -> bool {
        self.ui.hidden_for_display_share() || self.power.interrupted()
    }

    fn presentation_revision(&self) -> Option<u64> {
        self.ui
            .presentation_revision()
            .filter(|_| !self.power.interrupted())
    }

    fn refresh(&mut self, output: &mut impl Write, pause_settled: bool) -> io::Result<()> {
        let revision = self.presentation_revision();
        self.presentation.recheck_source(revision);
        let mut current = snapshot(
            &self.coordinator.slices,
            revision.map(|_| (&self.presentation, self.coordinator.active_epoch())),
            DESKTOP_RELEASE && !self.visuals_blocked(),
            self.latest.answer_access_denied,
        );
        current.summary_export = self
            .coordinator
            .slices
            .answer
            .borrow()
            .written_summary
            .as_ref()
            .zip(current.active_session_id())
            .map(|(summary, session)| summary_target(summary, session));
        current.screen_context = self.screen.route(self.coordinator, self.visuals_blocked());
        // This flag represents permission. The coordinator separately tracks
        // when both speech workers finish shutting down.
        current.cloud_speech_active = self.coordinator.cloud_speech_active();
        current.cloud_speech_revoked = self.cloud_meeting && !current.cloud_speech_active;
        current.transcription_only = self.latest.transcription_only;
        current.power_revision = self
            .power
            .visible_revision(self.latest.power_revision, pause_settled);
        if let Some(event) = self
            .screen
            .tick(self.coordinator, current.screen_context.as_ref())
        {
            self.emit(output, event)?;
        }
        self.ui.set_meeting_state(&current);
        let available = current.presentation.is_some();
        if self.latest != current || self.presentation.snapshot_revision_changed(available) {
            self.emit(output, SessionEvent::Snapshot(Box::new(current)))?;
        }
        Ok(())
    }

    fn emit(&mut self, output: &mut impl Write, event: SessionEvent) -> io::Result<()> {
        write_message(output, &event)?;
        // Only a successfully delivered snapshot can be used for approvals.
        // Keep that snapshot without copying its answer and transcript.
        if let SessionEvent::Snapshot(snapshot) = event {
            self.presentation
                .record_snapshot(snapshot.presentation.is_some());
            self.latest = *snapshot;
        }
        Ok(())
    }
}
