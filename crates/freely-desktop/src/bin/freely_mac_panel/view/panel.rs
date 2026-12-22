//! The expanded panel has a shared header. Only the body switches between
//! onboarding, provider editors, preparation and a live meeting.
use super::api_answers::editor::Editor;
use super::{api_answers, local_answers};
use super::{
    chatgpt_settings, cloud_speech_ui, custom_answers, grok_build_settings, meeting_context,
    panel_surface, DiagnosticsOrigin, PanelView, UpdateNotice,
};
use crate::native::meeting_accessibility::Frame as AccessibilityFrame;
use crate::preparation::{self, Preparation};
use crate::view::text;
use crate::Message;
use freely_desktop::theme::space;
use freely_desktop::updates::UpdateStatus;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, relative, AnyElement, Context, Div, KeyDownEvent, Pixels};

/// The share of the panel's height that messages above a Prepare page or
/// an editor may take. Past it they scroll on their own, so several notices
/// at large text never squeeze the page and its primary action out of view.
const SETUP_MESSAGES_SHARE: f32 = 0.4;

/// How diagnostics are offered above the page while no meeting runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiagnosticsShape {
    /// What the report holds, with its actions.
    Banner,
    /// One row of actions.
    Controls,
}

/// Messages above a Prepare page or editor, in their own bounded scroll
/// area.
fn setup_messages(panel: Div, messages: Option<Div>) -> Div {
    panel.children(messages.map(|messages| {
        let messages = div()
            .id("setup-messages")
            .flex_none()
            .max_h(relative(SETUP_MESSAGES_SHARE))
            .child(messages);
        freely_desktop::page::area("setup-messages", messages)
    }))
}

impl UpdateNotice {
    pub(super) fn label(&self, language: MeetingLanguage) -> String {
        let tr = |english, russian| text(language, english, russian);
        match self {
            UpdateNotice::Checking => tr("Checking for updates…", "Проверяем обновления…").into(),
            UpdateNotice::Finished(UpdateStatus::Current) => tr(
                "Freely is up to date",
                "Установлена актуальная версия Freely",
            )
            .into(),
            UpdateNotice::Finished(UpdateStatus::Available(tag)) => {
                format!("{} {tag}", tr("New version", "Новая версия"))
            }
            UpdateNotice::Finished(UpdateStatus::Unpublished) => tr(
                "No stable release is published yet",
                "Стабильный выпуск ещё не опубликован",
            )
            .into(),
            UpdateNotice::Failed => tr(
                "Could not check for updates",
                "Не удалось проверить обновления",
            )
            .into(),
        }
    }
}

impl PanelView {
    pub(crate) fn can_set_position_lock(&self, locked: bool) -> bool {
        // The guide has no Actions menu. Only its explicit unlock is available.
        !self.position_saving
            && self.position_locked != locked
            && (self.can_show_actions() || (!locked && self.onboarding_step().is_some()))
    }

    pub(super) fn can_drag(&self) -> bool {
        !self.position_locked && self.actions.is_none()
    }

    /// The panel with its messages in the page flow.
    pub(super) fn render_panel(&self, small_panel: bool, width: Pixels, cx: &Context<Self>) -> Div {
        let language = self.settings_language();
        // When controls wrap they can consume the entire meeting height.
        // Keep the answer and transcript reachable in the same scroll area.
        let scroll_controls = self.uses_large_text()
            || (small_panel && self.preparation.is_some())
            || self.session.error.is_some()
            || self.has_diagnostics_feedback();
        // One frame per render pass: the header, the body and the messages
        // publish their accessibility nodes together.
        let accessibility = self
            .accessibility
            .clone()
            .filter(|_| self.actions.is_none())
            .map(AccessibilityFrame::new);
        let notices = self.notices(language);
        let inline_notice = self.notice_in_header();
        let header = self.header(
            language,
            width,
            notices.first(),
            inline_notice,
            accessibility.as_ref(),
            cx,
        );
        let messages = self.notice_stack(
            notices,
            language,
            small_panel,
            width,
            accessibility.as_ref(),
        );
        let diagnostics = self
            .diagnostics_shape(small_panel)
            .map(|shape| match shape {
                DiagnosticsShape::Banner => {
                    self.diagnostics_banner(language, accessibility.as_ref(), cx)
                }
                DiagnosticsShape::Controls => self.diagnostics_controls(
                    language,
                    DiagnosticsOrigin::Primary,
                    accessibility.as_ref(),
                    cx,
                ),
            });
        let panel = panel_surface().child(header).children(diagnostics);
        if let Some(prep) = self.preparation.as_ref().filter(|_| !self.session_running) {
            // On Prepare the messages open the page, with the receipt.
            self.render_setup(panel, messages, prep, accessibility.as_ref(), cx)
        } else if let Some(state) = &self.end_confirmation {
            self.render_end(panel, state, small_panel, width, accessibility.as_ref())
        } else {
            // In a meeting they follow the composer, which stays the first
            // body row under the native editor.
            self.render_meeting(
                panel,
                scroll_controls,
                width,
                messages,
                accessibility.as_ref(),
                cx,
            )
        }
    }

    /// Diagnostics above the page while no meeting runs. The explanation
    /// sits outside the page's scroll area. Where it would crowd out the
    /// page and its primary action (large text or a small panel), the
    /// single row of controls stays instead. A failure the page explains
    /// itself has nothing here.
    pub(super) fn diagnostics_shape(&self, small_panel: bool) -> Option<DiagnosticsShape> {
        if self.session_running || self.diagnostics_owner(DiagnosticsOrigin::Primary).is_none() {
            return None;
        }
        let error = self.session.error.as_deref();
        let told = self
            .preparation
            .as_ref()
            .zip(error)
            .is_some_and(|(prep, error)| preparation::failure_is_told(prep, error));
        if told {
            // A lone button above the headline would look like the advice, so
            // only a save and its outcome show here. Actions keeps the rest.
            self.has_diagnostics_feedback()
                .then_some(DiagnosticsShape::Controls)
        } else if error.is_some() && !small_panel && !self.uses_large_text() {
            Some(DiagnosticsShape::Banner)
        } else {
            Some(DiagnosticsShape::Controls)
        }
    }

    pub(super) fn narrow_header(&self, width: Pixels) -> bool {
        width < px(crate::appearance::NARROW_WIDTH * f32::from(self.text_size.saved) / 100.0)
    }

    /// Whether the header shows Actions: in a meeting and on Prepare at every
    /// width, so the way to everything else never moves. While the Settings
    /// window holds Prepare's choices it stays, disabled.
    pub(super) fn header_has_actions(&self) -> bool {
        self.session_running
            || self.can_show_actions()
            || self.settings_hold_setup()
            || self.preparing_notes()
    }

    fn render_setup(
        &self,
        panel: Div,
        messages: Option<Div>,
        prep: &Preparation,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = prep.choices.interface_language;
        // The page that is drawn now says what Return does on it.
        self.on_return.note(None);
        let ui = Editor {
            language,
            accessibility,
            on_return: &self.on_return,
            cx,
        };
        let reload = |id| self.reload_button(id, language, accessibility);
        let fields = &self.provider_fields;
        let mut messages = messages;
        let page = if self.grok_build_settings.open {
            grok_build_settings::render(&self.grok_build_settings, ui, reload("grok-build"))
                .into_any_element()
        } else if self.chatgpt_settings.open {
            chatgpt_settings::render(&self.chatgpt_settings, ui, fields).into_any_element()
        } else if self.cloud_speech.awaiting_consent() {
            cloud_speech_ui::render_consent(&self.cloud_speech, language, accessibility, cx)
                .into_any_element()
        } else if self.cloud_speech.open {
            cloud_speech_ui::render(&self.cloud_speech, ui, fields, reload("cloud-speech"))
                .into_any_element()
        } else if self.meeting_context.notes_open() {
            meeting_context::render_notes(self, language, accessibility).into_any_element()
        } else if self.custom_answers.open {
            custom_answers::render(&self.custom_answers, ui, fields, reload("custom-answers"))
                .into_any_element()
        } else if let Some(api) = self.api_answers.as_ref().filter(|api| api.open) {
            api_answers::render(api, ui, fields, reload("api-answers")).into_any_element()
        } else if let Some(local) = self.local_answers.as_ref().filter(|local| local.open) {
            local_answers::render(local, ui, fields, reload("local-answers")).into_any_element()
        } else if prep.is_preparing() {
            preparation::render(prep, self, accessibility, cx).into_any_element()
        } else {
            // The guide's messages open its scroll area, above the page.
            let messages = messages.take().map(|messages| messages.mb(px(space::L)));
            preparation::render_guide(prep, self, accessibility, messages).into_any_element()
        };
        setup_messages(panel, messages).child(self.keyboard_page(prep, page))
    }

    /// Holds the keyboard for whatever page fills the panel, so Tab goes on
    /// from the page's start and Return takes its next step, also after the
    /// control that opened the page is gone.
    fn keyboard_page(&self, prep: &Preparation, page: AnyElement) -> Div {
        let send = self.send.clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .when_some(prep.setup_focus.clone(), |ground, focus| {
                ground
                    .track_focus(&focus)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        // A focused control keeps Return for itself.
                        if key.key == "enter"
                            && !key.modifiers.modified()
                            && !event.is_held
                            && focus.is_focused(window)
                        {
                            cx.stop_propagation();
                            let _ = send.send(Message::PageStep);
                        }
                    })
            })
            .child(page)
    }
}
