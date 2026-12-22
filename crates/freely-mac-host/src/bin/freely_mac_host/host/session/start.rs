//! The pending transaction stays with the host until the helper lock is
//! acquired. Cancellation drops its context and the approved speech route
//! together, including while the authenticated owner is still starting.

use super::{empty_snapshot, Session};
use crate::host::settings::{save_meeting_preparation, CONNECTION_SETTINGS_UNCONFIRMED};
use crate::host::{DisplayShare, Event, Helper, Host, PlanOwnerProcess, Role};
use freely_mac_host::plan_owner::Scope as PlanScope;
use freely_mac_host::protocol::{
    MeetingLanguage, MeetingStart, MeetingStartId, SessionCommand, SessionInitialization,
    SessionStatus,
};
use freely_storage::CloudSpeechSettings;
use std::io;
use std::time::{Duration, Instant};

const PLAN_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// A preview start has no request ID or saved settings. Desktop always supplies
/// the committed settings revision and the exact requesting panel's token.
#[derive(Default)]
pub(in crate::host) struct PendingStart {
    pub(super) request_id: Option<MeetingStartId>,
    pub(super) initialization: Box<SessionInitialization>,
    /// The latest Ask or quick action made before the meeting had a process.
    pub(super) waiting_request: Option<SessionCommand>,
}

impl Host {
    pub(in crate::host) fn start_pending(&self) -> bool {
        self.pending_start.is_some() && self.session.is_none()
    }

    pub(in crate::host) fn pending_plan(&self) -> Option<&PlanScope> {
        self.pending_start.as_ref()?.initialization.plan.as_ref()
    }

    pub(in crate::host) fn start(&mut self) {
        if self.desktop_settings.is_some() {
            if self.session.is_none() {
                self.show(false);
            }
            return;
        }
        if self.preview_grok_retirement_unconfirmed {
            return;
        }
        if self.session.as_ref().is_none_or(|session| session.ending()) {
            self.pending_start = Some(PendingStart::default());
        }
    }

    pub(in crate::host) fn start_prepared(
        &mut self,
        start: MeetingStart,
        confirmed_speech: Option<CloudSpeechSettings>,
    ) {
        if self.quitting
            || self.pending_start.is_some()
            || self.session.is_some()
            || self.shell.display_share() != DisplayShare::Inactive
        {
            return;
        }
        self.session_snapshot.answer_access_denied = false;
        self.session_snapshot.rejected_speech_route = None;
        if self.connection_settings_unconfirmed {
            self.session_snapshot.error = Some(CONNECTION_SETTINGS_UNCONFIRMED.into());
            self.session_changed = true;
            return;
        }
        if self.grok_build_settings_busy() {
            self.session_snapshot.error = Some("Wait for Grok Build settings to finish.".into());
            self.session_changed = true;
            return;
        }
        let Some(store) = self.desktop_settings.as_ref() else {
            return;
        };
        self.panel_snapshot.transcription_only = start.transcription_only;
        if !start.context.is_valid() {
            self.session_snapshot.error = Some(match start.preparation.interface_language {
                MeetingLanguage::English => "Shorten the meeting notes or pinned facts.".into(),
                MeetingLanguage::Russian => "Сократите заметки или закреплённые факты.".into(),
            });
            self.session_changed = true;
            return;
        }
        let language = start.preparation.interface_language;
        let preparation = match save_meeting_preparation(
            store,
            start.preparation,
            confirmed_speech,
            start.transcription_only,
            start.reviewed_answer.as_deref(),
        ) {
            Ok(preparation) => preparation,
            Err(error) => {
                self.session_snapshot.error = Some(match (&error, language) {
                    (freely_storage::PreferencesError::AnswerSelectionChanged, MeetingLanguage::Russian) =>
                        "Подключение ИИ изменилось. Скройте и снова откройте Freely, чтобы проверить его, или выберите только расшифровку.".into(),
                    _ => error.to_string(),
                });
                self.session_changed = true;
                return;
            }
        };
        if preparation.plan.is_some()
            && self
                .panel
                .as_ref()
                .is_none_or(|panel| !panel.verified_for_plan)
        {
            self.session_snapshot.error = Some("Freely could not verify the ChatGPT panel. Reinstall Freely or choose transcription only.".into());
            self.session_snapshot.answer_access_denied = true;
            self.session_changed = true;
            return;
        }
        if preparation.plan.is_some()
            && (self.plan_owner.is_some() || self.plan_launching.is_some())
        {
            self.session_snapshot.error =
                Some("Wait for the previous ChatGPT Plan session to finish.".into());
            self.session_changed = true;
            return;
        }
        self.plan_startup_until = preparation
            .plan
            .as_ref()
            .map(|_| Instant::now() + PLAN_STARTUP_TIMEOUT);
        self.pending_start = Some(PendingStart {
            request_id: Some(start.request_id),
            initialization: Box::new(SessionInitialization {
                settings_revision: Some(preparation.settings_revision),
                transcription_only: start.transcription_only,
                cloud_speech: preparation.speech,
                plan: preparation.plan,
                context: start.context,
                ..Default::default()
            }),
            waiting_request: None,
        });
        if let Some(panel) = &mut self.panel {
            panel.ended_session_pid = None;
        }
    }

    fn settings_helpers_exited(&self) -> io::Result<bool> {
        Ok(self.chatgpt_setup.is_none()
            && !Role::ChatGptSettings.is_running(&self.runtime)?
            && self.grok_build_settings_exited()?)
    }

    pub(in crate::host) fn try_start_session(&mut self) {
        if !self.start_pending() || self.preview_grok_retirement_unconfirmed {
            return;
        }
        // A busy lock belongs to an exiting helper. A broken lock cannot
        // certify that the settings are safe to use, even after another poll.
        match self.settings_helpers_exited() {
            Ok(false) => return,
            Err(_) => {
                let message = "Could not verify that Freely's settings helpers exited.";
                if self.pending_plan().is_some() {
                    self.fail_plan(message);
                } else {
                    self.fail_start(message.into());
                }
                return;
            }
            Ok(true) => {}
        }
        let helper = self.session_executable();
        let uses_plan = self.pending_plan().is_some();
        let launched = if let Some(scope) = self.pending_plan() {
            match Role::Session.is_running(&self.runtime) {
                Ok(true) => return,
                Err(_) => {
                    self.fail_plan("Could not verify the previous Freely meeting exited.");
                    return;
                }
                Ok(false) => {}
            }
            if self.plan_owner.is_none() {
                if self.plan_launching.is_none() {
                    self.launch_plan_owner(helper, scope.clone());
                }
                return;
            }
            let Some(relay) = self
                .plan_owner
                .as_mut()
                .and_then(PlanOwnerProcess::take_prepared_relay)
            else {
                return;
            };
            Helper::spawn_plan_session(&helper, &self.runtime, &self.events, Event::Session, relay)
        } else {
            Helper::spawn(
                &helper,
                &self.runtime,
                Role::Session,
                &self.events,
                Event::Session,
            )
        };
        match launched {
            Ok(Some(process)) => {
                self.session_exit = None;
                self.adopt_session(process);
                if uses_plan
                    && self
                        .plan_owner
                        .as_mut()
                        .is_none_or(|owner| owner.begin().is_err())
                {
                    self.fail_plan("Could not start the authenticated ChatGPT Plan session.");
                }
            }
            Ok(None) if uses_plan => {
                self.fail_plan("Could not reserve the Freely meeting process.")
            }
            Ok(None) => return,
            Err(error) => {
                if uses_plan {
                    self.fail_plan("Could not start the authenticated ChatGPT Plan session.");
                    return;
                }
                self.fail_start(format!("Freely session launch: {error}"));
            }
        }
        self.session_changed = true;
    }

    /// The start now has its meeting process. A question asked before that
    /// moves on with it, and the panel opens where the answer will be.
    fn adopt_session(&mut self, process: Helper<SessionCommand>) {
        let pending = self.pending_start.take().expect("a start is pending");
        let transcription_only = pending.initialization.transcription_only;
        let asked = match &pending.waiting_request {
            Some(SessionCommand::Ask { question }) => Some(Some(question.clone())),
            Some(_) => Some(None),
            None => None,
        };
        self.session_snapshot = empty_snapshot(SessionStatus::Preparing);
        self.session_snapshot.transcription_only = transcription_only;
        self.session = Some(Session::new(process, pending));
        if let Some(asked) = asked.filter(|_| !transcription_only) {
            self.open_answer(asked);
        }
    }

    fn fail_start(&mut self, error: String) {
        self.pending_start = None;
        self.session_snapshot.status = SessionStatus::Failed;
        self.session_snapshot.error = Some(error);
        self.session_changed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::test_support::fixture_host;
    use crate::host::tests::visible_panel;
    use freely_mac_host::protocol::{
        MeetingQuickAction, PanelCommand, Route, SessionEvent, SessionSnapshot, ShellAction,
    };

    fn snapshot(status: SessionStatus) -> SessionEvent {
        SessionEvent::Snapshot(Box::new(SessionSnapshot {
            status,
            ..Default::default()
        }))
    }

    #[test]
    fn a_question_asked_before_the_meeting_has_a_process_is_answered_by_that_meeting() {
        let (mut host, _directory) = fixture_host();
        let (_pid, panel) = visible_panel(&mut host);
        host.pending_start = Some(PendingStart::default());
        host.panel_snapshot.route = Route::Transcript;
        panel.try_iter().for_each(drop);
        // Another settings helper or a ChatGPT Plan check may hold the start
        // for seconds. The page that shows its progress stays meanwhile.
        host.action(ShellAction::QuickAction {
            action: MeetingQuickAction::Hint,
        });
        host.action(ShellAction::Ask {
            question: "What is the budget?".into(),
        });
        assert!(host.start_pending());
        assert!(host.desired_visible);
        assert_eq!(host.panel_snapshot.route, Route::Transcript);
        assert!(!host.panel_actions.show_answer);

        let (process, session) = Helper::fixture();
        let pid = process.pid();
        host.adopt_session(process);
        assert_eq!(host.panel_snapshot.route, Route::Answer);
        assert!(host.panel_actions.show_answer);
        host.session_changed = true;
        host.reconcile().unwrap();
        assert!(panel.try_iter().any(|command| matches!(
            command,
            PanelCommand::ShowAnswer { asked: Some(question) } if question == "What is the budget?"
        )));
        assert!(matches!(
            session.try_recv(),
            Ok(SessionCommand::Initialize(_))
        ));
        assert!(session.try_recv().is_err());
        host.session_event(pid, snapshot(SessionStatus::Running));
        host.reconcile().unwrap();
        assert!(matches!(
            session.try_recv(),
            Ok(SessionCommand::Ask { question }) if question == "What is the budget?"
        ));
        assert!(session.try_recv().is_err());
        assert_eq!(host.session_snapshot.refusal_revision, 0);
    }

    #[test]
    fn a_question_leaves_with_a_cancelled_start_and_a_transcription_refuses_it() {
        let ask = || ShellAction::Ask {
            question: "What is the budget?".into(),
        };
        let (mut host, _directory) = fixture_host();
        let (_pid, _panel) = visible_panel(&mut host);
        host.pending_start = Some(PendingStart::default());
        host.action(ask());
        host.end();
        assert!(!host.start_pending());

        // The next meeting only transcribes. It never opens an empty Answer,
        // and it refuses a question instead of keeping it.
        let mut start = PendingStart::default();
        start.initialization.transcription_only = true;
        assert!(start.waiting_request.is_none());
        host.pending_start = Some(start);
        host.panel_snapshot.route = Route::Transcript;
        host.action(ask());
        let (process, session) = Helper::fixture();
        let pid = process.pid();
        host.adopt_session(process);
        assert_eq!(host.panel_snapshot.route, Route::Transcript);
        assert!(!host.panel_actions.show_answer);
        host.reconcile().unwrap();
        let SessionEvent::Snapshot(mut running) = snapshot(SessionStatus::Running) else {
            unreachable!()
        };
        running.transcription_only = true;
        host.session_event(pid, SessionEvent::Snapshot(running));
        host.reconcile().unwrap();
        assert!(session
            .try_iter()
            .all(|command| !matches!(command, SessionCommand::Ask { .. })));
        assert_eq!(host.session_snapshot.refusal_revision, 1);
    }
}
