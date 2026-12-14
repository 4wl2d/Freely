//! Start the independent authenticated Plan owner before giving the meeting
//! process its relay. Late launch results can only retire their own lease.

use crate::host::{Event, Host, PlanOwnerProcess};
use freely_mac_host::plan_owner::Scope as PlanScope;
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
        if !live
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
