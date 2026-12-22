//! Route host input through the same state checks used by the published controls.

use super::Meeting;
use crate::service::{diagnostics, snapshot::audio_source_retries, transcript_export};
use freely_app::{QuickAction, SessionCoordinator};
use freely_core::{AudioSource, GenerationId, SessionPhase};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    AnswerEdit, DiagnosticsExport, DiagnosticsReply, MeetingAudioSource, MeetingQuickAction,
    SessionCommand, SessionEvent, TranscriptExport, TranscriptExportError,
};
use freely_platform_mac::screen_capture::screen_capture_authorized;
use std::io::{self, Write};
use std::ops::ControlFlow;
use std::sync::Arc;
use uuid::Uuid;

impl Meeting<'_> {
    pub(super) fn command(
        &mut self,
        command: SessionCommand,
        output: &mut impl Write,
        pause_settled: bool,
    ) -> io::Result<ControlFlow<()>> {
        if self.power.stale_toggle(&command) {
            return Ok(ControlFlow::Continue(()));
        }
        let coordinator = self.coordinator;
        let ui = self.ui;
        match command {
            SessionCommand::Initialize(_) => {}
            SessionCommand::ToggleShortcutStatus(status) => ui.set_toggle(status),
            SessionCommand::SetCapturePrivacy(enabled) => ui.set_capture_privacy(enabled),
            SessionCommand::End => return Ok(ControlFlow::Break(())),
            SessionCommand::RevokeCloudSpeech => {
                coordinator.revoke_cloud_speech();
            }
            SessionCommand::SetDisplayShare { revision, active } => {
                if active {
                    self.revoke_visuals();
                }
                ui.request(revision, active);
            }
            SessionCommand::ScreenContext {
                panel_revision,
                request,
            } => {
                let blocked = self.visuals_blocked() || self.latest.transcription_only;
                if let Some(event) =
                    self.screen
                        .request(coordinator, panel_revision, request, blocked, || {
                            if !screen_capture_authorized() {
                                self.presentation.revoke();
                            }
                            ui.request_screen_permission()
                        })
                {
                    self.emit(output, event)?;
                }
            }
            SessionCommand::RevokeScreenContext {
                panel_revision,
                retire_panel,
            } => {
                self.screen
                    .revoke_from_host(coordinator, panel_revision, retire_panel);
            }
            SessionCommand::Presentation {
                panel_revision,
                request,
            } => {
                if let Some(event) = self.presentation.request(
                    coordinator,
                    &self.latest,
                    panel_revision,
                    request,
                    self.presentation_revision(),
                    || ui.request_screen_permission(),
                ) {
                    self.emit(output, event)?;
                }
            }
            SessionCommand::SaveTranscriptAndEnd(export) => {
                return self.export_and_end(output, export);
            }
            SessionCommand::SaveDiagnostics {
                panel_revision,
                export,
            } => {
                self.emit(output, self.export_diagnostics(panel_revision, export))?;
            }
            SessionCommand::TogglePause { .. } => {
                self.toggle(pause_settled, SessionCoordinator::pause_or_resume);
            }
            SessionCommand::TogglePauseIf { was_paused, .. } => {
                if !self.power.interrupted()
                    || (was_paused && coordinator.phase() == SessionPhase::Paused)
                {
                    self.toggle(pause_settled, |session| {
                        session.pause_or_resume_if(was_paused)
                    });
                }
            }
            SessionCommand::ToggleMicrophone { .. } => {
                self.toggle(pause_settled, |session| {
                    session.toggle_source(AudioSource::LocalUser)
                });
            }
            SessionCommand::ToggleSystemAudio { .. } => {
                self.toggle(pause_settled, |session| {
                    session.toggle_source(AudioSource::SystemAudio)
                });
            }
            SessionCommand::ToggleSourceIf {
                source, was_paused, ..
            } => {
                if DESKTOP_RELEASE && !self.visuals_blocked() {
                    coordinator.toggle_source_if(audio_source(source), was_paused);
                }
            }
            SessionCommand::RetryAudioSource(retry) => {
                let current = audio_source_retries(
                    &coordinator.slices.session_status.borrow(),
                    DESKTOP_RELEASE && !self.visuals_blocked(),
                );
                if current.contains(&retry) {
                    coordinator.resume_failed_source(audio_source(retry.source));
                }
            }
            SessionCommand::Ask { .. }
            | SessionCommand::QuickAction { .. }
            | SessionCommand::RetryAnswer { .. }
                if self.power.interrupted() || self.latest.transcription_only =>
            {
                // The panel stops waiting for an answer that never starts.
                coordinator.refuse_answer_request();
            }
            SessionCommand::EditAnswer { edit, .. } if self.visuals_blocked() => {
                if edit == AnswerEdit::Detailed {
                    coordinator.refuse_answer_request();
                }
            }
            SessionCommand::Ask { question } => coordinator.answer_now(&question, false, false),
            SessionCommand::QuickAction { action } => coordinator.quick_action(match action {
                MeetingQuickAction::Hint => QuickAction::Hint,
                MeetingQuickAction::Say => QuickAction::Say,
                MeetingQuickAction::Clarify => QuickAction::Clarify,
                MeetingQuickAction::Summary => QuickAction::Summary,
            }),
            SessionCommand::StopAnswer { generation } => {
                coordinator.stop_answer(GenerationId::from_uuid(Uuid::from_bytes(generation)));
            }
            SessionCommand::RetryAnswer { generation } => {
                coordinator
                    .retry_answer(GenerationId::from_uuid(Uuid::from_bytes(generation)), None);
            }
            SessionCommand::EditAnswer { generation, edit } => {
                let edit = match edit {
                    AnswerEdit::Freeze => freely_app::AnswerEdit::Freeze,
                    AnswerEdit::Unfreeze => freely_app::AnswerEdit::Unfreeze,
                    AnswerEdit::Clear => freely_app::AnswerEdit::Clear,
                    AnswerEdit::Detailed => freely_app::AnswerEdit::Detailed,
                };
                coordinator.edit_displayed_answer(
                    GenerationId::from_uuid(Uuid::from_bytes(generation)),
                    edit,
                );
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    // After an interruption, only a fresh explicit toggle can release the power
    // pause. The coordinator may still decline it for a disabled or revoked input.
    fn toggle(&mut self, pause_settled: bool, apply: impl FnOnce(&Arc<SessionCoordinator>)) {
        if self.power.interrupted() && !self.power.can_resume(pause_settled) {
            return;
        }
        apply(self.coordinator);
        if self.power.interrupted() && self.coordinator.phase() != SessionPhase::Paused {
            self.power.resumed();
        }
    }

    fn export_and_end(
        &mut self,
        output: &mut impl Write,
        export: TranscriptExport,
    ) -> io::Result<ControlFlow<()>> {
        let result = if DESKTOP_RELEASE && !self.ui.hidden_for_display_share() {
            transcript_export::save(&self.coordinator.slices, self.started, &export)
        } else {
            Err(TranscriptExportError::Unavailable)
        };
        let decision = if result.is_ok() {
            self.ui.audio_authorization.stop();
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        };
        self.emit(output, SessionEvent::TranscriptExportResult(result))?;
        Ok(decision)
    }

    fn export_diagnostics(&self, panel_revision: u64, export: DiagnosticsExport) -> SessionEvent {
        let result = if DESKTOP_RELEASE && !self.ui.hidden_for_display_share() {
            diagnostics::save(&self.coordinator.slices, &export)
        } else {
            Err(TranscriptExportError::Unavailable)
        };
        SessionEvent::DiagnosticsSaved {
            panel_revision,
            reply: DiagnosticsReply {
                request_id: export.request_id,
                result,
            },
        }
    }
}

fn audio_source(source: MeetingAudioSource) -> AudioSource {
    match source {
        MeetingAudioSource::Microphone => AudioSource::LocalUser,
        MeetingAudioSource::SystemAudio => AudioSource::SystemAudio,
    }
}

#[cfg(test)]
#[tokio::test]
async fn capture_privacy_keeps_the_active_speech_stream_and_meeting() {
    use crate::service::{tests::start_streaming_fixture, SessionInitialization, SessionUi};
    let ui = SessionUi::new();
    ui.initialize(&SessionInitialization {
        capture_privacy: true,
        ..Default::default()
    })
    .unwrap();
    assert!(ui.capture_privacy());
    let started = start_streaming_fixture(&ui).await;
    let coordinator = &started.coordinator;
    let meeting_epoch = coordinator.active_epoch();
    let source_epoch = coordinator.current_source_epoch(AudioSource::LocalUser);
    let mut meeting = Meeting::new(&started, &ui);
    let mut output = Vec::new();
    for enabled in [false, true] {
        let command = SessionCommand::SetCapturePrivacy(enabled);
        let result = meeting.command(command, &mut output, true).unwrap();
        assert!(result.is_continue());
        assert_eq!(ui.capture_privacy(), enabled);
        assert!(!ui.hidden_for_display_share());
        assert_eq!(coordinator.phase(), SessionPhase::Running);
        assert_eq!(coordinator.active_epoch(), meeting_epoch);
        assert_eq!(
            coordinator.current_source_epoch(AudioSource::LocalUser),
            source_epoch
        );
        assert!(coordinator.cloud_speech_active());
    }
    assert!(output.is_empty());
    coordinator.stop().await;
    assert_eq!(coordinator.owned_task_count(), 0);
}
