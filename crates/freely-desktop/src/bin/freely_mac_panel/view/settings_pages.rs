//! Layout for the shared Settings window. The matching navigation and action
//! guards live in settings.rs and are rechecked by runtime/settings.rs.
use super::{
    answer_models_settings, hint_shortcut, meeting_context, panel_surface, settings_control,
    whisper_language, DiagnosticsOrigin, PanelView, SettingsSurface,
};
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::preparation::{self, Preparation};
use crate::settings_window::{SettingsControl, SettingsScope, SettingsSection, SharingPreparation};
use crate::view::text;
use crate::Message;
use freely_mac_host::protocol::{
    MeetingLanguage, DISPLAY_SHARE_SHOW_SHORTCUT, DISPLAY_SHARE_UNLOCK_SHORTCUT,
};
use freely_storage::DesktopLocalSpeechModel;
use gpui::{div, prelude::*, Context, Div, KeyDownEvent, Stateful, WindowId};

impl PanelView {
    pub(super) fn render_settings(&self, settings: &SettingsSurface, cx: &Context<Self>) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let frame = settings.accessibility.clone().map(AccessibilityFrame::new);
        let id = settings.id;
        let layout = self.settings_layout(settings, frame.as_ref(), cx);
        match settings.section {
            SettingsSection::Interface => {
                layout.when_some(self.hint_shortcut.state, |layout, state| {
                    layout.child(hint_shortcut::render(self, id, state, frame.as_ref(), cx))
                })
            }
            SettingsSection::SoundAndSpeech => {
                layout.when_some(self.preparation.as_ref(), |layout, prep| {
                    layout.child(self.render_settings_speech(prep, id, frame.as_ref(), cx))
                })
            }
            SettingsSection::ContextAndInstructions => {
                self.context_page(layout, settings, frame.as_ref(), cx)
            }
            SettingsSection::AnswerModels
                if matches!(settings.scope, SettingsScope::MeetingAnswerLanguage) =>
            {
                layout.child(
                    div()
                        .id("settings-next-meeting-languages")
                        .flex()
                        .flex_col()
                        .gap_4()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(answer_models_settings::render_answer_language(
                            self,
                            id,
                            true,
                            frame.as_ref(),
                            cx,
                        ))
                        .when_some(self.local_whisper_preparation(), |pane, prep| {
                            pane.child(whisper_language::render(
                                self,
                                prep,
                                id,
                                true,
                                frame.as_ref(),
                                cx,
                            ))
                        }),
                )
            }
            SettingsSection::AnswerModels => {
                layout.child(answer_models_settings::render(self, id, frame.as_ref(), cx))
            }
            SettingsSection::Privacy => self.privacy_page(layout, settings, frame.as_ref(), cx),
            SettingsSection::Diagnostics => layout
                .child(tr(
                    "Save a JSON report with Freely's status and timings.",
                    "Сохраните статус и замеры Freely в формате JSON.",
                ))
                .child(self.diagnostics_controls(
                    language,
                    DiagnosticsOrigin::Settings(id),
                    frame.as_ref(),
                    cx,
                )),
        }
    }

    fn settings_layout(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        let send = self.send.clone();
        let allow_navigation = self.can_navigate_settings();
        let sections = [
            (
                "settings-interface",
                tr("Interface", "Интерфейс"),
                SettingsSection::Interface,
                Target::SettingsInterface,
            ),
            (
                "settings-sound-and-speech",
                tr("Sound and speech", "Звук и речь"),
                SettingsSection::SoundAndSpeech,
                Target::SettingsSoundAndSpeech,
            ),
            (
                "settings-answer-models",
                tr("Answer models", "Модели ответов"),
                SettingsSection::AnswerModels,
                Target::SettingsAnswerModels,
            ),
            (
                "settings-context-and-instructions",
                tr("Context and instructions", "Контекст и инструкции"),
                SettingsSection::ContextAndInstructions,
                Target::SettingsContextAndInstructions,
            ),
            (
                "settings-privacy",
                tr("Privacy", "Приватность"),
                SettingsSection::Privacy,
                Target::SettingsPrivacy,
            ),
            (
                "settings-diagnostics",
                tr("Diagnostics", "Диагностика"),
                SettingsSection::Diagnostics,
                Target::SettingsDiagnostics,
            ),
        ];
        panel_surface()
            .rounded_none()
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if !event.is_held
                    && (key.key == "escape"
                        || (key.key == "w"
                            && key.modifiers.platform
                            && !key.modifiers.shift
                            && !key.modifiers.alt
                            && !key.modifiers.control))
                {
                    cx.stop_propagation();
                    let _ = send.send(Message::CloseSettingsWindow(id));
                }
            })
            .when(
                !matches!(settings.scope, SettingsScope::MeetingAnswerLanguage),
                |layout| {
                    layout.child(
                        div().flex().flex_wrap().gap_2().children(
                            sections
                                .into_iter()
                                .filter(|(_, _, section, _)| settings.scope.allows(*section))
                                .map(|(name, label, section, target)| {
                                    settings_control(
                                        name,
                                        label,
                                        section == settings.section,
                                        allow_navigation
                                            .then_some(SettingsControl::Select(id, section)),
                                        target,
                                        frame,
                                        cx,
                                    )
                                }),
                        ),
                    )
                },
            )
    }

    fn context_page(
        &self,
        layout: Div,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        layout.when_some(settings.instructions_slot.as_ref(), |layout, slot| {
            let surface = meeting_context::ContextSurface {
                id,
                slot,
                accessibility: frame,
            };
            let content = if self.meeting_context.is_open() {
                meeting_context::render(&self.meeting_context, language, Some(surface), cx)
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when_some(self.meeting_context.saved_preset(), |pane, preset| {
                        pane.child(format!(
                            "{} · {}",
                            tr("Saved preset", "Сохранённый пресет"),
                            meeting_context::preset_label(preset, language)
                        ))
                    })
                    .when(self.meeting_context.custom_profile_selected(), |pane| {
                        pane.child(tr(
                            "A custom profile is selected for the next meeting.",
                            "Для следующей встречи выбран свой профиль.",
                        ))
                    })
                    .when(self.meeting_context.available(), |pane| {
                        pane.child(div().flex().child(meeting_context::context_control(
                            "settings-edit-instructions",
                            tr("Edit instructions", "Редактировать инструкции"),
                            false,
                            meeting_context::Action::Open,
                            Some(surface),
                            cx,
                        )))
                        .child(div().flex().child(
                            meeting_context::context_control(
                                "settings-edit-profiles",
                                tr("Custom profiles", "Свои профили"),
                                false,
                                meeting_context::Action::OpenProfiles,
                                Some(surface),
                                cx,
                            ),
                        ))
                    })
            };
            layout.child(
                div()
                    .id("settings-context-content")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            )
        })
    }

    fn privacy_page(
        &self,
        layout: Div,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        let recovery = self.display_share_recovery;
        let unlock = DISPLAY_SHARE_UNLOCK_SHORTCUT.label();
        let show = DISPLAY_SHARE_SHOW_SHORTCUT.label();
        let recovery_text = match language {
            MeetingLanguage::English => format!(
                "After sharing, press {unlock} to unlock Freely. Then press {show} to show its windows."
            ),
            MeetingLanguage::Russian => format!(
                "После показа нажмите {unlock}, чтобы снять блокировку Freely. Затем нажмите {show}, чтобы открыть его окна."
            ),
        };
        let status = match settings.sharing {
            SharingPreparation::Available if recovery.verified() => tr(
                "Both recovery shortcuts work. You can now hide Freely.",
                "Оба сочетания проверены. Теперь можно скрыть Freely.",
            ),
            SharingPreparation::Available if recovery.checking && recovery.shortcuts_available => {
                tr(
                    "Press both shortcuts now to test them.",
                    "Нажмите оба сочетания, чтобы проверить их.",
                )
            }
            SharingPreparation::Available if recovery.checking => tr(
                "Allow Accessibility access in macOS to test the extra recovery shortcuts.",
                "Разрешите универсальный доступ в macOS, чтобы проверить сочетания для возврата.",
            ),
            SharingPreparation::Available => tr(
                "Test the recovery shortcuts before hiding Freely.",
                "Проверьте сочетания для возврата, прежде чем скрывать Freely.",
            ),
            SharingPreparation::Pending => tr("Hiding Freely…", "Скрываем Freely…"),
            SharingPreparation::Failed => tr(
                "Freely could not enable the display sharing lock. Try again.",
                "Не удалось включить блокировку для показа экрана. Повторите попытку.",
            ),
        };
        layout.child(
            div()
                .id("sharing-privacy-settings")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(self.privacy_button(frame, cx)),
                )
                .child(self.privacy_notice(frame, true).mt_2())
                .child(
                    div()
                        .mt_4()
                        .mb_2()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tr(
                            "Hide Freely for display sharing",
                            "Скрыть Freely для показа экрана",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .relative()
                                .when_some(frame, |row, frame| {
                                    row.child(frame.marker(
                                        Target::SettingsPrivacyStatus,
                                        status.into(),
                                        Some(format!("{status} {recovery_text}")),
                                    ))
                                })
                                .child(status),
                        )
                        .child(recovery_text)
                        .when(recovery.checking && !recovery.shortcuts_available, |pane| {
                            pane.child(settings_control(
                                "settings-enable-sharing-recovery",
                                tr(
                                    "Enable recovery shortcuts",
                                    "Включить сочетания для возврата",
                                ),
                                false,
                                Some(SettingsControl::EnablePrivacyRecovery(id)),
                                Target::SettingsEnablePrivacyRecovery,
                                frame,
                                cx,
                            ))
                        })
                        .when(!recovery.checking, |pane| {
                            pane.child(settings_control(
                                "settings-test-sharing-recovery",
                                tr(
                                    "Test recovery shortcuts",
                                    "Проверить сочетания для возврата",
                                ),
                                false,
                                Some(SettingsControl::TestPrivacyRecovery(id)),
                                Target::SettingsTestPrivacyRecovery,
                                frame,
                                cx,
                            ))
                        })
                        .when(
                            self.can_prepare_display_share()
                                && settings.sharing != SharingPreparation::Pending,
                            |pane| {
                                pane.child(div().flex().child(settings_control(
                                    "settings-hide-for-sharing",
                                    tr(
                                        "Hide Freely for display sharing",
                                        "Скрыть Freely для показа экрана",
                                    ),
                                    false,
                                    Some(SettingsControl::HideForSharing(id)),
                                    Target::SettingsHideForSharing,
                                    frame,
                                    cx,
                                )))
                            },
                        ),
                ),
        )
    }

    fn render_settings_speech(
        &self,
        prep: &Preparation,
        id: WindowId,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let language = prep.choices.interface_language;
        let tr = |english, russian| text(language, english, russian);
        let local = self.cloud_speech.saved.is_none();
        let whisper = matches!(prep.local_speech, DesktopLocalSpeechModel::Whisper { .. });
        div()
            .id("settings-speech-controls")
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(tr(
                "Sources and speech language apply when you start the next meeting.",
                "Источники и язык распознавания применятся при запуске следующей встречи.",
            ))
            .when(local && !whisper, |pane| {
                pane.child(tr(
                    "Parakeet detects the spoken language automatically.",
                    "Parakeet автоматически определяет язык речи.",
                ))
            })
            .when(local && whisper, |pane| {
                pane.child(whisper_language::render(
                    self,
                    prep,
                    id,
                    false,
                    accessibility,
                    cx,
                ))
            })
            .child(preparation::sound_and_speech_options(
                prep,
                self,
                id,
                accessibility,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(settings_control(
                        "settings-refresh-sources",
                        tr("Refresh sources", "Обновить источники"),
                        false,
                        Some(SettingsControl::RefreshSpeechSources(id)),
                        Target::SettingsRefreshSpeechSources,
                        accessibility,
                        cx,
                    ))
                    .child(settings_control(
                        "settings-configure-cloud-speech",
                        tr("Configure cloud speech", "Настроить облачную речь"),
                        false,
                        Some(SettingsControl::ConfigureCloudSpeech(id)),
                        Target::SettingsConfigureCloudSpeech,
                        accessibility,
                        cx,
                    )),
            )
    }
}
