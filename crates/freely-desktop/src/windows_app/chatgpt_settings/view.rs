//! The pages of the ChatGPT plan editor: sign in, allow the plan, choose the
//! model, and the saved connection. Every control names the account, model or
//! unfinished sign-in it was drawn for.
use super::super::accessibility::{Choice, Frame, Target};
use super::super::answer_setup::editor::{self, Editor, Model, Pager, Question};
use super::super::answer_setup::unused_key;
use super::super::settings_window::parts;
use super::super::view::page::{self, Screen};
use super::super::view::setup::parts::{facts, Next, Ui};
use super::super::view::Style;
use super::{
    ChatGptSettings, Failure, Notice, Operation, Page, SetupWindow, ShownRegistration, Step,
};
use freely_desktop::chatgpt_plan::DesktopChatGptAccount;
use freely_desktop::icons::Icon;
use freely_desktop::kit::Role;
use freely_desktop::official_page::OfficialPage;
use freely_desktop::theme::{space, Tone};
use gpui::{div, prelude::*, px, Context, Div, SharedString, Stateful};
use uuid::Uuid;

/// The account's nickname and e-mail, when the account shares them.
pub(super) fn account_name(account: &DesktopChatGptAccount) -> Option<String> {
    match (&account.display_name, &account.email) {
        (Some(name), Some(email)) => Some(format!("{name} · {email}")),
        (Some(label), None) | (None, Some(label)) => Some(label.clone()),
        (None, None) => None,
    }
}

/// The name of an account, or its position before its sign-in was read.
fn shown_name(settings: &ChatGptSettings, index: usize, account_id: Uuid, style: Style) -> String {
    settings.names.get(&account_id).cloned().unwrap_or_else(|| {
        let account = style.t("ChatGPT account", "Аккаунт ChatGPT");
        format!("{account} {}", index + 1)
    })
}

/// The model's exact name, unless it only spells the first one differently,
/// as in GPT-6 mini and gpt-6-mini.
fn exact_name(name: &str, slug: &str) -> Option<String> {
    let letters = |name: &str| {
        name.chars()
            .filter(|letter| letter.is_alphanumeric() || *letter == '.')
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    (letters(name) != letters(slug)).then(|| slug.to_owned())
}

/// Disconnect's visible words. The ellipsis says that it asks first.
fn disconnect_label(style: Style) -> &'static str {
    style.t("Disconnect…", "Отключить…")
}

/// What Disconnect reads: its words, without the ellipsis, and the account.
pub(in super::super) fn disconnect_name(style: Style, account: &str) -> String {
    parts::composed_name(disconnect_label(style), account)
}

/// What Try again reads after an account's details failed to load.
pub(in super::super) fn retry_name(style: Style, account: &str) -> String {
    parts::composed_name(style.t("Try again", "Повторить"), account)
}

/// What the step that puts a model to use reads: its words and the model.
pub(in super::super) fn verify_name(style: Style, model: &str) -> String {
    parts::composed_name(editor::use_model(style), model)
}

/// `rejected` is set when the saved route's answers were refused, so the
/// saved connection asks for its owner again. The main window and Settings
/// both publish the controls to UI Automation through `frame`.
pub(in super::super) fn render_marked(
    settings: &ChatGptSettings,
    rejected: bool,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let pages = Pages {
        settings,
        rejected: rejected && settings.selected.is_some(),
        ui: Editor {
            ui: Ui { style, frame, cx },
            result: Target::AnswerProbeStatus,
        },
    };
    match settings.shown() {
        Page::Start => pages.start(),
        Page::Browser => pages.browser(),
        Page::Accounts => pages.accounts(),
        Page::Locked => pages.locked(),
        Page::SignInAgain => pages.sign_in_again(),
        Page::Approve => pages.approve(),
        Page::Models => pages.models(),
        Page::Connection => pages.connection(),
        Page::Disconnect => pages.disconnect(),
    }
}

struct Pages<'a> {
    settings: &'a ChatGptSettings,
    rejected: bool,
    ui: Editor<'a>,
}

impl Pages<'_> {
    fn busy(&self) -> bool {
        self.settings.job.is_some()
    }

    fn page(&self, id: &'static str, title: &'static str, body: Div) -> Screen {
        let ui = self.ui;
        Screen::new(id, title, body)
            .named(ui.says(title))
            .back(Some(ui.way_back(
                "chatgpt-settings-back",
                ui.tr("Back", "Назад"),
                // Leaving while the connection is saved would lose its result.
                Choice::ChatGpt(Step::Back).held(self.settings.saving()),
            )))
    }

    fn next(&self, id: &'static str, label: &'static str, step: Step) -> Next {
        Next {
            id,
            label,
            press: Choice::ChatGpt(step).held(self.busy()),
        }
    }

    fn working(&self) -> Option<&'static str> {
        working_label(self.settings.doing()?, self.ui.style)
    }

    /// How the last step ended, with the control that settles it.
    fn result(&self) -> Option<Div> {
        let (settings, ui) = (self.settings, self.ui);
        if self.busy() {
            return None;
        }
        if let Some(Notice::Selected {
            cleanup_failed: true,
        }) = settings.notice
        {
            return Some(unused_key::notice(
                ui.ui,
                ui.result,
                settings.unused_key.as_ref(),
                "chatgpt-remove-unused-key",
                Choice::ChatGpt(Step::RemoveUnusedKey).into(),
            ));
        }
        if let Some(notice) = settings.notice {
            let (tone, copy) = notice.label(ui.style)?;
            return Some(ui.status(tone, copy, None));
        }
        let failure = settings.error?;
        let fix = match (settings.retry_account(), failure) {
            (Some(id), _) => Some(self.retry(id)),
            (None, Failure::Changed | Failure::Settings) => Some(ui.button(
                "chatgpt-refresh",
                ui.tr("Refresh accounts", "Обновить аккаунты"),
                Role::Secondary,
                Some(Icon::Refresh),
                Choice::ChatGpt(Step::Refresh),
            )),
            // The connection page has its own row for the limits.
            (None, Failure::RateLimited) if settings.shown() != Page::Connection => {
                Some(ui.button(
                    "chatgpt-usage",
                    ui.tr("Usage limits", "Лимиты"),
                    Role::Secondary,
                    Some(Icon::External),
                    Choice::OfficialPage(OfficialPage::ChatGptUsage),
                ))
            }
            _ => None,
        };
        Some(ui.status(Tone::Danger, failure.label(ui.style), fix))
    }

    fn retry(&self, id: Uuid) -> Stateful<Div> {
        let ui = self.ui;
        ui.button_named(
            "chatgpt-retry-account",
            ui.tr("Try again", "Повторить"),
            retry_name(ui.style, &self.name(id)),
            Role::Secondary,
            None,
            Choice::ChatGpt(Step::RetryAccount(id)),
        )
    }

    /// Before the first sign-in: what it does, and what the plan pays for.
    fn start(&self) -> Screen {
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
                    "Freely keeps the sign-in on this PC, encrypted for your Windows account.",
                    "Freely хранит данные входа на этом компьютере. Они зашифрованы для вашей учётной записи Windows.",
                ),
            ),
        ];
        let copy = facts.map(|(_, copy)| copy).join(" ");
        let facts = facts.map(|(glyph, copy)| (glyph, copy.to_owned()));
        let body = editor::body()
            .children(self.result())
            .child(ui.read(self::facts(ui.style, facts), copy));
        let (title, body, next) = match settings.pending_registration.clone() {
            Some(shown) => (
                ui.tr("Finish signing in to ChatGPT", "Завершите вход в ChatGPT"),
                body.child(self.forget_registration(ShownRegistration(shown.clone()))),
                self.next(
                    "chatgpt-resume-sign-in",
                    ui.tr("Resume sign-in", "Продолжить вход"),
                    Step::ResumeSignIn(ShownRegistration(shown)),
                ),
            ),
            None => (
                ui.tr("Use your ChatGPT plan", "Используйте свой план ChatGPT"),
                body,
                self.next(
                    "chatgpt-sign-in",
                    ui.tr("Continue with ChatGPT", "Продолжить с ChatGPT"),
                    Step::SignIn,
                ),
            ),
        };
        let screen = self.page("chatgpt-start", title, body);
        ui.primary(ui.working(screen, self.working()), next)
    }

    fn forget_registration(&self, shown: ShownRegistration) -> Div {
        let label = self.ui.tr("Remove this sign-in", "Удалить этот вход");
        self.ui.leave(
            "chatgpt-remove-pending",
            label,
            label.to_owned(),
            Choice::ChatGpt(Step::DiscardSignIn(shown)).held(self.busy()),
        )
    }

    /// The browser has the next step. This page says which, and lets go.
    fn browser(&self) -> Screen {
        let ui = self.ui;
        let opened = matches!(
            self.settings.doing(),
            Some(Operation::SignIn { browser: true })
        );
        let title = if opened {
            ui.tr("Finish in your browser", "Завершите вход в браузере")
        } else {
            ui.tr("Opening your browser…", "Открываем браузер…")
        };
        let cancel = ui.tr("Cancel sign-in", "Отменить вход");
        let back = ui.way_back(
            "chatgpt-cancel-sign-in",
            cancel,
            Choice::ChatGpt(Step::CancelSignIn),
        );
        let steps = [
            ui.tr("Sign in to ChatGPT", "Войдите в ChatGPT"),
            ui.tr(
                "Allow Freely to use your plan",
                "Разрешите Freely использовать ваш план",
            ),
            ui.tr(
                "Come back here. Freely goes on by itself",
                "Вернитесь сюда. Freely продолжит сам",
            ),
        ];
        let body = editor::body().child(ui.read(editor::steps(ui.style, steps), steps.join(". ")));
        let screen = Screen::new("chatgpt-browser", title, body)
            .named(ui.says(title))
            .back(Some(back));
        // Until the browser shows, the headline alone says what happens.
        ui.working(screen, self.working().filter(|_| opened))
    }

    fn accounts(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let rows =
            editor::choices().children(settings.accounts.iter().enumerate().map(|(index, id)| {
                // The account whose model answers says so.
                let used = settings
                    .in_use(*id)
                    .then(|| ui.tr("In use", "Используется").into());
                ui.opens(
                    SharedString::from(format!("chatgpt-account-{index}")),
                    None,
                    shown_name(settings, index, *id, ui.style),
                    used,
                    Choice::ChatGpt(Step::Account(*id)).held(self.busy()),
                )
            }));
        let (rows, forget) = match settings.pending_registration.clone() {
            Some(shown) => (
                rows.child(
                    ui.opens(
                        "chatgpt-resume-sign-in",
                        None,
                        ui.tr("Resume sign-in", "Продолжить вход"),
                        Some(ui.tr("It was not finished", "Он не был завершён").into()),
                        Choice::ChatGpt(Step::ResumeSignIn(ShownRegistration(shown.clone())))
                            .held(self.busy()),
                    ),
                ),
                Some(self.forget_registration(ShownRegistration(shown))),
            ),
            None => (
                rows.child(
                    ui.opens(
                        "chatgpt-sign-in",
                        None,
                        ui.tr("Another account", "Другой аккаунт"),
                        Some(
                            ui.tr("Sign in with your browser", "Вход через браузер")
                                .into(),
                        ),
                        Choice::ChatGpt(Step::SignIn).held(self.busy()),
                    ),
                ),
                None,
            ),
        };
        let screen = self.page(
            "chatgpt-accounts",
            ui.tr("Which ChatGPT account?", "Какой аккаунт ChatGPT?"),
            editor::body()
                .children(self.result())
                .child(rows)
                .children(forget),
        );
        ui.working(screen, self.working())
    }

    /// Windows has the sign-in, and it does not open.
    fn locked(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let title = ui.tr(
            "The saved sign-in didn't open",
            "Сохранённый вход не открылся",
        );
        let copy = Failure::Credentials.label(ui.style);
        let body = editor::body()
            .children(self.identity().map(|who| ui.sentence(who)))
            .child(ui.told_result(page::sentence(copy), copy))
            .child(self.account_buttons(true));
        let screen = self
            .page("chatgpt-locked", title, body)
            .trouble(None::<Div>);
        let Some(id) = settings.focused_account else {
            return screen;
        };
        let step = match settings.retry_account() {
            Some(id) => Step::RetryAccount(id),
            None => Step::Account(id),
        };
        ui.primary(
            screen,
            self.next("chatgpt-open-again", ui.tr("Try again", "Повторить"), step),
        )
    }

    fn sign_in_again(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let refused = settings
            .account
            .as_ref()
            .is_some_and(|account| !account.plan_permission_granted);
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
        let screen = self.page(
            "chatgpt-sign-in-again",
            ui.tr("Sign in to ChatGPT again", "Войдите в ChatGPT снова"),
            editor::body()
                .children(self.identity().map(|who| ui.sentence(who)))
                .children(self.result())
                .child(ui.sentence(copy))
                .child(self.account_buttons(false)),
        );
        self.signing_in(screen)
    }

    /// Signing in to the same account again as the page's next step.
    fn signing_in(&self, screen: Screen) -> Screen {
        let ui = self.ui;
        let Some(id) = self.settings.focused_account else {
            return screen;
        };
        ui.primary(
            screen,
            self.next(
                "chatgpt-reauthorize",
                ui.tr("Sign in again", "Войти снова"),
                Step::SignInAgain(id),
            ),
        )
    }

    fn approve(&self) -> Screen {
        let ui = self.ui;
        // The whole agreement in one place: what it costs and what is sent.
        let copy = ui.tr(
            "Answers and tests count toward this account's plan limits. ChatGPT receives the parts of a call an answer needs.",
            "Ответы и проверки расходуют лимиты плана этого аккаунта. ChatGPT получает фрагменты разговора, нужные для ответа.",
        );
        let screen = self.page(
            "chatgpt-approval",
            ui.tr(
                "Use this plan for answers?",
                "Использовать этот план для ответов?",
            ),
            editor::body()
                .children(self.identity().map(|who| ui.sentence(who)))
                .children(self.result())
                .child(ui.sentence(copy))
                .child(self.account_buttons(true)),
        );
        let screen = ui.working(screen, self.working());
        let Some(id) = self.settings.focused_account else {
            return screen;
        };
        ui.primary(
            screen,
            self.next(
                "chatgpt-approve",
                ui.tr("Allow plan use", "Разрешить"),
                Step::AllowPlan(id),
            ),
        )
    }

    /// Who is signed in, as ChatGPT names them.
    fn identity(&self) -> Option<String> {
        self.settings.focused_account.map(|id| self.name(id))
    }

    fn name(&self, id: Uuid) -> String {
        let settings = self.settings;
        settings
            .account
            .as_ref()
            .filter(|account| account.account_id == id)
            .and_then(account_name)
            .unwrap_or_else(|| {
                let index = settings.accounts.iter().position(|known| *known == id);
                shown_name(settings, index.unwrap_or_default(), id, self.ui.style)
            })
    }

    /// What belongs to the account rather than to the step.
    fn account_buttons(&self, sign_in: bool) -> Div {
        let ui = self.ui;
        let buttons = div()
            .flex()
            .flex_wrap()
            .gap(px(space::M))
            .ml(ui.outdent(10.));
        let Some(id) = self.settings.focused_account else {
            return buttons;
        };
        let button = |id, label, name, role, step| -> Stateful<Div> {
            ui.button_named(
                id,
                label,
                name,
                role,
                None,
                Choice::ChatGpt(step).held(self.busy()),
            )
        };
        let (again, who) = (ui.tr("Sign in again", "Войти снова"), self.name(id));
        buttons
            .children(sign_in.then(|| {
                page::whole(button(
                    "chatgpt-reauthorize",
                    again,
                    parts::composed_name(again, &who),
                    Role::Quiet,
                    Step::SignInAgain(id),
                ))
            }))
            .child(page::whole(button(
                "chatgpt-disconnect",
                disconnect_label(ui.style),
                disconnect_name(ui.style, &who),
                Role::DestructiveQuiet,
                Step::AskDisconnect(id),
            )))
    }

    fn models(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let Some(id) = settings.focused_account else {
            return self.accounts();
        };
        let models = &settings.models;
        let empty = matches!(settings.notice, Some(Notice::NoModels));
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
        // What went wrong takes the place of the advice, but never of the cost.
        let result = self.result();
        let choosing = editor::choosing(models.len(), settings.selected.is_some(), ui.style)
            .filter(|_| result.is_none());
        let plan = [Some(plan), choosing]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let shown = settings.finder.shelf.shown(&settings.names());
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
                    choice: Choice::ChatGpt(Step::Model(id, model.slug.clone())),
                }
            })
            .collect();
        let search = settings
            .finder
            .shelf
            .needs_search(models.len())
            .then(|| ui.search("find-chatgpt-model", &settings.finder, false, self.busy()))
            .flatten();
        let pager = ui.pager(Pager {
            page: shown.page,
            len: shown.found,
            previous: (
                "chatgpt-previous-models",
                Choice::ChatGpt(Step::PreviousModels(shown.page)),
            ),
            next: (
                "chatgpt-next-models",
                Choice::ChatGpt(Step::NextModels(shown.page)),
            ),
            disabled: self.busy(),
        });
        let body = editor::body()
            .child(ui.sentence(plan))
            .children(result)
            .children(search)
            .children(pager)
            .when(!models.is_empty(), |body| {
                body.children(ui.nothing_found(shown.found))
                    .child(ui.models("chatgpt-model", rows, self.busy()))
            })
            // The connection page has them for the account that answers.
            .when(!settings.in_use(id), |body| {
                body.child(
                    page::stack()
                        .gap(px(space::S))
                        .children(self.identity().map(|who| ui.sentence(who)))
                        .child(self.account_buttons(true)),
                )
            });
        let checking = |label| {
            if self.busy() {
                editor::checking(ui.style)
            } else {
                label
            }
        };
        let chosen = settings
            .model
            .as_ref()
            .and_then(|slug| models.iter().find(|model| &model.slug == slug));
        let title = if empty {
            editor::no_models(ui.style)
        } else {
            editor::which_model(ui.style)
        };
        let use_it = Step::VerifyModel(
            id,
            chosen.map_or_else(String::new, |model| model.slug.clone()),
        );
        let next = self.next(
            "chatgpt-verify-model",
            checking(editor::use_model(ui.style)),
            use_it,
        );
        let next = Next {
            press: next.press.held(self.busy() || chosen.is_none()),
            ..next
        };
        let fields: Vec<_> = settings.finder.field.iter().collect();
        let body = ui.on_return(body, &fields, next.press.clone());
        // Another page of models starts at its top.
        let list = ["chatgpt-models", "chatgpt-models-odd"][shown.page % 2];
        let screen = ui.working(self.page(list, title, body), self.working());
        if models.is_empty() {
            let label = if settings.model_lost() {
                ui.tr("Choose a model", "Выбрать модель")
            } else {
                ui.tr("Try again", "Повторить")
            };
            let next = self.next("chatgpt-catalog", checking(label), Step::LoadModels(id));
            return ui.primary(screen, next);
        }
        let screen = ui.waits(
            screen,
            chosen.is_none().then(|| editor::choose_a_model(ui.style)),
        );
        match chosen {
            // UI Automation reads which model the step is for.
            Some(model) if !next.press.is_held() => {
                ui.primary_named(screen, next, verify_name(ui.style, &model.display_name))
            }
            _ => ui.primary(screen, next),
        }
    }

    fn connection(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let Some(saved) = settings.selected.as_ref() else {
            return self.start();
        };
        let id = settings.focused_account;
        let locked = self.busy() || id.is_none();
        // The headline says that it refused, so this says why and the way
        // out. A meeting that was refused leaves both reasons open.
        let model_lost = self.rejected && settings.model_lost();
        let sharing = match settings.error {
            Some(failure) if model_lost => failure.label(ui.style),
            Some(_) if self.rejected => ui.tr(
                "Your model and plan stay as they are.",
                "Модель и план остаются прежними.",
            ),
            None if self.rejected => ui.tr(
                "It refused this sign-in or this model. Sign in again, or choose another model.",
                "Он отклонил этот вход или эту модель. Войдите снова или выберите другую модель.",
            ),
            _ => ui.tr(
                "ChatGPT receives the parts of a call an answer needs. Answers count toward your plan limits.",
                "ChatGPT получает фрагменты разговора, нужные для ответов. Ответы расходуют лимиты плана.",
            ),
        };
        // Beside what is being read: the account, or its models.
        let mut asking = self
            .working()
            .map(|copy| ui.asking("chatgpt-asking", copy).into_any_element());
        let reading_account = asking
            .take_if(|_| settings.doing() == Some(Operation::Profile) && !settings.wants_models);
        let models = id.map_or(Step::Refresh, |id| {
            if settings.approved(id) {
                Step::LoadModels(id)
            } else {
                Step::Account(id)
            }
        });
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
                Choice::ChatGpt(models.clone()).held(locked),
            ),
            ui.setting(
                "chatgpt-accounts",
                Icon::You,
                ui.tr("Account", "Аккаунт"),
                &account,
                reading_account,
                Choice::ChatGpt(Step::Accounts).held(locked),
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
                Choice::OfficialPage(OfficialPage::ChatGptUsage),
            ),
        ];
        let body = editor::body()
            .child(ui.sentence(sharing))
            .children(self.result().filter(|_| !model_lost))
            .child(ui.settings(rows))
            .when(id.is_some(), |body| {
                body.child(self.account_buttons(!self.rejected || model_lost))
            });
        if !self.rejected {
            let title = ui.tr("Connected to ChatGPT", "ChatGPT подключён");
            return self.page("chatgpt-connection", title, body);
        }
        let screen = self
            .page(
                "chatgpt-connection",
                ui.tr("ChatGPT needs you again", "ChatGPT снова ждёт вас"),
                body,
            )
            .trouble(None::<Div>);
        if model_lost {
            let label = ui.tr("Choose a model", "Выбрать модель");
            return ui.primary(screen, self.next("chatgpt-choose-model", label, models));
        }
        self.signing_in(screen)
    }

    fn disconnect(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let Some(id) = settings.confirm_disconnect.or(settings.focused_account) else {
            return self.accounts();
        };
        let forgets = ui.tr(
            "Freely removes its sign-in from this PC and asks ChatGPT to revoke the access.",
            "Freely удалит данные входа с этого компьютера и попросит ChatGPT отозвать доступ.",
        );
        let after = if settings.in_use(id) {
            editor::without_answers(ui.style)
        } else {
            ui.tr(
                "Your current AI connection stays as it is.",
                "Текущее подключение ИИ не изменится.",
            )
        };
        ui.question(Question {
            id: "chatgpt-disconnect-question",
            title: ui
                .tr(
                    "Disconnect this ChatGPT account?",
                    "Отключить этот аккаунт ChatGPT?",
                )
                .into(),
            body: format!("{}\n{forgets} {after}", self.name(id)),
            confirm: self.next(
                "chatgpt-confirm-disconnect",
                ui.tr("Disconnect", "Отключить"),
                Step::ConfirmDisconnect(id),
            ),
            keep: (
                "chatgpt-keep-signed-in",
                editor::keep_connection(ui.style),
                Choice::ChatGpt(Step::KeepSignedIn(id)),
            ),
            working: self.busy().then(|| editor::disconnecting(ui.style)),
        })
    }
}

/// Reading the settings file takes no time worth a word.
fn working_label(doing: Operation, style: Style) -> Option<&'static str> {
    Some(match doing {
        Operation::Inspect => return None,
        Operation::SignIn { browser: true } => {
            style.t("Waiting for your browser…", "Ждём браузер…")
        }
        Operation::SignIn { browser: false } => style.t("Preparing the sign-in…", "Готовим вход…"),
        Operation::Verify => editor::asking_a_test(style),
        Operation::Catalog => style.t("Asking ChatGPT for its models…", "Получаем список моделей…"),
        Operation::Profile => style.t("Opening the account…", "Открываем аккаунт…"),
        Operation::Approve => style.t("Saving…", "Сохраняем…"),
        Operation::Disconnect => editor::disconnecting(style),
        Operation::Discard => style.t("Removing the sign-in…", "Удаляем вход…"),
    })
}

impl Notice {
    /// What the page says after a step. A page that came of it says the
    /// rest by itself.
    fn label(self, style: Style) -> Option<(Tone, &'static str)> {
        Some(match self {
            // The page says the first by itself, and offers a way out of the
            // second.
            Self::NoModels | Self::Selected { .. } => return None,
            Self::RemoteSignOut => (
                Tone::Success,
                style.t(
                    "Disconnected and revoked in ChatGPT.",
                    "ChatGPT отключён, доступ отозван.",
                ),
            ),
            Self::LocalSignOut => (
                Tone::Warning,
                style.t(
                    "Disconnected here. ChatGPT may still allow Freely, so remove it in ChatGPT settings.",
                    "На этом компьютере подключение удалено. В ChatGPT разрешение могло остаться: удалите Freely в его настройках.",
                ),
            ),
            Self::PendingDiscarded => (
                Tone::Success,
                style.t("The sign-in was removed.", "Вход удалён."),
            ),
        })
    }
}

impl Failure {
    fn label(self, style: Style) -> &'static str {
        match self {
            Self::Settings => style.t("Freely couldn't read or save your settings. Refresh the accounts and check the saved model.", "Не удалось прочитать или сохранить настройки. Обновите аккаунты и проверьте сохранённую модель."),
            Self::Credentials => style.t("Windows couldn't open the saved sign-in of this account. If a meeting has just ended, wait a moment and try again. Otherwise sign in again.", "Windows не удалось открыть сохранённый вход этого аккаунта. Если встреча только что закончилась, подождите немного и повторите. Иначе войдите снова."),
            Self::SignInRequired => style.t("Sign in to this ChatGPT account again.", "Войдите в этот аккаунт ChatGPT снова."),
            Self::ClientRejected => style.t("ChatGPT rejected this sign-in. Remove it if it is still listed, then start a new one.", "ChatGPT отклонил этот вход. Удалите его, если он ещё в списке, и начните новый."),
            Self::SignOutPending => style.t("Choose Disconnect to finish signing out, then sign in again.", "Нажмите «Отключить», чтобы завершить выход, затем войдите снова."),
            Self::InvalidIdentity => style.t("ChatGPT couldn't confirm this sign-in. Sign in again with the account you chose.", "Не удалось подтвердить вход. Войдите снова в выбранный аккаунт."),
            Self::AccessDenied => style.t("ChatGPT denied access. Check your plan, or choose another model.", "ChatGPT отказал в доступе. Проверьте план или выберите другую модель."),
            Self::ModelUnavailable => style.t("This account can't use this model. Choose another one.", "Эта модель недоступна этому аккаунту. Выберите другую."),
            Self::ApprovalRequired => style.t("Approve use of this ChatGPT plan.", "Подтвердите использование этого плана ChatGPT."),
            Self::PermissionMissing => style.t("This account didn't allow Freely to use its plan.", "Этот аккаунт не разрешил Freely использовать план."),
            Self::PendingExists => style.t("Resume or remove the unfinished sign-in first.", "Сначала продолжите или удалите незавершённый вход."),
            Self::PendingMissing => style.t("The unfinished sign-in is gone. Start a new one.", "Незавершённого входа больше нет. Начните новый."),
            Self::Changed => style.t("The account or answer connection changed. Refresh and try again.", "Аккаунт или подключение изменились. Обновите данные и повторите попытку."),
            Self::Verification => style.t("The test ended without a complete answer. Try again or choose another model.", "Проверка завершилась без полного ответа. Повторите попытку или выберите другую модель."),
            Self::BrowserCancelled => style.t("ChatGPT sign-in was declined. Sign in again to continue.", "Вход в ChatGPT отклонён. Чтобы продолжить, войдите снова."),
            Self::BrowserLaunch => style.t("Freely couldn't open your browser. Try again.", "Freely не удалось открыть браузер. Повторите попытку."),
            Self::TimedOut => style.t("The ChatGPT request timed out. Try again.", "Время ожидания ответа ChatGPT истекло. Повторите попытку."),
            Self::Connection => style.t("Freely couldn't reach ChatGPT. Check your internet connection and try again.", "Не удалось связаться с ChatGPT. Проверьте интернет и повторите попытку."),
            Self::RateLimited => style.t("This ChatGPT plan reached a limit. Try again shortly.", "Достигнут лимит плана ChatGPT. Повторите попытку позже."),
            Self::Unexpected => style.t("ChatGPT couldn't do this. Try again.", "Не удалось выполнить действие ChatGPT. Повторите попытку."),
        }
    }
}
