//! Meeting controls and scrolling. When controls wrap, put them in the same
//! scroll area as the transcript so that text stays reachable at 200% scale.
use super::audio::audio_sources;
use super::{button, presentation, screen_context, sharing_control, DiagnosticsOrigin, PanelView};
use crate::appearance::{colors, scaled_length, EDITOR_HEIGHT, PANEL_GAP, QUESTION_ACTIONS};
use crate::native::meeting_accessibility::{
    AnswerControl, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::text;
use crate::Message;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::quick_actions;
use freely_mac_host::protocol::{
    AnswerRetry, HintShortcutAvailability, MeetingAudioAction, MeetingLanguage, PresentationPhase,
    Route, SessionStatus, ShellAction,
};
use gpui::{
    div, prelude::*, px, rgb, App, ClickEvent, Context, Div, SharedString, Stateful, Window,
};

impl PanelView {
    pub(super) fn render_meeting(
        &self,
        panel: Div,
        scroll_controls: bool,
        width: gpui::Pixels,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        if let Some(state) = &self.end_confirmation {
            // A separate scroll area always opens at the confirmation, even
            // after the transcript followed a long meeting to its last line.
            return panel.child(
                div()
                    .id("meeting-end-options")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.end_options(state, language, accessibility, cx)),
            );
        }
        let screen_open = self.screen_picker.is_open();
        let controls = self.meeting_controls(language, width, accessibility, cx);
        let narrow = self.narrow_header(width);
        let answer_open = matches!(self.route, Route::Answer) && !screen_open;
        let notice_after_answer = narrow && answer_open;
        let tabs = self.meeting_tabs(language, narrow, accessibility, cx);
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
            .when_else(narrow, |body| body.p(px(8.)), |body| body.p_3())
            .bg(colors().card())
            .rounded_lg()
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
            .gap(px(if narrow { 6.0 } else { PANEL_GAP }))
            .when(scroll_controls, |content| {
                content.overflow_y_scroll().track_scroll(scroll)
            })
            .child(controls)
            .when(self.capture_privacy && !notice_after_answer, |row| {
                row.child(self.privacy_notice(accessibility, false))
            })
            .child(tabs)
            .when(
                self.has_diagnostics_feedback()
                    && self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some(),
                |content| {
                    content.child(self.diagnostics_controls(
                        language,
                        DiagnosticsOrigin::Primary,
                        accessibility,
                        cx,
                    ))
                },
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
            .child(body)
            .when(self.capture_privacy && notice_after_answer, |row| {
                row.child(self.privacy_notice(accessibility, false))
            })
            .when(
                narrow && answer_open && self.narrow_audio_below_answer(language),
                |row| row.child(audio_sources(self, language, accessibility, cx)),
            );
        panel
            .when(!self.session.transcription_only, |panel| {
                panel.child(self.composer(language, accessibility, cx))
            })
            .child(session_content)
    }

    // The native editor sits over the left side of this row. Its companion
    // actions remain reachable above a long transcript, even at minimum size.
    fn composer(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |en, ru| text(language, en, ru);
        let session = self.question_session();
        let editor = div()
            .id("focus-question")
            .tab_index(0)
            .flex_1()
            .h_full()
            .rounded(px(8.0))
            .bg(rgb(colors().editor))
            .focus(|style| style.shadow(colors().focus_ring()))
            .on_click(cx.listener(|view, _, _, _| {
                let _ = view.send.send(MeetingPanelControl::FocusQuestion.message());
            }))
            .relative()
            .when_some(frame, |editor, frame| {
                editor.child(frame.meeting_panel_marker(
                    tr("Focus question", "Поле вопроса"),
                    MeetingPanelControl::FocusQuestion,
                    None,
                ))
            });
        let side = div()
            .flex_none()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(6.0))
            .w(scaled_length(QUESTION_ACTIONS))
            .pl_2()
            .when(self.can_submit_draft(session), |side| {
                side.child(
                    self.meeting_panel_control(
                        "ask",
                        tr("Ask ↵", "Спросить ↵"),
                        MeetingPanelControl::SubmitDraft(session),
                        frame,
                        cx,
                    )
                    .justify_center()
                    .w_full()
                    .px_1(),
                )
            })
            .when(
                !self.uses_large_text() && self.can_quick_actions(),
                |side| side.child(self.hint_button(language, frame).w_full()),
            );
        div()
            .flex()
            .flex_none()
            .h(px(EDITOR_HEIGHT as f32))
            .child(editor)
            .child(side)
    }

    pub(super) fn pause_control(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (action, label) = if self.session.status == SessionStatus::Paused {
            (
                MeetingAudioAction::Resume,
                text(language, "Resume", "Продолжить"),
            )
        } else if self.compact_meeting || self.uses_large_text() {
            (MeetingAudioAction::Pause, text(language, "Pause", "Пауза"))
        } else {
            (
                MeetingAudioAction::Pause,
                text(language, "Pause meeting", "Приостановить встречу"),
            )
        };
        if self.preparation.is_none() && self.session_running {
            return Some(self.action("pause", label, ShellAction::TogglePause));
        }
        let control = self.meeting_audio_control(action)?;
        Some(self.meeting_panel_control(
            "pause",
            label,
            MeetingPanelControl::Audio(control),
            frame,
            cx,
        ))
    }

    pub(super) fn end_button(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.meeting_panel_control(
            "end",
            text(language, "End meeting…", "Завершить…"),
            MeetingPanelControl::End,
            frame,
            cx,
        )
        .text_color(rgb(colors().danger))
    }

    fn meeting_controls(
        &self,
        language: MeetingLanguage,
        width: gpui::Pixels,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let narrow_header = self.narrow_header(width);
        let has_actions = self.header_has_actions(width);
        let audio =
            self.session_running && self.preparation.is_some() && !self.screen_picker.is_open();
        if narrow_header && self.preparation.is_some() && self.session_running {
            return self.narrow_session_controls(language, accessibility, cx);
        }
        let inline = has_actions
            && !self.waiting_for_call()
            && super::audio::audio_recovery(&self.session, language).is_none()
            && self
                .meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech)
                .is_none();
        let session = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .children(self.pause_control(language, accessibility, cx))
            .when(!has_actions && self.can_show_actions(), |row| {
                row.child(self.actions_button(accessibility, cx))
            })
            .when_some(
                self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                |row, control| {
                    row.child(
                        self.meeting_panel_control(
                            "speech-revoke",
                            tr("Stop sending audio", "Остановить передачу аудио"),
                            MeetingPanelControl::Audio(control),
                            accessibility,
                            cx,
                        )
                        .text_sm()
                        .px_2(),
                    )
                },
            )
            .when_else(
                audio && inline,
                |row| {
                    row.child(div().min_w_0().flex_1().pl_2().child(audio_sources(
                        self,
                        language,
                        accessibility,
                        cx,
                    )))
                },
                |row| row.child(div().flex_1()),
            )
            .child(if !self.session_running {
                self.action("start", "Start", ShellAction::Start)
            } else if self.preparation.is_none() {
                self.action(
                    "end",
                    tr("End meeting", "Завершить встречу"),
                    ShellAction::End,
                )
            } else {
                self.end_button(language, accessibility, cx)
            });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .child(session)
            .when(audio && !inline, |row| {
                row.child(audio_sources(self, language, accessibility, cx))
            })
    }

    // Moving the normal source meters below an answer keeps its first line
    // visible. Keep the transcript last so following the latest line works.
    fn narrow_audio_below_answer(&self, language: MeetingLanguage) -> bool {
        self.session_running
            && self.preparation.is_some()
            && super::audio::audio_recovery(&self.session, language).is_none()
    }

    // At large text sizes keep the frequent commands in one row. Individual
    // sources and secondary answer tools remain in Actions, but recovery,
    // revocation, stop and retry must never depend on opening a menu.
    fn narrow_session_controls(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let show_sources = !self.screen_picker.is_open()
            && (matches!(self.route, Route::Transcript)
                || !self.narrow_audio_below_answer(language));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .items_center()
                    .children(self.pause_control(language, frame, cx))
                    .when(self.can_quick_actions(), |row| {
                        row.child(self.hint_button(language, frame))
                    })
                    .when(self.can_show_actions(), |row| {
                        row.child(self.actions_button(frame, cx))
                    })
                    .when_some(
                        self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                        |row, control| {
                            row.child(self.meeting_panel_control(
                                "speech-revoke",
                                text(language, "Stop sending audio", "Остановить передачу аудио"),
                                MeetingPanelControl::Audio(control),
                                frame,
                                cx,
                            ))
                        },
                    ),
            )
            .when(show_sources, |row| {
                row.child(audio_sources(self, language, frame, cx))
            })
    }

    fn meeting_tabs(
        &self,
        language: MeetingLanguage,
        narrow: bool,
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
            .child(div().flex_1())
            .when(
                narrow && self.session_running && self.preparation.is_some(),
                |tabs| tabs.child(self.end_button(language, accessibility, cx)),
            )
            .when(
                matches!(self.route, Route::Transcript) && !screen_open && !narrow,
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
            .when(
                !narrow && self.uses_large_text() && self.can_quick_actions(),
                |tabs| tabs.child(self.hint_button(language, accessibility)),
            )
            .when_some(
                self.answer_controls(language, narrow, accessibility, cx),
                |tabs, controls| tabs.child(controls),
            )
            .when(
                !screen_open
                    && self.screen_context_route().is_some()
                    && (self.screen_picker.has_automatic()
                        || self.screen_picker.is_disabling_automatic()),
                |tabs| {
                    let label = if self.screen_picker.is_disabling_automatic() {
                        tr(
                            "Retry turning screen context off",
                            "Повторить отключение контекста экрана",
                        )
                    } else {
                        tr(
                            "Turn automatic screen context off",
                            "Отключить автоматический контекст экрана",
                        )
                    };
                    tabs.child(sharing_control(
                        cx,
                        accessibility,
                        "screen-context",
                        label,
                        true,
                        screen_context::Action::Close,
                    ))
                },
            )
            .when_some(
                presentation_status
                    .filter(|status| presentation_open || status.phase != PresentationPhase::Idle),
                |tabs, status| {
                    let label = match status.phase {
                        PresentationPhase::Idle => tr("Presentation", "Презентация"),
                        PresentationPhase::Starting => {
                            tr("Presentation starting", "Запускаем показ")
                        }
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
                },
            )
    }

    fn hint_button(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Stateful<Div> {
        let item = quick_actions::HINT;
        let title = text(language, item.label.0, item.label.1);
        let chord = self
            .hint_shortcut
            .state
            .filter(|state| state.availability == HintShortcutAvailability::Available)
            .and_then(|state| state.chord);
        let label = chord.map_or_else(
            || title.to_owned(),
            |key| format!("{title} · {}", key.label()),
        );
        self.action(
            item.id,
            if language == MeetingLanguage::English {
                label.clone()
            } else {
                title.to_owned()
            },
            ShellAction::QuickAction {
                action: item.action,
            },
        )
        .relative()
        .justify_center()
        .text_sm()
        .px_1()
        .when_some(accessibility, |button, frame| {
            button.child(frame.marker(Target::Hint, label, None))
        })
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
            .text_sm()
            .px_2()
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
        narrow: bool,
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
            // Keep clearing out of the row of non-destructive answer tools.
            .filter(|action| {
                *action != AnswerAction::Clear && (!narrow || *action == AnswerAction::Unfreeze)
            })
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
                .max_w_full()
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
            MeetingPanelControl::SetCapturePrivacy(_) => self.capture_privacy,
            MeetingPanelControl::Audio(control) => control.action == MeetingAudioAction::Resume,
            _ => false,
        };
        let caption = match control {
            MeetingPanelControl::Actions if self.uses_large_text() => {
                text(self.settings_language(), "Actions", "Действия")
            }
            MeetingPanelControl::SetCapturePrivacy(false) if self.uses_large_text() => {
                text(self.settings_language(), "Privacy on ⚠︎", "Защита вкл. ⚠︎")
            }
            // The source and live activity are adjacent. Keep the full
            // command in VoiceOver and the searchable menu.
            MeetingPanelControl::Audio(control)
                if matches!(control.action, MeetingAudioAction::PauseSource(_)) =>
            {
                text(self.settings_language(), "Pause", "Пауза")
            }
            MeetingPanelControl::Audio(control)
                if matches!(control.action, MeetingAudioAction::ResumeSource(_)) =>
            {
                text(self.settings_language(), "Resume", "Продолжить")
            }
            MeetingPanelControl::UnlockPosition if self.uses_large_text() => {
                text(self.settings_language(), label, "Разблокировать")
            }
            MeetingPanelControl::End if self.compact_meeting || self.uses_large_text() => {
                text(self.settings_language(), "End…", "Завершить…")
            }
            _ => label,
        };
        let button = if matches!(control, MeetingPanelControl::SubmitDraft(_)) {
            let palette = colors();
            super::components::button_base(id, caption)
                .bg(rgb(palette.focus))
                .text_color(rgb(palette.panel))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .hover(|style| style.underline())
                .focus(|style| style.shadow(palette.focus_ring()))
        } else {
            button(id, caption, selected)
        };
        button
            .when(self.session_running, |button| button.text_sm().px_2())
            .when(self.uses_large_text() && self.session_running, |button| {
                button.px(px(8.0))
            })
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(control.message());
            }))
            .relative()
            .when_some(accessibility, |button, accessibility| {
                let help = matches!(control, MeetingPanelControl::SetCapturePrivacy(_))
                    .then(|| self.privacy_warning());
                button.child(accessibility.meeting_panel_marker(label, control, help))
            })
    }
}
