use crate::appearance::{scaled_length, PANEL_GAP};
use crate::local_answers::{ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PROFILE_ROW_HEIGHT};
use crate::native::meeting_accessibility::{Frame, Target};
use crate::native::NativePanel;
use crate::preparation::{option, text};
use crate::view::PanelView;
use crate::Message;
use freely_llm::macos_keychain::{KeychainCredentialStore, KeychainInteraction};
use freely_llm::{
    desktop_api_keychain, CredentialStoring, DesktopApiAnswerConnection, InMemoryCredentialStore,
};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate, MeetingLanguage, PanelEvent,
};
use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, DesktopSettingsStore, GrokBuildAnswerSettings,
};
use gpui::{div, prelude::*, px, rgb, Context, Div, KeyDownEvent};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

const PAGE_SIZE: usize = 10;

#[derive(Clone, Copy)]
pub(super) enum Action {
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
pub(super) enum Failure {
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

pub(super) enum Finished {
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

pub(super) struct ApiAnswers {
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
        let (cancel, cancelled) = oneshot::channel();
        self.status = match check {
            ConnectionCheck::Catalog => Status::Loading,
            ConnectionCheck::Text(_) => Status::Testing,
            ConnectionCheck::Image => Status::TestingImage,
        };
        let worker = std::thread::Builder::new()
            .name("freely-api-answer-setup".into())
            .spawn(move || {
                let finished = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(async move {
                        tokio::select! {
                            biased;
                            _ = cancelled => None,
                            result = check_connection(provider, credentials, check) => Some(result),
                        }
                    }),
                    Err(_) => Some(Finished::Error(Failure::Worker)),
                };
                if let Some(finished) = finished {
                    let _ = send.send(Message::ApiAnswerFinished(revision, finished));
                }
            });
        if worker.is_ok() {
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
                    self.saved.as_ref().is_none_or(|saved| {
                        saved.credential_id != retired.credential_id
                            || saved.provider != retired.provider
                    })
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
        self.refresh_field(panel, language);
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

// The panel may receive a save acknowledgement after another writer has
// reselected an earlier key. Keep the lock until the scoped deletion finishes.
pub(crate) fn with_current_routes(f: impl FnOnce(freely_storage::DesktopSettings) -> bool) -> bool {
    let Ok(directory) = DesktopSettingsStore::default_directory() else {
        return false;
    };
    let store = DesktopSettingsStore::new(directory);
    let Ok(_writer) = store.open_writer() else {
        return false;
    };
    store.read_existing().is_ok_and(f)
}

fn retirement_status(retired: Option<&ApiAnswerSettings>, warning: bool) -> Status {
    if warning {
        Status::DurabilityWarning
    } else if retired.is_some_and(|prior| {
        !with_current_routes(|settings| {
            settings.api_answer.is_some_and(|active| {
                active.provider == prior.provider && active.credential_id == prior.credential_id
            }) || retire(prior)
        })
    }) {
        Status::RetirementWarning
    } else {
        Status::Idle
    }
}

fn vault(settings: &ApiAnswerSettings) -> Result<KeychainCredentialStore, Failure> {
    static UI: OnceLock<Arc<KeychainInteraction>> = OnceLock::new();
    let interaction = UI.get_or_init(Arc::default).clone();
    // The separate panel process owns this policy. A pending Keychain operation cannot show a prompt during Hide.
    if interaction.set_suppressed(true).unwrap_or(false) {
        Ok(desktop_api_keychain(settings).with_interaction(interaction))
    } else {
        Err(Failure::Vault)
    }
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
        let committed = DesktopSettingsStore::default_directory()
            .and_then(|directory| DesktopSettingsStore::new(directory).read_existing());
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

pub(super) fn render(
    api: &ApiAnswers,
    language: MeetingLanguage,
    accessibility: Option<&Frame>,
    cx: &mut Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let action = |action| {
        cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::ApiAnswer(action));
        })
    };
    let probe = api.image_probe_target(api.revision);
    let disclosure = tr(
        "The image test sends a synthetic picture to the saved model and uses API billing.",
        "Проверка отправляет тестовое изображение в сохранённую модель и оплачивается по тарифу API.",
    );
    let accessible_text = |target, label: &'static str, value: String| {
        div()
            .text_sm()
            .child(value.clone())
            .when_some(accessibility, |row, frame| {
                row.relative()
                    .child(frame.marker(target, label.into(), Some(value)))
            })
    };
    let mut choices = div()
        .flex()
        .flex_none()
        .gap_2()
        .h(scaled_length(PROFILE_ROW_HEIGHT));
    if !matches!(api.status, Status::Saving(_)) {
        choices = choices.child(
            option("api-answer-back", tr("Back", "Назад"), false).on_click(action(Action::Back)),
        );
    }
    choices = choices.child(
        div()
            .id("api-answer-providers")
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_2()
            .children(ApiAnswerProvider::ALL.into_iter().map(|provider| {
                let item = option(provider.label(), provider.label(), api.provider == provider)
                    .flex_none();
                if api.busy() || api.requires_reload() {
                    item
                } else {
                    item.on_click(action(Action::Provider(provider)))
                }
            })),
    );
    let key_row = div()
        .flex()
        .flex_none()
        .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
        .items_center()
        .child(
            option("focus-api-key", tr("API key", "Ключ API"), false)
                .w(scaled_length(ENDPOINT_LABEL_WIDTH))
                .on_click(action(Action::FocusKey)),
        );
    let mut body = div()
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
        .child(choices)
        .when(
            api.models.is_empty() && !api.busy() && !api.requires_reload(),
            |body| body.child(key_row),
        )
        .child(div().text_sm().child(tr(
            "Freely sends the text needed for your answer to the selected provider. The provider bills API use.",
            "Freely отправляет выбранному поставщику текст, нужный для ответа. Использование API оплачивается у этого поставщика.",
        )))
        .when_some(api.saved.as_ref(), |body, saved| {
            let description = format!(
                "{} · {} · {}",
                tr("Saved", "Сохранено"),
                saved.provider.label(),
                saved.model
            );
            body.child(accessible_text(
                Target::ApiSavedModel,
                tr("Saved API model", "Сохранённая модель API"),
                description,
            )).when(
                saved.image_input_verified(),
                |body| {
                    body.child(accessible_text(
                        Target::ApiImageStatus,
                        tr("Image input", "Приём изображений"),
                        tr("Image input verified", "Приём изображений проверен").into(),
                    ))
                },
            )
        })
        .when(probe.is_some(), |body| {
            body.child(div().text_sm().child(disclosure))
        });
    if let Some(status) = status_text(&api.status, language) {
        body = body.child(
            accessible_text(
                Target::ApiProbeStatus,
                tr("Connection test", "Проверка подключения"),
                status.into(),
            )
            .text_color(rgb(crate::appearance::colors().muted)),
        );
    }
    if !api.models.is_empty() {
        let start = api.page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(api.models.len());
        body = body.child(
            div()
                .id("api-answer-models")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_1()
                .children(
                    api.models[start..end]
                        .iter()
                        .enumerate()
                        .map(|(offset, model)| {
                            let index = start + offset;
                            let expected_id = model.clone();
                            let item = option(
                                ("api-answer-model", index),
                                model.clone(),
                                api.selected == Some(index),
                            );
                            if api.busy() {
                                item
                            } else {
                                item.on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(api) = view.api_answers.as_mut().filter(|api| {
                                        !api.busy() && api.models.get(index) == Some(&expected_id)
                                    }) {
                                        api.selected = Some(index);
                                        cx.notify();
                                    }
                                }))
                            }
                        }),
                ),
        );
    }
    if api.busy() || api.requires_reload() {
        return body;
    }
    let mut controls = div().flex().flex_wrap().flex_none().gap_2();
    if api.models.is_empty() {
        controls = controls.child(
            option(
                "api-answer-load",
                tr("Load models", "Загрузить модели"),
                true,
            )
            .on_click(action(Action::LoadModels)),
        );
    } else {
        controls = controls.child(
            option(
                "api-answer-reset",
                tr("Use another key", "Использовать другой ключ"),
                false,
            )
            .on_click(action(Action::UseAnotherKey)),
        );
        if api.page > 0 {
            controls = controls.child(page_control(
                false,
                tr("Previous models", "Предыдущие модели"),
                cx,
            ));
        }
        if (api.page + 1) * PAGE_SIZE < api.models.len() {
            controls = controls.child(page_control(
                true,
                tr("Next models", "Следующие модели"),
                cx,
            ));
        }
        if api.selected.is_some() {
            controls = controls.child(
                option(
                    "api-answer-verify",
                    tr("Send test and save", "Отправить тест и сохранить"),
                    true,
                )
                .on_click(action(Action::Verify)),
            );
        }
    }
    if api.saved.is_some() {
        controls = controls.child(
            option(
                "api-answer-disconnect",
                tr("Disconnect", "Отключить"),
                false,
            )
            .on_click(action(Action::Disconnect)),
        );
    }
    if let Some(saved) = probe {
        let label = tr("Test image input", "Проверить приём изображений");
        controls = controls.child(
            option("api-answer-verify-image", label, false)
                .when_some(accessibility, |button, frame| {
                    let name = format!(
                        "{label} · {} · {}. {disclosure}",
                        saved.provider.label(),
                        saved.model
                    );
                    button
                        .relative()
                        .child(frame.image_probe_marker(name, api.revision))
                })
                .on_click(action(Action::VerifyImage(api.revision))),
        );
    }
    body.child(controls)
}

fn page_control(next: bool, label: &'static str, cx: &Context<PanelView>) -> impl IntoElement {
    let id = if next {
        "api-answer-next"
    } else {
        "api-answer-prev"
    };
    option(id, label, false).on_click(cx.listener(move |view, _, _, cx| {
        if let Some(api) = view.api_answers.as_mut().filter(|api| !api.busy()) {
            if next && (api.page + 1) * PAGE_SIZE < api.models.len() {
                api.page += 1;
            } else if !next {
                api.page = api.page.saturating_sub(1);
            }
            cx.notify();
        }
    }))
}

fn status_text(status: &Status, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |en, ru| text(language, en, ru);
    Some(match status {
        Status::Idle => return None,
        Status::Loading => tr("Loading models…", "Загружаем список моделей…"),
        Status::Testing => tr(
            "Sending a short test prompt…",
            "Отправляем короткий тестовый запрос…",
        ),
        Status::TestingImage => tr(
            "Testing image input with a synthetic picture…",
            "Проверяем приём изображений с помощью тестовой картинки…",
        ),
        Status::Saving(_) => tr("Saving settings…", "Сохраняем настройки…"),
        Status::DurabilityWarning => tr(
            "The selection changed. Disk confirmation was unavailable.",
            "Выбор применён. Диск не подтвердил запись настроек.",
        ),
        Status::RetirementWarning => tr(
            "The unused credential could not be removed from Keychain.",
            "Не удалось удалить отключённый ключ из Связки ключей.",
        ),
        Status::Error(Failure::Key) => {
            tr("Enter a valid API key.", "Введите действительный ключ API.")
        }
        Status::Error(Failure::Catalog) => tr(
            "No model list was returned. Check the API key and connection.",
            "Список моделей недоступен. Проверьте ключ API и подключение.",
        ),
        Status::Error(Failure::Verification) => tr(
            "The test request failed. Check model access and API billing.",
            "Тестовый запрос не прошёл. Проверьте доступ к модели и оплату API.",
        ),
        Status::Error(Failure::PendingKey) => tr(
            "Clear the new key to test the saved connection, or load models and save the new key first.",
            "Очистите поле ключа для проверки сохранённого подключения или загрузите модели и сохраните новый ключ.",
        ),
        Status::Error(Failure::ImageVerification) => tr(
            "The saved model did not pass the image test.",
            "Сохранённая модель не прошла проверку изображений.",
        ),
        Status::Error(Failure::Vault) => tr(
            "The credential could not be accessed. Unlock Keychain and retry.",
            "Не удалось использовать ключ. Разблокируйте Связку ключей и повторите попытку.",
        ),
        Status::Error(Failure::Publication) => tr(
            "Settings could not be saved. Check local storage and retry.",
            "Не удалось сохранить настройки. Проверьте локальное хранилище и повторите попытку.",
        ),
        Status::Error(Failure::PublicationCleanupFailed) => tr(
            "Settings could not be saved. An unused credential remains in Keychain.",
            "Не удалось сохранить настройки. В Связке ключей остался неиспользуемый ключ.",
        ),
        Status::Error(Failure::PublicationUnknown) => tr(
            "Hide and reopen Freely to confirm the saved answer connection.",
            "Скройте и снова откройте Freely, чтобы подтвердить сохранённое подключение.",
        ),
        Status::Error(Failure::Worker) => tr(
            "The connection test could not start. Retry.",
            "Не удалось запустить проверку подключения. Повторите попытку.",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::CredentialStoreError;

    struct UnusedVault;

    impl CredentialStoring for UnusedVault {
        fn load(&self) -> Result<Option<String>, CredentialStoreError> {
            panic!("Publishing reused metadata must not load a key")
        }

        fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
            panic!("Publishing reused metadata must not write a key")
        }

        fn delete(&self) -> Result<(), CredentialStoreError> {
            panic!("Publishing reused metadata must not remove a key")
        }
    }

    #[test]
    fn image_test_follows_the_saved_responses_route_and_stops_after_verification() {
        for provider in [ApiAnswerProvider::OpenAi, ApiAnswerProvider::Xai] {
            let saved = ApiAnswerSettings::new(provider, "exact-model".into());
            let mut api = ApiAnswers::new(Some(saved.clone()));
            let revision = api.revision;
            assert_eq!(api.image_probe_target(revision), Some(&saved));
            api.provider = ApiAnswerProvider::Anthropic;
            assert!(api.image_probe_target(revision).is_none());
            api.provider = provider;
            api.models.push("new-model".into());
            assert!(api.image_probe_target(revision).is_none());
            api.reset_draft();
            assert!(api.image_probe_target(revision).is_none());
            assert_eq!(api.image_probe_target(api.revision), Some(&saved));
            assert!(api
                .saved
                .as_mut()
                .unwrap()
                .record_image_input_verification());
            assert!(api.image_probe_target(api.revision).is_none());
        }
    }

    #[test]
    fn verified_reuse_emits_metadata_without_a_staged_credential() {
        let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "old-fixture".into());
        let mut api = ApiAnswers::new(Some(saved.clone()));
        let draft = DraftCredential::Saved(saved.clone(), Arc::new(UnusedVault));
        let event = api.select_verified_model(draft, "new-fixture".into());
        assert!(
            matches!(event, Some(PanelEvent::ReuseApiAnswerSettings(updated))
            if updated.credential_id == saved.credential_id && updated.provider == saved.provider
                && updated.model == "new-fixture")
        );
        assert!(matches!(api.status, Status::Saving(None)));
        assert_eq!(api.saved, Some(saved));
    }

    #[test]
    fn blank_field_does_not_cross_provider_or_treat_whitespace_as_empty() {
        let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "old-fixture".into());
        let mut api = ApiAnswers::new(Some(saved));
        assert!(matches!(api.draft_for_key(" \t"), Err(Failure::Key)));
        api.provider = ApiAnswerProvider::Anthropic;
        assert!(matches!(api.draft_for_key(""), Err(Failure::Key)));
    }
}
