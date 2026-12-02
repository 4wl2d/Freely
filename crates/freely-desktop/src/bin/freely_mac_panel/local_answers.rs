use crate::appearance::{scaled_length, PANEL_GAP};
use crate::native::NativePanel;
use crate::preparation::{option, text};
use crate::view::PanelView;
use crate::Message;
use freely_llm::{LocalAnswerConfiguration, LocalAnswerConnection, SharedRequestBudget};
use freely_mac_host::protocol::{LocalAnswerSettingsUpdate, MeetingLanguage, PanelEvent};
use freely_storage::{LocalAnswerProfile, LocalAnswerSettings};
use gpui::{div, prelude::*, px, rgb, Context, Div, KeyDownEvent};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

pub(super) const ENDPOINT_FIELD_HEIGHT: f32 = 30.0;
pub(super) const ENDPOINT_LABEL_WIDTH: f32 = 142.0;
pub(super) const PROFILE_ROW_HEIGHT: f32 = 28.0;
const CATALOG_PAGE_SIZE: usize = 12;
const PROFILES: [LocalAnswerProfile; 3] = [
    LocalAnswerProfile::Ollama,
    LocalAnswerProfile::LmStudio,
    LocalAnswerProfile::LlamaServer,
];

#[derive(Clone, Copy)]
pub(super) enum Action {
    Open,
    Back,
    Profile(LocalAnswerProfile),
    FocusEndpoint,
    LoadModels,
    Verify,
    Disconnect,
}

enum Status {
    Idle,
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

pub(super) enum Finished {
    Catalog {
        endpoint: String,
        models: Vec<String>,
    },
    Verified(LocalAnswerSettings),
    Error(String),
}

pub(super) struct LocalAnswers {
    pub saved: Option<LocalAnswerSettings>,
    pub open: bool,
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
        self.revision += 1;
        if !matches!(self.status, Status::Saving) {
            self.status = Status::Idle;
        }
    }

    pub fn action(
        &mut self,
        action: Action,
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
        if self.busy() {
            return None;
        }
        if matches!(action, Action::Open) {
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
            Action::Verify => {
                let Some(model) = self
                    .catalog
                    .as_ref()
                    .and_then(|catalog| self.selected.and_then(|index| catalog.models.get(index)))
                    .cloned()
                else {
                    return None;
                };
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
            Action::Disconnect => {
                if self.saved.is_some() {
                    self.status = Status::Saving;
                    panel.set_local_answer_editable(false);
                    return Some(PanelEvent::SetLocalAnswerSettings(None));
                }
            }
            Action::Open | Action::Back => {}
        }
        None
    }

    fn start_request(
        &mut self,
        endpoint: String,
        model: Option<String>,
        panel: &NativePanel,
        send: UnboundedSender<Message>,
    ) {
        let profile = self.profile;
        self.revision += 1;
        let revision = self.revision;
        let (cancel, cancelled) = oneshot::channel();
        self.status = if model.is_some() {
            Status::Verifying
        } else {
            Status::Loading
        };
        let worker = std::thread::Builder::new()
            .name("freely-local-answer-check".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let finished = match runtime {
                    Ok(runtime) => runtime.block_on(async move {
                        tokio::select! {
                            biased;
                            _ = cancelled => None,
                            result = check_connection(profile, endpoint, model) => Some(result),
                        }
                    }),
                    Err(_) => Some(Finished::Error(
                        "Could not start the connection check.".into(),
                    )),
                };
                if let Some(finished) = finished {
                    let _ = send.send(Message::LocalAnswerFinished(revision, finished));
                }
            });
        if worker.is_ok() {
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
                return Some(PanelEvent::SetLocalAnswerSettings(Some(settings)));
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
                self.status = if update.durability_warning {
                    Status::DurabilityWarning
                } else if retirement_failed {
                    Status::CredentialRetirementWarning
                } else {
                    Status::Idle
                };
            }
            Err(error) => self.status = Status::Error(error),
        }
        panel.set_local_answer_editable(true);
    }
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
        Ok(Err(error)) => Finished::Error(error.to_string()),
        Err(_) => Finished::Error("The test request timed out. Check the server and retry.".into()),
    }
}

pub(super) fn render(
    local: &LocalAnswers,
    language: MeetingLanguage,
    cx: &mut Context<PanelView>,
) -> Div {
    let tr = |en, ru| text(language, en, ru);
    let busy = local.busy();
    let message = |action| {
        cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::LocalAnswer(action));
        })
    };
    let status = match &local.status {
        Status::Idle => None,
        Status::Loading => Some(tr("Loading models…", "Загружаем список моделей…")),
        Status::Verifying => Some(tr(
            "Sending a short test prompt…",
            "Отправляем короткий тестовый запрос…",
        )),
        Status::Saving => Some(tr("Saving settings…", "Сохраняем настройки…")),
        Status::DurabilityWarning => Some(tr(
            "The selection changed, but the disk could not confirm the save.",
            "Выбор применён. Диск не подтвердил запись настроек.",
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
                let expected_id = id.clone();
                option(
                    ("local-answer-model", index),
                    id.clone(),
                    local.selected == Some(index),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(local) = view.local_answers.as_mut().filter(|local| {
                        !local.busy()
                            && local
                                .catalog
                                .as_ref()
                                .and_then(|catalog| catalog.models.get(index))
                                == Some(&expected_id)
                    }) {
                        local.selected = Some(index);
                        cx.notify();
                    }
                }))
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
    div().flex().flex_col().flex_1().min_h_0().gap(px(PANEL_GAP)).tab_group()
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "tab" && !key.modifiers.platform && !key.modifiers.alt && !key.modifiers.control {
                if key.modifiers.shift { window.focus_prev(); } else { window.focus_next(); }
                cx.stop_propagation();
            }
        })
        .child(div().flex().flex_none().h(scaled_length(PROFILE_ROW_HEIGHT)).items_center().gap_2()
            .children(PROFILES.into_iter().enumerate().map(|(index, profile)| {
                option(("local-answer-profile", index), profile_name(profile), local.profile == profile)
                    .on_click(message(Action::Profile(profile)))
            })))
        .child(
            div()
                .h(scaled_length(ENDPOINT_FIELD_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .child(
                    option("local-answer-address", tr("Server address", "Адрес сервера"), false)
                        .w(scaled_length(ENDPOINT_LABEL_WIDTH - 8.0))
                        .on_click(message(Action::FocusEndpoint)),
                ),
        )
        .child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(match local.profile {
            LocalAnswerProfile::LmStudio => tr(
                "Freely connects to the local server. LM Studio may use LM Link. Check its routing for offline use.",
                "Freely подключается к локальному серверу. LM Studio может использовать LM Link. Для работы без сети проверьте его настройки.",
            ),
            LocalAnswerProfile::Ollama => tr(
                "Ollama cloud features must be disabled.",
                "Отключите облачные функции Ollama.",
            ),
            LocalAnswerProfile::LlamaServer => tr(
                "Freely connects to the local server. Offline use depends on how its model is configured.",
                "Freely подключается к локальному серверу. Работа без сети зависит от настроек его модели.",
            ),
        }))
        .child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(tr(
            "Verification sends a short sample prompt.",
            "При проверке отправляется короткий тестовый запрос.",
        )))
        .when_some(local.saved.as_ref(), |body, saved| {
            body.child(div().text_sm().child(format!(
                "{} · {} · {}",
                tr("Selected", "Выбрано"),
                profile_name(saved.profile),
                saved.model,
            )))
        })
        .when_some(status, |body, status| {
            body.child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(status.to_owned()))
        })
        .child(models)
        .when(model_count > CATALOG_PAGE_SIZE, |body| {
            body.child(div().flex().items_center().gap_2()
                .when(local.page > 0, |row| {
                    row.child(option("catalog-prev", tr("Previous", "Назад"), false).on_click(
                        cx.listener(|view, _, _, cx| {
                            if let Some(local) = &mut view.local_answers {
                                local.page = local.page.saturating_sub(1);
                                cx.notify();
                            }
                        }),
                    ))
                })
                .child(format!("{} / {}", local.page + 1, model_count.div_ceil(CATALOG_PAGE_SIZE)))
                .when(has_next_page, |row| {
                    row.child(option("catalog-next", tr("Next", "Далее"), false).on_click(
                        cx.listener(|view, _, _, cx| {
                            if let Some(local) = view.local_answers.as_mut().filter(|local| {
                                local.catalog.as_ref().is_some_and(|catalog| {
                                    (local.page + 1) * CATALOG_PAGE_SIZE < catalog.models.len()
                                })
                            }) {
                                local.page += 1;
                                cx.notify();
                            }
                        }),
                    ))
                }))
        })
        .child(div().flex().gap_2().items_center().flex_none()
            .child(option("local-answer-back", tr("Meeting setup", "К подготовке"), false).on_click(message(Action::Back)))
            .when(!busy, |row| row.child(option("local-answer-load", tr("Load models", "Загрузить модели"), false).on_click(message(Action::LoadModels))))
            .when(!busy && local.saved.is_some(), |row| row.child(option("local-answer-disconnect", tr("Disconnect", "Отключить"), false).on_click(message(Action::Disconnect))))
            .child(div().flex_1())
            .when(!busy && local.selected.is_some(), |row| row.child(option("local-answer-verify", tr("Verify and use", "Проверить и выбрать"), true).on_click(message(Action::Verify)))))
}

pub(super) fn profile_name(profile: LocalAnswerProfile) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => "Ollama",
        LocalAnswerProfile::LmStudio => "LM Studio",
        LocalAnswerProfile::LlamaServer => "llama-server",
    }
}
