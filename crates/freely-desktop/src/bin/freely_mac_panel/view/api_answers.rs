//! API answer setup. Only a verified, current draft can stage a key.
//! The host confirms publication before the panel retires the previous key.
mod controls;
#[cfg(test)]
mod tests;

use crate::native::NativePanel;
use crate::provider_store::{self, with_current_routes};
use crate::view::text;
use crate::Message;
pub(super) use controls::render;
use freely_llm::macos_keychain::KeychainCredentialStore;
use freely_llm::{
    desktop_api_keychain, CredentialStoring, DesktopApiAnswerConnection, InMemoryCredentialStore,
};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate, MeetingLanguage, PanelEvent,
};
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, GrokBuildAnswerSettings};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

const PAGE_SIZE: usize = 10;

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Open,
    Back,
    Provider(ApiAnswerProvider),
    FocusKey,
    LoadModels,
    UseAnotherKey,
    Verify,
    VerifyImage(u64),
    Disconnect,
}

#[derive(Clone, Copy)]
pub(crate) enum Failure {
    Key,
    Catalog,
    Verification,
    PendingKey,
    ImageVerification,
    Vault,
    Publication,
    PublicationCleanupFailed,
    PublicationUnknown,
    Worker,
}

enum Status {
    Idle,
    Loading,
    Testing,
    TestingImage,
    Saving(Option<ApiAnswerSettings>),
    DurabilityWarning,
    RetirementWarning,
    Error(Failure),
}

pub(crate) enum Finished {
    Catalog(Vec<String>),
    Verified(String),
    ImageVerified(ApiAnswerSettings),
    Error(Failure),
}

enum ConnectionCheck {
    Catalog,
    Text(String),
    Image,
}

#[derive(Clone)]
enum DraftCredential {
    Entered(Arc<InMemoryCredentialStore>),
    Saved(ApiAnswerSettings, Arc<dyn CredentialStoring>),
}

impl DraftCredential {
    fn store(&self) -> Arc<dyn CredentialStoring> {
        match self {
            Self::Entered(store) => store.clone(),
            Self::Saved(_, store) => store.clone(),
        }
    }
}

pub(crate) struct ApiAnswers {
    pub saved: Option<ApiAnswerSettings>,
    pub open: bool,
    provider: ApiAnswerProvider,
    credentials: Option<DraftCredential>,
    models: Vec<String>,
    selected: Option<usize>,
    page: usize,
    status: Status,
    revision: u64,
    cancel: Option<oneshot::Sender<()>>,
}

impl ApiAnswers {
    pub fn new(saved: Option<ApiAnswerSettings>) -> Self {
        Self {
            provider: saved
                .as_ref()
                .map_or(ApiAnswerProvider::OpenAi, |item| item.provider),
            saved,
            open: false,
            credentials: None,
            models: Vec::new(),
            selected: None,
            page: 0,
            status: Status::Idle,
            revision: 0,
            cancel: None,
        }
    }

    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        matches!(self.status, Status::Saving(_))
    }

    fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::Loading | Status::Testing | Status::TestingImage | Status::Saving(_)
        )
    }

    pub fn requires_reload(&self) -> bool {
        matches!(self.status, Status::Error(Failure::PublicationUnknown))
    }

    fn reset_draft(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        self.revision = self.revision.wrapping_add(1);
        self.credentials = None;
        self.models.clear();
        self.selected = None;
        self.page = 0;
    }

    pub fn close(&mut self, panel: &NativePanel) {
        self.open = false;
        self.reset_draft();
        if !matches!(self.status, Status::Saving(_)) && !self.requires_reload() {
            self.status = Status::Idle;
        }
        panel.show_api_key(false);
    }

    fn refresh_field(&self, panel: &NativePanel, language: MeetingLanguage) {
        let label = text(language, "API key", "Ключ API");
        let placeholder = if self.saved_for_provider().is_some() {
            text(
                language,
                "Leave blank to use saved key",
                "Оставьте пустым для сохранённого ключа",
            )
        } else {
            label
        };
        panel.label_api_key(label, placeholder);
        panel.show_api_key(
            self.open && !self.busy() && !self.requires_reload() && self.models.is_empty(),
        );
    }

    fn saved_for_provider(&self) -> Option<&ApiAnswerSettings> {
        self.saved
            .as_ref()
            .filter(|saved| saved.provider == self.provider)
    }

    fn draft_for_key(&self, entered: &str) -> Result<DraftCredential, Failure> {
        if entered.is_empty() {
            let saved = self.saved_for_provider().ok_or(Failure::Key)?;
            return Ok(DraftCredential::Saved(
                saved.clone(),
                Arc::new(vault(saved)?),
            ));
        }
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials.save(entered).map_err(|_| Failure::Key)?;
        Ok(DraftCredential::Entered(credentials))
    }

    pub fn action(
        &mut self,
        action: Action,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        match action {
            Action::Open if !self.open => self.open = true,
            Action::Back if !matches!(self.status, Status::Saving(_)) => self.close(panel),
            _ if !self.open || self.busy() || self.requires_reload() => return None,
            Action::Provider(provider) if provider != self.provider => {
                panel.show_api_key(false);
                self.reset_draft();
                self.provider = provider;
                self.status = Status::Idle;
            }
            Action::FocusKey => panel.focus_api_key(),
            Action::LoadModels if self.models.is_empty() => {
                self.reset_draft();
                let key = panel.read_and_clear_api_key();
                match self.draft_for_key(&key) {
                    Ok(credentials) => {
                        self.credentials = Some(credentials.clone());
                        self.request(credentials, ConnectionCheck::Catalog, send);
                    }
                    Err(error) => self.status = Status::Error(error),
                }
            }
            Action::UseAnotherKey => {
                self.reset_draft();
                self.status = Status::Idle;
            }
            Action::Verify => {
                if let Some((credentials, model)) = self.credentials.clone().zip(
                    self.selected
                        .and_then(|index| self.models.get(index))
                        .cloned(),
                ) {
                    self.request(credentials, ConnectionCheck::Text(model), send);
                }
            }
            Action::VerifyImage(revision) if self.image_probe_target(revision).is_some() => {
                if panel.has_api_key_input() {
                    self.status = Status::Error(Failure::PendingKey);
                } else {
                    match self.draft_for_key("") {
                        Ok(credentials) => self.request(credentials, ConnectionCheck::Image, send),
                        Err(error) => self.status = Status::Error(error),
                    }
                }
            }
            Action::Disconnect if self.saved.is_some() => {
                self.reset_draft();
                self.status = Status::Saving(None);
                self.refresh_field(panel, language);
                return Some(PanelEvent::SetApiAnswerSettings(None));
            }
            _ => {}
        }
        self.refresh_field(panel, language);
        None
    }

    fn request(
        &mut self,
        credentials: DraftCredential,
        check: ConnectionCheck,
        send: UnboundedSender<Message>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let provider = self.provider;
        self.status = match check {
            ConnectionCheck::Catalog => Status::Loading,
            ConnectionCheck::Text(_) => Status::Testing,
            ConnectionCheck::Image => Status::TestingImage,
        };
        let worker = crate::worker::spawn(
            "freely-api-answer-setup",
            send,
            move || check_connection(provider, credentials, check),
            Finished::Error(Failure::Worker),
            move |answer| Message::ApiAnswerFinished(revision, answer),
        );
        if let Ok(cancel) = worker {
            self.cancel = Some(cancel);
        } else {
            if self.models.is_empty() {
                self.credentials = None;
            }
            self.status = Status::Error(Failure::Worker);
        }
    }

    pub fn finished(
        &mut self,
        revision: u64,
        finished: Finished,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) -> Option<PanelEvent> {
        if self.revision != revision || !self.open {
            return None;
        }
        self.cancel = None;
        match finished {
            Finished::Catalog(models) => {
                self.models = models;
                self.selected = self
                    .saved
                    .as_ref()
                    .filter(|saved| saved.provider == self.provider)
                    .and_then(|saved| self.models.iter().position(|model| model == &saved.model));
                self.page = self.selected.unwrap_or(0) / PAGE_SIZE;
                if self.models.is_empty() {
                    self.credentials = None;
                    self.status = Status::Error(Failure::Catalog);
                } else {
                    self.status = Status::Idle;
                }
            }
            Finished::Verified(model) => {
                let credentials = self.credentials.take();
                self.reset_draft();
                if let Some(credentials) = credentials {
                    let selection = self.select_verified_model(credentials, model);
                    self.refresh_field(panel, language);
                    return selection;
                }
                self.status = Status::Error(Failure::Worker);
            }
            Finished::ImageVerified(saved) => {
                self.reset_draft();
                self.status = Status::Saving(None);
                self.refresh_field(panel, language);
                return Some(PanelEvent::ConfirmApiImageInput(saved));
            }
            Finished::Error(error) => {
                if matches!(self.status, Status::Loading) {
                    self.credentials = None;
                }
                self.status = Status::Error(error);
            }
        }
        self.refresh_field(panel, language);
        None
    }

    fn image_probe_target(&self, revision: u64) -> Option<&ApiAnswerSettings> {
        self.saved_for_provider().filter(|saved| {
            self.revision == revision
                && self.models.is_empty()
                && saved.provider.supports_image_probe()
                && !saved.image_input_verified()
        })
    }

    fn select_verified_model(
        &mut self,
        credentials: DraftCredential,
        model: String,
    ) -> Option<PanelEvent> {
        let credentials = match credentials {
            DraftCredential::Saved(mut saved, _) => {
                saved.set_model(model);
                self.status = Status::Saving(None);
                return Some(PanelEvent::ReuseApiAnswerSettings(saved));
            }
            DraftCredential::Entered(credentials) => credentials,
        };
        // Verification can outlive a canceled draft, so the worker never writes Keychain.
        let settings = ApiAnswerSettings::new(self.provider, model);
        let key = credentials.load().ok().flatten();
        if key.is_some_and(|key| vault(&settings).is_ok_and(|vault| vault.save(&key).is_ok())) {
            self.status = Status::Saving(Some(settings.clone()));
            Some(PanelEvent::SetApiAnswerSettings(Some(settings)))
        } else {
            let _ = retire(&settings);
            self.status = Status::Error(Failure::Vault);
            None
        }
    }

    pub fn saved(
        &mut self,
        result: Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) -> bool {
        let Status::Saving(staged) = &mut self.status else {
            return false;
        };
        let replaced_local = match result {
            Ok(update) => {
                let replaces_local = update.saved.is_some();
                self.saved = update.saved;
                let retired = update.retired_api_answer.as_ref().filter(|retired| {
                    self.saved
                        .as_ref()
                        .is_none_or(|saved| !saved.same_credential(retired))
                });
                self.status = retirement_status(retired, update.durability_warning);
                replaces_local
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                let error = if staged.take().is_some_and(|staged| !retire(&staged)) {
                    Failure::PublicationCleanupFailed
                } else {
                    Failure::Publication
                };
                self.status = Status::Error(error);
                false
            }
            Err(
                ApiAnswerSettingsFailure::PublicationUnknown(_)
                | ApiAnswerSettingsFailure::SelectionChanged,
            ) => {
                self.status = Status::Error(Failure::PublicationUnknown);
                false
            }
        };
        if self.open {
            self.refresh_field(panel, language);
        }
        replaced_local
    }

    pub fn replaced_by_local(
        &mut self,
        retired: Option<&ApiAnswerSettings>,
        warning: bool,
    ) -> bool {
        self.saved = None;
        self.status = retirement_status(retired, warning);
        matches!(self.status, Status::RetirementWarning)
    }

    pub fn warn_about_retired_key(&mut self) {
        self.status = Status::RetirementWarning;
    }

    pub fn replaced_by_grok_build(
        &mut self,
        selected: &GrokBuildAnswerSettings,
        retired: Option<&ApiAnswerSettings>,
    ) -> bool {
        self.saved = None;
        let cleared = retired.is_none_or(|retired| {
            with_current_routes(|settings| {
                settings.grok_build_answer.as_ref() == Some(selected)
                    && settings.api_answer.is_none()
                    && retire(retired)
            })
        });
        self.status = if cleared {
            Status::Idle
        } else {
            Status::RetirementWarning
        };
        !cleared
    }
}

fn retirement_status(retired: Option<&ApiAnswerSettings>, warning: bool) -> Status {
    if warning {
        Status::DurabilityWarning
    } else if retired.is_some_and(|prior| {
        !with_current_routes(|settings| {
            settings
                .api_answer
                .is_some_and(|active| active.same_credential(prior))
                || retire(prior)
        })
    }) {
        Status::RetirementWarning
    } else {
        Status::Idle
    }
}

fn vault(settings: &ApiAnswerSettings) -> Result<KeychainCredentialStore, Failure> {
    let interaction = provider_store::silent_keychain().ok_or(Failure::Vault)?;
    Ok(desktop_api_keychain(settings).with_interaction(interaction))
}

fn retire(settings: &ApiAnswerSettings) -> bool {
    vault(settings).is_ok_and(|vault| vault.delete().is_ok())
}

async fn check_connection(
    provider: ApiAnswerProvider,
    credentials: DraftCredential,
    check: ConnectionCheck,
) -> Finished {
    if matches!(check, ConnectionCheck::Image) {
        let DraftCredential::Saved(saved, store) = credentials else {
            return Finished::Error(Failure::ImageVerification);
        };
        if saved.provider != provider || !provider.supports_image_probe() {
            return Finished::Error(Failure::ImageVerification);
        }
        let committed = provider_store::read();
        if !committed.is_ok_and(|settings| settings.api_answer.as_ref() == Some(&saved)) {
            return Finished::Error(Failure::PublicationUnknown);
        }
        let connection = DesktopApiAnswerConnection::new(provider, store);
        return match tokio::time::timeout(
            Duration::from_secs(30),
            connection.verify_image_input(&saved.model),
        )
        .await
        {
            Ok(Ok(())) => Finished::ImageVerified(saved),
            _ => Finished::Error(Failure::ImageVerification),
        };
    }
    let connection = DesktopApiAnswerConnection::new(provider, credentials.store());
    let ConnectionCheck::Text(model) = check else {
        return match tokio::time::timeout(Duration::from_secs(30), connection.models()).await {
            Ok(Ok(models)) => Finished::Catalog(models),
            _ => Finished::Error(Failure::Catalog),
        };
    };
    if !matches!(
        tokio::time::timeout(Duration::from_secs(30), connection.verify(&model)).await,
        Ok(Ok(()))
    ) {
        return Finished::Error(Failure::Verification);
    }
    Finished::Verified(model)
}
