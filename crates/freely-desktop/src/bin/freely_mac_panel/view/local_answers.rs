//! Answers from a model server on this Mac: which app runs it, whether it
//! can be reached, and which of its models answers.
mod controls;
#[cfg(test)]
mod tests;

use crate::native::provider_fields::{Field, ModelSearch};
use crate::native::NativePanel;
use crate::view::text;
use crate::Message;
pub(crate) use controls::{profile_name, render};
use freely_desktop::answer_check::{message as issue_message, Issue};
use freely_llm::{LocalAnswerConfiguration, LocalAnswerConnection, SharedRequestBudget};
use freely_mac_host::protocol::{
    AnswerRouteSelection, LocalAnswerSettingsUpdate, MeetingLanguage, PanelEvent,
};
use freely_storage::{LocalAnswerProfile, LocalAnswerSettings};
use gpui::ScrollHandle;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::api_answers::editor::{self, Shelf};
const PROFILES: [LocalAnswerProfile; 3] = [
    LocalAnswerProfile::Ollama,
    LocalAnswerProfile::LmStudio,
    LocalAnswerProfile::LlamaServer,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Open,
    Back,
    Profile(LocalAnswerProfile),
    FocusEndpoint,
    LoadModels,
    SelectModel { revision: u64, index: usize },
    Page { revision: u64, page: usize },
    Verify { revision: u64, index: usize },
    Disconnect(u64),
    ChooseProfile,
    ConfirmDisconnect(u64),
    CancelDisconnect,
}

/// What went wrong, in terms people can act on. The raw error goes to the
/// diagnostic log only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Start,
    AddressChanged,
    Address,
    Cloud,
    CloudStatus,
    Busy,
    Model,
    /// The server does not have the chosen model loaded.
    NotLoaded,
    /// The server asked for a key Freely does not have or did not accept.
    Access,
    /// The server could not be reached in time.
    Unreachable,
    /// The server answers, but has no models.
    NoModels,
    /// The server failed with this HTTP 5xx status.
    ServerError(u16),
    /// The server refused the request with this HTTP status.
    Refused(u16),
    /// The server's reply was not one Freely understands, or it broke off.
    Server,
    Save,
}

impl Failure {
    fn of(error: &freely_llm::LocalAnswerError) -> Self {
        use freely_llm::LocalAnswerError as E;
        match error {
            E::InvalidEndpoint => Self::Address,
            E::CloudEnabled => Self::Cloud,
            E::CloudStatusUnavailable => Self::CloudStatus,
            E::RateLimited => Self::Busy,
            E::InvalidConfiguration
            | E::UnsupportedImage
            | E::ContextTooLarge
            | E::OutputTooLarge
            | E::NoAnswer
            | E::Rejected {
                status: 400 | 413 | 422,
            } => Self::Model,
            E::Rejected { status: 404 } => Self::NotLoaded,
            E::MissingCredential | E::Unauthorized { .. } => Self::Access,
            E::Network | E::TimedOut => Self::Unreachable,
            E::Rejected {
                status: status @ 500..=599,
            } => Self::ServerError(*status),
            E::Rejected { status } => Self::Refused(*status),
            E::MalformedResponse | E::MalformedStream | E::Interrupted => Self::Server,
        }
    }

    fn logged(error: &freely_llm::LlmError) -> Self {
        eprintln!("Freely local answer check: {error}");
        match error {
            freely_llm::LlmError::LocalAnswer(error) => Self::of(error),
            _ => Self::Server,
        }
    }

    pub(crate) fn message(self, language: MeetingLanguage) -> String {
        let russian = language == MeetingLanguage::Russian;
        let tr = |en, ru| text(language, en, ru).to_owned();
        match self {
            Self::ServerError(status) if russian => format!(
                "На локальном сервере произошла ошибка (HTTP {status}). Проверьте его журнал и повторите попытку."
            ),
            Self::ServerError(status) => format!(
                "The local server had an error (HTTP {status}). Check its log, then try again."
            ),
            Self::Refused(status) if russian => format!(
                "Локальный сервер отклонил запрос (HTTP {status}). Проверьте, что адрес ведёт к Ollama, LM Studio или llama-server, и повторите попытку."
            ),
            Self::Refused(status) => format!(
                "The local server refused the request (HTTP {status}). Check that the address leads to Ollama, LM Studio or llama-server, then try again."
            ),
            Self::Start => tr(
                "The connection check couldn't start. Try again.",
                "Не удалось запустить проверку подключения. Повторите попытку.",
            ),
            Self::AddressChanged => tr(
                "The address has changed. Show its models again.",
                "Адрес изменился. Покажите модели заново.",
            ),
            Self::Address => tr(
                "Use an address on this Mac that starts with http://127.0.0.1 or http://localhost.",
                "Укажите адрес на этом Mac, начинающийся с http://127.0.0.1 или http://localhost.",
            ),
            Self::Cloud => tr(
                "Turn off cloud features in Ollama, then try again.",
                "Отключите облачные функции Ollama и повторите попытку.",
            ),
            Self::CloudStatus => tr(
                "Freely couldn't confirm that Ollama stays offline. Update Ollama, then try again.",
                "Не удалось убедиться, что Ollama работает без облака. Обновите Ollama и повторите попытку.",
            ),
            Self::Busy => issue_message(Issue::RateLimit, russian).to_owned(),
            Self::Model => tr(
                "This model couldn't answer the test. Choose another model or check it in the server app.",
                "Модель не прошла проверку. Выберите другую модель или проверьте её в приложении сервера.",
            ),
            Self::NotLoaded => tr(
                "This model isn't loaded on the server. Load it in the server app or choose another model.",
                "Эта модель не загружена на сервере. Загрузите её в приложении сервера или выберите другую.",
            ),
            Self::Access => tr(
                "The server wants a key, and Freely sends none to apps on this Mac. Choose Custom server and enter the key there.",
                "Сервер требует ключ, а приложениям на этом Mac Freely его не отправляет. Выберите «Свой сервер» и введите ключ там.",
            ),
            Self::Unreachable => tr(
                "The server didn't respond. Check that it is running, then try again.",
                "Сервер не ответил. Проверьте, что он запущен, и повторите попытку.",
            ),
            Self::NoModels => tr(
                "The server has no models yet. Download one in its app, then try again.",
                "На сервере пока нет моделей. Скачайте модель в его приложении и повторите попытку.",
            ),
            Self::Server => tr(
                "The server's reply was incomplete or not in the expected format. Check that the address leads to Ollama, LM Studio or llama-server, then try again.",
                "Ответ сервера оборвался или пришёл не в том формате. Проверьте, что адрес ведёт к Ollama, LM Studio или llama-server, и повторите попытку.",
            ),
            Self::Save => tr(
                "The settings couldn't be saved. Check that this Mac has free space and try again.",
                "Не удалось сохранить настройки. Проверьте, есть ли на этом Mac свободное место, и повторите попытку.",
            ),
        }
    }
}

/// The model to begin with: the first the server lists, except the ones that
/// only turn text into numbers for search and cannot answer.
fn suggested(models: &[String]) -> Option<usize> {
    models
        .iter()
        .position(|id| !id.to_ascii_lowercase().contains("embed"))
}

enum Status {
    Idle,
    /// The new connection is in use, so the editor has nothing left to say.
    Saved,
    /// The connection is gone, and so is the editor's reason to stay.
    Disconnected,
    AccessDenied,
    Unavailable,
    Reload,
    Loading,
    Verifying,
    Saving,
    DurabilityWarning,
    CredentialRetirementWarning,
    Error(Failure),
}

/// The page of the editor. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Which app runs the model.
    App,
    /// Its address, and what to do when nothing answers there.
    Server,
    /// The saved connection and what can change about it.
    Connection,
    Model,
    Disconnect,
}

struct Catalog {
    endpoint: String,
    models: Vec<String>,
}

pub(crate) enum Finished {
    Unavailable,
    AccessDenied {
        endpoint: String,
        model: Option<String>,
    },
    Catalog {
        endpoint: String,
        models: Vec<String>,
    },
    Verified(LocalAnswerSettings),
    Error(Failure),
}

pub(crate) struct LocalAnswers {
    pub saved: Option<LocalAnswerSettings>,
    pub open: bool,
    expected: AnswerRouteSelection,
    rejected: bool,
    profile: LocalAnswerProfile,
    catalog: Option<Catalog>,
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
    /// The address is being set instead of the saved connection shown.
    addressing: bool,
    confirming: bool,
    /// The answered question stays while the connection is removed.
    disconnecting: bool,
}

impl LocalAnswers {
    pub fn new(saved: Option<LocalAnswerSettings>) -> Self {
        let profile = saved
            .as_ref()
            .map_or(LocalAnswerProfile::Ollama, |item| item.profile);
        Self {
            expected: AnswerRouteSelection::default(),
            rejected: false,
            saved,
            open: false,
            profile,
            catalog: None,
            selected: None,
            shelf: Shelf::default(),
            list: ScrollHandle::default(),
            status: Status::Idle,
            revision: 0,
            cancel: None,
            origin: editor::Origin::default(),
            picking: false,
            addressing: false,
            confirming: false,
            disconnecting: false,
        }
    }

    pub(crate) fn reload(&self, saved: Option<LocalAnswerSettings>) -> Self {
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

    pub(crate) fn requires_reload(&self) -> bool {
        matches!(self.status, Status::Reload | Status::DurabilityWarning)
    }

    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        matches!(self.status, Status::Saving)
    }

    fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::Loading | Status::Verifying | Status::Saving
        )
    }

    fn saved_for_profile(&self) -> Option<&LocalAnswerSettings> {
        self.saved
            .as_ref()
            .filter(|saved| saved.profile == self.profile)
    }

    fn step(&self) -> Step {
        if self.saved.is_some() && (self.confirming || self.disconnecting) {
            Step::Disconnect
        } else if self.picking {
            Step::App
        } else if self.catalog.is_some() {
            Step::Model
        } else if self.saved_for_profile().is_some() && !self.addressing {
            Step::Connection
        } else {
            Step::Server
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
            Step::Disconnect => {}
            Step::Connection => return false,
            Step::App if self.saved.is_none() => return false,
            Step::App => self.show_saved(),
            Step::Model => self.reset_catalog(),
            Step::Server if self.saved_for_profile().is_some() => self.show_saved(),
            Step::Server => self.picking = true,
        }
        self.cancel.take();
        self.revision = self.revision.wrapping_add(1);
        self.status = Status::Idle;
        true
    }

    fn show_saved(&mut self) {
        self.picking = false;
        self.addressing = false;
        self.reset_catalog();
        if let Some(saved) = &self.saved {
            self.profile = saved.profile;
        }
    }

    /// Puts the address the shown step is about into its field.
    fn fill_address(&self, panel: &NativePanel, language: MeetingLanguage) {
        let endpoint = self
            .saved_for_profile()
            .map_or(self.profile.default_endpoint(), |saved| &saved.endpoint);
        panel.set_local_answer_endpoint(endpoint, language);
    }

    fn refresh_field(&self, panel: &NativePanel) {
        panel.show_local_answer_endpoint(self.open && self.step() == Step::Server);
        panel.set_local_answer_editable(!self.busy() && !self.requires_reload());
    }

    fn reset_catalog(&mut self) {
        self.catalog = None;
        self.selected = None;
        self.shelf.open_at(None);
    }

    pub fn close(&mut self, panel: &NativePanel) {
        self.open = false;
        self.picking = false;
        self.addressing = false;
        self.confirming = false;
        self.disconnecting = false;
        self.reset_catalog();
        panel.show_local_answer_endpoint(false);
        self.cancel.take();
        self.revision = self.revision.wrapping_add(1);
        if !self.awaiting_save_receipt() && !self.requires_reload() {
            self.status = Status::Idle;
        }
    }

    pub fn action(
        &mut self,
        action: Action,
        expected: AnswerRouteSelection,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        if matches!(action, Action::Back) {
            if !matches!(self.status, Status::Saving) {
                let asking = std::mem::take(&mut self.confirming);
                let step = self.step();
                if !asking && !self.step_back() {
                    self.close(panel);
                } else if matches!(step, Step::App | Step::Server) {
                    self.fill_address(panel, language);
                }
                self.refresh_field(panel);
            }
            return None;
        }
        // Any other step withdraws an open disconnect question.
        if !matches!(action, Action::Disconnect(_) | Action::ConfirmDisconnect(_)) {
            self.confirming = false;
        }
        if self.busy() || self.requires_reload() {
            return None;
        }
        if matches!(action, Action::Open) {
            self.expected = expected;
            self.open = true;
            self.reset_catalog();
            self.status = Status::Idle;
            self.addressing = false;
            self.profile = self
                .saved
                .as_ref()
                .map_or(LocalAnswerProfile::Ollama, |item| item.profile);
            self.fill_address(panel, language);
            // A first connection starts by choosing the server app.
            self.picking = self.saved.is_none();
            self.refresh_field(panel);
            return None;
        }
        if !self.open {
            return None;
        }
        match action {
            Action::FocusEndpoint => {
                self.addressing = true;
                self.status = Status::Idle;
                self.refresh_field(panel);
                panel.focus_local_answer_endpoint();
            }
            Action::ChooseProfile => {
                self.picking = true;
                self.status = Status::Idle;
            }
            Action::Profile(profile) => {
                self.profile = profile;
                self.addressing = true;
                self.reset_catalog();
                self.fill_address(panel, language);
                // Asking a server on this Mac what it has costs nothing and
                // tells more than its address does. The list of apps stays
                // until it answers.
                self.start_request(panel.local_answer_endpoint(), None, send);
            }
            Action::LoadModels => {
                self.reset_catalog();
                self.start_request(panel.local_answer_endpoint(), None, send);
            }
            Action::SelectModel { revision, index } => {
                if self.revision == revision
                    && self.shelf.shows(index, &self.catalog.as_ref()?.models)
                {
                    self.selected = Some(index);
                    self.status = Status::Idle;
                }
            }
            Action::Page { revision, page } => {
                if self.revision == revision
                    && self.shelf.turn(page, &self.catalog.as_ref()?.models)
                {
                    self.selected = None;
                    self.status = Status::Idle;
                }
            }
            Action::Verify { revision, index } => {
                let model = self.reviewed_model(revision, index)?.to_owned();
                let endpoint = panel.local_answer_endpoint();
                if self
                    .catalog
                    .as_ref()
                    .is_none_or(|catalog| catalog.endpoint != endpoint)
                {
                    self.reset_catalog();
                    self.addressing = true;
                    self.status = Status::Error(Failure::AddressChanged);
                    self.refresh_field(panel);
                    return None;
                }
                self.start_request(endpoint, Some(model), send);
            }
            Action::Disconnect(revision) => self.ask_to_disconnect(revision),
            Action::CancelDisconnect => {}
            Action::ConfirmDisconnect(revision) => {
                if self.confirms_disconnect(revision) {
                    self.disconnecting = true;
                    self.status = Status::Saving;
                    self.refresh_field(panel);
                    return Some(PanelEvent::PublishLocalAnswer {
                        expected: Box::new(self.expected.clone()),
                        connection: None,
                    });
                }
            }
            Action::Open | Action::Back => {}
        }
        self.refresh_field(panel);
        None
    }

    /// Narrows the list down to what was typed. A model that is no longer in
    /// sight is no longer chosen, and an exact name chooses its model.
    pub(super) fn find(&mut self, typed: &str) {
        if self.busy() || !self.searches() {
            return;
        }
        let Some(catalog) = &self.catalog else {
            return;
        };
        self.shelf.find(typed);
        self.selected = catalog
            .models
            .iter()
            .position(|model| model == self.shelf.typed())
            .or(self.selected)
            .filter(|index| self.shelf.shows(*index, &catalog.models));
        self.status = Status::Idle;
    }

    /// Another address: what was wrong with the last one is out of date.
    pub(super) fn typed_in(&mut self, field: Field) {
        if field == Field::LocalEndpoint
            && self.open
            && self.step() == Step::Server
            && matches!(
                self.status,
                Status::Unavailable | Status::AccessDenied | Status::Error(_)
            )
        {
            self.status = Status::Idle;
        }
    }

    /// The list of models is on screen and too long to read.
    fn searches(&self) -> bool {
        self.open
            && self.step() == Step::Model
            && self
                .catalog
                .as_ref()
                .is_some_and(|catalog| self.shelf.needs_search(catalog.models.len()))
    }

    pub(super) fn search(&self, language: MeetingLanguage) -> Option<ModelSearch> {
        self.searches().then(|| ModelSearch {
            typed: self.shelf.typed().to_owned(),
            label: editor::search_label(false, language),
            editable: !self.busy() && !self.requires_reload(),
        })
    }

    /// Asks before removing the saved model. A stale button asks nothing.
    fn ask_to_disconnect(&mut self, revision: u64) {
        self.confirming = self.saved.is_some() && self.revision == revision;
    }

    /// True once, when the visible question still names the saved model.
    fn confirms_disconnect(&mut self, revision: u64) -> bool {
        std::mem::take(&mut self.confirming) && self.saved.is_some() && self.revision == revision
    }

    fn reviewed_model(&self, revision: u64, index: usize) -> Option<&str> {
        if self.revision != revision || self.selected != Some(index) {
            return None;
        }
        let models = &self.catalog.as_ref()?.models;
        models
            .get(index)
            .filter(|_| self.shelf.shows(index, models))
            .map(String::as_str)
    }

    fn start_request(
        &mut self,
        endpoint: String,
        model: Option<String>,
        send: UnboundedSender<Message>,
    ) {
        let profile = self.profile;
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        self.status = if model.is_some() {
            Status::Verifying
        } else {
            Status::Loading
        };
        let worker = crate::worker::spawn(
            "freely-local-answer-check",
            send,
            move || check_connection(profile, endpoint, model),
            Finished::Error(Failure::Start),
            move |answer| Message::LocalAnswerFinished(revision, answer),
        );
        if let Ok(cancel) = worker {
            self.cancel = Some(cancel);
        } else {
            self.status = Status::Error(Failure::Start);
        }
    }

    pub fn finished(
        &mut self,
        revision: u64,
        finished: Finished,
        panel: &NativePanel,
    ) -> Option<PanelEvent> {
        if !self.open || revision != self.revision {
            return None;
        }
        self.cancel.take();
        self.picking = false;
        match finished {
            Finished::Catalog { endpoint, models } if !models.is_empty() => {
                self.selected = self
                    .saved
                    .as_ref()
                    .filter(|saved| saved.profile == self.profile && saved.endpoint == endpoint)
                    .and_then(|saved| models.iter().position(|id| id == &saved.model))
                    .or_else(|| suggested(&models));
                self.shelf.open_at(self.selected);
                self.catalog = Some(Catalog { endpoint, models });
                self.status = Status::Idle;
            }
            Finished::Verified(settings) => {
                self.status = Status::Saving;
                self.refresh_field(panel);
                return Some(PanelEvent::PublishLocalAnswer {
                    expected: Box::new(self.expected.clone()),
                    connection: Some(settings),
                });
            }
            failure => self.failed(failure),
        }
        self.refresh_field(panel);
        editor::to_top(&self.list);
        // What only the app can settle is said by the headline instead.
        if !matches!(self.status, Status::Idle)
            && controls::lacks(self, MeetingLanguage::English).is_none()
        {
            panel.provider_fields.show(Field::LocalEndpoint);
        }
        None
    }

    /// The server gave no models or no answer. The page that says so has its
    /// address, unless a listed model is what failed.
    fn failed(&mut self, finished: Finished) {
        self.status = match finished {
            Finished::Unavailable => Status::Unavailable,
            Finished::AccessDenied { endpoint, model } => {
                if self.saved.as_ref().is_some_and(|saved| {
                    saved.profile == self.profile
                        && saved.endpoint == endpoint
                        && model.as_ref().is_none_or(|id| id == &saved.model)
                }) {
                    self.rejected = true;
                }
                Status::AccessDenied
            }
            Finished::Error(error) => Status::Error(error),
            Finished::Catalog { .. } => Status::Error(Failure::NoModels),
            Finished::Verified(_) => Status::Idle,
        };
        self.addressing |= self.catalog.is_none();
    }

    pub fn saved(
        &mut self,
        result: Result<LocalAnswerSettingsUpdate, String>,
        panel: &NativePanel,
        retirement_failed: bool,
    ) {
        let disconnected = std::mem::take(&mut self.disconnecting);
        match result {
            Ok(update) => {
                self.reset_catalog();
                self.addressing = false;
                self.saved = update.saved;
                self.rejected = false;
                self.expected = AnswerRouteSelection {
                    local_answer: self.saved.clone(),
                    ..Default::default()
                };
                self.status = if update.durability_warning {
                    Status::DurabilityWarning
                } else if retirement_failed {
                    Status::CredentialRetirementWarning
                } else if disconnected {
                    Status::Disconnected
                } else {
                    Status::Saved
                };
            }
            Err(error) if error == freely_mac_host::protocol::CONNECTION_SETTINGS_UNCONFIRMED => {
                self.status = Status::Reload;
            }
            Err(error) => {
                eprintln!("Freely local answer save: {error}");
                self.status = Status::Error(Failure::Save);
            }
        }
        if self.open {
            self.refresh_field(panel);
        }
    }
}

async fn check_connection(
    profile: LocalAnswerProfile,
    endpoint: String,
    model: Option<String>,
) -> Finished {
    let connection = match LocalAnswerConnection::new(profile, &endpoint, None) {
        Ok(connection) => connection,
        Err(error) => return Finished::Error(Failure::logged(&error.into())),
    };
    let Some(model) = model else {
        return match connection.models().await {
            Ok(models) => Finished::Catalog { endpoint, models },
            Err(freely_llm::LocalAnswerError::Unauthorized { .. }) => Finished::AccessDenied {
                endpoint,
                model: None,
            },
            Err(freely_llm::LocalAnswerError::Network | freely_llm::LocalAnswerError::TimedOut) => {
                Finished::Unavailable
            }
            Err(error) => Finished::Error(Failure::logged(&error.into())),
        };
    };
    let provider = connection.provider(
        LocalAnswerConfiguration::new(model.clone()),
        Arc::new(SharedRequestBudget::new(1)),
    );
    match tokio::time::timeout(Duration::from_secs(30), provider.verify()).await {
        Ok(Ok(())) => Finished::Verified(LocalAnswerSettings {
            profile,
            endpoint,
            model,
        }),
        Ok(Err(error)) if Issue::from_error(&error) == Some(Issue::LocalAuthentication) => {
            Finished::AccessDenied {
                endpoint,
                model: Some(model),
            }
        }
        Ok(Err(error)) if Issue::from_error(&error) == Some(Issue::LocalUnavailable) => {
            Finished::Unavailable
        }
        Ok(Err(error)) => Finished::Error(Failure::logged(&error)),
        Err(_) => Finished::Unavailable,
    }
}
