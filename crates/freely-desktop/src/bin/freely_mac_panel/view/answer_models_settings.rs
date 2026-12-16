use super::{settings_control, PanelView};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{Frame, Target};
use crate::settings_window::{AnswerSettingsEditor, SettingsControl};
use crate::view::local_answers::profile_name;
use crate::view::text;
use freely_desktop::answer_preferences::{Action, Options};
use freely_mac_host::protocol::{AnswerRouteSelection, LanguageSaveError, MeetingLanguage};
use freely_storage::{local_answer_origin, DesktopSettingsStore};
use gpui::{div, prelude::*, rgb, Context, Div, Stateful, WindowId};
use uuid::Uuid;

pub(crate) struct SavedOptions {
    pub(crate) revision: Uuid,
    value: Options,
}

impl SavedOptions {
    fn store() -> Option<DesktopSettingsStore> {
        if !freely_mac_host::local::DESKTOP_RELEASE {
            return None;
        }
        freely_mac_host::local::application_directory()
            .ok()
            .map(DesktopSettingsStore::new)
    }

    pub(crate) fn load(route: &AnswerRouteSelection) -> Option<Self> {
        let saved = Self::store()?.read_existing().ok()?;
        (AnswerRouteSelection::from_settings(&saved) == *route).then(|| Self {
            revision: Uuid::new_v4(),
            value: Options::new(&saved),
        })
    }

    pub(crate) fn edit(&self, action: Action) -> Option<Self> {
        let store = Self::store()?;
        let mut writer = store.open_writer().ok()?;
        let mut saved = store.read_existing().ok()?;
        self.value.apply(action, &mut saved).ok()?;
        writer.save(&saved).ok()?;
        Some(Self {
            revision: Uuid::new_v4(),
            value: Options::new(&saved),
        })
    }
}

fn option_target(action: Action) -> Target {
    match action {
        Action::Style => Target::AnswerOptionStyle,
        Action::LowerRate => Target::AnswerOptionLowerRate,
        Action::RaiseRate => Target::AnswerOptionRaiseRate,
        Action::EnableAutomatic => Target::AnswerOptionEnableAutomatic,
        Action::DisableAutomatic => Target::AnswerOptionDisableAutomatic,
        Action::EnableMicrophone => Target::AnswerOptionEnableMicrophone,
        Action::DisableMicrophone => Target::AnswerOptionDisableMicrophone,
        Action::EnableSpeculation => Target::AnswerOptionEnableSpeculation,
        Action::DisableSpeculation => Target::AnswerOptionDisableSpeculation,
        Action::LowerNormal => Target::AnswerOptionLowerNormal,
        Action::RaiseNormal => Target::AnswerOptionRaiseNormal,
        Action::LowerDetailed => Target::AnswerOptionLowerDetailed,
        Action::RaiseDetailed => Target::AnswerOptionRaiseDetailed,
        Action::Reasoning => Target::AnswerOptionReasoning,
    }
}

fn render_options(
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let language = view.settings_language();
    let russian = language == MeetingLanguage::Russian;
    let saved = view
        .settings
        .as_ref()
        .and_then(|surface| surface.answer_options.as_ref());
    let status = saved.map_or_else(
        || {
            text(
                language,
                "Check the saved answer settings by reopening Settings.",
                "Откройте настройки заново, чтобы проверить параметры ответов.",
            )
            .to_owned()
        },
        |saved| saved.value.summary(russian),
    );
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .child(div().relative().text_sm().child(status.clone()).when_some(
            accessibility,
            |line, frame| {
                line.child(frame.marker(Target::AnswerOptionsStatus, status.clone(), Some(status)))
            },
        ))
        .when_some(saved, |body, saved| {
            body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(saved.value.actions().map(|action| {
                        settings_control(
                            action.label(false),
                            action.label(russian),
                            false,
                            view.can_edit_answer_models(id).then_some(
                                SettingsControl::EditAnswerOption(id, saved.revision, action),
                            ),
                            option_target(action),
                            accessibility,
                            cx,
                        )
                    })),
            )
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AnswerLanguageControl {
    pub(crate) window: WindowId,
    pub(crate) selected: MeetingLanguage,
    revision: u64,
}

#[derive(Default)]
pub(crate) struct AnswerLanguageSettings {
    saved: Option<String>,
    pending: Option<u64>,
    error: Option<LanguageSaveError>,
    revision: u64,
}

impl AnswerLanguageSettings {
    pub(super) fn recover(&mut self, saved: Option<&str>) {
        if self.error == Some(LanguageSaveError::ReloadRequired) {
            self.saved = saved.map(str::to_owned);
            self.error = None;
            self.renew_controls();
        }
    }

    pub(crate) fn new(saved: Option<String>) -> Self {
        Self {
            saved,
            ..Self::default()
        }
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn renew_controls(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn control(
        &self,
        window: WindowId,
        selected: MeetingLanguage,
    ) -> Option<AnswerLanguageControl> {
        let saved = self.saved.as_deref()?;
        (!self.is_saving()
            && saved != selected.answer_preference()
            && self.error != Some(LanguageSaveError::ReloadRequired))
        .then_some(AnswerLanguageControl {
            window,
            selected,
            revision: self.revision,
        })
    }

    pub(crate) fn begin(&mut self, control: AnswerLanguageControl) -> Option<(u64, String)> {
        if self.control(control.window, control.selected) != Some(control) {
            return None;
        }
        let expected = self.saved.clone()?;
        self.renew_controls();
        self.pending = Some(self.revision);
        self.error = None;
        Some((self.revision, expected))
    }

    pub(crate) fn finish(
        &mut self,
        request_id: u64,
        result: Result<MeetingLanguage, LanguageSaveError>,
    ) -> bool {
        if self.pending != Some(request_id) {
            return false;
        }
        self.pending = None;
        self.error = result.err();
        if let Ok(selected) = result {
            self.saved = Some(selected.answer_preference().into());
        }
        true
    }
}

pub(super) fn render(
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let language = view.settings_language();
    let tr = |english, russian| text(language, english, russian);
    let route = (!view.answer_settings_require_reload()).then(|| view.answer_route_selection());
    let status = if route.is_none() {
        Some(tr(
            "Hide and reopen Freely to reload the saved answer connection.",
            "Скройте и снова откройте Freely, чтобы перечитать сохранённое подключение для ответов.",
        ))
    } else if view.answer_access_denied() {
        Some(tr(
            "Reconnect the saved model or choose transcription only.",
            "Подключите сохранённую модель заново или выберите только расшифровку.",
        ))
    } else if !view.has_answer_connection() {
        Some(tr(
            "No answer model selected.",
            "Модель ответов не выбрана.",
        ))
    } else {
        None
    };
    let controls_enabled = view.can_edit_answer_models(id);
    let routes = [
        (
            AnswerSettingsEditor::Local,
            Target::SettingsLocalAnswerSummary,
            Target::SettingsLocalAnswerOpen,
            "settings-open-local-answer",
            tr("Local AI", "Локальный ИИ"),
            tr(
                "The local server receives the context for answers. Usage and billing depend on that server.",
                "Контекст для ответов получает локальный сервер. Использование и оплата зависят от его настроек.",
            ),
            tr("Edit local connection", "Настроить локальное подключение"),
        ),
        (
            AnswerSettingsEditor::Api,
            Target::SettingsApiAnswerSummary,
            Target::SettingsApiAnswerOpen,
            "settings-open-api-answer",
            tr("API key", "Ключ API"),
            tr(
                "The selected provider receives the context for answers and bills API usage.",
                "Контекст для ответов получает выбранный поставщик. Он же выставляет счёт за использование API.",
            ),
            tr("Edit API connection", "Настроить подключение API"),
        ),
        (
            AnswerSettingsEditor::Custom,
            Target::SettingsCustomAnswerSummary,
            Target::SettingsCustomAnswerOpen,
            "settings-open-custom-answer",
            tr("Custom answer server", "Свой сервер ответов"),
            tr(
                "The configured server receives the context for answers. Its operator sets the billing terms.",
                "Контекст для ответов получает указанный сервер. Условия оплаты задаёт его оператор.",
            ),
            tr("Edit custom connection", "Настроить свой сервер"),
        ),
        (
            AnswerSettingsEditor::ChatGpt,
            Target::SettingsChatGptSummary,
            Target::SettingsChatGptOpen,
            "settings-open-chatgpt",
            tr("ChatGPT plan", "План ChatGPT"),
            tr(
                "OpenAI receives the context for answers. Requests use the approved ChatGPT plan.",
                "Контекст для ответов получает OpenAI. Запросы используют подтверждённый план ChatGPT.",
            ),
            tr("Manage ChatGPT plan", "Настроить план ChatGPT"),
        ),
        (
            AnswerSettingsEditor::GrokBuild,
            Target::SettingsGrokBuildSummary,
            Target::SettingsGrokBuildOpen,
            "settings-open-grok-build",
            "Grok Build",
            tr(
                "Grok Build uses Freely's separate sign-in. Requests use that plan and may incur additional charges.",
                "Grok Build использует отдельный вход для Freely. Запросы расходуют лимит этого плана и могут повлечь дополнительные списания.",
            ),
            tr("Manage Grok Build", "Настроить Grok Build"),
        ),
    ];
    let mut pane = div()
        .id("settings-answer-models-content")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_4()
        .overflow_y_scroll()
        .child(render_answer_language(view, id, false, accessibility, cx))
        .child(render_options(view, id, accessibility, cx))
        .when_some(status, |pane, status| {
            pane.child(div().relative().child(status).when_some(accessibility, |row, frame| {
                row.child(frame.marker(Target::SettingsAnswerStatus, status.into(), None))
            }))
        })
        .child(tr(
            "Editors open in the main Freely panel. Use them to connect, send a test request or disconnect.",
            "Редакторы открываются в основной панели Freely. Там можно подключить, проверить или отключить модель.",
        ));
    for (editor, summary, open, element_id, name, description, button_label) in routes {
        let saved = route
            .as_ref()
            .and_then(|route| saved_details(editor, route, language));
        let presented = accessible_details(name, description, saved.as_deref());
        let action = controls_enabled.then_some(SettingsControl::OpenAnswerEditor(id, editor));
        pane = pane.child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_2()
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(name)
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(colors().muted))
                                .child(description),
                        )
                        .when_some(saved, |info, saved| {
                            info.child(div().text_sm().child(saved))
                        })
                        .when_some(accessibility, |info, frame| {
                            info.child(frame.marker(summary, name.into(), Some(presented)))
                        }),
                )
                .child(div().flex().child(settings_control(
                    element_id,
                    button_label,
                    false,
                    action,
                    open,
                    accessibility,
                    cx,
                ))),
        );
    }
    pane
}

pub(super) fn render_answer_language(
    view: &PanelView,
    id: WindowId,
    next_meeting: bool,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(view.settings_language(), english, russian);
    let state = &view.answer_language;
    let saved = state.saved.as_deref();
    let status: String = if state.is_saving() {
        tr("Saving answer language…", "Сохраняем язык ответов…").into()
    } else {
        match state.error {
            Some(LanguageSaveError::ReloadRequired) => tr(
                "Hide and reopen Freely to reload the saved answer language.",
                "Скройте и снова откройте Freely, чтобы перечитать язык ответов.",
            )
            .into(),
            Some(LanguageSaveError::Busy | LanguageSaveError::SaveFailed) => tr(
                "Could not save the answer language. Try again.",
                "Не удалось сохранить язык ответов. Повторите попытку.",
            )
            .into(),
            None => match saved {
                Some(value) => {
                    let language = match value {
                        "English" => tr("English", "Английский"),
                        "Russian" => tr("Russian", "Русский"),
                        _ => value,
                    };
                    format!(
                        "{} · {language}",
                        if next_meeting {
                            tr("Saved answer language", "Сохранённый язык ответов")
                        } else {
                            tr("Current answer language", "Текущий язык ответов")
                        }
                    )
                }
                None => tr(
                    "The saved answer language is unavailable.",
                    "Сохранённый язык ответов недоступен.",
                )
                .into(),
            },
        }
    };
    let choices = [
        (
            MeetingLanguage::English,
            "settings-answer-language-en",
            Target::SettingsAnswerLanguageEnglish,
            tr("Answers in English", "Ответы на английском"),
        ),
        (
            MeetingLanguage::Russian,
            "settings-answer-language-ru",
            Target::SettingsAnswerLanguageRussian,
            tr("Answers in Russian", "Ответы на русском"),
        ),
    ];
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(if next_meeting {
            tr(
                "Answer language for the next meeting",
                "Язык ответов на следующей встрече",
            )
        } else {
            tr("Answer language", "Язык ответов")
        })
        .child(
            div()
                .relative()
                .text_sm()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(
                        Target::SettingsAnswerLanguageStatus,
                        status.clone(),
                        Some(status.clone()),
                    ))
                })
                .child(status),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(choices.into_iter().map(|(choice, element, target, label)| {
                    settings_control(
                        element,
                        label,
                        saved == Some(choice.answer_preference()),
                        view.answer_language_control(id, choice)
                            .map(SettingsControl::ChooseAnswerLanguage),
                        target,
                        accessibility,
                        cx,
                    )
                })),
        )
}

fn accessible_details(name: &str, description: &str, saved: Option<&str>) -> String {
    if let Some(saved) = saved {
        format!("{name}\n{description}\n{saved}")
    } else {
        format!("{name}\n{description}")
    }
}

pub(super) fn saved_details(
    editor: AnswerSettingsEditor,
    route: &AnswerRouteSelection,
    language: MeetingLanguage,
) -> Option<String> {
    let tr = |english, russian| text(language, english, russian);
    let (model, recipient) = match editor {
        AnswerSettingsEditor::Local => {
            let selected = route.local_answer.as_ref()?;
            let origin = local_answer_origin(&selected.endpoint)?;
            (
                selected.model.as_str(),
                format!(
                    "{} · {}",
                    profile_name(selected.profile),
                    origin.origin().ascii_serialization()
                ),
            )
        }
        AnswerSettingsEditor::Api => {
            let selected = route.api_answer.as_ref()?;
            (selected.model.as_str(), selected.provider.label().into())
        }
        AnswerSettingsEditor::Custom => {
            let selected = route.custom_answer.as_ref()?;
            let base = selected.endpoint.parsed_base()?;
            // A custom server path can contain an operator-specific routing value.
            (selected.model.as_str(), base.origin().ascii_serialization())
        }
        AnswerSettingsEditor::ChatGpt => {
            let selected = route.chatgpt_answer.as_ref()?;
            (
                selected.model_slug.as_str(),
                format!(
                    "OpenAI · {} {}",
                    tr("saved account", "сохранённый аккаунт"),
                    selected
                        .account_id
                        .to_string()
                        .chars()
                        .take(8)
                        .collect::<String>()
                ),
            )
        }
        AnswerSettingsEditor::GrokBuild => {
            let selected = route.grok_build_answer.as_ref()?;
            (selected.model.as_str(), "Grok Build".into())
        }
    };
    Some(format!(
        "{} · {model}\n{} · {recipient}",
        tr("Selected model", "Выбранная модель"),
        tr("Recipient", "Получатель"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_language_controls_wait_for_the_owned_request_and_retire_old_actions() {
        let window = WindowId::from(1);
        let mut state = AnswerLanguageSettings::new(Some("German".into()));
        let stale = state.control(window, MeetingLanguage::Russian).unwrap();
        assert_ne!(
            state.control(WindowId::from(2), MeetingLanguage::Russian),
            Some(stale)
        );

        state.renew_controls();
        assert!(state.begin(stale).is_none());
        let choice = state.control(window, MeetingLanguage::Russian).unwrap();
        let (request, expected) = state.begin(choice).unwrap();
        assert_eq!(expected, "German");
        assert!(state.control(window, MeetingLanguage::English).is_none());
        assert!(!state.finish(request + 1, Ok(MeetingLanguage::English)));
        assert_eq!(state.saved.as_deref(), Some("German"));
        assert!(state.finish(request, Ok(MeetingLanguage::Russian)));
        assert_eq!(state.saved.as_deref(), Some("Russian"));
        assert!(state.control(window, MeetingLanguage::Russian).is_none());
        assert!(state.control(window, MeetingLanguage::English).is_some());
    }
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, CustomAnswerEndpoint,
        CustomAnswerSettings, DesktopSettings,
    };

    #[test]
    fn summaries_use_the_selected_model_and_omit_key_ids_and_custom_paths() {
        let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "gpt-exact".into());
        let credential_id = api.credential_id.to_string();
        let mut route = AnswerRouteSelection::from_settings(&DesktopSettings::default());
        route.api_answer = Some(api);
        let summary = saved_details(AnswerSettingsEditor::Api, &route, MeetingLanguage::English)
            .expect("saved API model");
        assert_eq!(summary, "Selected model · gpt-exact\nRecipient · OpenAI");
        assert!(!summary.contains(&credential_id));

        route.api_answer = None;
        assert!(
            saved_details(AnswerSettingsEditor::Api, &route, MeetingLanguage::English).is_none()
        );
        let endpoint = CustomAnswerEndpoint::new(
            "https://answers.example.test/private-routing/v1",
            CustomAnswerAuth::new_api_key(),
        )
        .unwrap();
        route.custom_answer =
            Some(CustomAnswerSettings::new(endpoint, "Vendor/Exact-ID".into()).unwrap());
        let summary = saved_details(
            AnswerSettingsEditor::Custom,
            &route,
            MeetingLanguage::English,
        )
        .expect("saved custom model");
        assert_eq!(
            summary,
            "Selected model · Vendor/Exact-ID\nRecipient · https://answers.example.test"
        );
    }
}
