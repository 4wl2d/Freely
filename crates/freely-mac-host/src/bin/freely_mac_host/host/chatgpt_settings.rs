use super::child::Shutdown;
use super::{Event, Helper, Host, Role, HIDE_TIMEOUT};
use crate::host::child::Delivery;
use freely_mac_host::protocol::{
    ChatGptSettingsCommand, ChatGptSettingsEvent, ChatGptSettingsFailure, PanelCommand,
};
use std::io;
use std::time::{Duration, Instant};

const MAX_REPLIES: usize = 4;
const SETTINGS_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct ChatGptSetup {
    helper: Helper<ChatGptSettingsCommand>,
    panel_pid: u32,
    pending: Option<PendingRequest>,
    closing: Option<Shutdown>,
}

struct PendingRequest {
    id: u64,
    sign_in: bool,
    opened: bool,
    cancel_requested: bool,
    cancel_sent: bool,
}

impl PendingRequest {
    fn accept_authorization(&mut self) -> bool {
        if !self.sign_in || self.opened || self.cancel_requested {
            return false;
        }
        self.opened = true;
        true
    }
}

fn discard_browser_link(panel: &mut super::Panel, request_id: u64) -> bool {
    let before = panel.chatgpt_replies.len();
    panel.chatgpt_replies.retain(|(id, event)| {
        *id != request_id || !matches!(event, ChatGptSettingsEvent::BrowserAuthorization { .. })
    });
    panel.chatgpt_replies.len() != before
}

impl ChatGptSetup {
    pub(super) fn is_drained(&self) -> bool {
        self.helper.drained
    }

    pub(super) fn close_deadline(&self) -> Option<Instant> {
        self.closing.as_ref().and_then(Shutdown::deadline)
    }
}

impl Host {
    pub(super) fn chatgpt_settings_request(
        &mut self,
        request_id: u64,
        command: ChatGptSettingsCommand,
    ) {
        let Some(panel_pid) = self.settings_panel_owner() else {
            return;
        };
        if matches!(&command, ChatGptSettingsCommand::Close) {
            self.close_chatgpt_settings();
            return;
        }
        if let Some(setup) = self
            .chatgpt_setup
            .as_mut()
            .filter(|setup| setup.panel_pid == panel_pid && setup.closing.is_none())
        {
            if let Some(pending) = setup
                .pending
                .as_mut()
                .filter(|pending| pending.id == request_id)
            {
                if pending.sign_in && matches!(&command, ChatGptSettingsCommand::CancelPending) {
                    pending.cancel_requested = true;
                    if let Some(panel) = &mut self.panel {
                        discard_browser_link(panel, request_id);
                    }
                }
                return;
            }
        }
        let visible = self.settings_panel_visible();
        let executable = self.session_executable();
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        if request_id <= panel.last_chatgpt_request {
            return;
        }
        panel.last_chatgpt_request = request_id;
        if !visible {
            self.push_chatgpt_reply(request_id, failed());
            return;
        }
        if !panel.verified_for_plan {
            self.push_chatgpt_reply(request_id, unverified());
            return;
        }
        if self.plan_owner.is_some() || self.plan_launching.is_some() {
            // This visible panel can retry once the account lease is released.
            panel.chatgpt_replies.retain(|(id, _)| *id == request_id);
            self.push_chatgpt_reply(
                request_id,
                ChatGptSettingsEvent::Failed {
                    message: ChatGptSettingsFailure::PlanFinishing,
                },
            );
            return;
        }
        if self.chatgpt_setup.is_none() {
            match Helper::spawn(
                &executable,
                &self.runtime,
                Role::ChatGptSettings,
                &self.events,
                Event::ChatGptSettings,
            ) {
                Ok(Some(helper)) => {
                    self.chatgpt_setup = Some(ChatGptSetup {
                        helper,
                        panel_pid,
                        pending: None,
                        closing: None,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    self.push_chatgpt_reply(request_id, unverified());
                    return;
                }
                _ => {
                    self.push_chatgpt_reply(request_id, failed());
                    return;
                }
            }
        }
        let Some(setup) = self.chatgpt_setup.as_mut().filter(|setup| {
            setup.panel_pid == panel_pid && setup.closing.is_none() && setup.pending.is_none()
        }) else {
            self.push_chatgpt_reply(request_id, failed());
            return;
        };
        let sign_in = matches!(
            &command,
            ChatGptSettingsCommand::BeginNewAccount
                | ChatGptSettingsCommand::ResumePending
                | ChatGptSettingsCommand::Reauthorize { .. }
        );
        if setup.helper.try_send(command) == Delivery::Queued {
            setup.pending = Some(PendingRequest {
                id: request_id,
                sign_in,
                opened: false,
                cancel_requested: false,
                cancel_sent: false,
            });
        } else {
            self.push_chatgpt_reply(request_id, failed());
        }
    }

    pub(super) fn chatgpt_settings_event(&mut self, pid: u32, event: ChatGptSettingsEvent) {
        let Some(panel_pid) = self.settings_panel_owner() else {
            return;
        };
        let Some(setup) = self.chatgpt_setup.as_mut().filter(|setup| {
            setup.helper.pid() == pid && setup.panel_pid == panel_pid && setup.closing.is_none()
        }) else {
            return;
        };
        let Some(pending) = setup.pending.as_mut() else {
            return;
        };
        let request_id = pending.id;
        if matches!(&event, ChatGptSettingsEvent::BrowserAuthorization { .. }) {
            if !pending.accept_authorization() {
                return;
            }
        } else {
            // The helper may have timed out while its link was waiting in a
            // full queue. A terminal event invalidates that link immediately.
            if let Some(panel) = &mut self.panel {
                discard_browser_link(panel, request_id);
            }
            setup.pending = None;
        }
        self.push_chatgpt_reply(request_id, event);
    }

    pub(super) fn chatgpt_settings_drained(&mut self, pid: u32) {
        if let Some(setup) = self
            .chatgpt_setup
            .as_mut()
            .filter(|setup| setup.helper.pid() == pid)
        {
            setup.helper.drained = true;
            if let Some(panel) = self
                .panel
                .as_mut()
                .filter(|panel| panel.process.pid() == setup.panel_pid)
            {
                panel.chatgpt_replies.retain(|(_, event)| {
                    !matches!(event, ChatGptSettingsEvent::BrowserAuthorization { .. })
                });
            }
        }
    }

    pub(super) fn close_chatgpt_settings(&mut self) {
        if let Some(panel) = &mut self.panel {
            panel.chatgpt_replies.clear();
        }
        let timeout =
            if self.quitting || self.shell.display_share() != super::DisplayShare::Inactive {
                HIDE_TIMEOUT
            } else {
                SETTINGS_CLOSE_TIMEOUT
            };
        if let Some(setup) = &mut self.chatgpt_setup {
            Shutdown::request(&mut setup.closing, timeout);
        }
    }

    pub(super) fn reconcile_chatgpt_settings(&mut self) {
        let owner = self.settings_panel_owner();
        let visible = self.settings_panel_visible();
        if owner.is_none()
            || self
                .chatgpt_setup
                .as_ref()
                .is_some_and(|setup| Some(setup.panel_pid) != owner)
        {
            self.close_chatgpt_settings();
        }
        if let Some(setup) = &mut self.chatgpt_setup {
            if let Some(closing) = &mut setup.closing {
                closing.advance(&mut setup.helper, ChatGptSettingsCommand::Close);
            } else if let Some(pending) = &mut setup.pending {
                if !visible && pending.sign_in {
                    // A browser already opened by the user may finish. Never
                    // launch a queued or late authorization link after Hide.
                    if let Some(panel) = &mut self.panel {
                        let withheld = discard_browser_link(panel, pending.id);
                        pending.cancel_requested |= !pending.opened || withheld;
                    }
                }
                if pending.cancel_requested && !pending.cancel_sent {
                    pending.cancel_sent =
                        setup.helper.try_send(ChatGptSettingsCommand::CancelPending)
                            != Delivery::Full;
                }
            }
        }
        if let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| visible && Some(panel.process.pid()) == owner)
        {
            while let Some((request_id, event)) = panel.chatgpt_replies.front() {
                if panel.process.try_send(PanelCommand::ChatGptSettings {
                    request_id: *request_id,
                    event: event.clone(),
                }) == Delivery::Full
                {
                    break;
                }
                panel.chatgpt_replies.pop_front();
            }
        }
    }

    pub(super) fn reap_chatgpt_settings(&mut self) -> io::Result<()> {
        let Some(setup) = &mut self.chatgpt_setup else {
            return Ok(());
        };
        if setup.helper.try_wait()?.is_none() {
            return Ok(());
        }
        let Some(setup) = self.chatgpt_setup.take() else {
            return Ok(());
        };
        if setup.closing.is_none() && self.settings_panel_owner() == Some(setup.panel_pid) {
            if let Some(pending) = setup.pending {
                self.push_chatgpt_reply(pending.id, failed());
            }
        }
        Ok(())
    }

    fn push_chatgpt_reply(&mut self, id: u64, event: ChatGptSettingsEvent) {
        if let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| panel.chatgpt_replies.len() < MAX_REPLIES)
        {
            panel.chatgpt_replies.push_back((id, event));
        }
    }
}

fn unverified() -> ChatGptSettingsEvent {
    ChatGptSettingsEvent::Failed {
        message: ChatGptSettingsFailure::SignedBuildRequired,
    }
}

fn failed() -> ChatGptSettingsEvent {
    ChatGptSettingsEvent::Failed {
        message: ChatGptSettingsFailure::HostUnavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "desktop-release")]
    #[test]
    fn unverified_panel_cannot_start_sign_in_or_receive_an_account() {
        use crate::host::{test_support::fixture_host, tests::visible_panel};
        let (mut host, _dir) = fixture_host();
        let (_, panel) = visible_panel(&mut host);
        host.panel.as_mut().unwrap().verified_for_plan = false;
        host.chatgpt_settings_request(1, ChatGptSettingsCommand::BeginNewAccount);
        host.reconcile_chatgpt_settings();
        assert!(host.chatgpt_setup.is_none());
        assert!(matches!(
            panel.try_recv(),
            Ok(PanelCommand::ChatGptSettings {
                request_id: 1,
                event: ChatGptSettingsEvent::Failed {
                    message: ChatGptSettingsFailure::SignedBuildRequired
                }
            })
        ));
    }

    #[cfg(feature = "desktop-release")]
    #[test]
    fn ordinary_hide_keeps_the_account_owner_and_delays_the_catalog_reply() {
        use crate::host::{test_support::fixture_host, tests::visible_panel};
        use freely_mac_host::protocol::{PanelEvent, ShellAction};
        let (mut host, _dir) = fixture_host();
        let (pid, panel) = visible_panel(&mut host);
        let (helper, commands) = Helper::fixture();
        let helper_pid = helper.pid();
        host.chatgpt_setup = Some(ChatGptSetup {
            helper,
            panel_pid: pid,
            pending: None,
            closing: None,
        });
        host.chatgpt_settings_request(
            3,
            ChatGptSettingsCommand::Catalog {
                account_id: "fixture".into(),
            },
        );
        assert!(matches!(
            commands.try_recv(),
            Ok(ChatGptSettingsCommand::Catalog { .. })
        ));
        host.action(ShellAction::Hide);
        host.reconcile_chatgpt_settings();
        assert!(
            commands.try_recv().is_err(),
            "Hide retired the account owner"
        );
        host.chatgpt_settings_event(
            helper_pid,
            ChatGptSettingsEvent::Catalog {
                account_id: "fixture".into(),
                models: vec![],
            },
        );
        host.reconcile_chatgpt_settings();
        assert!(panel.try_recv().is_err());
        host.action(ShellAction::Show);
        host.reconcile_panel();
        panel.try_iter().for_each(drop);
        host.panel_event(
            pid,
            PanelEvent::Shown {
                revision: host.revision,
            },
        );
        host.reconcile_chatgpt_settings();
        assert!(matches!(
            panel.try_recv(),
            Ok(PanelCommand::ChatGptSettings {
                request_id: 3,
                event: ChatGptSettingsEvent::Catalog { .. }
            })
        ));
        host.retire_panel();
        host.reconcile_chatgpt_settings();
        assert!(matches!(
            commands.try_recv(),
            Ok(ChatGptSettingsCommand::Close)
        ));
    }

    #[test]
    #[cfg(feature = "desktop-release")]
    fn hide_cancels_an_undelivered_browser_link_and_never_replays_it() {
        use crate::host::{test_support::fixture_host, tests::visible_panel};
        use freely_mac_host::protocol::{PanelEvent, ShellAction};
        for terminal in [false, true] {
            let (mut host, _dir) = fixture_host();
            let (pid, panel) = visible_panel(&mut host);
            let (helper, commands) = Helper::fixture();
            let helper_pid = helper.pid();
            host.chatgpt_setup = Some(ChatGptSetup {
                helper,
                panel_pid: pid,
                pending: None,
                closing: None,
            });
            host.chatgpt_settings_request(1, ChatGptSettingsCommand::BeginNewAccount);
            assert!(matches!(
                commands.try_recv(),
                Ok(ChatGptSettingsCommand::BeginNewAccount)
            ));
            host.chatgpt_settings_event(
                helper_pid,
                ChatGptSettingsEvent::BrowserAuthorization {
                    url: "fixture".into(),
                },
            );
            host.action(ShellAction::Hide);
            if terminal {
                host.chatgpt_settings_event(helper_pid, failed());
            }
            host.reconcile_chatgpt_settings();
            if !terminal {
                assert!(matches!(
                    commands.try_recv(),
                    Ok(ChatGptSettingsCommand::CancelPending)
                ));
                host.chatgpt_settings_event(helper_pid, ChatGptSettingsEvent::Cancelled);
            }
            assert!(panel.try_recv().is_err());
            host.action(ShellAction::Show);
            host.reconcile_panel();
            panel.try_iter().for_each(drop);
            host.panel_event(
                pid,
                PanelEvent::Shown {
                    revision: host.revision,
                },
            );
            host.reconcile_chatgpt_settings();
            assert!(matches!(
                panel.try_recv(),
                Ok(PanelCommand::ChatGptSettings {
                    request_id: 1,
                    event: ChatGptSettingsEvent::Cancelled | ChatGptSettingsEvent::Failed { .. }
                })
            ));
            assert!(panel.try_recv().is_err());
        }
    }

    #[test]
    fn a_cancelled_sign_in_cannot_forward_a_late_browser_url() {
        let mut pending = PendingRequest {
            id: 1,
            sign_in: true,
            opened: false,
            cancel_requested: true,
            cancel_sent: false,
        };
        assert!(!pending.accept_authorization());
        pending.cancel_requested = false;
        assert!(pending.accept_authorization());
        assert!(!pending.accept_authorization());
    }
}
