//! Meeting setup page. Button callbacks only enqueue actions. The state
//! checks in preparation.rs also apply to retained accessibility elements.
use super::{speech::ChoiceList, Choice, Preparation};
use crate::appearance::colors;
use crate::model::ModelControlOrigin;
use crate::native::meeting_accessibility::Frame as AccessibilityFrame;
use crate::view::api_answers::Action as ApiAnswerAction;
use crate::view::chatgpt_settings::{self, Action as ChatGptSettingsAction};
use crate::view::cloud_speech_ui::{self, Action as CloudSpeechAction};
use crate::view::custom_answers::{self, Action as CustomAnswerAction};
use crate::view::grok_build_settings::{self, Action as GrokBuildSettingsAction};
use crate::view::local_answers::{profile_name, Action as LocalAnswerAction};
use crate::view::meeting_context::{self, Action as MeetingContextAction};
use crate::view::{option, text, PanelView};
use crate::Message;
use freely_mac_host::protocol::{MeetingLanguage, ShellAction};
use freely_storage::DesktopLocalSpeechModel;
use gpui::{div, prelude::*, rgb, Context, Div, Stateful};

pub(crate) fn render(
    prep: &Preparation,
    view: &PanelView,
    scroll_controls: bool,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let title = tr("Prepare your meeting", "Подготовка к встрече");
    let choices = ChoiceList {
        prep,
        origin: ModelControlOrigin::Preparation,
        accessibility,
        cx,
    };

    let body = div()
        .id("meeting-preparation")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .when(scroll_controls, |body| body.overflow_y_scroll())
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
        .gap_3()
        .child(div().flex().items_center().justify_between().flex_wrap().gap_2()
            .child(div().text_xl().child(title))
            .when(view.can_show_actions(), |header| header.child(view.actions_button(cx))))
        .child(div().text_sm().text_color(rgb(colors().muted)).child(tr(
            "Transcription is local by default. Cloud transcription requires your approval before audio is sent. Capture starts when you start the meeting.",
            "По умолчанию расшифровка локальная. Для отправки звука в облачный сервис нужно ваше согласие. Захват начнётся после запуска встречи.",
        )))
        ;
    connection_summary(body, view, prep)
        .when(view.has_answer_connection() || view.answer_settings_require_reload() || prep.transcription_only, |body| {
            body.child(div().flex().flex_wrap().gap_2()
                .child(choices.button("setup-use-answers", tr("Use saved AI", "Использовать ИИ"), Choice::TranscriptionOnly(false)))
                .child(choices.button("setup-transcription-only", tr("Transcription only", "Только расшифровка"), Choice::TranscriptionOnly(true))))
                .when(prep.transcription_only, |body| body.child(div().text_sm().child(tr(
                    "AI answers and screen questions are off for this meeting. Speech settings still apply.",
                    "Ответы ИИ и вопросы по экрану отключены для этой встречи. Настройки распознавания сохраняются.",
                ))))
        })
        .child(
            div()
                .flex()
                .gap_2()
                .child(choices.button("setup-english", "English", Choice::Language(MeetingLanguage::English)))
                .child(choices.button("setup-russian", "Русский", Choice::Language(MeetingLanguage::Russian))),
        )
        .child(
            div()
                .id("preparation-sources")
                .flex()
                .flex_col()
                .when(scroll_controls, |body| body.flex_none())
                .when(!scroll_controls, |body| body.flex_1().min_h_0().overflow_y_scroll())
                .gap_3()
                .children(choices.source_rows(view))
        )
        .when_some(view.session.error.as_ref(), |body, error| {
            body.child(div().text_sm().text_color(rgb(colors().danger)).child(error.clone()))
        })
        .when_some(prep.next_whisper_language.status(language), |body, status| {
            body.child(div().text_sm().child(status))
        })
        .when(view.meeting_context.requires_reload(), |body| {
            body.child(div().text_sm().child(tr(
                "Hide and reopen Freely to confirm the meeting preset.",
                "Скройте и снова откройте Freely, чтобы подтвердить пресет встречи.",
            )))
        })
        .when(view.custom_answers.needs_reload(), |body| {
            body.child(div().text_sm().child(tr(
                "Hide and reopen Freely to confirm the saved answer route.",
                "Скройте и снова откройте Freely, чтобы подтвердить подключение для ответов.",
            )))
        })
        .child(setup_actions(&choices, view))
}

fn connection_summary(body: Stateful<Div>, view: &PanelView, prep: &Preparation) -> Stateful<Div> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    body.when(
        !prep.transcription_only && view.answer_settings_require_reload(),
        |body| {
            body.child(div().text_sm().child(tr(
                "Hide and reopen Freely to confirm the saved answer connection before starting.",
                "Скройте и снова откройте Freely, чтобы подтвердить подключение перед встречей.",
            )))
        },
    )
    .child(
        div()
            .text_sm()
            .child(if view.cloud_speech.invalid_saved_route() {
                tr(
                    "Review the saved speech connection in Settings before starting.",
                    "Перед началом проверьте подключение для расшифровки в настройках.",
                )
                .to_owned()
            } else if view.cloud_speech.needs_reload() {
                tr(
            "Hide and reopen Freely to confirm the saved speech settings before starting.",
            "Скройте и снова откройте Freely, чтобы подтвердить настройки речи перед встречей.",
        )
        .to_owned()
            } else {
                let selected = if let Some(saved) = &view.cloud_speech.saved {
                    cloud_speech_ui::summary(saved, language)
                } else {
                    match &prep.local_speech {
                        DesktopLocalSpeechModel::Parakeet => {
                            tr("Local Parakeet", "Локальный Parakeet").into()
                        }
                        DesktopLocalSpeechModel::Whisper { model_id } => model_id.clone(),
                    }
                };
                format!("{} · {selected}", tr("Speech", "Распознавание"))
            }),
    )
    .when(!prep.transcription_only, |body| {
        body.when_some(
            view.local_answers
                .as_ref()
                .filter(|_| !view.answer_settings_require_reload())
                .and_then(|local| local.saved.as_ref()),
            |body, selected| {
                body.child(div().text_sm().child(format!(
                    "{} · {} · {}",
                    tr("Answer model", "Модель ответов"),
                    profile_name(selected.profile),
                    selected.model,
                )))
            },
        )
        .when_some(
            view.api_answers
                .as_ref()
                .filter(|api| !api.requires_reload())
                .and_then(|api| api.saved.as_ref()),
            |body, selected| {
                body.child(div().text_sm().child(format!(
                    "{} · {} · {}",
                    tr("Answer model", "Модель ответов"),
                    selected.provider.label(),
                    selected.model,
                )))
            },
        )
        .when_some(view.chatgpt_settings.selected(), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · ChatGPT · {}",
                tr("Answer model", "Модель ответов"),
                selected.model_slug
            )))
        })
        .when_some(view.grok_build_settings.selected(), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · Grok Build · {}",
                tr("Answer model", "Модель ответов"),
                selected.model
            )))
        })
        .when_some(
            view.custom_answers
                .saved
                .as_ref()
                .filter(|_| !view.custom_answers.needs_reload()),
            |body, selected| {
                body.child(div().text_sm().child(format!(
                    "{} · {}",
                    tr("Custom answer model", "Модель своего сервера"),
                    selected.model,
                )))
            },
        )
    })
}

fn setup_actions(choices: &ChoiceList<'_, '_>, view: &PanelView) -> Div {
    let prep = choices.prep;
    let accessibility = choices.accessibility;
    let cx = choices.cx;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(choices.button(
            "refresh-sources",
            tr("Refresh sources", "Обновить источники"),
            Choice::Refresh,
        ))
        .child(div().flex_1())
        .when(!prep.submitting, |actions| {
            actions.child(cloud_speech_ui::control(
                "open-cloud-speech",
                tr("Speech settings", "Настройки речи"),
                false,
                CloudSpeechAction::Open,
                cx,
            ))
        })
        .when(
            !prep.submitting && view.meeting_context.available(),
            |actions| {
                actions.child(meeting_context::control(
                    "open-meeting-context",
                    tr("Context and instructions", "Контекст и инструкции"),
                    false,
                    MeetingContextAction::Open,
                    cx,
                ))
            },
        )
        .when(!prep.submitting, |actions| {
            actions.child(meeting_context::control(
                "open-meeting-notes",
                tr("Meeting notes", "Заметки встречи"),
                view.meeting_context.has_start_context(),
                MeetingContextAction::OpenNotes,
                cx,
            ))
        })
        .child(
            option("open-local-answers", tr("Local AI", "Локальный ИИ"), false).on_click(
                cx.listener(|view, _, _, _| {
                    let _ = view
                        .send
                        .send(Message::LocalAnswer(LocalAnswerAction::Open));
                }),
            ),
        )
        .child(
            option("open-api-answers", tr("API key", "Ключ API"), false).on_click(cx.listener(
                |view, _, _, _| {
                    let _ = view.send.send(Message::ApiAnswer(ApiAnswerAction::Open));
                },
            )),
        )
        .when(!prep.submitting && !view.custom_answers.busy(), |actions| {
            actions.child(custom_answers::control(
                "open-custom-answer",
                tr("Custom answer server", "Свой сервер ответов"),
                false,
                CustomAnswerAction::Open,
                cx,
            ))
        })
        .when(!prep.submitting, |actions| {
            actions.child(chatgpt_settings::control(
                cx,
                "open-chatgpt-settings",
                tr("ChatGPT plan", "План ChatGPT"),
                false,
                ChatGptSettingsAction::Open,
            ))
        })
        .when(!prep.submitting, |actions| {
            actions.child(grok_build_settings::control(
                cx,
                "open-grok-build-settings",
                if view.grok_build_settings.selected().is_some() {
                    "Grok Build"
                } else {
                    tr(
                        "Connect Grok through Grok Build",
                        "Подключить Grok через Grok Build",
                    )
                },
                false,
                GrokBuildSettingsAction::Open,
            ))
        })
        .when(
            prep.submitting && !view.cloud_speech.awaiting_consent(),
            |actions| {
                actions.child(
                    option(
                        "cancel-prepared-meeting",
                        tr("Cancel start", "Отменить запуск"),
                        false,
                    )
                    .on_click(cx.listener(|view, _, _, _| {
                        let _ = view.send.send(Message::Action(ShellAction::End));
                    })),
                )
            },
        )
        .child(if view.can_request_start() {
            let label = tr("Start meeting", "Начать встречу");
            option("start-prepared-meeting", label, true)
                .on_click(cx.listener(|view, _, _, _| {
                    let _ = view.send.send(Message::RequestStartPrepared);
                }))
                .relative()
                .when_some(accessibility, |button, accessibility| {
                    button.child(accessibility.start_marker(label))
                })
        } else {
            let label = if prep.submitting {
                tr("Starting…", "Запуск…")
            } else {
                tr("Start meeting", "Начать встречу")
            };
            option("start-prepared-meeting", label, false)
                .text_color(rgb(colors().muted))
                .cursor_default()
                .tab_stop(false)
        })
}
