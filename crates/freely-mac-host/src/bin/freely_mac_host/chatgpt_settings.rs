use super::{Event, Helper, Host, Role, HIDE_TIMEOUT};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    ChatGptSettingsCommand, ChatGptSettingsEvent, PanelCommand, CHATGPT_PLAN_FINISHING,
};
use std::io;
use std::time::{Duration, Instant};

const UNAVAILABLE: &str =
    "ChatGPT settings are unavailable. Reopen the settings page and try again.";
const MAX_REPLIES: usize = 4;
const SETTINGS_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct ChatGptSetup {
    helper: Helper<ChatGptSettingsCommand>,
    panel_revision: u64,
    pending: Option<PendingRequest>,
    closing: Option<Closing>,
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

struct Closing {
    until: Instant,
    sent: bool,
    forced: bool,
}

impl ChatGptSetup {
    pub(super) fn is_drained(&self) -> bool {
        self.helper.drained
    }

    pub(super) fn close_deadline(&self) -> Option<Instant> {
        self.closing
            .as_ref()
            .filter(|closing| !closing.forced)
            .map(|closing| closing.until)
    }
}

impl Host {
    fn chatgpt_panel_revision(&self) -> Option<u64> {
        if !DESKTOP_RELEASE
            || self.quitting
            || self.start_session
            || self.session.is_some()
            || self.shell.display_share() != super::DisplayShare::Inactive
        {
            return None;
        }
        self.panel
            .as_ref()
            .filter(|panel| panel.visible && panel.closing.is_none())
            .map(|panel| panel.revision)
    }

    pub(super) fn chatgpt_settings_request(
        &mut self,
        request_id: u64,
        command: ChatGptSettingsCommand,
    ) {
        let Some(revision) = self.chatgpt_panel_revision() else {
            return;
        };
        if matches!(&command, ChatGptSettingsCommand::Close) {
            self.close_chatgpt_settings();
            return;
        }
        if let Some(setup) = self
            .chatgpt_setup
            .as_mut()
            .filter(|setup| setup.panel_revision == revision && setup.closing.is_none())
        {
            if let Some(pending) = setup
                .pending
                .as_mut()
                .filter(|pending| pending.id == request_id)
            {
                if pending.sign_in && matches!(&command, ChatGptSettingsCommand::CancelPending) {
                    pending.cancel_requested = true;
                    if let Some(panel) = &mut self.panel {
                        panel.chatgpt_replies.retain(|(id, event)| {
                            *id != request_id
                                || !matches!(
                                    event,
                                    ChatGptSettingsEvent::BrowserAuthorization { .. }
                                )
                        });
                    }
                }
                return;
            }
        }
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        if request_id <= panel.last_chatgpt_request {
            return;
        }
        panel.last_chatgpt_request = request_id;
        if self.plan_owner.is_some() || self.plan_launching.is_some() {
            // This visible panel can retry once the account lease is released.
            panel.chatgpt_replies.retain(|(id, _)| *id == request_id);
            self.push_chatgpt_reply(
                request_id,
                ChatGptSettingsEvent::Failed {
                    message: CHATGPT_PLAN_FINISHING.into(),
                },
            );
            return;
        }
        if self.chatgpt_setup.is_none() {
            match Helper::spawn(
                &self
                    .helpers
                    .join("FreelySession.app/Contents/MacOS/FreelySession"),
                &self.runtime,
                Role::ChatGptSettings,
                &self.events,
                Event::ChatGptSettings,
            ) {
                Ok(Some(helper)) => {
                    self.chatgpt_setup = Some(ChatGptSetup {
                        helper,
                        panel_revision: revision,
                        pending: None,
                        closing: None,
                    });
                }
                _ => {
                    self.push_chatgpt_reply(request_id, failed());
                    return;
                }
            }
        }
        let Some(setup) = self.chatgpt_setup.as_mut().filter(|setup| {
            setup.panel_revision == revision && setup.closing.is_none() && setup.pending.is_none()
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
        if setup.helper.send(command).unwrap_or(false) {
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
        let Some(revision) = self.chatgpt_panel_revision() else {
            return;
        };
        let Some(setup) = self.chatgpt_setup.as_mut().filter(|setup| {
            setup.helper.pid() == pid && setup.panel_revision == revision && setup.closing.is_none()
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
                .filter(|panel| panel.revision == setup.panel_revision)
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
        let until = Instant::now() + timeout;
        if let Some(setup) = self.chatgpt_setup.as_mut() {
            if let Some(closing) = &mut setup.closing {
                closing.until = closing.until.min(until);
            } else {
                setup.closing = Some(Closing {
                    until,
                    sent: false,
                    forced: false,
                });
            }
        }
    }

    pub(super) fn reconcile_chatgpt_settings(&mut self) {
        let visible = self.chatgpt_panel_revision();
        if self
            .chatgpt_setup
            .as_ref()
            .is_some_and(|setup| Some(setup.panel_revision) != visible)
        {
            self.close_chatgpt_settings();
        }
        if let Some(setup) = &mut self.chatgpt_setup {
            if let Some(closing) = &mut setup.closing {
                if !closing.forced && Instant::now() >= closing.until {
                    closing.forced = true;
                    let _ = setup.helper.kill();
                } else if !closing.sent {
                    closing.sent = setup
                        .helper
                        .send(ChatGptSettingsCommand::Close)
                        .unwrap_or(true);
                }
            } else if let Some(pending) = setup
                .pending
                .as_mut()
                .filter(|pending| pending.cancel_requested && !pending.cancel_sent)
            {
                pending.cancel_sent = setup
                    .helper
                    .send(ChatGptSettingsCommand::CancelPending)
                    .unwrap_or(true);
            }
        }
        if let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| Some(panel.revision) == visible)
        {
            while let Some((request_id, event)) = panel.chatgpt_replies.front() {
                if !panel
                    .process
                    .send(PanelCommand::ChatGptSettings {
                        request_id: *request_id,
                        event: event.clone(),
                    })
                    .unwrap_or(true)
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
        if setup.closing.is_none() && self.chatgpt_panel_revision() == Some(setup.panel_revision) {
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

fn failed() -> ChatGptSettingsEvent {
    ChatGptSettingsEvent::Failed {
        message: UNAVAILABLE.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
