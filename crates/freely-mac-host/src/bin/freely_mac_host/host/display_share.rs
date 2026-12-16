//! Display sharing is ready only after panel exit and acknowledgement by
//! the meeting helper. Unlocking still requires an explicit Show action.

use super::{DisplayShare, Host, RecoveryKey, RecoveryMode, Role};
use freely_mac_host::local::{
    plan_owner_lock_path, try_lock_file, DisplayShareStatus, DESKTOP_RELEASE,
};
use freely_mac_host::protocol::{write_message, ShellAction};
use std::time::Instant;

impl Host {
    pub(super) fn refresh_recovery_shortcuts(&mut self) {
        let recovery_mode = if DESKTOP_RELEASE && !self.quitting {
            match self.shell.display_share() {
                DisplayShare::Active => RecoveryMode::Locked,
                DisplayShare::AwaitingShow => RecoveryMode::AwaitingShow,
                DisplayShare::Inactive => self
                    .panel
                    .as_ref()
                    .filter(|panel| {
                        self.desired_visible
                            && panel.visible
                            && !panel.is_closing()
                            && panel.revision == self.revision
                            && panel.recovery_check.is_some()
                    })
                    .map_or(RecoveryMode::Inactive, |panel| {
                        RecoveryMode::Checking(panel.revision)
                    }),
            }
        } else {
            RecoveryMode::Inactive
        };
        self.hotkeys.set_recovery_mode(recovery_mode);
    }

    pub(super) fn begin_display_share(&mut self) -> bool {
        if self.shell.display_share() == DisplayShare::Active {
            return true;
        }
        if self.plan_privacy_pending_reason().is_some() {
            self.error = Some(
                "Wait for ChatGPT Plan and the meeting to finish preparing before hiding Freely."
                    .into(),
            );
            return false;
        }
        if let Err(error) = self.shell.set_display_share(DisplayShare::Active) {
            self.error = Some(format!("Freely display-share lock: {error}"));
            return false;
        }
        self.ui_revision += 1;
        self.error = None;
        self.retire_panel();
        true
    }

    pub(super) fn end_display_share(&mut self) {
        if self.shell.display_share() == DisplayShare::Active {
            self.error = self
                .shell
                .set_display_share(DisplayShare::AwaitingShow)
                .err()
                .map(|error| format!("Freely display-share unlock: {error}"));
        }
    }

    pub(super) fn display_share_recovery_key(&mut self, mode: RecoveryMode, key: RecoveryKey) {
        if self.quitting || !DESKTOP_RELEASE || !self.hotkeys.recovery_available() {
            return;
        }
        match (mode, self.shell.display_share(), key) {
            (RecoveryMode::Checking(revision), DisplayShare::Inactive, key)
                if self.desired_visible && revision == self.revision =>
            {
                if let Some(check) = self
                    .panel
                    .as_mut()
                    .filter(|panel| {
                        panel.revision == revision && panel.visible && !panel.is_closing()
                    })
                    .and_then(|panel| panel.recovery_check.as_mut())
                {
                    match key {
                        RecoveryKey::Unlock => check.unlock_tested = true,
                        RecoveryKey::Show => check.show_tested = true,
                    }
                }
            }
            (RecoveryMode::Locked, DisplayShare::Active, RecoveryKey::Unlock)
                if self.display_share_pending_reason().is_none() =>
            {
                self.end_display_share();
            }
            (RecoveryMode::AwaitingShow, DisplayShare::AwaitingShow, RecoveryKey::Show) => {
                self.action(ShellAction::Show);
            }
            _ => {}
        }
    }

    pub(super) fn display_share_status(&self) -> DisplayShareStatus {
        let active = self.shell.display_share() == DisplayShare::Active;
        let reason = match self.shell.display_share() {
            DisplayShare::Inactive => None,
            DisplayShare::AwaitingShow => Some("awaiting_show"),
            DisplayShare::Active => self.display_share_pending_reason(),
        };
        DisplayShareStatus {
            active,
            ready: active && reason.is_none(),
            reason: reason.map(str::to_owned),
        }
    }

    fn display_share_pending_reason(&self) -> Option<&'static str> {
        if let Some(reason) = self.plan_privacy_pending_reason() {
            return Some(reason);
        }
        if DESKTOP_RELEASE {
            if self.grok_build_setup.is_some() {
                return Some("waiting_for_grok_build_settings_exit");
            }
            match Role::GrokBuildSettings.is_running(&self.runtime) {
                Ok(true) => return Some("waiting_for_previous_grok_build_settings_exit"),
                Err(_) => return Some("grok_build_settings_state_unavailable"),
                Ok(false) => {}
            }
        }
        if self.chatgpt_setup.is_some() {
            return Some("waiting_for_chatgpt_settings_exit");
        }
        match Role::ChatGptSettings.is_running(&self.runtime) {
            Ok(true) => return Some("waiting_for_previous_chatgpt_settings_exit"),
            Err(_) => return Some("chatgpt_settings_state_unavailable"),
            Ok(false) => {}
        }
        if self.panel.is_some() {
            return Some("waiting_for_panel_exit");
        }
        match Role::Panel.is_running(&self.runtime) {
            Ok(true) => return Some("waiting_for_previous_panel_exit"),
            Err(_) => return Some("panel_state_unavailable"),
            Ok(false) => {}
        }
        match &self.session {
            Some(session) if session.ui_applied == Some(self.ui_revision) => None,
            Some(_) => Some("waiting_for_service_ui"),
            None => match Role::Session.is_running(&self.runtime) {
                Ok(true) => Some("waiting_for_previous_service_exit"),
                Ok(false) => None,
                Err(_) => Some("service_state_unavailable"),
            },
        }
    }

    fn plan_privacy_pending_reason(&self) -> Option<&'static str> {
        if !DESKTOP_RELEASE {
            return None;
        }
        if self.session.as_ref().is_some_and(|session| {
            session.uses_plan && !session.ending() && !self.session_snapshot.capture_ready
        }) {
            return Some("waiting_for_chatgpt_plan_meeting");
        }
        if self.pending_plan().is_some() || self.plan_launching.is_some() {
            return Some("waiting_for_chatgpt_plan_meeting");
        }
        if let Some(owner) = &self.plan_owner {
            return (!owner.permits_hidden_ui()).then_some("waiting_for_chatgpt_plan_headless");
        }
        match try_lock_file(&plan_owner_lock_path(&self.runtime)) {
            Ok(Some(_)) => None,
            Ok(None) => Some("waiting_for_previous_chatgpt_plan_exit"),
            Err(_) => Some("chatgpt_plan_state_unavailable"),
        }
    }

    pub(super) fn reply_to_display_share(&mut self) {
        if self.share_replies.is_empty() {
            return;
        }
        let status = self.status();
        let now = Instant::now();
        self.share_replies.retain_mut(|(deadline, reply)| {
            if self.quitting
                || !status.display_share.active
                || status.display_share.ready
                || now >= *deadline
            {
                let _ = write_message(reply, &status);
                false
            } else {
                true
            }
        });
    }
}
