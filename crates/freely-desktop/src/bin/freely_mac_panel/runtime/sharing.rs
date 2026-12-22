//! The screen picker and presentation share one panel. Opening one retires
//! the other's preview before publishing a request to the session.
use super::{publish, PanelRuntime};
use crate::view::presentation::Action as PresentationPickerAction;
use crate::view::screen_context::Action as ScreenPickerAction;
use crate::view::MeetingUiAction;
use freely_mac_host::protocol::{
    AnswerRetry, MeetingAudioSource, PanelEvent, PresentationReply, Route, ScreenContextReply,
    ScreenContextRequest,
};
use gpui::AsyncApp;
use objc2_app_kit::NSTextInputClient;
use std::io;

impl PanelRuntime {
    pub(super) fn screen_action(
        &self,
        cx: &mut AsyncApp,
        action: ScreenPickerAction,
    ) -> anyhow::Result<()> {
        if matches!(action, ScreenPickerAction::OpenPrivacySettings) {
            if self
                .window
                .update(cx, |view, _, _| view.screen_picker.is_open())?
            {
                open_screen_recording_settings();
            }
            return Ok(());
        }
        let request = self.window.update(cx, |view, window, cx| {
            if let ScreenPickerAction::OpenForRetry(generation) = &action {
                if !view.can_retry_answer(AnswerRetry::Screen(*generation)) {
                    return None;
                }
            }
            let route = view.screen_context_route().cloned();
            if matches!(
                &action,
                ScreenPickerAction::Open | ScreenPickerAction::OpenForRetry(_)
            ) && route.is_some()
            {
                view.presentation_picker.close();
                view.select_route(Route::Answer);
            }
            let question = match &action {
                ScreenPickerAction::SendOnce(preview_id)
                    if view.screen_picker.can_send_question(preview_id)
                        && !self.panel.question.editor.hasMarkedText() =>
                {
                    Some(self.panel.question.editor.string().to_string())
                }
                _ => None,
            };
            if view.screen_picker.is_sending() && matches!(action, ScreenPickerAction::Close) {
                view.note_screen_refusal();
            }
            let request = view
                .screen_picker
                .action(action, route.as_ref(), question, window);
            if let Some(request) = &request {
                view.note_screen_request(&request.action);
            }
            view.note_answer_seen();
            cx.notify();
            request
        })?;
        publish_screen_request(request)?;
        Ok(())
    }

    pub(super) fn screen_reply(
        &self,
        cx: &mut AsyncApp,
        reply: ScreenContextReply,
    ) -> anyhow::Result<()> {
        let mut sent = None;
        let follow_up = self.window.update(cx, |view, window, cx| {
            let route = view.screen_context_route().cloned();
            let was_open = view.screen_picker.is_open();
            let sending = view.screen_picker.is_sending();
            let asked = view.screen_picker.asked().map(str::to_owned);
            let request = view
                .screen_picker
                .received(reply, route.as_ref(), window, cx);
            if was_open && !view.screen_picker.is_open() {
                view.reset_scroll();
                if sending {
                    view.show_requested_answer();
                    sent = asked;
                }
                view.note_answer_seen();
            } else if sending && !view.screen_picker.is_sending() {
                view.note_screen_refusal();
            }
            cx.notify();
            request
        })?;
        // The field is free for the next question once this one is on its
        // way. New words in it stay.
        let editor = &self.panel.question.editor;
        if sent.is_some_and(|asked| !editor.hasMarkedText() && editor.string().to_string() == asked)
        {
            self.panel.question.clear();
        }
        publish_screen_request(follow_up)?;
        Ok(())
    }

    pub(super) fn presentation_action(
        &self,
        cx: &mut AsyncApp,
        action: PresentationPickerAction,
    ) -> anyhow::Result<()> {
        if matches!(action, PresentationPickerAction::OpenPrivacySettings) {
            if self
                .window
                .read_with(cx, |view, _| view.presentation_picker.is_open())?
            {
                open_screen_recording_settings();
            }
            return Ok(());
        }
        let (revoke, request) = self.window.update(cx, |view, window, cx| {
            let status = view.presentation_status().cloned();
            let revoke = if matches!(&action, PresentationPickerAction::Open)
                && status.is_some()
                && !view.presentation_picker.is_open()
            {
                view.select_route(Route::Answer);
                view.reset_scroll();
                view.screen_picker.close_picker(window)
            } else {
                None
            };
            let visible_answer = view.presentation_answer_id().map(str::to_owned);
            let was_open = view.presentation_picker.is_open();
            let request =
                view.presentation_picker
                    .action(action, status.as_ref(), visible_answer.as_deref());
            if was_open && !view.presentation_picker.is_open() {
                // Its page scrolls where the answer does.
                view.reset_scroll();
            }
            view.note_answer_seen();
            cx.notify();
            (revoke, request)
        })?;
        publish_screen_request(revoke)?;
        if let Some(request) = request {
            publish(&PanelEvent::Presentation(request))?;
        }
        Ok(())
    }

    pub(super) fn presentation_reply(
        &self,
        cx: &mut AsyncApp,
        reply: PresentationReply,
    ) -> anyhow::Result<()> {
        let follow_up = self.window.update(cx, |view, _, cx| {
            let status = view.presentation_status().cloned();
            let request = view.presentation_picker.received(reply, status.as_ref());
            view.note_answer_seen();
            cx.notify();
            request
        })?;
        if let Some(request) = follow_up {
            publish(&PanelEvent::Presentation(request))?;
        }
        Ok(())
    }
}

/// Privacy & Security at Screen & System Audio Recording, where the user
/// turns on Freely after a denial.
fn open_screen_recording_settings() {
    super::open_url(MeetingUiAction::privacy_url(
        MeetingAudioSource::SystemAudio,
    ));
}

pub(super) fn publish_screen_request(request: Option<ScreenContextRequest>) -> io::Result<()> {
    if let Some(request) = request {
        publish(&PanelEvent::ScreenContext(request))?;
    }
    Ok(())
}
