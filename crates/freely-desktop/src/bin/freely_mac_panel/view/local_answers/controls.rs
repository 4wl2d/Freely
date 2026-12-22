//! The pages of the local AI editor: the server app, its address, the model,
//! and the saved connection.
use super::editor::{self, Back, Editor, Model, Models, Next, Outcome, Pager, Question};
use super::{issue_message, Action, Failure, Issue, LocalAnswers, Status, Step, PROFILES};
use crate::native::meeting_accessibility::{Choice, Target};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::official_page::OfficialPage;
use crate::preparation::page;
use crate::view::text;
use freely_desktop::icons::Icon;
use freely_desktop::theme::space;
use freely_mac_host::protocol::MeetingLanguage;
use freely_storage::LocalAnswerProfile;
use gpui::{div, prelude::*, px, Div, SharedString, Stateful};

/// `reload` is the panel's Refresh settings, shown beside the result while
/// only a fresh read of the saved settings can settle it.
pub(crate) fn render(
    local: &LocalAnswers,
    ui: Editor<'_>,
    fields: &ProviderFields,
    reload: Option<Stateful<Div>>,
) -> Div {
    let pages = Pages { local, ui, fields };
    match local.step() {
        Step::App => pages.app(),
        Step::Server => pages.server(reload),
        Step::Connection => pages.connection(reload),
        Step::Model => pages.model(reload),
        Step::Disconnect => pages.disconnect(),
    }
}

struct Pages<'a> {
    local: &'a LocalAnswers,
    ui: Editor<'a>,
    fields: &'a ProviderFields,
}

impl Pages<'_> {
    fn locked(&self) -> bool {
        self.local.busy() || self.local.requires_reload()
    }

    fn back(&self) -> Back {
        let local = self.local;
        let first = match local.step() {
            Step::Connection => true,
            Step::App => local.saved.is_none(),
            _ => local.requires_reload(),
        };
        Back {
            id: "local-back",
            leaves: first.then_some(local.origin),
            disabled: local.awaiting_save_receipt(),
            choice: Choice::LocalAnswer(Action::Back),
        }
    }

    fn result_name(&self) -> (Target, &'static str) {
        (
            Target::LocalAnswerStatus,
            self.ui.tr("Connection test", "Проверка подключения"),
        )
    }

    fn working(&self) -> Option<(Target, &'static str, String)> {
        let (outcome, copy) = status(self.local, self.ui.language)?;
        let (target, label) = self.result_name();
        (outcome == Outcome::Working).then_some((target, label, copy))
    }

    fn result(&self, reload: Option<Stateful<Div>>) -> Option<Div> {
        let (outcome, copy) = status(self.local, self.ui.language)?;
        let fix = reload
            .filter(|_| self.local.requires_reload())
            .map(IntoElement::into_any_element);
        (outcome != Outcome::Working)
            .then(|| self.ui.status(self.result_name(), outcome, copy, fix))
    }

    fn load(&self) -> Next {
        Next {
            id: "local-load",
            label: if self.local.busy() {
                editor::checking(self.ui.language)
            } else {
                match self.local.status {
                    Status::Unavailable
                    | Status::Error(Failure::NoModels | Failure::Cloud | Failure::CloudStatus) => {
                        self.ui.tr("Try again", "Повторить")
                    }
                    _ => self.ui.tr("Show models", "Показать модели"),
                }
            },
            disabled: self.locked(),
            choice: Choice::LocalAnswer(Action::LoadModels),
        }
    }

    /// Where a model on this Mac could still use the internet. It belongs to
    /// the app, so it is said once the app is known.
    fn privacy(&self) -> Div {
        let copy = disclosure(self.local.profile, self.ui.language);
        self.ui.read(
            page::sentence(copy.clone()),
            Target::LocalAnswerDisclosure,
            profile_name(self.local.profile),
            copy,
        )
    }

    fn app(&self) -> Div {
        let (local, ui) = (self.local, self.ui);
        let rows =
            editor::choices().children(PROFILES.into_iter().enumerate().map(|(index, profile)| {
                let saved = local
                    .saved
                    .as_ref()
                    .filter(|saved| saved.profile == profile)
                    .map(|saved| format!("{} · {}", ui.tr("In use", "Используется"), saved.model));
                ui.opens(
                    format!("local-profile-{index}"),
                    profile_name(profile),
                    Some(
                        saved
                            .unwrap_or_else(|| about(profile, ui.language).into())
                            .into(),
                    ),
                    self.locked(),
                    Choice::LocalAnswer(Action::Profile(profile)),
                )
            }));
        let body = editor::body()
            .gap(px(space::M))
            .child(page::sentence(ui.tr(
                "The model answers on this Mac. Nothing is billed.",
                "Модель отвечает на этом Mac. Платить не нужно.",
            )))
            .child(rows)
            // Someone with none of the three still has a way on.
            .children(local.saved.is_none().then(|| {
                page::stack()
                    .gap(px(space::XS))
                    .child(page::sentence(ui.tr(
                        "None of these yet? Ollama is the simplest to start with.",
                        "Пока ничего из этого нет? Проще всего начать с Ollama.",
                    )))
                    .child(ui.get(
                        "local-get-ollama",
                        ui.tr("Get Ollama", "Скачать Ollama"),
                        OfficialPage::Ollama,
                    ))
            }));
        editor::frame(
            page::headline(ui.tr(
                "Which app runs your model?",
                "Какое приложение запускает модель?",
            )),
            page::list("local-profiles", body),
            ui.water(self.back(), None, self.working(), None),
        )
    }

    fn server(&self, reload: Option<Stateful<Div>>) -> Div {
        let (local, ui) = (self.local, self.ui);
        let name = profile_name(local.profile);
        // What to do comes first. The address is there for the few who
        // changed it. What the app itself lacks is said by the headline, so
        // its line only says the way out.
        let lacks = lacks(local, ui.language);
        let told = lacks.is_some();
        let (title, copy) = lacks.unwrap_or_else(|| {
            let title = match ui.language {
                MeetingLanguage::English => format!("Where is {name} running?"),
                MeetingLanguage::Russian => format!("Где работает {name}?"),
            };
            (title, starting(local.profile, ui.language).to_owned())
        });
        let help = page::sentence(copy.clone());
        let help = if told {
            let (target, label) = self.result_name();
            ui.read(help, target, label, page::joined(&title, &copy))
        } else {
            help
        };
        let result = self
            .result(reload)
            .filter(|_| !told)
            .map(|result| ui.under_field(result));
        let title = page::headline(title);
        let title = if told { title.trouble() } else { title };
        let address = ui.field(
            self.fields,
            Field::LocalEndpoint,
            "local-address",
            ui.tr("Server address", "Адрес сервера"),
            None,
            self.locked(),
            Choice::LocalAnswer(Action::FocusEndpoint),
        );
        let missing = (!self.locked() && self.fields.blank(Field::LocalEndpoint))
            .then(|| editor::address_first(ui.language));
        let body = editor::body()
            .child(help)
            .child(
                page::stack()
                    .gap(px(space::M))
                    .child(address)
                    .children(result),
            )
            .child(self.privacy());
        editor::frame(
            title,
            page::list(SharedString::from(format!("local-server-{name}")), body)
                .track_scroll(self.fields.scroll()),
            ui.water(
                self.back(),
                (!local.requires_reload()).then(|| Next {
                    disabled: self.locked() || missing.is_some(),
                    ..self.load()
                }),
                self.working(),
                missing,
            ),
        )
    }

    fn model(&self, reload: Option<Stateful<Div>>) -> Div {
        let (local, ui) = (self.local, self.ui);
        let models: &[String] = local
            .catalog
            .as_ref()
            .map_or(&[], |catalog| &catalog.models);
        let shown = local.shelf.shown(models);
        let rows = shown
            .rows
            .iter()
            .map(|&index| Model {
                index,
                name: models[index].clone(),
                detail: None,
                selected: local.selected == Some(index),
                choice: Choice::LocalAnswer(Action::SelectModel {
                    revision: local.revision,
                    index,
                }),
            })
            .collect();
        let turn = |page| {
            Choice::LocalAnswer(Action::Page {
                revision: local.revision,
                page,
            })
        };
        let pager = ui.pager(Pager {
            page: shown.page,
            len: shown.found,
            previous: ("local-previous", turn(shown.page.saturating_sub(1))),
            next: ("local-next", turn(shown.page + 1)),
            disabled: self.locked(),
        });
        let body = editor::body()
            .gap(px(space::L))
            .child(self.privacy())
            .children(self.result(reload))
            .children(
                editor::choosing(models.len(), local.saved.is_some(), ui.language)
                    .map(page::sentence),
            )
            .children(ui.search(
                self.fields,
                &local.shelf,
                models.len(),
                false,
                self.locked(),
            ))
            .children(pager)
            .children(ui.nothing_found(shown.found))
            .child(ui.models(Models {
                id: "local-model",
                rows,
                disabled: self.locked(),
            }));
        let ready = local.selected.filter(|_| !self.locked());
        let next = Next {
            id: "local-verify",
            label: if local.busy() {
                editor::checking(ui.language)
            } else {
                editor::use_model(ui.language)
            },
            disabled: ready.is_none(),
            choice: Choice::LocalAnswer(Action::Verify {
                revision: local.revision,
                index: ready.unwrap_or_default(),
            }),
        };
        let reason = (local.selected.is_none() && !local.busy())
            .then(|| ui.tr("Choose a model", "Выберите модель"));
        editor::frame(
            page::headline(editor::which_model(ui.language)),
            // Another page of models starts at its top.
            page::list("local-models", body).track_scroll(&local.list),
            ui.water(self.back(), Some(next), self.working(), reason),
        )
    }

    fn connection(&self, reload: Option<Stateful<Div>>) -> Div {
        let (local, ui) = (self.local, self.ui);
        let Some(saved) = local.saved.as_ref() else {
            return div();
        };
        let name = profile_name(saved.profile);
        let locked = self.locked();
        let headline = page::headline(match ui.language {
            _ if local.rejected() || local.requires_reload() => {
                editor::uncertain(ui.language).to_owned()
            }
            MeetingLanguage::English => format!("Connected to {name}"),
            MeetingLanguage::Russian => format!("{name} подключён"),
        });
        let asking = matches!(local.status, Status::Loading)
            .then(|| self.working())
            .flatten()
            .map(|(target, label, copy)| {
                ui.status((target, label), Outcome::Working, copy, None)
                    .into_any_element()
            });
        let copy = disclosure(saved.profile, ui.language);
        let rows = vec![
            ui.setting(
                "local-load",
                Icon::Hint,
                ui.tr("Model", "Модель"),
                &saved.model,
                asking,
                locked,
                Choice::LocalAnswer(Action::LoadModels),
            ),
            ui.setting(
                "local-address",
                Icon::Server,
                ui.tr("Server address", "Адрес сервера"),
                &saved.endpoint,
                None,
                locked,
                Choice::LocalAnswer(Action::FocusEndpoint),
            ),
            ui.setting(
                "local-profile",
                Icon::Screen,
                ui.tr("App", "Приложение"),
                name,
                None,
                locked,
                Choice::LocalAnswer(Action::ChooseProfile),
            ),
        ];
        let body = editor::body()
            .gap(px(space::L))
            .child(ui.read(
                page::sentence(copy.clone()),
                Target::LocalAnswerSaved,
                ui.tr("Saved local model", "Сохранённая локальная модель"),
                format!("{name} · {}. {copy}", saved.model),
            ))
            .children(self.result(reload))
            .child(ui.settings(rows))
            .child(ui.disconnect(
                "local-disconnect",
                locked,
                Choice::LocalAnswer(Action::Disconnect(local.revision)),
            ));
        editor::frame(
            headline,
            page::list("local-connection", body),
            ui.water(self.back(), None, None, None),
        )
    }

    fn disconnect(&self) -> Div {
        let (local, ui) = (self.local, self.ui);
        let name = local
            .saved
            .as_ref()
            .map_or("", |saved| profile_name(saved.profile));
        ui.question(Question {
            title: format!("{} {name}?", ui.tr("Disconnect", "Отключить")).into(),
            body: format!(
                "{} {}",
                ui.tr(
                    "The app and its models stay on this Mac.",
                    "Приложение и его модели останутся на этом Mac.",
                ),
                editor::without_answers(ui.language),
            ),
            confirm: Next {
                id: "local-confirm-disconnect",
                label: ui.tr("Disconnect", "Отключить"),
                disabled: false,
                choice: Choice::LocalAnswer(Action::ConfirmDisconnect(local.revision)),
            },
            destructive: true,
            keep: (
                "local-cancel-disconnect",
                editor::keep_connection(ui.language),
                Choice::LocalAnswer(Action::CancelDisconnect),
            ),
            working: local
                .disconnecting
                .then(|| editor::disconnecting(ui.language).to_owned()),
        })
    }
}

/// The server page's headline and the way out for what only the app itself
/// can settle. `None` while the page is about the address.
pub(super) fn lacks(local: &LocalAnswers, language: MeetingLanguage) -> Option<(String, String)> {
    let name = profile_name(local.profile);
    let pair = |english: (String, &str), russian: (String, &str)| {
        let (title, copy) = match language {
            MeetingLanguage::English => english,
            MeetingLanguage::Russian => russian,
        };
        (title, copy.to_owned())
    };
    Some(match local.status {
        Status::Unavailable => {
            let start = starting(local.profile, language);
            pair(
                (format!("{name} isn't answering"), start),
                (format!("{name} не отвечает"), start),
            )
        }
        Status::Error(Failure::NoModels) => pair(
            (
                format!("{name} has no models yet"),
                "Download one in the app, then try again.",
            ),
            (
                format!("В {name} пока нет моделей"),
                "Скачайте модель в приложении и повторите попытку.",
            ),
        ),
        Status::Error(Failure::Cloud) => pair(
            (
                format!("{name} may use the cloud"),
                "Turn off its cloud features, then try again.",
            ),
            (
                format!("{name} может работать через облако"),
                "Отключите в нём облачные функции и повторите попытку.",
            ),
        ),
        Status::Error(Failure::CloudStatus) => pair(
            (
                format!("Update {name}"),
                "Freely can't confirm that this version stays offline. Update it, then try again.",
            ),
            (
                format!("Обновите {name}"),
                "Freely не может убедиться, что эта версия работает без облака. Обновите её и повторите попытку.",
            ),
        ),
        _ => return None,
    })
}

/// What tells the apps apart for someone who has none of them open.
fn about(profile: LocalAnswerProfile, language: MeetingLanguage) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => {
            text(language, "Runs in the menu bar", "Работает в строке меню")
        }
        LocalAnswerProfile::LmStudio => text(
            language,
            "Turn on its local server first",
            "Сначала включите в нём локальный сервер",
        ),
        LocalAnswerProfile::LlamaServer => text(
            language,
            "Started from Terminal, part of llama.cpp",
            "Запускается из Терминала, часть llama.cpp",
        ),
    }
}

/// How to get the app's server going.
fn starting(profile: LocalAnswerProfile, language: MeetingLanguage) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => text(
            language,
            "Open Ollama. Its server starts with the app.",
            "Откройте Ollama. Сервер запустится вместе с приложением.",
        ),
        LocalAnswerProfile::LmStudio => text(
            language,
            "Open LM Studio and turn on the server in Developer.",
            "Откройте LM Studio и включите сервер в разделе Developer.",
        ),
        LocalAnswerProfile::LlamaServer => text(
            language,
            "Start llama-server in Terminal with the model you want.",
            "Запустите llama-server в Терминале с нужной моделью.",
        ),
    }
}

fn disclosure(profile: LocalAnswerProfile, language: MeetingLanguage) -> String {
    let guidance = match profile {
        LocalAnswerProfile::LmStudio => text(
            language,
            "With LM Link on, LM Studio may pass requests to another computer.",
            "С включённым LM Link приложение LM Studio может передавать запросы на другой компьютер.",
        ),
        LocalAnswerProfile::Ollama => text(
            language,
            "Keep Ollama's cloud features off.",
            "Облачные функции Ollama должны быть отключены.",
        ),
        LocalAnswerProfile::LlamaServer => text(
            language,
            "It works offline if the server itself does.",
            "Работает без интернета, если без него обходится сам сервер.",
        ),
    };
    format!(
        "{} {guidance}",
        text(
            language,
            "The model answers on this Mac. Nothing is billed.",
            "Модель отвечает на этом Mac. Платить не нужно.",
        ),
    )
}

fn status(local: &LocalAnswers, language: MeetingLanguage) -> Option<(Outcome, String)> {
    let tr = |en, ru| text(language, en, ru);
    let russian = language == MeetingLanguage::Russian;
    let (outcome, copy) = match &local.status {
        Status::Unavailable => {
            let name = profile_name(local.profile);
            let copy = match language {
                MeetingLanguage::English => {
                    format!("{name} stopped answering. Check that it is open, then try again.")
                }
                MeetingLanguage::Russian => {
                    format!("{name} больше не отвечает. Проверьте, что приложение открыто, и повторите.")
                }
            };
            return Some((Outcome::Failed, copy));
        }
        Status::Reload => (
            Outcome::Attention,
            crate::view::reload_copy(false, language),
        ),
        Status::AccessDenied => (Outcome::Failed, issue_message(Issue::LocalAuthentication, russian)),
        Status::Idle
            if local.rejected()
                && local
                    .saved
                    .as_ref()
                    .is_some_and(|saved| saved.profile == local.profile) =>
        {
            (Outcome::Failed, issue_message(Issue::LocalAuthentication, russian))
        }
        Status::Idle | Status::Saved | Status::Disconnected => return None,
        Status::Loading => {
            let name = profile_name(local.profile);
            let copy = match language {
                MeetingLanguage::English => format!("Looking for {name}…"),
                MeetingLanguage::Russian => format!("Ищем {name}…"),
            };
            return Some((Outcome::Working, copy));
        }
        Status::Verifying => (
            Outcome::Working,
            tr(
                "Asking a short test question…",
                "Задаём короткий пробный вопрос…",
            ),
        ),
        Status::Saving => (Outcome::Working, tr("Saving…", "Сохраняем…")),
        Status::DurabilityWarning => (
            Outcome::Attention,
            tr(
                "The save is unconfirmed. Refresh settings to see what is saved.",
                "Сохранение не подтверждено. Обновите настройки, чтобы увидеть, что сохранено.",
            ),
        ),
        Status::CredentialRetirementWarning => (
            Outcome::Attention,
            tr(
                "The local model was saved. The unused API key couldn't be removed from Keychain.",
                "Локальная модель сохранена. Не удалось удалить отключённый ключ API из Связки ключей.",
            ),
        ),
        Status::Error(failure) => return Some((Outcome::Failed, failure.message(language))),
    };
    Some((outcome, copy.to_owned()))
}

pub(crate) fn profile_name(profile: LocalAnswerProfile) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => "Ollama",
        LocalAnswerProfile::LmStudio => "LM Studio",
        LocalAnswerProfile::LlamaServer => "llama-server",
    }
}
