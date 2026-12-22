//! Choosing and connecting an AI: the page behind Prepare's row, the group
//! in Settings, and the editor of an API key, a model on this PC and a
//! custom server. One step at a time, as on the Mac.
use super::page::{self, Screen};
use super::setup::parts::{facts, under_field, Kind, Next, Ui};
use super::Style;
use crate::windows_app::accessibility::{
    AnswerEditorChoice, AnswerStep, Choice, Frame as AccessibilityFrame,
    Target as AccessibilityTarget,
};
use crate::windows_app::answer_setup::editor::{self, Editor, Model, Pager, Question};
use crate::windows_app::answer_setup::unused_key;
use crate::windows_app::answer_setup::words::{self, Lack};
use crate::windows_app::answer_setup::{
    AnswerSetup, AnswerSource, CustomAuthChoice, Page, Probe, Way, NO_ADDRESS, PROFILES,
};
use crate::windows_app::settings_window::{parts, rows};
use crate::windows_app::{Desktop, SetupWindow};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::official_page::OfficialPage;
use freely_desktop::theme::{space, Tone};
use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, CustomAnswerSettings, LocalAnswerProfile,
    LocalAnswerSettings,
};
use gpui::{div, prelude::*, px, rems, Context, Div, SharedString};

/// The saved AI: which model answers and who receives the text.
fn saved_answer(desktop: &Desktop, style: Style) -> Option<(String, String)> {
    let settings = &desktop.settings;
    let named = |model: &str, provider: &str| Some((model.to_owned(), provider.to_owned()));
    match Way::saved(settings)? {
        Way::ChatGpt => named(
            &settings.chatgpt_answer.as_ref()?.model_slug,
            style.t("ChatGPT plan", "План ChatGPT"),
        ),
        Way::GrokBuild => named(&settings.grok_build_answer.as_ref()?.model, "Grok Build"),
        Way::Custom => {
            let saved = settings.custom_answer.as_ref()?;
            let server = style.t("Custom server", "Свой сервер");
            let address = &saved.endpoint.base_url;
            Some((saved.model.clone(), format!("{server} · {address}")))
        }
        Way::Api => {
            let saved = settings.api_answer.as_ref()?;
            named(&saved.model, saved.provider.label())
        }
        Way::Local => {
            let saved = settings.local_answer.as_ref()?;
            named(&saved.model, local_profile_name(saved.profile))
        }
    }
}

/// Who receives the meeting's text when AI answers are on.
fn sharing(desktop: &Desktop, style: Style) -> String {
    let provider = saved_answer(desktop, style).map(|(_, provider)| provider);
    // A server's name stands before its address.
    let name = provider
        .as_deref()
        .and_then(|name| name.split(" · ").next());
    shared_with(
        name.and(Way::saved(&desktop.settings)),
        name.unwrap_or_default(),
        style,
    )
}

/// The same for one way to connect, or for none yet. A key is always billed.
pub(super) fn shared_with(way: Option<Way>, provider: &str, style: Style) -> String {
    match (way, style.russian()) {
        (None, false) => "Your AI gets the parts of the call an answer needs, and may charge for it. Local AI keeps them on this PC.".into(),
        (None, true) => "ИИ получает части разговора, нужные для ответа, и может брать за это плату. С локальным ИИ они остаются на этом компьютере.".into(),
        (Some(Way::Local), false) => "The model runs on this PC. The call stays here.".into(),
        (Some(Way::Local), true) => "Модель на этом компьютере. Разговор остаётся здесь.".into(),
        (Some(Way::Api), false) => format!(
            "{provider} gets the parts of the call an answer needs and bills them as API use."
        ),
        (Some(Way::Api), true) => format!(
            "{provider} получает части разговора, нужные для ответа, и берёт за это плату как за API."
        ),
        (Some(_), false) => {
            format!("{provider} gets the parts of the call an answer needs, and may charge for it.")
        }
        (Some(_), true) => format!(
            "{provider} получает части разговора, нужные для ответа, и может брать за это плату."
        ),
    }
}

/// One way to connect an AI, in the order every list of them keeps.
struct Provider {
    way: Way,
    id: &'static str,
    glyph: Icon,
    title: &'static str,
    /// What it costs and where the text goes.
    detail: &'static str,
}

fn providers(style: Style) -> [Provider; 5] {
    Way::ALL.map(|way| {
        let (id, glyph, title, detail) = match way {
            Way::ChatGpt => (
                "open-chatgpt-settings",
                Icon::Cloud,
                style.t("ChatGPT plan", "План ChatGPT"),
                style.t(
                    "Easiest with a subscription · text goes to OpenAI",
                    "Проще всего, если есть подписка · текст получает OpenAI",
                ),
            ),
            Way::Api => (
                "open-api-answers",
                Icon::Key,
                style.t("API key", "Ключ API"),
                style.t(
                    "OpenAI, Gemini, Mistral and others · needs a paid key",
                    "OpenAI, Gemini, Mistral и другие · нужен платный ключ",
                ),
            ),
            Way::GrokBuild => (
                "open-grok-build-settings",
                Icon::Cloud,
                "Grok Build",
                style.t(
                    "Needs the Grok Build app · text goes to xAI",
                    "Нужно приложение Grok Build · текст получает xAI",
                ),
            ),
            Way::Local => (
                "open-local-answers",
                Icon::Screen,
                style.t("Local AI", "Локальный ИИ"),
                style.t(
                    "Needs Ollama, LM Studio or llama-server · text stays here",
                    "Нужны Ollama, LM Studio или llama-server · текст остаётся здесь",
                ),
            ),
            Way::Custom => (
                "open-custom-answer",
                Icon::Server,
                style.t("Custom server", "Свой сервер"),
                style.t(
                    "Any OpenAI-compatible server · text goes to its address",
                    "Любой OpenAI-совместимый сервер · текст получает его адрес",
                ),
            ),
        };
        Provider {
            way,
            id,
            glyph,
            title,
            detail,
        }
    })
}

/// The ways to connect, as rows that open them. The one in use says so.
fn ways(
    ui: Ui<'_>,
    desktop: &Desktop,
    offered: impl Fn(Way) -> bool,
    choice: impl Fn(Way) -> Choice,
) -> Div {
    let used = Way::saved(&desktop.settings).zip(
        saved_answer(desktop, ui.style)
            .map(|(model, _)| format!("{} · {model}", ui.tr("In use", "Используется"))),
    );
    let offered = providers(ui.style)
        .into_iter()
        .filter(|provider| offered(provider.way));
    editor::choices().children(offered.map(|provider| {
        let used = used
            .as_ref()
            .filter(|(way, _)| *way == provider.way)
            .map(|(_, used)| used.clone().into());
        ui.opens(
            provider.id,
            Some(provider.glyph),
            provider.title,
            Some(used.unwrap_or_else(|| provider.detail.into())),
            choice(provider.way),
        )
    }))
}

/// The ways to connect. Once an AI is chosen, the other ones wait behind one
/// row: the chosen one is changed where it is shown.
fn more_ways(ui: Ui<'_>, desktop: &Desktop) -> Div {
    let used = Way::saved(&desktop.settings);
    let folds = used.is_some();
    let open = desktop.more_connections.open;
    let reveal = desktop.more_connections.reveal.clone();
    page::stack()
        .gap(px(space::XXS))
        .on_children_prepainted(move |rows, window, _| {
            if let Some(scroll) = reveal.take() {
                page::show(&scroll, rows, window);
            }
        })
        .when(folds, |list| {
            let label = ui.tr("Connect another AI", "Подключить другой ИИ");
            let state = if open {
                ui.tr("Expanded", "Развёрнуто")
            } else {
                ui.tr("Collapsed", "Свёрнуто")
            };
            list.child(page::rows().child(ui.unfolds(
                "toggle-connections",
                label,
                format!("{label} · {state}"),
                open,
                Kind::Button,
                Choice::MoreConnections,
            )))
        })
        .when(!folds || open, |list| {
            let others = |way| used != Some(way);
            list.child(ways(ui, desktop, others, Choice::Connect))
        })
}

/// The page behind Prepare's AI answers row: whether to have answers, who
/// gives them, and every way to connect another AI.
pub(super) fn choices(
    desktop: &Desktop,
    transcription_only: bool,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let ui = Ui { style, frame, cx };
    let saved = saved_answer(desktop, style);
    let only = transcription_only;
    let rejected = desktop.answers_rejected();
    let refused = rejected && !only;
    let rows = saved.map(|(model, recipient)| {
        // The same words and look as in the guide.
        let change = Way::saved(&desktop.settings).map(|way| {
            let label = ui.tr("Change connection", "Изменить подключение");
            ui.change("change-connection", label, Choice::Connect(way))
        });
        page::rows()
            .gap(px(space::XXS))
            .child(ui.changeable(
                "setup-use-answers",
                model,
                Some(recipient.into()),
                change,
                !only,
                Choice::AnswerMode {
                    transcription_only: false,
                },
            ))
            .child(
                ui.option(
                    "setup-transcription-only",
                    style.t("Transcription only", "Только расшифровка"),
                    Some(
                        style
                            .t(
                                "No AI answers or screen questions in this meeting",
                                "Без ответов ИИ и вопросов по экрану на этой встрече",
                            )
                            .into(),
                    ),
                    None,
                    (Mark::Radio, only),
                    Choice::AnswerMode {
                        transcription_only: true,
                    },
                ),
            )
    });
    let body = page::stack().gap(px(space::L));
    let body = if refused {
        body.child(ui.trouble(Tone::Danger, reconnect_notice(style), None))
            .children(rows)
    } else {
        let copy = sharing(desktop, style);
        let line = parts::marked(
            page::sentence(copy.clone()),
            frame,
            AccessibilityTarget::AnswerModeStatus,
            &copy,
        );
        match rows {
            Some(rows) => body.child(page::explained(line, rows, space::L)),
            None => body.child(line),
        }
    };
    body.child(more_ways(ui, desktop))
}

/// The same connection on the AI answers page of Settings.
pub(super) fn render_answer_preferences(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let rejected = desktop.answers_rejected();
    let saved = saved_answer(desktop, style).zip(Way::saved(&desktop.settings));
    let connected = saved.is_some();
    let state = if rejected {
        ui.trouble(Tone::Danger, reconnect_notice(style), None)
    } else if connected {
        ui.sentence(sharing(desktop, style))
    } else {
        ui.sentence(style.t(
            "No AI is connected, so meetings only have a transcript.",
            "ИИ не подключён, поэтому на встречах будет только транскрипт.",
        ))
    };
    let used = saved.map(|((model, recipient), way)| {
        let glyph = providers(style)
            .into_iter()
            .find_map(|provider| (provider.way == way).then_some(provider.glyph));
        page::rows().child(ui.opens(
            "settings-saved-answers",
            glyph,
            model,
            Some(recipient.into()),
            Choice::Connect(way),
        ))
    });
    let more = more_ways(ui, desktop);
    let group = rows::group(style.t("Connection", "Подключение"));
    if style.theme.contrast {
        // Its rows have outlines, and a line beside one would look like a
        // second edge.
        let all = rows::row().child(state).children(used).child(more);
        return group.row(all).build(style.theme);
    }
    // Rows that can be pressed reach further out than the words around them.
    let pressed = |row| rows::row().py(px(space::XS)).child(row);
    group
        .row(rows::row().child(state))
        .row_when(used.map(pressed))
        .row(pressed(more))
        .build(style.theme)
}

/// The name of a server on this PC or in its network.
pub(super) fn local_profile_name(profile: LocalAnswerProfile) -> &'static str {
    AnswerSource::Local(profile).name()
}

pub(super) fn reconnect_notice(style: Style) -> &'static str {
    style.t(
        "Freely couldn't access your saved AI model. Reconnect it or choose transcription only.",
        "Нет доступа к сохранённой модели ИИ. Подключите её заново или выберите только расшифровку.",
    )
}

pub(super) fn selected_answer(desktop: &Desktop, style: Style) -> Option<String> {
    if let Some(plan) = &desktop.settings.chatgpt_answer {
        return Some(format!(
            "{} · {}",
            style.t("ChatGPT plan", "План ChatGPT"),
            plan.model_slug,
        ));
    }
    if let Some(saved) = &desktop.settings.grok_build_answer {
        return Some(format!("Grok Build · {}", saved.model));
    }
    if let Some(saved) = &desktop.settings.custom_answer {
        return Some(format!(
            "{} · {} · {} · {}",
            style.t("Custom server", "Свой сервер"),
            saved.endpoint.base_url,
            saved.model,
            style.t("Server billing", "Условия оплаты сервера"),
        ));
    }
    if let Some(saved) = &desktop.settings.api_answer {
        return Some(format!(
            "{} · {} · {}",
            saved.provider.label(),
            saved.model,
            style.t("API billing", "Оплата по API"),
        ));
    }
    desktop
        .settings
        .local_answer
        .as_ref()
        .map(|saved| saved.model.clone())
}

pub(super) fn render_answer_setup(
    desktop: &Desktop,
    editor: &AnswerSetup,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let pages = Pages {
        desktop,
        setup: editor,
        ui: Editor {
            ui: Ui {
                style,
                frame: accessibility,
                cx,
            },
            result: AccessibilityTarget::AnswerProbeStatus,
        },
    };
    match editor.shown() {
        Page::Ways => pages.ways(),
        Page::Providers => pages.providers(),
        Page::Apps => pages.apps(),
        Page::Details => match editor.source {
            AnswerSource::Local(profile) => pages.server(profile),
            AnswerSource::Api(provider) => pages.key(provider),
            AnswerSource::Custom => pages.custom(),
        },
        Page::Connection => pages.connection(),
        Page::Models => pages.models(),
        Page::Review => pages.review(),
        Page::Disconnect => pages.disconnect(),
    }
}

struct Pages<'a> {
    desktop: &'a Desktop,
    setup: &'a AnswerSetup,
    ui: Editor<'a>,
}

impl Pages<'_> {
    /// A step of this editor, bound to the revision on screen.
    fn step(&self, step: AnswerStep) -> Choice {
        Choice::AnswerEditor(AnswerEditorChoice {
            step,
            editor: self.setup.address.entity_id(),
            revision: self.setup.accessibility_revision(),
        })
    }

    fn busy(&self) -> bool {
        self.setup.probing().is_some()
    }

    fn page(&self, id: &'static str, title: impl Into<SharedString>, body: Div) -> Screen {
        let title = title.into();
        let marker = self.ui.says(&title);
        Screen::new(id, title, body)
            .named(marker)
            .back(Some(self.ui.way_back(
                "answer-back",
                self.ui.tr("Back", "Назад"),
                self.step(AnswerStep::Back),
            )))
    }

    fn next(&self, id: &'static str, label: &'static str, ready: bool, step: AnswerStep) -> Next {
        Next {
            id,
            label: if self.busy() {
                editor::checking(self.ui.style)
            } else {
                label
            },
            press: self.step(step).held(self.busy() || !ready),
        }
    }

    /// What a check is doing.
    fn working(&self) -> Option<String> {
        let ui = self.ui;
        Some(match (self.setup.probing()?, self.setup.source) {
            // The row that offers the image test says how it goes.
            (Probe::Image, _) => return None,
            (Probe::Model { .. }, _) => editor::asking_a_test(ui.style).to_owned(),
            (Probe::Catalog, AnswerSource::Custom) => ui
                .tr(
                    "Asking the server for its models…",
                    "Получаем список моделей…",
                )
                .to_owned(),
            (Probe::Catalog, source @ AnswerSource::Local(_)) => {
                let name = source.name();
                if ui.style.russian() {
                    format!("Ищем {name}…")
                } else {
                    format!("Looking for {name}…")
                }
            }
            (Probe::Catalog, source @ AnswerSource::Api(_)) => {
                let name = source.name();
                if ui.style.russian() {
                    "Получаем список моделей…".to_owned()
                } else {
                    format!("Asking {name} for its models…")
                }
            }
        })
    }

    /// How the last step ended.
    fn result(&self) -> Option<Div> {
        let copy = words::failure(self.setup.source, self.setup.error.as_ref()?, self.ui.style);
        Some(self.ui.status(Tone::Danger, copy, None))
    }

    /// The change is saved, and one thing is left behind.
    fn left_behind(&self) -> Option<Div> {
        self.setup.cleanup_error.then(|| {
            unused_key::notice(
                self.ui.ui,
                self.ui.result,
                self.setup.unused_key.as_ref(),
                "answer-remove-unused-key",
                self.step(AnswerStep::RemoveUnusedKey).held(self.busy()),
            )
        })
    }

    fn ways(&self) -> Screen {
        let ui = self.ui;
        let every = |_| true;
        let rows = ways(ui.ui, self.desktop, every, |way| {
            self.step(match way {
                Way::ChatGpt => AnswerStep::OpenChatGpt,
                Way::GrokBuild => AnswerStep::OpenGrokBuild,
                way => AnswerStep::Way(way),
            })
        });
        let line = ui.sentence(sharing(self.desktop, ui.style));
        let body = page::stack()
            .gap(px(space::L))
            .children(self.left_behind())
            .child(page::explained(line, rows, space::L));
        let title = ui.tr("Which AI should answer?", "Какой ИИ будет отвечать?");
        self.page("answer-ways", title, body)
    }

    /// "In use · model" for the source of the saved connection.
    fn used(&self, source: AnswerSource) -> Option<SharedString> {
        let settings = &self.desktop.settings;
        let model = match source {
            AnswerSource::Local(profile) => {
                let saved = settings.local_answer.as_ref()?;
                (saved.profile == profile).then_some(&saved.model)?
            }
            AnswerSource::Api(provider) => {
                let saved = settings.api_answer.as_ref()?;
                (saved.provider == provider).then_some(&saved.model)?
            }
            AnswerSource::Custom => return None,
        };
        Some(format!("{} · {model}", self.ui.tr("In use", "Используется")).into())
    }

    fn providers(&self) -> Screen {
        let rows = editor::choices().children(ApiAnswerProvider::ALL.into_iter().enumerate().map(
            |(index, provider)| {
                let source = AnswerSource::Api(provider);
                self.ui.opens(
                    SharedString::from(format!("api-provider-{index}")),
                    None,
                    provider.label(),
                    self.used(source),
                    self.step(AnswerStep::Source(source)).held(self.busy()),
                )
            },
        ));
        let title = self
            .ui
            .tr("Whose API key do you have?", "От кого ваш ключ API?");
        self.page("answer-providers", title, rows)
    }

    fn apps(&self) -> Screen {
        let ui = self.ui;
        let rows = editor::choices().children(PROFILES.into_iter().enumerate().map(
            |(index, (profile, name))| {
                let source = AnswerSource::Local(profile);
                ui.opens(
                    SharedString::from(format!("local-profile-{index}")),
                    None,
                    name,
                    Some(
                        self.used(source)
                            .unwrap_or_else(|| about(profile, ui.style).into()),
                    ),
                    self.step(AnswerStep::Source(source)).held(self.busy()),
                )
            },
        ));
        let body = page::stack()
            .gap(px(space::M))
            .child(ui.sentence(on_this_pc(ui.style)))
            .child(rows)
            // Someone with none of the three still has a way on.
            .when(self.desktop.settings.local_answer.is_none(), |body| {
                body.child(
                    page::stack()
                        .gap(px(space::XS))
                        .child(ui.sentence(ui.tr(
                            "None of these yet? Ollama is the simplest to start with.",
                            "Пока ничего из этого нет? Проще всего начать с Ollama.",
                        )))
                        .child(ui.get(
                            "local-get-ollama",
                            ui.tr("Get Ollama", "Скачать Ollama"),
                            OfficialPage::Ollama,
                        )),
                )
            });
        let title = ui.tr(
            "Which app runs your model?",
            "Какое приложение запускает модель?",
        );
        self.page("answer-apps", title, body)
    }

    fn server(&self, profile: LocalAnswerProfile) -> Screen {
        let (setup, ui) = (self.setup, self.ui);
        let name = local_profile_name(profile);
        // What the app itself lacks is said by the headline, so the line
        // under it only says the way out.
        let lack = setup.error.as_deref().and_then(Lack::of);
        let (title, help) = match lack {
            Some(lack) => {
                let (title, copy) = lack.copy(profile, ui.style);
                let read = format!("{title}. {copy}");
                (title, ui.told_result(page::sentence(copy), &read))
            }
            None => (
                if ui.style.russian() {
                    format!("Где работает {name}?")
                } else {
                    format!("Where is {name} running?")
                },
                ui.sentence(words::starting(profile, ui.style)),
            ),
        };
        let address = ui.field(
            "local-address",
            ui.tr("Server address", "Адрес сервера"),
            Some(setup.address.read(ui.cx).value()),
            &setup.address,
            ui.to(&setup.address),
        );
        let ready = !setup.address.read(ui.cx).value().trim().is_empty();
        let label = if lack.is_some() {
            ui.tr("Try again", "Повторить")
        } else {
            ui.tr("Show models", "Показать модели")
        };
        let next = self.next("load-answer-models", label, ready, AnswerStep::LoadModels);
        let result = self.result().filter(|_| lack.is_none()).map(under_field);
        let body = editor::body()
            .child(help)
            .child(
                page::stack()
                    .gap(px(space::M))
                    .child(address)
                    .children(result),
            )
            .child(ui.sentence(disclosure(profile, ui.style)));
        let body = ui.on_return(body, &[&setup.address], next.press.clone());
        let screen = self.page("answer-server", title, body);
        let screen = if lack.is_some() {
            screen.trouble(None::<Div>)
        } else {
            screen
        };
        let screen = ui.waits(
            screen,
            (!ready).then(|| ui.tr("Enter the address first", "Сначала введите адрес")),
        );
        ui.primary(ui.working(screen, self.working()), next)
    }

    fn key(&self, provider: ApiAnswerProvider) -> Screen {
        let (setup, ui) = (self.setup, self.ui);
        let name = provider.label();
        let russian = ui.style.russian();
        let title = if russian {
            format!("Вставьте ключ API {name}")
        } else {
            format!("Paste your {name} API key")
        };
        let label = ui.tr("API key", "Ключ API");
        let typed = setup.key.read(ui.cx).has_secret();
        let held = setup.has_pending_key() && !typed;
        let field = if held {
            let change = self.step(AnswerStep::ChangeDetails).held(self.busy());
            ui.labelled(label, ui.held_key("change-answer-key", change))
        } else {
            ui.field(
                "focus-api-key",
                label,
                self.dots(typed),
                &setup.key,
                ui.to(&setup.key),
            )
        };
        let facts = if russian {
            [
                "Freely хранит ключ в диспетчере учётных данных Windows на этом компьютере.".to_owned(),
                format!("{name} получит ключ сейчас, а потом — фрагменты разговора, нужные для ответов."),
                format!("{name} берёт плату за API отдельно от любой подписки."),
            ]
        } else {
            [
                "Freely keeps the key in Windows Credential Manager on this PC.".to_owned(),
                format!(
                    "{name} receives the key now, and later the parts of a call an answer needs."
                ),
                format!("{name} bills API use separately from any subscription."),
            ]
        };
        let read = facts.join(" ");
        let lines = self::facts(
            ui.style,
            [Icon::Lock, Icon::Cloud, Icon::Info].into_iter().zip(facts),
        );
        let ready = held || typed;
        let next = self.next(
            "load-answer-models",
            ui.tr("Check key", "Проверить ключ"),
            ready,
            AnswerStep::LoadModels,
        );
        let body = editor::body()
            .pt(px(space::M))
            .child(
                page::stack()
                    .gap(px(space::M))
                    .child(field)
                    .children(self.result().map(under_field))
                    .children((!held).then(|| {
                        under_field(
                            ui.get(
                                "answer-get-key",
                                ui.tr("Get a key", "Получить ключ"),
                                OfficialPage::ApiKey(provider),
                            )
                            // High contrast outlines it, so the outline and
                            // not the icon lines up with the field.
                            .when(ui.style.theme.contrast, |link| link.ml(rems(0.625))),
                        )
                    })),
            )
            .child(ui.read(lines, read));
        let body = ui.on_return(body, &[&setup.key], next.press.clone());
        let screen = self.page("answer-key", title, body);
        let screen = ui.waits(screen, (!ready).then(|| paste_first(ui.style)));
        ui.primary(ui.working(screen, self.working()), next)
    }

    /// What UI Automation reads after a key field's name: only that it
    /// holds something.
    fn dots(&self, typed: bool) -> Option<&'static str> {
        typed.then(|| self.ui.tr("Entered", "Введён"))
    }

    fn custom(&self) -> Screen {
        let (setup, ui) = (self.setup, self.ui);
        let saved = self.desktop.settings.custom_answer.is_some();
        let keyed = setup.custom_auth != Some(CustomAuthChoice::NoAuth);
        let typed = setup.key.read(ui.cx).has_secret();
        let reusable = setup.can_reuse_custom_key(&self.desktop.settings, ui.cx);
        let staged = setup.has_staged_custom_key();
        let address = setup.address.read(ui.cx).value();
        let missing = if address.trim().is_empty() {
            Some(ui.tr("Enter the address first", "Сначала введите адрес"))
        } else if keyed && !(typed || staged || reusable) {
            Some(paste_first(ui.style))
        } else {
            None
        };
        let field = ui.field(
            "custom-answer-address-field",
            ui.tr("Server address", "Адрес сервера"),
            Some(address),
            &setup.address,
            ui.to(&setup.address),
        );
        let segment = |id, label, auth| {
            ui.segment(
                id,
                label,
                label,
                setup.custom_auth == Some(auth),
                self.step(AnswerStep::CustomAuth(auth)).held(self.busy()),
            )
        };
        let access = ui.labelled(
            ui.tr("Sign in with", "Вход"),
            div().flex().child(
                kit::segmented(ui.style.theme)
                    .child(segment(
                        "custom-answer-api-key",
                        ui.tr("API key", "Ключ API"),
                        CustomAuthChoice::ApiKey,
                    ))
                    .child(segment(
                        "custom-answer-no-key",
                        ui.tr("No key", "Без ключа"),
                        CustomAuthChoice::NoAuth,
                    )),
            ),
        );
        let key = keyed.then(|| {
            let note = if staged {
                ui.tr(
                    "Entered for this address. Paste another key to replace it.",
                    "Введён для этого адреса. Чтобы заменить, вставьте другой ключ.",
                )
            } else if reusable && !self.desktop.answers_rejected() {
                ui.tr(
                    "Saved in Windows Credential Manager. Leave this empty to keep it.",
                    "Хранится в диспетчере учётных данных Windows. Чтобы оставить его, не заполняйте поле.",
                )
            } else {
                ui.tr(
                    "Goes to this server only. Freely keeps it in Windows Credential Manager.",
                    "Уходит только на этот сервер. Freely хранит его в диспетчере учётных данных Windows.",
                )
            };
            page::stack()
                .gap(px(space::S))
                .child(ui.field("custom-answer-key-field", ui.tr("API key", "Ключ API"), self.dots(typed || staged), &setup.key, ui.to(&setup.key)))
                .child(under_field(ui.sentence(note)))
        });
        // A wrong address is told under the address, anything else about
        // the server under both fields.
        let result = self.result().map(under_field);
        let (wrong_address, result) = match setup.error.as_deref() {
            Some(NO_ADDRESS) => (result, None),
            _ => (None, result),
        };
        let form = page::stack()
            .gap(px(space::L))
            .child(
                page::stack()
                    .gap(px(space::S))
                    .child(field)
                    .children(wrong_address),
            )
            .child(access)
            .children(key)
            .children(result);
        let help = ui.sentence(ui.tr(
            "Any server that works with the OpenAI API will do.",
            "Подойдёт любой сервер, совместимый с API OpenAI.",
        ));
        let receives = ui.tr(
            "Your questions and the parts of a call they need go to this server. It may charge for them.",
            "Ваши вопросы и нужные для них фрагменты разговора уходят на этот сервер. Он может брать за это плату.",
        );
        let next = self.next(
            "load-answer-models",
            ui.tr("Show models", "Показать модели"),
            missing.is_none(),
            AnswerStep::LoadModels,
        );
        let body = editor::body()
            .when(!saved, |body| body.child(help))
            .when(saved, |body| body.pt(px(space::M)))
            .child(form)
            .child(ui.read(
                self::facts(ui.style, [(Icon::Cloud, receives.to_owned())]),
                receives,
            ));
        let body = ui.on_return(body, &[&setup.address, &setup.key], next.press.clone());
        let title = if saved {
            ui.tr("Change your server", "Изменение вашего сервера")
        } else {
            ui.tr("Connect your own server", "Подключите свой сервер")
        };
        let screen = self.page("answer-custom", title, body);
        let screen = ui.waits(screen, missing);
        ui.primary(ui.working(screen, self.working()), next)
    }

    fn models(&self) -> Screen {
        let (setup, ui) = (self.setup, self.ui);
        let models = setup.models.as_deref().unwrap_or_default();
        let name = setup.source.name();
        let saved = match setup.source {
            AnswerSource::Local(_) => self.desktop.settings.local_answer.is_some(),
            AnswerSource::Api(_) => self.desktop.settings.api_answer.is_some(),
            AnswerSource::Custom => self.desktop.settings.custom_answer.is_some(),
        };
        let cost = match (setup.source, ui.style.russian()) {
            (AnswerSource::Local(profile), _) => Some(disclosure(profile, ui.style)),
            (AnswerSource::Api(_), false) => Some(format!(
                "Freely tests the model with one short made-up question. {name} bills it as API use."
            )),
            (AnswerSource::Api(_), true) => Some(format!(
                "Freely проверит модель одним коротким придуманным вопросом. {name} возьмёт за него плату как за API."
            )),
            // The next page names the recipient and what the test may cost.
            (AnswerSource::Custom, _) => None,
        };
        // What went wrong takes the place of the advice, but never of the cost.
        let result = self.result();
        let choosing = editor::choosing(models.len(), saved, ui.style)
            .filter(|_| result.is_none())
            .map(str::to_owned);
        let help = [cost, choosing]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let shown = setup.finder.shelf.shown(models);
        let mut rows: Vec<_> = shown
            .rows
            .iter()
            .map(|&index| Model {
                index,
                name: models[index].clone(),
                detail: None,
                selected: setup.chosen == Some(index),
                choice: self.step(AnswerStep::Model(index)),
            })
            .collect();
        // A service can take names that it does not list, such as a model
        // that was made for this account. Its row keeps its place once it is
        // chosen.
        if let Some(name) = &setup.typed_model {
            rows.push(Model {
                index: models.len(),
                name: name.clone(),
                detail: None,
                selected: setup.chosen == Some(models.len()),
                choice: self.step(AnswerStep::Model(models.len())),
            });
        } else if let Some(name) = setup.unlisted_name() {
            rows.push(Model {
                index: models.len(),
                name: match ui.style.russian() {
                    false => format!("Use \"{name}\""),
                    true => format!("Взять «{name}»"),
                },
                detail: Some(
                    ui.tr(
                        "Not in the list. The test shows whether it works.",
                        "В списке её нет. Проверка покажет, работает ли она.",
                    )
                    .into(),
                ),
                selected: false,
                choice: self.step(AnswerStep::TypedModel),
            });
        }
        let exact = matches!(setup.source, AnswerSource::Api(_));
        let search = setup
            .searches()
            .then(|| ui.search("find-answer-model", &setup.finder, exact, self.busy()))
            .flatten();
        let pager = ui.pager(Pager {
            page: shown.page,
            len: shown.found,
            previous: ("answer-prev", self.step(AnswerStep::PreviousModels)),
            next: ("answer-next", self.step(AnswerStep::NextModels)),
            disabled: self.busy(),
        });
        let body = page::stack()
            .gap(px(space::L))
            .when(!help.is_empty(), |body| body.child(ui.sentence(help)))
            .children(result)
            .children(search)
            .children(pager)
            // The row of a typed name says that it is not in the list.
            .children(ui.nothing_found(rows.len()))
            .child(ui.models("answer-model", rows, self.busy()));
        let review = setup.source == AnswerSource::Custom;
        let next = self.next(
            "use-answer-model",
            if review {
                ui.tr("Continue", "Продолжить")
            } else {
                editor::use_model(ui.style)
            },
            setup.chosen.is_some(),
            AnswerStep::UseModel(setup.chosen.unwrap_or_default()),
        );
        let fields: Vec<_> = setup.finder.field.iter().collect();
        let body = ui.on_return(body, &fields, next.press.clone());
        let screen = self.page(
            // Another page of models starts at its top.
            ["answer-models", "answer-models-odd"][shown.page % 2],
            editor::which_model(ui.style),
            body,
        );
        let screen = ui.waits(
            screen,
            setup
                .chosen
                .is_none()
                .then(|| editor::choose_a_model(ui.style)),
        );
        ui.primary(ui.working(screen, self.working()), next)
    }

    /// Who receives the test and what it costs, before anything is sent.
    fn review(&self) -> Screen {
        let (setup, ui) = (self.setup, self.ui);
        let (recipient, keyed) = setup.custom_recipient().unwrap_or_default();
        let model = setup.custom_model.as_deref().unwrap_or_default();
        let test = ui.tr(
            "Freely sends one short made-up question. The server may charge for it.",
            "Freely отправит один короткий придуманный вопрос. Сервер может взять за него плату.",
        );
        let later = ui.tr(
            "Later it receives your questions and the parts of a call they need.",
            "Потом он будет получать ваши вопросы и нужные для них фрагменты разговора.",
        );
        let rows = vec![
            ui.told_value(
                Icon::Server,
                ui.tr("Server address", "Адрес сервера"),
                &recipient,
            ),
            ui.told_value(Icon::Hint, ui.tr("Model", "Модель"), model),
            ui.told_value(
                Icon::Key,
                ui.tr("API key", "Ключ API"),
                if keyed {
                    ui.tr(
                        "The server receives your API key",
                        "Сервер получит ваш ключ API",
                    )
                } else {
                    ui.tr("No key is sent", "Ключ не отправляется")
                },
            ),
        ];
        // What the test may cost is read before the details, also where
        // those need scrolling.
        let body = page::stack()
            .gap(px(space::L))
            .child(ui.sentence(test))
            .children(self.result())
            .child(ui.settings(rows))
            .child(ui.read(
                self::facts(ui.style, [(Icon::Cloud, later.to_owned())]),
                later,
            ));
        let title = ui.tr("Send a test request?", "Отправить пробный запрос?");
        let next = self.next(
            "confirm-custom-answer-test",
            ui.tr("Test and connect", "Проверить и подключить"),
            true,
            AnswerStep::ConfirmTest,
        );
        let screen = self.page("answer-review", title, body);
        ui.primary(ui.working(screen, self.working()), next)
    }

    fn connection(&self) -> Screen {
        let settings = &self.desktop.settings;
        if let Some(saved) = &settings.api_answer {
            self.api_connection(saved)
        } else if let Some(saved) = &settings.local_answer {
            self.local_connection(saved)
        } else if let Some(saved) = &settings.custom_answer {
            self.custom_connection(saved)
        } else {
            self.ways()
        }
    }

    /// The row of the saved model, which loads the list to choose from.
    fn model_row(&self, model: &str) -> page::Adaptive {
        let ui = self.ui;
        let asking = self
            .working()
            .map(|copy| ui.asking("answer-models-working", &copy).into_any_element());
        ui.setting(
            "load-answer-models",
            Icon::Hint,
            ui.tr("Model", "Модель"),
            model,
            asking,
            self.step(AnswerStep::LoadModels).held(self.busy()),
        )
    }

    /// A saved connection: what it means, how the last step ended, its
    /// parts, and the way to leave it.
    fn saved(
        &self,
        title: String,
        help: Option<String>,
        rows: Vec<page::Adaptive>,
        name: &str,
    ) -> Screen {
        let ui = self.ui;
        let disconnect = parts::composed_name(ui.tr("Disconnect", "Отключить"), name);
        let body = page::stack()
            .gap(px(space::L))
            .children(help.map(|help| ui.sentence(help)))
            .children(self.left_behind())
            .children(self.result().or_else(|| self.refused()))
            .child(ui.settings(rows))
            .child(ui.disconnect(
                "answer-disconnect",
                disconnect,
                self.step(AnswerStep::Disconnect).held(self.busy()),
            ));
        self.page("answer-connection", title, body)
    }

    /// Why a saved connection cannot answer, where no headline says it.
    fn refused(&self) -> Option<Div> {
        let (ui, settings) = (self.ui, &self.desktop.settings);
        if !self.desktop.answers_rejected() || settings.api_answer.is_some() {
            return None;
        }
        let copy = match (&settings.custom_answer, &settings.local_answer) {
            (Some(saved), _) if saved.endpoint.auth.credential_id().is_some() => ui
                .tr(
                    "The server refused this key. Enter another one.",
                    "Сервер отклонил этот ключ. Введите другой.",
                )
                .to_owned(),
            (Some(_), _) => ui
                .tr(
                    "The server wants a key. Check the address or choose API key.",
                    "Сервер требует ключ. Проверьте адрес или выберите «Ключ API».",
                )
                .to_owned(),
            (None, saved) => words::wants_a_key(saved.as_ref()?.profile, ui.style.russian()),
        };
        Some(ui.status(Tone::Danger, copy, None))
    }

    fn api_connection(&self, saved: &ApiAnswerSettings) -> Screen {
        let ui = self.ui;
        let provider = saved.provider.label();
        let rejected = self.desktop.answers_rejected();
        let shared = || shared_with(Some(Way::Api), provider, ui.style);
        let (title, help) = match (rejected, ui.style.russian()) {
            (false, false) => (format!("Connected to {provider}"), shared()),
            (false, true) => (format!("{provider} подключён"), shared()),
            // The headline says what happened, so this says the way out.
            (true, false) => (
                format!("{provider} refused the connection"),
                "The key may have been revoked, or it no longer reaches this model.".to_owned(),
            ),
            (true, true) => (
                format!("{provider} отклонил подключение"),
                "Возможно, ключ отозван или больше не даёт доступа к этой модели.".to_owned(),
            ),
        };
        let mut rows = vec![self.model_row(&saved.model)];
        if !rejected {
            rows.push(ui.setting(
                "change-answer-key",
                Icon::Key,
                ui.tr("API key", "Ключ API"),
                in_the_vault(ui.style),
                None,
                self.step(AnswerStep::ChangeDetails).held(self.busy()),
            ));
            rows.extend(self.images(saved));
        }
        rows.push(ui.setting(
            "change-answer-provider",
            Icon::Cloud,
            ui.tr("Provider", "Провайдер"),
            provider,
            None,
            self.step(AnswerStep::ChangeSource).held(self.busy()),
        ));
        let name = format!("{provider} · {}", saved.model);
        let screen = self.saved(title, Some(help), rows, &name);
        if !rejected {
            return screen;
        }
        // A refused key has one way on. Everything else is a choice.
        ui.primary(
            screen.trouble(None::<Div>),
            Next {
                id: "enter-new-answer-key",
                label: ui.tr("Enter a new key", "Ввести новый ключ"),
                press: self.step(AnswerStep::ChangeDetails).held(self.busy()),
            },
        )
    }

    fn local_connection(&self, saved: &LocalAnswerSettings) -> Screen {
        let ui = self.ui;
        let name = local_profile_name(saved.profile);
        let title = if self.desktop.answers_rejected() {
            editor::uncertain(ui.style).to_owned()
        } else if ui.style.russian() {
            format!("{name} подключён")
        } else {
            format!("Connected to {name}")
        };
        let rows = vec![
            self.model_row(&saved.model),
            ui.setting(
                "change-answer-address",
                Icon::Server,
                ui.tr("Server address", "Адрес сервера"),
                &saved.endpoint,
                None,
                self.step(AnswerStep::ChangeDetails).held(self.busy()),
            ),
            ui.setting(
                "change-answer-app",
                Icon::Screen,
                ui.tr("App", "Приложение"),
                name,
                None,
                self.step(AnswerStep::ChangeSource).held(self.busy()),
            ),
        ];
        let named = format!("{name} · {}", saved.model);
        let help = Some(disclosure(saved.profile, ui.style));
        let screen = self.saved(title, help, rows, &named);
        if !self.desktop.answers_rejected() {
            return screen;
        }
        ui.primary(
            screen,
            Next {
                id: "answer-local-to-custom",
                label: ui.tr("Use Custom server", "Выбрать «Свой сервер»"),
                press: self.step(AnswerStep::Way(Way::Custom)).held(self.busy()),
            },
        )
    }

    fn custom_connection(&self, saved: &CustomAnswerSettings) -> Screen {
        let ui = self.ui;
        let rejected = self.desktop.answers_rejected();
        let title = if rejected {
            ui.tr("Check your server", "Проверьте свой сервер")
        } else {
            ui.tr("Your server is connected", "Ваш сервер подключён")
        };
        let keyed = saved.endpoint.auth.credential_id().is_some();
        let help = (!rejected).then(|| {
            ui.tr(
                "Your questions and the parts of a call they need go to this server. It may charge for them.",
                "Ваши вопросы и нужные для них фрагменты разговора уходят на этот сервер. Он может брать за это плату.",
            )
            .to_owned()
        });
        let rows = vec![
            self.model_row(&saved.model),
            ui.setting(
                "change-answer-address",
                Icon::Server,
                ui.tr("Server address", "Адрес сервера"),
                &saved.endpoint.base_url,
                None,
                self.step(AnswerStep::ChangeDetails).held(self.busy()),
            ),
            ui.setting(
                "change-answer-key",
                Icon::Key,
                ui.tr("API key", "Ключ API"),
                if keyed {
                    in_the_vault(ui.style)
                } else {
                    ui.tr("No key", "Без ключа")
                },
                None,
                self.step(AnswerStep::ChangeDetails).held(self.busy()),
            ),
        ];
        let name = format!("{} · {}", saved.endpoint.base_url, saved.model);
        let screen = self.saved(title.to_owned(), help, rows, &name);
        if !rejected {
            return screen;
        }
        let label = if keyed {
            ui.tr("Enter a new key", "Ввести новый ключ")
        } else {
            ui.tr("Change connection", "Изменить подключение")
        };
        ui.primary(
            screen,
            Next {
                id: "enter-new-answer-key",
                label,
                press: self.step(AnswerStep::ChangeDetails).held(self.busy()),
            },
        )
    }

    /// Whether the model can answer questions about the screen, and the test
    /// that finds out. Its words name what it sends and what it costs.
    fn images(&self, saved: &ApiAnswerSettings) -> Option<page::Adaptive> {
        let (setup, ui) = (self.setup, self.ui);
        if !saved.provider.supports_image_probe() {
            return None;
        }
        let title = ui.tr("Screen questions", "Вопросы по экрану");
        if saved.image_input_verified() {
            let copy = ui.tr("This model can see the screen", "Эта модель видит экран");
            return Some(ui.told_value(Icon::Screen, title, copy));
        }
        let testing = matches!(setup.probing(), Some(Probe::Image));
        let ready = setup.can_verify_saved_image(saved, ui.cx);
        if !ready && !self.busy() {
            return None;
        }
        let disclosure = ui.tr(
            "Not tested yet. The test sends a made-up picture and is billed as API use.",
            "Ещё не проверено. Проверка отправит придуманную картинку и оплачивается как API.",
        );
        let words = if testing {
            ui.asking(
                "answer-image-working",
                ui.tr("Sending a test picture…", "Отправляем тестовую картинку…"),
            )
        } else if setup.image_failed {
            ui.status(
                Tone::Danger,
                ui.tr(
                    "This model didn't pass. Another test sends a made-up picture and is billed as API use.",
                    "Модель не прошла проверку. Новая проверка отправит придуманную картинку и оплачивается как API.",
                ),
                None,
            )
        } else {
            ui.sentence(disclosure)
        };
        let label = ui.tr("Test", "Проверить");
        let shown = saved.clone();
        let name = format!(
            "{label} · {} · {}. {disclosure}",
            saved.provider.label(),
            saved.model
        );
        // While a check runs the button stays visible but carries no action.
        let control = parts::page_button(
            ui.style,
            ui.cx,
            kit::button("verify-saved-answer-image", label)
                .role(Role::Secondary)
                .size(Size::Small),
            ready,
            move |view, _, cx| view.verify_saved_answer_image(&shown, cx),
        )
        .flex_none();
        let control = match ui.frame {
            Some(frame) if ready => {
                control
                    .relative()
                    .child(frame.marker(AccessibilityTarget::TestImage, name, None))
            }
            Some(frame) => control
                .relative()
                .child(frame.disabled_choice_marker(name, Choice::Unavailable)),
            None => control,
        };
        Some(ui.told(Icon::Screen, title, words, Some(control)))
    }

    fn disconnect(&self) -> Screen {
        let ui = self.ui;
        let settings = &self.desktop.settings;
        let label = ui.tr("Disconnect", "Отключить");
        let (title, lost) = if let Some(saved) = &settings.custom_answer {
            let keyed = saved.endpoint.auth.credential_id().is_some();
            (
                ui.tr("Disconnect this server?", "Отключить этот сервер?")
                    .to_owned(),
                if keyed {
                    ui.tr(
                        "Freely forgets this server and removes its key from Windows Credential Manager.",
                        "Freely забудет этот сервер и удалит его ключ из диспетчера учётных данных Windows.",
                    )
                } else {
                    ui.tr(
                        "Freely forgets its address and model.",
                        "Freely забудет его адрес и модель.",
                    )
                },
            )
        } else if let Some(saved) = &settings.api_answer {
            (
                format!("{label} {}?", saved.provider.label()),
                ui.tr(
                    "Freely removes this key from Windows Credential Manager.",
                    "Freely удалит этот ключ из диспетчера учётных данных Windows.",
                ),
            )
        } else {
            let name = settings
                .local_answer
                .as_ref()
                .map_or("", |saved| local_profile_name(saved.profile));
            (
                format!("{label} {name}?"),
                ui.tr(
                    "The app and its models stay on this PC.",
                    "Приложение и его модели останутся на этом компьютере.",
                ),
            )
        };
        ui.question(Question {
            id: "answer-disconnect-question",
            title: title.into(),
            body: format!("{lost} {}", editor::without_answers(ui.style)),
            confirm: Next {
                id: "answer-disconnect-confirm",
                label,
                press: self.step(AnswerStep::ConfirmDisconnect).into(),
            },
            keep: (
                "answer-disconnect-cancel",
                editor::keep_connection(ui.style),
                self.step(AnswerStep::KeepConnected),
            ),
            working: None,
        })
    }
}

fn paste_first(style: Style) -> &'static str {
    style.t("Enter the key first", "Сначала введите ключ")
}

fn in_the_vault(style: Style) -> &'static str {
    style.t(
        "Saved in Windows Credential Manager",
        "Хранится в диспетчере учётных данных Windows",
    )
}

/// What tells the apps apart for someone who has none of them open.
fn about(profile: LocalAnswerProfile, style: Style) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => style.t(
            "Runs in the notification area",
            "Работает в области уведомлений",
        ),
        LocalAnswerProfile::LmStudio => style.t(
            "Turn on its local server first",
            "Сначала включите в нём локальный сервер",
        ),
        LocalAnswerProfile::LlamaServer => style.t(
            "Started from a terminal, part of llama.cpp",
            "Запускается из терминала, часть llama.cpp",
        ),
    }
}

fn on_this_pc(style: Style) -> &'static str {
    style.t(
        "The model answers on this PC. Nothing is billed.",
        "Модель отвечает на этом компьютере. Платить не нужно.",
    )
}

/// Where a model on this PC could still use the internet. It belongs to the
/// app, so it is said once the app is known.
fn disclosure(profile: LocalAnswerProfile, style: Style) -> String {
    let guidance = match profile {
        LocalAnswerProfile::LmStudio => style.t(
            "With LM Link on, LM Studio may pass requests to another computer.",
            "С включённым LM Link приложение LM Studio может передавать запросы на другой компьютер.",
        ),
        LocalAnswerProfile::Ollama => style.t(
            "Keep Ollama's cloud features off.",
            "Облачные функции Ollama должны быть отключены.",
        ),
        LocalAnswerProfile::LlamaServer => style.t(
            "It works offline if the server itself does.",
            "Работает без интернета, если без него обходится сам сервер.",
        ),
    };
    format!("{} {guidance}", on_this_pc(style))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::InterfaceLanguage::{English, Russian};

    #[test]
    fn only_a_key_is_sure_to_cost_money() {
        let said = |way, language| shared_with(way, "OpenAI", Style::for_tests(language));
        for (way, english, russian) in [
            (Some(Way::Api), "and bills them", "и берёт за это плату"),
            (Some(Way::ChatGpt), "may charge", "может брать за это плату"),
            (Some(Way::Custom), "may charge", "может брать за это плату"),
            (None, "may charge", "может брать за это плату"),
            (Some(Way::Local), "stays here", "остаётся здесь"),
        ] {
            assert!(said(way, English).contains(english));
            assert!(said(way, Russian).contains(russian));
            // Who gets the words is named as soon as it is known.
            let elsewhere = !matches!(way, None | Some(Way::Local));
            assert_eq!(said(way, English).starts_with("OpenAI gets"), elsewhere);
            assert_eq!(said(way, Russian).starts_with("OpenAI получает"), elsewhere);
        }
    }
}
