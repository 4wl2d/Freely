//! API answer setup. Only a verified, current draft can stage a key.
//! The host confirms publication before the panel retires the previous key.
mod controls;
pub(crate) mod editor;
#[cfg(test)]
mod tests;

use crate::native::provider_fields::{Field, ModelSearch};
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
use gpui::ScrollHandle;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

use editor::Shelf;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Open,
    Back,
    Provider(ApiAnswerProvider),
    ChooseProvider,
    FocusKey,
    LoadModels(u64),
    UseAnotherKey,
    SelectModel {
        revision: u64,
        index: usize,
    },
    Page {
        revision: u64,
        page: usize,
    },
    /// Takes the typed name, which the service does not list.
    TypedModel(u64),
    Verify {
        revision: u64,
        index: usize,
    },
    VerifyImage(u64),
    Disconnect(u64),
    ConfirmDisconnect(u64),
    CancelDisconnect,
    /// Asks before deleting the previous key that could not be removed.
    RemoveOldKey(u64),
    ConfirmRemoveOldKey(u64),
    CancelRemoveOldKey,
}

#[derive(Clone, Copy)]
pub(crate) enum Failure {
    Connection(Issue),
    EmptyCatalog,
    Key,
    Catalog,
    Verification,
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
    /// The new connection is in use, so the editor has nothing left to say.
    Saved,
    /// The connection is gone, and so is the editor's reason to stay.
    Disconnected,
    Loading,
    Testing,
    TestingImage,
    Saving(Option<ApiAnswerSettings>),
    DurabilityWarning,
    /// A previous key stayed in Keychain. `old` is that key when Freely
    /// knows exactly which item it is; `again` after a retry failed too.
    RetirementWarning {
        old: Option<ApiAnswerSettings>,
        again: bool,
    },
    /// The previous key was removed on request.
    OldKeyRemoved,
    Error(Failure),
}

impl Status {
    /// A previous key stayed in Keychain, and Freely cannot name it.
    const RETIREMENT_WARNING: Self = Self::RetirementWarning {
        old: None,
        again: false,
    };
}

/// The page of the editor. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Who the key belongs to.
    Provider,
    Key,
    /// The saved connection and what can change about it.
    Connection,
    Model,
    Disconnect,
    RemoveOldKey,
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
    /// A model that was typed and is not in the service's list.
    typed_model: Option<String>,
    /// The chosen row of `models`, or the one of `typed_model` after it.
    selected: Option<usize>,
    shelf: Shelf,
    /// Where the list of models stands. What went wrong is said at its top.
    /// The native fields scroll with it.
    pub(crate) list: ScrollHandle,
    status: Status,
    revision: u64,
    cancel: Option<oneshot::Sender<()>>,
    pub(crate) origin: editor::Origin,
    picking: bool,
    confirming: bool,
    /// The answered question stays while the connection is removed.
    disconnecting: bool,
    /// The question about removing the previous key is showing.
    removing: bool,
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
            typed_model: None,
            selected: None,
            shelf: Shelf::default(),
            list: ScrollHandle::default(),
            status: Status::Idle,
            revision: 0,
            cancel: None,
            origin: editor::Origin::default(),
            picking: false,
            confirming: false,
            disconnecting: false,
            removing: false,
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
            origin: self.origin,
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

    fn step(&self) -> Step {
        if self.removing_old_key() {
            Step::RemoveOldKey
        } else if self.saved.is_some() && (self.confirming || self.disconnecting) {
            Step::Disconnect
        } else if self.picking {
            Step::Provider
        } else if !self.models.is_empty() {
            Step::Model
        } else if self.allow_saved_key && self.saved_for_provider().is_some() {
            Step::Connection
        } else {
            Step::Key
        }
    }

    /// Nothing is left to do or to read here.
    pub(crate) fn settled(&self) -> bool {
        self.open && matches!(self.status, Status::Saved | Status::Disconnected)
    }

    /// Undoes one step. False at the first one, where Back leaves.
    fn step_back(&mut self) -> bool {
        if self.requires_reload() {
            return false;
        }
        match self.step() {
            // The caller withdraws an open question before anything else.
            Step::Disconnect | Step::RemoveOldKey => {}
            Step::Provider if self.saved.is_none() => return false,
            Step::Connection => return false,
            Step::Provider => self.show_saved(),
            // The key stays, so the model list can be asked for again.
            Step::Model => {
                let credentials = self.credentials.take();
                self.reset_draft();
                self.credentials = credentials;
            }
            Step::Key if self.saved_for_provider().is_some() => self.show_saved(),
            Step::Key => {
                self.reset_draft();
                self.picking = true;
            }
        }
        self.status = Status::Idle;
        true
    }

    /// Back to the saved connection, without the draft that was to replace it.
    fn show_saved(&mut self) {
        self.reset_draft();
        self.picking = false;
        self.allow_saved_key = true;
        if let Some(saved) = &self.saved {
            self.provider = saved.provider;
        }
    }

    fn cancel_check(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn reset_draft(&mut self) {
        self.cancel_check();
        self.credentials = None;
        self.models.clear();
        self.typed_model = None;
        self.selected = None;
        self.shelf.open_at(None);
    }

    pub fn close(&mut self, panel: &NativePanel) {
        self.open = false;
        self.picking = false;
        self.confirming = false;
        self.disconnecting = false;
        self.removing = false;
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
        panel.label_api_key(&label, "");
        panel.show_api_key(self.shows_key_field());
    }

    /// The native key field is visible only in the key step, until it holds
    /// a key that is being used.
    fn shows_key_field(&self) -> bool {
        self.open
            && !self.busy()
            && !self.requires_reload()
            && self.credentials.is_none()
            && self.step() == Step::Key
    }

    /// Asks before removing the saved connection. Returns false for a stale
    /// or missing connection.
    fn ask_to_disconnect(&mut self, revision: u64) -> bool {
        self.confirming = self.saved.is_some() && revision == self.revision;
        self.confirming
    }

    /// True when the visible question still names the saved connection.
    fn confirms_disconnect(&mut self, revision: u64) -> bool {
        let confirmed = self.confirming && self.saved.is_some() && revision == self.revision;
        self.confirming = false;
        confirmed
    }

    /// The previous key that stayed in Keychain, when Freely knows exactly
    /// which item it is and can offer to remove it.
    pub(super) fn old_key(&self) -> Option<&ApiAnswerSettings> {
        match &self.status {
            Status::RetirementWarning { old, .. } => old.as_ref(),
            _ => None,
        }
    }

    pub(super) fn removing_old_key(&self) -> bool {
        self.removing && self.old_key().is_some()
    }

    /// Removes the previous key after the question was answered. `remove`
    /// rechecks the saved routes under the settings lock and leaves a key
    /// that is selected again; see [`retire_unused`].
    fn remove_old_key(&mut self, revision: u64, remove: impl FnOnce(&ApiAnswerSettings) -> bool) {
        let asked = std::mem::take(&mut self.removing) && revision == self.revision;
        let Some(old) = self.old_key().filter(|_| asked).cloned() else {
            return;
        };
        self.status = if remove(&old) {
            Status::OldKeyRemoved
        } else {
            Status::RetirementWarning {
                old: Some(old),
                again: true,
            }
        };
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
        let asking = matches!(self.step(), Step::Disconnect | Step::RemoveOldKey);
        // Any other step withdraws an open question.
        if !matches!(action, Action::Disconnect(_) | Action::ConfirmDisconnect(_)) {
            self.confirming = false;
        }
        if !matches!(
            action,
            Action::RemoveOldKey(_) | Action::ConfirmRemoveOldKey(_)
        ) {
            self.removing = false;
        }
        let loads = matches!(action, Action::LoadModels(_));
        match action {
            Action::Open if !self.open => {
                self.expected = expected;
                if let Some(saved) = &self.saved {
                    self.provider = saved.provider;
                }
                self.allow_saved_key = true;
                // A first connection starts by choosing the provider.
                self.picking = self.saved.is_none();
                self.confirming = false;
                self.open = true;
            }
            Action::Back if !matches!(self.status, Status::Saving(_)) => {
                if !asking && !self.step_back() {
                    self.close(panel);
                }
            }
            _ if !self.open || self.busy() || self.requires_reload() => return None,
            Action::Disconnect(revision) => {
                self.ask_to_disconnect(revision);
            }
            Action::ConfirmDisconnect(revision) => {
                if self.confirms_disconnect(revision) {
                    self.reset_draft();
                    self.disconnecting = true;
                    self.status = Status::Saving(None);
                    self.refresh_field(panel, language);
                    return Some(self.publish(ApiAnswerSelection::Replace(None)));
                }
            }
            Action::CancelDisconnect => self.confirming = false,
            Action::RemoveOldKey(revision) => {
                self.removing = self.old_key().is_some() && revision == self.revision;
            }
            Action::ConfirmRemoveOldKey(revision) => {
                self.remove_old_key(revision, retire_unused);
            }
            Action::CancelRemoveOldKey => self.removing = false,
            Action::ChooseProvider => {
                panel.show_api_key(false);
                self.picking = true;
            }
            Action::Provider(provider) if provider == self.provider => self.picking = false,
            Action::Provider(provider) => {
                panel.show_api_key(false);
                self.reset_draft();
                self.provider = provider;
                self.allow_saved_key = true;
                self.picking = false;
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
                if revision == self.revision && self.model_in_sight(index).is_some() {
                    self.selected = Some(index);
                    self.status = Status::Idle;
                }
            }
            Action::Page { revision, page } => {
                if revision == self.revision && self.shelf.turn(page, &self.models) {
                    self.selected = None;
                    self.status = Status::Idle;
                }
            }
            Action::TypedModel(revision) if revision == self.revision => self.use_typed_name(),
            Action::Verify { revision, index } => {
                let model = self.reviewed_model(revision, index)?.to_owned();
                self.request(
                    self.credentials.clone()?,
                    ConnectionCheck::Text(model),
                    send,
                );
            }
            Action::VerifyImage(revision) if self.image_probe_target(revision).is_some() => {
                match self.draft_for_key("") {
                    Ok(credentials) => self.request(credentials, ConnectionCheck::Image, send),
                    Err(error) => self.status = Status::Error(error),
                }
            }
            _ => {}
        }
        self.refresh_field(panel, language);
        // What the page still needs gets the keyboard.
        if loads && matches!(self.status, Status::Error(Failure::Key)) {
            panel.provider_fields.show(Field::ApiKey);
            panel.focus_api_key();
        }
        None
    }

    /// Another key: what was wrong with the last one is out of date.
    pub(super) fn typed_in(&mut self, field: Field) {
        if field == Field::ApiKey
            && self.shows_key_field()
            && matches!(self.status, Status::Error(_))
        {
            self.status = Status::Idle;
        }
    }

    /// Narrows the list down to what was typed. A model that is no longer in
    /// sight is no longer chosen, and an exact name chooses its model.
    pub(super) fn find(&mut self, typed: &str) {
        if self.busy() || !self.searches() {
            return;
        }
        self.typed_model = None;
        self.shelf.find(typed);
        self.selected = self
            .models
            .iter()
            .position(|model| model == self.shelf.typed())
            .or(self.selected)
            .filter(|index| self.shelf.shows(*index, &self.models));
        self.status = Status::Idle;
    }

    /// The list of models is on screen and too long to read.
    fn searches(&self) -> bool {
        self.open && self.step() == Step::Model && self.shelf.needs_search(self.models.len())
    }

    pub(super) fn search(&self, language: MeetingLanguage) -> Option<ModelSearch> {
        self.searches().then(|| ModelSearch {
            typed: self.shelf.typed().to_owned(),
            label: editor::search_label(true, language),
            editable: !self.busy(),
        })
    }

    /// A typed name that could be a model the service does not list.
    fn unlisted_name(&self) -> Option<&str> {
        Some(self.shelf.typed()).filter(|name| {
            self.typed_model.is_none()
                && freely_storage::valid_model_id(name)
                && self.models.iter().all(|model| model != name)
        })
    }

    fn use_typed_name(&mut self) {
        if let Some(model) = self.unlisted_name().map(str::to_owned) {
            self.typed_model = Some(model);
            self.selected = Some(self.models.len());
            self.status = Status::Idle;
        }
    }

    /// The model of a row that is on the page. The typed one stands under
    /// every page of the list, where its name was offered.
    fn model_in_sight(&self, index: usize) -> Option<&str> {
        if index == self.models.len() {
            return self.typed_model.as_deref();
        }
        let shown = self.shelf.shows(index, &self.models);
        self.models.get(index).filter(|_| shown).map(String::as_str)
    }

    fn publish(&self, selection: ApiAnswerSelection) -> PanelEvent {
        PanelEvent::PublishApiAnswer {
            expected: Box::new(self.expected.clone()),
            selection,
        }
    }

    fn reviewed_model(&self, revision: u64, index: usize) -> Option<&str> {
        if self.revision != revision || self.selected != Some(index) {
            return None;
        }
        self.model_in_sight(index)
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
                self.typed_model = None;
                self.selected = self
                    .saved_for_provider()
                    .and_then(|saved| self.models.iter().position(|model| model == &saved.model))
                    // The only model there is needs no choice.
                    .or((self.models.len() == 1).then_some(0));
                self.shelf.open_at(self.selected);
                if self.models.is_empty() {
                    self.status = Status::Error(Failure::EmptyCatalog);
                } else {
                    self.status = Status::Idle;
                }
            }
            Finished::Verified(model) => {
                let credentials = self.credentials.take();
                self.cancel_check();
                if let Some(credentials) = credentials {
                    let selection = self.select_verified_model(credentials, model);
                    if selection.is_none() {
                        self.reset_draft();
                    }
                    // The list stays in sight until the host answers.
                    self.refresh_field(panel, language);
                    return selection;
                }
                self.reset_draft();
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
        editor::to_top(&self.list);
        if matches!(self.status, Status::Error(_)) {
            panel.provider_fields.show(Field::ApiKey);
        }
        None
    }

    fn failed(&mut self, error: Failure) {
        if let Failure::Connection(issue) = error {
            let saved = self.saved_for_provider();
            let testing_saved_key = matches!(&self.credentials, Some(DraftCredential::Saved(scope, _)) if Some(scope) == saved)
                || (matches!(self.status, Status::TestingImage) && saved.is_some());
            let testing_saved_model = matches!(self.status, Status::Testing)
                && saved.is_some_and(|item| {
                    self.selected.and_then(|index| self.model_in_sight(index)) == Some(&item.model)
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
            // The test belongs to the saved connection's own page, where no
            // other key can be waiting in the field.
            self.step() == Step::Connection
                && self.revision == revision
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
        self.models.clear();
        self.typed_model = None;
        self.selected = None;
        let disconnected = std::mem::take(&mut self.disconnecting);
        let replaced_local =
            match result {
                Ok(update) => {
                    let replaces_local = update.saved.is_some();
                    let same_model = self.saved.as_ref().zip(update.saved.as_ref()).is_some_and(
                        |(before, now)| before.same_credential(now) && before.model == now.model,
                    );
                    // The image test changes nothing else, and its row says how
                    // it went.
                    let proved_images = same_model
                        && self
                            .saved
                            .as_ref()
                            .is_some_and(|saved| !saved.image_input_verified())
                        && update
                            .saved
                            .as_ref()
                            .is_some_and(ApiAnswerSettings::image_input_verified);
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
                    if matches!(self.status, Status::Idle) && !proved_images {
                        self.status = if disconnected {
                            Status::Disconnected
                        } else {
                            Status::Saved
                        };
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
                    self.status =
                        Status::Error(if matches!(cleanup, Status::RetirementWarning { .. }) {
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
        matches!(self.status, Status::RetirementWarning { .. })
    }

    /// Another connection's key stayed in Keychain. This editor cannot
    /// name that item, so it offers no removal.
    pub fn warn_about_retired_key(&mut self) {
        self.status = Status::RETIREMENT_WARNING;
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
        self.status = match retired.filter(|_| !cleared) {
            None => Status::Idle,
            Some(old) => Status::RetirementWarning {
                old: Some(old.clone()),
                again: false,
            },
        };
        !cleared
    }
}

fn retirement_status(retired: Option<&ApiAnswerSettings>, warning: bool) -> Status {
    match retired {
        _ if warning => Status::DurabilityWarning,
        Some(prior) if !retire_unused(prior) => Status::RetirementWarning {
            old: Some(prior.clone()),
            again: false,
        },
        _ => Status::Idle,
    }
}

/// Deletes a previous key's own Keychain item unless the saved route uses
/// that key again. The item is named by its provider and credential id,
/// never by its Keychain service alone, which the key in use can share.
/// The routes are reread under the settings lock, which fails closed.
fn retire_unused(prior: &ApiAnswerSettings) -> bool {
    with_current_routes(|settings| {
        settings
            .api_answer
            .is_some_and(|active| active.same_credential(prior))
            || retire(prior)
    })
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
