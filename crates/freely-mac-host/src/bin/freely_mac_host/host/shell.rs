//! Convert global shortcuts and launcher actions into explicit host transitions.

use super::{quartz, DisplayShare, Host};
use freely_mac_host::local::{HiddenIdleProof, DESKTOP_RELEASE};
use freely_mac_host::protocol::{
    AnswerEdit, MeetingQuickAction, MeetingShortcut, PanelCommand, SessionCommand, ShellAction,
};
use freely_storage::HotkeyAction;

impl Host {
    pub(super) fn hotkey(&mut self, action: HotkeyAction) {
        let action = if action == HotkeyAction::AnswerNow {
            Some(if DESKTOP_RELEASE {
                ShellAction::QuickAction {
                    action: MeetingQuickAction::Hint,
                }
            } else {
                ShellAction::Ask {
                    question: String::new(),
                }
            })
        } else if DESKTOP_RELEASE
            && self.shell.display_share() == DisplayShare::Inactive
            && (action == HotkeyAction::EndSession
                || (action == HotkeyAction::StartStopSession && self.session.is_some()))
        {
            Some(ShellAction::ConfirmEnd)
        } else {
            quartz::shell_action(action)
        };
        if let Some(action) = action {
            self.action(action);
        }
    }

    pub(super) fn meeting_shortcut(&mut self, target: (u64, u32), shortcut: MeetingShortcut) {
        if self.visible_meeting() == Some(target) {
            if let (Some(panel), Some(session_id)) =
                (&self.panel, self.session_snapshot.active_session_id())
            {
                // A busy panel may drop navigation. Never replay it on a successor.
                let _ = panel.process.try_send(PanelCommand::MeetingShortcut {
                    revision: target.0,
                    session_id: session_id.to_owned(),
                    shortcut,
                });
            }
        }
    }

    pub(super) fn refresh_meeting_shortcuts(&self) {
        if DESKTOP_RELEASE {
            self.hotkeys.set_visible_meeting(self.visible_meeting());
            self.hotkeys.set_hint_available(
                !self.quitting
                    && !self.session_snapshot.transcription_only
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.ending())
                    && self.session_snapshot.status.is_active(),
            );
        }
    }

    pub(super) fn set_hotkeys(&mut self, enabled: bool) {
        if !enabled && self.shell.display_share() != DisplayShare::Inactive {
            self.error = Some("Keep recovery shortcuts enabled until Freely is shown again".into());
            return;
        }
        if enabled && self.shell.display_share() == DisplayShare::Active {
            self.error = Some("End display sharing before requesting hotkey access".into());
            return;
        }
        if let Err(error) = self.shell.set_hotkeys_enabled(enabled) {
            self.error = Some(format!("Freely hotkey preference: {error}"));
            return;
        }
        self.error = None;
        if enabled {
            self.hotkeys.enable();
        } else {
            self.hotkeys.disable();
        }
    }

    pub(super) fn action(&mut self, action: ShellAction) {
        if self.quitting {
            return;
        }
        match action {
            ShellAction::Show => {
                if self.show(true) {
                    if let Some(panel) = &mut self.panel {
                        panel.reveal_primary =
                            panel.visible && !panel.is_closing() && panel.revision == self.revision;
                    }
                }
            }
            ShellAction::Hide => self.hide_explicitly(),
            ShellAction::Toggle => {
                if self.desired_visible {
                    self.hide_explicitly();
                } else {
                    self.show(false);
                }
            }
            ShellAction::FocusQuestion => {
                if self.show(false) {
                    self.panel_actions.focus_question = true;
                }
            }
            ShellAction::Start => self.start(),
            ShellAction::End => self.end(),
            ShellAction::ConfirmEnd if self.start_pending() => self.end(),
            ShellAction::ConfirmEnd => {
                if DESKTOP_RELEASE
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.ending())
                    && self.show(false)
                {
                    self.panel_actions.confirm_end = true;
                }
            }
            ShellAction::ToggleSession => {
                if self.start_pending()
                    || self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.ending())
                {
                    self.end();
                } else {
                    self.start();
                }
            }
            ShellAction::Ask { question } => self.session_command(SessionCommand::Ask { question }),
            ShellAction::QuickAction { action } => self.quick_action(action),
            ShellAction::StopAnswer { generation } => {
                self.session_command(SessionCommand::StopAnswer { generation });
            }
            ShellAction::RetryAnswer { generation } => {
                self.session_command(SessionCommand::RetryAnswer { generation });
            }
            ShellAction::TogglePause => self.session_command(SessionCommand::TogglePause {
                power_revision: self.session_snapshot.power_revision,
            }),
            ShellAction::EnableShortcuts if self.session.is_none() => {
                self.set_hotkeys(true);
                self.session_snapshot.error = self.error.clone().or_else(|| {
                    (!self.hotkeys.tap_status().enabled).then(|| {
                        "For additional global shortcuts, allow Freely in macOS Accessibility and try again.".into()
                    })
                });
                self.session_changed = true;
            }
            ShellAction::EnableShortcuts => {}
            ShellAction::ToggleMicrophone => {
                self.session_command(SessionCommand::ToggleMicrophone {
                    power_revision: self.session_snapshot.power_revision,
                })
            }
            ShellAction::ToggleSystemAudio => {
                self.session_command(SessionCommand::ToggleSystemAudio {
                    power_revision: self.session_snapshot.power_revision,
                })
            }
            // Audio recovery requires the authenticated panel's current snapshot.
            ShellAction::RetryAudioSource(_) => {}
            ShellAction::ClearAnswer | ShellAction::TogglePin => {
                let controls = self.session_snapshot.answer_controls;
                let Some(generation) = controls.displayed else {
                    return;
                };
                let edit = if matches!(action, ShellAction::ClearAnswer) {
                    AnswerEdit::Clear
                } else if controls.frozen {
                    AnswerEdit::Unfreeze
                } else {
                    AnswerEdit::Freeze
                };
                self.session_command(SessionCommand::EditAnswer { generation, edit });
            }
        }
    }

    fn visible_meeting(&self) -> Option<(u64, u32)> {
        let panel = self.panel.as_ref()?;
        let session = self.session.as_ref()?;
        self.session_snapshot.active_session_id()?;
        (DESKTOP_RELEASE
            && !self.quitting
            && !session.ending()
            && self.shell.display_share() == DisplayShare::Inactive
            && self.desired_visible
            && panel.presented()
            && self.revision == panel.revision)
            .then(|| (panel.revision, session.process.pid()))
    }

    pub(super) fn show(&mut self, explicit: bool) -> bool {
        match self.shell.display_share() {
            DisplayShare::Active => return false,
            DisplayShare::AwaitingShow => {
                if !explicit {
                    return false;
                }
                if let Err(error) = self.shell.set_display_share(DisplayShare::Inactive) {
                    self.error = Some(format!("Freely post-share Show: {error}"));
                    return false;
                }
                self.ui_revision += 1;
            }
            DisplayShare::Inactive => {}
        }
        if !self.desired_visible {
            self.hidden_idle_attempt = None;
            self.revision += 1;
            self.desired_visible = true;
            if let Some(panel) = &mut self.panel {
                panel.request_visibility(self.revision, true);
            }
            self.passive = None;
            self.error = None;
        }
        true
    }

    pub(super) fn retire_panel(&mut self) {
        if !self.desired_visible && self.panel.as_ref().is_none_or(|panel| panel.is_closing()) {
            return;
        }
        self.hidden_idle_attempt = None;
        self.revision += 1;
        self.desired_visible = false;
        self.panel_actions = Default::default();
        if let Some(panel) = &mut self.panel {
            panel.close(self.revision);
        }
    }

    fn hide_explicitly(&mut self) {
        if !self.desired_visible {
            return;
        }
        if !DESKTOP_RELEASE {
            self.retire_panel();
            return;
        }
        let ready_to_hide = self.session.is_none()
            && self.pending_start.is_none()
            && self.shell.display_share() == DisplayShare::Inactive;
        let candidate = self
            .panel
            .as_ref()
            .filter(|panel| ready_to_hide && panel.presented())
            .and_then(|panel| Some((panel.ended_session_pid?, panel.process.pid())));
        self.hidden_idle_attempt = None;
        self.revision += 1;
        self.desired_visible = false;
        self.panel_actions = Default::default();
        if let Some(panel) = &mut self.panel {
            panel.request_visibility(self.revision, false);
        }
        if let Some((session_pid, panel_pid)) = candidate {
            self.hidden_idle_attempt = Some(HiddenIdleProof {
                end_generation: self.hidden_idle_end_generation,
                session_pid,
                panel_pid,
                hide_revision: self.revision,
                acknowledged_monotonic_ns: None,
            });
        }
    }
}
