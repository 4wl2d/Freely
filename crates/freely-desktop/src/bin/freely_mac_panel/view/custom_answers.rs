//! OpenAI-compatible answer setup. Review pins the exact model and endpoint
//! before a network test. A definitive host receipt controls key retirement.
mod controls;
#[cfg(test)]
mod tests;

use crate::native::provider_fields::Field;
use crate::native::NativePanel;
use crate::provider_store;
use crate::view::text;
use crate::Message;
pub(crate) use controls::render;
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

use super::api_answers::editor::{self, Shelf};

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
    ConfirmDisconnect(u64),
    CancelDisconnect,
    RemoveUnusedKey(u64),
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
    shelf: Shelf,
    /// The listed model now in the model field.
    chosen: Option<usize>,
}

impl Catalogue {
    /// Marks the model already in the field and puts it first.
    fn choose(&mut self, model: &str) {
        self.chosen = self.models.iter().position(|id| id == model);
        if self.chosen.is_some() {
            self.shelf.open_at(self.chosen);
        }
    }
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
    Verifying(Box<CustomAnswerSettings>),
    Saving {
        proposed: Option<CustomAnswerSettings>,
        staged: Option<CustomAnswerEndpoint>,
    },
    /// The new connection is in use, so the editor has nothing left to say.
    Saved,
    /// The connection is gone, and so is the editor's reason to stay.
    Disconnected,
    /// A key that nothing uses could not be deleted. None when it belongs to
    /// another connection, whose own page removes it.
    UnusedKey {
        key: Option<CustomAnswerEndpoint>,
        again: bool,
    },
    KeyRemoved,
    Reload,
    Error(Failure),
}

impl Status {
    /// Another model answers a problem with the last one.
    fn settle_model(&mut self) {
        if matches!(self, Self::Error(error) if error.part() == Part::Model) {
            *self = Self::Editing;
        }
    }
}

/// The part of the form a problem is about, so it is said there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Address,
    Key,
    Model,
    /// Not something the form can settle.
    Settings,
}

impl Failure {
    fn part(self) -> Part {
        match self {
            Self::Address | Self::Connection(Issue::Unreachable) => Part::Address,
            Self::Connection(issue) if issue.access_denied() => Part::Key,
            Self::Authentication | Self::Key => Part::Key,
            Self::Connection(_)
            | Self::Model
            | Self::ModelUnavailable
            | Self::Catalogue
            | Self::Verification => Part::Model,
            Self::Changed | Self::Vault | Self::Publication | Self::Worker => Part::Settings,
        }
    }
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
    pub(crate) origin: editor::Origin,
    confirming: bool,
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
            origin: editor::Origin::default(),
            confirming: false,
        }
    }

    pub(crate) fn reload(&self, saved: Option<CustomAnswerSettings>) -> Self {
        Self {
            rejected: self.rejected() && self.saved == saved,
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

    pub(crate) fn needs_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::LoadingModels | Status::Verifying(_) | Status::Saving { .. }
        )
    }

    /// Nothing is left to do or to read here.
    pub(crate) fn settled(&self) -> bool {
        self.open && matches!(self.status, Status::Saved | Status::Disconnected)
    }

    /// Who is being asked, from the question until the answer is saved.
    fn reviewed(&self) -> Option<&CustomAnswerSettings> {
        match &self.status {
            Status::Reviewing(review) => Some(&review.settings),
            Status::Verifying(settings) => Some(settings),
            Status::Saving { proposed, .. } => proposed.as_ref(),
            _ => None,
        }
    }

    /// The answered question stays while the connection is removed.
    fn disconnecting(&self) -> bool {
        matches!(self.status, Status::Saving { proposed: None, .. })
    }

    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        matches!(self.status, Status::Saving { .. })
    }

    /// Back leaves the editor except while a save is on its way: Settings
    /// and the other editors stay closed until its result arrives.
    fn can_go_back(&self) -> bool {
        !self.awaiting_save_receipt()
    }

    pub(crate) fn close(&mut self, panel: &NativePanel) {
        if self.open {
            self.open = false;
            self.refresh_fields(panel);
            panel.forget_speech_text();
        }
        self.revision = self.revision.wrapping_add(1);
        self.catalogue = None;
        self.staged = None;
        self.confirming = false;
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if !matches!(
            self.status,
            Status::Saving { .. } | Status::Reload | Status::UnusedKey { .. }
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
        self.confirming = false;
        let saved = self.saved.as_ref();
        self.authentication = Some(initial_authentication(saved));
        self.set_fields(
            saved.map_or("", |saved| saved.endpoint.base_url.as_str()),
            saved.map_or("", |saved| saved.model.as_str()),
            panel,
            language,
        );
        panel.clear_speech_key();
        self.refresh_fields(panel);
        // A new server starts with its address.
        if self.saved.is_none() {
            panel.focus_speech_route_detail();
        }
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        let asking = self.confirming && self.saved.is_some();
        // Any other step withdraws an open disconnect question.
        if !matches!(action, Action::Disconnect(_) | Action::ConfirmDisconnect(_)) {
            self.confirming = false;
        }
        let checks_form = matches!(action, Action::LoadModels | Action::Review);
        match action {
            // Escape sends the same action as Back, which waits for a save.
            Action::Close if self.can_go_back() => {
                if !asking && !self.leave_review() {
                    self.close(panel);
                }
                self.refresh_fields(panel);
                return None;
            }
            // The way back from a review also stops the test it started.
            Action::Edit(revision)
                if matches!(self.status, Status::Verifying(_)) && revision == self.revision =>
            {
                self.leave_review();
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
                    if let Some(catalogue) = &mut self.catalogue {
                        let current = parse_address(&panel.speech_route_detail()).ok();
                        if current
                            .as_ref()
                            .is_some_and(|address| address == &catalogue.endpoint.base_url)
                            && self.authentication == Some(authentication(&catalogue.endpoint))
                            && !panel.has_speech_key_input()
                        {
                            if let Some(model) = catalogue.models.get(index) {
                                panel.set_speech_model(model, language, false);
                                catalogue.chosen = Some(index);
                                self.status.settle_model();
                            }
                        } else {
                            self.catalogue = None;
                        }
                    }
                }
            }
            Action::PageUp | Action::PageDown => {
                if let Some(catalogue) = self.catalogue.as_mut() {
                    let page = catalogue.shelf.shown(&catalogue.models).page;
                    let next = match action {
                        Action::PageUp => page.saturating_sub(1),
                        _ => page + 1,
                    };
                    catalogue.shelf.turn(next, &catalogue.models);
                }
            }
            Action::Review => {
                let model = panel.speech_model();
                // The first gap from the top of the form is the one to fill.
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
            Action::RemoveUnusedKey(revision) => self.remove_unused_key(revision, retire_key),
            Action::Disconnect(revision) => {
                // The question clears the key field. A replacement that was
                // typed must not turn into the saved key.
                self.use_saved_key &= !panel.has_speech_key_input();
                self.ask_to_disconnect(revision);
            }
            Action::ConfirmDisconnect(revision) if self.confirms_disconnect(revision) => {
                let event = self.begin_save(None, None);
                self.refresh_fields(panel);
                return event;
            }
            _ => {}
        }
        self.refresh_fields(panel);
        // What the form still needs gets the keyboard, and with it a place in
        // sight. Only the check that found it moves the keyboard there: with
        // the problem still on the page, every other field stays reachable.
        if let (true, Status::Error(error)) = (checks_form, &self.status) {
            show_problem(panel, error.part());
            match error.part() {
                Part::Address => panel.focus_speech_route_detail(),
                Part::Key => panel.focus_speech_key(),
                Part::Model => panel.focus_speech_model(),
                Part::Settings => {}
            }
        }
        None
    }

    /// The name of the model is also the way to it in a long list.
    pub(super) fn find(&mut self, typed: &str) {
        if self.busy() || !self.open {
            return;
        }
        if let Some(catalogue) = &mut self.catalogue {
            catalogue.shelf.find(typed);
            let typed = catalogue.shelf.typed();
            catalogue.chosen = catalogue.models.iter().position(|model| model == typed);
        }
    }

    /// What was wrong with a field is out of date once it changes. Another
    /// address or key also asks for its own list of models.
    pub(super) fn typed_in(&mut self, field: Field) {
        if self.busy() || !self.open {
            return;
        }
        if matches!(field, Field::Route | Field::Key) {
            self.catalogue = None;
        }
        if matches!(&self.status, Status::Error(error) if match error.part() {
            Part::Address => field == Field::Route,
            // A server that wants a key may be the wrong server.
            Part::Key => matches!(field, Field::Route | Field::Key),
            Part::Model => field == Field::Model,
            Part::Settings => false,
        }) {
            self.status = Status::Editing;
        }
    }

    /// The first field from the top of the form that still waits for its
    /// text. An address that cannot be one is said by the check.
    fn missing(&self, address: &str, typed_key: bool, model: &str) -> Option<Field> {
        if address.trim().is_empty() {
            return Some(Field::Route);
        }
        let address = parse_address(address).ok()?;
        let keyed = self.authentication == Some(Authentication::ApiKey);
        let held = self.staged_for(&address).is_some() || self.saved_for(&address).is_some();
        if keyed && !typed_key && !held {
            return Some(Field::Key);
        }
        model.trim().is_empty().then_some(Field::Model)
    }

    /// Asks before removing the saved server. A stale button asks nothing.
    fn ask_to_disconnect(&mut self, revision: u64) {
        self.confirming = self.saved.is_some() && self.revision == revision;
    }

    /// True once, when the visible question still names the saved server.
    fn confirms_disconnect(&mut self, revision: u64) -> bool {
        std::mem::take(&mut self.confirming) && self.saved.is_some() && self.revision == revision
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
        if self.staged_for(&address).is_none() {
            self.staged = None;
        }
        self.staged
            .clone()
            .or_else(|| {
                Some(PreparedRoute {
                    endpoint: self.saved_for(&address)?.endpoint.clone(),
                    key: None,
                })
            })
            .ok_or(Failure::Key)
    }

    /// The key that was entered for this very address.
    fn staged_for(&self, address: &str) -> Option<&PreparedRoute> {
        self.staged
            .as_ref()
            .filter(|staged| staged.endpoint.base_url == address)
    }

    /// The saved server, while its key goes to this very address.
    fn saved_for(&self, address: &str) -> Option<&CustomAnswerSettings> {
        self.saved.as_ref().filter(|saved| {
            self.use_saved_key
                && saved.endpoint.base_url == address
                && authentication(&saved.endpoint) == Authentication::ApiKey
        })
    }

    /// Back from the review, or from the test it started, to the form. The
    /// form still has its address and model. False when it already shows.
    fn leave_review(&mut self) -> bool {
        if !matches!(self.status, Status::Reviewing(_) | Status::Verifying(_)) {
            return false;
        }
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        self.revision = self.revision.wrapping_add(1);
        self.status = Status::Editing;
        true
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
            Request::Verify(review) => (
                Status::Verifying(Box::new(review.settings.clone())),
                &review.route,
            ),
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
            || !matches!(self.status, Status::LoadingModels | Status::Verifying(_))
        {
            return None;
        }
        self.cancel = None;
        let event = match result {
            Ok(Response::Catalogue(mut catalogue)) => {
                catalogue.choose(&panel.speech_model());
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
        // The answer comes on its own, so the keyboard stays where it is.
        if let Status::Error(error) = &self.status {
            show_problem(panel, error.part());
        }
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
        let left = rejected_staged_key(staged.as_ref(), &result)
            .filter(|endpoint| !delete_key(endpoint))
            .cloned();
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
                let unused = update
                    .retired_custom_answer
                    .filter(|_| !update.durability_warning)
                    .map(|retired| retired.endpoint)
                    .filter(|key| !retire_key(key));
                self.status = if update.durability_warning {
                    Status::Reload
                } else if unused.is_some() || prior_api_cleanup_failed {
                    Status::UnusedKey {
                        key: unused,
                        again: false,
                    }
                } else if self.saved.is_none() {
                    Status::Disconnected
                } else {
                    Status::Saved
                };
                self.saved.is_some()
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                self.status = match left {
                    Some(key) => Status::UnusedKey {
                        key: Some(key),
                        again: false,
                    },
                    None => Status::Error(Failure::Publication),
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
        let unused = retired
            .filter(|_| !durability_warning)
            .map(|retired| &retired.endpoint)
            .filter(|key| !retire_key(key));
        if let Some(key) = unused.filter(|_| !self.open && !self.busy()) {
            self.status = Status::UnusedKey {
                key: Some(key.clone()),
                again: false,
            };
        }
        unused.is_some()
    }

    /// `retire` deletes the key, unless a connection uses it again by now.
    fn remove_unused_key(
        &mut self,
        revision: u64,
        retire: impl FnOnce(&CustomAnswerEndpoint) -> bool,
    ) {
        if let Status::UnusedKey {
            key: Some(key),
            again,
        } = &mut self.status
        {
            if revision == self.revision {
                *again = true;
                if retire(key) {
                    self.status = Status::KeyRemoved;
                }
            }
        }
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
        panel.set_speech_key_label(text(language, "API key", "Ключ API"), "");
    }

    fn refresh_fields(&self, panel: &NativePanel) {
        // This editor and the speech settings share three AppKit fields.
        let visible = self.open
            && self.reviewed().is_none()
            && !self.disconnecting()
            && !(self.confirming && self.saved.is_some());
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

/// Brings a problem into sight, for a panel too small to show all fields.
fn show_problem(panel: &NativePanel, part: Part) {
    let fields = &panel.provider_fields;
    match part {
        Part::Address => fields.show(Field::Route),
        Part::Key => fields.show(Field::Key),
        Part::Model => fields.show(Field::Model),
        Part::Settings => fields.to_top(),
    }
}

fn parse_address(value: &str) -> Result<String, Failure> {
    CustomAnswerEndpoint::new(value, CustomAnswerAuth::None)
        .map(|endpoint| endpoint.base_url)
        .map_err(|_| Failure::Address)
}

/// A new connection starts with an API key, the way most servers expect, so
/// the first test never stops at "Choose how to connect".
fn initial_authentication(saved: Option<&CustomAnswerSettings>) -> Authentication {
    saved.map_or(Authentication::ApiKey, |saved| {
        authentication(&saved.endpoint)
    })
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
                shelf: Shelf::default(),
                chosen: None,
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
