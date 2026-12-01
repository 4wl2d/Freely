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
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
use gpui::{div, prelude::*, px, rgb, Context, Div, KeyDownEvent};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

const PAGE_SIZE: usize = 10;
const PROVIDERS: [ApiAnswerProvider; 4] = [
    ApiAnswerProvider::OpenAi,
    ApiAnswerProvider::Anthropic,
    ApiAnswerProvider::Gemini,
    ApiAnswerProvider::Xai,
];

#[derive(Clone, Copy)]
pub(super) enum Action {
    Open,
    Back,
    Provider(ApiAnswerProvider),
    FocusKey,
    LoadModels,
    UseAnotherKey,
    Verify,
    Disconnect,
}

#[derive(Clone, Copy)]
pub(super) enum Failure {
    Key,
    Catalog,
    Verification,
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
    Saving(Option<ApiAnswerSettings>),
    DurabilityWarning,
    RetirementWarning,
    Error(Failure),
}

pub(super) enum Finished {
    Catalog(Vec<String>),
    Verified(ApiAnswerSettings),
    Error(Failure),
}

pub(super) struct ApiAnswers {
    pub saved: Option<ApiAnswerSettings>,
    pub open: bool,
    provider: ApiAnswerProvider,
    credentials: Option<Arc<InMemoryCredentialStore>>,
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
            Status::Loading | Status::Testing | Status::Saving(_)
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
        panel.label_api_key(text(language, "API key", "Ключ API"));
        panel.show_api_key(
            self.open && !self.busy() && !self.requires_reload() && self.models.is_empty(),
        );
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
                let credentials = Arc::new(InMemoryCredentialStore::default());
                if credentials.save(&key).is_ok() {
                    self.credentials = Some(credentials.clone());
                    self.request(credentials, None, send);
                } else {
                    self.status = Status::Error(Failure::Key);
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
                    self.request(credentials, Some(model), send);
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
        credentials: Arc<InMemoryCredentialStore>,
        model: Option<String>,
        send: UnboundedSender<Message>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let provider = self.provider;
        let (cancel, cancelled) = oneshot::channel();
        self.status = if model.is_some() {
            Status::Testing
        } else {
            Status::Loading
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
                            result = check_connection(provider, credentials, model) => Some(result),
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
            Finished::Verified(settings) => {
                // Verification can outlive a canceled draft, so it never writes Keychain.
                let key = self
                    .credentials
                    .as_ref()
                    .and_then(|credentials| credentials.load().ok().flatten());
                let staged = key.is_some_and(|key| {
                    vault(&settings).is_ok_and(|vault| vault.save(&key).is_ok())
                });
                self.reset_draft();
                if staged {
                    self.status = Status::Saving(Some(settings.clone()));
                    self.refresh_field(panel, language);
                    return Some(PanelEvent::SetApiAnswerSettings(Some(settings)));
                }
                let _ = retire(&settings);
                self.status = Status::Error(Failure::Vault);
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
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_)) => {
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
}

fn retirement_status(retired: Option<&ApiAnswerSettings>, warning: bool) -> Status {
    if warning {
        Status::DurabilityWarning
    } else if retired.is_some_and(|settings| !retire(settings)) {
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
    credentials: Arc<InMemoryCredentialStore>,
    model: Option<String>,
) -> Finished {
    let connection = DesktopApiAnswerConnection::new(provider, credentials.clone());
    let Some(model) = model else {
        return match tokio::time::timeout(Duration::from_secs(30), connection.models()).await {
            Ok(Ok(mut models)) => {
                let Some(key) = credentials.load().ok().flatten() else {
                    return Finished::Error(Failure::Key);
                };
                models.retain(|model| !model.contains(key.as_str()));
                Finished::Catalog(models)
            }
            _ => Finished::Error(Failure::Catalog),
        };
    };
    if !matches!(
        tokio::time::timeout(Duration::from_secs(30), connection.verify(&model)).await,
        Ok(Ok(()))
    ) {
        return Finished::Error(Failure::Verification);
    }
    Finished::Verified(ApiAnswerSettings::new(provider, model))
}

pub(super) fn render(
    api: &ApiAnswers,
    language: MeetingLanguage,
    cx: &mut Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let action = |action| {
        cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::ApiAnswer(action));
        })
    };
    let mut choices = div().flex().flex_none().gap_2().h(px(28.0));
    if !matches!(api.status, Status::Saving(_)) {
        choices = choices.child(
            option("api-answer-back", tr("Back", "Назад"), false).on_click(action(Action::Back)),
        );
    }
    choices = choices.children(PROVIDERS.into_iter().map(|provider| {
        let item = option(provider.label(), provider.label(), api.provider == provider);
        if api.busy() || api.requires_reload() {
            item
        } else {
            item.on_click(action(Action::Provider(provider)))
        }
    }));
    let key_row = div().flex().flex_none().h(px(30.0)).items_center().child(
        option("focus-api-key", tr("API key", "Ключ API"), false)
            .w(px(142.0))
            .on_click(action(Action::FocusKey)),
    );
    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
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
            body.child(div().text_sm().child(format!(
                "{} · {} · {}",
                tr("Saved", "Сохранено"),
                saved.provider.label(),
                saved.model
            )))
        });
    if let Some(status) = status_text(&api.status, language) {
        body = body.child(div().text_sm().text_color(rgb(0xb9c5dc)).child(status));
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
        Status::Error(Failure::Vault) => tr(
            "The credential could not be saved. Unlock Keychain and retry.",
            "Не удалось сохранить ключ. Разблокируйте Связку ключей и повторите попытку.",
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
            "The save could not be confirmed. Hide and reopen Freely to refresh settings.",
            "Запись не подтверждена. Скройте и снова откройте Freely, чтобы обновить настройки.",
        ),
        Status::Error(Failure::Worker) => tr(
            "The connection test could not start. Retry.",
            "Не удалось запустить проверку подключения. Повторите попытку.",
        ),
    })
}
