//! Accept events only from the session we still own. Replies additionally
//! match the panel revision and the request that initiated them.

use crate::host::panel::DiagnosticsResponse;
use crate::host::{DisplayShare, Host};
use freely_mac_host::protocol::{SessionEvent, SessionStatus};

impl Host {
    pub(in crate::host) fn session_event(&mut self, pid: u32, event: SessionEvent) {
        let Some(session) = self
            .session
            .as_mut()
            .filter(|session| session.process.pid() == pid)
        else {
            return;
        };
        match event {
            SessionEvent::Snapshot(mut snapshot) => {
                session.awaiting_settings = false;
                // The coordinator clears the meeting contents on stop. Retain
                // its last access result until the owner can return to setup.
                if matches!(
                    snapshot.status,
                    SessionStatus::Stopped | SessionStatus::Stopping | SessionStatus::Failed
                ) {
                    snapshot.answer_access_denied |= self.session_snapshot.answer_access_denied;
                    snapshot.rejected_speech_route = snapshot
                        .rejected_speech_route
                        .or(self.session_snapshot.rejected_speech_route);
                }
                if let Some(error) = session.plan_failure {
                    snapshot.status = SessionStatus::Failed;
                    snapshot.error = Some(error.into());
                } else if session.ending()
                    && session.uses_plan
                    && snapshot.status == SessionStatus::Stopped
                {
                    snapshot.status = SessionStatus::Stopping;
                }
                if snapshot.capture_ready && !session.ending() {
                    if let Some(request_id) = session.start_request.take() {
                        if let Some(store) = self.desktop_settings.as_ref() {
                            if let Err(error) = crate::host::settings::confirm_first_capture(store)
                            {
                                self.error =
                                    Some(format!("Could not save setup completion: {error}"));
                            }
                        }
                        self.panel_snapshot.transcription_only = false;
                        self.meeting_ready = Some(request_id);
                    }
                }
                session.annotate_end_timeout(&mut snapshot);
                snapshot.refusal_revision = snapshot
                    .refusal_revision
                    .wrapping_add(session.refused_requests);
                self.session_snapshot = *snapshot;
                self.session_changed = true;
            }
            SessionEvent::HiddenIdleCaptureEnded => {
                session.hidden_idle_end_ack = session.ending()
                    && self.session_snapshot.capture_ready
                    && self.session_snapshot.status == SessionStatus::Stopped
                    && self.session_snapshot.error.is_none();
            }
            SessionEvent::GrokRetirementPending => session.grok_retirement_pending = true,
            SessionEvent::GrokRetirementConfirmed => session.grok_retirement_pending = false,
            SessionEvent::Action(action) => self.action(action),
            SessionEvent::TranscriptExportResult(Ok(())) => {
                if let Some(owner) = &mut self.plan_owner {
                    owner.end();
                }
                self.pending_start = None;
                self.panel_actions.confirm_end = false;
                session.request_end().sent = true;
                session.export_panel_revision = None;
            }
            SessionEvent::TranscriptExportResult(Err(error)) => {
                let owner = session.export_panel_revision.take();
                if let Some(panel) = self
                    .panel
                    .as_mut()
                    .filter(|panel| Some(panel.launch_revision) == owner && !panel.is_closing())
                {
                    panel.export_failure = Some(error);
                }
            }
            SessionEvent::DiagnosticsSaved {
                panel_revision,
                reply,
            } => {
                if let Some(panel) = self.panel.as_mut().filter(|panel| {
                    panel.revision == panel_revision
                        && panel.visible
                        && !panel.is_closing()
                        && panel.last_diagnostics_request == reply.request_id
                }) {
                    panel.diagnostics_response = Some(DiagnosticsResponse::Result(reply));
                }
            }
            SessionEvent::DisplayShareApplied { revision, active } => {
                if revision == self.ui_revision
                    && active == (self.shell.display_share() != DisplayShare::Inactive)
                {
                    session.ui_applied = Some(revision);
                }
            }
            SessionEvent::ScreenContext {
                panel_revision,
                reply,
            } => {
                if !session.ending()
                    && session.screen_owner == Some(panel_revision)
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self.session_snapshot.screen_context.as_ref() == Some(&reply.route)
                {
                    if let Some(panel) = self.panel.as_mut().filter(|panel| {
                        panel.revision == panel_revision
                            && panel.visible
                            && !panel.is_closing()
                            && (reply.request_id == 0
                                || panel.screen_request == Some(reply.request_id))
                    }) {
                        if reply.request_id == 0 {
                            panel.screen_invalidation = Some(reply);
                        } else {
                            panel.screen_reply = Some(reply);
                        }
                    }
                }
            }
            SessionEvent::Presentation {
                panel_revision,
                reply,
            } => {
                let current = !session.ending()
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session_snapshot
                        .presentation
                        .as_ref()
                        .is_some_and(|status| status.session_id == reply.session_id);
                if current {
                    if let Some(panel) = self.panel.as_mut().filter(|panel| {
                        panel.revision == panel_revision
                            && panel.visible
                            && !panel.is_closing()
                            && panel.presentation_request == Some(reply.request_id)
                    }) {
                        panel.presentation_reply = Some(reply);
                    }
                }
            }
        }
    }
}
