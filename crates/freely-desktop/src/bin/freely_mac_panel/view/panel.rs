//! The expanded panel has a shared header. Only the body switches between
//! onboarding, provider editors, preparation and a live meeting.
use super::audio::{meeting_status, meeting_timer};
use super::{api_answers, local_answers};
use super::{
    chatgpt_settings, cloud_speech_ui, custom_answers, grok_build_settings, hint_shortcut,
    meeting_context, panel_surface, DiagnosticsOrigin, PanelView, UpdateNotice,
};
use crate::appearance::{colors, scaled_length, HEADER_HEIGHT};
use crate::native::meeting_accessibility::{
    Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::preparation::{self, Preparation};
use crate::view::text;
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use freely_mac_host::protocol::{MeetingAudioAction, MeetingLanguage};
use gpui::{div, prelude::*, px, rgb, Context, CursorStyle, Div};

impl PanelView {
    pub(super) fn can_drag(&self) -> bool {
        !self.position_locked && self.actions.is_none()
    }

    pub(super) fn drag_grip(&self, height: f32) -> Div {
        div()
            .flex_none()
            .flex()
            .h(px(height))
            .items_center()
            .justify_center()
            .when(self.can_drag(), |strip| {
                strip.cursor(CursorStyle::OpenHand).child(
                    div()
                        .w(px(38.0))
                        .h(px(3.0))
                        .rounded_full()
                        .bg(rgb(colors().muted)),
                )
            })
    }

    pub(super) fn render_panel(&self, small_panel: bool, cx: &Context<Self>) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        // When controls wrap they can consume the entire meeting height.
        // Keep the answer and transcript reachable in the same scroll area.
        let scroll_controls = self.uses_large_text() || (small_panel && self.preparation.is_some());
        let accessibility = self
            .accessibility
            .clone()
            .filter(|_| self.actions.is_none())
            .map(AccessibilityFrame::new);
        let header = self.header(language, accessibility.as_ref(), cx);
        let panel = panel_surface()
            .child(header)
            .when(self.settings_error, |panel| {
                panel.child(div().text_color(rgb(colors().danger)).child(tr(
                    "Could not open Settings. Try again.",
                    "Не удалось открыть настройки. Повторите попытку.",
                )))
            })
            .when(
                !self.session_running
                    && self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some(),
                |panel| {
                    panel.child(self.diagnostics_controls(
                        language,
                        DiagnosticsOrigin::Primary,
                        accessibility.as_ref(),
                        cx,
                    ))
                },
            );
        if let Some(prep) = self.preparation.as_ref().filter(|_| !self.session_running) {
            self.render_setup(panel, prep, accessibility.as_ref(), cx)
        } else {
            self.render_meeting(panel, scroll_controls, accessibility.as_ref(), cx)
        }
    }

    fn header_status(&self, language: MeetingLanguage, update: Option<&UpdateNotice>) -> String {
        let tr = |english, russian| text(language, english, russian);
        if self.position_error {
            tr(
                "Could not save the position lock. Try again.",
                "Не удалось сохранить блокировку положения. Повторите попытку.",
            )
            .to_string()
        } else if let Some(update) = update {
            match update {
                UpdateNotice::Checking => {
                    tr("Checking for updates…", "Проверяем обновления…").into()
                }
                UpdateNotice::Finished(UpdateStatus::Current) => tr(
                    "Freely is up to date",
                    "Установлена актуальная версия Freely",
                )
                .into(),
                UpdateNotice::Finished(UpdateStatus::Available(tag)) => {
                    format!("{} {tag}", tr("New version", "Новая версия"))
                }
                UpdateNotice::Finished(UpdateStatus::Unpublished) => tr(
                    "No stable release published",
                    "Стабильный выпуск ещё не опубликован",
                )
                .into(),
                UpdateNotice::Failed => tr(
                    "Could not check for updates",
                    "Не удалось проверить обновления",
                )
                .into(),
            }
        } else if self.chatgpt_settings.open {
            tr("ChatGPT plan", "План ChatGPT").into()
        } else if self.grok_build_settings.open {
            "Grok Build".into()
        } else if self.cloud_speech.open {
            tr("Speech settings", "Настройки речи").into()
        } else if self.meeting_context.is_open() {
            tr("Context and instructions", "Контекст и инструкции").into()
        } else if self.custom_answers.open {
            tr("Custom answer server", "Свой сервер ответов").into()
        } else if self.api_answers.as_ref().is_some_and(|pane| pane.open) {
            tr("API answer models", "Модели ответов через API").into()
        } else if self.local_answers.as_ref().is_some_and(|pane| pane.open) {
            tr("Local answer models", "Локальные модели ответов").into()
        } else if let Some(update) = self.probe_tick {
            format!("Passive update {update}/100")
        } else if let Some(step) = self
            .preparation
            .as_ref()
            .filter(|_| !self.session_running)
            .and_then(|prep| prep.page.step())
        {
            let number = step.number();
            let count = freely_desktop::onboarding::Step::COUNT;
            match language {
                MeetingLanguage::English => format!("Step {number} of {count}"),
                MeetingLanguage::Russian => format!("Шаг {number} из {count}"),
            }
        } else if self.waiting_for_call() {
            tr("Waiting for meeting audio", "Ожидание звука встречи").into()
        } else {
            meeting_status(&self.session, language)
        }
    }

    fn header(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let preparing = self
            .preparation
            .as_ref()
            .is_some_and(Preparation::is_preparing);
        let update = self.update_notice.as_ref().filter(|_| {
            !self.session_running
                && !self.plan_settings_open()
                && !self.meeting_context.is_open()
                && !self.custom_answers.open
        });
        let status = self.header_status(language, update);
        let title = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_3()
            .h_full()
            .child(div().text_lg().child("Freely"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(colors().muted))
                    .relative()
                    .when_some(accessibility, |status_view, accessibility| {
                        status_view.child(accessibility.marker(
                            Target::Status,
                            tr("Meeting status", "Статус встречи").into(),
                            Some(status.clone()),
                        ))
                    })
                    .child(status),
            )
            .when(self.can_drag(), |title| self.drag_header.mark(title));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .h(scaled_length(HEADER_HEIGHT))
            .child(title)
            .when(
                matches!(
                    update,
                    Some(UpdateNotice::Finished(UpdateStatus::Available(_)))
                ),
                |header| {
                    header.child(
                        crate::view::option(
                            "open-update-releases",
                            tr("Open releases", "Открыть релизы"),
                            false,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if !view.session_running
                                && matches!(
                                    view.update_notice,
                                    Some(UpdateNotice::Finished(UpdateStatus::Available(_)))
                                )
                            {
                                cx.open_url(RELEASES_URL);
                            }
                        })),
                    )
                },
            )
            .when(
                matches!(
                    update,
                    Some(UpdateNotice::Finished(_) | UpdateNotice::Failed)
                ),
                |header| {
                    header.child(
                        crate::view::option(
                            "dismiss-update-notice",
                            tr("Dismiss", "Закрыть"),
                            false,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if matches!(
                                view.update_notice,
                                Some(UpdateNotice::Finished(_) | UpdateNotice::Failed)
                            ) {
                                view.update_notice = None;
                                cx.notify();
                            }
                        })),
                    )
                },
            )
            .when(self.session_running, |header| {
                let timer = meeting_timer(self.session.elapsed_seconds);
                header.child(
                    div()
                        .relative()
                        .when_some(accessibility, |row, frame| {
                            row.child(frame.marker(
                                Target::MeetingTimer,
                                tr("Elapsed time", "Время встречи").into(),
                                Some(timer.clone()),
                            ))
                        })
                        .child(timer),
                )
            })
            .when(self.can_collapse_meeting(), |header| {
                header.child(self.meeting_panel_control(
                    "collapse-meeting",
                    tr("Collapse", "Свернуть"),
                    MeetingPanelControl::Collapse,
                    accessibility,
                    cx,
                ))
            })
            .when(preparing && self.can_open_settings(), |header| {
                header.child(hint_shortcut::appearance_button(
                    "hint-shortcut-settings",
                    tr("Settings", "Настройки"),
                    None,
                    accessibility,
                    cx,
                ))
            })
            .when_some(
                self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech),
                |header, control| {
                    header.child(self.meeting_panel_control(
                        "speech-revoke",
                        tr("Stop sending audio", "Остановить передачу аудио"),
                        MeetingPanelControl::Audio(control),
                        accessibility,
                        cx,
                    ))
                },
            )
            .child(self.meeting_panel_control(
                "hide",
                tr("Hide", "Скрыть"),
                MeetingPanelControl::Hide,
                accessibility,
                cx,
            ))
    }

    fn render_setup(
        &self,
        panel: Div,
        prep: &Preparation,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = prep.choices.interface_language;
        let answer_settings = self.local_answers.as_ref().filter(|local| local.open);
        let api_settings = self.api_answers.as_ref().filter(|api| api.open);
        if self.grok_build_settings.open {
            return panel.child(grok_build_settings::render(
                &self.grok_build_settings,
                language,
                cx,
            ));
        }
        if self.chatgpt_settings.open {
            return panel.child(chatgpt_settings::render(
                &self.chatgpt_settings,
                language,
                cx,
            ));
        }
        if self.cloud_speech.awaiting_consent() {
            return panel.child(cloud_speech_ui::render_consent(
                &self.cloud_speech,
                language,
                accessibility,
                cx,
            ));
        }
        if self.cloud_speech.open {
            return panel.child(cloud_speech_ui::render(
                &self.cloud_speech,
                language,
                &self.provider_fields,
                cx,
            ));
        }
        if self.meeting_context.is_open() {
            return panel.child(meeting_context::render(
                &self.meeting_context,
                language,
                None,
                cx,
            ));
        }
        if self.custom_answers.open {
            return panel.child(custom_answers::render(
                &self.custom_answers,
                language,
                &self.provider_fields,
                accessibility,
                cx,
            ));
        }
        if let Some(api) = api_settings {
            return panel.child(api_answers::render(api, language, accessibility, cx));
        }
        if let Some(local) = answer_settings {
            return panel.child(local_answers::render(local, language, accessibility, cx));
        }
        if prep.is_preparing() {
            return panel.child(preparation::render(prep, self, accessibility, cx));
        }
        panel.child(preparation::render_guide(prep, self, accessibility))
    }
}
