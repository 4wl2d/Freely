//! Commands allowed by the current session snapshot and route. A command
//! identity must not change merely because the microphone level changed.
use super::PanelView;
use crate::native::meeting_accessibility::{
    AnswerControl, MeetingAudioControl, MeetingAudioRetryControl,
};
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    AnswerGenerationId, AnswerRetry, MeetingAudioAction, MeetingAudioSource, PresentationPhase,
    PresentationStatus, Route, ScreenContextRoute, SessionSnapshot, SessionStatus,
};
use gpui::px;
use uuid::Uuid;

impl PanelView {
    pub(crate) fn screen_context_route(&self) -> Option<&ScreenContextRoute> {
        if self.session_running
            && !self.session.transcription_only
            && self.end_confirmation.is_none()
        {
            self.session.screen_context.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn can_quick_actions(&self) -> bool {
        self.session_running
            && !self.session.transcription_only
            && self.preparation.is_some()
            && self.session.status.accepts_questions()
            && self.end_confirmation.is_none()
            && !self.screen_picker.blocks_questions()
    }

    pub(crate) fn question_session(&self) -> Option<Uuid> {
        self.session
            .active_session_id()
            .and_then(|id| id.parse().ok())
    }

    pub(crate) fn can_submit_draft(&self, session: Option<Uuid>) -> bool {
        self.session_running
            && !self.session.transcription_only
            && !self.compact_meeting
            && self.end_confirmation.is_none()
            && !self.screen_picker.blocks_questions()
            && (self.preparation.is_none() || session.is_some())
            && self.session.status.accepts_questions()
            && session == self.question_session()
    }

    pub(crate) fn can_collapse_meeting(&self) -> bool {
        self.session_running
            && self.preparation.is_some()
            && self.end_confirmation.is_none()
            && !self.diagnostics_in_progress()
            && !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
    }

    pub(crate) fn meeting_audio_control(
        &self,
        action: MeetingAudioAction,
    ) -> Option<MeetingAudioControl> {
        if !self.session_running
            || self.settings.is_some()
            || (action != MeetingAudioAction::RevokeCloudSpeech && !self.can_collapse_meeting())
            || (self.compact_meeting
                && matches!(
                    action,
                    MeetingAudioAction::PauseSource(_) | MeetingAudioAction::ResumeSource(_)
                ))
        {
            return None;
        }
        Some(MeetingAudioControl {
            session: action.session_id(&self.session)?.parse().ok()?,
            action,
            revision: self.meeting_audio_revision,
            power_revision: if action == MeetingAudioAction::RevokeCloudSpeech {
                0
            } else {
                self.session.power_revision
            },
            compact: self.compact_meeting,
        })
    }

    pub(crate) fn meeting_audio_retry_control(
        &self,
        source: MeetingAudioSource,
    ) -> Option<MeetingAudioRetryControl> {
        if !self.session_running
            || self.preparation.is_none()
            || self.settings.is_some()
            || self.compact_meeting
            || self.end_confirmation.is_some()
            || self.diagnostics_in_progress()
            || self.screen_picker.is_open()
        {
            return None;
        }
        let session_id = self.session.active_session_id()?;
        self.session
            .audio_source_retries
            .iter()
            .find(|retry| retry.source == source && retry.session_id == session_id)?;
        Some(MeetingAudioRetryControl {
            session: session_id.parse().ok()?,
            source,
            revision: self.audio_retry_revision,
        })
    }

    pub(super) fn can_control_answer(&self) -> bool {
        self.session_running
            && self.session.status.is_active()
            && !self.session.transcription_only
            && matches!(self.route, Route::Answer)
            && self.end_confirmation.is_none()
            && !self.presentation_picker.is_open()
            && !self.screen_picker.blocks_questions()
    }

    pub(crate) fn can_stop_answer(&self, generation: AnswerGenerationId) -> bool {
        self.can_control_answer() && self.session.answer_controls.stop == Some(generation)
    }

    pub(crate) fn answer_control(&self, action: AnswerAction) -> Option<AnswerControl> {
        if !self.can_control_answer()
            || self.compact_meeting
            || self.session.system_paused
            || self.diagnostics_in_progress()
            || self.screen_picker.is_open()
            || (action == AnswerAction::Clear && self.session.answer_controls.stop.is_some())
            || (action != AnswerAction::Copy && self.session.status == SessionStatus::Paused)
        {
            return None;
        }
        let controls = self.session.answer_controls;
        let generation = controls.displayed?;
        action
            .available(&self.session.answer, controls.frozen, controls.can_detail)
            .then_some(AnswerControl::Displayed(action, generation))
    }

    pub(crate) fn can_retry_answer(&self, retry: AnswerRetry) -> bool {
        self.can_control_answer()
            && !self.session.answer_controls.frozen
            && self.session.status.accepts_questions()
            && self.session.answer_controls.retry == Some(retry)
            && (!matches!(retry, AnswerRetry::Screen(_)) || self.screen_context_route().is_some())
    }

    pub(crate) fn presentation_status(&self) -> Option<&PresentationStatus> {
        if self.session_running && self.end_confirmation.is_none() {
            self.session.presentation.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn presentation_answer_id(&self) -> Option<&str> {
        if !matches!(self.route, Route::Answer)
            || self.screen_picker.is_open()
            || self.session.answer.trim().is_empty()
        {
            return None;
        }
        self.presentation_status()
            .filter(|status| status.phase == PresentationPhase::Live)
            .and_then(|status| status.current_answer_id.as_deref())
    }

    pub fn update_session(&mut self, running: bool, snapshot: SessionSnapshot) -> bool {
        // A quiet interval after hearing the call is normal. Keep evidence
        // through Hide, but do not carry it into a different meeting.
        self.system_audio_seen = running
            && (super::audio::has_system_signal(&snapshot)
                || (self.system_audio_seen
                    && self.session_running
                    && self.session.diagnostics_session_id == snapshot.diagnostics_session_id));
        // Only consume a refusal for the route frozen by our own outstanding
        // start or meeting. Replaying a terminal snapshot after reconnect must
        // never reject a replacement key. A live meeting can still retry.
        if !running
            && (self.session_running
                || self
                    .preparation
                    .as_ref()
                    .is_some_and(|prep| prep.submitting))
        {
            if let Some(route) = snapshot.rejected_speech_route {
                self.cloud_speech.reject_start(route);
            }
        }
        if !running && snapshot.answer_access_denied && !snapshot.transcription_only {
            let answering = if self.session_running {
                !self.session.transcription_only
            } else {
                self.preparation
                    .as_ref()
                    .is_some_and(|prep| prep.submitting && !prep.transcription_only)
            };
            if answering {
                if let Some(api) = &mut self.api_answers {
                    api.reject_saved();
                }
                if let Some(local) = &mut self.local_answers {
                    local.reject_saved();
                }
                self.custom_answers.reject_saved();
                self.chatgpt_settings.reject_saved();
                self.grok_build_settings.reject_saved();
            }
        }
        if running {
            self.cloud_speech.cancel_start();
            if !self.session_running {
                self.settings_error = false;
            }
        }
        self.presentation_picker
            .update_session(snapshot.presentation.as_ref().filter(|_| running));
        let export_expired = self.reconcile_export(running, &snapshot);
        if let Some(prep) = &mut self.preparation {
            if running && !self.session_running {
                prep.session_started();
            } else if !running && self.session_running {
                prep.session_ended();
            }
            if !running {
                prep.submitting = false;
            }
        }
        if running
            && snapshot.transcription_only
            && (!self.session_running || !self.session.transcription_only)
        {
            self.select_route(Route::Transcript);
        } else if !running && self.session_running && self.preparation.is_some() {
            self.select_route(Route::Answer);
        }
        if self.session.diagnostics_session_id != snapshot.diagnostics_session_id
            || self.session.status != snapshot.status
            || self.session.cloud_speech_active != snapshot.cloud_speech_active
            || [
                MeetingAudioSource::Microphone,
                MeetingAudioSource::SystemAudio,
            ]
            .into_iter()
            .any(|source| self.session.source_action(source) != snapshot.source_action(source))
        {
            self.meeting_audio_revision = self.meeting_audio_revision.wrapping_add(1);
        }
        if self.session.audio_source_retries != snapshot.audio_source_retries {
            self.audio_retry_revision = self.audio_retry_revision.wrapping_add(1);
        }
        self.reconcile_selection(running, &snapshot);
        if running
            && self.selection.is_none()
            && self.session.transcript != snapshot.transcript
            && self.scroll.offset().y + self.scroll.max_offset().height <= px(1.0)
        {
            // Follow new words only when the reader was already at the bottom.
            self.jump_to_latest();
        }
        self.session = snapshot;
        self.session_running = running;
        !running || export_expired
    }
}
