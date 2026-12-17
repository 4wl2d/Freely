//! Start the independent authenticated Plan owner before giving the meeting
//! process its relay. Late launch results can only retire their own lease.

use crate::host::{Event, Host, PlanOwnerProcess};
use freely_mac_host::plan_owner::{BindingFailure, Scope as PlanScope};
use freely_mac_host::protocol::SessionStatus;
use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::Instant;

impl Host {
    pub(in crate::host) fn check_plan_timeout(&mut self) {
        if self
            .plan_startup_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.fail_plan("ChatGPT Plan did not become ready in time.");
        }
    }

    pub(super) fn launch_plan_owner(&mut self, helper: PathBuf, scope: PlanScope) {
        let lease = scope.lease;
        let runtime = self.runtime.clone();
        let events = self.events.clone();
        let launched = thread::Builder::new()
            .name("freely-plan-owner-launch".into())
            .spawn(move || {
                let owner = PlanOwnerProcess::spawn(&helper, &runtime, scope, &events);
                let _ = events.send(Event::PlanOwnerLaunched(lease, owner));
            });
        if launched.is_err() {
            self.fail_plan("Could not launch the ChatGPT Plan owner.");
            return;
        }
        self.plan_launching = Some(lease);
    }

    pub(in crate::host) fn plan_owner_launched(
        &mut self,
        lease: [u8; 16],
        launched: io::Result<PlanOwnerProcess>,
    ) {
        if self.plan_launching != Some(lease) {
            return;
        }
        self.plan_launching = None;
        let current = !self.quitting
            && self.start_pending()
            && self
                .pending_plan()
                .is_some_and(|scope| scope.lease == lease);
        let admit = current
            && self
                .plan_startup_until
                .is_some_and(|until| Instant::now() < until);
        if current && !admit {
            self.fail_plan("ChatGPT Plan did not become ready in time.");
        }
        match launched {
            Ok(mut owner) => {
                let initialized = if admit {
                    owner.initialize()
                } else {
                    owner.end();
                    Ok(())
                };
                self.plan_owner = Some(owner);
                if initialized.is_err() {
                    self.fail_plan("Could not authenticate the installed ChatGPT Plan owner.");
                }
            }
            Err(error) if admit && error.kind() == io::ErrorKind::PermissionDenied => {
                self.fail_plan("Could not verify the ChatGPT meeting helper. Reinstall Freely from GitHub or choose transcription only.");
                self.session_snapshot.answer_access_denied = true;
            }
            Err(_) if admit => {
                self.fail_plan("Could not authenticate the installed ChatGPT Plan owner.")
            }
            Err(_) => {}
        }
    }

    pub(super) fn fail_plan(&mut self, error: &'static str) {
        self.end();
        if let Some(session) = self.session.as_mut().filter(|session| session.uses_plan) {
            session.plan_failure = Some(error);
        }
        self.session_snapshot.status = SessionStatus::Failed;
        self.session_snapshot.error = Some(error.into());
        self.session_changed = true;
    }

    pub(in crate::host) fn reap_plan_owner(&mut self) {
        let Some(owner) = &mut self.plan_owner else {
            return;
        };
        let result = owner.poll();
        let rejection = self
            .pending_start
            .as_ref()
            .and_then(|start| start.initialization.plan.as_ref())
            .and_then(|scope| owner.binding_failure(scope));
        let drained = owner.inference_drained();
        let live = owner.is_live();
        let finished = owner.finished();
        if let Some(session) = self.session.as_mut().filter(|session| session.uses_plan) {
            session.plan_drained |= drained;
        }
        if finished {
            self.plan_owner = None;
        }
        // The relay can reach EOF before the Session reader delivers a
        // successful Save and End receipt. Let that exact export finish first.
        if let Some(reason) = rejection {
            self.fail_plan(match reason {
                BindingFailure::Reconnect => "Reconnect the ChatGPT account and verify the model, or choose transcription only.",
                BindingFailure::Vault => "Unlock Keychain and try again. After an update, you may need to connect ChatGPT as a new account.",
                BindingFailure::RateLimited => "This ChatGPT plan reached a limit. Try later or choose transcription only.",
                BindingFailure::Unavailable => "Could not verify ChatGPT. Check your connection and try again, or choose transcription only.",
            });
            self.session_snapshot.answer_access_denied = reason == BindingFailure::Reconnect;
        } else if !live
            && (self.pending_plan().is_some()
                || self.session.as_ref().is_some_and(|session| {
                    session.uses_plan
                        && !session.ending()
                        && session.export_panel_revision.is_none()
                }))
        {
            self.fail_plan("The authenticated ChatGPT Plan owner disconnected.");
        } else if result.is_err() {
            self.error.get_or_insert_with(|| {
                "Could not confirm retirement of the ChatGPT Plan owner.".into()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{test_support::fixture_host, PendingStart};
    use freely_storage::ChatGptPlanAnswerSettings;
    use std::time::Duration;

    #[test]
    fn only_the_current_plan_launch_can_report_a_signing_failure() {
        let (mut host, _root) = fixture_host();
        let mut pending = PendingStart::default();
        pending.initialization.plan = Some(PlanScope {
            lease: [1; 16],
            revision: [2; 32],
            selected: ChatGptPlanAnswerSettings {
                account_id: "b4b3a6c7-56e9-4183-aa31-89986826c2d2".parse().unwrap(),
                model_slug: "fixture".into(),
            },
        });
        host.pending_start = Some(pending);
        host.plan_launching = Some([1; 16]);
        host.plan_startup_until = Some(Instant::now() + Duration::from_secs(10));
        let denied = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        host.plan_owner_launched([9; 16], denied());
        assert!(host.session_snapshot.error.is_none());
        assert!(!host.session_snapshot.answer_access_denied);
        host.plan_owner_launched([1; 16], denied());
        assert!(host
            .session_snapshot
            .error
            .as_deref()
            .unwrap()
            .contains("Reinstall Freely"));
        assert!(host.session_snapshot.answer_access_denied);
        assert!(!host.start_pending());
    }
}
