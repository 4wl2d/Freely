use super::PanelView;
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::local_answers::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::native::NativePanel;
use crate::preparation::{option, text};
use crate::Message;
use freely_cloud_stt::chunked::{ChunkedSpeechProfile, ChunkedSpeechTiming};
use freely_desktop::cloud_speech::{
    chunked_speech_details, cloud_speech_keychain, normalize_aws_transcribe_credential,
    recognition_language, suggested_model, verify_azure_fast_credentials_with_key,
    verify_chunked_connection_with_synthetic_audio, verify_connection_with_credential,
    ChunkedSpeechDetails,
};
use freely_llm::macos_keychain::{KeychainCredentialStore, KeychainInteraction};
use freely_llm::{validate_credential, CredentialStoring};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, CloudSpeechSettingsUpdate, MeetingLanguage, MeetingPreparation,
    MeetingStart, MeetingStartContext, PanelEvent,
};
use freely_storage::{
    valid_aws_transcribe_language, CloudSpeechProvider as Provider, CloudSpeechRegion as Region,
    CloudSpeechSettings, CompatibleSpeechAuthentication as Authentication,
    CompatibleSpeechEndpoint, DesktopSettings, DesktopSettingsStore,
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
    FocusRouteDetail,
    FocusProject,
    SetAuthentication(Authentication),
    Verify,
    ConfirmChunkedProbe(u64),
    CancelChunkedProbe(u64),
    UseLocal,
    ConfirmStart,
    CancelStart,
}

enum Status {
    Idle,
    ConfirmingChunked(Box<PendingChunkedProbe>),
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
    Endpoint,
    AwsCredential,
    AwsLanguage,
    RegionalFields(Provider),
    RegionalCredential(Provider),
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
    NoAuth,
}

struct PendingChunkedProbe {
    settings: CloudSpeechSettings,
    credential: ProbeCredential,
    details: ChunkedSpeechDetails,
}

#[derive(Clone, Copy)]
enum ProbeMode {
    VerifyAndSave,
    AzureCredentials,
}

enum ProbeCompletion {
    Verified {
        settings: CloudSpeechSettings,
        credential: Option<Zeroizing<String>>,
    },
    AzureCredentials(Box<PendingChunkedProbe>),
}

pub struct Finished(Result<ProbeCompletion, Failure>);

struct StartConsent {
    start: MeetingStart,
    connection: CloudSpeechSettings,
    fallback_language: String,
    source_labels: [String; 2],
}

pub(crate) struct CloudSpeechPanel {
    pub(crate) open: bool,
    pub(crate) saved: Option<CloudSpeechSettings>,
    provider: Option<Provider>,
    region: Region,
    authentication: Authentication,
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
            authentication: saved_authentication(saved.as_ref()),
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

    pub(crate) fn persisted_cloud_fallback(&self) -> Option<String> {
        let expected = self.saved.as_ref()?;
        let settings = read_desktop_settings().ok()?;
        (settings.cloud_speech.as_ref() == Some(expected))
            .then_some(settings.preferences.audio.speech_language)
    }

    pub(crate) fn confirm_start(
        &mut self,
        preparation: &MeetingPreparation,
        context: &MeetingStartContext,
        transcription_only: bool,
    ) -> Option<PanelEvent> {
        let consent = self.consent.take()?;
        if self.blocks_start()
            || self.saved.as_ref() != Some(&consent.connection)
            || &consent.start.preparation != preparation
            || &consent.start.context != context
            || consent.start.transcription_only != transcription_only
        {
            return None;
        }
        let mut start = consent.start;
        // For a cloud start this slot binds the unchanged saved fallback.
        // The preparation view keeps the user's separate Whisper draft.
        start.preparation.speech_language = Some(consent.fallback_language);
        Some(PanelEvent::StartWithCloudSpeech {
            start,
            connection: consent.connection,
        })
    }

    pub(crate) fn prepare_start(
        &mut self,
        start: MeetingStart,
        source_labels: [String; 2],
        persisted_fallback: Option<String>,
    ) -> Option<PanelEvent> {
        if self.blocks_start() || self.open || self.awaiting_consent() {
            return None;
        }
        if let Some(connection) = self.saved.clone() {
            let Some(fallback_language) = persisted_fallback else {
                self.status = Status::Reload;
                return None;
            };
            self.consent = Some(StartConsent {
                start,
                connection,
                fallback_language,
                source_labels,
            });
            None
        } else {
            Some(PanelEvent::StartPrepared(start))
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
        set_route_field(panel, self.provider, saved, language);
    }

    fn refresh_fields(&self, panel: &NativePanel, language: MeetingLanguage) {
        let aws = self.provider == Some(Provider::AwsTranscribe);
        let custom = self.provider == Some(Provider::OpenAiCompatibleTranscription);
        let managed_model = self.provider == Some(Provider::AzureFast);
        let project = self.provider == Some(Provider::GoogleCloudSpeech);
        let regional = self
            .provider
            .is_some_and(|provider| Provider::REGIONAL_PROVIDERS.contains(&provider));
        let label = self
            .provider
            .map_or("", |provider| credential_label(provider, language));
        let placeholder = if project && self.saved_for_selection().is_some() {
            text(
                language,
                "Reuse token for the saved project or paste a new one",
                "Токен сохранённого проекта или новый токен",
            )
        } else if custom && self.saved_for_selection().is_some() {
            text(
                language,
                "Leave empty to reuse the key for the saved URL",
                "Пустое поле оставит ключ для сохранённого адреса",
            )
        } else if self.saved_for_selection().is_some() {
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
        let visible = self.open && !matches!(self.status, Status::ConfirmingChunked(_));
        let show_key = !custom || self.authentication == Authentication::ApiKey;
        panel.show_speech_fields(
            visible && self.provider.is_some() && !managed_model,
            visible && self.provider.is_some() && show_key,
            editable,
        );
        panel.show_speech_route_detail(visible && (aws || custom || regional), editable);
        panel.show_speech_project(visible && project, editable);
    }

    pub(crate) fn close(&mut self, panel: &NativePanel) {
        self.open = false;
        self.cancel_start();
        self.revision = self.revision.wrapping_add(1);
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if matches!(
            self.status,
            Status::ConfirmingChunked(_) | Status::Verifying
        ) {
            self.status = Status::Idle;
        }
        // An in-flight publication remains owned by the host until its durable outcome.
        panel.show_speech_fields(false, false, false);
        panel.show_speech_route_detail(false, false);
        panel.show_speech_project(false, false);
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
                self.authentication = saved_authentication(self.saved.as_ref());
                self.reset_fields(panel, language);
            }
            _ if !self.open || self.busy() || self.needs_reload() => return None,
            Action::ConfirmChunkedProbe(revision) => {
                if let Some(probe) = self.take_chunked_probe(revision) {
                    set_candidate_fields(panel, &probe.settings, language);
                    self.start_probe(
                        probe.settings,
                        probe.credential,
                        ProbeMode::VerifyAndSave,
                        send,
                    );
                }
            }
            Action::CancelChunkedProbe(revision) => {
                if let Some(probe) = self.take_chunked_probe(revision) {
                    set_candidate_fields(panel, &probe.settings, language);
                }
            }
            _ if matches!(self.status, Status::ConfirmingChunked(_)) => return None,
            Action::Select(provider) if provider != self.provider => {
                panel.provider_fields.reset();
                self.provider = provider;
                let saved = self
                    .saved
                    .as_ref()
                    .filter(|saved| Some(saved.provider) == provider);
                let default_region = if provider == Some(Provider::OpenAiCompatibleTranscription) {
                    Region::CustomEndpoint
                } else {
                    Region::Global
                };
                self.region = saved.map_or(default_region, |saved| saved.region);
                self.authentication = saved_authentication(saved);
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
            Action::SetAuthentication(authentication)
                if self.provider == Some(Provider::OpenAiCompatibleTranscription) =>
            {
                if self.authentication != authentication {
                    self.authentication = authentication;
                    panel.clear_speech_key();
                    self.status = Status::Idle;
                }
                if authentication == Authentication::ApiKey {
                    self.refresh_fields(panel, language);
                    panel.focus_speech_key();
                }
            }
            Action::Verify => self.verify(panel, language, send),
            Action::FocusModel => panel.focus_speech_model(),
            Action::FocusKey => panel.focus_speech_key(),
            Action::FocusRouteDetail => panel.focus_speech_route_detail(),
            Action::FocusProject => panel.focus_speech_project(),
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
        let model = if provider == Provider::AzureFast {
            suggested_model(provider).to_owned()
        } else {
            panel.speech_model()
        };
        if model.trim().is_empty()
            || model.len() > 256
            || model.chars().any(char::is_control)
            || (provider.is_chunked() && model.trim() != model)
        {
            self.status = Status::Error(Failure::Model);
            return;
        }
        let aws = provider == Provider::AwsTranscribe;
        let settings = match self.region {
            Region::AwsTranscribe(region) => {
                let code = panel.speech_route_detail();
                if !valid_aws_transcribe_language(&code) {
                    self.status = Status::Error(Failure::AwsLanguage);
                    return;
                }
                CloudSpeechSettings::new_aws(region, code, model)
            }
            Region::CustomEndpoint => {
                let Some(endpoint) = CompatibleSpeechEndpoint::new(
                    &panel.speech_route_detail(),
                    self.authentication,
                ) else {
                    self.status = Status::Error(Failure::Endpoint);
                    return;
                };
                CloudSpeechSettings::new_openai_compatible(endpoint, model)
            }
            Region::GoogleCloudSpeech(region) => CloudSpeechSettings::new_google(
                region,
                panel.speech_project(),
                panel.speech_route_detail(),
                model,
            ),
            Region::AzureSpeech(region) => {
                CloudSpeechSettings::new_azure_fast(region, panel.speech_route_detail())
            }
            Region::YandexSpeechKit(region) => {
                CloudSpeechSettings::new_yandex(region, panel.speech_route_detail(), model)
            }
            region => CloudSpeechSettings::new(provider, region, model),
        };
        if Provider::REGIONAL_PROVIDERS.contains(&provider) && !settings.valid() {
            self.status = Status::Error(Failure::RegionalFields(provider));
            return;
        }
        let entered = Zeroizing::new(panel.read_and_clear_speech_key());
        let key_error = credential_failure(provider);
        let credential = if saved_authentication(Some(&settings)) == Authentication::NoAuth {
            ProbeCredential::NoAuth
        } else if entered.is_empty() {
            let Some(saved) = self
                .saved_for_selection()
                .filter(|saved| can_reuse_credential(saved, &settings))
                .cloned()
            else {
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
        if provider == Provider::AzureFast {
            set_candidate_fields(panel, &settings, language);
            self.start_probe(settings, credential, ProbeMode::AzureCredentials, send);
        } else if provider.is_chunked() {
            match chunked_speech_details(&settings) {
                Ok(details) => {
                    self.revision = self.revision.wrapping_add(1);
                    self.status = Status::ConfirmingChunked(Box::new(PendingChunkedProbe {
                        settings,
                        credential,
                        details,
                    }));
                }
                Err(error) => self.status = Status::Error(Failure::Connection(error)),
            }
        } else {
            set_candidate_fields(panel, &settings, language);
            self.start_probe(settings, credential, ProbeMode::VerifyAndSave, send);
        }
    }

    fn take_chunked_probe(&mut self, revision: u64) -> Option<PendingChunkedProbe> {
        if revision != self.revision || !matches!(self.status, Status::ConfirmingChunked(_)) {
            return None;
        }
        let Status::ConfirmingChunked(probe) = std::mem::replace(&mut self.status, Status::Idle)
        else {
            unreachable!();
        };
        Some(*probe)
    }

    fn start_probe(
        &mut self,
        settings: CloudSpeechSettings,
        credential: ProbeCredential,
        mode: ProbeMode,
        send: UnboundedSender<Message>,
    ) {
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
                            checked = probe(settings, credential, mode) => Some(Finished(checked)),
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
            Ok(ProbeCompletion::AzureCredentials(probe)) => {
                self.revision = self.revision.wrapping_add(1);
                self.status = Status::ConfirmingChunked(probe);
                None
            }
            Ok(ProbeCompletion::Verified {
                settings,
                credential,
            }) => {
                let staged = match credential {
                    Some(key) => {
                        speech_vault(&settings).is_ok_and(|vault| vault.save(&key).is_ok())
                    }
                    None => saved_authentication(Some(&settings)) == Authentication::NoAuth,
                };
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
                                || current.compatible_endpoint != retired.compatible_endpoint
                                || current.google_project != retired.google_project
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

fn credential_label(provider: Provider, language: MeetingLanguage) -> &'static str {
    match provider {
        Provider::AwsTranscribe => text(language, "IAM credentials JSON", "Данные IAM в JSON"),
        Provider::GoogleCloudSpeech => text(language, "OAuth access token", "Токен OAuth"),
        Provider::AzureFast => text(language, "Azure resource key", "Ключ ресурса Azure"),
        Provider::YandexSpeechKit => text(language, "Service account key", "Ключ аккаунта"),
        _ => text(language, "API key", "Ключ API"),
    }
}

fn credential_failure(provider: Provider) -> Failure {
    match provider {
        Provider::AwsTranscribe => Failure::AwsCredential,
        Provider::GoogleCloudSpeech | Provider::AzureFast | Provider::YandexSpeechKit => {
            Failure::RegionalCredential(provider)
        }
        _ => Failure::Key,
    }
}

fn saved_authentication(settings: Option<&CloudSpeechSettings>) -> Authentication {
    settings
        .and_then(|settings| settings.compatible_endpoint.as_ref())
        .map_or(Authentication::ApiKey, |endpoint| endpoint.authentication)
}

fn can_reuse_credential(saved: &CloudSpeechSettings, candidate: &CloudSpeechSettings) -> bool {
    saved.provider == candidate.provider
        && saved.region == candidate.region
        && saved.google_project == candidate.google_project
        && saved.compatible_endpoint == candidate.compatible_endpoint
        && saved_authentication(Some(candidate)) == Authentication::ApiKey
}

fn set_candidate_fields(
    panel: &NativePanel,
    settings: &CloudSpeechSettings,
    language: MeetingLanguage,
) {
    panel.set_speech_model(
        &settings.model,
        language,
        settings.provider == Provider::AwsTranscribe,
    );
    set_route_field(panel, Some(settings.provider), Some(settings), language);
}

fn set_route_field(
    panel: &NativePanel,
    provider: Option<Provider>,
    saved: Option<&CloudSpeechSettings>,
    language: MeetingLanguage,
) {
    match provider {
        Some(Provider::AwsTranscribe) => panel.set_speech_route_detail(
            saved
                .and_then(|saved| saved.aws_language_code.as_deref())
                .unwrap_or(""),
            text(language, "AWS speech language code", "Код языка речи AWS"),
            text(language, "Example: en-US", "Например: ru-RU"),
        ),
        Some(Provider::OpenAiCompatibleTranscription) => panel.set_speech_route_detail(
            saved
                .and_then(|saved| saved.compatible_endpoint.as_ref())
                .map_or("", CompatibleSpeechEndpoint::url),
            text(language, "Transcription URL", "Адрес распознавания"),
            "https://server.example/v1/audio/transcriptions",
        ),
        Some(provider) if Provider::REGIONAL_PROVIDERS.contains(&provider) => {
            let placeholder = if provider == Provider::YandexSpeechKit {
                text(language, "ru-RU or auto", "ru-RU или auto")
            } else {
                text(language, "For example, en-US", "Например, en-US")
            };
            panel.set_speech_route_detail(
                saved
                    .and_then(|saved| saved.locale.as_deref())
                    .unwrap_or(""),
                text(language, "Speech locale", "Локаль речи"),
                placeholder,
            );
            if provider == Provider::GoogleCloudSpeech {
                panel.set_speech_project(
                    saved
                        .and_then(|saved| saved.google_project.as_deref())
                        .unwrap_or(""),
                    text(language, "Project ID or number", "ID или номер проекта"),
                    text(language, "Google Cloud project", "Проект Google Cloud"),
                );
            }
        }
        _ => {}
    }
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
    saved_authentication(Some(settings)) == Authentication::NoAuth
        || speech_vault(settings).is_ok_and(|vault| vault.delete().is_ok())
}

async fn probe(
    settings: CloudSpeechSettings,
    credential: ProbeCredential,
    mode: ProbeMode,
) -> Result<ProbeCompletion, Failure> {
    let credential = match credential {
        ProbeCredential::Entered(key) => Some(key),
        ProbeCredential::Saved(saved) => Some(
            speech_vault(&saved)?
                .load()
                .map_err(|_| Failure::Vault)?
                .map(Zeroizing::new)
                .ok_or_else(|| credential_failure(saved.provider))?,
        ),
        ProbeCredential::NoAuth => None,
    };
    if matches!(mode, ProbeMode::AzureCredentials) {
        let credential = credential.ok_or(Failure::RegionalCredential(Provider::AzureFast))?;
        verify_azure_fast_credentials_with_key(&settings, &credential)
            .await
            .map_err(Failure::Connection)?;
        let details = chunked_speech_details(&settings).map_err(Failure::Connection)?;
        return Ok(ProbeCompletion::AzureCredentials(Box::new(
            PendingChunkedProbe {
                settings,
                credential: ProbeCredential::Entered(credential),
                details,
            },
        )));
    }
    let language = if settings.provider == Provider::AwsTranscribe {
        settings
            .aws_language_code
            .clone()
            .ok_or(Failure::AwsLanguage)?
    } else if let Some(locale) = &settings.locale {
        locale.clone()
    } else {
        read_desktop_settings()?.preferences.audio.speech_language
    };
    let raw = credential.as_deref().map(String::as_str);
    let result = if settings.provider.is_chunked() {
        verify_chunked_connection_with_synthetic_audio(&settings, &language, raw).await
    } else {
        verify_connection_with_credential(&settings, &language, raw.ok_or(Failure::Key)?).await
    };
    result.map_err(Failure::Connection)?;
    Ok(ProbeCompletion::Verified {
        settings,
        credential,
    })
}

fn read_desktop_settings() -> Result<DesktopSettings, Failure> {
    let directory = DesktopSettingsStore::default_directory().map_err(|_| Failure::Settings)?;
    DesktopSettingsStore::new(directory)
        .read_existing()
        .map_err(|_| Failure::Settings)
}

pub(crate) fn summary(saved: &CloudSpeechSettings, language: MeetingLanguage) -> String {
    let mut summary = format!(
        "{} · {} · {}",
        provider_label(saved.provider, language),
        region_label(saved.region, language),
        model_label(saved, language)
    );
    if let Some(code) = saved.aws_language_code.as_ref().or(saved.locale.as_ref()) {
        summary.push_str(" · ");
        summary.push_str(code);
    }
    if let Some(project) = &saved.google_project {
        summary.push_str(" · ");
        summary.push_str(project);
    }
    if saved.provider == Provider::OpenAiCompatibleTranscription {
        if let Ok(details) = chunked_speech_details(saved) {
            summary.push_str(" · ");
            summary.push_str(&details.origin);
        }
    }
    summary
}

fn provider_label(provider: Provider, language: MeetingLanguage) -> &'static str {
    if provider == Provider::OpenAiCompatibleTranscription {
        text(language, "Compatible server", "Совместимый сервер")
    } else {
        provider.label()
    }
}

fn model_label(settings: &CloudSpeechSettings, language: MeetingLanguage) -> &str {
    if settings.provider == Provider::AzureFast {
        text(language, "Managed by Azure", "Модель под управлением Azure")
    } else {
        &settings.model
    }
}

fn region_label(region: Region, language: MeetingLanguage) -> &'static str {
    match region {
        Region::Global => text(language, "Global", "Глобальный"),
        Region::UnitedStates => text(language, "United States", "США"),
        Region::EuropeanUnion => text(language, "European Union", "Европейский союз"),
        Region::India => text(language, "India", "Индия"),
        Region::Singapore => text(language, "Singapore", "Сингапур"),
        Region::AwsTranscribe(region) => region.code(),
        Region::GoogleCloudSpeech(region) => region.code(),
        Region::AzureSpeech(region) => region.code(),
        Region::YandexSpeechKit(region) => region.code(),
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
    option(id, label, selected).on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::CloudSpeech(action));
    }))
}

fn keyboard_panel() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(PANEL_GAP))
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
    fields: &ProviderFields,
    cx: &Context<PanelView>,
) -> Div {
    if let Status::ConfirmingChunked(probe) = &view.status {
        return render_probe_consent(view.revision, probe, language, cx);
    }
    let tr = |english, russian| text(language, english, russian);
    let options = std::iter::once((
        "speech-local",
        tr("Local speech", "Локальное распознавание"),
        None,
    ))
    .chain(
        Provider::ALL
            .into_iter()
            .chain(Provider::CHUNKED_PROVIDERS)
            .chain(Provider::REGIONAL_PROVIDERS)
            .map(|provider| {
                (
                    provider.label(),
                    provider_label(provider, language),
                    Some(provider),
                )
            }),
    );
    let aws = view.provider == Some(Provider::AwsTranscribe);
    let custom = view.provider == Some(Provider::OpenAiCompatibleTranscription);
    let regional = view
        .provider
        .is_some_and(|provider| Provider::REGIONAL_PROVIDERS.contains(&provider));
    keyboard_panel()
        .child(div().id("speech-providers").flex().flex_none().min_w_0().overflow_x_scroll().items_center().h(scaled_length(PROFILE_ROW_HEIGHT)).gap_2().children(
            options.map(|(id, label, provider)| {
                control(id, label, view.provider == provider, Action::Select(provider), cx).flex_none()
            }),
        ))
        .child(fields.body("speech-settings-details")
        .when_some(view.provider, |body, provider| {
            body.when(provider != Provider::AzureFast, |body| body.child(fields.row(Field::Model, native_row("speech-model-focus", if aws { tr("AWS language model", "Языковая модель AWS") } else { tr("Exact model ID", "Точный ID модели") }, Action::FocusModel, cx))))
                .when(provider == Provider::AzureFast, |body| body.child(
                    div().flex().flex_none().h(scaled_length(ENDPOINT_FIELD_HEIGHT)).items_center().text_sm()
                        .child(tr("Model managed by Azure", "Модель под управлением Azure"))
                ))
                .when(!custom, |body| body.child(fields.row(Field::Key, native_row("speech-key-focus", credential_label(provider, language), Action::FocusKey, cx))))
                .when(custom, |body| body.child(fields.row(Field::Key, authentication_row(view.authentication, language, cx))))
        })
        .when(aws, |body| {
            body.child(fields.row(Field::Route, native_row("speech-aws-language-focus", tr("AWS speech language", "Язык речи AWS"), Action::FocusRouteDetail, cx)))
        })
        .when(custom, |body| {
            body.child(fields.row(Field::Route, native_row("speech-url-focus", tr("Transcription URL", "Адрес распознавания"), Action::FocusRouteDetail, cx)))
        })
        .when(regional, |body| {
            body.child(fields.row(Field::Route, native_row("speech-locale-focus", tr("Speech locale", "Локаль речи"), Action::FocusRouteDetail, cx)))
        })
        .when(view.provider == Some(Provider::GoogleCloudSpeech), |body| {
            body.child(fields.row(Field::Project, native_row("speech-project-focus", tr("Project ID or number", "ID или номер проекта"), Action::FocusProject, cx)))
        })
        .child(div().flex().flex_col().flex_none().gap_2()
            .when_some(view.provider, |details, provider| {
                details.when(!custom, |details| {
                        details.child(div().flex().flex_wrap().items_center().gap_2().child(tr("Region", "Регион")).children(
                            provider.regions().iter().copied().map(|region| {
                                control(region.label(), region_label(region, language), view.region == region, Action::Region(region), cx)
                            }),
                        ))
                    })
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
                    .when_some(regional_note(provider, language), |details, note| {
                        details.child(div().text_sm().child(note))
                    })
                    .when(provider.is_chunked(), |details| {
                        let profile = match provider {
                            Provider::AzureFast => ChunkedSpeechProfile::AzureFast,
                            Provider::OpenAiCompatibleTranscription => ChunkedSpeechProfile::OpenAiCompatible,
                            _ => ChunkedSpeechProfile::Groq,
                        };
                        details.child(div().text_sm().child(timing_note(profile.timing(), language)))
                    })
                    .when(!provider.is_chunked() && provider != Provider::GoogleCloudSpeech, |details| {
                        details.child(div().text_sm().child(tr(
                            "Verify opens a connection without sending audio. A successful check saves the connection.",
                            "Проверка открывает подключение без отправки аудио. После успешной проверки подключение сохраняется.",
                        )))
                    })
            })
            .when_some(status_label(&view.status, language), |details, notice| {
                details.child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(notice))
            }),
        )
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .when(!view.busy() && !view.needs_reload(), |actions| {
                if let Some(provider) = view.provider {
                    actions.when(allowed(provider, view.region), |actions| {
                        let label = match provider {
                            Provider::AzureFast => tr("Check regional key", "Проверить ключ региона"),
                            provider if provider.is_chunked() => tr("Review test", "Перейти к проверке"),
                            _ => tr("Verify and save", "Проверить и сохранить"),
                        };
                        actions.child(control("speech-verify", label, true, Action::Verify, cx))
                    })
                } else if view.saved.is_some() {
                    actions.child(control("speech-use-local", tr("Use local speech", "Перейти на локальное распознавание"), true, Action::UseLocal, cx))
                } else {
                    actions
                }
            })
            .child(control("speech-close", tr("Back", "Назад"), false, Action::Close, cx)),
        ))
}

fn regional_note(provider: Provider, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    match provider {
        Provider::GoogleCloudSpeech => Some(tr(
            "Use a short-lived Google Cloud OAuth access token. Replace and verify it after expiry. Verify checks the regional model catalog without audio.",
            "Используйте краткосрочный токен OAuth Google Cloud. После истечения срока замените и проверьте его. Проверка обращается к каталогу моделей региона без аудио.",
        )),
        Provider::AzureFast => Some(tr(
            "Use a Speech resource key for this region. The key check sends no audio. The following step asks before sending a test file.",
            "Используйте ключ ресурса Speech для этого региона. Проверка ключа проходит без аудио. Отправка пробного файла требует отдельного подтверждения.",
        )),
        Provider::YandexSpeechKit => Some(tr(
            "Use an API key with the yc.ai.speechkitStt.execute scope from a service account in the selected region. Its folder must grant ai.speechkit-stt.user.",
            "Используйте ключ API с областью yc.ai.speechkitStt.execute от сервисного аккаунта выбранного региона. Аккаунту нужна роль ai.speechkit-stt.user в его каталоге.",
        )),
        _ => None,
    }
}

fn authentication_row(
    selected: Authentication,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .gap_1()
        .text_sm()
        .child(control(
            "speech-auth-api-key",
            tr("API key", "Ключ"),
            selected == Authentication::ApiKey,
            Action::SetAuthentication(Authentication::ApiKey),
            cx,
        ))
        .child(control(
            "speech-auth-none",
            tr("No key", "Без ключа"),
            selected == Authentication::NoAuth,
            Action::SetAuthentication(Authentication::NoAuth),
            cx,
        ))
}

fn timing_note(timing: ChunkedSpeechTiming, language: MeetingLanguage) -> String {
    let quiet = timing.quiet_period.as_millis();
    let duration = timing.max_utterance.as_secs();
    match language {
        MeetingLanguage::English => format!(
            "Text arrives after each chunk is sent and processed. Freely sends after about {quiet} ms of silence or at {duration} s of audio."
        ),
        MeetingLanguage::Russian => format!(
            "Текст появляется после обработки фрагмента. Freely отправляет его после паузы примерно в {quiet} мс или по достижении {duration} с аудио."
        ),
    }
}

fn billing_note(
    provider: Provider,
    details: &ChunkedSpeechDetails,
    language: MeetingLanguage,
) -> String {
    if provider == Provider::AzureFast {
        return text(
            language,
            "Azure may bill the selected Speech resource for this audio.",
            "Azure может начислить плату за это аудио выбранному ресурсу Speech.",
        )
        .into();
    }
    if let Some(minimum) = details.minimum_billed_audio_per_request {
        let seconds = minimum.as_secs();
        match language {
            MeetingLanguage::English => {
                format!("Groq bills at least {seconds} seconds of audio per request.")
            }
            MeetingLanguage::Russian => {
                format!("Groq тарифицирует не менее {seconds} с аудио за запрос.")
            }
        }
    } else {
        text(
            language,
            "Your server may charge for requests.",
            "Сервер может взимать плату за запросы.",
        )
        .into()
    }
}

fn render_probe_consent(
    revision: u64,
    probe: &PendingChunkedProbe,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    keyboard_panel()
        .child(div().id("speech-test-consent").flex().flex_col().min_h_0().flex_1().gap_2().overflow_y_scroll()
            .child(div().text_xl().child(tr("Send a test file?", "Отправить пробный файл?")))
            .child(div().child(format!("{} · {}", tr("Provider", "Поставщик"), provider_label(probe.settings.provider, language))))
            .child(div().child(format!("{} · {}", tr("Region", "Регион"), region_label(probe.settings.region, language))))
            .child(div().child(format!("{} · {}", tr("Model", "Модель"), model_label(&probe.settings, language))))
            .when_some(probe.settings.locale.as_ref(), |details, locale| {
                details.child(div().child(format!("{} · {}", tr("Speech locale", "Локаль речи"), locale)))
            })
            .child(div().id("speech-test-url").overflow_x_scroll().min_w_0().child(probe.details.recipient.endpoint.clone()))
            .when(probe.settings.provider == Provider::AzureFast, |details| {
                details.child(div().text_sm().child(tr(
                    "Azure accepted the resource key for this region.",
                    "Azure принял ключ ресурса для этого региона.",
                )))
            })
            .child(div().text_sm().child(tr(
                "Freely sends half a second of generated silence. It saves the connection if the check succeeds.",
                "Freely отправит полсекунды синтетической тишины и сохранит подключение после успешной проверки.",
            )))
            .child(div().text_sm().child(billing_note(probe.settings.provider, &probe.details, language)))
        )
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .child(control("speech-send-test", tr("Send test and save", "Отправить тест и сохранить"), true, Action::ConfirmChunkedProbe(revision), cx))
            .child(control("speech-edit-test", tr("Edit connection", "Изменить подключение"), false, Action::CancelChunkedProbe(revision), cx)))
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
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .child(
            control(id, label, false, action, cx)
                .w(scaled_length(ENDPOINT_LABEL_WIDTH - 8.0))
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
    let effective_language = recognition_language(&consent.connection, &consent.fallback_language)
        .unwrap_or_else(|| tr("Provider default", "По умолчанию у провайдера").into());
    body.child(div().id("speech-consent-details").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().gap_2()
            .child(div().text_xl().child(tr("Send audio for this meeting?", "Передавать аудио этой встречи?")))
            .child(div().child(format!("{} · {}", tr("Recipient", "Получатель"), provider_label(consent.connection.provider, language))))
            .child(div().child(format!("{} · {}", tr("Region", "Регион"), region_label(consent.connection.region, language))))
            .child(div().child(format!("{} · {}", tr("Model", "Модель"), model_label(&consent.connection, language))))
            .child(div().child(format!("{} · {effective_language}", tr("Speech language", "Язык речи"))))
            .when(consent.connection.aws_language_code.is_some(), |details| {
                details.child(div().text_sm().child(tr(
                        "Amazon Transcribe bills the AWS account for transcription.",
                        "Amazon Transcribe выставляет счёт за распознавание аккаунту AWS.",
                    )))
            })
            .when_some(consent.connection.google_project.as_ref(), |details, project| {
                details.child(div().child(format!("{} · {}", tr("Google Cloud project", "Проект Google Cloud"), project)))
            })
            .when_some(chunked_speech_details(&consent.connection).ok(), |details, route| {
                details
                    .child(div().id("speech-consent-url").overflow_x_scroll().min_w_0().child(route.recipient.endpoint.clone()))
                    .child(div().text_sm().child(timing_note(route.timing, language)))
                    .child(div().text_sm().child(billing_note(consent.connection.provider, &route, language)))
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
        Status::Idle | Status::ConfirmingChunked(_) => return None,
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
            Failure::Endpoint => tr(
                "Enter the full /audio/transcriptions URL. Use HTTPS or a local loopback HTTP address.",
                "Введите полный адрес /audio/transcriptions. Используйте HTTPS или локальный адрес HTTP.",
            ),
            Failure::AwsCredential => tr(
                "Enter an IAM credential JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
                "Введите JSON с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
            ),
            Failure::AwsLanguage => tr(
                "Enter an AWS speech language code, such as en-US.",
                "Введите код языка речи AWS, например en-US.",
            ),
            Failure::RegionalFields(provider) => match provider {
                Provider::GoogleCloudSpeech => tr(
                    "Check the Google Cloud project ID or number, speech locale and model ID.",
                    "Проверьте ID или номер проекта Google Cloud, локаль речи и ID модели.",
                ),
                Provider::AzureFast => tr(
                    "Enter a supported Azure speech locale such as en-US.",
                    "Укажите поддерживаемую локаль Azure, например en-US.",
                ),
                _ => tr(
                    "Enter a SpeechKit locale such as ru-RU or auto, and the exact model ID.",
                    "Укажите локаль SpeechKit, например ru-RU или auto, и точный ID модели.",
                ),
            },
            Failure::RegionalCredential(provider) => match provider {
                Provider::GoogleCloudSpeech => tr(
                    "Enter a valid Google Cloud OAuth access token for the selected project.",
                    "Введите действующий токен OAuth Google Cloud для выбранного проекта.",
                ),
                Provider::AzureFast => tr(
                    "Enter the Speech resource key for the selected Azure region.",
                    "Введите ключ ресурса Speech для выбранного региона Azure.",
                ),
                _ => tr(
                    "Enter the API key of a service account in the selected Yandex Cloud region.",
                    "Введите ключ API сервисного аккаунта выбранного региона Yandex Cloud.",
                ),
            },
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
    use freely_storage::GoogleCloudSpeechRegion;

    fn compatible(url: &str, authentication: Authentication) -> CloudSpeechSettings {
        CloudSpeechSettings::new_openai_compatible(
            CompatibleSpeechEndpoint::new(url, authentication).unwrap(),
            "Provider/ExactModel".into(),
        )
    }

    fn choices() -> MeetingStart {
        MeetingStart {
            request_id: [1; 16],
            transcription_only: false,
            preparation: MeetingPreparation {
                onboarding_completed: true,
                interface_language: MeetingLanguage::English,
                speech_language: Some("en".into()),
                microphone: MeetingMicrophone::Device {
                    uid: "studio-mic".into(),
                },
                system_audio: MeetingSystemAudio::Application {
                    bundle_id: "test.meeting".into(),
                },
            },
            context: MeetingStartContext::default(),
        }
    }

    #[test]
    fn transcription_only_still_requires_audio_consent_for_the_same_meeting_mode() {
        let connection =
            CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "Model-ID".into());
        let mut panel = CloudSpeechPanel::new(Some(connection));
        let mut start = choices();
        start.transcription_only = true;
        let labels = ["Studio microphone".into(), "Test meeting".into()];
        assert!(panel
            .prepare_start(start.clone(), labels.clone(), Some("en".into()))
            .is_none());
        assert!(panel
            .confirm_start(&start.preparation, &start.context, false)
            .is_none());
        assert!(panel
            .prepare_start(start.clone(), labels, Some("en".into()))
            .is_none());
        assert!(
            matches!(panel.confirm_start(&start.preparation, &start.context, true),
            Some(PanelEvent::StartWithCloudSpeech { start, .. }) if start.transcription_only)
        );
    }

    #[test]
    fn saved_cloud_connection_requires_a_fresh_confirmation_for_the_exact_sources() {
        let connection =
            CloudSpeechSettings::new(Provider::Deepgram, Region::EuropeanUnion, "Model-ID".into());
        let mut panel = CloudSpeechPanel::new(Some(connection.clone()));
        let mut choices = choices();
        choices.context.notes = "Notes confirmed for this meeting.".into();
        let labels = ["Studio microphone".into(), "Test meeting".into()];
        assert!(panel
            .prepare_start(choices.clone(), labels.clone(), Some("en".into()))
            .is_none());
        assert!(panel.awaiting_consent());
        let mut changed = choices.clone();
        changed.preparation.system_audio = MeetingSystemAudio::AllSystemAudio;
        assert!(panel
            .confirm_start(
                &changed.preparation,
                &changed.context,
                changed.transcription_only
            )
            .is_none());
        assert!(panel
            .confirm_start(
                &choices.preparation,
                &choices.context,
                choices.transcription_only
            )
            .is_none());
        assert!(panel
            .prepare_start(choices.clone(), labels.clone(), Some("en".into()))
            .is_none());
        changed = choices.clone();
        changed.context.notes = "New notes require fresh confirmation.".into();
        assert!(panel
            .confirm_start(
                &changed.preparation,
                &changed.context,
                changed.transcription_only
            )
            .is_none());
        assert!(panel
            .prepare_start(choices.clone(), labels.clone(), Some("en".into()))
            .is_none());
        changed = choices.clone();
        changed.preparation.speech_language = Some("ru".into());
        assert!(panel
            .confirm_start(
                &changed.preparation,
                &changed.context,
                changed.transcription_only
            )
            .is_none());
        assert!(panel
            .prepare_start(choices.clone(), labels, Some("en".into()))
            .is_none());
        let confirmed = panel.confirm_start(
            &choices.preparation,
            &choices.context,
            choices.transcription_only,
        );
        assert!(
            matches!(confirmed, Some(PanelEvent::StartWithCloudSpeech { start, connection: confirmed })
            if start == choices && confirmed == connection)
        );
        assert!(panel
            .confirm_start(
                &choices.preparation,
                &choices.context,
                choices.transcription_only
            )
            .is_none());
    }

    #[test]
    fn cloud_start_uses_the_saved_fallback_without_replacing_the_local_draft() {
        let connection = CloudSpeechSettings::new(
            Provider::Deepgram,
            Region::EuropeanUnion,
            "fixture-model".into(),
        );
        let mut panel = CloudSpeechPanel::new(Some(connection.clone()));
        let mut draft = choices();
        draft.preparation.speech_language = Some("ru".into());
        assert!(panel
            .prepare_start(
                draft.clone(),
                ["Microphone".into(), "Video call".into()],
                Some("en".into()),
            )
            .is_none());
        let consent = panel.consent.as_ref().unwrap();
        assert_eq!(
            recognition_language(&consent.connection, &consent.fallback_language).as_deref(),
            Some("en")
        );
        let accepted = panel
            .confirm_start(&draft.preparation, &draft.context, draft.transcription_only)
            .unwrap();
        let PanelEvent::StartWithCloudSpeech {
            start,
            connection: accepted,
        } = accepted
        else {
            panic!("expected confirmed cloud start");
        };
        assert_eq!(accepted, connection);
        assert_eq!(start.preparation.speech_language.as_deref(), Some("en"));
        assert_eq!(draft.preparation.speech_language.as_deref(), Some("ru"));
    }

    #[test]
    fn a_saved_key_can_be_reused_only_for_the_same_canonical_url_and_authentication() {
        let saved = compatible(
            "http://localhost:8080/Team/audio/transcriptions",
            Authentication::ApiKey,
        );
        let mut same = compatible(
            "http://127.0.0.1:8080/Team/audio/transcriptions",
            Authentication::ApiKey,
        );
        // The model may change on the same endpoint with a new authenticated check.
        same.model = "NewExactModel".into();
        assert!(can_reuse_credential(&saved, &same));
        assert!(!can_reuse_credential(
            &saved,
            &compatible(
                "http://127.0.0.1:8080/team/audio/transcriptions",
                Authentication::ApiKey,
            )
        ));
        assert!(!can_reuse_credential(
            &saved,
            &compatible(
                "http://127.0.0.1:8080/Team/audio/transcriptions",
                Authentication::NoAuth,
            )
        ));
    }

    #[test]
    fn a_probe_confirmation_consumes_only_its_own_exact_route_once() {
        let settings = compatible(
            "https://server.example/stt/audio/transcriptions",
            Authentication::NoAuth,
        );
        let details = chunked_speech_details(&settings).unwrap();
        let mut panel = CloudSpeechPanel::new(None);
        panel.revision = 12;
        panel.status = Status::ConfirmingChunked(Box::new(PendingChunkedProbe {
            settings: settings.clone(),
            credential: ProbeCredential::NoAuth,
            details: details.clone(),
        }));
        assert!(panel.take_chunked_probe(11).is_none());
        let confirmed = panel.take_chunked_probe(12).unwrap();
        assert_eq!(confirmed.settings, settings);
        assert_eq!(confirmed.details.recipient, details.recipient);
        assert!(matches!(confirmed.credential, ProbeCredential::NoAuth));
        assert!(panel.take_chunked_probe(12).is_none());
    }

    #[test]
    fn changed_chunked_recipient_invalidates_pending_meeting_consent() {
        let settings = compatible(
            "https://server.example/stt/audio/transcriptions",
            Authentication::NoAuth,
        );
        let mut panel = CloudSpeechPanel::new(Some(settings.clone()));
        let choices = choices();
        assert!(panel
            .prepare_start(
                choices.clone(),
                ["Microphone".into(), "Video call".into()],
                Some("en".into())
            )
            .is_none());
        let mut changed = compatible(
            "https://new.example/stt/audio/transcriptions",
            Authentication::NoAuth,
        );
        changed.credential_id = settings.credential_id;
        panel.saved = Some(changed);
        assert!(panel
            .confirm_start(
                &choices.preparation,
                &choices.context,
                choices.transcription_only
            )
            .is_none());
        assert!(!panel.awaiting_consent());
    }

    #[test]
    fn google_token_reuse_and_meeting_consent_are_bound_to_the_project_and_region() {
        let settings = CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            "meeting-project".into(),
            "en-US".into(),
            "long".into(),
        );
        let mut same = settings.clone();
        same.model = "chirp_3".into();
        assert!(can_reuse_credential(&settings, &same));
        let mut other_region = settings.clone();
        other_region.region = Region::GoogleCloudSpeech(GoogleCloudSpeechRegion::Us);
        assert!(!can_reuse_credential(&settings, &other_region));
        let mut other_project = settings.clone();
        other_project.google_project = Some("other-project".into());
        assert!(!can_reuse_credential(&settings, &other_project));

        let mut panel = CloudSpeechPanel::new(Some(settings));
        let choices = choices();
        let sources = ["Microphone".into(), "Video call".into()];
        assert!(panel
            .prepare_start(choices.clone(), sources, Some("en".into()))
            .is_none());
        panel.saved = Some(other_project);
        assert!(panel
            .confirm_start(
                &choices.preparation,
                &choices.context,
                choices.transcription_only
            )
            .is_none());
    }

    #[test]
    fn local_start_has_no_cloud_consent_and_unknown_publication_blocks_start() {
        let mut panel = CloudSpeechPanel::new(None);
        let choices = choices();
        let labels = [String::new(), String::new()];
        assert!(
            matches!(panel.prepare_start(choices.clone(), labels.clone(), None), Some(PanelEvent::StartPrepared(start))
            if start == choices)
        );
        panel.status = Status::Reload;
        assert!(panel.prepare_start(choices, labels, None).is_none());
        assert!(!panel.awaiting_consent());
    }
}
