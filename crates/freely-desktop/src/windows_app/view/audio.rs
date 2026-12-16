use super::Style;
use crate::windows_app::accessibility::{
    Choice as AccessibilityChoice, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::{session::model_bytes, Desktop, ModelState, SetupWindow, SourceChooser};
use freely_core::AudioSource;
use freely_desktop::local_speech::{whisper_models, WhisperModel, WHISPER_ENGINE_LINKED};
use freely_storage::{DesktopLocalSpeechModel, SystemAudioScope};
use gpui::{div, prelude::*, Context, Div, SharedString};
use std::sync::atomic::Ordering;

pub(super) fn render_model(
    desktop: &Desktop,
    options_open: bool,
    show_recommendations: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    const MIB: f64 = 1024.0 * 1024.0;
    let selected = &desktop.settings.local_speech;
    let guided = show_recommendations && desktop.onboarding.is_some();
    let prepared = &desktop.local_model;
    let matches_selection = &prepared.selection == selected;
    let installation = prepared
        .installation
        .as_deref()
        .filter(|_| matches_selection);
    let installation_paths = || {
        installation
            .into_iter()
            .flat_map(|installation| installation.installers())
            .map(move |installer| {
                style.muted(installer.installation_path().to_string_lossy().into_owned())
            })
    };
    let (current, total) = installation.map_or((0, 0), model_bytes);
    let name = match selected {
        DesktopLocalSpeechModel::Parakeet => style.t(
            "Parakeet TDT v3 · Recommended",
            "Parakeet TDT v3 · Рекомендуется",
        ),
        DesktopLocalSpeechModel::Whisper { model_id } if guided => {
            freely_desktop::onboarding::whisper_name(model_id)
        }
        DesktopLocalSpeechModel::Whisper { model_id } => model_id.as_str(),
    };
    let card = style
        .card()
        .child(
            div()
                .flex()
                .justify_between()
                .child(name.to_owned())
                .when(total > 0, |row| {
                    row.child(style.muted(format!(
                        "{:.0} {}",
                        total as f64 / MIB,
                        style.t("MiB", "МиБ")
                    )))
                }),
        )
        .when(!show_recommendations, |card| {
            card.children(installation_paths())
        })
        .when(desktop.settings.cloud_speech.is_none(), |card| {
            let toggle = if guided {
                style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::GuideModelChoices,
                    "guide-model-choices",
                    if options_open {
                        style.t("Close model choices", "Скрыть список моделей")
                    } else {
                        style.t("Choose another model", "Выбрать другую модель")
                    },
                    false,
                )
            } else {
                style.control(
                    cx,
                    "local-model-options",
                    match (show_recommendations, options_open) {
                        (true, false) => {
                            style.t("Show all model variants", "Показать все варианты моделей")
                        }
                        (true, true) => style.t("Show fewer models", "Свернуть список моделей"),
                        (false, false) => style.t("Choose local model", "Выбрать локальную модель"),
                        (false, true) => style.t("Close model choices", "Скрыть список моделей"),
                    },
                    false,
                    SetupWindow::toggle_local_model_options,
                )
            };
            card.child(toggle)
                .when((show_recommendations && !guided) || options_open, |card| {
                    card.child(render_local_model_choices(
                        selected,
                        options_open,
                        show_recommendations,
                        accessibility.filter(|_| show_recommendations),
                        style,
                        cx,
                    ))
                })
        })
        .when(show_recommendations && !guided, |card| {
            card.children(installation_paths())
        });
    if !matches_selection {
        return card.child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::VerifyModel,
            "verify-new-local-model",
            style.t("Check selected model", "Проверить выбранную модель"),
            true,
        ));
    }
    match &prepared.state {
        ModelState::Checking => card.child(style.model_status(
            accessibility,
            style.t("Verifying downloaded model…", "Проверяем модель…"),
        )),
        ModelState::Ready => card.child(style.model_status(
            accessibility,
            style.t("Verified local model", "Локальная модель проверена"),
        )),
        ModelState::WhisperUnlinked => card.child(style.model_status(
            accessibility,
            style.t(
                "Whisper is unavailable in this build. Choose Parakeet or a cloud connection.",
                "Whisper недоступен в этой сборке. Выберите Parakeet или облачное подключение.",
            ),
        )),
        ModelState::Downloading => {
            let cancel_requested = prepared
                .cancel
                .as_ref()
                .is_some_and(|cancel| cancel.load(Ordering::Acquire));
            let progress = format!(
                "{} {:.0} / {:.0} {}",
                style.t("Downloaded", "Загружено"),
                current as f64 / MIB,
                total as f64 / MIB,
                style.t("MiB", "МиБ"),
            );
            card.child(style.model_status(accessibility, progress))
                .when(!cancel_requested, |card| {
                    card.child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::CancelModel,
                        "cancel-download",
                        style.t("Cancel", "Отменить"),
                        false,
                    ))
                })
                .when(cancel_requested, |card| {
                    card.child(style.muted(style.t("Cancelling…", "Отменяем загрузку…")))
                })
        }
        ModelState::DownloadNeeded => card.child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::DownloadModel,
            "download",
            style.t(
                "Download or resume model",
                "Загрузить или продолжить загрузку",
            ),
            true,
        )),
        ModelState::Failed(error) => {
            let status = style.model_status(accessibility, error.clone());
            card.child(status).when(installation.is_some(), |card| {
                card.child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::RetryModel,
                    "retry-download",
                    style.t("Retry model preparation", "Повторить подготовку модели"),
                    true,
                ))
            })
        }
    }
}

fn render_local_model_choices(
    selected: &DesktopLocalSpeechModel,
    show_all: bool,
    show_fast_label: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let parakeet = style.t(
        "Parakeet TDT v3 · Recommended",
        "Parakeet TDT v3 · Рекомендуется",
    );
    let choices = div().flex().flex_col().gap_2().child(
        style
            .control(
                cx,
                "select-local-parakeet",
                parakeet,
                matches!(selected, DesktopLocalSpeechModel::Parakeet),
                |view, cx| view.choose_local_model(DesktopLocalSpeechModel::Parakeet, cx),
            )
            .when_some(accessibility, |button, frame| {
                button.relative().child(frame.marker(
                    AccessibilityTarget::ChooseLocalParakeet,
                    parakeet.to_owned(),
                    None,
                ))
            }),
    );
    if !WHISPER_ENGINE_LINKED {
        return choices.child(style.muted(style.t(
            "Whisper is unavailable in this build.",
            "Whisper недоступен в этой сборке.",
        )));
    }
    let Ok(models) = whisper_models() else {
        return choices.child(style.muted(style.t(
            "The bundled Whisper catalog is unavailable.",
            "Каталог моделей Whisper недоступен.",
        )));
    };
    choices
        .child(style.muted(style.t("Multilingual Whisper", "Многоязычный Whisper")))
        .children(models.iter().enumerate().filter_map(|(index, model)| {
            if !show_whisper_model(model, selected, show_all) {
                return None;
            }
            let manifest = model.manifest();
            let selection = DesktopLocalSpeechModel::Whisper {
                model_id: manifest.id.clone(),
            };
            let (target, profile_label) = if model.is_quality_recommendation() {
                (
                    Some(AccessibilityTarget::ChooseLocalWhisperQuality),
                    Some(style.t("Quality profile", "Профиль качества")),
                )
            } else if model.is_fast_recommendation() {
                (
                    Some(AccessibilityTarget::ChooseLocalWhisperFast),
                    show_fast_label
                        .then(|| style.t("Faster Whisper option", "Быстрый вариант Whisper")),
                )
            } else {
                (None, None)
            };
            let model_name = profile_label.map_or_else(
                || manifest.id.clone(),
                |profile| format!("{} · {profile}", manifest.id),
            );
            let label = format!(
                "{model_name} · {:.0} {}",
                manifest.bytes as f64 / (1024.0 * 1024.0),
                style.t("MiB", "МиБ"),
            );
            if show_all && target.is_none() {
                return Some(style.choice_control(
                    cx,
                    accessibility,
                    ("select-local-whisper", index),
                    label,
                    selected == &selection,
                    AccessibilityChoice::Audio(AudioChoice::WhisperVariant(manifest.id.clone())),
                ));
            }
            Some(
                style
                    .control(
                        cx,
                        ("select-local-whisper", index),
                        label.clone(),
                        selected == &selection,
                        move |view, cx| {
                            view.choose_local_model(selection.clone(), cx);
                        },
                    )
                    .when_some(accessibility.zip(target), |button, (frame, target)| {
                        button.relative().child(frame.marker(target, label, None))
                    }),
            )
        }))
}

fn show_whisper_model(
    model: &WhisperModel,
    selected: &DesktopLocalSpeechModel,
    show_all: bool,
) -> bool {
    show_all
        || model.is_fast_recommendation()
        || model.is_quality_recommendation()
        || matches!(selected, DesktopLocalSpeechModel::Whisper { model_id } if model_id == &model.manifest().id)
}

pub(super) fn source_labels(desktop: &Desktop, style: Style) -> (&str, &str) {
    let audio = &desktop.settings.preferences.audio;
    let off = style.t("Off", "Выкл.");
    let default = style.t("Windows default", "По умолчанию в Windows");
    let mic = if audio.microphone_enabled {
        match audio.microphone_device_uid.as_deref() {
            Some(id) => desktop.sources.microphone_name(id).unwrap_or_else(|| {
                style.t(
                    "Selected device unavailable",
                    "Выбранное устройство недоступно",
                )
            }),
            None => default,
        }
    } else {
        off
    };
    let application = match (audio.system_audio_enabled, audio.system_scope) {
        (false, _) => off,
        (true, SystemAudioScope::AllSystemAudio) => {
            style.t("All system audio", "Весь системный звук")
        }
        (true, SystemAudioScope::Application) => audio
            .application_bundle_id
            .as_deref()
            .and_then(|id| desktop.sources.application_name(id))
            .unwrap_or_else(|| {
                style.t(
                    "Selected application unavailable",
                    "Выбранное приложение недоступно",
                )
            }),
    };

    (mic, application)
}

pub(super) fn render_sources(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let (mic, application) = source_labels(desktop, style);
    let off = style.t("Off", "Выкл.");
    let default = style.t("Windows default", "По умолчанию в Windows");
    let mut card = style
        .card()
        .child(style.choice_control(
            cx,
            accessibility,
            "choose-mic",
            format!("{} · {mic}", style.source_name(AudioSource::LocalUser)),
            false,
            AccessibilityChoice::Audio(AudioChoice::Toggle(
                SourceChooser::Microphone,
                desktop.chooser,
            )),
        ))
        .child(style.choice_control(
            cx,
            accessibility,
            "choose-app",
            format!(
                "{} · {application}",
                style.source_name(AudioSource::SystemAudio)
            ),
            false,
            AccessibilityChoice::Audio(AudioChoice::Toggle(
                SourceChooser::Application,
                desktop.chooser,
            )),
        ));

    if let Some(chooser) = desktop.chooser {
        card = match chooser {
            SourceChooser::Microphone => card
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "mic-off",
                    off,
                    false,
                    AccessibilityChoice::Audio(AudioChoice::MicrophoneOff),
                ))
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "mic-default",
                    default,
                    false,
                    AccessibilityChoice::Audio(AudioChoice::DefaultMicrophone),
                ))
                .children(desktop.sources.microphones.iter().map(|device| {
                    let id = device.id.clone();
                    style.choice_control(
                        cx,
                        accessibility,
                        SharedString::from(format!("mic-device:{id}")),
                        device.name.clone(),
                        false,
                        AccessibilityChoice::Audio(AudioChoice::Device(id)),
                    )
                })),
            SourceChooser::Application => card
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "loopback-off",
                    off,
                    false,
                    AccessibilityChoice::Audio(AudioChoice::ComputerAudioOff),
                ))
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "loopback-all",
                    style.t("All system audio", "Весь системный звук"),
                    false,
                    AccessibilityChoice::Audio(AudioChoice::AllComputerAudio),
                ))
                .children(desktop.sources.applications.iter().map(|app| {
                    let id = app.id.clone();
                    let label = desktop.sources.application_label(app).to_owned();
                    style.choice_control(
                        cx,
                        accessibility,
                        SharedString::from(format!("audio-app:{id}")),
                        label,
                        false,
                        AccessibilityChoice::Audio(AudioChoice::Application(id)),
                    )
                })),
        };
        card = if desktop.sources.busy {
            card.child(style.muted(style.t("Looking for sources…", "Ищем источники звука…")))
        } else {
            card.child(style.choice_control(
                cx,
                accessibility,
                "refresh-sources",
                style.t("Refresh sources", "Обновить список"),
                false,
                AccessibilityChoice::Audio(AudioChoice::Refresh(chooser)),
            ))
        };
    }
    card.when_some(desktop.sources.error.as_ref(), |card, error| {
        card.child(style.window_feedback(error.clone(), accessibility))
    })
}

#[cfg(test)]
mod local_model_choice_tests {
    use super::*;

    #[test]
    fn preparation_shows_pinned_recommendations_and_keeps_a_custom_selection() {
        let models = whisper_models().unwrap();
        let choices = |selected, show_all| {
            models
                .iter()
                .filter(|model| show_whisper_model(model, selected, show_all))
                .map(|model| model.manifest().id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            choices(&DesktopLocalSpeechModel::Parakeet, false),
            ["whisper-base-q5_1", "whisper-large-v3-turbo"]
        );
        let selected = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-small-q5_1".into(),
        };
        assert_eq!(
            choices(&selected, false),
            [
                "whisper-base-q5_1",
                "whisper-small-q5_1",
                "whisper-large-v3-turbo"
            ]
        );
        assert_eq!(choices(&selected, true).len(), models.len());
    }
}
