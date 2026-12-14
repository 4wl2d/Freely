//! Route messages only from the owned panel. Commands tied to a particular
//! view must also match its visibility revision. Long-running exports and
//! visual requests carry their own meeting identity.

use super::{preparation_snapshot, DiagnosticsResponse, DisplayShareRecoveryCheck};
use crate::host::child::Delivery;
use crate::host::settings::ApiAnswerSelection;
use crate::host::{DisplayShare, Host};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    DiagnosticsExport, DiagnosticsOwner, DiagnosticsReply, MeetingAudioAction, PanelEvent,
    PresentationAction, PresentationFailure, PresentationReply, PresentationRequest,
    ScreenContextAction, ScreenContextFailure, ScreenContextReply, ScreenContextRequest,
    SessionCommand, ShellAction, TranscriptExport, TranscriptExportError,
};

impl Host {
    pub(in crate::host) fn panel_event(&mut self, pid: u32, event: PanelEvent) {
        let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| panel.process.pid() == pid)
        else {
            return;
        };
        if panel.is_closing() {
            self.closing_panel_event(event);
            return;
        }
        let visible = panel.visible
            && self.desired_visible
            && !self.quitting
            && self.shell.display_share() == DisplayShare::Inactive;
        let current = (visible && panel.revision == self.revision).then_some(panel.revision);
        let desktop = current.filter(|_| DESKTOP_RELEASE);
        match event {
            PanelEvent::Shown { revision } if revision == panel.revision => panel.visible = true,
            PanelEvent::TestDisplayShareRecovery { revision, enabled }
                if desktop == Some(revision) =>
            {
                panel.recovery_check = enabled.then(DisplayShareRecoveryCheck::default);
            }
            PanelEvent::EnableDisplayShareRecovery { revision }
                if desktop == Some(revision) && panel.recovery_check.is_some() =>
            {
                self.set_hotkeys(true);
            }
            PanelEvent::PrepareDisplayShare { revision } if desktop == Some(revision) => {
                self.prepare_display_share();
            }
            PanelEvent::SetPositionLock { revision, locked } if desktop == Some(revision) => {
                self.panel_writes.lock = Some((revision, locked));
            }
            PanelEvent::MovedExpandedPanel(geometry) if geometry.expanded && visible => {
                self.panel_writes.moved(geometry);
            }
            PanelEvent::MovedCompactPanel(geometry)
                if !geometry.expanded
                    && visible
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.ending()) =>
            {
                self.panel_writes.moved(geometry);
            }
            PanelEvent::SaveDiagnostics(export)
                if export.request_id > panel.last_diagnostics_request =>
            {
                self.save_diagnostics(export, DESKTOP_RELEASE && visible);
            }
            PanelEvent::SaveTranscriptAndEnd(export) => self.save_transcript_and_end(export),
            PanelEvent::Action(ShellAction::RetryAudioSource(retry)) => {
                if DESKTOP_RELEASE
                    && visible
                    && self.session_snapshot.audio_source_retries.contains(&retry)
                {
                    self.session_command(SessionCommand::RetryAudioSource(retry));
                }
            }
            PanelEvent::Action(action) => self.action(action),
            PanelEvent::StartPrepared(start) if panel.visible => self.start_prepared(start, None),
            PanelEvent::StartWithCloudSpeech { start, connection } if panel.visible => {
                self.start_prepared(start, Some(connection))
            }
            PanelEvent::SetCloudSpeechSettings(connection) if panel.visible => {
                self.set_cloud_speech(connection)
            }
            PanelEvent::SetLocalSpeechModel(model) if panel.visible => {
                self.set_local_speech_model(model)
            }
            PanelEvent::SetHintShortcut { expected, selected } if panel.visible => {
                self.set_hint_shortcut(expected, selected)
            }
            PanelEvent::SetPanelOpacity { expected, selected } if panel.visible => {
                self.set_panel_opacity(expected, selected)
            }
            PanelEvent::SetTextSize { expected, selected } if panel.visible => {
                self.set_text_size(expected, selected)
            }
            PanelEvent::SetAnswerLanguage {
                revision,
                request_id,
                session_id,
                expected,
                selected,
            } if current == Some(revision) => {
                self.set_answer_language(request_id, session_id.as_deref(), &expected, selected)
            }
            PanelEvent::SetWhisperLanguage {
                revision,
                request_id,
                session_id,
                expected_model,
                expected_language,
                selected,
            } if current == Some(revision) => {
                self.set_whisper_language(
                    request_id,
                    &session_id,
                    &expected_model,
                    &expected_language,
                    selected,
                );
            }
            PanelEvent::EditAnswer {
                revision,
                generation,
                edit,
            } if current == Some(revision)
                && self.session_snapshot.answer_controls.displayed == Some(generation) =>
            {
                self.session_command(SessionCommand::EditAnswer { generation, edit });
            }
            PanelEvent::MeetingAudio {
                revision,
                session_id,
                action,
                power_revision,
            } if current == Some(revision)
                && action.session_id(&self.session_snapshot) == Some(session_id.as_str()) =>
            {
                self.meeting_audio(action, power_revision);
            }
            PanelEvent::SetLocalAnswerSettings(connection) => self.set_local_answer(connection),
            PanelEvent::SetApiAnswerSettings(connection) => {
                self.set_api_answer(ApiAnswerSelection::Replace(connection))
            }
            PanelEvent::ReuseApiAnswerSettings(connection) => {
                self.set_api_answer(ApiAnswerSelection::Reuse(connection))
            }
            PanelEvent::ConfirmApiImageInput(connection) => {
                self.set_api_answer(ApiAnswerSelection::ConfirmImage(connection))
            }
            PanelEvent::SetCustomAnswerSettings(request) if panel.visible => {
                self.set_custom_answer(request)
            }
            PanelEvent::SaveMeetingContext(edit) if panel.visible => self.set_meeting_context(edit),
            PanelEvent::ChatGptSettings {
                request_id,
                command,
            } if panel.visible => {
                self.chatgpt_settings_request(request_id, command);
            }
            PanelEvent::CloseChatGptSettings => self.close_chatgpt_settings(),
            PanelEvent::GrokBuildSettings {
                request_id,
                command,
            } if panel.visible => self.grok_build_settings_request(request_id, command),
            PanelEvent::CloseGrokBuildSettings => self.close_grok_build_settings(),
            PanelEvent::ScreenContext(request) if panel.visible => self.screen_request(request),
            PanelEvent::Presentation(request) if panel.visible => {
                self.presentation_request(request)
            }
            PanelEvent::PassiveResult(report) => self.passive = Some(report),
            _ => {}
        }
    }

    fn closing_panel_event(&mut self, event: PanelEvent) {
        let Some(panel) = &mut self.panel else { return };
        let Some(closing) = &mut panel.closing else {
            return;
        };
        if closing.acknowledged || closing.shutdown.forced() {
            return;
        }
        match event {
            PanelEvent::Hidden {
                revision,
                snapshot,
                completed_compact_drag,
                completed_expanded_drag,
            } if revision == closing.revision => {
                closing.acknowledged = true;
                panel.visible = false;
                let completed_drag = if snapshot.compact {
                    completed_compact_drag.filter(|g| !g.expanded)
                } else {
                    completed_expanded_drag.filter(|g| g.expanded)
                };
                if self.desktop_settings.is_none()
                    || self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.ending())
                {
                    self.panel_snapshot = snapshot;
                } else if self.session.is_none() {
                    self.panel_snapshot = preparation_snapshot(&snapshot, false);
                }
                if self.shell.display_share() == DisplayShare::Inactive {
                    if let Some(geometry) = completed_drag {
                        self.panel_writes.moved(geometry);
                    }
                }
            }
            other => panel.replies.reject_while_closing(other),
        }
    }

    fn prepare_display_share(&mut self) {
        let Some(panel) = &mut self.panel else { return };
        let authorized = self.hotkeys.recovery_authorized_now();
        let verified = panel
            .recovery_check
            .as_ref()
            .is_some_and(|check| check.unlock_tested && check.show_tested)
            && authorized;
        if !authorized && panel.recovery_check.is_some() {
            panel.recovery_check = Some(DisplayShareRecoveryCheck::default());
        }
        if !verified || !self.begin_display_share() {
            if let Some(panel) = &mut self.panel {
                panel.display_share_failed = true;
            }
        }
    }

    fn meeting_audio(&mut self, action: MeetingAudioAction, power_revision: u64) {
        match action {
            MeetingAudioAction::Pause | MeetingAudioAction::Resume => {
                self.session_command(SessionCommand::TogglePauseIf {
                    was_paused: action == MeetingAudioAction::Resume,
                    power_revision,
                });
            }
            MeetingAudioAction::PauseSource(source) | MeetingAudioAction::ResumeSource(source) => {
                self.session_command(SessionCommand::ToggleSourceIf {
                    source,
                    was_paused: action == MeetingAudioAction::ResumeSource(source),
                    power_revision,
                });
            }
            MeetingAudioAction::RevokeCloudSpeech => {
                if let Some(session) = self.session.as_mut().filter(|session| !session.ending()) {
                    session.revoke_cloud_speech = true;
                }
            }
        }
    }

    fn save_diagnostics(&mut self, export: DiagnosticsExport, allowed: bool) {
        let Some(panel) = &mut self.panel else { return };
        let request_id = export.request_id;
        panel.last_diagnostics_request = request_id;
        let unavailable = DiagnosticsResponse::Result(DiagnosticsReply {
            request_id,
            result: Err(TranscriptExportError::Unavailable),
        });
        panel.diagnostics_response = if allowed {
            match &export.owner {
                DiagnosticsOwner::Preparation
                    if self.session.is_none() && self.pending_start.is_none() =>
                {
                    Some(DiagnosticsResponse::Preparation {
                        request_id,
                        host_error: self.error.is_some(),
                    })
                }
                DiagnosticsOwner::Session { session_id }
                    if self.session_snapshot.diagnostics_session_id.as_deref()
                        == Some(session_id.as_str()) =>
                {
                    let sent = self.session.as_ref().is_some_and(|session| {
                        !session.ending()
                            && session.export_panel_revision.is_none()
                            && session.process.try_send(SessionCommand::SaveDiagnostics {
                                panel_revision: panel.revision,
                                export,
                            }) == Delivery::Queued
                    });
                    (!sent).then_some(unavailable)
                }
                _ => Some(unavailable),
            }
        } else {
            Some(unavailable)
        };
    }

    fn save_transcript_and_end(&mut self, export: TranscriptExport) {
        let Some(panel) = &mut self.panel else { return };
        let allowed = DESKTOP_RELEASE
            && panel.visible
            && self.shell.display_share() == DisplayShare::Inactive
            && self.session_snapshot.export_session_id(&export.document)
                == Some(export.session_id.as_str());
        let accepted = allowed
            && self.session.as_mut().is_some_and(|session| {
                if session.ending() || session.export_panel_revision.is_some() {
                    return false;
                }
                let accepted = session
                    .process
                    .try_send(SessionCommand::SaveTranscriptAndEnd(export))
                    == Delivery::Queued;
                if accepted {
                    session.export_panel_revision = Some(panel.revision);
                }
                accepted
            });
        if !accepted {
            panel.export_failure = Some(TranscriptExportError::Unavailable);
        }
    }

    fn screen_request(&mut self, request: ScreenContextRequest) {
        let Some(panel) = &mut self.panel else { return };
        let request_id = request.request_id;
        let route = request.route.clone();
        let clears_previous = matches!(
            &request.action,
            ScreenContextAction::Revoke | ScreenContextAction::Preview { .. }
        );
        panel.screen_request = Some(request_id);
        panel.screen_reply = None;
        let allowed = DESKTOP_RELEASE
            && self.shell.display_share() == DisplayShare::Inactive
            && self.session_snapshot.screen_context.as_ref() == Some(&route);
        let forwarded = allowed
            && self.session.as_mut().is_some_and(|session| {
                if session.ending()
                    || session.screen_revoke_pending
                    || session
                        .screen_owner
                        .is_some_and(|owner| owner != panel.revision)
                {
                    return false;
                }
                let sent = session.process.try_send(SessionCommand::ScreenContext {
                    panel_revision: panel.revision,
                    request,
                }) == Delivery::Queued;
                if sent {
                    session.screen_owner = Some(panel.revision);
                } else if clears_previous && session.screen_owner == Some(panel.revision) {
                    session.screen_revoke_pending = true;
                }
                sent
            });
        if !forwarded {
            panel.screen_reply = Some(ScreenContextReply {
                request_id,
                route,
                result: Err(ScreenContextFailure::Unavailable),
            });
        }
    }

    fn presentation_request(&mut self, request: PresentationRequest) {
        let Some(panel) = &mut self.panel else { return };
        let request_id = request.request_id;
        let session_id = request.session_id.clone();
        let revokes = matches!(
            &request.action,
            PresentationAction::Stop | PresentationAction::ClearAnswer
        );
        panel.presentation_request = Some(request_id);
        panel.presentation_reply = None;
        let allowed = DESKTOP_RELEASE
            && self.shell.display_share() == DisplayShare::Inactive
            && self
                .session_snapshot
                .presentation
                .as_ref()
                .is_some_and(|status| status.session_id == session_id);
        let forwarded = allowed
            && self.session.as_mut().is_some_and(|session| {
                if session.ending() || session.presentation_revoke.is_some() {
                    return false;
                }
                match session.process.try_send(SessionCommand::Presentation {
                    panel_revision: panel.revision,
                    request: request.clone(),
                }) {
                    Delivery::Queued => true,
                    Delivery::Full if revokes => {
                        session.presentation_revoke = Some((panel.revision, request));
                        true
                    }
                    _ => false,
                }
            });
        if !forwarded {
            panel.presentation_reply = Some(PresentationReply {
                request_id,
                session_id,
                result: Err(PresentationFailure::Unavailable),
            });
        }
    }
}
