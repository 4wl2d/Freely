//! Cloud speech setup keeps credential checks, publication and meeting
//! consent distinct. A verified connection never authorizes a microphone.
mod controls;
mod probe;
#[cfg(test)]
mod tests;

use crate::native::NativePanel;
use crate::view::text;
use crate::{provider_store, Message};
pub(crate) use controls::{control, render, render_consent, summary};
use freely_desktop::cloud_speech::{
    can_reuse_credential, chunked_speech_details, normalize_aws_transcribe_credential,
    suggested_model, ChunkedSpeechDetails, SpeechDisclosure,
};
use freely_llm::{validate_credential, CredentialStoring};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, CloudSpeechSettingsRequest, CloudSpeechSettingsUpdate,
    MeetingLanguage, MeetingPreparation, MeetingStart, MeetingStartContext, MeetingStartId,
    PanelEvent,
};
use freely_storage::{
    valid_aws_transcribe_language, CloudSpeechProvider as Provider, CloudSpeechRegion as Region,
    CloudSpeechSettings, CompatibleSpeechAuthentication as Authentication,
    CompatibleSpeechEndpoint, DesktopSettings,
};
use freely_stt::CloudSpeechError;
use probe::{probe, retire_credential, speech_vault};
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
    Consent(ConsentDecision),
}

/// Consent belongs to a single start attempt, even when the next attempt
/// uses the same sources, provider, and meeting preferences.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsentDecision {
    Allow(MeetingStartId),
    Cancel(MeetingStartId),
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
    InvalidSavedRoute,
    MissingSavedCredential,
    SavedAuthentication,
    ReenterReplacement,
    SelectionChanged,
    AuthenticationRequired,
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
    verified_language: String,
}

#[derive(Clone, Copy)]
enum ProbeMode {
    VerifyAndSave,
    AzureCredentials,
}

enum ProbeCompletion {
    Verified {
        request: Box<CloudSpeechSettingsRequest>,
        credential: Option<Zeroizing<String>>,
    },
    AzureCredentials(Box<PendingChunkedProbe>),
}

pub struct Finished(Result<ProbeCompletion, Failure>);

struct StartConsent {
    start: MeetingStart,
    connection: CloudSpeechSettings,
    fallback_language: String,
    disclosure: SpeechDisclosure,
    source_labels: [String; 2],
}

pub(crate) struct CloudSpeechPanel {
    pub(crate) open: bool,
    pub(crate) saved: Option<CloudSpeechSettings>,
    provider: Option<Provider>,
    region: Region,
    authentication: Authentication,
    status: Status,
    checking_saved: Option<uuid::Uuid>,
    rejected_saved: Option<uuid::Uuid>,
    allow_saved_key: bool,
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
            checking_saved: None,
            rejected_saved: None,
            allow_saved_key: true,
            revision: 0,
            cancel: None,
            consent: None,
        }
    }

    fn busy(&self) -> bool {
        matches!(self.status, Status::Verifying | Status::Saving(_))
    }

    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        matches!(self.status, Status::Saving(_))
    }

    pub(crate) fn blocks_start(&self) -> bool {
        matches!(self.status, Status::Saving(_) | Status::Reload) || self.invalid_saved_route()
    }

    pub(crate) fn invalid_saved_route(&self) -> bool {
        matches!(self.status, Status::Error(Failure::InvalidSavedRoute))
            || self
                .saved
                .as_ref()
                .is_some_and(|saved| self.rejected_saved == Some(saved.credential_id))
    }

    pub(super) fn reject_start(&mut self, route: [u8; 32]) {
        let Some(saved) = self.saved.as_ref().filter(|selected| {
            freely_desktop::cloud_speech::speech_route_id(selected) == Some(route)
        }) else {
            return;
        };
        self.rejected_saved = Some(saved.credential_id);
        if !self.busy() && !self.needs_reload() {
            self.status = Status::Error(Failure::SavedAuthentication);
        }
    }

    fn probe_failed(&mut self, failure: Failure) {
        if matches!(
            failure,
            Failure::Connection(CloudSpeechError::Authentication)
                | Failure::AuthenticationRequired
                | Failure::MissingSavedCredential
        ) {
            if let Some(id) = self.checking_saved {
                self.rejected_saved = Some(id);
            }
        }
        self.status = match failure {
            Failure::SelectionChanged => Status::Reload,
            _ => Status::Error(failure),
        };
    }

    pub(crate) fn needs_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn reload(&self, saved: Option<CloudSpeechSettings>) -> Self {
        let mut next = Self::new(saved);
        next.revision = self.revision.wrapping_add(1);
        next.rejected_saved = self.rejected_saved.filter(|id| {
            next.saved
                .as_ref()
                .is_some_and(|route| route.credential_id == *id)
        });
        next
    }

    pub(crate) fn awaiting_consent(&self) -> bool {
        self.consent.is_some()
    }

    pub(crate) fn consent_id(&self) -> Option<MeetingStartId> {
        self.consent
            .as_ref()
            .map(|consent| consent.start.request_id)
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
            let Ok(disclosure) = SpeechDisclosure::for_meeting(&connection, &fallback_language)
            else {
                self.status = Status::Error(Failure::InvalidSavedRoute);
                return None;
            };
            self.consent = Some(StartConsent {
                start,
                disclosure,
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
        let saved_key = self
            .saved_for_selection()
            .is_some_and(CloudSpeechSettings::requires_credential);
        let placeholder = if !self.allow_saved_key && saved_key {
            text(
                language,
                "Re-enter the replacement credentials",
                "Введите новые данные ещё раз",
            )
        } else if project && saved_key {
            text(
                language,
                "Reuse token for the saved project or paste a new one",
                "Токен сохранённого проекта или новый токен",
            )
        } else if custom && saved_key {
            text(
                language,
                "Leave empty to reuse the key for the saved URL",
                "Пустое поле оставит ключ для сохранённого адреса",
            )
        } else if saved_key {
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

    fn open_selection(&mut self) {
        self.open = true;
        if !self.allow_saved_key
            && matches!(self.status, Status::Error(error) if !matches!(error, Failure::Cleanup))
        {
            self.status = Status::Idle;
        }
        self.allow_saved_key = true;
        self.provider = self.saved.as_ref().map(|saved| saved.provider);
        self.region = self
            .saved
            .as_ref()
            .map_or(Region::Global, |saved| saved.region);
        self.authentication = saved_authentication(self.saved.as_ref());
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        // Switching a route, region or authentication mode clears the native
        // field. Preserve the replacement intent even if validation stops early.
        if self.open
            && matches!(
                action,
                Action::Select(_)
                    | Action::Region(_)
                    | Action::SetAuthentication(_)
                    | Action::Verify
            )
            && panel.has_speech_key_input()
        {
            self.allow_saved_key = false;
        }
        match action {
            Action::Close => {
                self.close(panel);
                return None;
            }
            Action::Open if !self.open && !self.awaiting_consent() => {
                self.open_selection();
                self.reset_fields(panel, language);
            }
            _ if !self.open || self.busy() || self.needs_reload() => return None,
            Action::ConfirmChunkedProbe(revision) => {
                if let Some(probe) = self.take_chunked_probe(revision) {
                    set_candidate_fields(panel, &probe.settings, language);
                    self.start_probe(
                        probe.settings,
                        probe.credential,
                        probe.verified_language,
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
                return Some(PanelEvent::PublishCloudSpeech(Box::new(
                    CloudSpeechSettingsRequest {
                        expected: self.saved.clone(),
                        proposed: None,
                        verified_language: None,
                    },
                )));
            }
            _ => {}
        }
        self.refresh_fields(panel, language);
        None
    }

    fn credential_for_probe(
        &mut self,
        settings: &CloudSpeechSettings,
        entered: &str,
    ) -> Result<ProbeCredential, Failure> {
        let key_error = credential_failure(settings.provider);
        if !settings.requires_credential() {
            return Ok(ProbeCredential::NoAuth);
        }
        if entered.is_empty() {
            let saved = self
                .saved_for_selection()
                .filter(|saved| can_reuse_credential(saved, settings))
                .ok_or(key_error)?;
            if !self.allow_saved_key {
                return Err(Failure::ReenterReplacement);
            }
            return Ok(ProbeCredential::Saved(saved.clone()));
        }
        // The native field is cleared after every attempt. A blank retry
        // must never send the previous key after a failed or cancelled edit.
        self.allow_saved_key = false;
        let key = if settings.provider == Provider::AwsTranscribe {
            normalize_aws_transcribe_credential(entered).map_err(|_| key_error)?
        } else {
            let validated = validate_credential(entered).map_err(|_| key_error)?;
            Zeroizing::new(validated.to_owned())
        };
        Ok(ProbeCredential::Entered(key))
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
        let credential = match self.credential_for_probe(&settings, &entered) {
            Ok(credential) => credential,
            Err(error) => {
                self.status = Status::Error(error);
                return;
            }
        };
        self.checking_saved = self
            .saved
            .as_ref()
            .filter(|saved| {
                freely_desktop::cloud_speech::rechecks_saved_route(
                    saved,
                    &settings,
                    matches!(credential, ProbeCredential::Entered(_)),
                )
            })
            .map(|saved| saved.credential_id);
        let verified_language = if let Some(language) = settings
            .locale
            .as_ref()
            .or(settings.aws_language_code.as_ref())
        {
            language.clone()
        } else {
            let Ok(current) = read_desktop_settings() else {
                self.status = Status::Error(Failure::Settings);
                return;
            };
            current.preferences.audio.speech_language
        };
        if provider == Provider::AzureFast {
            set_candidate_fields(panel, &settings, language);
            self.start_probe(
                settings,
                credential,
                verified_language,
                ProbeMode::AzureCredentials,
                send,
            );
        } else if provider.is_chunked() {
            match chunked_speech_details(&settings) {
                Ok(details) => {
                    self.revision = self.revision.wrapping_add(1);
                    self.status = Status::ConfirmingChunked(Box::new(PendingChunkedProbe {
                        settings,
                        credential,
                        details,
                        verified_language,
                    }));
                }
                Err(error) => self.status = Status::Error(Failure::Connection(error)),
            }
        } else {
            set_candidate_fields(panel, &settings, language);
            self.start_probe(
                settings,
                credential,
                verified_language,
                ProbeMode::VerifyAndSave,
                send,
            );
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
        verified_language: String,
        mode: ProbeMode,
        send: UnboundedSender<Message>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let request = Box::new(CloudSpeechSettingsRequest {
            expected: self.saved.clone(),
            proposed: Some(settings),
            verified_language: Some(verified_language),
        });
        let worker = crate::worker::spawn(
            "freely-cloud-speech-verify",
            send,
            move || probe(request, credential, mode),
            Err(Failure::Worker),
            move |outcome| Message::CloudSpeechFinished(revision, Finished(outcome)),
        );
        if let Ok(cancel) = worker {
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
                request,
                credential,
            }) => {
                let staged = request
                    .proposed
                    .as_ref()
                    .is_some_and(|settings| match credential {
                        Some(key) => {
                            speech_vault(settings).is_ok_and(|vault| vault.save(&key).is_ok())
                        }
                        None => !settings.requires_credential(),
                    });
                if staged {
                    self.status = Status::Saving(request.proposed.clone());
                    Some(PanelEvent::PublishCloudSpeech(request))
                } else {
                    if let Some(settings) = &request.proposed {
                        let _ = retire_credential(settings);
                    }
                    self.status = Status::Error(Failure::Vault);
                    None
                }
            }
            Err(error) => {
                self.probe_failed(error);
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
                self.rejected_saved = None;
                self.allow_saved_key = true;
                if update.durability_warning {
                    Status::Reload
                } else if update
                    .retired
                    .as_ref()
                    .is_some_and(|retired| !retire_credential(retired))
                {
                    Status::Error(Failure::Cleanup)
                } else {
                    Status::Saved
                }
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                if staged
                    .take()
                    .is_some_and(|staged| !retire_credential(&staged))
                {
                    Status::Error(Failure::Cleanup)
                } else {
                    Status::Error(Failure::Publication)
                }
            }
            Err(ApiAnswerSettingsFailure::SelectionChanged) => {
                if let Some(staged) = staged.take() {
                    let _ = retire_credential(&staged);
                }
                Status::Reload
            }
            Ok(_) | Err(ApiAnswerSettingsFailure::PublicationUnknown(_)) => Status::Reload,
        };
        if self.open {
            self.refresh_fields(panel, language);
        }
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

fn read_desktop_settings() -> Result<DesktopSettings, Failure> {
    provider_store::read().map_err(|_| Failure::Settings)
}
