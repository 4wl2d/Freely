//! Transitions into and out of a live session, including actions tied to a
//! specific answer generation, audio state or editor owner.
use super::idle::status_item;
use super::lifecycle::close_plan_settings;
use super::sharing::publish_screen_request;
use super::{publish, PanelRuntime};
use crate::native::meeting_accessibility::{
    AnswerControl, MeetingAudioControl, MeetingAudioRetryControl,
};
use crate::view::presentation::Action as PresentationPickerAction;
use crate::view::screen_context::Action as ScreenPickerAction;
use crate::view::{AnswerRequest, Copied, HeardQuestion, MeetingFix, MeetingUiAction};
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    AnswerEdit, AnswerGenerationId, AnswerRetry, MeetingAudioAction, MeetingQuickAction,
    MeetingShortcut, MeetingStartId, PanelEvent, SessionSnapshot, ShellAction,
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
                let answers = view.session_running.then_some(view.session.answer_controls);
                let changed = view.shows_change(running, &snapshot);
                let transcript_expired = view.update_session(running, snapshot);
                view.note_page(answers);
                self.panel.set_question_session(
                    view.question_session(),
                    running && view.session.transcription_only,
                    view.settings_language(),
                );
                self.panel.set_question_prompt(&view.question_prompt());
                // The page hears of new words a moment after they are typed,
                // so the editor itself says whether it is free.
                let written = self.panel.question.editor.written();
                if let Some(draft) = view.page.returned_draft(&view.session, written) {
                    let end = draft.encode_utf16().count();
                    self.panel.question.restore(&draft, [end, 0], 0.0);
                }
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
                if changed | view.take_trace_moved() {
                    cx.notify();
                }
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
            // Remember what was asked so the answer card can name it.
            let request = match &action {
                ShellAction::QuickAction { action } => Some(Some(AnswerRequest::Quick(*action))),
                ShellAction::RetryAnswer { generation } => Some(
                    self.window
                        .read_with(cx, |view, _| view.answer_request(*generation).cloned())?,
                ),
                _ => None,
            };
            publish(&PanelEvent::Action(action))?;
            if let Some(request) = request {
                self.window.update(cx, |view, _, cx| {
                    view.note_answer_request(request);
                    // An explicit request shows its progress, answer or
                    // refusal where the user is looking.
                    view.show_requested_answer();
                    cx.notify();
                })?;
            }
        }
        Ok(())
    }

    /// The host shows the answer to a deliberate request: Hint or a question
    /// from the panel, the global shortcut, the launcher or Shortcuts. An
    /// open screen or Presentation sheet keeps the choice in progress, and
    /// the Answer tab is marked when the answer arrives. The strip stays as
    /// it is: its line shows the progress, the answer's first words or the
    /// refusal, with the way to the rest, so asking never covers the call.
    /// `asked` is the question behind the answer, when it was typed. It may
    /// come from the launcher or Shortcuts, which only the host knows.
    pub(super) fn show_requested_answer(
        &self,
        cx: &mut AsyncApp,
        asked: Option<String>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if let Some(question) = asked {
                view.meeting_ui.asked_elsewhere(question, &view.session);
            }
            view.show_requested_answer();
            cx.notify();
        })?;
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
                    view.note_copied(Copied::Answer, cx);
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
            if edit == AnswerEdit::Detailed {
                self.window.update(cx, |view, _, cx| {
                    view.note_answer_request(Some(AnswerRequest::Detailed));
                    cx.notify();
                })?;
            }
        }
        Ok(())
    }

    /// The question about cloud audio was answered. Asked from the strip, it
    /// only needed the room of the panel.
    fn leave_stop_question(&mut self, cx: &mut AsyncApp, running: bool) -> anyhow::Result<()> {
        if self.window.update(cx, |view, _, _| {
            std::mem::take(&mut view.meeting_ui.stop_from_strip)
        })? {
            self.back_to_strip(cx, running)?;
        }
        Ok(())
    }

    pub(super) fn audio_control(
        &mut self,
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
            if control.action == MeetingAudioAction::RevokeCloudSpeech {
                self.leave_stop_question(cx, running)?;
            }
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
    /// Sends the question in the editor, or `submitted`, the words Return
    /// was pressed on.
    pub(super) fn submit_draft(
        &self,
        cx: &mut AsyncApp,
        session: Option<Uuid>,
        submitted: Option<String>,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.accepts_meeting_control(running)
            || self.panel.question.editor.hasMarkedText()
            || !self
                .window
                .read_with(cx, |view, _| view.can_submit_draft(session))?
        {
            return Ok(());
        }
        let pressed_return = submitted.is_some();
        let draft = submitted.unwrap_or_else(|| self.panel.question.editor.string().to_string());
        let question = draft.trim().to_owned();
        if question.is_empty() {
            // A stray Return costs nothing and says nothing. Only a button
            // that was painted for words that are gone explains itself.
            if !pressed_return {
                self.window.update(cx, |view, _, cx| {
                    view.meeting_ui.draft_feedback = true;
                    cx.notify();
                })?;
            }
            return Ok(());
        }
        publish(&PanelEvent::Action(ShellAction::Ask {
            question: draft.clone(),
        }))?;
        self.window.update(cx, |view, _, cx| {
            view.note_answer_request(Some(AnswerRequest::Question(question)));
            let session = view.session.clone();
            view.page.sent(draft, &session);
            view.show_requested_answer();
            cx.notify();
        })?;
        // The field is free for the next question. Undo brings the words
        // back, and so does a refusal.
        self.panel.question.clear();
        Ok(())
    }

    /// Asks the question that the other side said, if it is still the one
    /// the button was painted for.
    pub(super) fn answer_this(
        &self,
        cx: &mut AsyncApp,
        asked: HeardQuestion,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.accepts_meeting_control(running) {
            return Ok(());
        }
        let question = self
            .window
            .read_with(cx, |view, _| view.heard_question())?
            .filter(|(current, _)| *current == asked)
            .map(|(_, question)| question);
        if let Some(question) = question {
            publish(&PanelEvent::Action(ShellAction::Ask {
                question: question.clone(),
            }))?;
            self.window.update(cx, |view, _, cx| {
                view.note_heard(asked, question.clone());
                view.note_answer_request(Some(AnswerRequest::Question(question)));
                view.show_requested_answer();
                cx.notify();
            })?;
        }
        Ok(())
    }

    pub(super) fn open_meeting_fix(
        &self,
        cx: &mut AsyncApp,
        fix: MeetingFix,
        running: bool,
    ) -> anyhow::Result<()> {
        if self.accepts_meeting_control(running)
            && self.window.read_with(cx, |view, _| view.offers_fix(fix))?
        {
            super::open_url(fix.url());
        }
        Ok(())
    }

    pub(super) fn meeting_ui(
        &mut self,
        cx: &mut AsyncApp,
        action: MeetingUiAction,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.accepts_meeting_control(running) {
            return Ok(());
        }
        match action {
            MeetingUiAction::OpenPrivacySettings(source) => {
                let offered = self
                    .window
                    .read_with(cx, |view, _| view.offers_privacy_settings(source))?;
                if offered {
                    super::open_url(MeetingUiAction::privacy_url(source));
                }
            }
            MeetingUiAction::ReviewStopCloudAudio => {
                // The end choices replace the body, where the question is
                // drawn, so it is not offered over them.
                let available = self
                    .window
                    .read_with(cx, |view, _| view.can_review_stop_cloud_audio())?;
                if available {
                    // The confirmation explains the consequence in the
                    // expanded body. The strip has no room for it.
                    let strip = self.window.read_with(cx, |view, _| view.compact_meeting)?;
                    self.set_compact(cx, false)?;
                    self.window.update(cx, |view, _, cx| {
                        view.meeting_ui.confirm_stop_cloud = true;
                        view.meeting_ui.stop_cloud_scroll = Default::default();
                        view.meeting_ui.stop_from_strip = strip;
                        cx.notify();
                    })?;
                }
            }
            MeetingUiAction::ReviewEnd => return self.confirm_end(cx, false),
            MeetingUiAction::ReadAnswer => {
                self.set_compact(cx, false)?;
                self.show_requested_answer(cx, None)?;
            }
            MeetingUiAction::CancelStopCloudAudio => {
                self.window.update(cx, |view, _, cx| {
                    view.meeting_ui.confirm_stop_cloud = false;
                    cx.notify();
                })?;
                self.leave_stop_question(cx, running)?;
            }
            MeetingUiAction::DismissDraftFeedback => self.window.update(cx, |view, _, cx| {
                view.meeting_ui.draft_feedback = false;
                cx.notify();
            })?,
            MeetingUiAction::DismissCaptureNote => self.window.update(cx, |view, _, cx| {
                view.meeting_ui.capture_note_read = true;
                cx.notify();
            })?,
            MeetingUiAction::DismissError(key) => self.window.update(cx, |view, _, cx| {
                // Only the error the button was drawn with can be closed.
                if crate::view::error_key(&view.session) == key {
                    view.meeting_ui.dismissed_error = crate::view::ShownError::of(&view.session);
                    cx.notify();
                }
            })?,
            MeetingUiAction::GoOnWithoutStopped(revision) => {
                self.window.update(cx, |view, _, cx| {
                    view.put_stopped_audio_aside(revision);
                    cx.notify();
                })?
            }
            MeetingUiAction::PutSilenceAside => self.window.update(cx, |view, _, cx| {
                view.meeting_ui.silence_put_aside = true;
                cx.notify();
            })?,
            MeetingUiAction::ManagePresentation => {
                self.set_compact(cx, false)?;
                self.presentation_action(cx, PresentationPickerAction::Open)?;
            }
            MeetingUiAction::ShowMessage(turn) => self.window.update(cx, |view, _, cx| {
                view.meeting_ui.message = Some(turn);
                cx.notify();
            })?,
            MeetingUiAction::RequestUpdatedAnswer(generation) => {
                let request = self.window.read_with(cx, |view, _| {
                    view.can_request_updated_answer(generation).then(|| {
                        let detailed = AnswerControl::Displayed(AnswerAction::Detailed, generation);
                        (
                            view.answer_request(generation).cloned(),
                            view.answer_control(AnswerAction::Detailed) == Some(detailed),
                        )
                    })
                })?;
                if let Some((Some(AnswerRequest::Detailed), true)) = request {
                    // A detailed answer asks again for the same displayed
                    // question, exactly as the Detailed tool does.
                    return self.displayed_answer(cx, AnswerAction::Detailed, generation, running);
                }
                if let Some((request, _)) = request {
                    // An unnamed answer, one about a picture, or a detailed one
                    // that can no longer be repeated, has no request to send
                    // again. A hint asks
                    // again about the latest conversation.
                    let (action, request) = match request {
                        Some(AnswerRequest::Question(question)) => (
                            ShellAction::Ask {
                                question: question.clone(),
                            },
                            AnswerRequest::Question(question),
                        ),
                        Some(AnswerRequest::Quick(action)) => (
                            ShellAction::QuickAction { action },
                            AnswerRequest::Quick(action),
                        ),
                        Some(AnswerRequest::Detailed | AnswerRequest::Screen(_)) | None => {
                            let action = MeetingQuickAction::Hint;
                            (
                                ShellAction::QuickAction { action },
                                AnswerRequest::Quick(action),
                            )
                        }
                    };
                    publish(&PanelEvent::Action(action))?;
                    self.window.update(cx, |view, _, cx| {
                        view.note_answer_request(Some(request));
                        cx.notify();
                    })?;
                }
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
        if session_running && self.settings.is_some() {
            settings_focus_handoff = self.leave_meeting_settings(cx)?;
            if settings_focus_handoff.is_none() {
                return Ok(());
            }
            self.unfold_after_settings(cx)?;
        }
        let strip = self.window.read_with(cx, |view, _| view.compact_meeting)?;
        self.set_compact(cx, false)?;
        let revoke = self.window.update(cx, |view, window, cx| {
            if view.cancel_diagnostics() {
                self.export_dialog.cancel();
            }
            view.presentation_picker.close();
            let revoke = view.screen_picker.close(window);
            if view.can_confirm_end() {
                view.confirm_end();
                view.note_end_from_strip(strip);
                self.panel.cover_question();
            }
            // Tab and Return belong to the End page now, not to a button of
            // the page it replaced.
            if let Some(focus) = view
                .preparation
                .as_ref()
                .and_then(|prep| prep.setup_focus.as_ref())
            {
                window.focus(focus);
            }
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
