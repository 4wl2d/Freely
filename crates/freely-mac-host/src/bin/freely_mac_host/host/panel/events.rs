//! Route messages only from the owned panel. Commands tied to a particular
//! view must also match its visibility revision. Long-running exports and
//! visual requests carry their own meeting identity.

use super::{preparation_snapshot, DiagnosticsResponse, DisplayShareRecoveryCheck};
use crate::host::child::Delivery;
use crate::host::{DisplayShare, Host};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    AnswerEdit, DiagnosticsExport, DiagnosticsOwner, DiagnosticsReply, LanguageSaveError,
    MeetingAudioAction, PanelEvent, PresentationAction, PresentationFailure, PresentationReply,
    PresentationRequest, ScreenContextAction, ScreenContextFailure, ScreenContextReply,
    ScreenContextRequest, SessionCommand, ShellAction, TranscriptExport, TranscriptExportError,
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
        // A hotkey can supersede Show while both Shown and a privacy click
        // are still in the pipe. Keep the choice through that transition.
        if let PanelEvent::SetCapturePrivacy(enabled) = event {
            let in_flight = match &panel.closing {
                Some(close) => !close.acknowledged && !close.shutdown.forced(),
                None => panel.visible || panel.transition.is_some(),
            };
            if in_flight && !self.quitting {
                self.capture_privacy = enabled;
            }
            return;
        }
        if matches!(event, PanelEvent::Hidden { .. }) || panel.is_closing() {
            self.hidden_panel_event(event);
            return;
        }
        let available = !self.quitting && self.shell.display_share() == DisplayShare::Inactive;
        let visible = available && panel.presented() && self.desired_visible;
        // The ordered panel stream delivers in-flight placement and stop
        // actions before Hidden. It cannot start new work after Hide.
        let before_hidden = available && panel.visible;
        let current = (visible && panel.revision == self.revision).then_some(panel.revision);
        let desktop = current.filter(|_| DESKTOP_RELEASE);
        match event {
            PanelEvent::Shown { revision } => {
                panel.acknowledge(revision, true);
            }
            PanelEvent::Quit if DESKTOP_RELEASE && self.session.is_none() => self.quit(),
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
                self.panel_writes.lock = Some((panel.launch_revision, locked));
            }
            PanelEvent::SetPositionLock { .. } => {
                // The retained view needs a result to re-enable its lock action.
                panel.replies.position_lock.get_or_insert(Err(()));
            }
            PanelEvent::MovedExpandedPanel(geometry) if geometry.expanded && before_hidden => {
                self.panel_writes.moved(geometry);
            }
            PanelEvent::MovedCompactPanel(geometry)
                if !geometry.expanded
                    && before_hidden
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
            // Restrictive commands may be in the pipe when a global Hide
            // arrives. The same panel still owns them up to its Hidden reply.
            PanelEvent::Action(ShellAction::End) if before_hidden => self.end(),
            PanelEvent::Action(ShellAction::StopAnswer { generation })
                if before_hidden
                    && self.session_snapshot.answer_controls.stop == Some(generation) =>
            {
                self.session_command(SessionCommand::StopAnswer { generation });
            }
            PanelEvent::Action(action) if visible || matches!(action, ShellAction::Show) => {
                self.action(action)
            }
            // An answer request overtaken by Hide never reaches the meeting.
            // It counts as refused so the panel stops waiting for its answer.
            PanelEvent::Action(
                ShellAction::Ask { .. }
                | ShellAction::QuickAction { .. }
                | ShellAction::RetryAnswer { .. },
            ) => self.refuse_request(),
            PanelEvent::StartPrepared(start) if visible => self.start_prepared(start, None),
            PanelEvent::StartWithCloudSpeech { start, connection } if visible => {
                self.start_prepared(start, Some(connection))
            }
            PanelEvent::StartPrepared(_) | PanelEvent::StartWithCloudSpeech { .. } => {
                // A Start overtaken by Hide must not capture or leave the
                // retained setup page waiting for a helper that never started.
                self.session_changed = true;
            }
            PanelEvent::PublishCloudSpeech(request) if visible => self.set_cloud_speech(*request),
            PanelEvent::SetCloudSpeechSettings(_) | PanelEvent::PublishCloudSpeech(_) => {
                panel.replies.cloud_speech.get_or_insert_with(|| {
                    Err(
                        freely_mac_host::protocol::ApiAnswerSettingsFailure::Rejected(
                            "Reopen speech settings to verify the current connection.".into(),
                        ),
                    )
                });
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
            PanelEvent::SetAnswerLanguage { request_id, .. } => {
                panel
                    .replies
                    .answer_language
                    .get_or_insert((request_id, Err(LanguageSaveError::Busy)));
            }
            PanelEvent::SetWhisperLanguage { request_id, .. } => {
                panel
                    .replies
                    .whisper_language
                    .get_or_insert((request_id, Err(LanguageSaveError::Busy)));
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
            // A detailed answer asked for from a hidden or replaced answer
            // is never written, so the panel's request retires.
            PanelEvent::EditAnswer {
                edit: AnswerEdit::Detailed,
                ..
            } => self.refuse_request(),
            PanelEvent::MeetingAudio {
                revision,
                session_id,
                action,
                power_revision,
            } if (current == Some(revision)
                || (available
                    && panel.last_shown == Some(revision)
                    && matches!(
                        action,
                        MeetingAudioAction::Pause
                            | MeetingAudioAction::PauseSource(_)
                            | MeetingAudioAction::RevokeCloudSpeech
                    )))
                && action.session_id(&self.session_snapshot) == Some(session_id.as_str()) =>
            {
                self.meeting_audio(action, power_revision);
            }
            PanelEvent::PublishLocalAnswer {
                expected,
                connection,
            } if visible => self.set_local_answer(&expected, connection),
            PanelEvent::PublishApiAnswer {
                expected,
                selection,
            } if visible => self.set_api_answer(&expected, selection),
            event @ (PanelEvent::SetLocalAnswerSettings(_)
            | PanelEvent::SetApiAnswerSettings(_)
            | PanelEvent::ReuseApiAnswerSettings(_)
            | PanelEvent::ConfirmApiImageInput(_)
            | PanelEvent::PublishLocalAnswer { .. }
            | PanelEvent::PublishApiAnswer { .. }) => panel.replies.reject_while_closing(event),
            PanelEvent::SetCustomAnswerSettings(request) if visible => {
                self.set_custom_answer(request)
            }
            event @ PanelEvent::SetCustomAnswerSettings(_) => {
                panel.replies.reject_while_closing(event)
            }
            PanelEvent::SaveMeetingContext(edit) if panel.visible => self.set_meeting_context(edit),
            PanelEvent::ChatGptSettings {
                request_id,
                command,
            } => {
                // The plan handlers admit new requests only when presented.
                // Cancellation and stale-click failures must survive Hide.
                self.chatgpt_settings_request(request_id, command);
            }
            PanelEvent::CloseChatGptSettings => self.close_chatgpt_settings(),
            PanelEvent::GrokBuildSettings {
                request_id,
                command,
            } => self.grok_build_settings_request(request_id, command),
            PanelEvent::CloseGrokBuildSettings => self.close_grok_build_settings(),
            PanelEvent::ScreenContext(request) if visible => self.screen_request(request),
            PanelEvent::Presentation(request)
                if visible
                    || (before_hidden
                        && matches!(
                            request.action,
                            PresentationAction::Stop | PresentationAction::ClearAnswer
                        )) =>
            {
                self.presentation_request(request)
            }
            PanelEvent::PassiveResult(report) => self.passive = Some(report),
            _ => {}
        }
    }

    fn hidden_panel_event(&mut self, event: PanelEvent) {
        let Some(panel) = &mut self.panel else { return };
        if panel
            .closing
            .as_ref()
            .is_some_and(|closing| closing.acknowledged || closing.shutdown.forced())
        {
            return;
        }
        match event {
            PanelEvent::Hidden {
                revision,
                snapshot,
                completed_compact_drag,
                completed_expanded_drag,
            } => {
                if let Some(closing) = &mut panel.closing {
                    if revision != closing.revision {
                        return;
                    }
                    closing.acknowledged = true;
                    panel.visible = false;
                } else if !panel.acknowledge(revision, false) {
                    return;
                } else if let Some(proof) = self.hidden_idle_attempt.as_mut().filter(|proof| {
                    proof.hide_revision == revision && proof.panel_pid == panel.process.pid()
                }) {
                    proof.acknowledged_monotonic_ns = super::hide_acknowledgment_time();
                }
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
                    session.export_panel_revision = Some(panel.launch_revision);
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
