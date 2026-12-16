//! OpenAI-compatible answer setup. Review pins the exact model and endpoint
//! before a network test. A definitive host receipt controls key retirement.
mod controls;
#[cfg(test)]
mod tests;

use crate::native::NativePanel;
use crate::provider_store;
use crate::view::text;
use crate::Message;
pub(crate) use controls::{control, render};
use freely_desktop::answer_check::Issue;
use freely_llm::{
    desktop_custom_answer_keychain, validate_credential, CredentialStoring, CustomAnswerConnection,
    CustomAnswerCredentialStore,
};
use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSettingsFailure, CustomAnswerSettingsRequest,
    CustomAnswerSettingsUpdate, MeetingLanguage, PanelEvent,
};
use freely_storage::{CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

const MODELS_PER_PAGE: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Authentication {
    ApiKey,
    NoKey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    Close,
    SetAuthentication(Authentication),
    FocusAddress,
    FocusModel,
    LoadModels,
    ChooseModel { revision: u64, index: usize },
    PageUp,
    PageDown,
    Review,
    ConfirmTest(u64),
    Edit(u64),
    Disconnect(u64),
}

#[derive(Clone, Copy)]
enum Failure {
    Connection(Issue),
    Changed,
    Address,
    Authentication,
    Key,
    Model,
    ModelUnavailable,
    Catalogue,
    Verification,
    Vault,
    Publication,
    Worker,
}

#[derive(Clone)]
struct PreparedRoute {
    endpoint: CustomAnswerEndpoint,
    key: Option<Zeroizing<String>>,
}

struct Review {
    route: PreparedRoute,
    settings: CustomAnswerSettings,
}

struct Catalogue {
    endpoint: CustomAnswerEndpoint,
    models: Vec<String>,
    page: usize,
}

enum Request {
    Catalogue(PreparedRoute),
    Verify(Review),
}

enum Response {
    Catalogue(Catalogue),
    Verified(Review),
}

pub struct Finished(Result<Response, Failure>);

enum Status {
    Editing,
    Reviewing(Box<Review>),
    LoadingModels,
    Verifying,
    Saving {
        proposed: Option<CustomAnswerSettings>,
        staged: Option<CustomAnswerEndpoint>,
    },
    Saved,
    CleanupWarning,
    Reload,
    Error(Failure),
}

pub(crate) struct CustomAnswers {
    pub(crate) open: bool,
    pub(crate) saved: Option<CustomAnswerSettings>,
    expected: Option<AnswerRouteSelection>,
    checking_saved: bool,
    checking_saved_model: bool,
    rejected: bool,
    authentication: Option<Authentication>,
    use_saved_key: bool,
    staged: Option<PreparedRoute>,
    catalogue: Option<Catalogue>,
    status: Status,
    revision: u64,
    cancel: Option<oneshot::Sender<()>>,
}

impl CustomAnswers {
    pub(crate) fn new(saved: Option<CustomAnswerSettings>) -> Self {
        Self {
            open: false,
            saved,
            expected: None,
            checking_saved: false,
            checking_saved_model: false,
            rejected: false,
            authentication: None,
            use_saved_key: true,
            staged: None,
            catalogue: None,
            status: Status::Editing,
            revision: 0,
            cancel: None,
        }
    }

    pub(crate) fn reload(&self, saved: Option<CustomAnswerSettings>) -> Self {
        Self {
            rejected: self.rejected() && self.saved == saved,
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

    pub(crate) fn needs_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::LoadingModels | Status::Verifying | Status::Saving { .. }
        )
    }

    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        matches!(self.status, Status::Saving { .. })
    }

    pub(crate) fn close(&mut self, panel: &NativePanel) {
        if self.open {
            self.open = false;
            self.refresh_fields(panel);
        }
        self.revision = self.revision.wrapping_add(1);
        self.catalogue = None;
        self.staged = None;
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if !matches!(
            self.status,
            Status::Saving { .. } | Status::Reload | Status::CleanupWarning
        ) {
            self.status = Status::Editing;
        }
    }

    pub(crate) fn open(
        &mut self,
        expected: AnswerRouteSelection,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) {
        if self.open || self.busy() {
            return;
        }
        self.expected = Some(expected);
        self.open = true;
        self.use_saved_key = true;
        let saved = self.saved.as_ref();
        self.authentication = saved.map(|saved| authentication(&saved.endpoint));
        self.set_fields(
            saved.map_or("", |saved| saved.endpoint.base_url.as_str()),
            saved.map_or("", |saved| saved.model.as_str()),
            panel,
            language,
        );
        panel.clear_speech_key();
        self.refresh_fields(panel);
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
            _ if !self.open || self.busy() || self.needs_reload() => return None,
            Action::ConfirmTest(revision) => {
                if let Some(review) = self.take_review(revision) {
                    self.set_fields(
                        &review.settings.endpoint.base_url,
                        &review.settings.model,
                        panel,
                        language,
                    );
                    self.request(Request::Verify(review), send);
                }
            }
            Action::Edit(revision) => {
                if let Some(review) = self.take_review(revision) {
                    self.set_fields(
                        &review.settings.endpoint.base_url,
                        &review.settings.model,
                        panel,
                        language,
                    );
                }
            }
            _ if matches!(self.status, Status::Reviewing(_)) => return None,
            Action::SetAuthentication(mode) => {
                if self.authentication != Some(mode) {
                    panel.clear_speech_key();
                    self.staged = None;
                    self.catalogue = None;
                    self.authentication = Some(mode);
                    self.status = Status::Editing;
                }
                if mode == Authentication::ApiKey {
                    self.refresh_fields(panel);
                    panel.focus_speech_key();
                }
            }
            Action::FocusAddress => panel.focus_speech_route_detail(),
            Action::FocusModel => panel.focus_speech_model(),
            Action::LoadModels => {
                let model = panel.speech_model();
                match self.prepare_route(panel) {
                    Ok(route) => {
                        self.set_fields(&route.endpoint.base_url, &model, panel, language);
                        self.catalogue = None;
                        self.request(Request::Catalogue(route), send);
                    }
                    Err(error) => self.status = Status::Error(error),
                }
            }
            Action::ChooseModel { revision, index } => {
                if revision == self.revision {
                    if let Some(catalogue) = &self.catalogue {
                        let current = parse_address(&panel.speech_route_detail()).ok();
                        if current
                            .as_ref()
                            .is_some_and(|address| address == &catalogue.endpoint.base_url)
                            && self.authentication == Some(authentication(&catalogue.endpoint))
                            && !panel.has_speech_key_input()
                        {
                            if let Some(model) = catalogue.models.get(index) {
                                panel.set_speech_model(model, language, false);
                            }
                        } else {
                            self.catalogue = None;
                        }
                    }
                }
            }
            Action::PageUp | Action::PageDown => {
                if let Some(catalogue) = self.catalogue.as_mut() {
                    let last_page = catalogue
                        .models
                        .len()
                        .div_ceil(MODELS_PER_PAGE)
                        .saturating_sub(1);
                    catalogue.page = match action {
                        Action::PageUp => catalogue.page.saturating_sub(1),
                        _ => (catalogue.page + 1).min(last_page),
                    };
                }
            }
            Action::Review => {
                let model = panel.speech_model();
                if !freely_storage::valid_local_model_id(&model) {
                    self.status = Status::Error(Failure::Model);
                } else {
                    match self.prepare_route(panel).and_then(|route| {
                        let settings = CustomAnswerSettings::new(route.endpoint.clone(), model)
                            .map_err(|_| Failure::Model)?;
                        Ok(Review { route, settings })
                    }) {
                        Ok(review) => {
                            self.revision = self.revision.wrapping_add(1);
                            self.status = Status::Reviewing(Box::new(review));
                        }
                        Err(error) => self.status = Status::Error(error),
                    }
                }
            }
            Action::Disconnect(revision) if self.saved.is_some() && self.revision == revision => {
                let event = self.begin_save(None, None);
                self.refresh_fields(panel);
                return event;
            }
            _ => {}
        }
        self.refresh_fields(panel);
        None
    }

    fn prepare_route(&mut self, panel: &NativePanel) -> Result<PreparedRoute, Failure> {
        let mode = self.authentication.ok_or(Failure::Authentication)?;
        let address = parse_address(&panel.speech_route_detail())?;
        if mode == Authentication::NoKey {
            self.staged = None;
            return Ok(PreparedRoute {
                endpoint: CustomAnswerEndpoint::new(&address, CustomAnswerAuth::None)
                    .map_err(|_| Failure::Address)?,
                key: None,
            });
        }
        let key = Zeroizing::new(panel.read_and_clear_speech_key());
        if !key.is_empty() {
            self.use_saved_key = false;
            self.staged = None;
            let key = Zeroizing::new(
                validate_credential(&key)
                    .map_err(|_| Failure::Key)?
                    .to_owned(),
            );
            let endpoint = CustomAnswerEndpoint::new(&address, CustomAnswerAuth::new_api_key())
                .map_err(|_| Failure::Address)?;
            let route = PreparedRoute {
                endpoint,
                key: Some(key),
            };
            self.staged = Some(route.clone());
            return Ok(route);
        }
        if let Some(staged) = self
            .staged
            .take()
            .filter(|slot| slot.endpoint.base_url == address)
        {
            self.staged = Some(staged.clone());
            return Ok(staged);
        }
        self.saved
            .as_ref()
            .filter(|saved| {
                self.use_saved_key
                    && saved.endpoint.base_url == address
                    && authentication(&saved.endpoint) == mode
            })
            .map(|saved| PreparedRoute {
                endpoint: saved.endpoint.clone(),
                key: None,
            })
            .ok_or(Failure::Key)
    }

    fn take_review(&mut self, revision: u64) -> Option<Review> {
        if revision != self.revision || !matches!(self.status, Status::Reviewing(_)) {
            return None;
        }
        let Status::Reviewing(review) = std::mem::replace(&mut self.status, Status::Editing) else {
            return None;
        };
        Some(*review)
    }

    fn request(&mut self, request: Request, send: UnboundedSender<Message>) {
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let (status, route) = match &request {
            Request::Catalogue(route) => (Status::LoadingModels, route),
            Request::Verify(review) => (Status::Verifying, &review.route),
        };
        self.checking_saved = self
            .saved
            .as_ref()
            .is_some_and(|saved| route.key.is_none() && saved.endpoint == route.endpoint);
        self.checking_saved_model = matches!(&request, Request::Verify(review)
            if self.saved.as_ref() == Some(&review.settings));
        let expected = self.expected.clone();
        let worker = crate::worker::spawn(
            "freely-compatible-answer-check",
            send,
            move || async move {
                if !expected
                    .as_ref()
                    .is_some_and(provider_store::answers_unchanged)
                {
                    return Err(Failure::Changed);
                }
                check(request).await
            },
            Err(Failure::Worker),
            move |outcome| Message::CustomAnswerFinished(revision, Finished(outcome)),
        );
        if let Ok(cancel) = worker {
            self.cancel = Some(cancel);
            self.status = status;
        } else {
            self.status = Status::Error(Failure::Worker);
        }
    }

    pub(crate) fn finished(
        &mut self,
        revision: u64,
        Finished(result): Finished,
        panel: &NativePanel,
    ) -> Option<PanelEvent> {
        if !self.open
            || revision != self.revision
            || !matches!(self.status, Status::LoadingModels | Status::Verifying)
        {
            return None;
        }
        self.cancel = None;
        let event = match result {
            Ok(Response::Catalogue(catalogue)) => {
                self.catalogue = Some(catalogue);
                self.status = Status::Editing;
                None
            }
            Ok(Response::Verified(review)) => match stage_key(&review.route) {
                Ok(staged) => self.begin_save(Some(review.settings), staged),
                Err(error) => {
                    self.status = Status::Error(error);
                    None
                }
            },
            Err(error) => {
                self.failed(error);
                None
            }
        };
        self.refresh_fields(panel);
        event
    }

    fn failed(&mut self, error: Failure) {
        if let Failure::Connection(issue) = error {
            if self.checking_saved
                && (issue.needs_key() || (self.checking_saved_model && issue == Issue::Permission))
            {
                self.rejected = true;
            }
            if issue.needs_key() {
                self.catalogue = None;
                self.staged = None;
            }
        }
        self.status = if matches!(error, Failure::Changed) {
            self.catalogue = None;
            self.staged = None;
            Status::Reload
        } else {
            Status::Error(error)
        };
    }

    fn begin_save(
        &mut self,
        proposed: Option<CustomAnswerSettings>,
        staged: Option<CustomAnswerEndpoint>,
    ) -> Option<PanelEvent> {
        let Some(expected) = self.expected.clone() else {
            if let Some(endpoint) = &staged {
                let _ = delete_key(endpoint);
            }
            self.status = Status::Reload;
            return None;
        };
        self.status = Status::Saving {
            proposed: proposed.clone(),
            staged,
        };
        Some(PanelEvent::SetCustomAnswerSettings(
            CustomAnswerSettingsRequest { expected, proposed },
        ))
    }

    /// Acknowledged setting metadata always determines the route, regardless of cleanup.
    pub(crate) fn acknowledges(&self, update: &CustomAnswerSettingsUpdate) -> bool {
        matches!(&self.status, Status::Saving { proposed, .. } if &update.saved == proposed)
    }

    pub(crate) fn saved(
        &mut self,
        result: Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
        panel: &NativePanel,
        prior_api_cleanup_failed: bool,
    ) -> bool {
        let Status::Saving { proposed, staged } = &self.status else {
            return false;
        };
        let cleanup_failed = rejected_staged_key(staged.as_ref(), &result)
            .is_some_and(|endpoint| !delete_key(endpoint));
        let selected = match result {
            Ok(update) if update.saved == *proposed => {
                self.saved = update.saved;
                self.rejected = false;
                self.use_saved_key = true;
                self.staged = None;
                self.catalogue = None;
                self.expected = Some(AnswerRouteSelection {
                    local_answer: None,
                    api_answer: None,
                    chatgpt_answer: None,
                    grok_build_answer: None,
                    custom_answer: self.saved.clone(),
                });
                let retired_key_remains = !update.durability_warning
                    && update
                        .retired_custom_answer
                        .as_ref()
                        .is_some_and(|retired| !retire_key(&retired.endpoint));
                self.status = if update.durability_warning {
                    Status::Reload
                } else if retired_key_remains || prior_api_cleanup_failed {
                    Status::CleanupWarning
                } else {
                    Status::Saved
                };
                self.saved.is_some()
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                self.status = if cleanup_failed {
                    Status::CleanupWarning
                } else {
                    Status::Error(Failure::Publication)
                };
                false
            }
            Err(ApiAnswerSettingsFailure::SelectionChanged) => {
                self.status = Status::Reload;
                false
            }
            Ok(_) | Err(ApiAnswerSettingsFailure::PublicationUnknown(_)) => {
                self.status = Status::Reload;
                false
            }
        };
        if self.open {
            self.refresh_fields(panel);
        }
        selected
    }

    pub(crate) fn replaced(
        &mut self,
        retired: Option<&CustomAnswerSettings>,
        durability_warning: bool,
    ) -> bool {
        self.saved = None;
        let failed =
            !durability_warning && retired.is_some_and(|retired| !retire_key(&retired.endpoint));
        if failed && !self.open && !self.busy() {
            self.status = Status::CleanupWarning;
        }
        failed
    }

    fn set_fields(
        &self,
        address: &str,
        model: &str,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) {
        let label = text(language, "Server address", "Адрес сервера");
        panel.set_speech_model(model, language, false);
        panel.set_speech_route_detail(address, label, "https://server.example/v1/");
        let key_label = text(language, "API key", "Ключ API");
        panel.set_speech_key_label(key_label, key_label);
    }

    fn refresh_fields(&self, panel: &NativePanel) {
        // This editor and the speech settings share three AppKit fields.
        let visible = self.open && !matches!(self.status, Status::Reviewing(_));
        let editable = visible && !self.busy() && !self.needs_reload();
        panel.show_speech_fields(
            visible,
            visible && self.authentication == Some(Authentication::ApiKey),
            editable,
        );
        panel.show_speech_route_detail(visible, editable);
    }
}

fn rejected_staged_key<'a>(
    staged: Option<&'a CustomAnswerEndpoint>,
    result: &Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
) -> Option<&'a CustomAnswerEndpoint> {
    // These responses guarantee that this request did not publish the candidate.
    match result {
        Err(ApiAnswerSettingsFailure::Rejected(_) | ApiAnswerSettingsFailure::SelectionChanged) => {
            staged
        }
        _ => None,
    }
}

fn parse_address(value: &str) -> Result<String, Failure> {
    CustomAnswerEndpoint::new(value, CustomAnswerAuth::None)
        .map(|endpoint| endpoint.base_url)
        .map_err(|_| Failure::Address)
}

fn authentication(endpoint: &CustomAnswerEndpoint) -> Authentication {
    if endpoint.auth.credential_id().is_some() {
        Authentication::ApiKey
    } else {
        Authentication::NoKey
    }
}

fn vault(endpoint: &CustomAnswerEndpoint) -> Result<Option<CustomAnswerCredentialStore>, Failure> {
    if endpoint.auth.credential_id().is_none() {
        return Ok(None);
    }
    let interaction = provider_store::silent_keychain().ok_or(Failure::Vault)?;
    desktop_custom_answer_keychain(endpoint, Some(interaction))
        .map(Some)
        .ok_or(Failure::Vault)
}

fn retire_key(endpoint: &CustomAnswerEndpoint) -> bool {
    provider_store::with_current_routes(|settings| {
        settings
            .custom_answer
            .is_some_and(|active| active.endpoint == *endpoint)
            || delete_key(endpoint)
    })
}

fn delete_key(endpoint: &CustomAnswerEndpoint) -> bool {
    vault(endpoint).is_ok_and(|vault| vault.is_none_or(|vault| vault.delete().is_ok()))
}

fn stage_key(route: &PreparedRoute) -> Result<Option<CustomAnswerEndpoint>, Failure> {
    let Some(key) = &route.key else {
        return Ok(None);
    };
    let vault = vault(&route.endpoint)?.ok_or(Failure::Vault)?;
    if vault.save(key).is_err() {
        let _ = vault.delete();
        return Err(Failure::Vault);
    }
    Ok(Some(route.endpoint.clone()))
}

fn connection(route: &PreparedRoute, error: Failure) -> Result<CustomAnswerConnection, Failure> {
    if let Some(key) = &route.key {
        CustomAnswerConnection::with_api_key(&route.endpoint, key)
            .map_err(|e| check_failure(e, error))
    } else {
        CustomAnswerConnection::new(&route.endpoint, vault(&route.endpoint)?)
            .map_err(|e| check_failure(e, error))
    }
}

fn check_failure(error: freely_llm::LlmError, fallback: Failure) -> Failure {
    if matches!(
        error,
        freely_llm::LlmError::CustomAnswer(freely_llm::CompatibleChatError::ModelUnavailable)
    ) {
        return Failure::ModelUnavailable;
    }
    Issue::from_error(&error).map_or(fallback, Failure::Connection)
}

async fn check(request: Request) -> Result<Response, Failure> {
    match request {
        Request::Catalogue(route) => {
            let models = connection(&route, Failure::Catalogue)?
                .models()
                .await
                .map_err(|error| check_failure(error, Failure::Catalogue))?;
            Ok(Response::Catalogue(Catalogue {
                endpoint: route.endpoint,
                models,
                page: 0,
            }))
        }
        Request::Verify(review) => {
            let verified = connection(&review.route, Failure::Verification)?
                .verify(&review.settings.model)
                .await
                .map_err(|error| check_failure(error, Failure::Verification))?;
            if verified == review.settings {
                Ok(Response::Verified(review))
            } else {
                Err(Failure::Verification)
            }
        }
    }
}
