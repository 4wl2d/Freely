//! Meeting controls and scrolling. When controls wrap, put them in the same
//! scroll area as the transcript so that text stays reachable at 200% scale.
use super::audio::audio_sources;
use super::{button, presentation, screen_context, sharing_control, DiagnosticsOrigin, PanelView};
use crate::appearance::{colors, EDITOR_HEIGHT, PANEL_GAP};
use crate::native::meeting_accessibility::{
    AnswerControl, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::text;
use crate::Message;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::quick_actions;
use freely_mac_host::protocol::{
    AnswerRetry, HintShortcutAvailability, MeetingAudioAction, MeetingLanguage, MeetingQuickAction,
    PresentationPhase, Route, SessionStatus, ShellAction,
};
use gpui::{
    div, prelude::*, px, rgb, App, ClickEvent, Context, Div, SharedString, Stateful, Window,
};

impl PanelView {
    pub(super) fn render_meeting(
        &self,
        panel: Div,
        scroll_controls: bool,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let screen_open = self.screen_picker.is_open();
        let controls = self.meeting_controls(language, accessibility, cx);
        let tabs = self.meeting_tabs(language, accessibility, cx);
        let scroll = if screen_open {
            &self.screen_picker.scroll
        } else {
            &self.scroll
        };
        let body = div()
            .id(if screen_open {
                "screen-context-content"
            } else {
                "session-content"
            })
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .when(scroll_controls, |body| body.flex_none())
            .when(!scroll_controls, |body| {
                body.flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(scroll)
            });
        let body = if screen_open {
            body.child(screen_context::render(
                &self.screen_picker,
                language,
                accessibility,
                cx,
            ))
        } else {
            match self.route {
                Route::Answer => self.render_answer(body, language, accessibility, cx),
                Route::Transcript => self.render_transcript(body, language, accessibility, cx),
            }
        };
        let session_content = div()
            .id("meeting-controls-and-content")
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|view, _, _, cx| view.finish_selection(cx)),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|view, _, _, cx| view.finish_selection(cx)),
            )
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(PANEL_GAP))
            .when(scroll_controls, |content| {
                content.overflow_y_scroll().track_scroll(scroll)
            })
            .child(controls)
            .when(
                self.session_running && self.preparation.is_some() && !screen_open,
                |panel| panel.child(audio_sources(self, language, accessibility, cx)),
            )
            .when(self.can_quick_actions(), |panel| {
                panel.child(self.quick_actions(language, accessibility))
            })
            .child(tabs)
            .when_some(
                self.answer_controls(language, accessibility, cx),
                |panel, controls| panel.child(controls),
            )
            .when_some(self.session.error.as_deref(), |panel, error| {
                panel.child(
                    div()
                        .flex_none()
                        .text_color(rgb(colors().danger))
                        .relative()
                        .when_some(accessibility, |row, frame| {
                            row.child(frame.marker(
                                Target::MeetingError,
                                tr("Meeting error", "Ошибка встречи").into(),
                                Some(error.to_owned()),
                            ))
                        })
                        .child(error.to_string()),
                )
            })
            .child(body);
        panel
            .when(!self.session.transcription_only, |panel| {
                panel.child(
                    div()
                        .flex_none()
                        .h(px(EDITOR_HEIGHT as f32))
                        .rounded(px(8.0))
                        .bg(rgb(colors().editor)),
                )
            })
            .child(session_content)
    }

    fn meeting_controls(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let screen_open = self.screen_picker.is_open();
        if let Some(state) = &self.end_confirmation {
            self.end_options(state, language, accessibility, cx)
        } else {
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .gap_2()
                .child(if self.session_running {
                    if self.preparation.is_some() {
                        self.meeting_panel_control(
                            "end",
                            tr("End meeting", "Завершить встречу"),
                            MeetingPanelControl::End,
                            accessibility,
                            cx,
                        )
                    } else {
                        self.action(
                            "end",
                            tr("End meeting", "Завершить встречу"),
                            ShellAction::End,
                        )
                    }
                } else {
                    self.action("start", "Start", ShellAction::Start)
                })
                .when(!self.session.transcription_only, |controls| {
                    controls.child(self.meeting_panel_control(
                        "focus-question",
                        tr("Focus question", "Поле вопроса"),
                        MeetingPanelControl::FocusQuestion,
                        accessibility,
                        cx,
                    ))
                })
                .when(self.can_open_meeting_privacy(), |controls| {
                    controls.child(self.meeting_panel_control(
                        "meeting-sharing-privacy",
                        tr("Hide for display sharing", "Скрыть для показа экрана"),
                        MeetingPanelControl::SharingPrivacy,
                        accessibility,
                        cx,
                    ))
                })
                .when(self.can_open_meeting_answer_language(), |controls| {
                    controls.child(self.meeting_panel_control(
                        "meeting-next-answer-language",
                        if self.local_whisper_preparation().is_some() {
                            tr("Languages for next meeting", "Языки следующей встречи")
                        } else {
                            tr(
                                "Answer language for next meeting",
                                "Язык ответов на следующей встрече",
                            )
                        },
                        MeetingPanelControl::NextAnswerLanguage,
                        accessibility,
                        cx,
                    ))
                })
                .when(
                    !screen_open && self.screen_context_route().is_some(),
                    |controls| {
                        let (label, action) = if self.screen_picker.is_disabling_automatic() {
                            (
                                tr(
                                    "Retry turning screen context off",
                                    "Повторить отключение контекста экрана",
                                ),
                                screen_context::Action::Close,
                            )
                        } else if self.screen_picker.has_automatic() {
                            (
                                tr(
                                    "Turn automatic screen context off",
                                    "Отключить автоматический контекст экрана",
                                ),
                                screen_context::Action::Close,
                            )
                        } else {
                            (
                                tr("Screen context", "Контекст экрана"),
                                screen_context::Action::Open,
                            )
                        };
                        controls.child(sharing_control(
                            cx,
                            accessibility,
                            "screen-context",
                            label,
                            self.screen_picker.has_automatic(),
                            action,
                        ))
                    },
                )
                .when(self.session_running, |controls| {
                    let session = self.question_session();
                    let (action, label) = if self.session.status == SessionStatus::Paused {
                        (MeetingAudioAction::Resume, tr("Resume", "Продолжить"))
                    } else {
                        (MeetingAudioAction::Pause, tr("Pause", "Пауза"))
                    };
                    controls
                        .when_some(self.meeting_audio_control(action), |controls, control| {
                            controls.child(self.meeting_panel_control(
                                "pause",
                                label,
                                MeetingPanelControl::Audio(control),
                                accessibility,
                                cx,
                            ))
                        })
                        .when(self.preparation.is_none(), |controls| {
                            controls.child(self.action("pause", label, ShellAction::TogglePause))
                        })
                        .when(self.can_submit_draft(session), |controls| {
                            controls.child(self.meeting_panel_control(
                                "ask",
                                tr("Ask", "Спросить"),
                                MeetingPanelControl::SubmitDraft(session),
                                accessibility,
                                cx,
                            ))
                        })
                })
                .when(
                    self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some(),
                    |controls| {
                        controls.child(
                            self.diagnostics_controls(
                                language,
                                DiagnosticsOrigin::Primary,
                                accessibility,
                                cx,
                            )
                            .max_w_full(),
                        )
                    },
                )
        }
    }

    fn meeting_tabs(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let screen_open = self.screen_picker.is_open();
        let presentation_status = self.presentation_status();
        let presentation_open = self.presentation_picker.is_open();
        div()
            .flex()
            .flex_wrap()
            .flex_none()
            .gap_2()
            .when(!self.session.transcription_only, |tabs| {
                tabs.child(self.meeting_panel_control(
                    "answer-tab",
                    tr("Answer", "Ответ"),
                    MeetingPanelControl::SelectRoute(Route::Answer),
                    accessibility,
                    cx,
                ))
            })
            .child(self.meeting_panel_control(
                "transcript-tab",
                tr("Transcript", "Транскрипт"),
                MeetingPanelControl::SelectRoute(Route::Transcript),
                accessibility,
                cx,
            ))
            .when(
                matches!(self.route, Route::Transcript) && !screen_open,
                |tabs| {
                    tabs.child(self.meeting_panel_control(
                        "jump-to-latest",
                        tr("Jump to latest", "К последней реплике"),
                        MeetingPanelControl::JumpToLatest,
                        accessibility,
                        cx,
                    ))
                },
            )
            .when_some(self.copy_selection_id(), |tabs, id| {
                tabs.child(self.meeting_panel_control(
                    "copy-selection",
                    tr("Copy selection", "Копировать выделенное"),
                    MeetingPanelControl::CopySelection(id),
                    accessibility,
                    cx,
                ))
            })
            .when(self.can_show_actions(), |tabs| {
                tabs.child(self.actions_button(cx))
            })
            .when_some(presentation_status, |tabs, status| {
                let label = match status.phase {
                    PresentationPhase::Idle => tr("Presentation", "Презентация"),
                    PresentationPhase::Starting => tr("Presentation starting", "Запускаем показ"),
                    PresentationPhase::Live => tr("Presentation live", "Показ активен"),
                    PresentationPhase::Neutral => {
                        tr("Presentation without source", "Показ без источника")
                    }
                };
                tabs.child(sharing_control(
                    cx,
                    accessibility,
                    "presentation",
                    label,
                    presentation_open,
                    presentation::Action::Open,
                ))
            })
    }

    fn quick_actions(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let chord = self
            .hint_shortcut
            .state
            .filter(|state| state.availability == HintShortcutAvailability::Available)
            .and_then(|state| state.chord);
        div()
            .flex()
            .flex_wrap()
            .flex_none()
            .gap_2()
            .children(quick_actions::ALL.into_iter().map(|item| {
                let id = item.id;
                let action = item.action;
                let title = tr(item.label.0, item.label.1);
                let label = match (action, chord) {
                    (MeetingQuickAction::Hint, Some(chord)) => {
                        format!("{title} · {}", chord.label())
                    }
                    _ => title.to_owned(),
                };
                self.action(id, label.clone(), ShellAction::QuickAction { action })
                    .relative()
                    .when_some(accessibility, |button, accessibility| {
                        button.child(accessibility.marker(action.into(), label, None))
                    })
            }))
    }

    fn action(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        action: ShellAction,
    ) -> Stateful<Div> {
        let send = self.send.clone();
        button(id, label, false).on_click(move |_: &ClickEvent, _: &mut Window, _: &mut App| {
            let _ = send.send(Message::Action(action.clone()));
        })
    }

    fn answer_action(
        &self,
        id: &'static str,
        label: &'static str,
        action: AnswerControl,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button(id, label, false)
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(action.message());
            }))
            .relative()
            .when_some(accessibility, |button, accessibility| {
                button.child(accessibility.answer_marker(label, action))
            })
    }

    fn answer_controls(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let stop = self
            .session
            .answer_controls
            .stop
            .filter(|generation| self.can_stop_answer(*generation));
        let retry = self
            .session
            .answer_controls
            .retry
            .filter(|retry| self.can_retry_answer(*retry));
        let mut displayed = AnswerAction::ALL
            .into_iter()
            .filter_map(|action| {
                let control = self.answer_control(action)?;
                let (english, russian) = action.name();
                Some(self.answer_action(
                    action.id(),
                    text(language, english, russian),
                    control,
                    accessibility,
                    cx,
                ))
            })
            .peekable();
        if stop.is_none() && retry.is_none() && displayed.peek().is_none() {
            return None;
        }
        let tr = |english, russian| text(language, english, russian);
        Some(
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .gap_2()
                .when_some(stop, |controls, generation| {
                    controls.child(self.answer_action(
                        "answer-stop",
                        tr("Stop answer", "Остановить ответ"),
                        AnswerControl::Stop(generation),
                        accessibility,
                        cx,
                    ))
                })
                .when_some(retry, |controls, retry| {
                    let label = match retry {
                        AnswerRetry::Text(_) => tr("Retry", "Повторить"),
                        AnswerRetry::Screen(_) => {
                            tr("Retry with a new frame", "Повторить с новым кадром")
                        }
                    };
                    controls.child(self.answer_action(
                        "answer-retry",
                        label,
                        AnswerControl::Retry(retry),
                        accessibility,
                        cx,
                    ))
                })
                .children(displayed),
        )
    }
    pub(crate) fn meeting_panel_control(
        &self,
        id: &'static str,
        label: &'static str,
        control: MeetingPanelControl,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = match control {
            MeetingPanelControl::SelectRoute(Route::Answer) => {
                matches!(self.route, Route::Answer) && !self.presentation_picker.is_open()
            }
            MeetingPanelControl::SelectRoute(Route::Transcript) => {
                matches!(self.route, Route::Transcript)
            }
            _ => false,
        };
        let caption = if control == MeetingPanelControl::UnlockPosition && self.uses_large_text() {
            text(self.settings_language(), label, "Разблокировать")
        } else {
            label
        };
        button(id, caption, selected)
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(control.message());
            }))
            .relative()
            .when_some(accessibility, |button, accessibility| {
                button.child(accessibility.meeting_panel_marker(label, control))
            })
    }
}
