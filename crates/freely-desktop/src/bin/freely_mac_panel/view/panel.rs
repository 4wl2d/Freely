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
use freely_desktop::onboarding::Step;
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, rgb, Context, CursorStyle, Div, Pixels};

impl UpdateNotice {
    fn label(&self, language: MeetingLanguage) -> String {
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
    }
}

impl PanelView {
    fn onboarding_step(&self) -> Option<Step> {
        self.preparation
            .as_ref()
            .filter(|_| !self.session_running)
            .and_then(|prep| prep.page.step())
    }

    pub(crate) fn can_set_position_lock(&self, locked: bool) -> bool {
        // The guide has no Actions menu. Only its explicit unlock is available.
        !self.position_saving
            && self.position_locked != locked
            && (self.can_show_actions() || (!locked && self.onboarding_step().is_some()))
    }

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

    pub(super) fn render_panel(&self, small_panel: bool, width: Pixels, cx: &Context<Self>) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        // When controls wrap they can consume the entire meeting height.
        // Keep the answer and transcript reachable in the same scroll area.
        let scroll_controls = self.uses_large_text()
            || (small_panel && self.preparation.is_some())
            || self.session.error.is_some()
            || self.has_diagnostics_feedback();
        let accessibility = self
            .accessibility
            .clone()
            .filter(|_| self.actions.is_none())
            .map(AccessibilityFrame::new);
        let header = self.header(language, width, accessibility.as_ref(), cx);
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
            self.render_meeting(panel, scroll_controls, width, accessibility.as_ref(), cx)
        }
    }

    pub(super) fn narrow_header(&self, width: Pixels) -> bool {
        width < px(crate::appearance::NARROW_WIDTH * f32::from(self.text_size.saved) / 100.0)
    }

    pub(super) fn header_has_actions(&self, width: Pixels) -> bool {
        self.session_running && width >= px(620.0 * f32::from(self.text_size.saved) / 100.0)
    }

    fn header_status(
        &self,
        language: MeetingLanguage,
        update: Option<&UpdateNotice>,
        short_step: bool,
    ) -> String {
        let tr = |english, russian| text(language, english, russian);
        if self.position_error {
            tr(
                "Could not save the position lock. Try again.",
                "Не удалось сохранить блокировку положения. Повторите попытку.",
            )
            .to_string()
        } else if let Some(update) = update {
            update.label(language)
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
        } else if let Some(step) = self.onboarding_step() {
            let number = step.number();
            let count = Step::COUNT;
            if short_step {
                return format!("{number}/{count}");
            }
            match language {
                MeetingLanguage::English => format!("Step {number} of {count}"),
                MeetingLanguage::Russian => format!("Шаг {number} из {count}"),
            }
        } else if self.waiting_for_call() {
            tr("Waiting for audio", "Ждём звук").into()
        } else {
            meeting_status(&self.session, language)
        }
    }

    fn update_actions(
        &self,
        row: Div,
        update: &UpdateNotice,
        language: MeetingLanguage,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        row.when(
            matches!(update, UpdateNotice::Finished(UpdateStatus::Available(_))),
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
            matches!(update, UpdateNotice::Finished(_) | UpdateNotice::Failed),
            |header| {
                header.child(
                    crate::view::option("dismiss-update-notice", tr("Dismiss", "Закрыть"), false)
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
    }

    fn header(
        &self,
        language: MeetingLanguage,
        width: Pixels,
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
        let onboarding = self.onboarding_step().is_some();
        let unlock = self.position_locked && onboarding;
        let header_update = update.filter(|_| !onboarding);
        // Keep the single header row aligned with the native editors at 200%.
        // The accessible status and button name always use the full wording.
        let scale = f32::from(self.text_size.saved) / 100.0;
        let tight = unlock && width < px(480.0 * scale);
        let short_step = unlock && width < px(350.0 * scale);
        let narrow = self.narrow_header(width);
        let timer_in_title = narrow && self.session_running;
        let gap = px(if self.session_running {
            6.0
        } else if tight {
            12.0
        } else {
            12.0 * scale
        });
        let title = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(gap)
            .pr(gap)
            .h_full()
            .when(
                (!tight || width >= px(330.0 * scale))
                    && (!self.session_running || width >= px(560.0 * scale)),
                |title| {
                    title.child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Freely"),
                    )
                },
            )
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
                            Some(self.header_status(language, update, false)),
                        ))
                    })
                    .when_else(
                        timer_in_title,
                        |title| {
                            let timer = meeting_timer(self.session.elapsed_seconds);
                            title
                                .text_sm()
                                .when_some(accessibility, |title, frame| {
                                    title.child(frame.marker(
                                        Target::MeetingTimer,
                                        tr("Elapsed time", "Время встречи").into(),
                                        Some(timer.clone()),
                                    ))
                                })
                                .child(timer)
                        },
                        |title| {
                            title.child(self.header_status(language, header_update, short_step))
                        },
                    ),
            )
            .when(self.can_drag(), |title| self.drag_header.mark(title));
        let controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(gap)
            .when_some(header_update, |row, notice| {
                self.update_actions(row, notice, language, cx)
            })
            .when(self.session_running && !narrow, |header| {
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
            .when(
                self.preparation.is_some()
                    && (self.session_running
                        || (update.is_none()
                            && !unlock
                            && width >= px(515.0 * scale)
                            && (preparing || onboarding))),
                |header| header.child(self.privacy_button(accessibility, cx)),
            )
            .when(
                self.header_has_actions(width) && self.can_show_actions(),
                |header| header.child(self.actions_button(accessibility, cx)),
            )
            .when(!narrow && self.can_collapse_meeting(), |header| {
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
            .when(unlock, |header| {
                header.child(
                    self.meeting_panel_control(
                        "unlock-position",
                        tr("Unlock position", "Разблокировать положение"),
                        MeetingPanelControl::UnlockPosition,
                        accessibility,
                        cx,
                    )
                    .when(tight, |button| button.px(px(8.0))),
                )
            })
            .child(
                self.meeting_panel_control(
                    "hide",
                    tr("Hide", "Скрыть"),
                    MeetingPanelControl::Hide,
                    accessibility,
                    cx,
                )
                .when(tight, |button| button.px(px(8.0))),
            );
        // Include the space up to the first control in the measured drag region.
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(scaled_length(HEADER_HEIGHT))
            .child(title)
            .child(controls)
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
                accessibility,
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
        // Update actions can crowd Unlock and Hide off the minimum-width
        // panel. Keep them in the scrolling guide, clear of native editors.
        let notice = self.update_notice.as_ref().map(|update| {
            let row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .p_1()
                .pb_3()
                .child(div().text_sm().max_w_full().child(update.label(language)));
            self.update_actions(row, update, language, cx)
        });
        panel.child(preparation::render_guide(prep, self, accessibility, notice))
    }
}
