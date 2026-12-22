//! The pages of the Grok Build editor: how it works, the model with its
//! billing consent, and the saved connection.
use super::editor::{self, Back, Editor, Model, Models, Next, Outcome, Question};
use super::{Action, Command, Failure, GrokBuildSettingsPanel, Step};
use crate::native::meeting_accessibility::{Choice, Target};
use crate::official_page::OfficialPage;
use crate::preparation::page;
use crate::view::text;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{Mark, Role};
use freely_desktop::theme::space;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, rems, Div, Stateful};

/// `reload` is the panel's Refresh settings, shown beside the result while
/// only a fresh read of the saved settings can settle it.
pub(crate) fn render(
    settings: &GrokBuildSettingsPanel,
    ui: Editor<'_>,
    reload: Option<Stateful<Div>>,
) -> Div {
    let pages = Pages { settings, ui };
    match settings.step() {
        Step::Start => pages.start(reload),
        Step::Browser => pages.browser(),
        Step::Models => pages.models(),
        Step::Connection => pages.connection(reload),
        Step::Question => pages.question(),
    }
}

struct Pages<'a> {
    settings: &'a GrokBuildSettingsPanel,
    ui: Editor<'a>,
}

impl Pages<'_> {
    fn locked(&self) -> bool {
        self.settings.pending.is_some() || self.settings.needs_reload()
    }

    fn back(&self) -> Back {
        let settings = self.settings;
        let first = settings.pending.is_some() || settings.step() != Step::Models;
        Back {
            id: "grok-build-back",
            leaves: first.then_some(settings.origin),
            disabled: settings.saving(),
            choice: Choice::GrokBuild(Action::Back),
        }
    }

    fn result_name(&self) -> (Target, &'static str) {
        (
            Target::GrokBuildStatus,
            self.ui
                .tr("Grok Build connection", "Подключение Grok Build"),
        )
    }

    fn working(&self) -> Option<(Target, &'static str, String)> {
        let pending = self.settings.pending.as_ref()?;
        let (target, label) = self.result_name();
        Some((
            target,
            label,
            working_label(&pending.command, self.ui.language).to_owned(),
        ))
    }

    /// How the last step ended.
    fn result(&self, reload: Option<Stateful<Div>>) -> Option<Div> {
        let (settings, ui) = (self.settings, self.ui);
        if settings.pending.is_some() {
            return None;
        }
        let (outcome, copy) = if settings.retirement_warning {
            (
                Outcome::Attention,
                ui.tr(
                    "The previous answer API key may still be stored in Keychain.",
                    "Прежний ключ API ответов может оставаться в Связке ключей.",
                ),
            )
        } else {
            let failure = settings.failure.as_ref()?;
            let outcome = if settings.needs_reload() || *failure == Failure::SignInRequired {
                Outcome::Attention
            } else {
                Outcome::Failed
            };
            (outcome, failure_label(failure, ui.language))
        };
        let fix = reload
            .filter(|_| settings.needs_reload())
            .map(IntoElement::into_any_element);
        Some(ui.status(self.result_name(), outcome, copy.to_owned(), fix))
    }

    /// Asks the client for its models. It tells whether it is signed in.
    fn load(&self, label: &'static str) -> Next {
        Next {
            id: "grok-build-catalog",
            label: if self.settings.pending.is_some() {
                editor::checking(self.ui.language)
            } else {
                label
            },
            disabled: self.locked(),
            choice: Choice::GrokBuild(Action::Catalog),
        }
    }

    fn sign_in(&self, label: &'static str) -> Next {
        Next {
            id: "grok-build-sign-in",
            label,
            disabled: self.locked(),
            choice: Choice::GrokBuild(Action::SignIn(self.settings.selected().cloned())),
        }
    }

    fn start(&self, reload: Option<Stateful<Div>>) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let facts = [
            (
                Icon::External,
                ui.tr(
                    "Works through the official Grok Build app on this Mac, which keeps the sign-in.",
                    "Работает через официальное приложение Grok Build на этом Mac. Оно хранит данные входа.",
                ),
            ),
            (
                Icon::Cloud,
                ui.tr(
                    "Grok receives the parts of a call an answer needs.",
                    "Grok получает фрагменты разговора, нужные для ответа.",
                ),
            ),
        ];
        let copy = facts.map(|(_, copy)| copy).join(" ");
        let missing = settings.failure == Some(Failure::NotInstalled);
        let signed_out = settings.failure == Some(Failure::SignInRequired);
        // The headline says what is missing, so the line only says the way
        // out.
        let result = match &settings.failure {
            Some(failure) if (missing || signed_out) && settings.pending.is_none() => {
                let copy = failure_label(failure, ui.language);
                let (target, label) = self.result_name();
                Some(ui.read(page::sentence(copy), target, label, copy.into()))
            }
            _ => self.result(reload),
        };
        let get = missing.then(|| {
            ui.get(
                "grok-build-get",
                ui.tr("Get Grok Build", "Скачать Grok Build"),
                OfficialPage::GrokBuild,
            )
        });
        let headline = page::headline(if missing {
            not_installed(ui.language)
        } else if signed_out {
            ui.tr("Sign in to Grok Build", "Войдите в Grok Build")
        } else {
            ui.tr("Use your Grok plan", "Используйте свой план Grok")
        });
        let body = editor::body().children(result).children(get).child(ui.read(
            editor::facts(facts),
            Target::GrokBuildSaved,
            ui.tr("Grok Build model", "Модель Grok Build"),
            copy,
        ));
        let next = (!settings.needs_reload()).then(|| {
            if settings.needs_sign_in() {
                self.sign_in(ui.tr("Sign in with Grok Build", "Войти через Grok Build"))
            } else if settings.failure.is_some() {
                self.load(ui.tr("Try again", "Повторить"))
            } else {
                self.load(ui.tr("Continue with Grok Build", "Продолжить с Grok Build"))
            }
        });
        editor::frame(
            if missing {
                headline.trouble()
            } else {
                headline
            },
            page::list("grok-build-start", body),
            ui.water(self.back(), next, self.working(), None),
        )
    }

    /// Grok Build opened its own page. This one says what comes next.
    fn browser(&self) -> Div {
        let ui = self.ui;
        let cancel = ui.tr("Cancel sign-in", "Отменить вход");
        let back = ui.wire(
            page::way_back("grok-build-back", cancel, false),
            "grok-build-back",
            cancel,
            crate::native::meeting_accessibility::ControlState::button(),
            false,
            Choice::GrokBuild(Action::Close),
        );
        let body = editor::body().child(editor::steps([
            ui.tr(
                "Sign in on the page Grok Build opened",
                "Войдите на странице, которую открыл Grok Build",
            ),
            ui.tr(
                "Allow the access it asks for",
                "Разрешите доступ, который он запросит",
            ),
            ui.tr(
                "Come back here. Keep this panel open meanwhile",
                "Вернитесь сюда. Пока не скрывайте эту панель",
            ),
        ]));
        let water = page::Water::default().lead(Some(back));
        let water = match self.working() {
            Some((target, label, copy)) => {
                let marker = ui.result(target, label, &copy);
                water.promise(copy, marker)
            }
            None => water,
        };
        editor::frame(
            page::headline(ui.tr("Finish in your browser", "Завершите вход в браузере")),
            page::list("grok-build-browser", body),
            water,
        )
    }

    fn models(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let models = settings.models.as_deref().unwrap_or_default();
        let empty = models.is_empty().then(|| {
            page::sentence(ui.tr(
                "Grok Build offers this account nothing to answer with. Try again later.",
                "Grok Build не предлагает этому аккаунту ни одной модели. Повторите позже.",
            ))
        });
        let rows = models
            .iter()
            .enumerate()
            .map(|(index, model)| Model {
                index,
                name: model.clone(),
                detail: None,
                selected: settings.model.as_ref() == Some(model),
                choice: Choice::GrokBuild(Action::Model(model.clone())),
            })
            .collect();
        // Billing consent is a real check box: the text is its label. It
        // belongs to one exact model, so another choice clears it.
        let consent = settings.model.as_ref().map(|model| {
            let terms = ui.tr(
                "Freely sends one short test question now, and later your questions and parts of the call. Both use your Grok plan and may add charges set in your account.",
                "Сейчас Freely отправит один короткий пробный вопрос, а потом — ваши вопросы и фрагменты разговора. Всё это расходует план Grok и может добавить списания по настройкам аккаунта.",
            );
            // Nobody accepts charges by the first half of the sentence.
            editor::entire(page::stack()
                .gap(px(space::S))
                .child(page::hairline(editor::theme()))
                .child(page::rows().child(ui.choice(
                    "grok-build-acknowledge",
                    ui.tr(
                        "I agree to use my plan and to possible charges",
                        "Разрешаю расходовать мой план, возможны списания",
                    ),
                    Some(terms.into()),
                    (Mark::Check, settings.acknowledged, self.locked()),
                    Choice::GrokBuild(Action::Acknowledge {
                        model: model.clone(),
                        accepted: !settings.acknowledged,
                    }),
                ))), 0., 0.)
        });
        let other = settings.selected().is_none().then(|| {
            div().flex().child(page::whole(
                ui.button(
                    "grok-build-sign-in",
                    ui.tr("Use another account", "Войти в другой аккаунт"),
                    Role::Quiet,
                    None,
                    self.locked(),
                    Choice::GrokBuild(Action::SignIn(None)),
                )
                .ml(rems(-0.625)),
            ))
        });
        let result = self.result(None);
        // What went wrong takes the place of the advice, so the consent it
        // asks for again stays in sight.
        let choosing = editor::choosing(models.len(), settings.selected.is_some(), ui.language)
            .filter(|_| result.is_none());
        let body = editor::body()
            .gap(px(space::L))
            .children(result)
            .children(empty)
            .children(choosing.map(page::sentence))
            .child(ui.models(Models {
                id: "grok-build-model",
                rows,
                disabled: self.locked(),
            }))
            .children(other)
            .children(consent);
        let ready = settings
            .model
            .clone()
            .filter(|_| settings.acknowledged && !self.locked());
        let next = if models.is_empty() {
            self.load(ui.tr("Try again", "Повторить"))
        } else {
            Next {
                id: "grok-build-verify",
                label: if settings.pending.is_some() {
                    editor::checking(ui.language)
                } else {
                    editor::use_model(ui.language)
                },
                disabled: ready.is_none(),
                choice: Choice::GrokBuild(Action::Verify(ready.clone().unwrap_or_default())),
            }
        };
        let reason = if ready.is_some() || settings.pending.is_some() || models.is_empty() {
            None
        } else if settings.model.is_none() {
            Some(ui.tr("Choose a model", "Выберите модель"))
        } else {
            Some(ui.tr("Tick the box first", "Сначала отметьте согласие"))
        };
        editor::frame(
            page::headline(if models.is_empty() {
                editor::no_models(ui.language)
            } else {
                editor::which_model(ui.language)
            }),
            page::list("grok-build-models", body).track_scroll(&settings.list),
            ui.water(self.back(), Some(next), self.working(), reason),
        )
    }

    fn connection(&self, reload: Option<Stateful<Div>>) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let Some(saved) = settings.selected.as_ref() else {
            return div();
        };
        let rejected = settings.rejected();
        let missing = settings.failure == Some(Failure::NotInstalled);
        let headline = page::headline(if settings.needs_reload() {
            editor::uncertain(ui.language)
        } else if missing {
            not_installed(ui.language)
        } else if rejected {
            ui.tr("Grok Build needs you again", "Grok Build снова ждёт вас")
        } else {
            ui.tr("Connected to Grok Build", "Grok Build подключён")
        });
        // The headline says that it refused, so this says why and the way out.
        let reason = settings
            .failure
            .as_ref()
            .filter(|_| rejected && settings.pending.is_none() && !settings.needs_reload());
        let sharing = if let Some(failure) = reason {
            failure_label(failure, ui.language)
        } else if rejected {
            ui.tr(
                "It no longer accepts this sign-in or this model. Choose a model again, or sign in again.",
                "Он больше не принимает этот вход или эту модель. Выберите модель заново или войдите снова.",
            )
        } else {
            ui.tr(
                "Grok receives the parts of a call an answer needs. Answers use your plan and may add charges set in your account.",
                "Grok получает фрагменты разговора, нужные для ответов. Ответы расходуют план и могут добавить списания по настройкам аккаунта.",
            )
        };
        let asking = self.working().map(|(target, label, copy)| {
            ui.status((target, label), Outcome::Working, copy, None)
                .into_any_element()
        });
        let rows = vec![
            ui.setting(
                "grok-build-catalog",
                Icon::Hint,
                ui.tr("Model", "Модель"),
                &saved.model,
                asking,
                self.locked(),
                Choice::GrokBuild(Action::Catalog),
            ),
            ui.setting(
                "grok-build-sign-in",
                Icon::You,
                ui.tr("Sign-in", "Вход"),
                if settings.failure == Some(Failure::SignInRequired) {
                    ui.tr("Signed out", "Вход не выполнен")
                } else {
                    ui.tr("Kept by Grok Build", "Хранится в Grok Build")
                },
                None,
                self.locked(),
                Choice::GrokBuild(Action::SignIn(Some(saved.clone()))),
            ),
        ];
        let body = editor::body()
            .gap(px(space::L))
            .child(ui.read(
                page::sentence(sharing),
                Target::GrokBuildSaved,
                ui.tr("Grok Build model", "Модель Grok Build"),
                format!("{}. {sharing}", saved.model),
            ))
            .children(if reason.is_none() {
                self.result(reload)
            } else {
                None
            })
            .child(ui.settings(rows))
            .child(ui.disconnect(
                "grok-build-disconnect",
                self.locked(),
                Choice::GrokBuild(Action::Disconnect(saved.clone())),
            ));
        editor::frame(
            if rejected {
                headline.trouble()
            } else {
                headline
            },
            page::list("grok-build-connection", body),
            ui.water(
                self.back(),
                (rejected && !settings.needs_reload()).then(|| {
                    if settings.needs_sign_in() {
                        self.sign_in(ui.tr("Sign in again", "Войти снова"))
                    } else if missing {
                        self.load(ui.tr("Try again", "Повторить"))
                    } else {
                        self.load(ui.tr("Choose a model", "Выбрать модель"))
                    }
                }),
                None,
                None,
            ),
        )
    }

    /// Both ways to remove the saved model ask first, each in its own words.
    fn question(&self) -> Div {
        let (settings, ui) = (self.settings, self.ui);
        let (saved, sign_in) = match (&settings.confirming, &settings.pending) {
            (Some(question), _) => (question.saved.clone(), question.sign_in),
            (None, Some(pending)) => match &pending.command {
                Command::Disconnect { expected } => {
                    (expected.clone(), pending.sign_in_after_disconnect)
                }
                _ => return div(),
            },
            (None, None) => return div(),
        };
        let (title, body, confirm) = if sign_in {
            (
                ui.tr("Disconnect and sign in again?", "Отключить и войти снова?"),
                ui.tr(
                    "Freely stops using this model, and Grok Build opens its sign-in. Until you choose a model again, meetings only have a transcript.",
                    "Freely перестанет использовать эту модель, и Grok Build откроет вход. Пока вы снова не выберете модель, на встречах будет только транскрипт.",
                )
                .to_owned(),
                Next {
                    id: "grok-build-confirm-sign-in",
                    label: ui.tr("Disconnect and sign in", "Отключить и войти"),
                    disabled: false,
                    choice: Choice::GrokBuild(Action::ConfirmSignInAgain(saved)),
                },
            )
        } else {
            (
                ui.tr("Disconnect Grok Build?", "Отключить Grok Build?"),
                format!(
                    "{} {}",
                    ui.tr(
                        "You stay signed in to Grok Build until you sign out there.",
                        "Вход в Grok Build сохранится, пока вы не выйдете там.",
                    ),
                    editor::without_answers(ui.language),
                ),
                Next {
                    id: "grok-build-confirm-disconnect",
                    label: ui.tr("Disconnect", "Отключить"),
                    disabled: false,
                    choice: Choice::GrokBuild(Action::ConfirmDisconnect(saved)),
                },
            )
        };
        ui.question(Question {
            title: title.into(),
            body,
            confirm,
            destructive: true,
            keep: (
                "grok-build-cancel-disconnect",
                editor::keep_connection(ui.language),
                Choice::GrokBuild(Action::CancelDisconnect),
            ),
            working: settings
                .pending
                .is_some()
                .then(|| editor::disconnecting(ui.language).to_owned()),
        })
    }
}

fn not_installed(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Grok Build isn't on this Mac",
        "На этом Mac нет Grok Build",
    )
}

fn working_label(command: &Command, language: MeetingLanguage) -> &'static str {
    match command {
        Command::SignIn => text(language, "Waiting for your browser…", "Ждём браузер…"),
        Command::Catalog => text(
            language,
            "Asking Grok Build for its models…",
            "Получаем список моделей…",
        ),
        Command::Verify { .. } => text(
            language,
            "Asking a short test question…",
            "Задаём короткий пробный вопрос…",
        ),
        Command::Disconnect { .. } => editor::disconnecting(language),
    }
}

fn failure_label(failure: &Failure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match failure {
        Failure::NotInstalled => tr("Install the official Grok Build app and try again.", "Установите официальное приложение Grok Build и повторите попытку."),
        Failure::SignInRequired => tr("Nobody is signed in. The sign-in page opens in your browser.", "Вход не выполнен. Страница входа откроется в браузере."),
        Failure::SignInFailed => tr("Grok Build couldn't complete the sign-in. Try again.", "Grok Build не смог завершить вход. Повторите попытку."),
        Failure::SignInCancelled => tr("Sign-in was cancelled when Freely was hidden. Sign in again to continue.", "Вход отменён при скрытии Freely. Чтобы продолжить, войдите снова."),
        Failure::ModelUnavailable => tr("This account can't use the selected model. Choose another one.", "Выбранная модель недоступна этому аккаунту. Выберите другую."),
        Failure::IncompatibleRuntime => tr("Update the official Grok Build app and try again.", "Обновите официальное приложение Grok Build и повторите попытку."),
        Failure::TimedOut => tr("Grok Build didn't respond in time. Try again.", "Grok Build не ответил вовремя. Повторите попытку."),
        Failure::VerificationFailed => tr("Grok Build couldn't complete the test. Check your account limits or choose another connection.", "Grok Build не смог завершить проверку. Проверьте лимиты аккаунта или выберите другое подключение."),
        Failure::SelectionChanged | Failure::ReloadRequired => crate::view::reload_copy(false, language),
        Failure::Rejected => tr("The Grok Build connection couldn't be saved. Try again.", "Не удалось сохранить подключение Grok Build. Повторите попытку."),
        Failure::Unavailable => tr("Grok Build is unavailable right now. Try again later.", "Grok Build сейчас недоступен. Повторите позже."),
    }
}
