//! The pages of the custom server editor: the form, the question that names
//! who receives the test, and the way to disconnect.
use super::editor::{self, Back, Editor, Model, Models, Next, Outcome, Pager, Question};
use super::{
    authentication, Action, Authentication, CustomAnswerSettings, CustomAnswers, Failure, Part,
    Status,
};
use crate::native::meeting_accessibility::{Choice, Target};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::preparation::page;
use crate::view::text;
use freely_desktop::answer_check::Issue;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role};
use freely_desktop::theme::space;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, AnyElement, Div, Stateful};

/// `reload` is the panel's Refresh settings, shown beside the result while
/// only a fresh read of the saved settings can settle it.
pub(crate) fn render(
    panel: &CustomAnswers,
    ui: Editor<'_>,
    fields: &ProviderFields,
    reload: Option<Stateful<Div>>,
) -> Div {
    let pages = Pages { panel, ui, fields };
    if panel.saved.is_some() && (panel.confirming || panel.disconnecting()) {
        pages.disconnect()
    } else if let Some(settings) = panel.reviewed() {
        pages.review(settings)
    } else {
        pages.form(reload)
    }
}

struct Pages<'a> {
    panel: &'a CustomAnswers,
    ui: Editor<'a>,
    fields: &'a ProviderFields,
}

impl Pages<'_> {
    fn locked(&self) -> bool {
        self.panel.busy() || self.panel.needs_reload()
    }

    fn result_name(&self) -> (Target, &'static str) {
        (
            Target::CustomAnswerStatus,
            self.ui.tr("Connection test", "Проверка подключения"),
        )
    }

    /// The last result, if it is about this part of the form.
    fn result(&self, part: Part, reload: &mut Option<Stateful<Div>>) -> Option<Div> {
        let (about, outcome, copy) = status_label(self.panel, self.ui.language)?;
        if about != part {
            return None;
        }
        let fix = match &self.panel.status {
            Status::UnusedKey { key: Some(_), .. } => Some(self.ui.remove_unused_key(
                "custom-answer-remove-unused-key",
                Choice::CustomAnswer(Action::RemoveUnusedKey(self.panel.revision)),
            )),
            _ => reload.take_if(|_| self.panel.needs_reload()),
        };
        let fix = fix.map(IntoElement::into_any_element);
        Some(self.ui.status(self.result_name(), outcome, copy, fix))
    }

    fn form(&self, mut reload: Option<Stateful<Div>>) -> Div {
        let (panel, ui) = (self.panel, self.ui);
        let locked = self.locked();
        let api_key = panel.authentication == Some(Authentication::ApiKey);
        let mut part = |field: AnyElement, about: Part, note: Option<Div>| {
            page::stack()
                .gap(px(space::S))
                .child(field)
                .children(note.map(|note| ui.under_field(note)))
                .children(
                    self.result(about, &mut reload)
                        .map(|result| ui.under_field(result)),
                )
        };
        let address = part(
            ui.field(
                self.fields,
                Field::Route,
                "custom-answer-address-field",
                ui.tr("Server address", "Адрес сервера"),
                None,
                locked,
                Choice::CustomAnswer(Action::FocusAddress),
            )
            .into_any_element(),
            Part::Address,
            None,
        );
        let segment = |id, label, mode| {
            ui.segment(
                id,
                label,
                panel.authentication == Some(mode),
                locked,
                Choice::CustomAnswer(Action::SetAuthentication(mode)),
            )
        };
        let access = ui.labelled(
            ui.tr("Sign in with", "Вход"),
            div().flex().child(
                kit::segmented(editor::theme())
                    .child(segment(
                        "custom-answer-api-key",
                        ui.tr("API key", "Ключ API"),
                        Authentication::ApiKey,
                    ))
                    .child(segment(
                        "custom-answer-no-key",
                        ui.tr("No key", "Без ключа"),
                        Authentication::NoKey,
                    )),
            ),
        );
        // Without a key there is no key field to tell it under.
        let access = if api_key {
            access.into_any_element()
        } else {
            part(access.into_any_element(), Part::Key, None).into_any_element()
        };
        let key = api_key.then(|| {
            let copy = key_note(panel, ui.language);
            part(
                ui.field(
                    self.fields,
                    Field::Key,
                    "custom-answer-key-field",
                    ui.tr("API key", "Ключ API"),
                    None,
                    locked,
                    Choice::CustomAnswer(Action::SetAuthentication(Authentication::ApiKey)),
                )
                .into_any_element(),
                Part::Key,
                Some(ui.read(
                    page::sentence(copy),
                    Target::CustomAnswerDisclosure,
                    ui.tr("API key", "Ключ API"),
                    copy.into(),
                )),
            )
        });
        let load = page::whole(ui.button(
            "custom-answer-models",
            ui.tr("Show models", "Показать модели"),
            Role::Secondary,
            None,
            locked,
            Choice::CustomAnswer(Action::LoadModels),
        ));
        let model = part(
            ui.field(
                self.fields,
                Field::Model,
                "custom-answer-model-field",
                ui.tr("Model", "Модель"),
                Some(div().flex().child(load)),
                locked,
                Choice::CustomAnswer(Action::FocusModel),
            )
            .into_any_element(),
            Part::Model,
            None,
        );
        let form = page::stack()
            .gap(px(space::L))
            .child(address)
            .child(access)
            .children(key)
            .child(model)
            .children(self.models());
        let settings = self.result(Part::Settings, &mut reload);
        let sharing = ui.tr(
            "Your questions and the parts of a call they need go to this server. It may charge for them.",
            "Ваши вопросы и нужные для них фрагменты разговора уходят на этот сервер. Он может брать за это плату.",
        );
        let help = panel.saved.is_none().then(|| {
            page::sentence(ui.tr(
                "Any server that works with the OpenAI API will do.",
                "Подойдёт любой сервер, совместимый с API OpenAI.",
            ))
        });
        let form = if help.is_none() && settings.is_none() {
            editor::form(form).into_any_element()
        } else {
            form.into_any_element()
        };
        let mut body = editor::body()
            .children(help)
            .children(settings)
            .child(form)
            .child(editor::facts([(Icon::Cloud, sharing)]));
        if panel.saved.is_some() {
            body = body.child(ui.disconnect(
                "custom-answer-disconnect",
                locked,
                Choice::CustomAnswer(Action::Disconnect(panel.revision)),
            ));
        }
        let back = Back {
            id: "custom-answer-back",
            leaves: Some(panel.origin),
            disabled: !panel.can_go_back(),
            choice: Choice::CustomAnswer(Action::Close),
        };
        // A press would only say what the page can say before it.
        let missing = panel
            .missing(
                &self.fields.text(Field::Route),
                !self.fields.blank(Field::Key),
                &self.fields.text(Field::Model),
            )
            .filter(|_| !locked)
            .map(|field| match field {
                Field::Route => editor::address_first(ui.language),
                Field::Key => editor::key_first(ui.language),
                _ => editor::model_first(ui.language),
            });
        let next = Next {
            id: "custom-answer-review",
            label: ui.tr("Continue", "Продолжить"),
            disabled: locked || missing.is_some(),
            choice: Choice::CustomAnswer(Action::Review),
        };
        let title = if panel.saved.is_none() {
            ui.tr("Connect your own server", "Подключите свой сервер")
        } else if panel.rejected() || matches!(panel.status, Status::Error(_) | Status::Reload) {
            // Not while something below says otherwise.
            ui.tr("Check your server", "Проверьте свой сервер")
        } else {
            ui.tr("Your server is connected", "Ваш сервер подключён")
        };
        editor::frame(
            page::headline(title),
            page::list("custom-answer-details", body).track_scroll(self.fields.scroll()),
            ui.water(back, Some(next), None, missing),
        )
    }

    /// The models at this address, under the field one of them goes into.
    fn models(&self) -> Option<Div> {
        let (panel, ui) = (self.panel, self.ui);
        let catalogue = panel.catalogue.as_ref()?;
        let shown = catalogue.shelf.shown(&catalogue.models);
        let rows = shown
            .rows
            .iter()
            .map(|&index| Model {
                index,
                name: catalogue.models[index].clone(),
                detail: None,
                selected: catalogue.chosen == Some(index),
                choice: Choice::CustomAnswer(Action::ChooseModel {
                    revision: panel.revision,
                    index,
                }),
            })
            .collect();
        let pager = ui.pager(Pager {
            page: shown.page,
            len: shown.found,
            previous: (
                "custom-answer-previous-models",
                Choice::CustomAnswer(Action::PageUp),
            ),
            next: (
                "custom-answer-next-models",
                Choice::CustomAnswer(Action::PageDown),
            ),
            disabled: self.locked(),
        });
        Some(
            page::stack()
                .gap(px(space::XS))
                .children(pager)
                .children(ui.nothing_found(shown.found))
                .child(ui.models(Models {
                    id: "custom-answer-model",
                    rows,
                    disabled: self.locked(),
                })),
        )
    }

    /// Who receives the test and what it costs, before anything is sent.
    fn review(&self, settings: &CustomAnswerSettings) -> Div {
        let (panel, ui) = (self.panel, self.ui);
        let recipient = settings.endpoint.base_url.clone();
        let key = match authentication(&settings.endpoint) {
            Authentication::ApiKey => ui.tr(
                "The server receives your API key",
                "Сервер получит ваш ключ API",
            ),
            Authentication::NoKey => ui.tr("No key is sent", "Ключ не отправляется"),
        };
        let test = ui.tr(
            "Freely sends one short made-up question. The server may charge for it.",
            "Freely отправит один короткий придуманный вопрос. Сервер может взять за него плату.",
        );
        let sharing = ui.tr(
            "Later it receives your questions and the parts of a call they need.",
            "Потом он будет получать ваши вопросы и нужные для них фрагменты разговора.",
        );
        let title = ui.tr("Send a test request?", "Отправить пробный запрос?");
        let marker = ui.accessibility.map(|frame| {
            frame.marker(
                Target::CustomAnswerReview,
                title.into(),
                Some(format!(
                    "{recipient} · {}. {key}. {test} {sharing}",
                    settings.model
                )),
            )
        });
        let rows = vec![
            ui.told(
                Icon::Server,
                ui.tr("Server address", "Адрес сервера"),
                page::sentence(recipient),
                None,
            ),
            ui.told(
                Icon::Hint,
                ui.tr("Model", "Модель"),
                page::sentence(settings.model.clone()),
                None,
            ),
            ui.told(
                Icon::Key,
                ui.tr("API key", "Ключ API"),
                page::sentence(key),
                None,
            ),
        ];
        // What the test may cost is read before the details, also where
        // those need scrolling.
        let body = editor::body()
            .gap(px(space::L))
            .child(page::sentence(test))
            .child(ui.settings(rows))
            .child(editor::facts([(Icon::Cloud, sharing)]));
        let busy = panel.busy();
        let working = status_label(panel, ui.language)
            .filter(|(_, outcome, _)| *outcome == Outcome::Working)
            .map(|(_, _, copy)| {
                let (target, label) = self.result_name();
                (target, label, copy)
            });
        let back = Back {
            id: "custom-answer-edit",
            leaves: None,
            disabled: panel.awaiting_save_receipt(),
            choice: Choice::CustomAnswer(Action::Edit(panel.revision)),
        };
        let next = Next {
            id: "custom-answer-send-test",
            label: if busy {
                editor::checking(ui.language)
            } else {
                editor::test_and_connect(ui.language)
            },
            disabled: busy,
            choice: Choice::CustomAnswer(Action::ConfirmTest(panel.revision)),
        };
        editor::frame(
            page::headline(title).marker(marker),
            page::list("custom-answer-review-details", body),
            ui.water(back, Some(next), working, None),
        )
    }

    fn disconnect(&self) -> Div {
        let (panel, ui) = (self.panel, self.ui);
        let keyed = panel
            .saved
            .as_ref()
            .is_some_and(|saved| saved.endpoint.auth.credential_id().is_some());
        let lost = if keyed {
            ui.tr(
                "Freely forgets this server and removes its key from Keychain.",
                "Freely забудет этот сервер и удалит его ключ из Связки ключей.",
            )
        } else {
            ui.tr(
                "Freely forgets its address and model.",
                "Freely забудет его адрес и модель.",
            )
        };
        ui.question(Question {
            title: ui
                .tr("Disconnect this server?", "Отключить этот сервер?")
                .into(),
            body: format!("{lost} {}", editor::without_answers(ui.language)),
            confirm: Next {
                id: "custom-answer-confirm-disconnect",
                label: ui.tr("Disconnect", "Отключить"),
                disabled: false,
                choice: Choice::CustomAnswer(Action::ConfirmDisconnect(panel.revision)),
            },
            destructive: true,
            keep: (
                "custom-answer-cancel-disconnect",
                editor::keep_connection(ui.language),
                Choice::CustomAnswer(Action::CancelDisconnect),
            ),
            working: panel
                .disconnecting()
                .then(|| editor::disconnecting(ui.language).to_owned()),
        })
    }
}

/// Which key goes to the server, and where Freely keeps it.
pub(super) fn key_note(panel: &CustomAnswers, language: MeetingLanguage) -> &'static str {
    if panel.staged.is_some() {
        text(
            language,
            "Entered for this address. Paste another key to replace it.",
            "Введён для этого адреса. Чтобы заменить, вставьте другой ключ.",
        )
    } else if panel.use_saved_key
        // Nobody should keep a key the server refused.
        && !panel.rejected()
        && panel
            .saved
            .as_ref()
            .is_some_and(|saved| saved.endpoint.auth.credential_id().is_some())
    {
        text(
            language,
            "Saved in Keychain. Leave this empty to keep it.",
            "Хранится в Связке ключей. Чтобы оставить его, не заполняйте поле.",
        )
    } else {
        text(
            language,
            "Goes to this server only. Freely keeps it in Keychain.",
            "Уходит только на этот сервер. Freely хранит его в Связке ключей.",
        )
    }
}

/// What the editor has to say, and the part of the form it is about.
pub(super) fn status_label(
    panel: &CustomAnswers,
    language: MeetingLanguage,
) -> Option<(Part, Outcome, String)> {
    let tr = |english, russian| text(language, english, russian);
    let refused = match &panel.status {
        // The saved way to sign in, for as long as the form still shows it.
        Status::Editing => {
            panel.rejected()
                && panel
                    .saved
                    .as_ref()
                    .map(|saved| authentication(&saved.endpoint))
                    == panel.authentication
        }
        // Another refusal with a key names its cause below.
        Status::Error(Failure::Connection(issue)) => {
            panel.authentication == Some(Authentication::NoKey) && issue.access_denied()
        }
        _ => false,
    };
    if refused {
        let copy = if panel.authentication == Some(Authentication::NoKey) {
            tr(
                "The server wants a key. Check the address or choose API key.",
                "Сервер требует ключ. Проверьте адрес или выберите «Ключ API».",
            )
        } else {
            tr(
                "The server refused this key. Enter another one.",
                "Сервер отклонил этот ключ. Введите другой.",
            )
        };
        return Some((Part::Key, Outcome::Failed, copy.into()));
    }
    let working = |copy: &str| Some((Part::Model, Outcome::Working, copy.to_owned()));
    let copy = match &panel.status {
        Status::Editing | Status::Reviewing(_) | Status::Saved | Status::Disconnected => {
            return None
        }
        Status::LoadingModels => {
            return working(tr(
                "Asking the server for its models…",
                "Получаем список моделей…",
            ))
        }
        Status::Verifying(_) => {
            return working(tr(
                "Asking a short test question…",
                "Задаём короткий пробный вопрос…",
            ))
        }
        Status::Saving { .. } => return working(tr("Saving…", "Сохраняем…")),
        Status::UnusedKey { again, .. } => {
            let copy = editor::unused_key(*again, language);
            return Some((Part::Settings, Outcome::Attention, copy.into()));
        }
        Status::KeyRemoved => {
            let copy = editor::unused_key_removed(language);
            return Some((Part::Settings, Outcome::Done, copy.into()));
        }
        Status::Reload => {
            return Some((
                Part::Settings,
                Outcome::Attention,
                crate::view::reload_copy(false, language)
                .into(),
            ))
        }
        Status::Error(error) => match error {
            Failure::Connection(Issue::Authentication) => tr(
                "The server didn't accept this key. Check it and try again.",
                "Сервер не принял этот ключ. Проверьте его и повторите попытку.",
            ),
            // It may be on this Mac or in the office, so the internet is not
            // the only suspect.
            Failure::Connection(Issue::Unreachable) => tr(
                "The server didn't respond. Check its address and your internet connection, then try again.",
                "Сервер не ответил. Проверьте его адрес и интернет и повторите попытку.",
            ),
            Failure::Connection(issue) => {
                freely_desktop::answer_check::message(*issue, language == MeetingLanguage::Russian)
            }
            Failure::Changed => tr(
                "Answer settings changed elsewhere. Refresh settings, then try again.",
                "Настройки ответов изменились. Обновите настройки и повторите попытку.",
            ),
            Failure::Address => tr(
                "Enter the full address, starting with https://. On this Mac, http:// works too.",
                "Введите полный адрес, начиная с https://. На этом Mac подойдёт и http://.",
            ),
            Failure::Authentication => tr("Choose how to connect.", "Выберите способ подключения."),
            Failure::Key => tr(
                "Enter the API key for this address.",
                "Введите ключ API для этого адреса.",
            ),
            Failure::Model => tr(
                "Enter an exact model ID, or show the models and choose one.",
                "Введите точный ID модели или нажмите «Показать модели» и выберите одну.",
            ),
            Failure::ModelUnavailable => tr(
                "The server's list doesn't include this exact model ID. Show the models and choose one.",
                "В списке сервера нет этого точного ID. Нажмите «Показать модели» и выберите одну.",
            ),
            Failure::Catalogue => tr(
                "The server didn't return a model list. Check the address and key, then try again.",
                "Сервер не вернул список моделей. Проверьте адрес и ключ и повторите попытку.",
            ),
            Failure::Verification => tr(
                "This server couldn't answer with the exact model. Check the model ID and try again.",
                "Сервер не смог ответить выбранной моделью. Проверьте ID модели и повторите попытку.",
            ),
            Failure::Vault => tr(
                "Freely couldn't open the key in Keychain. Unlock Keychain and try again.",
                "Freely не удалось открыть ключ в Связке ключей. Разблокируйте её и повторите попытку.",
            ),
            Failure::Publication => tr(
                "The settings couldn't be saved. Try again.",
                "Не удалось сохранить настройки ответов. Повторите попытку.",
            ),
            Failure::Worker => tr(
                "The connection check couldn't start. Try again.",
                "Не удалось запустить проверку подключения. Повторите попытку.",
            ),
        },
    };
    let part = match &panel.status {
        Status::Error(error) => error.part(),
        _ => Part::Settings,
    };
    Some((part, Outcome::Failed, copy.to_owned()))
}
