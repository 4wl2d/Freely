//! Shared microphone, application and model controls for preparation and Sound and speech.
use super::{Choice, LocalSpeechStatus, Preparation, SetupChoice};
use crate::appearance::{colors, scaled_length};
use crate::model::{ModelAction, ModelControlOrigin, ModelPreparation, ModelState};
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::view::{cloud_speech_ui, option, option_with_label, text, PanelView};
use crate::Message;
use freely_desktop::local_speech::{whisper_models, WhisperPrecision, WHISPER_ENGINE_LINKED};
use freely_mac_host::protocol::{MeetingLanguage, MeetingMicrophone, MeetingSystemAudio};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::ModelInstallError;
use gpui::{div, prelude::*, rgb, Div, FontWeight, SharedString, Stateful, WindowId};
use tokio::sync::mpsc::UnboundedSender;

pub(super) struct ChoiceList<'a> {
    pub(super) prep: &'a Preparation,
    pub(super) origin: ModelControlOrigin,
    pub(super) accessibility: Option<&'a AccessibilityFrame>,
    pub(super) send: &'a UnboundedSender<Message>,
}

impl ChoiceList<'_> {
    pub(super) fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        value: Choice,
    ) -> Stateful<Div> {
        let prep = self.prep;
        let language = prep.choices.interface_language;
        let tr = |english, russian| text(language, english, russian);
        let (group, selected) = match &value {
            Choice::Microphone(mic) => (
                tr("Microphone", "Микрофон"),
                *mic == prep.choices.microphone,
            ),
            Choice::SystemAudio(audio) => (
                tr("Meeting audio", "Звук встречи"),
                *audio == prep.choices.system_audio,
            ),
            Choice::Model(model) => (
                tr("Local speech engine", "Движок локального распознавания"),
                *model == prep.local_speech,
            ),
            Choice::Language(choice) => (tr("Language", "Язык"), *choice == language),
            Choice::TranscriptionOnly(selected) => (
                tr("This meeting", "Эта встреча"),
                *selected == prep.transcription_only,
            ),
            Choice::ShowAllModels(_) | Choice::Refresh => ("", false),
        };
        let id = id.into();
        let label = label.into();
        let button = if self.origin == ModelControlOrigin::Preparation
            && !prep.is_preparing()
            && !matches!(value, Choice::Refresh)
        {
            // First-run choices have space for wrapping and a non-color cue.
            let content = div()
                .flex()
                .items_center()
                .gap_2()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(label.clone()),
                )
                .when(selected, |row| {
                    row.child(div().text_color(rgb(colors().focus)).child("✓"))
                });
            option_with_label(id.clone(), content, selected).min_h(scaled_length(34.))
        } else {
            option(id.clone(), label.clone(), selected)
        };
        if prep.submitting || (matches!(value, Choice::Model(_)) && prep.local_speech_busy()) {
            return button.cursor_default().tab_stop(false);
        }
        let choice = SetupChoice {
            origin: self.origin,
            revision: prep.choice_revision,
            value,
        };
        let send = self.send.clone();
        button
            .relative()
            .when_some(self.accessibility, |button, frame| {
                let mut name = if group.is_empty() {
                    label.to_string()
                } else {
                    format!("{group} · {label}")
                };
                if selected {
                    name.push_str(tr(" · Selected", " · Выбрано"));
                }
                button.child(frame.choice_marker(format!("freely-{id}"), name, choice.clone()))
            })
            .on_click(move |_, _, _| {
                let _ = send.send(Message::SetupChoice(choice.clone()));
            })
    }
}

pub(crate) fn sound_and_speech_options(
    prep: &Preparation,
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&AccessibilityFrame>,
) -> Div {
    let choices = ChoiceList {
        prep,
        origin: ModelControlOrigin::Settings(id),
        accessibility,
        send: &view.send,
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_3()
        .children(choices.source_rows(view))
}

impl ChoiceList<'_> {
    pub(super) fn source_rows(&self, view: &PanelView) -> Vec<Div> {
        let mut rows = Vec::new();
        let language = self.prep.choices.interface_language;
        if let Some(saved) = &view.cloud_speech.saved {
            if matches!(self.origin, ModelControlOrigin::Settings(_)) {
                rows.push(div().child(cloud_speech_ui::summary(saved, language)));
            }
        } else {
            rows.push(local_speech_options(self));
            if let Some(model) = self.prep.model.as_ref() {
                rows.push(model_options(
                    model,
                    language,
                    view,
                    self.origin,
                    self.accessibility,
                ));
            }
        }
        if self.origin == ModelControlOrigin::Preparation {
            rows.insert(0, self.audio_options(view));
        } else {
            rows.push(self.audio_options(view));
        }
        rows
    }

    pub(super) fn audio_options(&self, view: &PanelView) -> Div {
        div()
            .flex()
            .gap_3()
            .when(view.uses_large_text(), |sources| sources.flex_col())
            .child(microphone_options(self))
            .child(system_options(self))
    }
}

pub(super) fn selection_status(prep: &Preparation) -> Option<&'static str> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    match prep.local_speech_status {
        LocalSpeechStatus::Idle => None,
        LocalSpeechStatus::Saving(_) => {
            Some(tr("Saving the model choice…", "Сохраняем выбор модели…"))
        }
        LocalSpeechStatus::Rejected => Some(tr(
            "Couldn’t save that choice. Your previous model is still selected. Try again or keep it.",
            "Не удалось сохранить выбор. Попробуйте ещё раз или оставьте прежнюю модель.",
        )),
        LocalSpeechStatus::Reload => Some(tr(
            "Hide and reopen Freely to confirm the saved local model.",
            "Скройте и снова откройте Freely, чтобы подтвердить локальную модель.",
        )),
    }
}

pub(super) fn local_speech_options(list: &ChoiceList<'_>) -> Div {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let status = selection_status(prep);
    let choices = column(tr("Local speech engine", "Движок локального распознавания"))
        .child(list.button(
            "local-speech-parakeet",
            tr(
                "Parakeet TDT v3 · Recommended",
                "Parakeet TDT v3 · Рекомендуется",
            ),
            Choice::Model(DesktopLocalSpeechModel::Parakeet),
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
            Some(list.button(
                format!("local-speech-variant-{index}"),
                format!("{} · {size} {unit}{detail}", manifest.id),
                Choice::Model(selection),
            ))
        }))
        .child(list.button(
            "toggle-whisper-variants",
            if prep.all_whisper_variants {
                tr(
                    "Show recommended variants",
                    "Показать рекомендуемые варианты",
                )
            } else {
                tr("Show all Whisper variants", "Показать все варианты Whisper")
            },
            Choice::ShowAllModels(!prep.all_whisper_variants),
        ))
}

pub(super) fn model_status(model: &ModelPreparation, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    match &model.state {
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
    let status = model_status(model, language);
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
            body.child(
                div().flex().child(
                    option("local-model-action", label, false)
                        .relative()
                        .on_click(move |_, _, _| {
                            let _ = send.send(Message::ModelControl(control));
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

fn microphone_options(list: &ChoiceList<'_>) -> Div {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let selected = &prep.choices.microphone;
    column(tr("Microphone", "Микрофон"))
        .child(list.button(
            "microphone-off",
            tr("Off", "Выкл."),
            Choice::Microphone(MeetingMicrophone::Off),
        ))
        .when(prep.inventory.default_microphone, |column| {
            column.child(list.button(
                "microphone-default",
                tr("System default", "Системный по умолчанию"),
                Choice::Microphone(MeetingMicrophone::SystemDefault),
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
                    list.button(
                        format!("microphone-device-{index}"),
                        label.clone(),
                        Choice::Microphone(MeetingMicrophone::Device {
                            uid: microphone.id.clone(),
                        }),
                    )
                }),
        )
        .when(
            !matches!(selected, MeetingMicrophone::Off)
                && !prep.inventory.has_microphone(selected)
                && (prep.is_preparing() || matches!(list.origin, ModelControlOrigin::Settings(_))),
            |column| {
                column.child(unavailable(tr(
                    "Selected microphone unavailable",
                    "Выбранный микрофон недоступен",
                )))
            },
        )
}

fn system_options(list: &ChoiceList<'_>) -> Div {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let selected = &prep.choices.system_audio;
    column(tr("Meeting audio", "Звук встречи"))
        .child(list.button(
            "meeting-audio-off",
            tr("Off", "Выкл."),
            Choice::SystemAudio(MeetingSystemAudio::Off),
        ))
        .children(
            prep.inventory
                .applications
                .iter()
                .enumerate()
                .map(|(index, app)| {
                    list.button(
                        format!("meeting-audio-app-{index}"),
                        app.name.clone(),
                        Choice::SystemAudio(MeetingSystemAudio::Application {
                            bundle_id: app.bundle_id.clone(),
                        }),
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
            (prep.is_preparing() || matches!(list.origin, ModelControlOrigin::Settings(_)))
                && !matches!(selected, MeetingSystemAudio::Off)
                && !prep.inventory.has_system_audio(selected),
            |column| {
                column.child(unavailable(tr(
                    "Selected app unavailable",
                    "Выбранное приложение недоступно",
                )))
            },
        )
        .child(list.button(
            "all-system-audio",
            tr("All system audio", "Весь системный звук"),
            Choice::SystemAudio(MeetingSystemAudio::AllSystemAudio),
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
