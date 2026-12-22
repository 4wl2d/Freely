//! The pages of the Grok Build editor: how it works, the model with its
//! billing consent, and the saved connection.
use super::super::accessibility::{Choice, Frame, Target};
use super::super::answer_setup::editor::{self, Editor, Model, Question};
use super::super::answer_setup::unused_key;
use super::super::settings_window::parts;
use super::super::view::page::{self, Screen};
use super::super::view::setup::parts::{facts, Next, Ui};
use super::super::view::Style;
use super::super::{Desktop, SetupWindow};
use super::{Asked, GrokBuildSettings, JobStatus, Page, Step, Trouble};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{Mark, Role};
use freely_desktop::official_page::OfficialPage;
use freely_desktop::theme::{space, Tone};
use gpui::{div, prelude::*, px, Context, Div};

/// Disconnect's visible words. The ellipsis says that it asks first.
fn disconnect_label(style: Style) -> &'static str {
    style.t("Disconnect…", "Отключить…")
}

/// What Disconnect reads: its words, without the ellipsis, and the model.
pub(in super::super) fn disconnect_name(style: Style, model: &str) -> String {
    parts::composed_name(disconnect_label(style), model)
}

/// The main window and Settings both publish the controls to UI Automation
/// through `frame`.
pub(in super::super) fn render_marked(
    desktop: &Desktop,
    settings: &GrokBuildSettings,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let saved = desktop.settings.grok_build_answer.as_ref();
    let pages = Pages {
        settings,
        saved: saved.map(|saved| saved.model.as_str()),
        rejected: saved.is_some() && desktop.answers_rejected(),
        ui: Editor {
            ui: Ui { style, frame, cx },
            result: Target::AnswerProbeStatus,
        },
    };
    match settings.shown(pages.saved) {
        Page::Start => pages.start(),
        Page::Browser => pages.browser(),
        Page::Models => pages.models(),
        Page::Connection => pages.connection(),
        Page::Question => pages.question(),
    }
}

struct Pages<'a> {
    settings: &'a GrokBuildSettings,
    /// The model the saved settings name.
    saved: Option<&'a str>,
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
                "grok-build-back",
                ui.tr("Back", "Назад"),
                Choice::GrokBuild(Step::Back),
            )))
    }

    fn trouble(&self) -> Option<Trouble> {
        self.settings.error.as_ref().map(super::trouble)
    }

    fn working(&self) -> Option<&'static str> {
        let job = self.settings.job.as_ref()?;
        Some(working_label(job.status, self.ui.style))
    }

    /// How the last step ended.
    fn result(&self) -> Option<Div> {
        let ui = self.ui;
        if self.busy() {
            return None;
        }
        if self.settings.credential_cleanup_failed {
            return Some(unused_key::notice(
                ui.ui,
                ui.result,
                self.settings.unused_key.as_ref(),
                "grok-build-remove-unused-key",
                Choice::GrokBuild(Step::RemoveUnusedKey).into(),
            ));
        }
        let trouble = self.trouble()?;
        Some(ui.status(Tone::Danger, trouble.label(ui.style), None))
    }

    /// Asks the client for its models. It tells whether it is signed in.
    fn load(&self, label: &'static str) -> Next {
        Next {
            id: "grok-build-catalog",
            label: if self.busy() {
                editor::checking(self.ui.style)
            } else {
                label
            },
            press: Choice::GrokBuild(Step::LoadModels).held(self.busy()),
        }
    }

    fn sign_in(&self, label: &'static str) -> Next {
        Next {
            id: "grok-build-sign-in",
            label,
            press: Choice::GrokBuild(self.signing_in()).held(self.busy()),
        }
    }

    /// Sign in, first disconnecting the saved model it names.
    fn signing_in(&self) -> Step {
        Step::SignIn {
            replaces: self.saved.map(str::to_owned),
        }
    }

    fn start(&self) -> Screen {
        let ui = self.ui;
        let facts = [
            (
                Icon::External,
                ui.tr(
                    "Works through the official Grok Build app on this PC, which keeps the sign-in.",
                    "Работает через официальное приложение Grok Build на этом компьютере. Оно хранит данные входа.",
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
        let read = facts.map(|(_, copy)| copy).join(" ");
        let facts = facts.map(|(glyph, copy)| (glyph, copy.to_owned()));
        let trouble = self.trouble().filter(|_| !self.busy());
        let missing = trouble == Some(Trouble::NotInstalled);
        let signed_out = trouble == Some(Trouble::SignInRequired);
        // The headline says what is missing, so the line only says the way
        // out.
        let result = if missing || signed_out {
            trouble.map(|trouble| {
                let copy = trouble.label(ui.style);
                ui.told_result(page::sentence(copy), copy)
            })
        } else {
            self.result()
        };
        let title = if missing {
            not_installed(ui.style)
        } else if signed_out {
            ui.tr("Sign in to Grok Build", "Войдите в Grok Build")
        } else {
            ui.tr("Use your Grok plan", "Используйте свой план Grok")
        };
        let body = editor::body()
            .children(result)
            .children(missing.then(|| self.get()))
            .child(ui.read(self::facts(ui.style, facts), read));
        let next = match trouble {
            Some(trouble) if trouble.signs_in() => {
                self.sign_in(ui.tr("Sign in with Grok Build", "Войти через Grok Build"))
            }
            Some(_) => self.load(ui.tr("Try again", "Повторить")),
            None => self.load(ui.tr("Continue with Grok Build", "Продолжить с Grok Build")),
        };
        let screen = self.page("grok-build-start", title, body);
        let screen = if missing {
            screen.trouble(None::<Div>)
        } else {
            screen
        };
        ui.primary(ui.working(screen, self.working()), next)
    }

    fn get(&self) -> Div {
        self.ui.get(
            "grok-build-get",
            self.ui.tr("Get Grok Build", "Скачать Grok Build"),
            OfficialPage::GrokBuild,
        )
    }

    /// The client opened its own page. This one says what comes next.
    fn browser(&self) -> Screen {
        let ui = self.ui;
        let back = ui.way_back(
            "grok-build-cancel",
            ui.tr("Cancel sign-in", "Отменить вход"),
            Choice::GrokBuild(Step::Cancel),
        );
        let steps = [
            ui.tr(
                "Sign in on the page Grok Build opened",
                "Войдите на странице, которую открыл Grok Build",
            ),
            ui.tr(
                "Allow the access it asks for",
                "Разрешите доступ, который он запросит",
            ),
            ui.tr(
                "Come back here. Keep this window open meanwhile",
                "Вернитесь сюда. Пока не скрывайте это окно",
            ),
        ];
        let title = ui.tr("Finish in your browser", "Завершите вход в браузере");
        let body = editor::body().child(ui.read(editor::steps(ui.style, steps), steps.join(". ")));
        let screen = Screen::new("grok-build-browser", title, body)
            .named(ui.says(title))
            .back(Some(back));
        ui.working(screen, self.working())
    }

    fn models(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let models = settings.models.as_deref().unwrap_or_default();
        let empty = models.is_empty().then(|| {
            ui.sentence(ui.tr(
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
                selected: settings.candidate.as_ref() == Some(model),
                choice: Choice::GrokBuild(Step::Model(model.clone())),
            })
            .collect();
        // Billing consent is a real check box: the text is its label. It
        // belongs to one exact model, so another choice clears it.
        // One tick is for one test, which stands on it while it runs.
        let testing = settings.job.as_ref().map(|job| job.status);
        let accepted = settings.accepted_usage || matches!(testing, Some(JobStatus::Verify));
        let consent = settings.candidate.as_ref().map(|model| {
            let terms = ui.tr(
                "Freely sends one short test question now, and later your questions and parts of the call. Both use your Grok plan and may add charges set in your account.",
                "Сейчас Freely отправит один короткий пробный вопрос, а потом — ваши вопросы и фрагменты разговора. Всё это расходует план Grok и может добавить списания по настройкам аккаунта.",
            );
            let show = settings.show_consent.clone();
            let scroll = settings.scroll.clone();
            // Nobody accepts charges by the first half of the sentence.
            page::whole(page::stack()
                .gap(px(space::S))
                .on_children_prepainted(move |parts, window, _| {
                    if show.take() {
                        page::show(&scroll, parts, window);
                    }
                })
                // High contrast outlines the row instead.
                .when(!ui.style.theme.contrast, |consent| {
                    consent.child(page::hairline_over(0.))
                })
                .child(page::rows().child(ui.option("grok-build-accept", ui.tr(
                        "I agree to use my plan and to possible charges",
                        "Разрешаю расходовать мой план, возможны списания",
                    ), Some(terms.into()), None, (Mark::Check, accepted), Choice::GrokBuild(Step::AcceptUsage {
                        model: model.clone(),
                        accept: !settings.accepted_usage,
                    }).held(self.busy())))))
        });
        let other = self.saved.is_none().then(|| {
            div().flex().child(page::whole(
                ui.button(
                    "grok-build-sign-in",
                    ui.tr("Use another account", "Войти в другой аккаунт"),
                    Role::Quiet,
                    None,
                    Choice::GrokBuild(self.signing_in()).held(self.busy()),
                )
                .ml(ui.outdent(10.)),
            ))
        });
        let result = self.result();
        // What went wrong takes the place of the advice, so the consent it
        // asks for again stays in sight.
        let choosing = editor::choosing(models.len(), self.saved.is_some(), ui.style)
            .filter(|_| result.is_none());
        let body = editor::body()
            .children(result)
            .children(empty)
            .children(choosing.map(|copy| ui.sentence(copy)))
            .when(!models.is_empty(), |body| {
                body.child(ui.models("grok-build-model", rows, self.busy()))
            })
            .children(other)
            .children(consent);
        let title = if models.is_empty() {
            editor::no_models(ui.style)
        } else {
            editor::which_model(ui.style)
        };
        let screen = self.page("grok-build-models", title, body);
        let screen = ui.working(screen.scroll(&settings.scroll), self.working());
        if models.is_empty() {
            return ui.primary(screen, self.load(ui.tr("Try again", "Повторить")));
        }
        let next = |disabled, model| Next {
            id: "grok-build-test-model",
            label: if self.busy() {
                editor::checking(ui.style)
            } else {
                editor::use_model(ui.style)
            },
            press: Choice::GrokBuild(Step::Verify(model)).held(disabled),
        };
        let ready = settings
            .candidate
            .clone()
            .filter(|_| settings.accepted_usage && !self.busy());
        match ready {
            // UI Automation reads which model the step is for.
            Some(model) => {
                let name = parts::composed_name(editor::use_model(ui.style), &model);
                ui.primary_named(screen, next(false, model), name)
            }
            None if self.busy() => ui.primary(screen, next(true, String::new())),
            None => {
                let reason = if settings.candidate.is_none() {
                    editor::choose_a_model(ui.style)
                } else {
                    ui.tr("Tick the box first", "Сначала отметьте согласие")
                };
                ui.primary(ui.waits(screen, Some(reason)), next(true, String::new()))
            }
        }
    }

    fn connection(&self) -> Screen {
        let ui = self.ui;
        let Some(saved) = self.saved else {
            return self.start();
        };
        let trouble = self.trouble().filter(|_| !self.busy());
        let missing = trouble == Some(Trouble::NotInstalled);
        let title = if missing {
            not_installed(ui.style)
        } else if self.rejected {
            ui.tr("Grok Build needs you again", "Grok Build снова ждёт вас")
        } else {
            ui.tr("Connected to Grok Build", "Grok Build подключён")
        };
        // The headline says that it refused, so this says why and the way out.
        let reason = trouble.filter(|_| self.rejected);
        let line = if let Some(trouble) = reason {
            let copy = trouble.label(ui.style);
            ui.told_result(page::sentence(copy), copy)
        } else if self.rejected {
            ui.sentence(ui.tr(
                "It no longer accepts this sign-in or this model. Choose a model again, or sign in again.",
                "Он больше не принимает этот вход или эту модель. Выберите модель заново или войдите снова.",
            ))
        } else {
            ui.sentence(ui.tr(
                "Grok receives the parts of a call an answer needs. Answers use your plan and may add charges set in your account.",
                "Grok получает фрагменты разговора, нужные для ответов. Ответы расходуют план и могут добавить списания по настройкам аккаунта.",
            ))
        };
        let asking = self
            .working()
            .map(|copy| ui.asking("grok-build-asking", copy).into_any_element());
        let rows = vec![
            ui.setting(
                "grok-build-models-row",
                Icon::Hint,
                ui.tr("Model", "Модель"),
                saved,
                asking,
                Choice::GrokBuild(Step::LoadModels).held(self.busy()),
            ),
            ui.setting(
                "grok-build-sign-in-row",
                Icon::You,
                ui.tr("Sign-in", "Вход"),
                if trouble == Some(Trouble::SignInRequired) {
                    ui.tr("Signed out", "Вход не выполнен")
                } else {
                    ui.tr("Kept by Grok Build", "Хранится в Grok Build")
                },
                None,
                Choice::GrokBuild(self.signing_in()).held(self.busy()),
            ),
        ];
        let body = editor::body()
            .child(line)
            .children(self.result().filter(|_| reason.is_none()))
            .children(missing.then(|| self.get()))
            .child(ui.settings(rows))
            .child(ui.disconnect(
                "grok-build-disconnect",
                disconnect_name(ui.style, saved),
                Choice::GrokBuild(Step::AskDisconnect(saved.to_owned())).held(self.busy()),
            ));
        let screen = self.page("grok-build-connection", title, body);
        if !self.rejected {
            return screen;
        }
        let next = if trouble.is_some_and(Trouble::signs_in) {
            self.sign_in(ui.tr("Sign in again", "Войти снова"))
        } else if missing {
            self.load(ui.tr("Try again", "Повторить"))
        } else {
            self.load(ui.tr("Choose a model", "Выбрать модель"))
        };
        ui.primary(screen.trouble(None::<Div>), next)
    }

    /// Both ways to remove the saved model ask first, each in its own words.
    fn question(&self) -> Screen {
        let ui = self.ui;
        let (Some(asked), Some(saved)) = (self.settings.asked, self.saved) else {
            return self.start();
        };
        let (title, body, confirm) = match asked {
            Asked::SignInAgain => (
                ui.tr("Disconnect and sign in again?", "Отключить и войти снова?"),
                ui.tr(
                    "Freely stops using this model, and Grok Build opens its sign-in. Until you choose a model again, meetings only have a transcript.",
                    "Freely перестанет использовать эту модель, и Grok Build откроет вход. Пока вы снова не выберете модель, на встречах будет только транскрипт.",
                )
                .to_owned(),
                Next {
                    id: "grok-build-confirm-sign-in",
                    label: ui.tr("Disconnect and sign in", "Отключить и войти"),
                    press: Choice::GrokBuild(Step::ConfirmSignInAgain(saved.to_owned())).into(),
                },
            ),
            Asked::Disconnect => (
                ui.tr("Disconnect Grok Build?", "Отключить Grok Build?"),
                format!(
                    "{} {}",
                    ui.tr(
                        "You stay signed in to Grok Build until you sign out there.",
                        "Вход в Grok Build сохранится, пока вы не выйдете там.",
                    ),
                    editor::without_answers(ui.style),
                ),
                Next {
                    id: "grok-build-disconnect-confirm",
                    label: ui.tr("Disconnect", "Отключить"),
                    press: Choice::GrokBuild(Step::ConfirmDisconnect(saved.to_owned())).into(),
                },
            ),
        };
        ui.question(Question {
            id: "grok-build-question",
            title: title.into(),
            body,
            confirm,
            keep: (
                "grok-build-disconnect-cancel",
                editor::keep_connection(ui.style),
                Choice::GrokBuild(Step::KeepConnected),
            ),
            working: None,
        })
    }
}

fn not_installed(style: Style) -> &'static str {
    style.t(
        "Grok Build isn't on this PC",
        "На компьютере нет Grok Build",
    )
}

fn working_label(status: JobStatus, style: Style) -> &'static str {
    match status {
        JobStatus::SignIn => style.t("Waiting for your browser…", "Ждём браузер…"),
        JobStatus::Catalog => style.t(
            "Asking Grok Build for its models…",
            "Получаем список моделей…",
        ),
        JobStatus::Verify => editor::asking_a_test(style),
    }
}

impl Trouble {
    fn label(self, style: Style) -> &'static str {
        match self {
            Self::NotInstalled => style.t("Install the official Grok Build app and try again.", "Установите официальное приложение Grok Build и повторите попытку."),
            Self::SignInRequired => style.t("Nobody is signed in. The sign-in page opens in your browser.", "Вход не выполнен. Страница входа откроется в браузере."),
            Self::SignInFailed => style.t("Grok Build couldn't complete the sign-in. Try again.", "Grok Build не смог завершить вход. Повторите попытку."),
            Self::ModelUnavailable => style.t("This account can't use the selected model. Choose another one.", "Выбранная модель недоступна этому аккаунту. Выберите другую."),
            Self::Incompatible => style.t("Update the official Grok Build app and try again.", "Обновите официальное приложение Grok Build и повторите попытку."),
            Self::TimedOut => style.t("Grok Build didn't respond in time. Try again.", "Grok Build не ответил вовремя. Повторите попытку."),
            Self::VerificationFailed => style.t("Grok Build couldn't complete the test. Check your account limits or choose another connection.", "Grok Build не смог завершить проверку. Проверьте лимиты аккаунта или выберите другое подключение."),
            Self::Changed => style.t("The saved connection changed meanwhile. Check it and try again.", "Сохранённое подключение тем временем изменилось. Проверьте его и повторите попытку."),
            Self::Rejected => style.t("The Grok Build connection couldn't be saved. Try again.", "Не удалось сохранить подключение Grok Build. Повторите попытку."),
            Self::RequestFailed => style.t("Grok Build couldn't finish the request. Check your connection and account limits, then try again.", "Grok Build не завершил запрос. Проверьте интернет и лимиты аккаунта и повторите попытку."),
            Self::Unavailable => style.t("Grok Build is unavailable right now. Try again later.", "Grok Build сейчас недоступен. Повторите позже."),
        }
    }
}
