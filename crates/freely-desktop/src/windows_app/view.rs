//! Render and navigate the primary panel and Settings window. Child modules
//! own each screen, while commands return to the same SetupWindow entity.

mod answers;
mod appearance;
mod audio;
mod languages;
mod meeting;
mod meeting_answer;
mod onboarding;
mod privacy;
mod settings;
mod setup;
mod speech;
mod style;

use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::settings_window::Section;
use crate::windows_app::{
    chatgpt_settings, context_settings, diagnostics, grok_build_settings, Desktop, LiveMeeting,
    SetupWindow, UpdateCheck,
};
use answers::{render_answer_setup, selected_answer};
use appearance::render_hint_shortcut_editor;
use freely_desktop::onboarding::Step;
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use freely_desktop::windows_onboarding::Action as GuideAction;
use freely_storage::InterfaceLanguage;
use gpui::{div, prelude::*, rgb, Context, Div, FontWeight, KeyDownEvent, Window};
use meeting::{render_compact_meeting, render_meeting};
use settings::{display_privacy_notice, render_display_share_confirmation, render_settings_window};
use setup::render_setup;
use speech::{render_speech_consent, render_speech_setup};
pub(super) use style::Style;

impl Render for SetupWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::text_scale::apply(window, cx);
        let guide = self.desktop.as_ref().and_then(Desktop::guide);
        let language = self
            .desktop
            .as_ref()
            .map_or(InterfaceLanguage::English, |d| {
                d.settings.interface_language
            });
        let hidden = self.display_ui_hidden();
        let primary = self.primary_window(window);
        let translucent = if primary {
            self.translucent_backdrop
        } else {
            super::backdrop::supports_translucency(window)
        };
        let opacity = self
            .desktop
            .as_ref()
            .filter(|_| translucent && !hidden)
            .map_or(1., |desktop| desktop.settings.panel_opacity());
        let style = Style::new(window, language, opacity, cx);
        if primary {
            self.prepare_actions(window, cx);
        }
        let accessibility = self.accessibility_frame(window, cx);
        if !primary {
            return self
                .settings_for_window(window)
                .map_or_else(div, |settings| {
                    render_settings_window(self, settings, accessibility.as_ref(), style, cx)
                });
        }
        let action_frame = accessibility.as_ref().filter(|_| self.actions.is_some());
        let accessibility = accessibility.as_ref().filter(|_| self.actions.is_none());
        let live = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref());
        let compact = live.is_some_and(LiveMeeting::is_compact);
        let confirming_end = live.is_some_and(|live| live.confirm_end);

        let backdrop = style.backdrop;
        let confirmation = self.display_share.as_ref().filter(|owner| owner.confirming);
        let screen = match (hidden, confirmation, self.desktop.as_ref(), live) {
            (true, _, _, _) => div(),
            (_, _, _, _) if self.settings_window.is_some() => style.card().child(style.t(
                "Close Freely Settings to continue meeting preparation.",
                "Закройте настройки Freely, чтобы продолжить подготовку к встрече.",
            )),
            (_, Some(owner), _, _) => {
                render_display_share_confirmation(owner, accessibility, style, cx)
            }
            (_, _, _, Some(live)) if compact => {
                render_compact_meeting(live, accessibility, style, cx)
            }
            (_, _, Some(desktop), _) => render_desktop(desktop, self, accessibility, style, cx),
            _ => div()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Prepare a meeting"),
                )
                .child(style.muted("Speech is local by default. Capture is off.")),
        };
        let meeting = live.filter(|live| {
            !hidden
                && self.settings_window.is_none()
                && confirmation.is_none()
                && !live.confirm_end
                && self.hint_shortcut_editor.is_none()
        });
        let toolbar = meeting.map(|live| meeting::toolbar(live, self, accessibility, style, cx));
        // Leave room for the reading pane. When enlarged text or a very small
        // window needs extra rows, scroll all controls with the content.
        let size = window.viewport_size();
        let pin_toolbar = !compact
            && size.width >= window.rem_size() * 27.
            && size.height >= window.rem_size() * 17.;
        let (pinned, scrolling) = if pin_toolbar {
            (toolbar, None)
        } else {
            (None, toolbar)
        };
        let privacy_control = (!hidden
            && self.settings_window.is_none()
            && confirmation.is_none()
            && !confirming_end
            && meeting.is_none()
            && self
                .desktop
                .as_ref()
                .is_some_and(|desktop| !desktop.stopping))
        .then(|| {
            let status = self.privacy_status();
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(style.privacy_toggle(status, accessibility, cx))
                        .when(self.primary_privacy_control_visible(), |row| {
                            row.child(style.setup_control(
                                cx,
                                accessibility,
                                AccessibilityTarget::PrepareDisplayPrivacy,
                                "display-privacy-confirm",
                                style.t(
                                    "Hide Freely for full-display sharing",
                                    "Скрыть Freely для показа всего экрана",
                                ),
                                false,
                            ))
                        }),
                )
                .children(style.privacy_notice(status, false, accessibility, cx))
                .when_some(
                    self.display_share.as_ref().and_then(|owner| owner.notice),
                    |control, notice| {
                        control.child(style.muted(display_privacy_notice(style, notice)))
                    },
                )
        });
        let (above_screen, below_screen) = if guide.is_some() {
            (None, privacy_control.map(|control| control.mt_4()))
        } else {
            (privacy_control.map(|control| control.mb_3()), None)
        };

        div()
            .relative()
            .size_full()
            .bg(backdrop.fill)
            .track_focus(&self.action_focus)
            .capture_key_down(cx.listener(Self::actions_key_down))
            .capture_key_up(cx.listener(Self::actions_key_up))
            .on_key_down(cx.listener(Self::panel_navigation))
            .when(backdrop.content_tint.is_some(), |root| {
                if compact {
                    root.p_1()
                } else {
                    root.p_2()
                }
            })
            .text_color(rgb(style.ink))
            .child(
                div()
                    .id("primary-column")
                    .tab_group()
                    .size_full()
                    .flex()
                    .flex_col()
                    .when_some(backdrop.content_tint, |panel, tint| panel.bg(tint))
                    .when_some(pinned, |panel, toolbar| {
                        panel.child(
                            toolbar
                                .flex_none()
                                .px_3()
                                .py_2()
                                .border_b_1()
                                .border_color(rgb(style.outline)),
                        )
                    })
                    .child(
                        div()
                            .id(if compact {
                                "meeting-bar"
                            } else if confirming_end {
                                "end-confirmation"
                            } else if self.speech_consent.is_some() {
                                "cloud-speech-consent"
                            } else if self.speech_setup.is_some() {
                                "cloud-speech-setup"
                            } else if let Some(guide) =
                                guide.filter(|_| self.settings_chrome_visible())
                            {
                                // Each page owns scroll and focus state. A long provider form
                                // must not reopen a later step scrolled past its heading.
                                match guide.step {
                                    Step::Welcome => "welcome",
                                    Step::Audio => "guide-audio",
                                    Step::Speech => "guide-speech",
                                    Step::Answers => "guide-answers",
                                    Step::Ready => "guide-ready",
                                }
                            } else {
                                "meeting-panel"
                            })
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .when(compact, |panel| panel.px_2().py_1())
                            .when(!compact && meeting.is_some(), |panel| panel.p_3())
                            .when(!compact && meeting.is_none(), |panel| panel.p_6())
                            .when_some(meeting.filter(|_| !compact), |panel, live| {
                                panel.track_scroll(&live.panel_scroll)
                            })
                            .when_some(scrolling, |panel, toolbar| panel.child(toolbar.mb_1()))
                            .children(above_screen)
                            .child(screen)
                            .children(below_screen),
                    ),
            )
            .children(self.render_actions(window, action_frame, style, cx))
            .when_some(accessibility.or(action_frame), |root, frame| {
                root.child(frame.flush_marker())
            })
            .when_some(self.smoke_color, |root, color| {
                root.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h_10()
                        .bg(rgb(color)),
                )
            })
    }
}

impl SetupWindow {
    fn panel_navigation(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.actions.is_some()
            || self.display_ui_hidden()
            || self.native_dialog_open()
            || !self.settings_accepts_control(window)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if mods.alt || mods.platform {
            return;
        }
        if key == "tab" && !mods.control {
            if mods.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
        } else if !mods.shift
            && ((!mods.control && key == "escape")
                || (mods.control && super::keyboard::command_key(key) == "["))
        {
            if !event.is_held {
                self.back_from_panel(window, cx);
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn back_from_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let live = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref());
        if self
            .display_share
            .as_ref()
            .is_some_and(|owner| owner.confirming)
        {
            self.cancel_display_privacy(cx);
        } else if live.is_some_and(|meeting| meeting.confirm_end) {
            self.continue_meeting(window, cx);
        } else if self.hint_shortcut_editor.is_some() {
            self.close_hint_shortcuts(cx);
        } else if self.speech_consent.is_some() {
            self.cancel_speech_consent(cx);
        } else if self.pending_plan_start.is_some() {
            self.cancel_pending_plan_start(cx);
        } else if let Some(editor) = &self.speech_setup {
            if editor.review().is_some() {
                self.cancel_chunked_test(cx);
            } else {
                self.close_speech_setup(cx);
            }
        } else if self.chatgpt_settings.is_some() {
            self.close_chatgpt_settings(cx);
        } else if self.grok_build_settings.is_some() {
            self.close_grok_build_settings(cx);
        } else if self.answer_setup.is_some() {
            self.close_answers(cx);
        } else if let Some(context) = &self.context_settings {
            if context.confirming_delete() {
                self.profile_action(freely_desktop::profiles::Action::CancelDelete, window, cx);
            } else {
                self.close_context_settings(cx);
            }
        } else if let Some(meeting) = live {
            if meeting.screen_control.blocks_questions() {
                self.close_screen_context(window, cx);
            } else if meeting.presentation.picker.is_some() {
                self.close_presentation_picker(cx);
            } else if meeting.preferences_open {
                self.set_meeting_preferences(false, cx);
            } else if meeting.transcript_selection.is_some() {
                self.jump_to_latest(cx);
            } else if meeting.expanded {
                self.collapse_meeting(window, cx);
            }
        } else if self
            .settings_for_window(window)
            .is_some_and(|settings| settings.section != Section::Audio)
        {
            self.close_settings(cx);
        } else if let Some(chooser) = self.desktop.as_ref().and_then(|desktop| desktop.chooser) {
            self.toggle_chooser(chooser, cx);
        } else if self.local_model_options_open {
            self.local_model_options_open = false;
            cx.notify();
        } else if !self.primary_window(window) {
            self.close_settings(cx);
        } else {
            self.guide_action(GuideAction::Back, cx);
        }
    }
}

fn render_desktop(
    desktop: &Desktop,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if let Some(settings) = view.context_settings.as_ref().filter(|_| desktop.is_idle()) {
        return context_settings::render(settings, style, cx);
    }
    let shortcut_editor = view.hint_shortcut_editor.as_ref().filter(|_| {
        !desktop.stopping
            && desktop
                .meeting
                .as_ref()
                .is_none_or(|live| !live.confirm_end)
    });
    let content = if let Some(editor) = shortcut_editor {
        render_hint_shortcut_editor(
            desktop,
            editor,
            view.translucent_backdrop,
            accessibility,
            style,
            cx,
        )
    } else {
        match desktop.meeting.as_ref() {
            Some(live) => render_meeting(live, view, accessibility, style, cx),
            None if desktop.stopping => {
                div().child(style.t("Ending meeting…", "Завершаем встречу…"))
            }
            None if view.pending_plan_start.is_some() => style
                .card()
                .child(
                    style.muted(if desktop.settings.grok_build_answer.is_some() {
                        style.t(
                            "Checking the selected Grok Build model…",
                            "Проверяем выбранную модель Grok Build…",
                        )
                    } else {
                        style.t(
                            "Checking the selected ChatGPT account and model…",
                            "Проверяем выбранный аккаунт ChatGPT и модель…",
                        )
                    }),
                )
                .when_some(selected_answer(desktop, style), |panel, model| {
                    panel.child(style.muted(model))
                })
                .child(style.control(
                    cx,
                    "cancel-plan-start",
                    style.t("Cancel start", "Отменить запуск"),
                    false,
                    SetupWindow::cancel_pending_plan_start,
                )),
            None => render_preparation(desktop, view, accessibility, style, cx),
        }
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(content)
        .when(view.can_open_settings(), |column| {
            column.child(style.actions_button(cx, accessibility, false))
        })
        .when(
            desktop.guide().is_none() && view.diagnostics_visible(),
            |column| column.child(diagnostics::render(view, None, style, cx)),
        )
        .when(
            desktop.onboarding.is_none()
                && desktop.is_idle()
                && view.speech_consent.is_none()
                && view.pending_plan_start.is_none(),
            |element| element.child(render_updates(&desktop.update_check, style, cx)),
        )
        .when_some(desktop.error.as_ref(), |element, error| {
            let meeting_accessibility = accessibility.filter(|_| {
                desktop.guide().is_some()
                    || view.answer_setup.is_some()
                    || view.next_answer_language().is_some()
                    || desktop
                        .meeting
                        .as_ref()
                        .is_some_and(|live| live.confirm_end && !live.saving)
            });
            element.child(style.window_feedback(error.clone(), meeting_accessibility))
        })
}

fn render_updates(state: &UpdateCheck, style: Style, cx: &Context<SetupWindow>) -> Div {
    let status = match state {
        UpdateCheck::Idle => None,
        UpdateCheck::Checking => Some(
            style
                .t("Checking for updates…", "Проверяем обновления…")
                .into(),
        ),
        UpdateCheck::Checked(UpdateStatus::Current) => Some(
            style
                .t(
                    "Freely is up to date.",
                    "Установлена актуальная версия Freely.",
                )
                .into(),
        ),
        UpdateCheck::Checked(UpdateStatus::Available(tag)) => Some(format!(
            "{} {tag}",
            style.t("Available version", "Доступная версия"),
        )),
        UpdateCheck::Checked(UpdateStatus::Unpublished) => Some(
            style
                .t("Stable release pending.", "Ожидается стабильный выпуск.")
                .into(),
        ),
        UpdateCheck::Failed => Some(
            style
                .t("Update check failed.", "Не удалось проверить обновления.")
                .into(),
        ),
    };
    style
        .card()
        .when_some(status, |card, status| card.child(style.muted(status)))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(!matches!(state, UpdateCheck::Checking), |actions| {
                    actions.child(style.control(
                        cx,
                        "check-for-updates",
                        style.t("Check for updates", "Проверить обновления"),
                        false,
                        SetupWindow::check_updates,
                    ))
                })
                .when(
                    matches!(state, UpdateCheck::Checked(UpdateStatus::Available(_))),
                    |actions| {
                        actions.child(style.control(
                            cx,
                            "open-freely-release",
                            style.t("Open release page", "Открыть страницу выпуска"),
                            true,
                            |_, cx| cx.open_url(RELEASES_URL),
                        ))
                    },
                ),
        )
}

fn render_preparation(
    desktop: &Desktop,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if let Some(settings) = &view.chatgpt_settings {
        chatgpt_settings::render(settings, style, cx)
    } else if let Some(settings) = &view.grok_build_settings {
        grok_build_settings::render(desktop, settings, style, cx)
    } else if let Some(start) = &view.speech_consent {
        render_speech_consent(desktop, start, accessibility, style, cx)
    } else if let Some(editor) = &view.speech_setup {
        render_speech_setup(desktop, editor, false, style, cx)
    } else if let Some(editor) = &view.answer_setup {
        render_answer_setup(desktop, editor, accessibility, false, style, cx)
    } else if let Some(guide) = desktop.guide() {
        onboarding::render(guide, desktop, view, accessibility, style, cx)
    } else {
        render_setup(
            desktop,
            view.transcription_only,
            view.local_model_options_open,
            view.meeting_context_draft.as_ref(),
            accessibility,
            style,
            cx,
        )
    }
}
