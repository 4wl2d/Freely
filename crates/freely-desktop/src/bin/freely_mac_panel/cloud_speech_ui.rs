use super::PanelView;
use crate::local_answers::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::NativePanel;
use crate::preparation::{option, text};
use crate::Message;
use freely_desktop::cloud_speech::{
    cloud_speech_keychain, normalize_aws_transcribe_credential, suggested_model,
    verify_connection_with_credential,
};
use freely_llm::macos_keychain::{KeychainCredentialStore, KeychainInteraction};
use freely_llm::{validate_credential, CredentialStoring};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, CloudSpeechSettingsUpdate, MeetingLanguage, MeetingPreparation,
    PanelEvent,
};
use freely_storage::{
    valid_aws_transcribe_language, CloudSpeechProvider as Provider, CloudSpeechRegion as Region,
    CloudSpeechSettings, DesktopSettingsStore,
};
use freely_stt::CloudSpeechError;
use gpui::{div, prelude::*, px, rgb, Context, Div, KeyDownEvent, Stateful};
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Close,
    Select(Option<Provider>),
    Region(Region),
    FocusModel,
    FocusKey,
    FocusAwsLanguage,
    Verify,
    UseLocal,
    ConfirmStart,
    CancelStart,
    Revoke,
}

enum Status {
    Idle,
    Verifying,
    Saving(Option<CloudSpeechSettings>),
    Saved,
    Reload,
    Error(Failure),
}

#[derive(Clone, Copy)]
enum Failure {
    Model,
    Key,
    AwsCredential,
    AwsLanguage,
    Connection(CloudSpeechError),
    Vault,
    Settings,
    Worker,
    Publication,
    Cleanup,
}

enum ProbeCredential {
    Entered(Zeroizing<String>),
    Saved(CloudSpeechSettings),
}

pub struct Finished(Result<(CloudSpeechSettings, Zeroizing<String>), Failure>);

struct StartConsent {
    choices: MeetingPreparation,
    connection: CloudSpeechSettings,
    source_labels: [String; 2],
}

pub(crate) struct CloudSpeechPanel {
    pub(crate) open: bool,
    pub(crate) saved: Option<CloudSpeechSettings>,
    provider: Option<Provider>,
    region: Region,
    status: Status,
    revision: u64,
    cancel: Option<oneshot::Sender<()>>,
    consent: Option<StartConsent>,
}

impl CloudSpeechPanel {
    pub(crate) fn new(saved: Option<CloudSpeechSettings>) -> Self {
        Self {
            open: false,
            provider: saved.as_ref().map(|saved| saved.provider),
            region: saved.as_ref().map_or(Region::Global, |saved| saved.region),
            saved,
            status: Status::Idle,
            revision: 0,
            cancel: None,
            consent: None,
        }
    }

    fn busy(&self) -> bool {
        matches!(self.status, Status::Verifying | Status::Saving(_))
    }

    pub(crate) fn blocks_start(&self) -> bool {
        matches!(self.status, Status::Saving(_) | Status::Reload)
    }

    pub(crate) fn needs_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn awaiting_consent(&self) -> bool {
        self.consent.is_some()
    }

    pub(crate) fn confirm_start(&mut self, choices: &MeetingPreparation) -> Option<PanelEvent> {
        let consent = self.consent.take()?;
        if self.blocks_start()
            || self.saved.as_ref() != Some(&consent.connection)
            || &consent.choices != choices
        {
            return None;
        }
        Some(PanelEvent::StartWithCloudSpeech {
            preparation: consent.choices,
            connection: consent.connection,
        })
    }

    pub(crate) fn prepare_start(
        &mut self,
        choices: MeetingPreparation,
        source_labels: [String; 2],
    ) -> Option<PanelEvent> {
        if self.blocks_start() || self.open || self.awaiting_consent() {
            return None;
        }
        if let Some(connection) = self.saved.clone() {
            self.consent = Some(StartConsent {
                choices,
                connection,
                source_labels,
            });
            None
        } else {
            Some(PanelEvent::StartPrepared(choices))
        }
    }

    pub(crate) fn cancel_start(&mut self) {
        self.consent = None;
    }

    fn saved_for_selection(&self) -> Option<&CloudSpeechSettings> {
        self.saved
            .as_ref()
            .filter(|saved| Some(saved.provider) == self.provider && saved.region == self.region)
    }

    fn reset_fields(&self, panel: &NativePanel, language: MeetingLanguage) {
        panel.clear_speech_key();
        let saved = self
            .saved
            .as_ref()
            .filter(|saved| Some(saved.provider) == self.provider);
        let model = saved.map_or_else(
            || self.provider.map_or("", suggested_model),
            |saved| saved.model.as_str(),
        );
        let aws = self.provider == Some(Provider::AwsTranscribe);
        panel.set_speech_model(model, language, aws);
        panel.set_aws_speech_language(
            saved
                .and_then(|saved| saved.aws_language_code.as_deref())
                .unwrap_or(""),
            language,
        );
    }

    fn refresh_fields(&self, panel: &NativePanel, language: MeetingLanguage) {
        let aws = self.provider == Some(Provider::AwsTranscribe);
        let label = if aws {
            text(language, "IAM credentials JSON", "Данные IAM в JSON")
        } else {
            text(language, "Speech API key", "Ключ API распознавания")
        };
        let placeholder = if self.saved_for_selection().is_some() {
            text(
                language,
                "Leave empty to reuse saved credentials",
                "Пустое поле оставит сохранённые данные",
            )
        } else if aws {
            text(
                language,
                "Paste one line of JSON",
                "Вставьте JSON одной строкой",
            )
        } else {
            label
        };
        panel.set_speech_key_label(label, placeholder);
        let editable = self.open && !self.busy() && !self.needs_reload();
        panel.show_speech_fields(self.open && self.provider.is_some(), editable);
        panel.show_aws_speech_language(self.open && aws, editable);
    }

    pub(crate) fn close(&mut self, panel: &NativePanel) {
        self.open = false;
        self.cancel_start();
        self.revision = self.revision.wrapping_add(1);
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if matches!(self.status, Status::Verifying) {
            self.status = Status::Idle;
        }
        // An in-flight publication remains owned by the host until its durable outcome.
        panel.show_speech_fields(false, false);
        panel.show_aws_speech_language(false, false);
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        match action {
            Action::Close => {
                self.close(panel);
                return None;
            }
            Action::Open if !self.open && !self.awaiting_consent() => {
                self.open = true;
                self.provider = self.saved.as_ref().map(|saved| saved.provider);
                self.region = self
                    .saved
                    .as_ref()
                    .map_or(Region::Global, |saved| saved.region);
                self.reset_fields(panel, language);
            }
            _ if !self.open || self.busy() || self.needs_reload() => return None,
            Action::Select(provider) if provider != self.provider => {
                self.provider = provider;
                self.region = self
                    .saved
                    .as_ref()
                    .filter(|saved| Some(saved.provider) == provider)
                    .map_or(Region::Global, |saved| saved.region);
                self.status = Status::Idle;
                self.reset_fields(panel, language);
            }
            Action::Region(region)
                if self
                    .provider
                    .is_some_and(|provider| allowed(provider, region)) =>
            {
                if self.region != region {
                    self.region = region;
                    panel.clear_speech_key();
                    self.status = Status::Idle;
                }
            }
            Action::Verify => self.verify(panel, language, send),
            Action::FocusModel => panel.focus_speech_model(),
            Action::FocusKey => panel.focus_speech_key(),
            Action::FocusAwsLanguage => panel.focus_aws_speech_language(),
            Action::UseLocal if self.provider.is_none() && self.saved.is_some() => {
                self.status = Status::Saving(None);
                self.refresh_fields(panel, language);
                return Some(PanelEvent::SetCloudSpeechSettings(None));
            }
            _ => {}
        }
        self.refresh_fields(panel, language);
        None
    }

    fn verify(
        &mut self,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) {
        let Some(provider) = self
            .provider
            .filter(|provider| allowed(*provider, self.region))
        else {
            return;
        };
        let model = panel.speech_model();
        let entered = Zeroizing::new(panel.read_and_clear_speech_key());
        if model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
            self.status = Status::Error(Failure::Model);
            return;
        }
        let aws = provider == Provider::AwsTranscribe;
        let settings = match self.region {
            Region::AwsTranscribe(region) => {
                let code = panel.aws_speech_language();
                if !valid_aws_transcribe_language(&code) {
                    self.status = Status::Error(Failure::AwsLanguage);
                    return;
                }
                CloudSpeechSettings::new_aws(region, code, model)
            }
            region => CloudSpeechSettings::new(provider, region, model),
        };
        let key_error = if aws {
            Failure::AwsCredential
        } else {
            Failure::Key
        };
        let credential = if entered.is_empty() {
            let Some(saved) = self.saved_for_selection().cloned() else {
                self.status = Status::Error(key_error);
                return;
            };
            ProbeCredential::Saved(saved)
        } else {
            let validated = if aws {
                normalize_aws_transcribe_credential(&entered).map_err(|_| key_error)
            } else {
                validate_credential(&entered)
                    .map(|key| Zeroizing::new(key.to_owned()))
                    .map_err(|_| key_error)
            };
            match validated {
                Ok(credential) => ProbeCredential::Entered(credential),
                Err(error) => {
                    self.status = Status::Error(error);
                    return;
                }
            }
        };
        panel.set_speech_model(&settings.model, language, aws);
        if let Some(code) = &settings.aws_language_code {
            panel.set_aws_speech_language(code, language);
        }
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let (cancel, cancelled) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("freely-cloud-speech-verify".into())
            .spawn(move || {
                let finished = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(async move {
                        tokio::select! {
                            biased;
                            _ = cancelled => None,
                            checked = probe(settings, credential) => Some(Finished(checked)),
                        }
                    }),
                    Err(_) => Some(Finished(Err(Failure::Worker))),
                };
                if let Some(finished) = finished {
                    let _ = send.send(Message::CloudSpeechFinished(revision, finished));
                }
            });
        if worker.is_ok() {
            self.cancel = Some(cancel);
            self.status = Status::Verifying;
        } else {
            self.status = Status::Error(Failure::Worker);
        }
    }

    pub(crate) fn finished(
        &mut self,
        revision: u64,
        outcome: Finished,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) -> Option<PanelEvent> {
        if !self.open || revision != self.revision || !matches!(self.status, Status::Verifying) {
            return None;
        }
        self.cancel = None;
        let event = match outcome.0 {
            Ok((settings, credentials)) => {
                let staged =
                    speech_vault(&settings).is_ok_and(|vault| vault.save(&credentials).is_ok());
                if staged {
                    self.status = Status::Saving(Some(settings.clone()));
                    Some(PanelEvent::SetCloudSpeechSettings(Some(settings)))
                } else {
                    let _ = delete_credential(&settings);
                    self.status = Status::Error(Failure::Vault);
                    None
                }
            }
            Err(error) => {
                self.status = Status::Error(error);
                None
            }
        };
        self.refresh_fields(panel, language);
        event
    }

    pub(crate) fn saved(
        &mut self,
        result: Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) {
        let Status::Saving(staged) = &mut self.status else {
            return;
        };
        self.status = match result {
            Ok(update) if update.saved == *staged => {
                self.saved = update.saved;
                if update.durability_warning {
                    Status::Reload
                } else if update
                    .retired
                    .as_ref()
                    .filter(|retired| {
                        self.saved.as_ref().is_none_or(|current| {
                            current.provider != retired.provider
                                || current.credential_id != retired.credential_id
                        })
                    })
                    .is_some_and(|retired| !delete_credential(retired))
                {
                    Status::Error(Failure::Cleanup)
                } else {
                    Status::Saved
                }
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                if staged
                    .take()
                    .is_some_and(|staged| !delete_credential(&staged))
                {
                    Status::Error(Failure::Cleanup)
                } else {
                    Status::Error(Failure::Publication)
                }
            }
            Ok(_)
            | Err(
                ApiAnswerSettingsFailure::PublicationUnknown(_)
                | ApiAnswerSettingsFailure::SelectionChanged,
            ) => Status::Reload,
        };
        self.refresh_fields(panel, language);
    }
}

fn allowed(provider: Provider, region: Region) -> bool {
    provider.regions().contains(&region)
}

fn speech_vault(settings: &CloudSpeechSettings) -> Result<KeychainCredentialStore, Failure> {
    static UI: OnceLock<Arc<KeychainInteraction>> = OnceLock::new();
    let interaction = UI.get_or_init(Arc::default).clone();
    if interaction.set_suppressed(true).unwrap_or(false) {
        Ok(cloud_speech_keychain(settings).with_interaction(interaction))
    } else {
        Err(Failure::Vault)
    }
}

fn delete_credential(settings: &CloudSpeechSettings) -> bool {
    speech_vault(settings).is_ok_and(|vault| vault.delete().is_ok())
}

async fn probe(
    settings: CloudSpeechSettings,
    credential: ProbeCredential,
) -> Result<(CloudSpeechSettings, Zeroizing<String>), Failure> {
    let credentials = match credential {
        ProbeCredential::Entered(key) => key,
        ProbeCredential::Saved(saved) => speech_vault(&saved)?
            .load()
            .map_err(|_| Failure::Vault)?
            .map(Zeroizing::new)
            .ok_or(if saved.provider == Provider::AwsTranscribe {
                Failure::AwsCredential
            } else {
                Failure::Key
            })?,
    };
    let language = if settings.provider == Provider::AwsTranscribe {
        settings
            .aws_language_code
            .clone()
            .ok_or(Failure::AwsLanguage)?
    } else {
        let directory = DesktopSettingsStore::default_directory().map_err(|_| Failure::Settings)?;
        DesktopSettingsStore::new(directory)
            .read_existing()
            .map_err(|_| Failure::Settings)?
            .preferences
            .audio
            .speech_language
    };
    verify_connection_with_credential(&settings, &language, &credentials)
        .await
        .map_err(Failure::Connection)?;
    Ok((settings, credentials))
}

pub(crate) fn summary(saved: &CloudSpeechSettings, language: MeetingLanguage) -> String {
    let mut summary = format!(
        "{} · {} · {}",
        saved.provider.label(),
        region_label(saved.region, language),
        saved.model
    );
    if let Some(code) = &saved.aws_language_code {
        summary.push_str(" · ");
        summary.push_str(code);
    }
    summary
}

fn region_label(region: Region, language: MeetingLanguage) -> &'static str {
    match region {
        Region::Global => text(language, "Global", "Глобальный"),
        Region::UnitedStates => text(language, "United States", "США"),
        Region::EuropeanUnion => text(language, "European Union", "Европейский союз"),
        Region::India => text(language, "India", "Индия"),
        Region::Singapore => text(language, "Singapore", "Сингапур"),
        Region::AwsTranscribe(region) => region.code(),
        Region::CustomEndpoint => text(language, "Configured server", "Настроенный сервер"),
    }
}

pub(crate) fn control(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: Action,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    option(id, label, selected)
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::CloudSpeech(action));
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            let key = &event.keystroke;
            if !key.modifiers.platform
                && !key.modifiers.alt
                && !key.modifiers.control
                && !key.modifiers.shift
                && matches!(key.key.as_str(), "enter" | "space")
            {
                cx.stop_propagation();
                let _ = view.send.send(Message::CloudSpeech(action));
            }
        }))
}

fn keyboard_panel() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .tab_group()
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "tab"
                && !key.modifiers.platform
                && !key.modifiers.alt
                && !key.modifiers.control
            {
                if key.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
            }
        })
}

pub(super) fn render(
    view: &CloudSpeechPanel,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let options = std::iter::once((
        "speech-local",
        tr("Local speech", "Локальное распознавание"),
        None,
    ))
    .chain(
        Provider::ALL
            .into_iter()
            .map(|provider| (provider.label(), provider.label(), Some(provider))),
    );
    let aws = view.provider == Some(Provider::AwsTranscribe);
    // Keep the AppKit field frames in NativePanel aligned with these rows.
    keyboard_panel()
        .child(div().id("speech-providers").flex().flex_none().min_w_0().overflow_x_scroll().items_center().h(px(PROFILE_ROW_HEIGHT)).gap_2().children(
            options.map(|(id, label, provider)| {
                control(id, label, view.provider == provider, Action::Select(provider), cx).flex_none()
            }),
        ))
        .when(view.provider.is_some(), |body| {
            body.child(native_row("speech-model-focus", if aws { tr("AWS language model", "Языковая модель AWS") } else { tr("Exact model ID", "Точный ID модели") }, Action::FocusModel, cx))
                .child(native_row("speech-key-focus", if aws { tr("IAM credentials JSON", "Данные IAM в JSON") } else { tr("API key", "Ключ API") }, Action::FocusKey, cx))
        })
        .when(aws, |body| {
            body.child(native_row("speech-aws-language-focus", tr("AWS speech language", "Язык речи AWS"), Action::FocusAwsLanguage, cx))
        })
        .child(div().id("speech-settings-details").flex().flex_col().flex_1().min_h_0().gap_2().overflow_y_scroll()
            .when_some(view.provider, |details, provider| {
                details.child(div().flex().flex_wrap().items_center().gap_2().child(tr("Region", "Регион")).children(
                        provider.regions().iter().copied().map(|region| {
                                control(region.label(), region_label(region, language), view.region == region, Action::Region(region), cx)
                            }),
                    ))
                    .when(aws, |details| {
                        details.child(div().text_sm().child(tr(
                            "Choose an AWS Region and enter a speech language code such as en-US. Use (standard) or enter the exact custom language model name in that region.",
                            "Выберите регион AWS и введите код языка речи, например en-US. Укажите (standard) или точное имя пользовательской языковой модели в этом регионе.",
                        )))
                        .child(div().text_sm().child(tr(
                            "Paste a one-line JSON object with accessKeyId and secretAccessKey. For temporary IAM credentials, include sessionToken. Freely stores these credentials in Keychain.",
                            "Вставьте JSON одной строкой с полями accessKeyId и secretAccessKey. Для временных данных IAM добавьте sessionToken. Freely сохранит эти данные в Связке ключей.",
                        )))
                        .child(div().text_sm().child(tr(
                            "Amazon Transcribe bills the AWS account for transcription. Meeting audio is sent to the selected AWS Region after you allow it.",
                            "Amazon Transcribe выставляет счёт за распознавание аккаунту AWS. С вашего разрешения аудио встречи отправляется в выбранный регион AWS.",
                        )))
                    })
                    .child(div().text_sm().child(tr(
                        "Verify opens a connection without sending audio. A successful check saves the connection.",
                        "Проверка открывает подключение без отправки аудио. После успешной проверки подключение сохраняется.",
                    )))
            })
            .when_some(status_label(&view.status, language), |details, notice| {
                details.child(div().text_sm().text_color(rgb(0xc4cedd)).child(notice))
            }),
        )
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .when(!view.busy() && !view.needs_reload(), |actions| {
                if let Some(provider) = view.provider {
                    actions.when(allowed(provider, view.region), |actions| {
                        actions.child(control("speech-verify", tr("Verify and save", "Проверить и сохранить"), true, Action::Verify, cx))
                    })
                } else if view.saved.is_some() {
                    actions.child(control("speech-use-local", tr("Use local speech", "Перейти на локальное распознавание"), true, Action::UseLocal, cx))
                } else {
                    actions
                }
            })
            .child(control("speech-close", tr("Back", "Назад"), false, Action::Close, cx)),
        )
}

fn native_row(
    id: &'static str,
    label: &'static str,
    action: Action,
    cx: &Context<PanelView>,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(ENDPOINT_FIELD_HEIGHT))
        .child(
            control(id, label, false, action, cx)
                .w(px(ENDPOINT_LABEL_WIDTH - 8.0))
                .text_sm(),
        )
}

pub(super) fn render_consent(
    view: &CloudSpeechPanel,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let body = keyboard_panel();
    let Some(consent) = view.consent.as_ref() else {
        return body;
    };
    body.child(div().id("speech-consent-details").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().gap_2()
            .child(div().text_xl().child(tr("Send audio for this meeting?", "Передавать аудио этой встречи?")))
            .child(div().child(format!("{} · {}", tr("Recipient", "Получатель"), consent.connection.provider.label())))
            .child(div().child(format!("{} · {}", tr("Region", "Регион"), region_label(consent.connection.region, language))))
            .child(div().child(format!("{} · {}", tr("Model", "Модель"), consent.connection.model)))
            .when_some(consent.connection.aws_language_code.as_ref(), |details, code| {
                details.child(div().child(format!("{} · {}", tr("Speech language", "Язык речи"), code)))
                    .child(div().text_sm().child(tr(
                        "Amazon Transcribe bills the AWS account for transcription.",
                        "Amazon Transcribe выставляет счёт за распознавание аккаунту AWS.",
                    )))
            })
            .children(consent.source_labels.iter().cloned().map(|source| div().child(source)))
            .child(div().text_sm().child(tr(
                "Only these selected sources are sent for this meeting. You can stop transmission from the meeting panel.",
                "Передаются только выбранные источники и только для этой встречи. Передачу можно остановить в панели встречи.",
            ))))
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .child(control("speech-confirm-start", tr("Allow audio and start", "Разрешить аудио и начать"), true, Action::ConfirmStart, cx))
            .child(control("speech-cancel-start", tr("Cancel", "Отмена"), false, Action::CancelStart, cx)))
}

fn status_label(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    Some(match status {
        Status::Idle => return None,
        Status::Verifying => tr("Checking connection…", "Проверяем подключение…"),
        Status::Saving(_) => tr("Saving…", "Сохраняем…"),
        Status::Saved => tr("Speech settings saved.", "Настройки речи сохранены."),
        Status::Reload => tr(
            "Hide and reopen Freely to confirm the saved speech settings.",
            "Скройте и снова откройте Freely, чтобы подтвердить сохранённые настройки речи.",
        ),
        Status::Error(error) => match error {
            Failure::Model => tr("Enter an exact model ID.", "Введите точный ID модели."),
            Failure::Key => tr(
                "Enter the provider API key.",
                "Введите ключ API поставщика.",
            ),
            Failure::AwsCredential => tr(
                "Enter an IAM credential JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
                "Введите JSON с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
            ),
            Failure::AwsLanguage => tr(
                "Enter an AWS speech language code, such as en-US.",
                "Введите код языка речи AWS, например en-US.",
            ),
            Failure::Connection(CloudSpeechError::Authentication) => {
                tr("The provider refused the credentials.", "Поставщик отклонил данные для входа.")
            }
            Failure::Connection(CloudSpeechError::RateLimited) => tr(
                "The provider limited the connection. Try again later.",
                "Поставщик ограничил подключение. Повторите позже.",
            ),
            Failure::Connection(CloudSpeechError::Configuration | CloudSpeechError::Rejected) => {
                tr(
                    "Check the model, region, and speech language.",
                    "Проверьте модель, регион и язык речи.",
                )
            }
            Failure::Connection(_) => tr(
                "Could not verify the speech connection.",
                "Не удалось проверить подключение распознавания.",
            ),
            Failure::Vault => tr(
                "Could not access the speech key in Keychain.",
                "Не удалось получить доступ к ключу распознавания в Связке ключей.",
            ),
            Failure::Settings => tr(
                "Could not read the stored speech settings.",
                "Не удалось прочитать сохранённые настройки речи.",
            ),
            Failure::Worker => tr(
                "Could not start the connection check.",
                "Не удалось начать проверку подключения.",
            ),
            Failure::Publication => tr(
                "The speech settings could not be saved.",
                "Не удалось сохранить настройки речи.",
            ),
            Failure::Cleanup => tr(
                "An unused speech key remains in Keychain.",
                "Неиспользуемый ключ распознавания остался в Связке ключей.",
            ),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::{MeetingMicrophone, MeetingSystemAudio};

    fn choices() -> MeetingPreparation {
        MeetingPreparation {
            onboarding_completed: true,
            interface_language: MeetingLanguage::English,
            microphone: MeetingMicrophone::Device {
                uid: "studio-mic".into(),
            },
            system_audio: MeetingSystemAudio::Application {
                bundle_id: "test.meeting".into(),
            },
        }
    }

    #[test]
    fn saved_cloud_connection_requires_a_fresh_confirmation_for_the_exact_sources() {
        let connection =
            CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "Model-ID".into());
        let mut panel = CloudSpeechPanel::new(Some(connection.clone()));
        let choices = choices();
        let labels = ["Studio microphone".into(), "Test meeting".into()];
        assert!(panel
            .prepare_start(choices.clone(), labels.clone())
            .is_none());
        assert!(panel.awaiting_consent());
        let mut changed = choices.clone();
        changed.system_audio = MeetingSystemAudio::AllSystemAudio;
        assert!(panel.confirm_start(&changed).is_none());
        assert!(panel.confirm_start(&choices).is_none());
        assert!(panel.prepare_start(choices.clone(), labels).is_none());
        let confirmed = panel.confirm_start(&choices);
        assert!(
            matches!(confirmed, Some(PanelEvent::StartWithCloudSpeech { preparation, connection: confirmed })
            if preparation == choices && confirmed == connection)
        );
        assert!(panel.confirm_start(&choices).is_none());
    }

    #[test]
    fn local_start_has_no_cloud_consent_and_unknown_publication_blocks_start() {
        let mut panel = CloudSpeechPanel::new(None);
        let choices = choices();
        let labels = [String::new(), String::new()];
        assert!(
            matches!(panel.prepare_start(choices.clone(), labels.clone()), Some(PanelEvent::StartPrepared(preparation))
            if preparation == choices)
        );
        panel.status = Status::Reload;
        assert!(panel.prepare_start(choices, labels).is_none());
        assert!(!panel.awaiting_consent());
    }
}
