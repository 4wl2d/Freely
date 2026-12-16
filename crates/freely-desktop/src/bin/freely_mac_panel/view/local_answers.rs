use crate::appearance::{
    scaled_length, ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH, PANEL_GAP, PROFILE_ROW_HEIGHT,
};
use crate::native::meeting_accessibility::{Choice, Frame, Target};
use crate::native::NativePanel;
use crate::view::PanelView;
use crate::view::{option, text};
use crate::Message;
use freely_desktop::answer_check::{message as issue_message, Issue};
use freely_llm::{LocalAnswerConfiguration, LocalAnswerConnection, SharedRequestBudget};
use freely_mac_host::protocol::{
    AnswerRouteSelection, LocalAnswerSettingsUpdate, MeetingLanguage, PanelEvent,
};
use freely_storage::{LocalAnswerProfile, LocalAnswerSettings};
use gpui::{div, prelude::*, px, rgb, Context, Div};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

const CATALOG_PAGE_SIZE: usize = 12;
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
}

enum Status {
    Idle,
    Saved,
    AccessDenied,
    Unavailable,
    Reload,
    Loading,
    Verifying,
    Saving,
    DurabilityWarning,
    CredentialRetirementWarning,
    Error(String),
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
    Error(String),
}

pub(crate) struct LocalAnswers {
    pub saved: Option<LocalAnswerSettings>,
    pub open: bool,
    expected: AnswerRouteSelection,
    rejected: bool,
    profile: LocalAnswerProfile,
    catalog: Option<Catalog>,
    selected: Option<usize>,
    page: usize,
    status: Status,
    revision: u64,
    cancel: Option<oneshot::Sender<()>>,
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
            page: 0,
            status: Status::Idle,
            revision: 0,
            cancel: None,
        }
    }

    pub(crate) fn reload(&self, saved: Option<LocalAnswerSettings>) -> Self {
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

    fn reset_catalog(&mut self) {
        self.catalog = None;
        self.selected = None;
        self.page = 0;
    }

    pub fn close(&mut self, panel: &NativePanel) {
        self.open = false;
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
                self.close(panel);
            }
            return None;
        }
        if self.busy() || self.requires_reload() {
            return None;
        }
        if matches!(action, Action::Open) {
            self.expected = expected;
            self.open = true;
            self.reset_catalog();
            self.status = Status::Idle;
            self.profile = self
                .saved
                .as_ref()
                .map_or(LocalAnswerProfile::Ollama, |item| item.profile);
            let endpoint = self
                .saved
                .as_ref()
                .map_or(self.profile.default_endpoint(), |item| &item.endpoint);
            panel.set_local_answer_endpoint(endpoint, language);
            panel.set_local_answer_editable(true);
            panel.show_local_answer_endpoint(true);
            return None;
        }
        if !self.open {
            return None;
        }
        match action {
            Action::FocusEndpoint => panel.focus_local_answer_endpoint(),
            Action::Profile(profile) => {
                if self.profile != profile {
                    self.profile = profile;
                    self.reset_catalog();
                    self.status = Status::Idle;
                    let endpoint = self
                        .saved
                        .as_ref()
                        .filter(|item| item.profile == profile)
                        .map_or(profile.default_endpoint(), |item| &item.endpoint);
                    panel.set_local_answer_endpoint(endpoint, language);
                }
            }
            Action::LoadModels => {
                self.reset_catalog();
                self.start_request(panel.local_answer_endpoint(), None, panel, send);
            }
            Action::SelectModel { revision, index } => {
                if self.revision == revision
                    && index / CATALOG_PAGE_SIZE == self.page
                    && self.catalog.as_ref()?.models.get(index).is_some()
                {
                    self.selected = Some(index);
                    self.status = Status::Idle;
                }
            }
            Action::Page { revision, page } => {
                if self.revision == revision
                    && page
                        < self
                            .catalog
                            .as_ref()?
                            .models
                            .len()
                            .div_ceil(CATALOG_PAGE_SIZE)
                {
                    self.page = page;
                    self.selected = None;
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
                    self.status = Status::Error(
                        text(
                            language,
                            "The address has changed. Load the catalog again.",
                            "Адрес изменился. Загрузите список моделей заново.",
                        )
                        .into(),
                    );
                    return None;
                }
                self.start_request(endpoint, Some(model), panel, send);
            }
            Action::Disconnect(revision) => {
                if self.saved.is_some() && self.revision == revision {
                    self.status = Status::Saving;
                    panel.set_local_answer_editable(false);
                    return Some(PanelEvent::PublishLocalAnswer {
                        expected: Box::new(self.expected.clone()),
                        connection: None,
                    });
                }
            }
            Action::Open | Action::Back => {}
        }
        None
    }

    fn reviewed_model(&self, revision: u64, index: usize) -> Option<&str> {
        if self.revision != revision
            || self.selected != Some(index)
            || index / CATALOG_PAGE_SIZE != self.page
        {
            return None;
        }
        self.catalog.as_ref()?.models.get(index).map(String::as_str)
    }

    fn start_request(
        &mut self,
        endpoint: String,
        model: Option<String>,
        panel: &NativePanel,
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
            Finished::Error("Could not start the connection check.".into()),
            move |answer| Message::LocalAnswerFinished(revision, answer),
        );
        if let Ok(cancel) = worker {
            self.cancel = Some(cancel);
            panel.set_local_answer_editable(false);
        } else {
            self.status = Status::Error("Could not start the connection check.".into());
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
        match finished {
            Finished::Unavailable => self.status = Status::Unavailable,
            Finished::AccessDenied { endpoint, model } => {
                if self.saved.as_ref().is_some_and(|saved| {
                    saved.profile == self.profile
                        && saved.endpoint == endpoint
                        && model.as_ref().is_none_or(|id| id == &saved.model)
                }) {
                    self.rejected = true;
                }
                self.status = Status::AccessDenied;
            }
            Finished::Catalog { endpoint, models } => {
                self.selected = self
                    .saved
                    .as_ref()
                    .filter(|saved| saved.profile == self.profile && saved.endpoint == endpoint)
                    .and_then(|saved| models.iter().position(|id| id == &saved.model));
                self.page = self.selected.unwrap_or(0) / CATALOG_PAGE_SIZE;
                self.catalog = Some(Catalog { endpoint, models });
                self.status = Status::Idle;
            }
            Finished::Verified(settings) => {
                self.status = Status::Saving;
                return Some(PanelEvent::PublishLocalAnswer {
                    expected: Box::new(self.expected.clone()),
                    connection: Some(settings),
                });
            }
            Finished::Error(error) => self.status = Status::Error(error),
        }
        panel.set_local_answer_editable(true);
        None
    }

    pub fn saved(
        &mut self,
        result: Result<LocalAnswerSettingsUpdate, String>,
        panel: &NativePanel,
        retirement_failed: bool,
    ) {
        match result {
            Ok(update) => {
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
                } else if self.saved.is_some() {
                    Status::Saved
                } else {
                    Status::Idle
                };
            }
            Err(error) if error == freely_mac_host::protocol::CONNECTION_SETTINGS_UNCONFIRMED => {
                self.status = Status::Reload;
            }
            Err(error) => self.status = Status::Error(error),
        }
        if self.open {
            panel.set_local_answer_editable(!self.requires_reload());
        }
    }
}

#[test]
fn local_rejection_is_preserved_only_for_the_same_endpoint_and_model() {
    let mut saved = LocalAnswerSettings {
        profile: LocalAnswerProfile::LmStudio,
        endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
        model: "fixture".into(),
    };
    let mut editor = LocalAnswers::new(Some(saved.clone()));
    editor.reject_saved();
    let restored = editor.reload(Some(saved.clone()));
    assert!(restored.rejected());
    assert_ne!(restored.revision, editor.revision);
    saved.endpoint = "http://127.0.0.1:5566".into();
    assert!(!restored.reload(Some(saved)).rejected());
}

#[test]
fn local_server_outage_explains_the_next_action() {
    let message = freely_desktop::answer_check::Issue::from_error(
        &freely_llm::LocalAnswerError::Network.into(),
    )
    .expect("offline recovery instructions");
    assert!(issue_message(message, false).contains("Load models"));
    assert!(issue_message(message, true).contains("Загрузить модели"));
}

#[test]
fn stale_local_verification_does_not_follow_a_different_selection_or_page() {
    let mut editor = LocalAnswers::new(None);
    editor.catalog = Some(Catalog {
        endpoint: LocalAnswerProfile::LmStudio.default_endpoint().into(),
        models: vec!["one".into(), "two".into()],
    });
    editor.selected = Some(1);
    assert_eq!(editor.reviewed_model(0, 1), Some("two"));
    assert_eq!(editor.reviewed_model(0, 0), None);
    assert_eq!(editor.reviewed_model(1, 1), None);
    editor.page = 1;
    assert_eq!(editor.reviewed_model(0, 1), None);
}

#[test]
fn hide_waits_for_local_answer_publication_before_finishing() {
    let mut view = crate::view::tests::active_panel(Default::default());
    view.local_answers.as_mut().unwrap().status = Status::Verifying;
    assert!(!view.awaiting_save_receipt());
    view.local_answers.as_mut().unwrap().status = Status::Saving;
    assert!(view.awaiting_save_receipt());
}

async fn check_connection(
    profile: LocalAnswerProfile,
    endpoint: String,
    model: Option<String>,
) -> Finished {
    let connection = match LocalAnswerConnection::new(profile, &endpoint, None) {
        Ok(connection) => connection,
        Err(error) => return Finished::Error(error.to_string()),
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
            Err(error) => Finished::Error(error.to_string()),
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
        Ok(Err(error)) => Finished::Error(error.to_string()),
        Err(_) => Finished::Unavailable,
    }
}

pub(crate) fn render(
    local: &LocalAnswers,
    language: MeetingLanguage,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let busy = local.busy() || local.requires_reload();
    let control = |id: String, label: String, selected, action| {
        if busy && action != Action::Back {
            option(gpui::SharedString::from(id), label, selected)
        } else {
            crate::view::sharing_control(
                cx,
                accessibility,
                id,
                label,
                selected,
                Choice::LocalAnswer(action),
            )
        }
    };
    let status = match &local.status {
        Status::Unavailable => Some(issue_message(
            Issue::LocalUnavailable,
            language == MeetingLanguage::Russian,
        )),
        Status::Reload => Some(tr(
            "Hide and reopen Freely to reload the saved model.",
            "Скройте и снова откройте Freely для обновления модели.",
        )),
        Status::AccessDenied => Some(issue_message(
            Issue::LocalAuthentication,
            language == MeetingLanguage::Russian,
        )),
        Status::Idle
            if local.rejected()
                && local
                    .saved
                    .as_ref()
                    .is_some_and(|saved| saved.profile == local.profile) =>
        {
            Some(issue_message(
                Issue::LocalAuthentication,
                language == MeetingLanguage::Russian,
            ))
        }
        Status::Idle => None,
        Status::Saved => Some(tr(
            "Test passed. The selected model is saved.",
            "Проверка пройдена. Выбранная модель сохранена.",
        )),
        Status::Loading => Some(tr("Loading models…", "Загружаем список моделей…")),
        Status::Verifying => Some(tr(
            "Sending a short test prompt…",
            "Отправляем короткий тестовый запрос…",
        )),
        Status::Saving => Some(tr("Saving settings…", "Сохраняем настройки…")),
        Status::DurabilityWarning => Some(tr(
            "The save is unconfirmed. Hide and reopen Freely to reload the selected model.",
            "Сохранение не подтверждено. Скройте и снова откройте Freely, чтобы проверить выбор.",
        )),
        Status::CredentialRetirementWarning => Some(tr(
            "The local model was saved. The unused API key could not be removed from Keychain.",
            "Локальная модель сохранена. Не удалось удалить отключённый ключ API из Связки ключей.",
        )),
        Status::Error(error) => Some(error.as_str()),
    };
    let mut models = div()
        .id("local-answer-catalog")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_1()
        .overflow_y_scroll();
    if let Some(catalog) = &local.catalog {
        let start = local.page * CATALOG_PAGE_SIZE;
        let end = (start + CATALOG_PAGE_SIZE).min(catalog.models.len());
        if let Some(ids) = catalog.models.get(start..end) {
            models = models.children(ids.iter().enumerate().map(|(index, id)| {
                let index = start + index;
                control(
                    format!("local-model-{index}"),
                    id.clone(),
                    local.selected == Some(index),
                    Action::SelectModel {
                        revision: local.revision,
                        index,
                    },
                )
            }));
        }
        if catalog.models.is_empty() {
            models = models.child(tr(
                "The server has no available models.",
                "На сервере нет доступных моделей.",
            ));
        }
    }
    let model_count = local
        .catalog
        .as_ref()
        .map_or(0, |catalog| catalog.models.len());
    let has_next_page = (local.page + 1) * CATALOG_PAGE_SIZE < model_count;
    let guidance = match local.profile {
        LocalAnswerProfile::LmStudio => tr(
            "LM Studio can route requests through LM Link. Check its routing for offline use.",
            "LM Studio может использовать LM Link. Для работы без сети проверьте его настройки.",
        ),
        LocalAnswerProfile::Ollama => tr(
            "Ollama cloud features must be disabled.",
            "Отключите облачные функции Ollama.",
        ),
        LocalAnswerProfile::LlamaServer => tr(
            "Offline use depends on how the local server runs the model.",
            "Работа без сети зависит от настроек модели на локальном сервере.",
        ),
    };
    let disclosure = format!(
        "{} {}",
        guidance,
        tr(
            "Verification sends a short sample prompt.",
            "При проверке отправляется короткий тестовый запрос.",
        )
    );
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(PANEL_GAP))
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
        .child(
            div()
                .flex()
                .flex_none()
                .h(scaled_length(PROFILE_ROW_HEIGHT))
                .items_center()
                .gap_2()
                .children(PROFILES.into_iter().enumerate().map(|(index, profile)| {
                    control(
                        format!("local-profile-{index}"),
                        profile_name(profile).into(),
                        local.profile == profile,
                        Action::Profile(profile),
                    )
                })),
        )
        .child(
            div()
                .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .child(
                    control(
                        "local-address".into(),
                        tr("Server address", "Адрес сервера").into(),
                        false,
                        Action::FocusEndpoint,
                    )
                    .w(scaled_length(ENDPOINT_LABEL_WIDTH - 8.0)),
                ),
        )
        .child(
            crate::view::sharing_text(
                accessibility,
                Target::LocalAnswerDisclosure,
                profile_name(local.profile),
                disclosure,
            )
            .text_sm()
            .text_color(rgb(crate::appearance::colors().muted)),
        )
        .when_some(local.saved.as_ref(), |body, saved| {
            body.child(
                crate::view::sharing_text(
                    accessibility,
                    Target::LocalAnswerSaved,
                    tr("Saved local model", "Сохранённая локальная модель"),
                    format!(
                        "{} · {} · {}",
                        tr("Saved", "Сохранено"),
                        profile_name(saved.profile),
                        saved.model,
                    ),
                )
                .text_sm(),
            )
        })
        .when_some(status, |body, status| {
            body.child(
                div()
                    .text_sm()
                    .text_color(rgb(crate::appearance::colors().muted))
                    .child(status.to_owned())
                    .when_some(accessibility, |element, frame| {
                        element.relative().child(frame.marker(
                            Target::LocalAnswerStatus,
                            tr("Connection test", "Проверка подключения").into(),
                            Some(status.to_owned()),
                        ))
                    }),
            )
        })
        .child(models)
        .when(model_count > CATALOG_PAGE_SIZE, |body| {
            body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(local.page > 0, |row| {
                        row.child(control(
                            "local-previous".into(),
                            tr("Previous", "Назад").into(),
                            false,
                            Action::Page {
                                revision: local.revision,
                                page: local.page - 1,
                            },
                        ))
                    })
                    .child(format!(
                        "{} / {}",
                        local.page + 1,
                        model_count.div_ceil(CATALOG_PAGE_SIZE)
                    ))
                    .when(has_next_page, |row| {
                        row.child(control(
                            "local-next".into(),
                            tr("Next", "Далее").into(),
                            false,
                            Action::Page {
                                revision: local.revision,
                                page: local.page + 1,
                            },
                        ))
                    }),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .flex_none()
                .when(!local.awaiting_save_receipt(), |row| {
                    row.child(control(
                        "local-back".into(),
                        tr("Back", "Назад").into(),
                        false,
                        Action::Back,
                    ))
                })
                .when(!busy, |row| {
                    row.child(control(
                        "local-load".into(),
                        tr("Load models", "Загрузить модели").into(),
                        local.catalog.is_none(),
                        Action::LoadModels,
                    ))
                })
                .when(!busy && local.saved.is_some(), |row| {
                    row.child(control(
                        "local-disconnect".into(),
                        tr("Disconnect", "Отключить").into(),
                        false,
                        Action::Disconnect(local.revision),
                    ))
                })
                .child(div().flex_1())
                .when_some(local.selected.filter(|_| !busy), |row, index| {
                    row.child(control(
                        "local-verify".into(),
                        tr("Verify and use", "Проверить и выбрать").into(),
                        true,
                        Action::Verify {
                            revision: local.revision,
                            index,
                        },
                    ))
                }),
        )
}

pub(crate) fn profile_name(profile: LocalAnswerProfile) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => "Ollama",
        LocalAnswerProfile::LmStudio => "LM Studio",
        LocalAnswerProfile::LlamaServer => "llama-server",
    }
}
