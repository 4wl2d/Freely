//! The pages of the ChatGPT plan editor: sign in, allow the plan, choose the
//! model, and the saved connection.
use super::editor::{self, Back, Editor, Model, Models, Next, Outcome, Pager, Question};
use super::{AccountAction, Action, ChatGptSettingsPanel, Failure, Notice, Operation, Step};
use crate::native::meeting_accessibility::{Choice, Target};
use crate::native::provider_fields::ProviderFields;
use crate::preparation::page::{self, Water};
use crate::view::text;
use freely_desktop::icons::Icon;
use freely_desktop::kit::Role;
use freely_desktop::theme::space;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, AnyElement, Div, SharedString};

pub(crate) fn render(
    settings: &ChatGptSettingsPanel,
    ui: Editor<'_>,
    fields: &ProviderFields,
) -> Div {
    let pages = Pages {
        settings,
        ui,
        fields,
    };
    match settings.step() {
        Step::Blocked => pages.blocked(),
        Step::Start => pages.start(),
        Step::Browser => pages.browser(),
        Step::Accounts => pages.accounts(),
        Step::Keychain => pages.keychain(),
        Step::SignInAgain => pages.sign_in_again(),
        Step::Approve => pages.approve(),
        Step::Models => pages.models(),
        Step::Connection => pages.connection(),
        Step::Disconnect => pages.disconnect(),
    }
}

struct Pages<'a> {
    settings: &'a ChatGptSettingsPanel,
    ui: Editor<'a>,
    fields: &'a ProviderFields,
}

impl Pages<'_> {
    fn busy(&self) -> bool {
        self.settings.pending.is_some()
    }

    fn back(&self) -> Back {
        let settings = self.settings;
        let first = self.busy()
            || matches!(
                settings.step(),
                Step::Blocked | Step::Start | Step::Connection
            )
            || (settings.step() == Step::Accounts && settings.selected.is_none());
        Back {
            id: "chatgpt-settings-back",
            leaves: first.then_some(settings.origin),
            disabled: settings.saving(),
            choice: Choice::ChatGpt(Action::Back),
        }
    }

    fn step(&self, id: &'static str, label: &'static str, action: Action) -> Next {
        Next {
            id,
            label,
            disabled: self.busy(),
            choice: Choice::ChatGpt(action),
        }
    }

    /// A step for the account the page is about.
    fn scoped(&self, action: AccountAction) -> Action {
        match &self.settings.focused_account {
            Some(account) => Action::ForAccount(account.clone(), action),
            None => Action::Refresh,
        }
    }

    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        role: Role,
        glyph: Option<Icon>,
        action: Action,
    ) -> gpui::Stateful<Div> {
        self.ui
            .button(id, label, role, glyph, self.busy(), Choice::ChatGpt(action))
    }

    fn result_name(&self) -> (Target, &'static str) {
        (
            Target::ChatGptStatus,
            self.ui.tr("ChatGPT connection", "Подключение ChatGPT"),
        )
    }

    fn working(&self) -> Option<(Target, &'static str, String)> {
        let operation = &self.settings.pending.as_ref()?.operation;
        let (target, label) = self.result_name();
        Some((
            target,
            label,
            working_label(operation, self.ui.language).to_owned(),
        ))
    }

    /// How the last step ended, with the control that settles it.
    fn result(&self) -> Option<Div> {
        let ui = self.ui;
        let notice = self.settings.notice.filter(|_| !self.busy())?;
        // The connection page has its own row for the limits.
        let limits = self.settings.step() == Step::Connection;
        let fix: Option<AnyElement> = match notice {
            Notice::Failed(Failure::Changed | Failure::PlanFinishing | Failure::Settings) => Some(
                self.button(
                    "chatgpt-refresh",
                    ui.tr("Refresh accounts", "Обновить аккаунты"),
                    Role::Secondary,
                    Some(Icon::Refresh),
                    Action::Refresh,
                )
                .into_any_element(),
            ),
            Notice::Failed(Failure::RateLimited | Failure::GenerationFailed) if !limits => Some(
                self.button(
                    "chatgpt-usage",
                    ui.tr("Usage limits", "Лимиты"),
                    Role::Secondary,
                    Some(Icon::External),
                    Action::ManageUsage,
                )
                .into_any_element(),
            ),
            _ => None,
        };
        Some(ui.status(
            self.result_name(),
            notice_outcome(notice),
            notice_label(notice, ui.language).to_owned(),
            fix,
        ))
    }

    fn page(
        &self,
        id: &'static str,
        headline: page::Headline,
        body: Div,
        next: Option<Next>,
        reason: Option<&'static str>,
    ) -> Div {
        editor::frame(
            headline,
            page::list(id, body),
            self.ui.water(self.back(), next, self.working(), reason),
        )
    }

    fn blocked(&self) -> Div {
        let ui = self.ui;
        let copy = ui.tr(
            "Freely couldn't verify its helpers. Reinstall the complete app from GitHub, or choose another way to connect AI.",
            "Не удалось проверить компоненты Freely. Переустановите приложение целиком из релиза на GitHub или выберите другой способ подключить ИИ.",
        );
        self.page(
            "chatgpt-blocked",
            page::headline(ui.tr(
                "This copy can't sign in to ChatGPT",
                "Эта копия не может войти в ChatGPT",
            ))
            .trouble(),
            editor::body().child(ui.read(
                page::sentence(copy),
                Target::ChatGptDisclosure,
                ui.tr("ChatGPT plan", "План ChatGPT"),
                copy.into(),
            )),
            None,
            None,
        )
    }

    /// Before the first sign-in: what it does, and what the plan pays for.
    fn start(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let facts = [
            (
                Icon::External,
                ui.tr(
                    "You sign in to ChatGPT in your browser and allow Freely to use your plan.",
                    "Вы войдёте в ChatGPT в браузере и разрешите Freely использовать ваш план.",
                ),
            ),
            (
                Icon::Cloud,
                ui.tr(
                    "ChatGPT receives the parts of a call an answer needs.",
                    "ChatGPT получает фрагменты разговора, нужные для ответа.",
                ),
            ),
            (
                Icon::Lock,
                ui.tr(
                    "Freely keeps the sign-in in Keychain on this Mac.",
                    "Freely хранит данные входа в Связке ключей на этом Mac.",
                ),
            ),
        ];
        let copy = facts.map(|(_, copy)| copy).join(" ");
        let mut body = editor::body().children(self.result()).child(ui.read(
            editor::facts(facts),
            Target::ChatGptDisclosure,
            ui.tr("ChatGPT plan", "План ChatGPT"),
            copy,
        ));
        let (title, next) = match settings.registration_prompt {
            Some(request) => {
                body = body.child(self.forget_registration(request));
                (
                    ui.tr("Finish signing in to ChatGPT", "Завершите вход в ChatGPT"),
                    self.step(
                        "chatgpt-resume-sign-in",
                        ui.tr("Resume sign-in", "Продолжить вход"),
                        Action::ResumePending(request),
                    ),
                )
            }
            None => (
                ui.tr("Use your ChatGPT plan", "Используйте свой план ChatGPT"),
                self.step(
                    "chatgpt-sign-in",
                    ui.tr("Continue with ChatGPT", "Продолжить с ChatGPT"),
                    Action::NewAccount,
                ),
            ),
        };
        self.page(
            "chatgpt-start",
            page::headline(title),
            body,
            Some(next),
            None,
        )
    }

    fn forget_registration(&self, request: u64) -> Div {
        div().flex().child(page::whole(
            self.button(
                "chatgpt-remove-pending",
                self.ui.tr("Remove this sign-in", "Удалить этот вход"),
                Role::DestructiveQuiet,
                None,
                Action::RemovePendingRegistration(request),
            )
            .ml(gpui::rems(-0.625)),
        ))
    }

    /// The browser has the next step. This page says which, and lets go.
    fn browser(&self) -> Div {
        let ui = self.ui;
        let Some(pending) = &self.settings.pending else {
            return div();
        };
        let Operation::SignIn {
            browser_opened,
            cancelling,
            ..
        } = pending.operation
        else {
            return div();
        };
        let opening = !browser_opened && !cancelling;
        let title = if opening {
            ui.tr("Opening your browser…", "Открываем браузер…")
        } else {
            ui.tr("Finish in your browser", "Завершите вход в браузере")
        };
        let cancel = ui.tr("Cancel sign-in", "Отменить вход");
        let back = ui.wire(
            page::way_back("chatgpt-cancel-sign-in", cancel, cancelling),
            "chatgpt-cancel-sign-in",
            cancel,
            crate::native::meeting_accessibility::ControlState::button(),
            cancelling,
            Choice::ChatGpt(Action::CancelSignIn(pending.id)),
        );
        let body = editor::body().child(editor::steps([
            ui.tr("Sign in to ChatGPT", "Войдите в ChatGPT"),
            ui.tr(
                "Allow Freely to use your plan",
                "Разрешите Freely использовать ваш план",
            ),
            ui.tr(
                "Come back here. Freely goes on by itself",
                "Вернитесь сюда. Freely продолжит сам",
            ),
        ]));
        let (target, label) = self.result_name();
        let mut headline = page::headline(title);
        let mut water = Water::default();
        // Until the browser shows, the headline alone says what happens.
        if opening {
            headline = headline.marker(ui.result(target, label, title));
        } else if let Some((target, label, copy)) = self.working() {
            let marker = ui.result(target, label, &copy);
            water = water.promise(copy, marker);
        }
        editor::frame(
            headline,
            page::list("chatgpt-browser", body),
            water.lead(Some(back)),
        )
    }

    fn accounts(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let mut rows =
            editor::choices().children(settings.accounts.iter().enumerate().map(|(index, id)| {
                let (title, detail) = settings.account_label(index, id, ui.language);
                // The account whose model answers says so.
                let used = settings
                    .owns_saved_model(id)
                    .then(|| ui.tr("In use", "Используется").to_owned());
                let detail = [used, detail].into_iter().flatten().collect::<Vec<_>>();
                ui.opens(
                    format!("chatgpt-account-{index}"),
                    title,
                    (!detail.is_empty()).then(|| detail.join(" · ").into()),
                    self.busy(),
                    Choice::ChatGpt(Action::Profile(id.clone())),
                )
            }));
        let mut forget = None;
        rows = match settings.registration_prompt {
            Some(request) => {
                forget = Some(self.forget_registration(request));
                rows.child(ui.opens(
                    "chatgpt-resume-sign-in",
                    ui.tr("Resume sign-in", "Продолжить вход"),
                    Some(ui.tr("It was not finished", "Он не был завершён").into()),
                    self.busy(),
                    Choice::ChatGpt(Action::ResumePending(request)),
                ))
            }
            None => rows.child(
                ui.opens(
                    "chatgpt-sign-in",
                    ui.tr("Another account", "Другой аккаунт"),
                    Some(
                        ui.tr("Sign in with your browser", "Вход через браузер")
                            .into(),
                    ),
                    self.busy(),
                    Choice::ChatGpt(Action::NewAccount),
                ),
            ),
        };
        self.page(
            "chatgpt-accounts",
            page::headline(ui.tr("Which ChatGPT account?", "Какой аккаунт ChatGPT?")),
            editor::body()
                .gap(px(space::L))
                .children(self.result())
                .child(rows)
                .children(forget),
            None,
            None,
        )
    }

    fn keychain(&self) -> Div {
        let ui = self.ui;
        let (target, label) = self.result_name();
        let copy = notice_label(Notice::Failed(Failure::Vault), ui.language);
        self.page(
            "chatgpt-keychain-page",
            page::headline(ui.tr("Unlock the saved sign-in", "Откройте сохранённый вход"))
                .trouble(),
            editor::body()
                .children(self.identity().map(page::sentence))
                .child(ui.read(page::sentence(copy), target, label, copy.into()))
                .child(self.account_buttons(true)),
            Some(self.step(
                "chatgpt-keychain",
                ui.tr("Ask for Keychain access", "Запросить доступ"),
                self.scoped(AccountAction::RequestKeychainAccess),
            )),
            None,
        )
    }

    fn sign_in_again(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let refused = settings
            .profile
            .as_ref()
            .is_some_and(|profile| !profile.permission);
        let copy = if refused {
            ui.tr(
                "This account didn't allow Freely to use its plan. Sign in again and allow it.",
                "Этот аккаунт не разрешил Freely использовать план. Войдите снова и разрешите.",
            )
        } else {
            ui.tr(
                "You sign in to ChatGPT in your browser.",
                "Вход в ChatGPT откроется в браузере.",
            )
        };
        let headline = page::headline(ui.tr("Sign in to ChatGPT again", "Войдите в ChatGPT снова"));
        self.page(
            "chatgpt-sign-in-again",
            headline,
            editor::body()
                .children(self.identity().map(page::sentence))
                .children(self.result())
                .child(ui.read(
                    page::sentence(copy),
                    Target::ChatGptPlan,
                    ui.tr("ChatGPT plan use", "Использование плана ChatGPT"),
                    copy.into(),
                ))
                .child(self.account_buttons(false)),
            Some(self.step(
                "chatgpt-reauthorize",
                ui.tr("Sign in again", "Войти снова"),
                self.scoped(AccountAction::Reauthorize),
            )),
            None,
        )
    }

    fn approve(&self) -> Div {
        let ui = self.ui;
        // The whole agreement in one place: what it costs and what is sent.
        let copy = ui.tr(
            "Answers and tests count toward this account's plan limits. ChatGPT receives the parts of a call an answer needs.",
            "Ответы и проверки расходуют лимиты плана этого аккаунта. ChatGPT получает фрагменты разговора, нужные для ответа.",
        );
        let page = self.page(
            "chatgpt-approval",
            page::headline(ui.tr(
                "Use this plan for answers?",
                "Использовать этот план для ответов?",
            )),
            editor::body()
                .children(self.identity().map(page::sentence))
                .children(self.result())
                .child(ui.read(
                    page::sentence(copy),
                    Target::ChatGptPlan,
                    ui.tr("ChatGPT plan use", "Использование плана ChatGPT"),
                    copy.into(),
                ))
                .child(self.account_buttons(true)),
            Some(self.step(
                "chatgpt-approve",
                ui.tr("Allow plan use", "Разрешить"),
                self.scoped(AccountAction::Approve),
            )),
            None,
        );
        // Permission is given by a press on its own button, never by a Return
        // that was meant for the page before.
        ui.on_return.note(None);
        page
    }

    /// Whether the page is about the account whose model answers.
    fn in_use(&self) -> bool {
        self.settings
            .focused_account
            .as_ref()
            .is_some_and(|account| self.settings.owns_saved_model(account))
    }

    /// Who is signed in, as ChatGPT names them.
    fn identity(&self) -> Option<String> {
        let settings = self.settings;
        let account = settings.focused_account.as_ref()?;
        let index = settings.accounts.iter().position(|id| id == account)?;
        let (name, email) = settings.account_label(index, account, self.ui.language);
        Some(match email {
            Some(email) => format!("{name} · {email}"),
            None => name,
        })
    }

    /// What belongs to the account rather than to the step.
    fn account_buttons(&self, sign_in: bool) -> Div {
        let ui = self.ui;
        div()
            .flex()
            .flex_wrap()
            .gap(px(space::M))
            .ml(gpui::rems(-0.625))
            .children(sign_in.then(|| {
                page::whole(self.button(
                    "chatgpt-reauthorize",
                    ui.tr("Sign in again", "Войти снова"),
                    Role::Quiet,
                    None,
                    self.scoped(AccountAction::Reauthorize),
                ))
            }))
            .child(page::whole(self.button(
                "chatgpt-disconnect",
                ui.tr("Disconnect…", "Отключить…"),
                Role::DestructiveQuiet,
                None,
                self.scoped(AccountAction::Disconnect),
            )))
    }

    fn models(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let models = settings.catalog.as_deref().unwrap_or_default();
        let empty = settings.catalog.is_some() && models.is_empty();
        let plan = if empty {
            ui.tr(
                "ChatGPT offers this account nothing to answer with. Sign in with another one, or try again later.",
                "ChatGPT не предлагает этому аккаунту ни одной модели. Войдите в другой или повторите позже.",
            )
        } else {
            ui.tr(
                "Freely tests the model with one short made-up question. It counts toward your plan limits.",
                "Freely проверит модель одним коротким придуманным вопросом. Он расходует лимит плана.",
            )
        };
        let choosing = editor::choosing(models.len(), settings.selected.is_some(), ui.language);
        let plan = [Some(plan), choosing]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let shown = settings.shelf.shown(&settings.names());
        let rows = shown
            .rows
            .iter()
            .map(|&index| {
                let model = &models[index];
                Model {
                    index,
                    name: model.display_name.clone(),
                    detail: exact_name(&model.display_name, &model.slug).map(SharedString::from),
                    selected: settings.model.as_ref() == Some(&model.slug),
                    choice: Choice::ChatGpt(self.scoped(AccountAction::Model(model.slug.clone()))),
                }
            })
            .collect();
        let turn = |page| Choice::ChatGpt(self.scoped(AccountAction::Page(page)));
        let pager = ui.pager(Pager {
            page: shown.page,
            len: shown.found,
            previous: ("chatgpt-prev", turn(shown.page.saturating_sub(1))),
            next: ("chatgpt-next", turn(shown.page + 1)),
            disabled: self.busy(),
        });
        let body = editor::body()
            .gap(px(space::L))
            .child(
                ui.read(
                    page::sentence(plan.clone()),
                    Target::ChatGptPlan,
                    ui.tr("ChatGPT plan use", "Использование плана ChatGPT"),
                    self.identity()
                        .map_or(plan.clone(), |who| format!("{who}. {plan}")),
                ),
            )
            .children(self.result())
            .children(ui.search(
                self.fields,
                &settings.shelf,
                models.len(),
                false,
                self.busy(),
            ))
            .children(pager)
            .children(ui.nothing_found(shown.found).filter(|_| !models.is_empty()))
            .child(ui.models(Models {
                id: "chatgpt-model",
                rows,
                disabled: self.busy(),
            }))
            // The connection page has them for the account that answers.
            .when(!self.in_use(), |body| {
                body.child(
                    page::stack()
                        .gap(px(space::S))
                        .children(self.identity().map(page::sentence))
                        .child(self.account_buttons(true)),
                )
            });
        let next = if models.is_empty() {
            Next {
                label: if self.busy() {
                    editor::checking(ui.language)
                } else if settings.model_lost() {
                    ui.tr("Choose a model", "Выбрать модель")
                } else {
                    ui.tr("Try again", "Повторить")
                },
                ..self.step("chatgpt-catalog", "", self.scoped(AccountAction::Catalog))
            }
        } else {
            let chosen = settings.model.clone().filter(|_| settings.plan_approved());
            Next {
                id: "chatgpt-verify-and-select",
                label: if self.busy() {
                    editor::checking(ui.language)
                } else {
                    editor::use_model(ui.language)
                },
                disabled: self.busy() || chosen.is_none(),
                choice: Choice::ChatGpt(match chosen {
                    Some(slug) => self.scoped(AccountAction::Verify(slug)),
                    None => Action::Refresh,
                }),
            }
        };
        let reason = (!models.is_empty() && settings.model.is_none())
            .then(|| ui.tr("Choose a model", "Выберите модель"));
        editor::frame(
            page::headline(if empty {
                editor::no_models(ui.language)
            } else {
                editor::which_model(ui.language)
            }),
            // Another page of models starts at its top.
            page::list("chatgpt-models", body).track_scroll(&settings.list),
            ui.water(self.back(), Some(next), self.working(), reason),
        )
    }

    fn connection(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let Some(saved) = settings.selected.as_ref() else {
            return div();
        };
        let rejected = settings.rejected();
        let headline = page::headline(if rejected {
            ui.tr("ChatGPT needs you again", "ChatGPT снова ждёт вас")
        } else {
            ui.tr("Connected to ChatGPT", "ChatGPT подключён")
        });
        let headline = if rejected {
            headline.trouble()
        } else {
            headline
        };
        let locked = self.busy() || settings.focused_account.is_none();
        // The headline says that it refused, so this says why and the way
        // out. A meeting that was refused leaves both reasons open.
        let model_lost = rejected && settings.model_lost();
        let sharing = if let (true, Some(notice)) = (model_lost, settings.notice) {
            notice_label(notice, ui.language)
        } else if rejected && matches!(settings.notice, Some(Notice::Failed(_))) {
            ui.tr(
                "Your model and plan stay as they are.",
                "Модель и план остаются прежними.",
            )
        } else if rejected {
            ui.tr(
                "It refused this sign-in or this model. Sign in again, or choose another model.",
                "Он отклонил этот вход или эту модель. Войдите снова или выберите другую модель.",
            )
        } else {
            ui.tr(
                "ChatGPT receives the parts of a call an answer needs. Answers count toward your plan limits.",
                "ChatGPT получает фрагменты разговора, нужные для ответов. Ответы расходуют лимиты плана.",
            )
        };
        // Beside what is being read: the accounts, or one account's models.
        let mut asking = self.working().map(|(target, label, copy)| {
            ui.status((target, label), Outcome::Working, copy, None)
                .into_any_element()
        });
        let accounts = matches!(
            settings.pending.as_ref().map(|pending| &pending.operation),
            Some(Operation::Inspect)
        );
        let reading_accounts = asking.take_if(|_| accounts);
        let account = self
            .identity()
            .unwrap_or_else(|| ui.tr("Not read yet", "Ещё не прочитан").to_owned());
        let rows = vec![
            ui.setting(
                "chatgpt-catalog",
                Icon::Hint,
                ui.tr("Model", "Модель"),
                &saved.model_slug,
                asking,
                locked,
                Choice::ChatGpt(Action::Profile(saved.account_id.clone())),
            ),
            ui.setting(
                "chatgpt-accounts",
                Icon::You,
                ui.tr("Account", "Аккаунт"),
                &account,
                reading_accounts,
                locked,
                Choice::ChatGpt(Action::Accounts),
            ),
            ui.setting(
                "chatgpt-usage",
                Icon::External,
                ui.tr("Usage limits", "Лимиты"),
                ui.tr(
                    "Opens ChatGPT in your browser",
                    "Откроется ChatGPT в браузере",
                ),
                None,
                self.busy(),
                Choice::ChatGpt(Action::ManageUsage),
            ),
        ];
        let body = editor::body()
            .gap(px(space::L))
            .child(ui.read(
                page::sentence(sharing),
                Target::ChatGptSavedModel,
                ui.tr("Saved ChatGPT model", "Сохранённая модель ChatGPT"),
                format!("{}. {sharing}", saved.model_slug),
            ))
            .children(self.result().filter(|_| !model_lost))
            .child(ui.settings(rows))
            .when(settings.focused_account.is_some(), |body| {
                body.child(self.account_buttons(!rejected || model_lost))
            });
        let next = (rejected && settings.focused_account.is_some()).then(|| {
            if model_lost {
                self.step(
                    "chatgpt-choose-model",
                    ui.tr("Choose a model", "Выбрать модель"),
                    Action::Profile(saved.account_id.clone()),
                )
            } else {
                self.step(
                    "chatgpt-reauthorize",
                    ui.tr("Sign in again", "Войти снова"),
                    self.scoped(AccountAction::Reauthorize),
                )
            }
        });
        editor::frame(
            headline,
            page::list("chatgpt-connection", body),
            ui.water(self.back(), next, None, None),
        )
    }

    fn disconnect(&self) -> Div {
        let ui = self.ui;
        let saved = self.in_use();
        let who = self.identity().unwrap_or_default();
        ui.question(Question {
            title: ui
                .tr(
                    "Disconnect this ChatGPT account?",
                    "Отключить этот аккаунт ChatGPT?",
                )
                .into(),
            body: format!(
                "{who}\n{} {}",
                ui.tr(
                    "Freely removes its sign-in from Keychain and asks ChatGPT to revoke the access.",
                    "Freely удалит данные входа из Связки ключей и попросит ChatGPT отозвать доступ.",
                ),
                if saved {
                    editor::without_answers(ui.language)
                } else {
                    ui.tr(
                        "Your current AI connection stays as it is.",
                        "Текущее подключение ИИ не изменится.",
                    )
                }
            ),
            confirm: Next {
                id: "chatgpt-confirm-disconnect",
                label: ui.tr("Disconnect", "Отключить"),
                disabled: false,
                choice: Choice::ChatGpt(self.scoped(AccountAction::ConfirmDisconnect)),
            },
            destructive: true,
            keep: (
                "chatgpt-cancel-disconnect",
                editor::keep_connection(ui.language),
                Choice::ChatGpt(self.scoped(AccountAction::CancelDisconnect)),
            ),
            working: self
                .busy()
                .then(|| editor::disconnecting(ui.language).to_owned()),
        })
    }
}

/// The model's exact name, unless it only spells the first one differently,
/// as in GPT-6 mini and gpt-6-mini.
pub(super) fn exact_name(name: &str, slug: &str) -> Option<String> {
    let letters = |name: &str| {
        name.chars()
            .filter(|letter| letter.is_alphanumeric() || *letter == '.')
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    (letters(name) != letters(slug)).then(|| slug.to_owned())
}

fn working_label(operation: &Operation, language: MeetingLanguage) -> &'static str {
    let tr = |en, ru| text(language, en, ru);
    match operation {
        Operation::SignIn {
            cancelling: true, ..
        } => tr("Cancelling sign-in…", "Отменяем вход…"),
        Operation::SignIn {
            browser_opened: true,
            ..
        } => tr("Waiting for your browser…", "Ждём браузер…"),
        Operation::SignIn { .. } => tr("Preparing the sign-in…", "Готовим вход…"),
        Operation::Verify { .. } => tr(
            "Asking a short test question…",
            "Задаём короткий пробный вопрос…",
        ),
        Operation::Catalog(_) => tr("Asking ChatGPT for its models…", "Получаем список моделей…"),
        Operation::Inspect => tr("Reading your accounts…", "Читаем аккаунты…"),
        Operation::Profile(_) => tr("Opening the account…", "Открываем аккаунт…"),
        Operation::Approve(_) => tr("Saving…", "Сохраняем…"),
        Operation::Disconnect(_) => editor::disconnecting(language),
        Operation::CancelRegistration => tr("Removing the sign-in…", "Удаляем вход…"),
    }
}

fn notice_label(notice: Notice, language: MeetingLanguage) -> &'static str {
    let tr = |en, ru| text(language, en, ru);
    match notice {
        Notice::BrowserUnavailable => tr(
            "Freely couldn't open your browser. Try again.",
            "Freely не удалось открыть браузер. Повторите попытку.",
        ),
        Notice::Cancelled => tr("The sign-in was cancelled.", "Вход отменён."),
        // The editor closes on this one, and the setup shows the model.
        Notice::Selected => tr("Connected to ChatGPT.", "ChatGPT подключён."),
        Notice::CleanupWarning => tr(
            "ChatGPT is selected. The previous answer API key may still be stored in Keychain.",
            "Выбрана модель ChatGPT. Прежний ключ API ответов может оставаться в Связке ключей.",
        ),
        Notice::Disconnected(true) => tr(
            "Disconnected and revoked in ChatGPT.",
            "ChatGPT отключён, доступ отозван.",
        ),
        Notice::Disconnected(false) => tr(
            "Disconnected here. ChatGPT may still allow Freely, so remove it in ChatGPT settings.",
            "На этом Mac подключение удалено. В ChatGPT разрешение могло остаться: удалите Freely в его настройках.",
        ),
        Notice::Failed(Failure::SignInRequired) => tr(
            "Sign in to this ChatGPT account again.",
            "Войдите в этот аккаунт ChatGPT снова.",
        ),
        Notice::Failed(Failure::SignedBuildRequired) => tr(
            "A ChatGPT plan needs the complete Freely app. Install it from the release page.",
            "План ChatGPT работает только в полной сборке Freely. Установите её со страницы выпусков.",
        ),
        Notice::Failed(Failure::Denied) => tr(
            "ChatGPT sign-in was declined. Sign in again to continue.",
            "Вход в ChatGPT отклонён. Чтобы продолжить, войдите снова.",
        ),
        Notice::Failed(Failure::ClientRejected) => tr(
            "ChatGPT rejected this sign-in. Remove it if it is still listed, then start a new one.",
            "ChatGPT отклонил этот вход. Удалите его, если он ещё в списке, и начните новый.",
        ),
        Notice::Failed(Failure::TimedOut) => tr(
            "The ChatGPT request timed out. Try again.",
            "Время ожидания ответа ChatGPT истекло. Повторите попытку.",
        ),
        Notice::Failed(Failure::InvalidIdentity) => tr(
            "ChatGPT couldn't confirm this sign-in. Sign in again with the account you chose.",
            "Не удалось подтвердить вход. Войдите снова в выбранный аккаунт.",
        ),
        Notice::Failed(Failure::SignOutPending) => tr(
            "Choose Disconnect to finish signing out, then sign in again.",
            "Нажмите «Отключить», чтобы завершить выход, затем войдите снова.",
        ),
        Notice::Failed(Failure::AccessDenied) => tr(
            "ChatGPT denied access. Check your plan, or choose another model.",
            "ChatGPT отказал в доступе. Проверьте план или выберите другую модель.",
        ),
        Notice::Failed(Failure::ModelUnavailable) => tr(
            "This account can't use this model. Choose another one.",
            "Эта модель недоступна этому аккаунту. Выберите другую.",
        ),
        Notice::Failed(Failure::Verification) => tr(
            "The test ended without a complete answer. Try again or choose another model.",
            "Проверка завершилась без полного ответа. Повторите попытку или выберите другую модель.",
        ),
        Notice::Failed(Failure::RequestRejected) => tr(
            "ChatGPT rejected the test question. Choose another model.",
            "ChatGPT отклонил пробный вопрос. Выберите другую модель.",
        ),
        Notice::Failed(Failure::MalformedStream) => tr(
            "Freely couldn't read the response from ChatGPT. Try another model.",
            "Freely не удалось прочитать ответ ChatGPT. Попробуйте другую модель.",
        ),
        Notice::Failed(Failure::GenerationFailed) => tr(
            "ChatGPT couldn't generate the test answer. Check usage limits or try again later.",
            "ChatGPT не смог ответить на тестовый запрос. Проверьте лимиты или повторите попытку позже.",
        ),
        Notice::Failed(Failure::Settings) => tr(
            "Freely couldn't read or save your settings. Reopen settings and check the saved model.",
            "Не удалось прочитать или сохранить настройки. Откройте настройки ещё раз и проверьте сохранённую модель.",
        ),
        Notice::Failed(Failure::PermissionMissing) => tr(
            "This account didn't allow Freely to use its plan.",
            "Этот аккаунт не разрешил Freely использовать план.",
        ),
        Notice::Failed(Failure::ApprovalRequired) => tr(
            "Approve use of this ChatGPT plan.",
            "Подтвердите использование этого плана ChatGPT.",
        ),
        Notice::Failed(Failure::RateLimited) => tr(
            "This ChatGPT plan reached a limit. Try again shortly.",
            "Достигнут лимит плана ChatGPT. Повторите попытку позже.",
        ),
        Notice::Failed(Failure::Connection) => tr(
            "Freely couldn't reach ChatGPT. Check your internet connection and try again.",
            "Не удалось связаться с ChatGPT. Проверьте интернет и повторите попытку.",
        ),
        Notice::Failed(Failure::CallbackUnavailable) => tr(
            "Freely couldn't get ready for the sign-in. Close other sign-in pages and try again.",
            "Freely не удалось подготовиться ко входу. Закройте другие страницы входа и повторите попытку.",
        ),
        Notice::Failed(Failure::Vault) => tr(
            "Freely couldn't open this account's sign-in in Keychain. macOS will ask for your permission.",
            "Не удалось открыть данные входа этого аккаунта в Связке ключей. macOS спросит разрешения.",
        ),
        Notice::Failed(Failure::PlanFinishing) => tr(
            "ChatGPT is finishing work from the previous meeting. Refresh accounts in a moment.",
            "ChatGPT завершает работу с предыдущей встречей. Обновите аккаунты через несколько секунд.",
        ),
        Notice::Failed(Failure::Changed) => tr(
            "The account or answer connection changed. Refresh and try again.",
            "Аккаунт или подключение изменились. Обновите данные и повторите попытку.",
        ),
        Notice::Failed(Failure::Other) => tr(
            "ChatGPT couldn't do this. Try again.",
            "Не удалось выполнить действие ChatGPT. Повторите попытку.",
        ),
    }
}

fn notice_outcome(notice: Notice) -> Outcome {
    match notice {
        Notice::Selected | Notice::Disconnected(true) => Outcome::Done,
        Notice::Cancelled => Outcome::Note,
        Notice::CleanupWarning | Notice::Disconnected(false) => Outcome::Attention,
        Notice::BrowserUnavailable | Notice::Failed(_) => Outcome::Failed,
    }
}
