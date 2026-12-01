use super::api_answers::Action as ApiAnswerAction;
use super::local_answers::{profile_name, Action as LocalAnswerAction};
use super::model::{ModelPreparation, ModelState};
use super::view::chatgpt_settings::{self, Action as ChatGptSettingsAction};
use super::view::cloud_speech_ui::{self, Action as CloudSpeechAction};
use crate::run::Message;
use freely_mac_host::protocol::{
    MeetingLanguage, MeetingMicrophone, MeetingPreparation, MeetingSystemAudio,
};
use freely_platform_mac::audio_capture::{
    default_input_device_id, list_audio_applications, list_microphones, AudioApplication,
    MicrophoneDevice,
};
use freely_stt::ModelInstallError;
use gpui::{
    div, prelude::*, px, rgb, rgba, Context, Div, ElementId, FontWeight, KeyDownEvent,
    SharedString, Stateful,
};
use std::collections::HashMap;

use super::view::PanelView;

pub(super) struct Preparation {
    pub choices: MeetingPreparation,
    inventory: SourceInventory,
    pub submitting: bool,
    pub model: Option<ModelPreparation>,
}

impl Preparation {
    pub fn new(mut choices: MeetingPreparation, model: Option<ModelPreparation>) -> Self {
        // A broad source is an explicit choice for the next meeting.
        if matches!(choices.system_audio, MeetingSystemAudio::AllSystemAudio) {
            choices.system_audio = MeetingSystemAudio::Off;
        }
        Self {
            choices,
            inventory: SourceInventory::read(),
            submitting: false,
            model,
        }
    }

    pub fn session_started(&mut self) {
        self.choices.onboarding_completed = true;
        self.submitting = false;
    }

    pub fn session_ended(&mut self) {
        if matches!(
            self.choices.system_audio,
            MeetingSystemAudio::AllSystemAudio
        ) {
            self.choices.system_audio = MeetingSystemAudio::Off;
        }
        self.inventory = SourceInventory::read();
    }

    pub(super) fn source_labels(&self) -> [String; 2] {
        let language = self.choices.interface_language;
        let off = text(language, "Off", "Выкл.");
        let microphone = match &self.choices.microphone {
            MeetingMicrophone::Off => off,
            MeetingMicrophone::SystemDefault => {
                text(language, "System default", "Системный по умолчанию")
            }
            MeetingMicrophone::Device { uid } => self
                .inventory
                .microphones
                .iter()
                .find(|microphone| microphone.id == *uid && !microphone.name.is_empty())
                .map_or(uid.as_str(), |microphone| microphone.name.as_str()),
        };
        let system_audio = match &self.choices.system_audio {
            MeetingSystemAudio::Off => off.to_owned(),
            MeetingSystemAudio::AllSystemAudio => {
                text(language, "All system audio", "Весь системный звук").to_owned()
            }
            MeetingSystemAudio::Application { bundle_id } => self
                .inventory
                .applications
                .iter()
                .find(|app| app.bundle_id == *bundle_id)
                .map_or_else(
                    || bundle_id.clone(),
                    |app| format!("{} ({bundle_id})", app.name),
                ),
        };
        [
            format!(
                "{} · {microphone}",
                text(language, "Microphone", "Микрофон")
            ),
            format!(
                "{} · {system_audio}",
                text(language, "Meeting audio", "Звук встречи")
            ),
        ]
    }

    fn can_start(&self, cloud_speech: bool) -> bool {
        !self.submitting
            && (cloud_speech
                || self
                    .model
                    .as_ref()
                    .is_some_and(|model| matches!(model.state, ModelState::Ready)))
            && (self.inventory.has_microphone(&self.choices.microphone)
                || self.inventory.has_system_audio(&self.choices.system_audio))
    }
}

struct SourceInventory {
    default_microphone: bool,
    microphones: Vec<MicrophoneDevice>,
    applications: Vec<AudioApplication>,
}

impl SourceInventory {
    fn read() -> Self {
        let mut microphones = list_microphones();
        microphones
            .sort_by(|first, second| first.name.cmp(&second.name).then(first.id.cmp(&second.id)));

        let mut applications = list_audio_applications();
        let mut matches = HashMap::<String, usize>::new();
        for app in &applications {
            *matches.entry(app.bundle_id.clone()).or_default() += 1;
        }
        // The capture backend can only resolve a single running process
        // for a bundle. Expose choices that the backend can identify.
        applications.retain(|app| {
            matches[&app.bundle_id] == 1 && !app.bundle_id.starts_with("local.freely.")
        });
        Self {
            default_microphone: default_input_device_id().is_some(),
            microphones,
            applications,
        }
    }

    fn has_microphone(&self, selection: &MeetingMicrophone) -> bool {
        match selection {
            MeetingMicrophone::Off => false,
            MeetingMicrophone::SystemDefault => self.default_microphone,
            MeetingMicrophone::Device { uid } => self.microphones.iter().any(|mic| mic.id == *uid),
        }
    }

    fn has_system_audio(&self, selection: &MeetingSystemAudio) -> bool {
        match selection {
            MeetingSystemAudio::Off => false,
            MeetingSystemAudio::AllSystemAudio => true,
            MeetingSystemAudio::Application { bundle_id } => self
                .applications
                .iter()
                .any(|app| app.bundle_id == *bundle_id),
        }
    }
}

pub(super) fn text(
    language: MeetingLanguage,
    english: &'static str,
    russian: &'static str,
) -> &'static str {
    match language {
        MeetingLanguage::English => english,
        MeetingLanguage::Russian => russian,
    }
}

pub(super) fn render(prep: &Preparation, view: &PanelView, cx: &mut Context<PanelView>) -> Div {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let title = if prep.choices.onboarding_completed {
        tr("Prepare your meeting", "Подготовка к встрече")
    } else {
        tr(
            "Start with local transcription",
            "Начните с локальной расшифровки",
        )
    };
    let language_choice = |language, label| {
        let id = match language {
            MeetingLanguage::English => "setup-english",
            MeetingLanguage::Russian => "setup-russian",
        };
        option(id, label, prep.choices.interface_language == language)
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .tab_group()
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "tab" && !key.modifiers.platform && !key.modifiers.alt && !key.modifiers.control {
                if key.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
            }
        })
        .gap_3()
        .child(div().text_xl().child(title))
        .child(div().text_sm().text_color(rgb(0xb9c5dc)).child(tr(
            "Freely transcribes the sources you select on this Mac. Capture starts when you start the meeting. macOS may ask for permission.",
            "Freely расшифровывает выбранные источники на этом Mac. Захват начнётся после запуска встречи. macOS может запросить разрешения.",
        )))
        .when(view.answer_settings_require_reload(), |body| body.child(div().text_sm().child(tr(
            "Hide and reopen Freely to confirm the saved answer connection before starting.",
            "Скройте и снова откройте Freely, чтобы подтвердить подключение перед встречей.",
        ))))
        .child(div().text_sm().child(if view.cloud_speech.needs_reload() {
            tr(
                "Hide and reopen Freely to confirm the saved speech settings before starting.",
                "Скройте и снова откройте Freely, чтобы подтвердить настройки речи перед встречей.",
            ).to_owned()
        } else {
            format!("{} · {}", tr("Speech", "Распознавание"), cloud_speech_ui::summary(view.cloud_speech.saved.as_ref(), language))
        }))
        .when_some(view.local_answers.as_ref().filter(|_| !view.answer_settings_require_reload()).and_then(|local| local.saved.as_ref()), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · {} · {}",
                tr("Answer model", "Модель ответов"),
                profile_name(selected.profile),
                selected.model,
            )))
        })
        .when_some(view.api_answers.as_ref().filter(|api| !api.requires_reload()).and_then(|api| api.saved.as_ref()), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · {} · {}",
                tr("Answer model", "Модель ответов"),
                selected.provider.label(),
                selected.model,
            )))
        })
        .when_some(view.chatgpt_settings.selected(), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · ChatGPT · {}", tr("Answer model", "Модель ответов"), selected.model_slug
            )))
        })
        .child(
            div()
                .flex()
                .gap_2()
                .child(language_choice(MeetingLanguage::English, "English").on_click(
                    cx.listener(|view, _, _, cx| {
                        if let Some(prep) = view.preparation.as_mut().filter(|prep| prep.choices.interface_language != MeetingLanguage::English) {
                            prep.choices.interface_language = MeetingLanguage::English;
                            let _ = view.send.send(Message::IdleMenuLanguageChanged(MeetingLanguage::English));
                            cx.notify();
                        }
                    }),
                ))
                .child(language_choice(MeetingLanguage::Russian, "Русский").on_click(
                    cx.listener(|view, _, _, cx| {
                        if let Some(prep) = view.preparation.as_mut().filter(|prep| prep.choices.interface_language != MeetingLanguage::Russian) {
                            prep.choices.interface_language = MeetingLanguage::Russian;
                            let _ = view.send.send(Message::IdleMenuLanguageChanged(MeetingLanguage::Russian));
                            cx.notify();
                        }
                    }),
                )),
        )
        .child(
            div()
                .id("preparation-sources")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_3()
                .when_some(prep.model.as_ref().filter(|_| view.cloud_speech.saved.is_none()), |body, model| {
                    body.child(model_options(model, language, view))
                })
                .child(div().flex().gap_3().child(microphone_options(prep, cx)).child(system_options(prep, cx))),
        )
        .when_some(view.session.error.as_ref(), |body, error| {
            body.child(div().text_sm().text_color(rgb(0xffbead)).child(error.clone()))
        })
        .child(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(option("refresh-sources", tr("Refresh sources", "Обновить источники"), false).on_click(
                    cx.listener(|view, _, _, cx| {
                        if let Some(prep) = &mut view.preparation {
                            prep.inventory = SourceInventory::read();
                            cx.notify();
                        }
                    }),
                ))
                .child(div().flex_1())
                .when(!prep.submitting, |actions| actions.child(cloud_speech_ui::control(
                    "open-cloud-speech", tr("Speech settings", "Настройки речи"), false, CloudSpeechAction::Open, cx,
                )))
                .child(option(
                    "open-local-answers",
                    tr("Local AI", "Локальный ИИ"),
                    false,
                ).on_click(
                    cx.listener(|view, _, _, _| {
                        let _ = view.send.send(Message::LocalAnswer(LocalAnswerAction::Open));
                    }),
                ))
                .child(option("open-api-answers", tr("API key", "Ключ API"), false).on_click(
                    cx.listener(|view, _, _, _| {
                        let _ = view.send.send(Message::ApiAnswer(ApiAnswerAction::Open));
                    }),
                ))
                .when(!prep.submitting, |actions| actions.child(chatgpt_settings::control(
                    cx,
                    "open-chatgpt-settings",
                    tr("ChatGPT plan", "План ChatGPT"),
                    false,
                    ChatGptSettingsAction::Open,
                )))
                .child(if prep.can_start(view.cloud_speech.saved.is_some()) && !view.answer_settings_require_reload() && !view.cloud_speech.blocks_start() {
                    option("start-prepared-meeting", tr("Start meeting", "Начать встречу"), true)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.start_prepared();
                            cx.notify();
                        }))
                } else {
                    let label = if prep.submitting {
                        tr("Starting…", "Запуск…")
                    } else {
                        tr("Start meeting", "Начать встречу")
                    };
                    option("start-prepared-meeting", label, false)
                        .text_color(rgb(0x9ca4b4))
                        .cursor_default()
                        .tab_stop(false)
                }),
        )
}

fn model_options(model: &ModelPreparation, language: MeetingLanguage, view: &PanelView) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let (status, action) = match &model.state {
        ModelState::Checking => (
            tr(
                "Checking the local speech model…",
                "Проверяем локальную модель речи…",
            )
            .into(),
            None,
        ),
        ModelState::Missing => (
            tr("Model download required", "Требуется загрузка модели").into(),
            Some((
                tr("Download or resume", "Загрузить или продолжить"),
                Message::DownloadModel,
            )),
        ),
        ModelState::Downloading => (
            tr("Preparing model download…", "Подготовка к загрузке модели…").into(),
            Some((
                tr("Cancel download", "Отменить загрузку"),
                Message::CancelModel,
            )),
        ),
        ModelState::Progress(progress) => {
            let phase = match progress.phase.as_str() {
                "Downloading model" => tr("Downloading", "Загрузка"),
                "Verifying model" => tr("Verifying", "Проверка"),
                _ => tr("Preparing", "Подготовка"),
            };
            (
                format!("{phase} · {:.0}%", progress.fraction() * 100.0),
                Some((
                    tr("Cancel download", "Отменить загрузку"),
                    Message::CancelModel,
                )),
            )
        }
        ModelState::Cancelling => (tr("Cancelling download…", "Отмена загрузки…").into(), None),
        ModelState::Cancelled => (
            tr("Download cancelled", "Загрузка отменена").into(),
            Some((
                tr("Resume download", "Продолжить загрузку"),
                Message::DownloadModel,
            )),
        ),
        ModelState::Ready => (tr("Model verified", "Модель проверена").into(), None),
        ModelState::Failed(error) => (
            model_error(error, language),
            Some((
                tr("Download or repair", "Загрузить или восстановить"),
                Message::DownloadModel,
            )),
        ),
        ModelState::Unavailable => (
            tr(
                "The speech model manifest is unavailable. Reinstall Freely.",
                "Манифест модели речи недоступен. Переустановите Freely.",
            )
            .into(),
            None,
        ),
    };
    column(tr("Local speech model", "Локальная модель речи"))
        .when_some(model.info.as_ref(), |body, info| {
            let size = info.total_bytes as f64 / (1024.0 * 1024.0);
            let unit = tr("MiB", "МиБ");
            body.child(format!("{} · {size:.0} {unit}", info.name))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0xb9c5dc))
                        .child(info.location.display().to_string()),
                )
        })
        .child(status)
        .when_some(action, |body, (label, action)| {
            let send = view.send.clone();
            body.child(
                div()
                    .flex()
                    .child(
                        option("local-model-action", label, false).on_click(move |_, _, _| {
                            let message = if matches!(action, Message::CancelModel) {
                                Message::CancelModel
                            } else {
                                Message::DownloadModel
                            };
                            let _ = send.send(message);
                        }),
                    ),
            )
        })
}

fn model_error(error: &ModelInstallError, language: MeetingLanguage) -> String {
    if language == MeetingLanguage::English {
        return error.to_string();
    }
    match error {
        ModelInstallError::InsufficientSpace { required } => {
            let mib = required.div_ceil(1024 * 1024);
            format!("Освободите не менее {mib} МиБ для загрузки и проверки модели.")
        }
        ModelInstallError::Busy => {
            "Модель уже устанавливается. Дождитесь завершения и повторите.".into()
        }
        ModelInstallError::DownloadFailed => {
            "Не удалось загрузить модель. Проверьте подключение и повторите.".into()
        }
        ModelInstallError::InvalidManifest => {
            "Манифест модели повреждён. Переустановите Freely.".into()
        }
        ModelInstallError::StorageUnavailable | ModelInstallError::PublicationFailed => {
            "Не удалось сохранить модель. Проверьте место на диске и права доступа.".into()
        }
        _ => "Проверить модель не удалось. Загрузите её заново.".into(),
    }
}

fn microphone_options(prep: &Preparation, cx: &mut Context<PanelView>) -> Div {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let selected = &prep.choices.microphone;
    column(tr("Microphone", "Микрофон"))
        .child(microphone_option(
            "microphone-off",
            tr("Off", "Выкл."),
            MeetingMicrophone::Off,
            selected,
            cx,
        ))
        .when(prep.inventory.default_microphone, |column| {
            column.child(microphone_option(
                "microphone-default",
                tr("System default", "Системный по умолчанию"),
                MeetingMicrophone::SystemDefault,
                selected,
                cx,
            ))
        })
        .children(
            prep.inventory
                .microphones
                .iter()
                .enumerate()
                .map(|(index, microphone)| {
                    let label = if microphone.name.is_empty() {
                        &microphone.id
                    } else {
                        &microphone.name
                    };
                    microphone_option(
                        ("microphone-device", index),
                        label.clone(),
                        MeetingMicrophone::Device {
                            uid: microphone.id.clone(),
                        },
                        selected,
                        cx,
                    )
                }),
        )
        .when(
            !matches!(selected, MeetingMicrophone::Off) && !prep.inventory.has_microphone(selected),
            |column| {
                column.child(unavailable(tr(
                    "Selected microphone unavailable",
                    "Выбранный микрофон недоступен",
                )))
            },
        )
}

fn system_options(prep: &Preparation, cx: &mut Context<PanelView>) -> Div {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let selected = &prep.choices.system_audio;
    column(tr("Meeting audio", "Звук встречи"))
        .child(system_option(
            "meeting-audio-off",
            tr("Off", "Выкл."),
            MeetingSystemAudio::Off,
            selected,
            cx,
        ))
        .children(
            prep.inventory
                .applications
                .iter()
                .enumerate()
                .map(|(index, app)| {
                    system_option(
                        ("meeting-audio-app", index),
                        app.name.clone(),
                        MeetingSystemAudio::Application {
                            bundle_id: app.bundle_id.clone(),
                        },
                        selected,
                        cx,
                    )
                }),
        )
        .when(prep.inventory.applications.is_empty(), |column| {
            column.child(unavailable(tr(
                "Open your meeting app, then refresh.",
                "Откройте приложение для встречи и обновите список.",
            )))
        })
        .when(
            !matches!(selected, MeetingSystemAudio::Off)
                && !prep.inventory.has_system_audio(selected),
            |column| {
                column.child(unavailable(tr(
                    "Selected app unavailable",
                    "Выбранное приложение недоступно",
                )))
            },
        )
        .child(system_option(
            "all-system-audio",
            tr("All system audio", "Весь системный звук"),
            MeetingSystemAudio::AllSystemAudio,
            selected,
            cx,
        ))
}

fn column(title: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
}

fn unavailable(label: &'static str) -> Div {
    div().text_sm().text_color(rgb(0xffbead)).child(label)
}

fn microphone_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    choice: MeetingMicrophone,
    selected: &MeetingMicrophone,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let button = option(id, label, *selected == choice);
    button.on_click(cx.listener(move |view, _, _, cx| {
        if let Some(prep) = &mut view.preparation {
            prep.choices.microphone = choice.clone();
            cx.notify();
        }
    }))
}

fn system_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    choice: MeetingSystemAudio,
    selected: &MeetingSystemAudio,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let button = option(id, label, *selected == choice);
    button.on_click(cx.listener(move |view, _, _, cx| {
        if let Some(prep) = &mut view.preparation {
            prep.choices.system_audio = choice.clone();
            cx.notify();
        }
    }))
}

pub(super) fn option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .focus(|style| style.bg(rgba(0x799fff72)))
        .flex()
        .items_center()
        .min_h(px(26.0))
        .px_2()
        .rounded(px(5.0))
        .bg(if selected {
            rgba(0x799fff42)
        } else {
            rgba(0xffffff12)
        })
        .hover(|style| style.bg(rgba(0xffffff2b)))
        .cursor_pointer()
        .child(div().min_w_0().truncate().child(label.into()))
}

impl PanelView {
    fn answer_settings_require_reload(&self) -> bool {
        self.api_answers
            .as_ref()
            .is_some_and(|api| api.requires_reload())
    }

    fn start_prepared(&mut self) {
        if self.chatgpt_settings.open
            || self.answer_settings_require_reload()
            || self.cloud_speech.blocks_start()
        {
            return;
        }
        if let Some(prep) = &mut self.preparation {
            if prep.can_start(self.cloud_speech.saved.is_some()) {
                prep.submitting = true;
                self.session.error = None;
                let _ = self.send.send(Message::StartPrepared(prep.choices.clone()));
            }
        }
    }
}
