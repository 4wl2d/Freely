//! The pages of the API key editor: whose key it is, the key, the model, and
//! the saved connection.
use super::editor::{self, Back, Editor, Model, Models, Next, Outcome, Pager, Question};
use super::{Action, ApiAnswers, Failure, Issue, Status, Step};
use crate::native::meeting_accessibility::{Choice, Target};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::official_page::OfficialPage;
use crate::preparation::{page, sharing_by_key};
use crate::view::text;
use crate::Message;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::theme::space;
use freely_mac_host::protocol::MeetingLanguage;
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
use gpui::{div, prelude::*, px, AnyElement, Div, Stateful};

/// `reload` is the panel's Refresh settings, shown beside the result while
/// only a fresh read of the saved settings can settle it.
pub(crate) fn render(
    api: &ApiAnswers,
    ui: Editor<'_>,
    fields: &ProviderFields,
    reload: Option<Stateful<Div>>,
) -> Div {
    let pages = Pages { api, ui, fields };
    match api.step() {
        Step::Provider => pages.provider(),
        Step::Key => pages.key(reload),
        Step::Connection => pages.connection(reload),
        Step::Model => pages.model(),
        Step::Disconnect => pages.disconnect(),
        Step::RemoveOldKey => pages.remove_old_key(),
    }
}

struct Pages<'a> {
    api: &'a ApiAnswers,
    ui: Editor<'a>,
    fields: &'a ProviderFields,
}

impl Pages<'_> {
    fn locked(&self) -> bool {
        self.api.busy() || self.api.requires_reload()
    }

    fn back(&self) -> Back {
        let api = self.api;
        let first = match api.step() {
            Step::Connection => true,
            Step::Provider => api.saved.is_none(),
            _ => api.requires_reload(),
        };
        Back {
            id: "api-answer-back",
            leaves: first.then_some(api.origin),
            disabled: matches!(api.status, Status::Saving(_)),
            choice: Choice::ApiAnswer(Action::Back),
        }
    }

    fn result_name(&self) -> (Target, &'static str) {
        (
            Target::ApiProbeStatus,
            self.ui.tr("Connection test", "Проверка подключения"),
        )
    }

    /// What a check is doing, for the water beside its primary.
    fn working(&self) -> Option<(Target, &'static str, String)> {
        let (outcome, copy) = status_text(self.api, self.ui.language)?;
        let (target, label) = self.result_name();
        (outcome == Outcome::Working).then_some((target, label, copy))
    }

    /// How the last step ended, with the control that settles it.
    fn result(&self, reload: Option<Stateful<Div>>) -> Option<Div> {
        let api = self.api;
        let (outcome, copy) = status_text(api, self.ui.language)?;
        // The row of the image test says how that test went.
        let told_in_row = matches!(api.status, Status::Error(Failure::ImageVerification));
        if outcome == Outcome::Working || told_in_row {
            return None;
        }
        let fix = if api.requires_reload() {
            reload
        } else {
            api.old_key().map(|_| {
                self.ui.button(
                    "api-answer-remove-old-key",
                    self.ui.tr("Remove old key…", "Удалить прежний ключ…"),
                    Role::Secondary,
                    None,
                    api.busy(),
                    Choice::ApiAnswer(Action::RemoveOldKey(api.revision)),
                )
            })
        };
        Some(self.ui.status(
            self.result_name(),
            outcome,
            copy,
            fix.map(IntoElement::into_any_element),
        ))
    }

    fn provider(&self) -> Div {
        let (api, ui) = (self.api, self.ui);
        let rows = editor::choices().children(ApiAnswerProvider::ALL.into_iter().enumerate().map(
            |(index, provider)| {
                let saved = api
                    .saved
                    .as_ref()
                    .filter(|saved| saved.provider == provider)
                    .map(|saved| {
                        format!("{} · {}", ui.tr("In use", "Используется"), saved.model).into()
                    });
                ui.opens(
                    format!("api-provider-{index}"),
                    provider.label(),
                    saved,
                    self.locked(),
                    Choice::ApiAnswer(Action::Provider(provider)),
                )
            },
        ));
        editor::frame(
            page::headline(ui.tr("Whose API key do you have?", "От кого ваш ключ API?")),
            page::list("api-answer-providers", rows),
            ui.water(self.back(), None, None, None),
        )
    }

    fn key(&self, reload: Option<Stateful<Div>>) -> Div {
        let (api, ui) = (self.api, self.ui);
        let provider = api.provider.label();
        let title = match ui.language {
            MeetingLanguage::English => format!("Paste your {provider} API key"),
            MeetingLanguage::Russian => format!("Вставьте ключ API {provider}"),
        };
        let label = ui.tr("API key", "Ключ API");
        let key: Option<AnyElement> = if api.shows_key_field() {
            Some(
                ui.field(
                    self.fields,
                    Field::ApiKey,
                    "focus-api-key",
                    label,
                    None,
                    false,
                    Choice::ApiAnswer(Action::FocusKey),
                )
                .into_any_element(),
            )
        } else if api.credentials.is_some() {
            Some(
                ui.held_key(
                    "api-answer-reset",
                    label,
                    api.busy(),
                    Choice::ApiAnswer(Action::UseAnotherKey),
                )
                .into_any_element(),
            )
        } else {
            None
        };
        let facts = match ui.language {
            MeetingLanguage::English => [
                "Freely keeps the key in Keychain on this Mac.".to_owned(),
                format!("{provider} receives the key now, and later the parts of a call an answer needs."),
                format!("{provider} bills API use separately from any subscription."),
            ],
            MeetingLanguage::Russian => [
                "Freely хранит ключ в Связке ключей на этом Mac.".to_owned(),
                format!("{provider} получит ключ сейчас, а потом — фрагменты разговора, нужные для ответов."),
                format!("{provider} берёт плату за API отдельно от любой подписки."),
            ],
        };
        let lines = editor::facts([
            (Icon::Lock, facts[0].as_str()),
            (Icon::Cloud, facts[1].as_str()),
            (Icon::Info, facts[2].as_str()),
        ]);
        let body = editor::body()
            .child(editor::form(
                page::stack()
                    .gap(px(space::M))
                    .children(key)
                    .children(self.result(reload).map(|result| ui.under_field(result)))
                    .children(api.shows_key_field().then(|| {
                        ui.under_field(ui.get(
                            "api-answer-get-key",
                            ui.tr("Get a key", "Получить ключ"),
                            OfficialPage::ApiKey(api.provider),
                        ))
                    })),
            ))
            .child(ui.read(
                lines,
                Target::ApiDisclosure,
                ui.tr("API access and billing", "Доступ и оплата API"),
                facts.join(" "),
            ));
        // A press would only say what the page can say before it.
        let missing = (api.shows_key_field() && self.fields.blank(Field::ApiKey))
            .then(|| editor::key_first(ui.language));
        let load = (!api.requires_reload()).then(|| Next {
            id: "api-answer-load",
            label: if api.busy() {
                editor::checking(ui.language)
            } else {
                ui.tr("Check key", "Проверить ключ")
            },
            disabled: self.locked() || missing.is_some(),
            choice: Choice::ApiAnswer(Action::LoadModels(api.revision)),
        });
        editor::frame(
            page::headline(title),
            page::list("api-answer-key", body).track_scroll(self.fields.scroll()),
            ui.water(self.back(), load, self.working(), missing),
        )
    }

    fn model(&self) -> Div {
        let (api, ui) = (self.api, self.ui);
        let provider = api.provider.label();
        let cost = match ui.language {
            MeetingLanguage::English => format!(
                "Freely tests the model with one short made-up question. {provider} bills it as API use."
            ),
            MeetingLanguage::Russian => format!(
                "Freely проверит модель одним коротким придуманным вопросом. {provider} возьмёт за него плату как за API."
            ),
        };
        let choosing = editor::choosing(api.models.len(), api.saved.is_some(), ui.language);
        let cost = choosing.map_or(cost.clone(), |choosing| format!("{cost} {choosing}"));
        let shown = api.shelf.shown(&api.models);
        let mut rows = shown
            .rows
            .iter()
            .map(|&index| Model {
                index,
                name: api.models[index].clone(),
                detail: None,
                selected: api.selected == Some(index),
                choice: Choice::ApiAnswer(Action::SelectModel {
                    revision: api.revision,
                    index,
                }),
            })
            .collect::<Vec<_>>();
        // A service can take names that it does not list, such as a model
        // that was made for this account. Its row keeps its place once it is
        // chosen.
        if let Some(name) = &api.typed_model {
            let index = api.models.len();
            rows.push(Model {
                index,
                name: name.clone(),
                detail: None,
                selected: api.selected == Some(index),
                choice: Choice::ApiAnswer(Action::SelectModel {
                    revision: api.revision,
                    index,
                }),
            });
        } else if let Some(name) = api.unlisted_name() {
            rows.push(Model {
                index: api.models.len(),
                name: match ui.language {
                    MeetingLanguage::English => format!("Use \"{name}\""),
                    MeetingLanguage::Russian => format!("Взять «{name}»"),
                },
                detail: Some(
                    ui.tr(
                        "Not in the list. The test shows whether it works.",
                        "В списке её нет. Проверка покажет, работает ли она.",
                    )
                    .into(),
                ),
                selected: false,
                choice: Choice::ApiAnswer(Action::TypedModel(api.revision)),
            });
        }
        let turn = |page| {
            Choice::ApiAnswer(Action::Page {
                revision: api.revision,
                page,
            })
        };
        let pager = ui.pager(Pager {
            page: shown.page,
            len: shown.found,
            previous: ("api-answer-prev", turn(shown.page.saturating_sub(1))),
            next: ("api-answer-next", turn(shown.page + 1)),
            disabled: self.locked(),
        });
        let body = editor::body()
            .gap(px(space::L))
            .child(ui.read(
                page::sentence(cost.clone()),
                Target::ApiDisclosure,
                ui.tr("API access and billing", "Доступ и оплата API"),
                cost,
            ))
            .children(self.result(None))
            .children(ui.search(
                self.fields,
                &api.shelf,
                api.models.len(),
                true,
                self.locked(),
            ))
            .children(pager)
            // The row of a typed name says that it is not in the list.
            .children(ui.nothing_found(rows.len()))
            .child(ui.models(Models {
                id: "api-model",
                rows,
                disabled: self.locked(),
            }));
        let ready = api
            .selected
            .filter(|_| api.credentials.is_some() && !self.locked());
        let next = Next {
            id: "api-answer-verify",
            label: if api.busy() {
                editor::checking(ui.language)
            } else {
                editor::use_model(ui.language)
            },
            disabled: ready.is_none(),
            choice: Choice::ApiAnswer(Action::Verify {
                revision: api.revision,
                index: ready.unwrap_or_default(),
            }),
        };
        let reason = (api.selected.is_none() && !api.busy())
            .then(|| ui.tr("Choose a model", "Выберите модель"));
        editor::frame(
            page::headline(editor::which_model(ui.language)),
            // Another page of models starts at its top.
            page::list("api-answer-models", body).track_scroll(&api.list),
            ui.water(self.back(), Some(next), self.working(), reason),
        )
    }

    fn connection(&self, reload: Option<Stateful<Div>>) -> Div {
        let (api, ui) = (self.api, self.ui);
        let Some(saved) = api.saved.as_ref() else {
            return div();
        };
        let provider = saved.provider.label();
        let locked = self.locked();
        let rejected = api.rejected();
        let headline = match (rejected, ui.language) {
            _ if api.requires_reload() => editor::uncertain(ui.language).to_owned(),
            (false, MeetingLanguage::English) => format!("Connected to {provider}"),
            (false, MeetingLanguage::Russian) => format!("{provider} подключён"),
            (true, MeetingLanguage::English) => format!("{provider} refused the connection"),
            (true, MeetingLanguage::Russian) => format!("{provider} отклонил подключение"),
        };
        let headline = page::headline(headline);
        let headline = if rejected {
            headline.trouble()
        } else {
            headline
        };
        let sharing = match (rejected, ui.language) {
            (false, language) => sharing_by_key(provider, language),
            // The headline says what happened, so this says the way out.
            (true, MeetingLanguage::English) => {
                "The key may have been revoked, or it no longer reaches this model.".to_owned()
            }
            (true, MeetingLanguage::Russian) => {
                "Возможно, ключ отозван или больше не даёт доступа к этой модели.".to_owned()
            }
        };
        let asking = matches!(api.status, Status::Loading)
            .then(|| self.working())
            .flatten()
            .map(|(target, label, copy)| {
                ui.status((target, label), Outcome::Working, copy, None)
                    .into_any_element()
            });
        let mut rows = vec![ui.setting(
            "api-answer-load",
            Icon::Hint,
            ui.tr("Model", "Модель"),
            &saved.model,
            asking,
            locked,
            Choice::ApiAnswer(Action::LoadModels(api.revision)),
        )];
        if !rejected {
            rows.push(ui.setting(
                "api-answer-reset",
                Icon::Key,
                ui.tr("API key", "Ключ API"),
                ui.tr("Saved in Keychain", "Хранится в Связке ключей"),
                None,
                locked,
                Choice::ApiAnswer(Action::UseAnotherKey),
            ));
            rows.extend(self.images(saved));
        }
        rows.push(ui.setting(
            "api-answer-provider",
            Icon::Cloud,
            ui.tr("Provider", "Провайдер"),
            provider,
            None,
            locked,
            Choice::ApiAnswer(Action::ChooseProvider),
        ));
        let body = editor::body()
            .gap(px(space::L))
            .child(ui.read(
                page::sentence(sharing.clone()),
                Target::ApiSavedModel,
                ui.tr("Saved API model", "Сохранённая модель API"),
                format!("{provider} · {}. {sharing}", saved.model),
            ))
            .children(self.result(reload))
            .child(ui.settings(rows))
            .child(ui.disconnect(
                "api-answer-disconnect",
                locked,
                Choice::ApiAnswer(Action::Disconnect(api.revision)),
            ));
        // A refused key has one way on. Everything else is a choice.
        let next = rejected.then(|| Next {
            id: "api-answer-reset",
            label: ui.tr("Enter a new key", "Ввести новый ключ"),
            disabled: locked,
            choice: Choice::ApiAnswer(Action::UseAnotherKey),
        });
        editor::frame(
            headline,
            page::list("api-answer-connection", body),
            ui.water(self.back(), next, None, None),
        )
    }

    /// Whether the model can answer questions about the screen, and the test
    /// that finds out. Its words name what it sends and what it costs.
    fn images(&self, saved: &ApiAnswerSettings) -> Option<page::Adaptive> {
        let (api, ui) = (self.api, self.ui);
        let title = ui.tr("Screen questions", "Вопросы по экрану");
        if saved.image_input_verified() {
            let copy = ui.tr("This model can see the screen", "Эта модель видит экран");
            return Some(ui.told(
                Icon::Screen,
                title,
                ui.read(
                    page::sentence(copy),
                    Target::ApiImageStatus,
                    title,
                    copy.into(),
                ),
                None,
            ));
        }
        let testing = matches!(api.status, Status::TestingImage);
        if api.image_probe_target(api.revision).is_none() && !testing {
            return None;
        }
        let disclosure = ui.tr(
            "Not tested yet. The test sends a made-up picture and is billed as API use.",
            "Ещё не проверено. Проверка отправит придуманную картинку и оплачивается как API.",
        );
        let words = if testing {
            let (target, label) = self.result_name();
            let copy = ui.tr("Sending a test picture…", "Отправляем тестовую картинку…");
            ui.status((target, label), Outcome::Working, copy.into(), None)
        } else if matches!(api.status, Status::Error(Failure::ImageVerification)) {
            let (outcome, copy) = failure_text(
                Failure::ImageVerification,
                api.provider.label(),
                ui.language,
            );
            ui.status(self.result_name(), outcome, copy, None)
        } else {
            page::sentence(disclosure)
        };
        let label = ui.tr("Test", "Проверить");
        // While a check runs the button stays visible but carries no action.
        let locked = self.locked();
        let mut control = kit::button("api-answer-verify-image", label)
            .role(Role::Secondary)
            .size(Size::Small)
            .disabled(locked)
            .build(editor::theme())
            .flex_none()
            .relative();
        if let Some(frame) = ui.accessibility.filter(|_| !locked) {
            let name = format!(
                "{label} · {} · {}. {disclosure}",
                saved.provider.label(),
                saved.model
            );
            control = control.child(frame.image_probe_marker(name, api.revision));
        }
        if !locked {
            let revision = api.revision;
            control = control.on_click(ui.cx.listener(move |view, _, _, _| {
                let _ = view
                    .send
                    .send(Message::ApiAnswer(Action::VerifyImage(revision)));
            }));
        }
        Some(ui.told(Icon::Screen, title, words, Some(control)))
    }

    fn disconnect(&self) -> Div {
        let (api, ui) = (self.api, self.ui);
        let provider = api
            .saved
            .as_ref()
            .map_or("", |saved| saved.provider.label());
        ui.question(Question {
            title: format!("{} {provider}?", ui.tr("Disconnect", "Отключить")).into(),
            body: format!(
                "{} {}",
                ui.tr(
                    "Freely removes this key from Keychain.",
                    "Freely удалит этот ключ из Связки ключей.",
                ),
                editor::without_answers(ui.language),
            ),
            confirm: Next {
                id: "api-answer-confirm-disconnect",
                label: ui.tr("Disconnect", "Отключить"),
                disabled: false,
                choice: Choice::ApiAnswer(Action::ConfirmDisconnect(api.revision)),
            },
            destructive: true,
            keep: (
                "api-answer-cancel-disconnect",
                editor::keep_connection(ui.language),
                Choice::ApiAnswer(Action::CancelDisconnect),
            ),
            working: api
                .disconnecting
                .then(|| editor::disconnecting(ui.language).to_owned()),
        })
    }

    /// Asks before deleting the previous key's own Keychain item. The key in
    /// use is a different item and stays.
    fn remove_old_key(&self) -> Div {
        let (api, ui) = (self.api, self.ui);
        ui.question(Question {
            title: ui
                .tr("Remove the previous API key?", "Удалить прежний ключ API?")
                .into(),
            body: remove_old_key_body(api, ui.language),
            confirm: Next {
                id: "api-answer-confirm-remove-old-key",
                label: ui.tr("Remove old key", "Удалить ключ"),
                disabled: false,
                choice: Choice::ApiAnswer(Action::ConfirmRemoveOldKey(api.revision)),
            },
            destructive: true,
            keep: (
                "api-answer-cancel-remove-old-key",
                ui.tr("Keep it", "Оставить"),
                Choice::ApiAnswer(Action::CancelRemoveOldKey),
            ),
            working: None,
        })
    }
}

pub(super) fn remove_old_key_body(api: &ApiAnswers, language: MeetingLanguage) -> String {
    let provider = api.old_key().map_or("", |old| old.provider.label());
    match language {
        MeetingLanguage::English => format!(
            "Freely deletes the {provider} key it no longer uses from Keychain. The connection in use stays."
        ),
        MeetingLanguage::Russian => format!(
            "Freely удалит из Связки ключей прежний ключ {provider}, который больше не использует. Текущее подключение останется."
        ),
    }
}

pub(super) fn status_text(
    api: &ApiAnswers,
    language: MeetingLanguage,
) -> Option<(Outcome, String)> {
    let tr = |en, ru| text(language, en, ru);
    let working = |copy: &str| Some((Outcome::Working, copy.to_owned()));
    let copy = match &api.status {
        Status::Idle | Status::Saved | Status::Disconnected => return None,
        Status::Loading => {
            return working(&match language {
                MeetingLanguage::English => format!("Asking {} for its models…", api.provider.label()),
                MeetingLanguage::Russian => format!("Получаем список моделей {}…", api.provider.label()),
            })
        }
        Status::Testing => {
            return working(tr(
                "Asking a short test question…",
                "Задаём короткий пробный вопрос…",
            ))
        }
        // The row that offers the image test says how it goes.
        Status::TestingImage => return None,
        Status::Saving(_) => return working(tr("Saving settings…", "Сохраняем настройки…")),
        Status::DurabilityWarning => tr(
            "The save is unconfirmed. Refresh settings to see what is saved.",
            "Сохранение не подтверждено. Обновите настройки, чтобы увидеть, что сохранено.",
        ),
        // Another route may have replaced this one, and the previous item
        // can share its Keychain name with the key in use, so the copy
        // names neither a model nor an item to delete. Remove old key
        // deletes the exact item when Freely knows it.
        Status::RetirementWarning { again: false, .. } => tr(
            "Your new answer connection is saved. The previous API key couldn't be removed from Keychain; Freely no longer uses it.",
            "Новое подключение для ответов сохранено. Прежний ключ API не удалось удалить из Связки ключей; Freely его больше не использует.",
        ),
        Status::RetirementWarning { again: true, .. } => tr(
            "The previous API key still couldn't be removed from Keychain. Freely doesn't use it. Check that Keychain is unlocked, then try again.",
            "Прежний ключ API по-прежнему не удалось удалить из Связки ключей. Freely его не использует. Проверьте, что Связка ключей разблокирована, и повторите попытку.",
        ),
        Status::OldKeyRemoved => {
            return Some((
                Outcome::Done,
                tr(
                    "The previous API key was removed from Keychain.",
                    "Прежний ключ API удалён из Связки ключей.",
                )
                .to_owned(),
            ))
        }
        Status::Error(failure) => {
            return Some(failure_text(*failure, api.provider.label(), language))
        }
    };
    Some((Outcome::Attention, copy.to_owned()))
}

fn failure_text(failure: Failure, provider: &str, language: MeetingLanguage) -> (Outcome, String) {
    let tr = |en, ru| text(language, en, ru);
    let copy = match failure {
        Failure::Connection(Issue::Authentication) => {
            let copy = match language {
                MeetingLanguage::English => {
                    format!("{provider} didn't accept this key. Check it and try again.")
                }
                MeetingLanguage::Russian => {
                    format!("{provider} не принял этот ключ. Проверьте его и повторите попытку.")
                }
            };
            return (Outcome::Failed, copy);
        }
        Failure::Connection(Issue::Unreachable) => {
            let copy = match language {
                MeetingLanguage::English => {
                    format!("{provider} didn't answer. Check your internet connection and try again.")
                }
                MeetingLanguage::Russian => {
                    format!("{provider} не ответил. Проверьте интернет и повторите попытку.")
                }
            };
            return (Outcome::Failed, copy);
        }
        Failure::Connection(issue) => freely_desktop::answer_check::message(issue, language == MeetingLanguage::Russian),
        Failure::EmptyCatalog => tr(
            "This account lists no available models. Check model access with your provider.",
            "У этого аккаунта нет доступных моделей. Проверьте права доступа у провайдера.",
        ),
        Failure::Key => {
            tr("Enter a valid API key.", "Введите действительный ключ API.")
        }
        Failure::Catalog => tr(
            "No models came back. Check the API key and your internet connection.",
            "Список моделей не пришёл. Проверьте ключ API и интернет.",
        ),
        Failure::Verification => tr(
            "The test request failed. Check model access and API billing.",
            "Тестовый запрос не прошёл. Проверьте доступ к модели и оплату API.",
        ),
        // Its row offers the test again, so it also says what that costs.
        Failure::ImageVerification => tr(
            "This model didn't pass. Another test sends a made-up picture and is billed as API use.",
            "Модель не прошла проверку. Новая проверка отправит придуманную картинку и оплачивается как API.",
        ),
        Failure::Vault => tr(
            "Freely couldn't open the key in Keychain. Unlock Keychain and try again.",
            "Freely не удалось открыть ключ в Связке ключей. Разблокируйте её и повторите попытку.",
        ),
        Failure::Publication => tr(
            "The settings couldn't be saved. Check that this Mac has free space and try again.",
            "Не удалось сохранить настройки. Проверьте, есть ли на этом Mac свободное место, и повторите попытку.",
        ),
        Failure::PublicationCleanupFailed => tr(
            "The settings couldn't be saved. An unused key remains in Keychain.",
            "Не удалось сохранить настройки. В Связке ключей остался неиспользуемый ключ.",
        ),
        Failure::PublicationUnknown => crate::view::reload_copy(false, language),
        Failure::ReloadCleanupFailed => tr(
            "A key may remain in Keychain. Refresh settings to see what is saved.",
            "Ключ мог остаться в Связке ключей. Обновите настройки, чтобы увидеть, что сохранено.",
        ),
        Failure::Worker => tr(
            "The connection test couldn't start. Try again.",
            "Не удалось запустить проверку подключения. Повторите попытку.",
        ),
    };
    let outcome = match failure {
        Failure::PublicationUnknown | Failure::ReloadCleanupFailed => Outcome::Attention,
        _ => Outcome::Failed,
    };
    (outcome, copy.to_owned())
}
