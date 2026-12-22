//! Lifecycle of one meeting process. The launch transaction in start
//! transfers its grants exactly once. The helper remains owned until its
//! event reader drains and the exact child is reaped.

mod events;
mod plan;
mod start;
pub(super) use start::PendingStart;

use super::{DisplayShare, Helper, Host, PlanOwnerProcess};
use crate::host::child::Delivery;
use crate::host::panel::preparation_snapshot;
use freely_mac_host::protocol::{
    AnswerEdit, MeetingQuickAction, MeetingStartId, PresentationRequest, Route, SessionCommand,
    SessionInitialization, SessionSnapshot, SessionStatus, ToggleShortcutState,
    GROK_RETIREMENT_UNCONFIRMED,
};
use freely_storage::InterfaceLanguage;
use std::io;
use std::time::{Duration, Instant};

const END_TIMEOUT: Duration = Duration::from_secs(2);

/// The service accepts only Initialize or End as its first command. In
/// particular, an audio hotkey can fire while the Plan owner is still starting.
enum Phase {
    Initializing(Box<SessionInitialization>),
    Initialized {
        ui_revision: u64,
        capture_privacy: bool,
    },
    Ending(EndRequest),
}

struct EndRequest {
    sent: bool,
    deadline: Instant,
    timeout_error: Option<&'static str>,
}

pub(super) struct Session {
    pub(super) process: Helper<SessionCommand>,
    phase: Phase,
    toggle_sent: Option<ToggleShortcutState>,
    hidden_idle_end_ack: bool,
    grok_retirement_pending: bool,
    pub(super) ui_applied: Option<u64>,
    pub(super) export_panel_revision: Option<u64>,
    pub(super) screen_owner: Option<u64>,
    pub(super) screen_revoke_pending: bool,
    pub(super) presentation_revoke: Option<(u64, PresentationRequest)>,
    pub(super) revoke_cloud_speech: bool,
    /// Answer requests this host refused before the meeting saw them. They
    /// add to the meeting's own count so the panel retires them as well.
    refused_requests: u64,
    /// The latest Ask or quick action made while the meeting was starting.
    /// It is sent once the meeting listens, or refused if it never does.
    waiting_request: Option<SessionCommand>,
    pub(super) uses_plan: bool,
    plan_drained: bool,
    plan_failure: Option<&'static str>,
    // Keep geometry writes suspended until the first snapshot, even after
    // handing the initialization message to the background pipe writer.
    pub(super) awaiting_settings: bool,
    start_request: Option<MeetingStartId>,
}

impl Session {
    pub(super) fn new(process: Helper<SessionCommand>, start: PendingStart) -> Self {
        Self {
            process,
            toggle_sent: None,
            hidden_idle_end_ack: false,
            grok_retirement_pending: false,
            ui_applied: None,
            export_panel_revision: None,
            screen_owner: None,
            screen_revoke_pending: false,
            presentation_revoke: None,
            revoke_cloud_speech: false,
            refused_requests: 0,
            waiting_request: start.waiting_request,
            uses_plan: start.initialization.plan.is_some(),
            plan_drained: false,
            plan_failure: None,
            awaiting_settings: start.initialization.settings_revision.is_some(),
            start_request: start.request_id,
            phase: Phase::Initializing(start.initialization),
        }
    }

    pub(super) fn ending(&self) -> bool {
        matches!(self.phase, Phase::Ending(_))
    }

    fn initializing(&self) -> bool {
        matches!(self.phase, Phase::Initializing(_))
    }

    fn request_end(&mut self) -> &mut EndRequest {
        if !self.ending() {
            self.phase = Phase::Ending(EndRequest {
                sent: false,
                deadline: Instant::now() + END_TIMEOUT,
                timeout_error: None,
            });
        }
        let Phase::Ending(end) = &mut self.phase else {
            unreachable!()
        };
        end
    }

    pub(super) fn end_deadline(&self) -> Option<Instant> {
        match &self.phase {
            Phase::Ending(end) if end.timeout_error.is_none() => Some(end.deadline),
            _ => None,
        }
    }

    fn timeout_error(&self) -> Option<&'static str> {
        match &self.phase {
            Phase::Ending(end) => end.timeout_error,
            _ => None,
        }
    }

    fn annotate_end_timeout(&self, snapshot: &mut SessionSnapshot) {
        if let Some(message) = self.timeout_error() {
            snapshot.error = Some(match snapshot.error.take() {
                Some(error) => format!("{message}\n{error}"),
                None => message.into(),
            });
        }
    }

    /// Return true only when the first command has been handed to the pipe.
    fn sync_control(
        &mut self,
        revision: u64,
        active: bool,
        capture_privacy: bool,
        plan_begun: bool,
    ) -> bool {
        match &mut self.phase {
            Phase::Initializing(initial) if !self.uses_plan || plan_begun => {
                initial.revision = revision;
                initial.display_share_active = active;
                initial.capture_privacy = capture_privacy;
                if self
                    .process
                    .try_send(SessionCommand::Initialize(initial.clone()))
                    == Delivery::Queued
                {
                    self.phase = Phase::Initialized {
                        ui_revision: revision,
                        capture_privacy,
                    };
                    return true;
                }
            }
            Phase::Initialized {
                ui_revision,
                capture_privacy: sent,
            } => {
                // The writer wakes us as it drains. Keep retrying the latest
                // choice without changing display-share acknowledgements.
                if *sent != capture_privacy
                    && self
                        .process
                        .try_send(SessionCommand::SetCapturePrivacy(capture_privacy))
                        == Delivery::Queued
                {
                    *sent = capture_privacy;
                }
                if *ui_revision != revision
                    && self
                        .process
                        .try_send(SessionCommand::SetDisplayShare { revision, active })
                        == Delivery::Queued
                {
                    *ui_revision = revision;
                }
            }
            Phase::Ending(end) if !end.sent => {
                end.sent = self.process.try_send(SessionCommand::End) != Delivery::Full;
            }
            _ => {}
        }
        false
    }
}

impl Host {
    pub(super) fn end(&mut self) {
        let cancelled_start = self.start_pending();
        if let Some(owner) = &mut self.plan_owner {
            owner.end();
        }
        self.pending_start = None;
        self.plan_startup_until = None;
        self.panel_actions.show_answer = false;
        self.panel_actions.confirm_end = false;
        if let Some(session) = &mut self.session {
            session.request_end();
        } else if cancelled_start {
            // Return the original preparation panel to its idle controls.
            self.session_snapshot = empty_snapshot(SessionStatus::Idle);
            self.session_changed = true;
        }
    }

    pub(super) fn quick_action(&mut self, action: MeetingQuickAction) {
        if !self.show_requested_answer(None) {
            // Never sent to the meeting, so counted here like the requests
            // the queue drops, and the panel stops waiting for an answer.
            self.refuse_request();
            return;
        }
        self.request_answer(SessionCommand::QuickAction { action });
    }

    /// A question asked from the panel, the launcher or Shortcuts. It is as
    /// deliberate as Hint, so the panel opens on the Answer where it can.
    /// The meeting still receives the question when the panel cannot show,
    /// and explains a refusal itself.
    pub(super) fn ask(&mut self, question: String) {
        self.show_requested_answer(Some(question.clone()));
        self.request_answer(SessionCommand::Ask { question });
    }

    /// The meeting cannot take a question until it listens, and drops one
    /// sent while it prepares. A request from Shortcuts, the launcher or the
    /// hotkey made before then waits here instead, and only the latest one
    /// is kept. It waits with the start itself while there is no meeting
    /// process, for example during a ChatGPT Plan check.
    fn request_answer(&mut self, command: SessionCommand) {
        let preparing = self.session_snapshot.status == SessionStatus::Preparing;
        match (self.session.as_mut(), self.pending_start.as_mut()) {
            (Some(session), _) if !session.ending() && (preparing || session.initializing()) => {
                session.waiting_request = Some(command);
            }
            (None, Some(start)) => start.waiting_request = Some(command),
            _ => self.session_command(command),
        }
    }

    /// Send the waiting request once the meeting has started. A meeting that
    /// was paused by then explains itself why it cannot answer. One that ends
    /// or fails first refuses the request, so nothing waits forever.
    fn deliver_waiting_request(&mut self) {
        let preparing = self.session_snapshot.status == SessionStatus::Preparing;
        let started = self.session_snapshot.status.is_active();
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let ending = session.ending();
        if !ending && (preparing || session.initializing()) {
            return;
        }
        match session.waiting_request.take() {
            Some(command) if started && !ending => self.session_command(command),
            Some(_) => self.refuse_request(),
            None => {}
        }
    }

    /// Open the expanded panel on the Answer for a deliberate request, so
    /// its progress, answer or refusal is on screen. False when the meeting
    /// has no answers, is ending, or the panel cannot be shown.
    fn show_requested_answer(&mut self, asked: Option<String>) -> bool {
        let answers = match (&self.session, &self.pending_start) {
            (Some(session), _) => !session.ending() && !self.session_snapshot.transcription_only,
            (None, Some(start)) => !start.initialization.transcription_only,
            (None, None) => false,
        };
        if !answers || !self.show(false) {
            return false;
        }
        if self.session.is_some() {
            self.open_answer(asked);
        }
        // Until there is a meeting, the panel shows how the start is going.
        true
    }

    fn open_answer(&mut self, asked: Option<String>) {
        self.panel_snapshot.route = Route::Answer;
        self.panel_snapshot.compact = false;
        self.panel_actions.show_answer = true;
        self.panel_actions.asked = asked;
    }

    pub(super) fn session_command(&mut self, command: SessionCommand) {
        let asks_for_answer = matches!(
            &command,
            SessionCommand::Ask { .. }
                | SessionCommand::QuickAction { .. }
                | SessionCommand::RetryAnswer { .. }
                | SessionCommand::EditAnswer {
                    edit: AnswerEdit::Detailed,
                    ..
                }
        );
        if let Some(session) = self
            .session
            .as_ref()
            .filter(|session| matches!(session.phase, Phase::Initialized { .. }))
        {
            let delivered = if asks_for_answer && self.session_snapshot.transcription_only {
                // A meeting that only transcribes has no answers to give.
                false
            } else if asks_for_answer
                && (session.screen_revoke_pending
                    || session.screen_owner.is_some_and(|owner| {
                        self.shell.display_share() != DisplayShare::Inactive
                            || self.panel.as_ref().is_none_or(|panel| {
                                panel.revision != owner || !panel.visible || panel.is_closing()
                            })
                    }))
            {
                self.error =
                    Some("Freely is revoking screen context. Try the question again.".into());
                false
            } else {
                match session.process.try_send(command) {
                    Delivery::Queued => true,
                    Delivery::Full => {
                        self.error = Some("Freely session is busy".into());
                        false
                    }
                    Delivery::Closed => {
                        self.error = Some("Freely session IPC: broken pipe".into());
                        false
                    }
                }
            };
            if asks_for_answer && !delivered {
                self.refuse_request();
            }
        } else if asks_for_answer {
            // A meeting that is not running yet, or is ending, never sees it.
            self.refuse_request();
        }
    }

    /// Count a request the meeting never received, as the meeting counts
    /// its own refusals, so the panel stops waiting for its answer.
    pub(in crate::host) fn refuse_request(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.refused_requests = session.refused_requests.wrapping_add(1);
            self.session_snapshot.refusal_revision =
                self.session_snapshot.refusal_revision.wrapping_add(1);
            self.session_changed = true;
        }
    }

    pub(super) fn reconcile_session(&mut self) {
        let Some(session) = &mut self.session else {
            return;
        };
        let active = self.shell.display_share() != DisplayShare::Inactive;
        let plan_begun = self
            .plan_owner
            .as_ref()
            .is_some_and(PlanOwnerProcess::begun);
        if session.sync_control(self.ui_revision, active, self.capture_privacy, plan_begun) {
            self.plan_startup_until = None;
        }
        self.deliver_waiting_request();
        let Some(session) = &mut self.session else {
            return;
        };
        if session.revoke_cloud_speech
            && (session.ending()
                || session.process.try_send(SessionCommand::RevokeCloudSpeech) != Delivery::Full)
        {
            session.revoke_cloud_speech = false;
        }
        if let Some(panel_revision) = session.screen_owner {
            let still_visible = !session.ending()
                && self.shell.display_share() == DisplayShare::Inactive
                && self.panel.as_ref().is_some_and(|panel| {
                    panel.revision == panel_revision && panel.visible && !panel.is_closing()
                });
            if (!still_visible || session.screen_revoke_pending)
                && session
                    .process
                    .try_send(SessionCommand::RevokeScreenContext {
                        panel_revision,
                        retire_panel: !still_visible,
                    })
                    != Delivery::Full
            {
                session.screen_owner = None;
                session.screen_revoke_pending = false;
            }
        }
        if let Some((panel_revision, request)) = &session.presentation_revoke {
            let inactive = session.ending() || self.shell.display_share() != DisplayShare::Inactive;
            if inactive
                || session.process.try_send(SessionCommand::Presentation {
                    panel_revision: *panel_revision,
                    request: request.clone(),
                }) != Delivery::Full
            {
                session.presentation_revoke = None;
            }
        }
        // The meeting owns its own status item. Send live changes only after
        // initialization and after privacy controls on the bounded pipe.
        if !active && matches!(session.phase, Phase::Initialized { .. }) {
            if let Some(toggle) = self.hotkeys.toggle_shortcut_status() {
                if session.toggle_sent != Some(toggle)
                    && (toggle.chord.is_some() || session.toggle_sent.is_some())
                    && session
                        .process
                        .try_send(SessionCommand::ToggleShortcutStatus(toggle))
                        == Delivery::Queued
                {
                    session.toggle_sent = Some(toggle);
                }
            }
        }
    }

    pub(super) fn reap_session(&mut self) -> io::Result<()> {
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        let process = session.process.try_wait();
        // Sample after polling so a late exit cannot certify the deadline.
        let observed_at = Instant::now();
        if session
            .end_deadline()
            .is_some_and(|until| observed_at >= until)
        {
            let language = self
                .desktop_settings
                .as_ref()
                .and_then(|store| store.read_existing().ok())
                .map(|settings| settings.interface_language);
            session.request_end().timeout_error = Some(match language {
                Some(InterfaceLanguage::Russian) => "Завершение встречи заняло больше двух секунд.",
                _ => "Meeting cleanup exceeded two seconds.",
            });
            session.annotate_end_timeout(&mut self.session_snapshot);
            self.session_changed = true;
        }
        let Some(process) = process? else {
            return Ok(());
        };
        if session.uses_plan {
            self.plan_startup_until = None;
            if let Some(owner) = &mut self.plan_owner {
                owner.end();
            }
            if !session.plan_drained && session.timeout_error().is_none() {
                session.request_end();
                return Ok(());
            }
            if !session.plan_drained {
                self.session_snapshot.error.get_or_insert_with(|| {
                    "Could not confirm that ChatGPT Plan stopped sending requests.".into()
                });
            }
        }
        // The helper reader drains all owner events before try_wait returns.
        if session.grok_retirement_pending {
            // Desktop can verify exact group receipts on a later Grok start.
            self.preview_grok_retirement_unconfirmed = self.desktop_settings.is_none();
            self.pending_start = None;
            if let Some(panel) = &mut self.panel {
                panel.ended_session_pid = None;
            }
            self.hidden_idle_attempt = None;
            self.session_snapshot.error = Some(GROK_RETIREMENT_UNCONFIRMED.into());
            session.annotate_end_timeout(&mut self.session_snapshot);
        }
        let stopped_cleanly = process.code == Some(0)
            && !session.grok_retirement_pending
            && session.plan_failure.is_none()
            && (!session.uses_plan
                || (session.plan_drained && session.export_panel_revision.is_none()));
        if stopped_cleanly
            && session.hidden_idle_end_ack
            && session.timeout_error().is_none()
            && !self.quitting
            && self.desired_visible
        {
            if let Some(panel) = self
                .panel
                .as_mut()
                .filter(|panel| panel.visible && !panel.is_closing())
            {
                self.hidden_idle_end_generation += 1;
                panel.ended_session_pid = Some(process.pid);
            }
        }
        if !stopped_cleanly {
            self.session_snapshot.status = SessionStatus::Failed;
            self.session_snapshot
                .error
                .get_or_insert_with(|| "Freely session exited unexpectedly".into());
        }
        if self.desktop_settings.is_some() {
            self.panel_snapshot =
                preparation_snapshot(&self.panel_snapshot, session.start_request.is_none());
            self.session_snapshot = SessionSnapshot {
                answer_access_denied: self.session_snapshot.answer_access_denied,
                rejected_speech_route: self.session_snapshot.rejected_speech_route,
                status: if stopped_cleanly {
                    SessionStatus::Stopped
                } else {
                    SessionStatus::Failed
                },
                error: self.session_snapshot.error.take(),
                ..Default::default()
            };
        }
        self.session_exit = Some(process);
        self.session = None;
        self.panel_actions.show_answer = false;
        self.panel_actions.confirm_end = false;
        self.session_changed = true;
        Ok(())
    }
}

pub(super) fn empty_snapshot(status: SessionStatus) -> SessionSnapshot {
    SessionSnapshot {
        status,
        ..SessionSnapshot::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::test_support::fixture_host;
    use freely_mac_host::{plan_owner::Scope, protocol::ShellAction};
    use freely_storage::ChatGptPlanAnswerSettings;

    #[cfg(feature = "desktop-release")]
    #[test]
    fn meeting_menu_retries_only_the_latest_toggle_after_backpressure() {
        use freely_storage::DesktopSettings;
        let (mut host, _directory) = fixture_host();
        let (process, commands) = Helper::fixture();
        host.session = Some(Session::new(process, PendingStart::default()));
        host.reconcile_session();
        assert!(matches!(
            commands.try_recv(),
            Ok(SessionCommand::Initialize(_))
        ));
        let session = host.session.as_ref().unwrap();
        while session.process.try_send(SessionCommand::RevokeCloudSpeech) == Delivery::Queued {}
        // The fixture never enables the actual keyboard tap or Carbon.
        host.hotkeys
            .replace_bindings(&DesktopSettings::default().preferences.shortcuts);
        host.reconcile_session();
        assert!(commands
            .try_iter()
            .all(|c| matches!(c, SessionCommand::RevokeCloudSpeech)));
        host.reconcile_session();
        assert!(
            matches!(commands.try_recv(), Ok(SessionCommand::ToggleShortcutStatus(state))
            if Some(state) == host.hotkeys.toggle_shortcut_status())
        );
        host.reconcile_session();
        assert!(commands.try_recv().is_err());
        host.hotkeys.replace_bindings(&[]);
        host.reconcile_session();
        assert!(
            matches!(commands.try_recv(), Ok(SessionCommand::ToggleShortcutStatus(state))
            if state.chord.is_none())
        );
    }

    #[test]
    fn early_audio_shortcut_cannot_preempt_plan_session_initialization() {
        let (mut host, _directory) = fixture_host();
        let (process, commands) = Helper::fixture();
        let mut pending = PendingStart::default();
        pending.initialization.plan = Some(Scope {
            lease: [1; 16],
            revision: [2; 32],
            selected: ChatGptPlanAnswerSettings {
                account_id: "b4b3a6c7-56e9-4183-aa31-89986826c2d2".parse().unwrap(),
                model_slug: "fixture".into(),
            },
        });
        host.session = Some(Session::new(process, pending));
        host.reconcile().unwrap();
        host.action(ShellAction::ToggleMicrophone);
        assert!(commands.try_recv().is_err());
        host.end();
        host.reconcile().unwrap();
        assert!(matches!(commands.try_recv(), Ok(SessionCommand::End)));
    }
}
