//! Transitions into and out of a live session, including actions tied to a
//! specific answer generation, audio state or editor owner.
use super::idle::status_item;
use super::lifecycle::close_plan_settings;
use super::sharing::publish_screen_request;
use super::{publish, PanelRuntime};
use crate::native::meeting_accessibility::{
    AnswerControl, MeetingAudioControl, MeetingAudioRetryControl,
};
use crate::settings_window::SettingsScope;
use crate::view::presentation::Action as PresentationPickerAction;
use crate::view::screen_context::Action as ScreenPickerAction;
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    AnswerEdit, AnswerGenerationId, AnswerRetry, MeetingShortcut, MeetingStartId, PanelEvent,
    SessionSnapshot, ShellAction,
};
use gpui::AsyncApp;
use objc2_app_kit::NSTextInputClient;
use uuid::Uuid;

impl PanelRuntime {
    pub(super) fn meeting_started(
        &self,
        cx: &mut AsyncApp,
        request_id: MeetingStartId,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.meeting_context.capture_ready(request_id);
            if let Some(preparation) = view.preparation.as_mut() {
                preparation.capture_ready(request_id);
            }
            cx.notify();
        })?;
        Ok(())
    }
    pub(super) fn update_session(
        &mut self,
        cx: &mut AsyncApp,
        running: bool,
        snapshot: SessionSnapshot,
    ) -> anyhow::Result<()> {
        let previous = self.session_running(cx)?;
        let started = running && !previous;
        let ended = !running && previous;
        if started && self.close_settings(cx)? && !self.hidden {
            self.panel.show()?;
        }
        let (revoke, close_plans, language, expired) =
            self.window.update(cx, |view, window, cx| {
                let route = snapshot
                    .screen_context
                    .as_ref()
                    .filter(|_| running && !snapshot.transcription_only);
                let revoke = view.screen_picker.update_route(route, window);
                let transcript_expired = view.update_session(running, snapshot);
                self.panel.set_question_session(
                    view.question_session(),
                    running && view.session.transcription_only,
                    view.settings_language(),
                );
                if self.panel.actions_open() && !view.actions_current() {
                    view.dismiss_actions(&self.panel, false);
                }
                let expired = view.cancel_stale_diagnostics()
                    || (transcript_expired && !view.diagnostics_in_progress());
                let close_plans = if running {
                    view.close_plans()
                } else {
                    (false, false)
                };
                if started {
                    view.update_notice = None;
                    view.close_setup_editors(&self.panel);
                }
                let language = view
                    .preparation
                    .as_ref()
                    .map(|prep| prep.choices.interface_language);
                cx.notify();
                (revoke, close_plans, language, expired)
            })?;
        if expired {
            self.export_dialog.cancel();
        }
        if started {
            self.pending_update.take();
        }
        close_plan_settings(close_plans)?;
        publish_screen_request(revoke)?;
        if self.desktop && ended {
            self.panel.question.restore("", [0, 0], 0.0);
            self.reload_local_model(cx)?;
        }
        if started || ended {
            if self.desktop {
                self.set_compact(cx, running)?;
            }
            let compact = self.window.read_with(cx, |view, _| view.compact_meeting)?;
            self.panel
                .set_editor_visible(!self.desktop || (running && !compact));
            self.status_item = (!running).then(|| {
                status_item(
                    self.mtm,
                    self.send.clone(),
                    language,
                    self.hidden,
                    self.toggle_shortcut,
                    None,
                )
            });
        }
        if self.desktop && ended && self.retire_meeting_settings(cx)? && !self.hidden {
            self.panel.show()?;
        }
        Ok(())
    }

    pub(super) fn shortcut(
        &mut self,
        cx: &mut AsyncApp,
        revision: u64,
        session_id: &str,
        shortcut: MeetingShortcut,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.desktop
            || revision != self.revision
            || !self.active_meeting(running)
            || self.panel.actions_open()
            || self.panel.question.editor.hasMarkedText()
        {
            return Ok(());
        }
        let Some(compact) = self.window.read_with(cx, |view, _| {
            (view.session.active_session_id() == Some(session_id)
                && view.can_collapse_meeting()
                && match shortcut {
                    MeetingShortcut::ToggleCompact => true,
                    MeetingShortcut::ScreenContext => {
                        view.screen_context_route().is_some() && !view.screen_picker.has_automatic()
                    }
                    MeetingShortcut::Presentation => view.presentation_status().is_some(),
                })
            .then_some(view.compact_meeting)
        })?
        else {
            return Ok(());
        };
        if shortcut == MeetingShortcut::ToggleCompact {
            return self.set_compact(cx, !compact);
        }
        // Shortcuts open the same approval UI as the Actions menu.
        self.set_compact(cx, false)?;
        if shortcut == MeetingShortcut::ScreenContext {
            self.screen_action(cx, ScreenPickerAction::Open)
        } else {
            self.presentation_action(cx, PresentationPickerAction::Open)
        }
    }

    pub(super) fn shell_action(
        &self,
        cx: &mut AsyncApp,
        action: ShellAction,
    ) -> anyhow::Result<()> {
        let allowed = match &action {
            // The editor owner must be rechecked in submit_draft.
            ShellAction::Ask { .. } => false,
            ShellAction::QuickAction { .. } => self
                .window
                .read_with(cx, |view, _| view.can_quick_actions())?,
            ShellAction::StopAnswer { generation } => self
                .window
                .read_with(cx, |view, _| view.can_stop_answer(*generation))?,
            ShellAction::RetryAnswer { generation } => self.window.read_with(cx, |view, _| {
                view.can_retry_answer(AnswerRetry::Text(*generation))
            })?,
            ShellAction::End => return self.publish_end(cx),
            _ => true,
        };
        if allowed {
            publish(&PanelEvent::Action(action))?;
        }
        Ok(())
    }

    fn accepts_meeting_control(&self, running: bool) -> bool {
        self.active_meeting(running)
            && !self
                .panel
                .window
                .attachedSheet()
                .is_some_and(|sheet| sheet.isVisible())
    }

    pub(super) fn displayed_answer(
        &self,
        cx: &mut AsyncApp,
        action: AnswerAction,
        generation: AnswerGenerationId,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.accepts_meeting_control(running) {
            return Ok(());
        }
        let edit = self.window.update(cx, |view, _, cx| {
            if view.answer_control(action) != Some(AnswerControl::Displayed(action, generation)) {
                return None;
            }
            Some(match action {
                AnswerAction::Copy => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        view.session.answer.clone(),
                    ));
                    return None;
                }
                AnswerAction::Freeze => AnswerEdit::Freeze,
                AnswerAction::Unfreeze => AnswerEdit::Unfreeze,
                AnswerAction::Clear => AnswerEdit::Clear,
                AnswerAction::Detailed => AnswerEdit::Detailed,
            })
        })?;
        if let Some(edit) = edit {
            publish(&PanelEvent::EditAnswer {
                revision: self.revision,
                generation,
                edit,
            })?;
        }
        Ok(())
    }

    pub(super) fn audio_control(
        &self,
        cx: &mut AsyncApp,
        control: MeetingAudioControl,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.accepts_meeting_control(running) {
            return Ok(());
        }
        if self.window.read_with(cx, |view, _| {
            view.meeting_audio_control(control.action) == Some(control)
        })? {
            publish(&PanelEvent::MeetingAudio {
                revision: self.revision,
                session_id: control.session.to_string(),
                action: control.action,
                power_revision: control.power_revision,
            })?;
        }
        Ok(())
    }

    pub(super) fn retry_audio(
        &self,
        cx: &mut AsyncApp,
        control: MeetingAudioRetryControl,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.desktop || !self.accepts_meeting_control(running) {
            return Ok(());
        }
        if self.window.read_with(cx, |view, _| {
            view.meeting_audio_retry_control(control.source) == Some(control)
        })? {
            publish(&PanelEvent::Action(ShellAction::RetryAudioSource(
                control.request(),
            )))?;
        }
        Ok(())
    }
    pub(super) fn submit_draft(
        &self,
        cx: &mut AsyncApp,
        session: Option<Uuid>,
        submitted: Option<String>,
        running: bool,
    ) -> anyhow::Result<()> {
        if self.accepts_meeting_control(running)
            && !self.panel.question.editor.hasMarkedText()
            && self
                .window
                .read_with(cx, |view, _| view.can_submit_draft(session))?
        {
            let question =
                submitted.unwrap_or_else(|| self.panel.question.editor.string().to_string());
            if !question.trim().is_empty() {
                publish(&PanelEvent::Action(ShellAction::Ask { question }))?;
            }
        }
        Ok(())
    }

    pub(super) fn confirm_end(&mut self, cx: &mut AsyncApp, from_host: bool) -> anyhow::Result<()> {
        if !from_host
            && (!self.panel.window.isVisible()
                || !self
                    .window
                    .read_with(cx, |view, _| view.can_confirm_end())?)
        {
            return Ok(());
        }
        let session_running = self.session_running(cx)?;
        let mut settings_focus_handoff = None;
        if let Some(opened) = self.settings.as_ref().filter(|_| session_running) {
            let id = opened.id();
            let scope = self.window.read_with(cx, |view, _| {
                view.settings
                    .as_ref()
                    .filter(|settings| settings.id == id)
                    .map(|settings| settings.scope)
            })?;
            if scope.is_some_and(SettingsScope::is_meeting_only) {
                if matches!(scope, Some(SettingsScope::MeetingPrivacy))
                    && !self.can_close_settings(cx)?
                {
                    return Ok(());
                }
                // A pending answer-language save remains bound to its request when the window closes.
                let previous = opened.previous_frontmost();
                if self.close_settings(cx)? {
                    settings_focus_handoff = Some(previous);
                }
            }
        }
        self.set_compact(cx, false)?;
        let revoke = self.window.update(cx, |view, window, cx| {
            if view.cancel_diagnostics() {
                self.export_dialog.cancel();
            }
            view.presentation_picker.close();
            let revoke = view.screen_picker.close(window);
            view.confirm_end();
            self.panel.set_editor_visible(false);
            cx.notify();
            revoke
        })?;
        publish_screen_request(revoke)?;
        if let Some(previous) = settings_focus_handoff {
            self.panel.show()?;
            self.panel.focus_after_settings_handoff(previous);
        }
        Ok(())
    }
}
