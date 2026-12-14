//! Ownership of one GPUI process. A new panel can be launched only after its
//! predecessor exited and drained. Its revision follows every asynchronous
//! request until the matching reply or cancellation.

mod delivery;
mod events;
mod replies;

use super::child::Shutdown;
use super::settings::{desktop_shortcuts, last_panel_placement, meeting_preparation};
use super::{Event, Helper, Host, Role, HIDE_TIMEOUT};
use crate::host::child::Delivery;
use freely_mac_host::local::{PanelExit, DESKTOP_RELEASE};
use freely_mac_host::protocol::{
    ChatGptSettingsEvent, DiagnosticsReply, DisplayShareRecovery, GrokBuildSettingsEvent,
    HintShortcutState, MeetingContextSettings, PanelCommand, PanelLaunch, PanelSnapshot,
    PresentationReply, Route, ScreenContextReply, TranscriptExportError,
};
use freely_storage::DesktopSettings;
use replies::SettingsReplies;
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

struct ClosingPanel {
    revision: u64,
    shutdown: Shutdown,
    acknowledged: bool,
}

#[derive(Clone, Copy)]
pub(super) enum DiagnosticsResponse {
    Preparation { request_id: u64, host_error: bool },
    Result(DiagnosticsReply),
}

#[derive(Default)]
pub(super) struct DisplayShareRecoveryCheck {
    pub(super) unlock_tested: bool,
    pub(super) show_tested: bool,
}

pub(super) struct Panel {
    pub(super) process: Helper<PanelCommand>,
    pub(super) revision: u64,
    startup_until: Instant,
    pub(super) visible: bool,
    pub(super) reveal_primary: bool,
    // Only the panel that was present at a clean End can certify its Hide.
    pub(super) ended_session_pid: Option<u32>,
    hint_shortcut_sent: Option<HintShortcutState>,
    pub(super) replies: SettingsReplies,
    display_share_failed: bool,
    pub(super) recovery_check: Option<DisplayShareRecoveryCheck>,
    recovery_status_sent: Option<DisplayShareRecovery>,
    closing: Option<ClosingPanel>,
    pub(super) export_failure: Option<TranscriptExportError>,
    pub(super) last_diagnostics_request: u64,
    pub(super) diagnostics_response: Option<DiagnosticsResponse>,
    pub(super) screen_request: Option<u64>,
    pub(super) screen_reply: Option<ScreenContextReply>,
    pub(super) screen_invalidation: Option<ScreenContextReply>,
    pub(super) presentation_request: Option<u64>,
    pub(super) presentation_reply: Option<PresentationReply>,
    pub(super) last_chatgpt_request: u64,
    pub(super) chatgpt_replies: VecDeque<(u64, ChatGptSettingsEvent)>,
    pub(super) last_grok_build_request: u64,
    pub(super) grok_build_reply: Option<(u64, GrokBuildSettingsEvent)>,
}

impl Panel {
    pub(super) fn new(
        process: Helper<PanelCommand>,
        revision: u64,
        hint_shortcut: Option<HintShortcutState>,
    ) -> Self {
        Self {
            process,
            revision,
            startup_until: Instant::now() + STARTUP_TIMEOUT,
            visible: false,
            reveal_primary: false,
            ended_session_pid: None,
            hint_shortcut_sent: hint_shortcut,
            replies: SettingsReplies::default(),
            display_share_failed: false,
            recovery_check: None,
            recovery_status_sent: None,
            closing: None,
            export_failure: None,
            last_diagnostics_request: 0,
            diagnostics_response: None,
            screen_request: None,
            screen_reply: None,
            screen_invalidation: None,
            presentation_request: None,
            presentation_reply: None,
            last_chatgpt_request: 0,
            chatgpt_replies: VecDeque::new(),
            last_grok_build_request: 0,
            grok_build_reply: None,
        }
    }

    pub(super) fn is_closing(&self) -> bool {
        self.closing.is_some()
    }

    pub(super) fn close(&mut self, revision: u64) {
        self.ended_session_pid = None;
        self.reveal_primary = false;
        self.closing.get_or_insert_with(|| ClosingPanel {
            revision,
            shutdown: Shutdown::new(HIDE_TIMEOUT),
            acknowledged: false,
        });
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match &self.closing {
            Some(closing) => closing.shutdown.deadline(),
            None if !self.visible => Some(self.startup_until),
            _ => None,
        }
    }
}

impl Host {
    pub(super) fn flush_panel_writes(&mut self) {
        let starting = self.pending_start.is_some()
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.awaiting_settings);
        if let Some((revision, result)) = self
            .panel_writes
            .flush(self.desktop_settings.as_ref(), starting)
        {
            if let Some(panel) = self
                .panel
                .as_mut()
                .filter(|panel| panel.revision == revision)
            {
                panel.replies.position_lock = Some(result);
            }
        }
    }

    pub(super) fn reconcile_panel(&mut self) {
        if self.desired_visible && self.panel.is_none() {
            if let Err(error) = self.launch_panel() {
                self.error = Some(format!("Freely panel launch: {error}"));
                self.hide();
            }
        }
        let now = Instant::now();
        if self.panel.as_ref().is_some_and(|panel| {
            panel.closing.is_none() && !panel.visible && now >= panel.startup_until
        }) {
            self.error = Some("Freely panel did not become visible".into());
            self.hide();
        }
        self.send_panel_commands();
    }

    fn panel_settings(&mut self) -> Option<DesktopSettings> {
        self.desktop_settings
            .as_ref()
            .map(|store| match store.read_existing() {
                Ok(settings) => {
                    self.hotkeys.replace_bindings(&desktop_shortcuts(
                        settings.preferences.shortcuts.clone(),
                    ));
                    if self.connection_settings_unconfirmed {
                        self.connection_settings_unconfirmed = false;
                        self.session_snapshot.error = None;
                    }
                    settings
                }
                Err(error) => {
                    self.session_snapshot.error = Some(error.to_string());
                    DesktopSettings::default()
                }
            })
    }

    fn launch_panel(&mut self) -> io::Result<()> {
        if !self.grok_build_settings_exited()? {
            return Ok(());
        }
        let Some(process) = Helper::spawn(
            &self
                .helpers
                .join("FreelyPanel.app/Contents/MacOS/FreelyPanel"),
            &self.runtime,
            Role::Panel,
            &self.events,
            Event::Panel,
        )?
        else {
            return Ok(());
        };
        let initial = self.initial_panel_state();
        // Record ownership before writing so even a failed launch gets reaped.
        let panel = self
            .panel
            .insert(Panel::new(process, initial.revision, initial.hint_shortcut));
        match panel
            .process
            .try_send(PanelCommand::Show(Box::new(initial)))
        {
            Delivery::Queued => {}
            Delivery::Full => return Err(io::ErrorKind::WouldBlock.into()),
            Delivery::Closed => return Err(io::ErrorKind::BrokenPipe.into()),
        }
        self.session_changed = false;
        Ok(())
    }

    fn initial_panel_state(&mut self) -> PanelLaunch {
        let mut snapshot = self.panel_snapshot.clone();
        if self.panel_actions.show_answer
            || self.panel_actions.focus_question
            || self.panel_actions.confirm_end
        {
            snapshot.compact = false;
        }
        if self.panel_actions.show_answer {
            snapshot.route = Route::Answer;
        }

        let profile = self.panel_settings();
        // Preview has no desktop settings. In particular, a missing preparation
        // field selects its fixture-driven startup path in the panel.
        let desktop = profile.is_some();
        let settings = profile.unwrap_or_default();
        let preferences = &settings.preferences;
        let placement = |expanded| last_panel_placement(&preferences.panel, expanded).cloned();
        PanelLaunch {
            revision: self.revision,
            snapshot,
            session: self.session_snapshot.clone(),
            session_running: self.session.is_some(),
            focus_question: false,
            hint_shortcut: DESKTOP_RELEASE.then(|| self.hotkeys.hint_shortcut_status()),
            panel_opacity: desktop.then_some(preferences.overlay.opacity),
            text_size_percent: settings.appearance.text_size_percent,
            compact_placement: placement(false),
            expanded_placement: placement(true),
            position_locked: preferences.panel.position_locked,
            probe_passive: std::mem::take(&mut self.panel_actions.probe_passive),
            meeting_context: desktop.then(|| MeetingContextSettings::from_preferences(preferences)),
            preparation: desktop.then(|| meeting_preparation(&settings)),
            answer_language: desktop.then_some(settings.preferences.ai.answer_language),
            local_answer: settings.local_answer,
            api_answer: settings.api_answer,
            custom_answer: settings.custom_answer,
            cloud_speech: settings.cloud_speech,
            chatgpt_answer: settings.chatgpt_answer,
            grok_build_answer: settings.grok_build_answer,
            local_speech: settings.local_speech,
        }
    }

    pub(super) fn reap_panel(&mut self) -> io::Result<()> {
        let Some(panel) = &mut self.panel else {
            return Ok(());
        };
        let Some(process) = panel.process.try_wait()? else {
            return Ok(());
        };
        let closing = panel.closing.take();
        if closing.is_none() {
            self.desired_visible = false;
            self.panel_actions = Default::default();
            self.error = Some("Freely panel exited unexpectedly".into());
        }
        let exit = PanelExit {
            process,
            revision: closing
                .as_ref()
                .map_or(panel.revision, |closing| closing.revision),
            forced: closing
                .as_ref()
                .is_some_and(|closing| closing.shutdown.forced()),
            acknowledged: closing.is_some_and(|closing| closing.acknowledged),
        };
        let revision = self.revision;
        if let Some(proof) = self
            .hidden_idle_attempt
            .as_mut()
            .filter(|proof| revision == proof.hide_revision && proof.matches_panel_exit(&exit))
        {
            // The host establishes concealment when the matching panel has
            // acknowledged Hide and exited, independently of status polling.
            proof.acknowledged_monotonic_ns = hide_acknowledgment_time();
        }
        self.panel_exit = Some(exit);
        self.panel = None;
        Ok(())
    }
}

fn hide_acknowledgment_time() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // The observer reads this same Darwin clock through clock_gettime_ns.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return None;
    }
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
}

pub(super) fn preparation_snapshot(previous: &PanelSnapshot, captured: bool) -> PanelSnapshot {
    // Preserve an unconsumed opt-out across Hide or failed setup without
    // retaining a question, selection or any other private meeting content.
    PanelSnapshot {
        transcription_only: previous.transcription_only && !captured,
        ..Default::default()
    }
}
