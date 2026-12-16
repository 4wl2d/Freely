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
use freely_desktop::answer_check::Issue;
use freely_llm::macos_keychain::KeychainCredentialStore;
use freely_llm::{
    desktop_api_keychain, CredentialStoring, DesktopApiAnswerConnection, InMemoryCredentialStore,
};
use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSelection, ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate,
    MeetingLanguage, PanelEvent,
};
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, GrokBuildAnswerSettings};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

const PAGE_SIZE: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Open,
    Back,
    Provider(ApiAnswerProvider),
    FocusKey,
    LoadModels(u64),
    UseAnotherKey,
    SelectModel { revision: u64, index: usize },
    Page { revision: u64, page: usize },
    Verify { revision: u64, index: usize },
    VerifyImage(u64),
    Disconnect(u64),
}

#[derive(Clone, Copy)]
pub(crate) enum Failure {
    Connection(Issue),
    EmptyCatalog,
    Key,
    Catalog,
    Verification,
    PendingKey,
    ImageVerification,
    Vault,
    Publication,
    PublicationCleanupFailed,
    PublicationUnknown,
    ReloadCleanupFailed,
    Worker,
}

enum Status {
    Idle,
    Saved,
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
    expected: AnswerRouteSelection,
    rejected: bool,
    allow_saved_key: bool,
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
            expected: AnswerRouteSelection::default(),
            rejected: false,
            allow_saved_key: true,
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

    pub(crate) fn reload(&self, saved: Option<ApiAnswerSettings>) -> Self {
        Self {
            // Proving image support is separate from text authorization.
            rejected: self.rejected()
                && self
                    .saved
                    .as_ref()
                    .zip(saved.as_ref())
                    .is_some_and(|(previous, next)| {
                        previous.same_credential(next) && previous.model == next.model
                    }),
            revision: self.revision.wrapping_add(1),
            ..Self::new(saved)
        }
    }

    pub(crate) fn rejected(&self) -> bool {
        self.rejected && self.saved.is_some()
    }

    pub(crate) fn reject_saved(&mut self) {
        self.rejected = self.saved.is_some();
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
        matches!(
            self.status,
            Status::Error(Failure::PublicationUnknown | Failure::ReloadCleanupFailed)
                | Status::DurabilityWarning
        )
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
        let label = format!(
            "{} · {}",
            self.provider.label(),
            text(language, "API key", "Ключ API")
        );
        let placeholder = if self.allow_saved_key && self.saved_for_provider().is_some() {
            text(
                language,
                "Leave blank to use saved key",
                "Оставьте пустым для сохранённого ключа",
            )
        } else {
            &label
        };
        panel.label_api_key(&label, placeholder);
        panel.show_api_key(
            self.open && !self.busy() && !self.requires_reload() && self.credentials.is_none(),
        );
    }

    fn saved_for_provider(&self) -> Option<&ApiAnswerSettings> {
        self.saved
            .as_ref()
            .filter(|saved| saved.provider == self.provider)
    }

    fn draft_for_key(&mut self, entered: &str) -> Result<DraftCredential, Failure> {
        if entered.is_empty() {
            if let Some(draft) = &self.credentials {
                return Ok(draft.clone());
            }
            if !self.allow_saved_key {
                return Err(Failure::Key);
            }
            let saved = self.saved_for_provider().ok_or(Failure::Key)?;
            return Ok(DraftCredential::Saved(
                saved.clone(),
                Arc::new(vault(saved)?),
            ));
        }
        self.allow_saved_key = false;
        let credentials = Arc::new(InMemoryCredentialStore::default());
        credentials.save(entered).map_err(|_| Failure::Key)?;
        Ok(DraftCredential::Entered(credentials))
    }

    pub fn action(
        &mut self,
        action: Action,
        expected: AnswerRouteSelection,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        match action {
            Action::Open if !self.open => {
                self.expected = expected;
                if let Some(saved) = &self.saved {
                    self.provider = saved.provider;
                }
                self.allow_saved_key = true;
                self.open = true;
            }
            Action::Back if !matches!(self.status, Status::Saving(_)) => self.close(panel),
            _ if !self.open || self.busy() || self.requires_reload() => return None,
            Action::Provider(provider) if provider != self.provider => {
                panel.show_api_key(false);
                self.reset_draft();
                self.provider = provider;
                self.allow_saved_key = true;
                self.status = Status::Idle;
            }
            Action::FocusKey => panel.focus_api_key(),
            Action::LoadModels(revision) if self.models.is_empty() && revision == self.revision => {
                let key = Zeroizing::new(panel.read_and_clear_api_key());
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
                self.allow_saved_key = false;
                self.status = Status::Idle;
            }
            Action::SelectModel { revision, index } => {
                if revision == self.revision
                    && self.models.get(index).is_some()
                    && index / PAGE_SIZE == self.page
                {
                    self.selected = Some(index);
                    self.status = Status::Idle;
                }
            }
            Action::Page { revision, page } => {
                if revision == self.revision && page < self.models.len().div_ceil(PAGE_SIZE) {
                    self.page = page;
                    self.selected = None;
                }
            }
            Action::Verify { revision, index } => {
                let model = self.reviewed_model(revision, index)?.to_owned();
                self.request(
                    self.credentials.clone()?,
                    ConnectionCheck::Text(model),
                    send,
                );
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
            Action::Disconnect(revision) if self.saved.is_some() && revision == self.revision => {
                self.reset_draft();
                self.status = Status::Saving(None);
                self.refresh_field(panel, language);
                return Some(self.publish(ApiAnswerSelection::Replace(None)));
            }
            _ => {}
        }
        self.refresh_field(panel, language);
        None
    }

    fn publish(&self, selection: ApiAnswerSelection) -> PanelEvent {
        PanelEvent::PublishApiAnswer {
            expected: Box::new(self.expected.clone()),
            selection,
        }
    }

    fn reviewed_model(&self, revision: u64, index: usize) -> Option<&str> {
        if self.revision != revision
            || self.selected != Some(index)
            || index / PAGE_SIZE != self.page
        {
            return None;
        }
        self.models.get(index).map(String::as_str)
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
        let expected = self.expected.clone();
        let worker = crate::worker::spawn(
            "freely-api-answer-setup",
            send,
            move || async move {
                if matches!(&credentials, DraftCredential::Saved(scope, _) if expected.api_answer.as_ref() != Some(scope))
                    || !provider_store::answers_unchanged(&expected)
                {
                    return Finished::Error(Failure::PublicationUnknown);
                }
                check_connection(provider, credentials, check).await
            },
            Finished::Error(Failure::Worker),
            move |answer| Message::ApiAnswerFinished(revision, answer),
        );
        if let Ok(cancel) = worker {
            self.cancel = Some(cancel);
        } else {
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
                    self.status = Status::Error(Failure::EmptyCatalog);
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
                return Some(self.publish(ApiAnswerSelection::ConfirmImage(saved)));
            }
            Finished::Error(error) => self.failed(error),
        }
        self.refresh_field(panel, language);
        None
    }

    fn failed(&mut self, error: Failure) {
        if let Failure::Connection(issue) = error {
            let saved = self.saved_for_provider();
            let testing_saved_key = matches!(&self.credentials, Some(DraftCredential::Saved(scope, _)) if Some(scope) == saved)
                || (matches!(self.status, Status::TestingImage) && saved.is_some());
            let testing_saved_model = matches!(self.status, Status::Testing)
                && saved.is_some_and(|item| {
                    self.selected.and_then(|index| self.models.get(index)) == Some(&item.model)
                });
            if testing_saved_key
                && (issue.needs_key() || (issue == Issue::Permission && testing_saved_model))
            {
                self.rejected = true;
            }
            if issue.needs_key() {
                self.reset_draft();
            }
        }
        if matches!(error, Failure::PublicationUnknown) {
            self.reset_draft();
        }
        self.status = Status::Error(error);
    }

    fn image_probe_target(&self, revision: u64) -> Option<&ApiAnswerSettings> {
        self.saved_for_provider().filter(|saved| {
            self.revision == revision
                && !self.rejected()
                && self.allow_saved_key
                && self.credentials.is_none()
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
                return Some(self.publish(ApiAnswerSelection::Reuse(saved)));
            }
            DraftCredential::Entered(credentials) => credentials,
        };
        // Verification can outlive a canceled draft, so the worker never writes Keychain.
        let settings = ApiAnswerSettings::new(self.provider, model);
        let key = credentials.load().ok().flatten().map(Zeroizing::new);
        if key.is_some_and(|key| vault(&settings).is_ok_and(|vault| vault.save(&key).is_ok())) {
            self.status = Status::Saving(Some(settings.clone()));
            Some(self.publish(ApiAnswerSelection::Replace(Some(settings))))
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
                self.rejected = false;
                self.allow_saved_key = true;
                self.expected = AnswerRouteSelection {
                    api_answer: self.saved.clone(),
                    ..Default::default()
                };
                let retired = update.retired_api_answer.as_ref().filter(|retired| {
                    self.saved
                        .as_ref()
                        .is_none_or(|saved| !saved.same_credential(retired))
                });
                self.status = retirement_status(retired, update.durability_warning);
                if replaces_local && matches!(self.status, Status::Idle) {
                    self.status = Status::Saved;
                }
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
            Err(ApiAnswerSettingsFailure::SelectionChanged) => {
                // A stale draft was not published. Recheck under the writer
                // lock before removing any freshly staged vault entry.
                let cleanup = retirement_status(staged.as_ref(), false);
                self.status = Status::Error(if matches!(cleanup, Status::RetirementWarning) {
                    Failure::ReloadCleanupFailed
                } else {
                    Failure::PublicationUnknown
                });
                false
            }
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_)) => {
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
    let failed = |error: freely_llm::LlmError, fallback| {
        Finished::Error(Issue::from_error(&error).map_or(fallback, Failure::Connection))
    };
    let timeout = || Finished::Error(Failure::Connection(Issue::Unreachable));
    if matches!(check, ConnectionCheck::Image) {
        let DraftCredential::Saved(saved, store) = credentials else {
            return Finished::Error(Failure::ImageVerification);
        };
        if saved.provider != provider || !provider.supports_image_probe() {
            return Finished::Error(Failure::ImageVerification);
        }
        let connection = DesktopApiAnswerConnection::new(provider, store);
        return match tokio::time::timeout(
            Duration::from_secs(30),
            connection.verify_image_input(&saved.model),
        )
        .await
        {
            Ok(Ok(())) => Finished::ImageVerified(saved),
            Ok(Err(error)) => failed(error, Failure::ImageVerification),
            Err(_) => timeout(),
        };
    }
    let connection = DesktopApiAnswerConnection::new(provider, credentials.store());
    let ConnectionCheck::Text(model) = check else {
        return match tokio::time::timeout(Duration::from_secs(30), connection.models()).await {
            Ok(Ok(models)) => Finished::Catalog(models),
            Ok(Err(error)) => failed(error, Failure::Catalog),
            Err(_) => timeout(),
        };
    };
    match tokio::time::timeout(Duration::from_secs(30), connection.verify(&model)).await {
        Ok(Ok(())) => Finished::Verified(model),
        Ok(Err(error)) => failed(error, Failure::Verification),
        Err(_) => timeout(),
    }
}
