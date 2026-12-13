use super::PanelView;
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::local_answers::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::native::NativePanel;
use crate::preparation::{option, text};
use crate::Message;
use freely_llm::macos_keychain::KeychainInteraction;
use freely_llm::{
    desktop_custom_answer_keychain, validate_credential, CredentialStoring, CustomAnswerConnection,
    CustomAnswerCredentialStore,
};
use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSettingsFailure, CustomAnswerSettingsRequest,
    CustomAnswerSettingsUpdate, MeetingLanguage, PanelEvent,
};
use freely_storage::{CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings};
use gpui::{div, prelude::*, px, Context, Div, ElementId, SharedString, Stateful};
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

const MODELS_PER_PAGE: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Authentication {
    ApiKey,
    NoKey,
}

#[derive(Clone, Copy)]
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
    Disconnect,
}

#[derive(Clone, Copy)]
enum Failure {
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
            authentication: None,
            use_saved_key: true,
            staged: None,
            catalogue: None,
            status: Status::Editing,
            revision: 0,
            cancel: None,
        }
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
                if !freely_storage::valid_local_model_id(&model) || model.trim().is_empty() {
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
            Action::Disconnect if self.saved.is_some() => {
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
        let status = match &request {
            Request::Catalogue(_) => Status::LoadingModels,
            Request::Verify(_) => Status::Verifying,
        };
        let (cancel, cancelled) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("freely-compatible-answer-check".into())
            .spawn(move || {
                let result = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(async move {
                        tokio::select! {
                            biased;
                            _ = cancelled => None,
                            result = check(request) => Some(result),
                        }
                    }),
                    Err(_) => Some(Err(Failure::Worker)),
                };
                if let Some(result) = result {
                    let _ = send.send(Message::CustomAnswerFinished(revision, Finished(result)));
                }
            });
        if worker.is_ok() {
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
                self.status = Status::Error(error);
                None
            }
        };
        self.refresh_fields(panel);
        event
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
        panel.set_speech_key_label(
            key_label,
            text(
                language,
                "Paste a key or reuse one for this saved address",
                "Вставьте ключ или оставьте ключ этого сохранённого адреса",
            ),
        );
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
    static UI: OnceLock<Arc<KeychainInteraction>> = OnceLock::new();
    let interaction = UI.get_or_init(Arc::default).clone();
    if !interaction.set_suppressed(true).unwrap_or(false) {
        return Err(Failure::Vault);
    }
    desktop_custom_answer_keychain(endpoint, Some(interaction))
        .map(Some)
        .ok_or(Failure::Vault)
}

fn retire_key(endpoint: &CustomAnswerEndpoint) -> bool {
    crate::api_answers::with_current_routes(|settings| {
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
        CustomAnswerConnection::with_api_key(&route.endpoint, key).map_err(|_| error)
    } else {
        CustomAnswerConnection::new(&route.endpoint, vault(&route.endpoint)?).map_err(|_| error)
    }
}

async fn check(request: Request) -> Result<Response, Failure> {
    match request {
        Request::Catalogue(route) => {
            let models = connection(&route, Failure::Catalogue)?
                .models()
                .await
                .map_err(|_| Failure::Catalogue)?;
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
                .map_err(|error| {
                    if matches!(
                        error,
                        freely_llm::LlmError::CustomAnswer(
                            freely_llm::CompatibleChatError::ModelUnavailable
                        )
                    ) {
                        Failure::ModelUnavailable
                    } else {
                        Failure::Verification
                    }
                })?;
            if verified == review.settings {
                Ok(Response::Verified(review))
            } else {
                Err(Failure::Verification)
            }
        }
    }
}

pub(crate) fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    action: Action,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    option(id, label, selected).on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::CustomAnswer(action));
    }))
}

fn field_row(
    label: &'static str,
    id: &'static str,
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

pub(super) fn render(
    panel: &CustomAnswers,
    language: MeetingLanguage,
    fields: &ProviderFields,
    cx: &Context<PanelView>,
) -> Div {
    if let Status::Reviewing(review) = &panel.status {
        return render_review(review, panel.revision, language, cx);
    }
    let tr = |english, russian| text(language, english, russian);
    let editable = !panel.busy() && !panel.needs_reload();
    div().flex().flex_col().flex_1().min_h_0().gap(px(PANEL_GAP))
        // These rows match the AppKit fields shared with cloud speech.
        .child(div().flex().flex_none().items_center().h(scaled_length(PROFILE_ROW_HEIGHT)).gap_2()
            .child(control("custom-answer-api-key", tr("API key", "Ключ API"), panel.authentication == Some(Authentication::ApiKey), Action::SetAuthentication(Authentication::ApiKey), cx))
            .child(control("custom-answer-no-key", tr("No key", "Без ключа"), panel.authentication == Some(Authentication::NoKey), Action::SetAuthentication(Authentication::NoKey), cx)))
        .child(fields.body("custom-answer-details")
        .child(fields.row(Field::Model, field_row(tr("Exact model ID", "Точный ID модели"), "custom-answer-model-field", Action::FocusModel, cx)))
        .child(if panel.authentication == Some(Authentication::ApiKey) {
            fields.row(Field::Key, field_row(tr("API key", "Ключ API"), "custom-answer-key-field", Action::SetAuthentication(Authentication::ApiKey), cx))
        } else {
            fields.row(Field::Key, div().flex_none().h(scaled_length(ENDPOINT_FIELD_HEIGHT)))
        })
        .child(fields.row(Field::Route, field_row(tr("Server address", "Адрес сервера"), "custom-answer-address-field", Action::FocusAddress, cx)))
        .child(div().flex().flex_col().flex_none().gap_2()
            .child(div().text_sm().child(tr(
                "Use the server’s API base address. Load models to see the exact IDs available at that address.",
                "Укажите базовый адрес API сервера. Загрузите модели, чтобы увидеть доступные по этому адресу точные ID.",
            )))
            .when_some(status_label(&panel.status, language), |body, notice| body.child(div().text_sm().child(notice)))
            .when_some(panel.catalogue.as_ref().filter(|_| editable), |body, catalogue| {
                let start = catalogue.page * MODELS_PER_PAGE;
                let pages = catalogue.models.len().div_ceil(MODELS_PER_PAGE);
                body.children(catalogue.models.iter().enumerate().skip(start).take(MODELS_PER_PAGE).map(|(index, id)| {
                    control(("custom-answer-catalogue-model", index), id.clone(), false,
                        Action::ChooseModel { revision: panel.revision, index }, cx)
                }))
                .when(pages > 1, |body| body.child(div().flex().flex_wrap().gap_2().items_center()
                    .when(catalogue.page > 0, |row| row.child(control("custom-answer-previous-models", tr("Previous", "Назад по списку"), false, Action::PageUp, cx)))
                    .child(format!("{} / {}", catalogue.page + 1, pages))
                    .when(catalogue.page + 1 < pages, |row| row.child(control("custom-answer-next-models", tr("Next", "Дальше по списку"), false, Action::PageDown, cx))))
                )
            }))
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .when(editable, |actions| {
                actions.child(control("custom-answer-models", tr("Load models", "Загрузить модели"), false, Action::LoadModels, cx))
                    .child(control("custom-answer-review", tr("Review test", "Перейти к проверке"), true, Action::Review, cx))
                    .when(panel.saved.is_some(), |actions| actions.child(control("custom-answer-disconnect", tr("Disconnect", "Отключить"), false, Action::Disconnect, cx)))
            })
            .when(!matches!(panel.status, Status::Saving { .. }), |actions| {
                actions.child(control("custom-answer-back", tr("Back", "Назад"), false, Action::Close, cx))
            })))
}

fn render_review(
    review: &Review,
    revision: u64,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    div().flex().flex_col().flex_1().min_h_0().gap_3()
        .child(div().id("custom-answer-review-details").flex().flex_col().flex_1().min_h_0().gap_2().overflow_y_scroll()
            .child(div().text_xl().child(tr("Send a test request?", "Отправить пробный запрос?")))
            .child(div().id("custom-answer-recipient").min_w_0().overflow_x_scroll().child(review.settings.endpoint.base_url.clone()))
            .child(div().child(format!("{} · {}", tr("Model", "Модель"), review.settings.model)))
            .child(div().child(match authentication(&review.settings.endpoint) {
                Authentication::ApiKey => tr("This server receives the API key you selected.", "Сервер получит выбранный ключ API."),
                Authentication::NoKey => tr("Authentication · No key", "Авторизация · Без ключа"),
            }))
            .child(div().text_sm().child(tr(
                "Freely sends a short synthetic prompt. The server may charge for the request.",
                "Freely отправит короткий синтетический запрос. Сервер может взимать за него плату.",
            )))
            .child(div().text_sm().child(tr(
                "Text answers send your question and selected meeting context to this server.",
                "Для текстовых ответов сервер получит ваш вопрос и выбранный контекст встречи.",
            ))))
        .child(div().flex().flex_none().flex_wrap().gap_2()
            .child(control("custom-answer-send-test", tr("Send test and save", "Отправить тест и сохранить"), true, Action::ConfirmTest(revision), cx))
            .child(control("custom-answer-edit", tr("Edit connection", "Изменить подключение"), false, Action::Edit(revision), cx)))
}

fn status_label(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    Some(match status {
        Status::Editing | Status::Reviewing(_) => return None,
        Status::LoadingModels => tr("Loading models…", "Загружаем модели…"),
        Status::Verifying => tr("Checking the connection…", "Проверяем подключение…"),
        Status::Saving { .. } => tr("Saving…", "Сохраняем…"),
        Status::Saved => tr("Answer settings saved.", "Настройки ответов сохранены."),
        Status::CleanupWarning => tr(
            "An unused answer key remains in Keychain.",
            "Неиспользуемый ключ ответов остался в Связке ключей.",
        ),
        Status::Reload => tr(
            "Hide and reopen Freely to confirm the saved answer route.",
            "Скройте и снова откройте Freely, чтобы подтвердить подключение для ответов.",
        ),
        Status::Error(error) => match error {
            Failure::Address => tr(
                "Enter a full HTTPS API base address or a loopback HTTP address.",
                "Укажите полный HTTPS-адрес API или локальный адрес HTTP.",
            ),
            Failure::Authentication => tr("Choose how to connect.", "Выберите способ подключения."),
            Failure::Key => tr("Enter the API key for this address.", "Введите ключ API для этого адреса."),
            Failure::Model => tr("Enter an exact model ID.", "Введите точный ID модели."),
            Failure::ModelUnavailable => tr(
                "The catalogue did not include this exact model ID. Reload the models and choose one again.",
                "В каталоге нет этого точного ID. Обновите список и выберите модель снова.",
            ),
            Failure::Catalogue => tr("Could not load the model catalogue.", "Не удалось загрузить каталог моделей."),
            Failure::Verification => tr("Could not verify the exact model on this server.", "Не удалось проверить точную модель на этом сервере."),
            Failure::Vault => tr("Could not access the answer key in Keychain.", "Не удалось получить доступ к ключу в Связке ключей."),
            Failure::Publication => tr("The custom answer settings could not be saved.", "Не удалось сохранить настройки ответов."),
            Failure::Worker => tr("Could not start the connection check.", "Не удалось начать проверку подключения."),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::DesktopSettings;

    #[test]
    fn test_confirmation_is_single_use_and_pins_the_exact_model_and_endpoint() {
        let endpoint =
            CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::None).unwrap();
        let settings =
            CustomAnswerSettings::new(endpoint.clone(), "Vendor/Exact-ID".into()).unwrap();
        let mut panel = CustomAnswers::new(None);
        panel.revision = 10;
        panel.status = Status::Reviewing(Box::new(Review {
            route: PreparedRoute {
                endpoint,
                key: None,
            },
            settings: settings.clone(),
        }));
        assert!(panel.take_review(9).is_none());
        let review = panel.take_review(10).unwrap();
        assert_eq!(review.settings, settings);
        assert_eq!(review.route.endpoint, settings.endpoint);
        assert!(panel.take_review(10).is_none());
    }

    #[test]
    fn hide_waits_for_a_save_receipt_only_after_submission() {
        let endpoint =
            CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::new_api_key())
                .unwrap();
        let settings = CustomAnswerSettings::new(endpoint.clone(), "exact-model".into()).unwrap();
        for staged in [None, Some(endpoint)] {
            let mut panel = CustomAnswers::new(None);
            panel.expected = Some(AnswerRouteSelection::from_settings(
                &DesktopSettings::default(),
            ));
            panel.status = Status::Verifying;
            assert!(!panel.awaiting_save_receipt());
            assert!(panel.begin_save(Some(settings.clone()), staged).is_some());
            assert!(panel.awaiting_save_receipt());
        }
    }

    #[test]
    fn a_closing_save_deletes_its_staged_key_only_on_definite_rejection() {
        let endpoint =
            CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::new_api_key())
                .unwrap();
        let staged = Some(&endpoint);
        let committed = CustomAnswerSettings::new(endpoint.clone(), "exact-model".into()).unwrap();
        for result in [
            Err(ApiAnswerSettingsFailure::Rejected(
                "Panel is closing".into(),
            )),
            Err(ApiAnswerSettingsFailure::SelectionChanged),
        ] {
            assert_eq!(rejected_staged_key(staged, &result), staged);
            assert!(rejected_staged_key(None, &result).is_none());
        }
        for result in [
            Ok(CustomAnswerSettingsUpdate {
                saved: Some(committed.clone()),
                retired_api_answer: None,
                retired_custom_answer: None,
                durability_warning: false,
            }),
            Ok(CustomAnswerSettingsUpdate {
                saved: Some(committed),
                retired_api_answer: None,
                retired_custom_answer: None,
                durability_warning: true,
            }),
            Err(ApiAnswerSettingsFailure::PublicationUnknown(
                "fixture".into(),
            )),
        ] {
            assert!(rejected_staged_key(staged, &result).is_none());
        }
    }
}
