use super::api_answers::Action as ApiAnswerAction;
use super::local_answers::{profile_name, Action as LocalAnswerAction};
use super::model::{ModelAction, ModelControlOrigin, ModelPreparation, ModelState};
use super::view::chatgpt_settings::{self, Action as ChatGptSettingsAction};
use super::view::cloud_speech_ui::{self, Action as CloudSpeechAction};
use super::view::custom_answers::{self, Action as CustomAnswerAction};
use super::view::grok_build_settings::{self, Action as GrokBuildSettingsAction};
use super::view::meeting_context::{self, Action as MeetingContextAction};
use super::view::whisper_language::NextWhisperLanguage;
use crate::appearance::{colors, scaled_length};
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::run::Message;
use crate::welcome::SetupPage;
use freely_desktop::local_speech::{whisper_models, WhisperPrecision, WHISPER_ENGINE_LINKED};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, MeetingLanguage, MeetingMicrophone, MeetingPreparation, MeetingStart,
    MeetingSystemAudio, ShellAction,
};
use freely_platform_mac::audio_capture::{
    default_input_device_id, list_audio_applications, list_microphones, AudioApplication,
    MicrophoneDevice,
};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::ModelInstallError;
use gpui::{
    div, prelude::*, px, rgb, Context, Div, ElementId, FocusHandle, FontWeight, KeyDownEvent,
    SharedString, Stateful, WindowId,
};
use std::collections::HashMap;

use super::view::PanelView;

pub(super) struct Preparation {
    pub choices: MeetingPreparation,
    pub(super) page: SetupPage,
    pub(super) welcome_focus: Option<FocusHandle>,
    inventory: SourceInventory,
    pub submitting: bool,
    pub model: Option<ModelPreparation>,
    pub local_speech: DesktopLocalSpeechModel,
    pub(super) next_whisper_language: NextWhisperLanguage,
    local_speech_status: LocalSpeechStatus,
    all_whisper_variants: bool,
}

enum LocalSpeechStatus {
    Idle,
    Saving(DesktopLocalSpeechModel),
    Rejected,
    Reload,
}

impl Preparation {
    pub fn new(
        mut choices: MeetingPreparation,
        local_speech: DesktopLocalSpeechModel,
        page: SetupPage,
        model: Option<ModelPreparation>,
    ) -> Self {
        // A broad source is an explicit choice for the next meeting.
        if matches!(choices.system_audio, MeetingSystemAudio::AllSystemAudio) {
            choices.system_audio = MeetingSystemAudio::Off;
        }
        Self {
            page,
            welcome_focus: None,
            choices,
            inventory: if page == SetupPage::Preparation {
                SourceInventory::read()
            } else {
                SourceInventory::default()
            },
            submitting: false,
            model,
            local_speech,
            next_whisper_language: NextWhisperLanguage::default(),
            local_speech_status: LocalSpeechStatus::Idle,
            all_whisper_variants: false,
        }
    }

    pub fn choose_local_speech(&mut self, selection: DesktopLocalSpeechModel) -> bool {
        if self.submitting || self.local_speech_busy() || selection == self.local_speech {
            return false;
        }
        if let DesktopLocalSpeechModel::Whisper { model_id } = &selection {
            if !WHISPER_ENGINE_LINKED
                || !whisper_models().is_ok_and(|variants| {
                    variants
                        .iter()
                        .any(|variant| variant.manifest().id == *model_id)
                })
            {
                return false;
            }
        }
        self.local_speech_status = LocalSpeechStatus::Saving(selection);
        true
    }

    pub fn local_speech_saved(
        &mut self,
        result: Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>,
    ) -> bool {
        let LocalSpeechStatus::Saving(expected) = &self.local_speech_status else {
            return false;
        };
        match result {
            Ok(model) if model == *expected => {
                self.local_speech = model;
                self.local_speech_status = LocalSpeechStatus::Idle;
                true
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                self.local_speech_status = LocalSpeechStatus::Rejected;
                false
            }
            _ => {
                self.local_speech_status = LocalSpeechStatus::Reload;
                false
            }
        }
    }

    pub fn local_speech_busy(&self) -> bool {
        self.next_whisper_language.blocks_start()
            || matches!(
                self.local_speech_status,
                LocalSpeechStatus::Saving(_) | LocalSpeechStatus::Reload
            )
    }

    pub fn session_started(&mut self) {
        self.choices.onboarding_completed = true;
        self.page = SetupPage::Preparation;
        self.submitting = false;
    }

    pub fn session_ended(&mut self) {
        if matches!(
            self.choices.system_audio,
            MeetingSystemAudio::AllSystemAudio
        ) {
            self.choices.system_audio = MeetingSystemAudio::Off;
        }
        self.refresh_sources();
    }

    pub(super) fn refresh_sources(&mut self) {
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

    pub(super) fn is_preparing(&self) -> bool {
        self.page == SetupPage::Preparation
    }

    fn can_start(&self, cloud_speech: bool) -> bool {
        self.is_preparing()
            && !self.submitting
            && !self.local_speech_busy()
            && (cloud_speech
                || self
                    .model
                    .as_ref()
                    .is_some_and(|model| matches!(model.state, ModelState::Ready)))
            && (self.inventory.has_microphone(&self.choices.microphone)
                || self.inventory.has_system_audio(&self.choices.system_audio))
    }
}

#[derive(Default)]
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

pub(super) fn render(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&AccessibilityFrame>,
    cx: &mut Context<PanelView>,
) -> Stateful<Div> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let title = tr("Prepare your meeting", "Подготовка к встрече");
    let large_text = view.uses_large_text();
    let language_choice = |language, label| {
        let id = match language {
            MeetingLanguage::English => "setup-english",
            MeetingLanguage::Russian => "setup-russian",
        };
        option(id, label, prep.choices.interface_language == language)
    };

    div()
        .id("meeting-preparation")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .when(large_text, |body| body.overflow_y_scroll())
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
        .child(div().text_sm().text_color(rgb(colors().muted)).child(tr(
            "Transcription is local by default. Cloud transcription requires your approval before audio is sent. Capture starts when you start the meeting.",
            "По умолчанию расшифровка локальная. Для отправки звука в облачный сервис нужно ваше согласие. Захват начнётся после запуска встречи.",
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
            let selected = if let Some(saved) = &view.cloud_speech.saved {
                cloud_speech_ui::summary(saved, language)
            } else {
                match &prep.local_speech {
                    DesktopLocalSpeechModel::Parakeet => tr("Local Parakeet", "Локальный Parakeet").into(),
                    DesktopLocalSpeechModel::Whisper { model_id } => model_id.clone(),
                }
            };
            format!("{} · {selected}", tr("Speech", "Распознавание"))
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
        .when_some(view.grok_build_settings.selected(), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · Grok Build · {}", tr("Answer model", "Модель ответов"), selected.model
            )))
        })
        .when_some(view.custom_answers.saved.as_ref().filter(|_| !view.custom_answers.needs_reload()), |body, selected| {
            body.child(div().text_sm().child(format!(
                "{} · {}",
                tr("Custom answer model", "Модель своего сервера"),
                selected.model,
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
                .when(large_text, |body| body.flex_none())
                .when(!large_text, |body| body.flex_1().min_h_0().overflow_y_scroll())
                .gap_3()
                .when(view.cloud_speech.saved.is_none(), |body| {
                    body.child(local_speech_options(prep, cx))
                })
                .when_some(prep.model.as_ref().filter(|_| view.cloud_speech.saved.is_none()), |body, model| {
                    body.child(model_options(
                        model,
                        language,
                        view,
                        ModelControlOrigin::Preparation,
                        accessibility,
                    ))
                })
                .child(div().flex().gap_3()
                    .when(large_text, |sources| sources.flex_col())
                    .child(microphone_options(prep, cx))
                    .child(system_options(prep, cx))),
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
                            prep.refresh_sources();
                            cx.notify();
                        }
                    }),
                ))
                .child(div().flex_1())
                .when(!prep.submitting, |actions| actions.child(cloud_speech_ui::control(
                    "open-cloud-speech", tr("Speech settings", "Настройки речи"), false, CloudSpeechAction::Open, cx,
                )))
                .when(!prep.submitting && view.meeting_context.available(), |actions| {
                    actions.child(meeting_context::control(
                        "open-meeting-context",
                        tr("Context and instructions", "Контекст и инструкции"),
                        false,
                        MeetingContextAction::Open,
                        cx,
                    ))
                })
                .when(!prep.submitting, |actions| actions.child(meeting_context::control(
                    "open-meeting-notes",
                    tr("Meeting notes", "Заметки встречи"),
                    view.meeting_context.has_start_context(),
                    MeetingContextAction::OpenNotes,
                    cx,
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
                .when(!prep.submitting && !view.custom_answers.busy(), |actions| {
                    actions.child(custom_answers::control(
                        "open-custom-answer",
                        tr("Custom answer server", "Свой сервер ответов"),
                        false,
                        CustomAnswerAction::Open,
                        cx,
                    ))
                })
                .when(!prep.submitting, |actions| actions.child(chatgpt_settings::control(
                    cx,
                    "open-chatgpt-settings",
                    tr("ChatGPT plan", "План ChatGPT"),
                    false,
                    ChatGptSettingsAction::Open,
                )))
                .when(!prep.submitting, |actions| actions.child(grok_build_settings::control(
                    cx,
                    "open-grok-build-settings",
                    if view.grok_build_settings.selected().is_some() {
                        "Grok Build"
                    } else {
                        tr("Connect Grok through Grok Build", "Подключить Grok через Grok Build")
                    },
                    false,
                    GrokBuildSettingsAction::Open,
                )))
                .when(prep.submitting && !view.cloud_speech.awaiting_consent(), |actions| {
                    actions.child(
                        option("cancel-prepared-meeting", tr("Cancel start", "Отменить запуск"), false)
                            .on_click(cx.listener(|view, _, _, _| {
                                let _ = view.send.send(Message::Action(ShellAction::End));
                            }))
                            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                                if !event.is_held && activates_model_control(event) {
                                    cx.stop_propagation();
                                    let _ = view.send.send(Message::Action(ShellAction::End));
                                }
                            })),
                    )
                })
                .child(if prep.can_start(view.cloud_speech.saved.is_some()) && !view.answer_settings_require_reload() && !view.cloud_speech.blocks_start() && !view.meeting_context.blocks_start() {
                    let label = tr("Start meeting", "Начать встречу");
                    option("start-prepared-meeting", label, true)
                        .on_click(cx.listener(|view, _, _, _| {
                            let _ = view.send.send(Message::RequestStartPrepared);
                        }))
                        .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                            if !event.is_held && activates_model_control(event) {
                                cx.stop_propagation();
                                let _ = view.send.send(Message::RequestStartPrepared);
                            }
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
                }),
        )
}

pub(super) fn sound_and_speech_options(
    prep: &Preparation,
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let language = prep.choices.interface_language;
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_3()
        .when_else(
            view.cloud_speech.saved.is_some(),
            |pane| {
                if let Some(saved) = &view.cloud_speech.saved {
                    pane.child(cloud_speech_ui::summary(saved, language))
                } else {
                    pane
                }
            },
            |pane| {
                pane.child(local_speech_options(prep, cx)).when_some(
                    prep.model.as_ref(),
                    |pane, model| {
                        pane.child(model_options(
                            model,
                            language,
                            view,
                            ModelControlOrigin::Settings(id),
                            accessibility,
                        ))
                    },
                )
            },
        )
        .child(
            div()
                .flex()
                .gap_3()
                .when(view.uses_large_text(), |sources| sources.flex_col())
                .child(microphone_options(prep, cx))
                .child(system_options(prep, cx)),
        )
}

fn local_speech_options(prep: &Preparation, cx: &Context<PanelView>) -> Div {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let interactive = !prep.submitting && !prep.local_speech_busy();
    let status = match prep.local_speech_status {
        LocalSpeechStatus::Idle => None,
        LocalSpeechStatus::Saving(_) => {
            Some(tr("Saving the model choice…", "Сохраняем выбор модели…"))
        }
        LocalSpeechStatus::Rejected => Some(tr(
            "Could not save the model choice.",
            "Не удалось сохранить выбор модели.",
        )),
        LocalSpeechStatus::Reload => Some(tr(
            "Hide and reopen Freely to confirm the saved local model.",
            "Скройте и снова откройте Freely, чтобы подтвердить локальную модель.",
        )),
    };
    let choose = |id: ElementId, label: SharedString, selection: DesktopLocalSpeechModel| {
        let button = option(id, label, prep.local_speech == selection);
        if interactive {
            let keyboard_choice = selection.clone();
            button
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view
                        .send
                        .send(Message::ChooseLocalSpeech(selection.clone()));
                }))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    if activates_model_control(event) {
                        cx.stop_propagation();
                        let _ = view
                            .send
                            .send(Message::ChooseLocalSpeech(keyboard_choice.clone()));
                    }
                }))
        } else {
            button.cursor_default().tab_stop(false)
        }
    };
    let choices = column(tr("Local speech engine", "Движок локального распознавания"))
        .child(choose(
            "local-speech-parakeet".into(),
            tr(
                "Parakeet TDT v3 · Recommended",
                "Parakeet TDT v3 · Рекомендуется",
            )
            .into(),
            DesktopLocalSpeechModel::Parakeet,
        ))
        .when_some(status, |body, status| {
            body.child(div().text_sm().child(status))
        });
    if !WHISPER_ENGINE_LINKED {
        return choices.when(
            prep.local_speech == DesktopLocalSpeechModel::Parakeet,
            |body| {
                body.child(div().text_sm().child(tr(
                    "Whisper is unavailable in this build.",
                    "Whisper недоступен в этой сборке.",
                )))
            },
        );
    }
    let Ok(variants) = whisper_models() else {
        return choices.child(div().text_sm().child(tr(
            "The bundled Whisper catalog could not be read.",
            "Не удалось прочитать каталог Whisper.",
        )));
    };
    choices
        .children(variants.iter().enumerate().filter_map(|(index, variant)| {
            let manifest = variant.manifest();
            let selection = DesktopLocalSpeechModel::Whisper {
                model_id: manifest.id.clone(),
            };
            let recommended =
                variant.is_fast_recommendation() || variant.is_quality_recommendation();
            if !prep.all_whisper_variants && !recommended && selection != prep.local_speech {
                return None;
            }
            let size = manifest.bytes.div_ceil(1024 * 1024);
            let unit = tr("MiB", "МиБ");
            let detail = if variant.is_fast_recommendation() {
                tr(" · Faster Whisper option", " · Быстрый вариант Whisper")
            } else if variant.is_quality_recommendation() {
                tr(" · Quality option", " · Вариант для качества")
            } else if variant.precision == WhisperPrecision::Original {
                tr(" · Original weights", " · Исходные веса")
            } else {
                ""
            };
            Some(choose(
                ("local-speech-variant", index).into(),
                format!("{} · {size} {unit}{detail}", manifest.id).into(),
                selection,
            ))
        }))
        .child(
            option(
                "toggle-whisper-variants",
                if prep.all_whisper_variants {
                    tr(
                        "Show recommended variants",
                        "Показать рекомендуемые варианты",
                    )
                } else {
                    tr("Show all Whisper variants", "Показать все варианты Whisper")
                },
                false,
            )
            .on_click(cx.listener(|view, _, _, cx| {
                toggle_whisper_catalog(view, cx);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if activates_model_control(event) {
                    cx.stop_propagation();
                    toggle_whisper_catalog(view, cx);
                }
            })),
        )
}

pub(super) fn activates_model_control(event: &KeyDownEvent) -> bool {
    let key = &event.keystroke;
    matches!(key.key.as_str(), "enter" | "space")
        && !key.modifiers.platform
        && !key.modifiers.alt
        && !key.modifiers.control
        && !key.modifiers.shift
}

fn toggle_whisper_catalog(view: &mut PanelView, cx: &mut Context<PanelView>) {
    if let Some(prep) = &mut view.preparation {
        prep.all_whisper_variants = !prep.all_whisper_variants;
        cx.notify();
    }
}

fn model_options(
    model: &ModelPreparation,
    language: MeetingLanguage,
    view: &PanelView,
    origin: ModelControlOrigin,
    accessibility: Option<&AccessibilityFrame>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let status: String = match &model.state {
        ModelState::Checking => tr(
            "Checking the local speech model…",
            "Проверяем локальную модель речи…",
        )
        .into(),
        ModelState::Missing => tr("Model download required", "Требуется загрузка модели").into(),
        ModelState::Downloading => {
            tr("Preparing model download…", "Подготовка к загрузке модели…").into()
        }
        ModelState::Progress(progress) => {
            let phase = match progress.phase.as_str() {
                "Downloading model" => tr("Downloading", "Загрузка"),
                "Verifying model" => tr("Verifying", "Проверка"),
                _ => tr("Preparing", "Подготовка"),
            };
            format!("{phase} · {:.0}%", progress.fraction() * 100.0)
        }
        ModelState::Cancelling => tr("Cancelling download…", "Отмена загрузки…").into(),
        ModelState::Cancelled => tr("Download cancelled", "Загрузка отменена").into(),
        ModelState::Ready => tr("Model verified", "Модель проверена").into(),
        ModelState::Failed(error) => model_error(error, language),
        ModelState::EngineUnavailable => tr(
            "The selected engine is unavailable in this build. Choose another local model.",
            "Выбранный движок недоступен в этой сборке. Выберите другую локальную модель.",
        )
        .into(),
        ModelState::Unavailable => tr(
            "The saved local speech model is unavailable. Choose another model or reinstall Freely.",
            "Сохранённая модель распознавания недоступна. Выберите другую модель или переустановите Freely.",
        )
        .into(),
    };
    column(tr("Local speech model", "Локальная модель речи"))
        .when_some(model.info.as_ref(), |body, info| {
            let size = info.total_bytes as f64 / (1024.0 * 1024.0);
            let unit = tr("MiB", "МиБ");
            body.child(format!("{} · {size:.0} {unit}", info.name))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(colors().muted))
                        .child(info.location.display().to_string()),
                )
        })
        .child(
            div()
                .relative()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(
                        Target::LocalSpeechModelStatus,
                        status.clone(),
                        Some(status.clone()),
                    ))
                })
                .child(status),
        )
        .when_some(view.model_control(origin), |body, control| {
            let label = match control.action {
                ModelAction::Download => tr("Download or resume", "Загрузить или продолжить"),
                ModelAction::Repair => tr("Download or repair", "Загрузить или восстановить"),
                ModelAction::Resume => tr("Resume download", "Продолжить загрузку"),
                ModelAction::Cancel => tr("Cancel download", "Отменить загрузку"),
            };
            let send = view.send.clone();
            let keyboard_send = view.send.clone();
            body.child(
                div().flex().child(
                    option("local-model-action", label, false)
                        .relative()
                        .on_click(move |_, _, _| {
                            let _ = send.send(Message::ModelControl(control));
                        })
                        .on_key_down(move |event: &KeyDownEvent, _, cx| {
                            if !event.is_held && activates_model_control(event) {
                                cx.stop_propagation();
                                let _ = keyboard_send.send(Message::ModelControl(control));
                            }
                        })
                        .when_some(accessibility, |button, frame| {
                            button.child(frame.model_control_marker(label, control))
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

fn microphone_options(prep: &Preparation, cx: &Context<PanelView>) -> Div {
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

fn system_options(prep: &Preparation, cx: &Context<PanelView>) -> Div {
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
    div()
        .text_sm()
        .text_color(rgb(colors().danger))
        .child(label)
}

fn microphone_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    choice: MeetingMicrophone,
    selected: &MeetingMicrophone,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let keyboard = choice.clone();
    let button = option(id, label, *selected == choice);
    button
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(prep) = &mut view.preparation {
                prep.choices.microphone = choice.clone();
                cx.notify();
            }
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            if !event.is_held && activates_model_control(event) {
                cx.stop_propagation();
                if let Some(prep) = &mut view.preparation {
                    prep.choices.microphone = keyboard.clone();
                    cx.notify();
                }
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
    let keyboard = choice.clone();
    let button = option(id, label, *selected == choice);
    button
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(prep) = &mut view.preparation {
                prep.choices.system_audio = choice.clone();
                cx.notify();
            }
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            if !event.is_held && activates_model_control(event) {
                cx.stop_propagation();
                if let Some(prep) = &mut view.preparation {
                    prep.choices.system_audio = keyboard.clone();
                    cx.notify();
                }
            }
        }))
}

pub(super) fn option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    option_with_label(id, div().min_w_0().truncate().child(label.into()), selected)
}

pub(super) fn option_with_label(
    id: impl Into<ElementId>,
    label: Div,
    selected: bool,
) -> Stateful<Div> {
    let control = div()
        .id(id)
        .tab_index(0)
        .flex()
        .items_center()
        .min_h(scaled_length(26.0))
        .px_2()
        .rounded(px(5.0))
        .cursor_pointer()
        .child(label);
    colors().style_control(control, selected)
}

impl PanelView {
    pub(super) fn answer_settings_require_reload(&self) -> bool {
        self.grok_build_settings.needs_reload()
            || self.custom_answers.needs_reload()
            || self.custom_answers.busy()
            || self
                .api_answers
                .as_ref()
                .is_some_and(|api| api.requires_reload())
    }

    pub(super) fn start_prepared(&mut self) {
        if self.hint_shortcut.open
            || self.plan_settings_open()
            || self.custom_answers.open
            || self.answer_settings_require_reload()
            || self.cloud_speech.blocks_start()
            || self.meeting_context.blocks_start()
        {
            return;
        }
        if let Some(prep) = &mut self.preparation {
            if prep.can_start(self.cloud_speech.saved.is_some()) {
                prep.submitting = true;
                self.session.error = None;
                let _ = self.send.send(Message::StartPrepared(MeetingStart {
                    request_id: *uuid::Uuid::new_v4().as_bytes(),
                    preparation: prep.choices.clone(),
                    context: self.meeting_context.start_context().clone(),
                }));
            }
        }
    }
}
