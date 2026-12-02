use super::{DisplayShare, Event, Helper, Host, Role, HIDE_TIMEOUT};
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
    closing: Option<Closing>,
}

struct Closing {
    until: Instant,
    sent: bool,
    forced: bool,
}

impl GrokBuildSetup {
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
    fn grok_build_panel_revision(&self) -> Option<u64> {
        if !DESKTOP_RELEASE
            || !self.desired_visible
            || self.quitting
            || self.start_session
            || self.session.is_some()
            || self.shell.display_share() != DisplayShare::Inactive
        {
            return None;
        }
        self.panel
            .as_ref()
            .filter(|panel| panel.visible && panel.closing.is_none())
            .map(|panel| panel.revision)
    }

    pub(super) fn grok_build_settings_busy(&self) -> bool {
        self.grok_build_setup.is_some()
            || self
                .panel
                .as_ref()
                .is_some_and(|panel| panel.grok_build_reply.is_some())
    }

    pub(super) fn grok_build_settings_exited(&self) -> bool {
        !DESKTOP_RELEASE
            || (self.grok_build_setup.is_none()
                && Role::GrokBuildSettings
                    .is_running(&self.runtime)
                    .is_ok_and(|running| !running))
    }

    pub(super) fn grok_build_settings_request(&mut self, request_id: u64, command: Command) {
        let Some(revision) = self.grok_build_panel_revision() else {
            return;
        };
        if self
            .grok_build_setup
            .as_ref()
            .is_some_and(|setup| setup.closing.is_none())
        {
            return;
        }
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
            &self
                .helpers
                .join("FreelySession.app/Contents/MacOS/FreelySession"),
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
        if !setup.helper.send(Input::Request(command)).unwrap_or(false) {
            panel.grok_build_reply = Some((request_id, Reply::Failed(Failure::Unavailable)));
            setup.closing = Some(Closing {
                until: Instant::now() + CLOSE_TIMEOUT,
                sent: false,
                forced: false,
            });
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
        let until = Instant::now() + timeout;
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

    pub(super) fn reconcile_grok_build_settings(&mut self) {
        let visible = self.grok_build_panel_revision();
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
                if !closing.forced && Instant::now() >= closing.until {
                    closing.forced = true;
                    let _ = setup.helper.kill();
                } else if !closing.sent {
                    closing.sent = setup.helper.send(Input::Close).unwrap_or(true);
                }
            } else if setup.prepared && !setup.commit_sent && !setup.helper.drained {
                // Reconcile after draining host events so Hide and Close can
                // withdraw the request before the helper gains write authority.
                setup.commit_sent = setup.helper.send(Input::Commit).unwrap_or(false);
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
            match panel.process.send(PanelCommand::GrokBuildSettings {
                request_id: *request_id,
                event: event.clone(),
            }) {
                Ok(true) => panel.grok_build_reply = None,
                Ok(false) => {}
                Err(_) => {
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
        if setup.closing.is_some() || self.grok_build_panel_revision() != Some(setup.panel_revision)
        {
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
