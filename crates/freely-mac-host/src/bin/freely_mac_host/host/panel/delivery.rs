//! Deliver ordered controls on the bounded writer queue. A full queue is
//! retried when its writer wakes the host. Closing always takes precedence.

use super::{replies::send_pending, DiagnosticsResponse, DisplayShareRecoveryCheck, Panel};
use crate::host::child::Delivery;
use crate::host::{DisplayShare, Host};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    DiagnosticsReply, DisplayShareRecovery, PanelCommand, ScreenContextRoute, ShortcutState,
    TranscriptExportError,
};

impl Host {
    pub(super) fn send_panel_commands(&mut self) {
        let Some(panel) = &mut self.panel else { return };
        if panel.is_closing() {
            panel.send_close();
            return;
        }

        panel.replies.send_connections(&panel.process);
        let sharing_inactive = self.shell.display_share() == DisplayShare::Inactive;
        if DESKTOP_RELEASE && panel.presented() && sharing_inactive {
            panel.send_recovery(self.hotkeys.recovery_available());
        }

        if panel.reveal_primary
            && panel.presented()
            && self.desired_visible
            && self.revision == panel.revision
            && sharing_inactive
            && panel.process.try_send(PanelCommand::RevealPrimary {
                revision: panel.revision,
            }) != Delivery::Full
        {
            panel.reveal_primary = false;
        }
        if self.panel_actions.focus_question
            && panel.presented()
            && panel.process.try_send(PanelCommand::FocusQuestion) != Delivery::Full
        {
            self.panel_actions.focus_question = false;
        }
        if self.panel_actions.probe_passive
            && panel.presented()
            && panel.process.try_send(PanelCommand::ProbePassive) != Delivery::Full
        {
            self.panel_actions.probe_passive = false;
        }
        if let Some(request_id) = self.meeting_ready {
            if panel
                .process
                .try_send(PanelCommand::MeetingStarted(request_id))
                != Delivery::Full
            {
                self.meeting_ready = None;
            }
        }
        if self.session_changed
            && self.meeting_ready.is_none()
            && panel.process.try_send(PanelCommand::Session {
                running: self.session.is_some(),
                snapshot: Box::new(self.session_snapshot.clone()),
            }) != Delivery::Full
        {
            self.session_changed = false;
        }
        if self.panel_actions.confirm_end
            && panel.presented()
            && !self.session_changed
            && panel.process.try_send(PanelCommand::ConfirmEnd) != Delivery::Full
        {
            self.panel_actions.confirm_end = false;
        }
        if self.panel_actions.show_answer
            && panel.presented()
            && !self.session_changed
            && panel.process.try_send(PanelCommand::ShowAnswer {
                asked: self.panel_actions.asked.clone(),
            }) != Delivery::Full
        {
            self.panel_actions.show_answer = false;
            self.panel_actions.asked = None;
        }

        panel.send_shortcut_status(
            DESKTOP_RELEASE.then(|| self.hotkeys.hint_shortcut_status()),
            self.hotkeys.toggle_shortcut_status(),
        );
        panel.replies.send_preferences(&panel.process);
        send_pending(
            &panel.process,
            &mut panel.export_failure,
            PanelCommand::TranscriptExportFailed,
        );
        panel.send_diagnostics(self.session.is_none() && self.pending_start.is_none());

        let current = sharing_inactive
            && self
                .session
                .as_ref()
                .is_some_and(|session| !session.ending());
        let session = current.then_some(&self.session_snapshot);
        panel.send_visual_replies(
            session.and_then(|snapshot| snapshot.screen_context.as_ref()),
            session
                .and_then(|snapshot| snapshot.presentation.as_ref())
                .map(|status| status.session_id.as_str()),
        );
    }
}

impl Panel {
    fn send_close(&mut self) {
        let Some(closing) = &mut self.closing else {
            return;
        };
        self.screen_reply = None;
        self.screen_request = None;
        self.screen_invalidation = None;
        self.presentation_reply = None;
        self.presentation_request = None;
        closing.shutdown.advance(
            &mut self.process,
            PanelCommand::Shutdown {
                revision: closing.revision,
            },
        );
        if closing.shutdown.sent() && !closing.shutdown.forced() {
            self.replies.send_connections(&self.process);
        }
    }

    fn send_recovery(&mut self, shortcuts_available: bool) {
        if !shortcuts_available && self.recovery_check.is_some() {
            self.recovery_check = Some(DisplayShareRecoveryCheck::default());
        }
        let check = self.recovery_check.as_ref();
        let status = DisplayShareRecovery {
            shortcuts_available,
            checking: check.is_some(),
            unlock_tested: check.is_some_and(|check| check.unlock_tested),
            show_tested: check.is_some_and(|check| check.show_tested),
        };
        if self.recovery_status_sent != Some(status)
            && self.process.try_send(PanelCommand::DisplayShareRecovery {
                revision: self.revision,
                status,
            }) != Delivery::Full
        {
            self.recovery_status_sent = Some(status);
        }
        if self.display_share_failed
            && self
                .process
                .try_send(PanelCommand::DisplaySharePreparationFailed {
                    revision: self.revision,
                })
                != Delivery::Full
        {
            self.display_share_failed = false;
        }
    }

    fn send_shortcut_status(&mut self, hint: Option<ShortcutState>, toggle: Option<ShortcutState>) {
        let send = |status: Option<ShortcutState>,
                    sent: &mut Option<ShortcutState>,
                    command: fn(ShortcutState) -> PanelCommand| {
            if let Some(status) = status.filter(|status| *sent != Some(*status)) {
                if self.process.try_send(command(status)) != Delivery::Full {
                    *sent = Some(status);
                }
            }
        };
        send(
            hint,
            &mut self.hint_shortcut_sent,
            PanelCommand::HintShortcutStatus,
        );
        send(
            toggle,
            &mut self.toggle_shortcut_sent,
            PanelCommand::ToggleShortcutStatus,
        );
    }

    fn send_diagnostics(&mut self, preparing: bool) {
        if let Some(response) = self.diagnostics_response {
            let command = match response {
                DiagnosticsResponse::Preparation {
                    request_id,
                    host_error,
                } if preparing => PanelCommand::PreparationDiagnostics {
                    request_id,
                    host_error,
                },
                DiagnosticsResponse::Preparation { request_id, .. } => {
                    PanelCommand::DiagnosticsResult(DiagnosticsReply {
                        request_id,
                        result: Err(TranscriptExportError::Unavailable),
                    })
                }
                DiagnosticsResponse::Result(reply) => PanelCommand::DiagnosticsResult(reply),
            };
            if self.process.try_send(command) != Delivery::Full {
                self.diagnostics_response = None;
            }
        }
    }

    fn send_visual_replies(
        &mut self,
        current_route: Option<&ScreenContextRoute>,
        presentation_session: Option<&str>,
    ) {
        if let Some(reply) = &self.screen_invalidation {
            if current_route != Some(&reply.route)
                || self
                    .process
                    .try_send(PanelCommand::ScreenContext(reply.clone()))
                    != Delivery::Full
            {
                self.screen_invalidation = None;
            }
        }
        if let Some(reply) = &self.screen_reply {
            if current_route != Some(&reply.route)
                || self
                    .process
                    .try_send(PanelCommand::ScreenContext(reply.clone()))
                    != Delivery::Full
            {
                self.screen_reply = None;
                self.screen_request = None;
            }
        }
        if let Some(reply) = &self.presentation_reply {
            let current = presentation_session == Some(reply.session_id.as_str());
            if !current
                || self
                    .process
                    .try_send(PanelCommand::Presentation(reply.clone()))
                    != Delivery::Full
            {
                self.presentation_reply = None;
                self.presentation_request = None;
            }
        }
    }
}
