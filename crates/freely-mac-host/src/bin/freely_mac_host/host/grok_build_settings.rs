use super::child::Shutdown;
use super::{DisplayShare, Event, Helper, Host, Role, HIDE_TIMEOUT};
use crate::host::child::Delivery;
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    GrokBuildSettingsCommand as Command, GrokBuildSettingsEvent as Reply,
    GrokBuildSettingsFailure as Failure, GrokBuildSettingsInput as Input,
    GrokBuildSettingsOutput as Output, PanelCommand,
};
use std::io;
use std::time::{Duration, Instant};

const CLOSE_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) struct GrokBuildSetup {
    helper: Helper<Input>,
    panel_revision: u64,
    request_id: u64,
    changes_selection: bool,
    prepared: bool,
    commit_sent: bool,
    reply: Option<Reply>,
    closing: Option<Shutdown>,
}

impl GrokBuildSetup {
    pub(super) fn is_drained(&self) -> bool {
        self.helper.drained
    }

    pub(super) fn close_deadline(&self) -> Option<Instant> {
        self.closing.as_ref().and_then(Shutdown::deadline)
    }
}

impl Host {
    pub(super) fn grok_build_settings_busy(&self) -> bool {
        self.grok_build_setup.is_some()
            || self
                .panel
                .as_ref()
                .is_some_and(|panel| panel.grok_build_reply.is_some())
    }

    pub(super) fn grok_build_settings_exited(&self) -> io::Result<bool> {
        Ok(!DESKTOP_RELEASE
            || (self.grok_build_setup.is_none()
                && !Role::GrokBuildSettings.is_running(&self.runtime)?))
    }

    pub(super) fn grok_build_settings_request(&mut self, request_id: u64, command: Command) {
        let Some(revision) = self.settings_panel_revision() else {
            return;
        };
        if self
            .grok_build_setup
            .as_ref()
            .is_some_and(|setup| setup.closing.is_none())
        {
            return;
        }
        let executable = self.session_executable();
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        if request_id <= panel.last_grok_build_request || panel.grok_build_reply.is_some() {
            return;
        }
        panel.last_grok_build_request = request_id;
        if self.connection_settings_unconfirmed {
            panel.grok_build_reply = Some((request_id, Reply::Failed(Failure::ReloadRequired)));
            return;
        }
        if self.grok_build_setup.is_some() {
            panel.grok_build_reply = Some((request_id, Reply::Failed(Failure::Unavailable)));
            return;
        }
        // A replacement host may have no Session handle while the prior
        // helper still owns its role and is preparing its first Grok launch.
        if !matches!(command, Command::Disconnect { .. })
            && !matches!(Role::Session.is_running(&self.runtime), Ok(false))
        {
            panel.grok_build_reply = Some((request_id, Reply::Failed(Failure::Unavailable)));
            return;
        }

        let Ok(Some(helper)) = Helper::spawn(
            &executable,
            &self.runtime,
            Role::GrokBuildSettings,
            &self.events,
            Event::GrokBuildSettings,
        ) else {
            panel.grok_build_reply = Some((request_id, Reply::Failed(Failure::Unavailable)));
            return;
        };
        let changes_selection =
            matches!(command, Command::Verify { .. } | Command::Disconnect { .. });
        let mut setup = GrokBuildSetup {
            helper,
            panel_revision: revision,
            request_id,
            changes_selection,
            prepared: false,
            commit_sent: false,
            reply: None,
            closing: None,
        };
        if setup.helper.try_send(Input::Request(command)) != Delivery::Queued {
            panel.grok_build_reply = Some((request_id, Reply::Failed(Failure::Unavailable)));
            setup.closing = Some(Shutdown::new(CLOSE_TIMEOUT));
        }
        self.grok_build_setup = Some(setup);
    }

    pub(super) fn grok_build_settings_event(&mut self, pid: u32, event: Output) {
        let Some(setup) = self
            .grok_build_setup
            .as_mut()
            .filter(|setup| setup.helper.pid() == pid && setup.reply.is_none())
        else {
            return;
        };
        match event {
            Output::Prepared if setup.changes_selection && setup.closing.is_none() => {
                setup.prepared = true;
            }
            Output::Finished(event) if !changes_saved_selection(&event) || setup.commit_sent => {
                setup.reply = Some(event);
            }
            _ => {}
        }
    }

    pub(super) fn grok_build_settings_drained(&mut self, pid: u32) {
        if let Some(setup) = self
            .grok_build_setup
            .as_mut()
            .filter(|setup| setup.helper.pid() == pid)
        {
            setup.helper.drained = true;
        }
    }

    pub(super) fn close_grok_build_settings(&mut self) {
        if let Some((_, reply)) = self
            .panel
            .as_mut()
            .and_then(|panel| panel.grok_build_reply.take())
        {
            self.connection_settings_unconfirmed |= changes_saved_selection(&reply);
        }
        let Some(setup) = &mut self.grok_build_setup else {
            return;
        };
        let timeout = if self.quitting || self.shell.display_share() != DisplayShare::Inactive {
            HIDE_TIMEOUT
        } else {
            CLOSE_TIMEOUT
        };
        Shutdown::request(&mut setup.closing, timeout);
    }

    pub(super) fn reconcile_grok_build_settings(&mut self) {
        let visible = self.settings_panel_revision();
        if self
            .grok_build_setup
            .as_ref()
            .is_some_and(|setup| visible != Some(setup.panel_revision))
            || visible.is_none()
        {
            self.close_grok_build_settings();
        }
        if let Some(setup) = &mut self.grok_build_setup {
            if let Some(closing) = &mut setup.closing {
                closing.advance(&mut setup.helper, Input::Close);
            } else if setup.prepared && !setup.commit_sent && !setup.helper.drained {
                // Reconcile after draining host events so Hide and Close can
                // withdraw the request before the helper gains write authority.
                setup.commit_sent = setup.helper.try_send(Input::Commit) == Delivery::Queued;
            }
        }
        let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| visible == Some(panel.revision))
        else {
            return;
        };
        if let Some((request_id, event)) = &panel.grok_build_reply {
            match panel.process.try_send(PanelCommand::GrokBuildSettings {
                request_id: *request_id,
                event: event.clone(),
            }) {
                Delivery::Queued => panel.grok_build_reply = None,
                Delivery::Full => {}
                Delivery::Closed => {
                    self.connection_settings_unconfirmed |= changes_saved_selection(event);
                    panel.grok_build_reply = None;
                }
            }
        }
    }

    pub(super) fn reap_grok_build_settings(&mut self) -> io::Result<()> {
        let Some(setup) = &mut self.grok_build_setup else {
            return Ok(());
        };
        if setup.helper.try_wait()?.is_none() {
            return Ok(());
        }
        let Some(setup) = self.grok_build_setup.take() else {
            return Ok(());
        };
        if setup.closing.is_some() || self.settings_panel_revision() != Some(setup.panel_revision) {
            self.connection_settings_unconfirmed |= setup.commit_sent;
            return Ok(());
        }
        let reply = setup.reply.unwrap_or(Reply::Failed(if setup.commit_sent {
            Failure::ReloadRequired
        } else {
            Failure::Unavailable
        }));
        self.connection_settings_unconfirmed |= matches!(
            reply,
            Reply::Failed(Failure::ReloadRequired | Failure::SelectionChanged)
        );
        if let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| panel.last_grok_build_request == setup.request_id)
        {
            panel.grok_build_reply = Some((setup.request_id, reply));
        }
        Ok(())
    }
}

fn changes_saved_selection(reply: &Reply) -> bool {
    matches!(reply, Reply::Selected { .. } | Reply::Disconnected)
}
