//! First-run layout. Only the current step scrolls. Navigation and the
//! primary action stay reachable in a short panel or with large text.
use super::controls::{primary, start_button};
use super::{speech, speech::ChoiceList, Choice, Preparation};
use crate::appearance::{colors, scaled_length};
use crate::model::{ModelAction, ModelControlOrigin, ModelState};
use crate::native::meeting_accessibility::{Frame, Target};
use crate::settings_window::AnswerSettingsEditor;
use crate::view::welcome::{Action, SetupPage};
use crate::view::{cloud_speech_ui, option_with_label, text, PanelView};
use crate::Message;
use freely_desktop::onboarding::{Step, StepCopy};
use freely_mac_host::protocol::{MeetingLanguage, MeetingMicrophone, MeetingSystemAudio};
use freely_storage::DesktopLocalSpeechModel;
use gpui::{div, prelude::*, px, rgb, Div, FontWeight, Stateful};

struct Guide<'a> {
    choices: ChoiceList<'a>,
    view: &'a PanelView,
    language: MeetingLanguage,
    copy: StepCopy,
}

type Button = Stateful<Div>;

fn row() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn stack() -> Div {
    div().flex().flex_col().flex_none().gap_3()
}

pub(crate) fn render(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&Frame>,
    notice: Option<Div>,
) -> Stateful<Div> {
    let language = prep.choices.interface_language;
    let step = prep
        .page
        .step()
        .expect("returning users have a separate setup page");
    let guide = Guide {
        choices: ChoiceList {
            prep,
            origin: ModelControlOrigin::Preparation,
            accessibility,
            send: &view.send,
        },
        view,
        language,
        copy: step.copy(language == MeetingLanguage::Russian),
    };
    let (body, next) = match prep.page {
        SetupPage::Welcome => guide.welcome(),
        SetupPage::Audio => guide.audio(),
        SetupPage::Speech => guide.speech(),
        SetupPage::Models => guide.models(),
        SetupPage::Answers | SetupPage::AnswerConnections => guide.answers(),
        SetupPage::Ready => guide.review(),
        SetupPage::Preparation => unreachable!(),
    };
    let show_back =
        !matches!(prep.page, SetupPage::Welcome | SetupPage::Models) && !prep.submitting;
    let progress = div()
        .flex()
        .flex_none()
        .gap_1()
        .children((1..=Step::COUNT).map(|i| {
            div()
                .flex_1()
                .h(px(3.))
                .rounded_full()
                .bg(rgb(colors().focus))
                .when(i > step.number(), |bar| bar.opacity(0.2))
        }));
    div()
        .id("first-launch-guide")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .when_some(prep.setup_focus.as_ref(), |body, focus| {
            body.track_focus(focus)
        })
        .child(progress)
        .child(
            div()
                .id(("onboarding-page", prep.page as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(notice)
                .child(body.p_1()),
        )
        .child(
            row()
                .flex_none()
                .p_1()
                .when(show_back, |footer| {
                    footer.child(guide.button(
                        Target::WelcomeBack,
                        guide.tr("Back", "Назад"),
                        Action::Back(prep.page),
                    ))
                })
                .when(prep.page == SetupPage::Welcome, |footer| {
                    footer.justify_center()
                })
                .when(prep.page != SetupPage::Welcome, |footer| {
                    footer.child(div().flex_1())
                })
                .children(next),
        )
}

impl Guide<'_> {
    fn tr(&self, en: &'static str, ru: &'static str) -> &'static str {
        text(self.language, en, ru)
    }

    fn button(&self, target: Target, label: &'static str, action: Action) -> Button {
        let control = option_with_label(
            target.identifier(),
            div()
                .min_w_0()
                .whitespace_normal()
                .line_height(scaled_length(21.))
                .child(label),
            matches!(action, Action::SetLanguage(language) if language == self.language),
        )
        .min_h(scaled_length(34.))
        .px_3()
        .rounded(px(8.))
        .max_w_full();
        self.bind(control, target, label, action)
    }

    fn next(&self, target: Target, label: &'static str, action: Action) -> Button {
        self.bind(primary(target.identifier(), label), target, label, action)
    }

    fn bind(&self, control: Button, target: Target, label: &'static str, action: Action) -> Button {
        let send = self.view.send.clone();
        control
            .relative()
            .on_click(move |_, _, _| {
                let _ = send.send(Message::Welcome(action));
            })
            .when_some(self.choices.accessibility, |button, frame| {
                button.child(frame.welcome_marker(target, label, action))
            })
    }

    fn detail(&self, target: Target, label: impl Into<String>) -> Div {
        let label = label.into();
        div()
            .relative()
            .text_sm()
            .whitespace_normal()
            .text_color(rgb(colors().muted))
            .when_some(self.choices.accessibility, |body, frame| {
                body.child(frame.marker(target, label.clone(), Some(label.clone())))
            })
            .child(label)
    }

    fn heading(&self, title: &'static str) -> Div {
        self.detail(Target::WelcomeTitle, title)
            .text_2xl()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(colors().foreground))
    }

    fn page(&self, title: &'static str, purpose: &'static str) -> Div {
        stack()
            .child(self.heading(title))
            .child(self.detail(Target::WelcomeCapture, purpose).text_base())
    }

    fn welcome(&self) -> (Div, Option<Button>) {
        if self.view.uses_large_text() {
            // Reserve space for the languages at 200% without reducing the
            // user's type scale. The privacy choice is explained again at use.
            let body = stack()
                .min_h_full()
                .justify_center()
                .text_center()
                .gap(px(8.))
                .child(self.heading(self.copy.title))
                .child(self.detail(
                    Target::WelcomeCapture,
                    self.tr(
                        "Live transcripts. AI answers are optional.",
                        "Расшифровка в реальном времени. ИИ по желанию.",
                    ),
                ))
                .child(self.detail(
                    Target::WelcomeData,
                    self.tr(
                        "Audio stays local by default.",
                        "По умолчанию звук остаётся на Mac.",
                    ),
                ))
                .child(
                    row()
                        .justify_center()
                        .child(self.button(
                            Target::WelcomeEnglish,
                            "English",
                            Action::SetLanguage(MeetingLanguage::English),
                        ))
                        .child(self.button(
                            Target::WelcomeRussian,
                            "Русский",
                            Action::SetLanguage(MeetingLanguage::Russian),
                        )),
                );
            return (
                body,
                Some(self.next(Target::WelcomeLocal, self.copy.next, Action::SetUpAudio)),
            );
        }
        let content = stack()
            .w_full().text_center().gap_4()
            // Static waveform. No microphone is opened during setup.
            .max_w(px(520.)).child(div().flex().items_center().justify_center().gap_1().py_2()
                    .children([8., 16., 30., 14., 36., 54., 24., 10., 20., 32., 12., 6.].map(|height| {
                        div().w(px(5.)).h(px(height)).rounded_full().bg(rgb(colors().focus))
                    })))
            .child(self.page(self.copy.title, self.copy.description))
            .child(self.detail(Target::WelcomeData, self.tr(
                "Audio stays on this Mac by default. Cloud transcription needs your approval for each meeting.",
                "По умолчанию звук остаётся на этом Mac. Для облачной расшифровки нужно ваше согласие перед каждой встречей.",
            )))
            .child(row().justify_center()
                .child(self.button(Target::WelcomeEnglish, "English", Action::SetLanguage(MeetingLanguage::English)))
                .child(self.button(Target::WelcomeRussian, "Русский", Action::SetLanguage(MeetingLanguage::Russian))));
        (
            stack()
                .min_h_full()
                .justify_center()
                .items_center()
                .child(content),
            Some(
                self.next(Target::WelcomeLocal, self.copy.next, Action::SetUpAudio)
                    .min_w(px(180.)),
            ),
        )
    }

    fn audio(&self) -> (Div, Option<Button>) {
        let prep = self.choices.prep;
        let ready = prep.selected_audio_available();
        let refresh = self.choices.button(
            "refresh-sources",
            self.tr("Refresh sources", "Обновить источники"),
            Choice::Refresh,
        );
        let selected = prep.choices.microphone != MeetingMicrophone::Off
            || prep.choices.system_audio != MeetingSystemAudio::Off;
        let body = stack()
            .child(
                row()
                    .justify_between()
                    .child(self.heading(self.copy.title))
                    .child(refresh),
            )
            .child(
                self.detail(Target::WelcomeCapture, self.copy.description)
                    .text_base(),
            )
            .child(
                self.detail(Target::WelcomeData, audio_guidance(prep))
                    .min_h(scaled_length(42.))
                    .when(selected && !ready, |notice| {
                        notice.text_color(rgb(colors().danger))
                    }),
            );
        let next = if ready {
            self.next(
                Target::WelcomeAudioNext,
                self.copy.next,
                Action::ConfirmAudio,
            )
        } else {
            crate::view::option("choose-audio-first", self.copy.next, false)
                .min_h(scaled_length(36.))
                .px_4()
                .rounded(px(8.))
                .text_color(rgb(colors().muted))
                .tab_stop(false)
                .cursor_default()
        };
        (
            body.child(self.choices.audio_options(self.view)),
            Some(next),
        )
    }

    fn models(&self) -> (Div, Option<Button>) {
        let body = self.page(
            self.tr("Choose a local model", "Выберите локальную модель"),
            self.tr(
                "Parakeet is recommended. Choose Whisper for more languages. You can download the selected model on the next screen.",
                "Рекомендуем Parakeet. В Whisper доступно больше языков. На следующем экране можно загрузить выбранную модель.",
            ))
            .child(speech::local_speech_options(&self.choices));
        (
            body,
            Some(self.next(
                Target::WelcomeBack,
                self.tr("Done", "Готово"),
                Action::Back(SetupPage::Models),
            )),
        )
    }

    fn speech_name(&self) -> String {
        if let Some(saved) = &self.view.cloud_speech.saved {
            return cloud_speech_ui::summary(saved, self.language);
        }
        match &self.choices.prep.local_speech {
            DesktopLocalSpeechModel::Parakeet => "Parakeet TDT v3".into(),
            DesktopLocalSpeechModel::Whisper { model_id } => {
                freely_desktop::onboarding::whisper_name(model_id).into()
            }
        }
    }

    fn speech(&self) -> (Div, Option<Button>) {
        let prep = self.choices.prep;
        let cloud = &self.view.cloud_speech;
        let local = cloud.saved.is_none();
        let purpose = if local {
            self.copy.description
        } else {
            self.tr(
                "Cloud transcription sends audio to the selected service. You’ll review the destination and approve sharing before each meeting.",
                "При облачной расшифровке звук получает выбранный сервис. Перед каждой встречей вы проверите получателя и подтвердите отправку.",
            )
        };
        let mut name = self.speech_name();
        if let Some(info) = prep
            .model
            .as_ref()
            .and_then(|model| model.info.as_ref())
            .filter(|_| local)
        {
            let size = info.total_bytes.div_ceil(1024 * 1024);
            name = format!("{name} · {size} {}", self.tr("MiB", "МиБ"));
        }
        let status = if cloud.needs_reload() {
            self.tr(
                "Hide and reopen Freely to reload your speech settings.",
                "Скройте и снова откройте Freely, чтобы обновить настройки речи.",
            )
            .into()
        } else if cloud.invalid_saved_route() {
            self.tr(
                "Reconnect the saved speech service or switch to a local model.",
                "Подключите сервис распознавания заново или выберите локальную модель.",
            )
            .into()
        } else if !local {
            self.tr("Cloud service selected", "Облачный сервис выбран")
                .into()
        } else if let Some(model) = &prep.model {
            speech::model_status(model, self.language)
        } else {
            self.tr("Checking the local model…", "Проверяем локальную модель…")
                .into()
        };
        let progress = prep.model.as_ref().and_then(|model| match &model.state {
            ModelState::Progress(value) if local => Some(value.fraction() as f32),
            _ => None,
        });
        let body = self
            .page(self.copy.title, purpose)
            .child(
                stack()
                    .gap_1()
                    .p_3()
                    .rounded(px(10.))
                    .bg(rgb(colors().editor))
                    .child(
                        self.detail(Target::WelcomeChoices, name)
                            .text_base()
                            .text_color(rgb(colors().foreground)),
                    )
                    .child(self.detail(Target::LocalSpeechModelStatus, status))
                    .when_some(progress, |body, fraction| {
                        body.child(
                            div()
                                .h(px(4.))
                                .rounded_full()
                                .bg(rgb(colors().panel))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(fraction))
                                        .rounded_full()
                                        .bg(rgb(colors().focus)),
                                ),
                        )
                    })
                    .when_some(speech::selection_status(prep), |body, notice| {
                        body.child(self.detail(Target::WelcomeData, notice))
                    }),
            )
            .when(!prep.local_speech_busy(), |body| {
                body.child(
                    row()
                        .when(local, |row| {
                            row.child(self.button(
                                Target::WelcomeModels,
                                self.tr("Choose another model", "Выбрать другую модель"),
                                Action::ChooseModel,
                            ))
                        })
                        .child(self.button(
                            Target::WelcomeCloud,
                            if local {
                                self.tr("Use cloud speech…", "Облачная расшифровка…")
                            } else {
                                self.tr("Change speech service…", "Изменить сервис…")
                            },
                            Action::CloudSpeech,
                        )),
                )
            });
        let next = if self.view.speech_ready_for_start(prep) {
            Some(self.next(
                Target::WelcomeSpeechNext,
                self.copy.next,
                Action::ConfirmSpeech,
            ))
        } else {
            self.view.model_control(self.choices.origin).map(|control| {
                let label = match control.action {
                    ModelAction::Download => self.tr("Download model", "Загрузить модель"),
                    ModelAction::Repair => self.tr("Retry download", "Повторить загрузку"),
                    ModelAction::Resume => self.tr("Resume download", "Продолжить загрузку"),
                    ModelAction::Cancel => self.tr("Cancel download", "Отменить загрузку"),
                };
                let send = self.view.send.clone();
                let button = if control.action == ModelAction::Cancel {
                    crate::view::option("local-model-action", label, false)
                        .min_h(scaled_length(34.))
                        .px_3()
                } else {
                    primary("local-model-action", label)
                };
                button
                    .relative()
                    .on_click(move |_, _, _| {
                        let _ = send.send(Message::ModelControl(control));
                    })
                    .when_some(self.choices.accessibility, |button, frame| {
                        button.child(frame.model_control_marker(label, control))
                    })
            })
        };
        (body, next)
    }

    fn answers(&self) -> (Div, Option<Button>) {
        let picker = self.choices.prep.page == SetupPage::AnswerConnections;
        let selected = self.view.selected_answer_details();
        let mut body = if picker {
            self.page(
                self.tr("Choose how to connect", "Как подключить ИИ"),
                self.tr(
                    "Open a connection, verify it and return here to select it for this meeting.",
                    "Откройте подключение, проверьте его и вернитесь сюда, чтобы выбрать его для встречи.",
                ))
        } else if selected.is_some() {
            self.page(
                self.tr("Use this AI model?", "Использовать эту модель ИИ?"),
                self.tr(
                    "Review your saved connection before using it for this meeting.",
                    "Проверьте сохранённое подключение перед встречей.",
                ),
            )
        } else {
            self.page(self.copy.title, self.copy.description)
        };
        let sharing = self.tr(
            "The provider receives relevant conversation text for answers and any automatic hints you enable. Usage fees may apply.",
            "Для ответов и включённых вами автоподсказок сервис получает фрагменты разговора. Возможна плата по его тарифу.",
        );
        body = body.child(self.detail(Target::WelcomeData, sharing));
        if let Some(details) = &selected {
            body = body.child(
                self.detail(Target::WelcomeChoices, details)
                    .p_3()
                    .rounded(px(10.))
                    .bg(rgb(colors().editor))
                    .text_color(rgb(colors().foreground)),
            );
        } else if self.view.answer_access_denied() {
            body = body.child(
                self.detail(
                    Target::WelcomeChoices,
                    super::reconnect_guidance(self.language),
                )
                .text_color(rgb(colors().danger)),
            );
        } else if self.view.answer_settings_require_reload() {
            body = body.child(self.detail(Target::WelcomeChoices, self.tr(
                "Hide and reopen Freely to reload the saved connection, or continue with transcription only.",
                "Скройте и снова откройте Freely, чтобы обновить подключение, или продолжите только с расшифровкой.",
            )).text_color(rgb(colors().danger)));
        }
        if picker {
            let providers = [
                (
                    Target::WelcomeApiKey,
                    self.tr("API key", "Ключ API"),
                    AnswerSettingsEditor::Api,
                ),
                (
                    Target::WelcomeChatGpt,
                    self.tr("ChatGPT plan", "План ChatGPT"),
                    AnswerSettingsEditor::ChatGpt,
                ),
                (
                    Target::WelcomeGrokBuild,
                    "Grok Build",
                    AnswerSettingsEditor::GrokBuild,
                ),
                (
                    Target::WelcomeLocalAi,
                    self.tr("Local AI", "Локальный ИИ"),
                    AnswerSettingsEditor::Local,
                ),
                (
                    Target::WelcomeCustomServer,
                    self.tr("Custom answer server", "Свой сервер ответов"),
                    AnswerSettingsEditor::Custom,
                ),
            ];
            body = body.child(row().children(providers.into_iter().map(
                |(target, label, editor)| self.button(target, label, Action::Provider(editor)),
            )));
        } else {
            let label = if self.view.answer_access_denied() {
                self.tr("Reconnect AI…", "Подключить ИИ заново…")
            } else if selected.is_some() {
                self.tr("Change connection…", "Изменить подключение…")
            } else {
                self.tr("Connect AI…", "Подключить ИИ…")
            };
            body = body.child(row().child(self.button(
                Target::WelcomeConnect,
                label,
                Action::ConnectAi,
            )));
        }
        let next = if selected.is_some() {
            body = body.child(row().child(self.button(
                Target::WelcomeTranscribe,
                self.copy.next,
                Action::TranscriptionOnly,
            )));
            self.next(
                Target::WelcomeContinue,
                self.tr("Use selected AI", "Использовать выбранный ИИ"),
                Action::UseAi,
            )
        } else {
            self.next(
                Target::WelcomeTranscribe,
                self.copy.next,
                Action::TranscriptionOnly,
            )
        };
        (body, Some(next))
    }

    fn review(&self) -> (Div, Option<Button>) {
        let prep = self.choices.prep;
        let start = self.view.can_request_start();
        let title = if prep.submitting {
            self.tr("Starting your meeting…", "Запускаем встречу…")
        } else if !start || self.view.session.error.is_some() {
            self.tr("Review your setup", "Проверьте настройки")
        } else {
            self.copy.title
        };
        let [microphone, meeting_audio] = prep.source_labels();
        let answers = if prep.transcription_only {
            Step::Answers
                .copy(self.language == MeetingLanguage::Russian)
                .next
                .into()
        } else {
            self.view.selected_answer_details().unwrap_or_else(|| {
                self.tr("Review the AI connection.", "Проверьте подключение ИИ.")
                    .into()
            })
        };
        let summary = format!(
            "{microphone}\n{meeting_audio}\n{} · {}\n{answers}",
            self.tr("Speech", "Распознавание"),
            self.speech_name()
        );
        let mut body = self
            .page(title, self.copy.description)
            .child(
                self.detail(Target::WelcomeChoices, summary)
                    .text_color(rgb(colors().foreground))
                    .p_3()
                    .rounded(px(10.))
                    .bg(rgb(colors().editor)),
            )
            .child(self.detail(Target::WelcomeData, audio_guidance(prep)))
            .when_some(self.view.session.error.as_ref(), |body, error| {
                body.child(
                    self.detail(Target::MeetingError, error)
                        .text_color(rgb(colors().danger)),
                )
            });
        let next = if prep.submitting || start {
            Some(start_button(prep, self.view, self.choices.accessibility))
        } else if !prep.selected_audio_available() {
            Some(self.next(
                Target::WelcomeReviewAudio,
                self.tr("Review audio", "Проверить звук"),
                Action::ReviewAudio,
            ))
        } else if !self.view.speech_ready_for_start(prep) {
            Some(self.next(
                Target::WelcomeReviewSpeech,
                self.tr("Review speech", "Проверить распознавание"),
                Action::ReviewSpeech,
            ))
        } else {
            body = body.child(self.tr(
                "Go back to review AI answers, or hide and reopen Freely to reload saved settings.",
                "Вернитесь к выбору ИИ или скройте и снова откройте Freely, чтобы обновить настройки.",
            ));
            None
        };
        (body, next)
    }
}

/// The meeting helper owns macOS authorization. The panel may enumerate
/// sources, but can neither request nor promise access on the helper's behalf.
pub(super) fn audio_guidance(prep: &Preparation) -> &'static str {
    let tr = |en, ru| text(prep.choices.interface_language, en, ru);
    let mic = &prep.choices.microphone;
    let audio = &prep.choices.system_audio;
    if *mic != MeetingMicrophone::Off && !prep.inventory.has_microphone(mic) {
        return tr(
            "Reconnect your microphone and refresh, or turn it off to use meeting audio alone.",
            "Подключите микрофон и обновите список или выключите его, чтобы слышать только собеседников.",
        );
    }
    if *audio != MeetingSystemAudio::Off && !prep.inventory.has_system_audio(audio) {
        return tr(
            "Open the selected app and refresh, or turn meeting audio off.",
            "Откройте выбранное приложение и обновите список или выключите звук встречи.",
        );
    }
    match (*mic != MeetingMicrophone::Off, audio) {
        (false, MeetingSystemAudio::Off) if !prep.inventory.default_microphone && prep.inventory.microphones.is_empty() => tr(
            "No microphone detected. Choose meeting audio or connect a microphone and refresh.",
            "Микрофон не найден. Выберите звук встречи или подключите микрофон и обновите список.",
        ),
        (false, MeetingSystemAudio::Off) => tr(
            "Choose at least one source to continue.",
            "Выберите хотя бы один источник.",
        ),
        (true, MeetingSystemAudio::Off) => tr(
            "Microphone only. Allow microphone access if macOS asks when you start.",
            "Выбран только микрофон. При запуске встречи разрешите доступ к нему, если macOS запросит разрешение.",
        ),
        (false, MeetingSystemAudio::Application { .. }) => tr(
            "Allow system audio if macOS asks when you start. A browser can include other tabs.",
            "При запуске разрешите доступ к системному звуку, если macOS его запросит. В браузере могут быть слышны другие вкладки.",
        ),
        (true, MeetingSystemAudio::Application { .. }) => tr(
            "At start, allow microphone and system audio access if macOS asks. A browser can include other tabs.",
            "При запуске разрешите доступ к микрофону и системному звуку, если macOS их запросит. В браузере могут быть слышны другие вкладки.",
        ),
        (false, MeetingSystemAudio::AllSystemAudio) => tr(
            "All apps will be heard, including notifications. Allow system audio access at start if asked.",
            "Будут слышны все приложения, включая уведомления. При запуске разрешите доступ к системному звуку, если появится запрос.",
        ),
        (true, MeetingSystemAudio::AllSystemAudio) => tr(
            "All apps will be heard, including notifications. Allow microphone and system audio access at start if asked.",
            "Будут слышны все приложения, включая уведомления. При запуске разрешите доступ к микрофону и системному звуку, если появится запрос.",
        ),
    }
}
