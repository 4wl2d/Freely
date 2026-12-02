use super::{settings_control, PanelView};
use crate::appearance::colors;
use crate::local_answers::profile_name;
use crate::native::meeting_accessibility::{Frame, Target};
use crate::preparation::text;
use crate::settings_window::{AnswerSettingsEditor, SettingsControl};
use freely_mac_host::protocol::{AnswerRouteSelection, MeetingLanguage};
use freely_storage::local_answer_origin;
use gpui::{div, prelude::*, rgb, Context, Div, Stateful, WindowId};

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

fn accessible_details(name: &str, description: &str, saved: Option<&str>) -> String {
    if let Some(saved) = saved {
        format!("{name}\n{description}\n{saved}")
    } else {
        format!("{name}\n{description}")
    }
}

fn saved_details(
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
