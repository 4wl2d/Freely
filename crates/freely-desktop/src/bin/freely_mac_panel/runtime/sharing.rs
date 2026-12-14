//! The screen picker and presentation share one panel. Opening one retires
//! the other's preview before publishing a request to the session.
use super::{publish, PanelRuntime};
use crate::view::presentation::Action as PresentationPickerAction;
use crate::view::screen_context::Action as ScreenPickerAction;
use freely_mac_host::protocol::{
    AnswerRetry, PanelEvent, PresentationReply, Route, ScreenContextReply, ScreenContextRequest,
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
            let request = view
                .screen_picker
                .action(action, route.as_ref(), question, window);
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
        let follow_up = self.window.update(cx, |view, window, cx| {
            let route = view.screen_context_route().cloned();
            let was_open = view.screen_picker.is_open();
            let request = view
                .screen_picker
                .received(reply, route.as_ref(), window, cx);
            if was_open && !view.screen_picker.is_open() {
                view.reset_scroll();
            }
            cx.notify();
            request
        })?;
        publish_screen_request(follow_up)?;
        Ok(())
    }

    pub(super) fn presentation_action(
        &self,
        cx: &mut AsyncApp,
        action: PresentationPickerAction,
    ) -> anyhow::Result<()> {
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
            let request =
                view.presentation_picker
                    .action(action, status.as_ref(), visible_answer.as_deref());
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
            cx.notify();
            request
        })?;
        if let Some(request) = follow_up {
            publish(&PanelEvent::Presentation(request))?;
        }
        Ok(())
    }
}

pub(super) fn publish_screen_request(request: Option<ScreenContextRequest>) -> io::Result<()> {
    if let Some(request) = request {
        publish(&PanelEvent::ScreenContext(request))?;
    }
    Ok(())
}
