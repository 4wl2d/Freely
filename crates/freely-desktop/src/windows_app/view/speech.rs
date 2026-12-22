//! Cloud transcription, one question at a time: which service, where it
//! listens, what it needs, and whether a test file may be sent. The consent
//! for a meeting is a page of its own.
mod consent;
mod places;

pub(super) use consent::render_speech_consent;

use super::audio::ModelStatus;
use super::feedback;
use super::languages::{speech_language, speech_language_choices};
use super::page::{self, Adaptive, Screen};
use super::setup::parts::{card, facts, group, group_name, under_field, Next, Press, Ui};
use super::Style;
use crate::windows_app::accessibility::{Frame as AccessibilityFrame, Target};
use crate::windows_app::answer_setup::unused_key;
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::speech_setup::{exact_locale, Field, Page, SpeechSetup, Step, TestFile};
use crate::windows_app::{Desktop, SetupWindow};
use freely_desktop::cloud_speech::{
    chunked_speech_details, streaming_regional_endpoint, uses_speech_language, ChunkedSpeechDetails,
};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role};
use freely_desktop::official_page::OfficialPage;
use freely_desktop::theme::{space, Tone};
use freely_storage::{
    CloudSpeechProvider as Provider, CloudSpeechRegion as Region, CloudSpeechSettings,
    CompatibleSpeechAuthentication as Authentication, GoogleCloudSpeechRegion as Google,
};
use gpui::{div, prelude::*, px, Context, Div, SharedString, Stateful};
use places::place;

/// The service with its place, its model and what else it was set to.
pub(super) fn saved_summary(saved: &CloudSpeechSettings, style: Style) -> String {
    let mut parts = vec![
        speech_provider_label(saved.provider, style).to_owned(),
        region_label(saved.region, style).to_owned(),
        model_label(saved, style).to_owned(),
    ];
    parts.extend(exact_locale(saved).map(str::to_owned));
    parts.extend(saved.google_project.clone());
    if saved.provider == Provider::OpenAiCompatibleTranscription {
        parts.extend(
            chunked_speech_details(saved)
                .ok()
                .map(|details| details.origin),
        );
    }
    parts.join(" · ")
}

pub(super) fn speech_provider_label(provider: Provider, style: Style) -> &'static str {
    match provider {
        Provider::OpenAiCompatibleTranscription => {
            style.t("Compatible server", "Совместимый сервер")
        }
        _ => provider.label(),
    }
}

fn model_label(settings: &CloudSpeechSettings, style: Style) -> &str {
    if settings.provider == Provider::AzureFast {
        style.t("Managed by Azure", "Модель под управлением Azure")
    } else {
        &settings.model
    }
}

fn region_label(region: Region, style: Style) -> &'static str {
    match region {
        // Google's code for it is the same word.
        Region::Global | Region::GoogleCloudSpeech(Google::Global) => {
            style.t("Global", "Глобальный")
        }
        Region::UnitedStates => style.t("United States", "США"),
        Region::EuropeanUnion => style.t("European Union", "Европейский союз"),
        Region::India => style.t("India", "Индия"),
        Region::Singapore => style.t("Singapore", "Сингапур"),
        Region::AwsTranscribe(region) => region.code(),
        Region::GoogleCloudSpeech(region) => region.code(),
        Region::AzureSpeech(region) => region.code(),
        Region::YandexSpeechKit(region) => region.code(),
        Region::CustomEndpoint => style.t("Configured server", "Настроенный сервер"),
    }
}

/// The country a region is in, before the code that is its only name.
fn named_region(region: Region, style: Style) -> String {
    let name = region_label(region, style);
    match place(region, style) {
        Some(place) => format!("{place} · {name}"),
        None => name.to_owned(),
    }
}

/// The one sentence for a refused cloud transcription connection, used by
/// the editor and the Start requirement alike.
pub(super) fn reconnect_hint(style: Style) -> &'static str {
    style.t(
        "The service refused the saved key. Connect it again, or use this PC instead.",
        "Сервис отклонил сохранённый ключ. Подключите его заново или выберите этот компьютер.",
    )
}

/// The service in use, with the technical lines the editor does not repeat.
/// Pressing the row opens the editor, or the list of services.
pub(super) fn render_speech_preferences(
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
    let saved = desktop.settings.cloud_speech.as_ref();
    let refused = desktop.speech_rejected();
    let title = match saved {
        Some(saved) => speech_provider_label(saved.provider, style),
        None => ui.tr("Use a cloud service", "Выбрать облачный сервис"),
    };
    let detail = match saved {
        Some(saved) => saved_summary(saved, style),
        None => cloud_offer(style).to_owned(),
    };
    let row = ui.opens(
        "configure-cloud-speech",
        Some(Icon::Cloud),
        title,
        Some(detail.into()),
        AudioChoice::SpeechSettings,
    );
    let local = saved.map(|_| {
        ui.opens(
            "speech-on-this-pc",
            Some(Icon::Waveform),
            ui.tr("Use this PC instead…", "Расшифровывать на этом компьютере…"),
            Some(local_offer(style).into()),
            AudioChoice::LocalSpeech,
        )
    });
    let address = saved
        .and_then(saved_endpoint)
        .map(|endpoint| format!("{} · {endpoint}", ui.tr("Address", "Адрес")));
    let rows = page::stack()
        .children(refused.then(|| {
            page::stack()
                .px(px(page::ROW_REACH))
                .py(px(space::S))
                .child(ui.trouble(Tone::Danger, reconnect_hint(style), None))
        }))
        .child(row)
        .children(local);
    group(
        style,
        ui.tr("Cloud transcription", "Облачная расшифровка"),
        None,
    )
    .child(card(style, rows))
    .children(address.map(|line| ui.read(style.muted(line.clone()), line)))
}

/// Where a saved service receives the audio, when it is not the one address
/// its name already says.
fn saved_endpoint(saved: &CloudSpeechSettings) -> Option<String> {
    chunked_speech_details(saved)
        .ok()
        .map(|details| details.recipient.endpoint)
        .or_else(|| streaming_regional_endpoint(saved.region, saved.google_project.as_deref()))
}

/// What a cloud service means, before one is chosen.
pub(super) fn cloud_offer(style: Style) -> &'static str {
    style.t(
        "A service you choose receives the audio, usually for a fee. You approve every meeting.",
        "Звук получает выбранный вами сервис, обычно платно. Каждую встречу вы подтверждаете отдельно.",
    )
}

/// What this PC means while a service is in use.
pub(super) fn local_offer(style: Style) -> &'static str {
    style.t(
        "The audio never leaves it, and it works offline",
        "Звук никуда не уходит, интернет не нужен",
    )
}

pub(super) fn cloud_title(style: Style) -> &'static str {
    style.t("In the cloud", "В облаке")
}

pub(super) fn local_title(style: Style) -> &'static str {
    style.t("On this PC", "На этом компьютере")
}

/// A service is connected: it stands first, and this PC is one press away.
/// A model that still downloads can be stopped here.
pub(super) fn saved_places(desktop: &Desktop, ui: Ui<'_>) -> Div {
    let style = ui.style;
    let summary = desktop
        .settings
        .cloud_speech
        .as_ref()
        .map(|saved| saved_summary(saved, style))
        .unwrap_or_default();
    let status = if desktop.speech_ready() {
        ui.sentence(ui.tr(
            "You approve sending the audio before each meeting.",
            "Отправку звука вы подтверждаете перед каждой встречей.",
        ))
    } else {
        ui.trouble(Tone::Danger, reconnect_hint(style), None)
    };
    let download = ModelStatus::of(desktop, style);
    let arriving = download
        .action
        .as_ref()
        .is_some_and(|action| action.cancels());
    page::stack()
        .gap(px(space::L))
        .child(status)
        .child(
            page::rows()
                .gap(px(space::S))
                .child(ui.place(
                    "speech-in-the-cloud",
                    cloud_title(style),
                    summary,
                    true,
                    AudioChoice::SpeechSettings,
                ))
                .child(ui.place(
                    "speech-on-this-pc",
                    local_title(style),
                    local_offer(style),
                    false,
                    AudioChoice::LocalSpeech,
                )),
        )
        .when(arriving, |page| page.child(download.in_row(ui)))
}

/// The cloud transcription editor, on the page it asks for now.
pub(super) fn render_speech_setup(
    desktop: &Desktop,
    editor: &SpeechSetup,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let pages = Pages {
        desktop,
        editor,
        saved: desktop.settings.cloud_speech.as_ref(),
        ui,
    };
    match (editor.page(), editor.test()) {
        (Page::Test, Some(test)) => pages.test(test),
        (Page::UseLocal, _) => pages.use_local(),
        (Page::Region, _) => pages.region(),
        (Page::Services, _) => pages.services(),
        (Page::Details | Page::Test, _) => pages.details(),
    }
}

struct Pages<'a> {
    desktop: &'a Desktop,
    editor: &'a SpeechSetup,
    saved: Option<&'a CloudSpeechSettings>,
    ui: Ui<'a>,
}

impl Pages<'_> {
    fn back(&self, screen: Screen) -> Screen {
        let ui = self.ui;
        let step = Step::Back(self.editor.page());
        screen.back(Some(ui.way_back(
            "speech-back",
            ui.tr("Back", "Назад"),
            step,
        )))
    }

    /// The last problem, if it is about this field, or about none of them.
    fn problem(&self, field: Option<Field>) -> Option<Div> {
        let problem = self
            .editor
            .problem
            .as_ref()
            .filter(|problem| problem.field == field)?;
        let ui = self.ui;
        let copy = feedback::describe(&problem.words, ui.style.russian()).label();
        Some(if self.desktop.error.is_some() {
            // The window's own message is the status then.
            ui.trouble(Tone::Danger, copy, None)
        } else {
            ui.announced(Target::WindowFeedback, Tone::Danger, copy, None)
        })
    }

    /// The key of the service before this change that nobody could delete.
    fn unused_key(&self) -> Option<Div> {
        self.editor.unused_key.as_ref().map(|key| {
            unused_key::notice(
                self.ui,
                Target::WindowFeedback,
                Some(key),
                "speech-remove-unused-key",
                Step::RemoveUnusedKey.into(),
            )
        })
    }

    /// This PC first, then the services, parted by when their text appears.
    fn services(&self) -> Screen {
        let (ui, style) = (self.ui, self.ui.style);
        let in_use = |detail: String, used: bool| {
            SharedString::from(match used {
                true => format!("{} · {detail}", ui.tr("In use", "Используется")),
                false => detail,
            })
        };
        let local = ui.opens(
            "speech-local",
            None,
            ui.tr("This PC", "Этот компьютер"),
            Some(in_use(
                ui.tr("Audio stays here. Free.", "Звук остаётся здесь. Бесплатно.")
                    .into(),
                self.saved.is_none(),
            )),
            Step::ThisPc,
        );
        let services = |title: &'static str, chunked: bool| {
            let rows = Provider::catalog()
                .filter(|provider| provider.is_chunked() == chunked)
                .map(|provider| {
                    let used = self.saved.is_some_and(|saved| saved.provider == provider);
                    ui.opens(
                        provider.label(),
                        None,
                        speech_provider_label(provider, style),
                        Some(in_use(needs(provider, style), used)),
                        Step::Service(provider),
                    )
                });
            page::stack()
                .gap(px(space::XS))
                .child(group_name(style, title))
                .child(page::rows().children(rows))
        };
        let body = page::stack()
            .gap(px(space::L))
            .children(self.problem(None))
            .children(self.unused_key())
            .child(page::rows().child(local))
            .child(services(
                ui.tr(
                    "Text appears while people speak",
                    "Текст появляется во время речи",
                ),
                false,
            ))
            .child(services(
                ui.tr(
                    "Text appears after each phrase",
                    "Текст появляется после каждой фразы",
                ),
                true,
            ));
        let title = ui.tr(
            "What should turn speech into text?",
            "Чем расшифровывать речь?",
        );
        self.back(ui.screen("speech-services", title, body))
    }

    /// Where the service processes audio, before the key that belongs there.
    fn region(&self) -> Screen {
        let (ui, style) = (self.ui, self.ui.style);
        let provider = self.editor.provider;
        let rows = page::rows().children(provider.regions().iter().copied().map(|region| {
            ui.option(
                region.label(),
                named_region(region, style),
                None,
                None,
                (Mark::Radio, self.editor.region == region),
                Step::Region(region),
            )
        }));
        let title = ui.tr("Where is the audio processed?", "Где обрабатывать звук?");
        self.back(ui.screen("speech-regions", title, rows))
    }

    fn details(&self) -> Screen {
        let (editor, ui, style) = (self.editor, self.ui, self.ui.style);
        let provider = editor.provider;
        let shows_saved = editor.shows_saved(self.saved);
        let busy = editor.verifying();
        let own_server = provider == Provider::OpenAiCompatibleTranscription;
        let name = speech_provider_label(provider, style);

        let mut form = page::stack().gap(px(space::L));
        for field in editor.fields() {
            form = form.child(match field {
                Field::Endpoint => self.field(
                    field,
                    "speech-url-focus",
                    ui.tr("Server address", "Адрес сервера"),
                    None,
                ),
                Field::Key => self.key(),
                Field::Locale => self.field(
                    field,
                    "speech-locale-focus",
                    ui.tr("Speech language", "Язык речи"),
                    None,
                ),
                Field::Project => self.field(
                    field,
                    "speech-project-focus",
                    ui.tr("Project", "Проект"),
                    None,
                ),
                Field::Model => {
                    let note = (provider == Provider::AwsTranscribe).then(|| {
                        page::sentence(ui.tr(
                            "Keep (standard), or enter the exact name of your own language model.",
                            "Оставьте (standard) или введите точное имя своей языковой модели.",
                        ))
                    });
                    self.field(field, "speech-model-focus", ui.tr("Model", "Модель"), note)
                }
            });
            if field == Field::Endpoint {
                form = form.child(self.authentication());
            }
        }
        // The language of the next meeting is saved as soon as it is chosen,
        // so it is offered once the service is the one in use.
        if shows_saved && uses_speech_language(provider) && !busy {
            let audio = &self.desktop.settings.preferences.audio;
            form = form.child(
                ui.labelled(
                    ui.tr("Speech language", "Язык речи"),
                    div()
                        .flex()
                        .child(speech_language_choices(&audio.speech_language, None, ui)),
                ),
            );
        }

        let mut routes = Vec::new();
        if shows_saved {
            routes.push(ui.form_setting(
                "speech-provider",
                Icon::Cloud,
                ui.tr("Service", "Сервис"),
                name,
                Press::from(Step::ChooseService).held(busy),
            ));
        }
        if provider.regions().len() > 1 {
            routes.push(ui.form_setting(
                "speech-region",
                Icon::Language,
                ui.tr("Processed in", "Обработка"),
                &named_region(editor.region, style),
                Press::from(Step::ChooseRegion).held(busy),
            ));
        }
        let refused = shows_saved && self.desktop.speech_rejected();
        let general = self.problem(None).or_else(|| {
            // The page says why it was opened again until something newer
            // is known.
            (refused && editor.problem.is_none())
                .then(|| ui.trouble(Tone::Danger, reconnect_hint(style), None))
        });
        let body = page::stack()
            .gap(px(space::L))
            .children(general)
            .children(self.unused_key())
            .when(!routes.is_empty(), |body| body.child(ui.settings(routes)))
            .child(form)
            .child(facts(
                style,
                [
                    (Icon::Lock, sharing(provider, style)),
                    (Icon::Info, test_note(provider, style).to_owned()),
                ],
            ))
            .when(shows_saved && !busy, |body| {
                let label = ui.tr("Use this PC instead…", "Расшифровывать на этом компьютере…");
                body.child(ui.leave("speech-use-local", label, label.to_owned(), Step::AskLocal))
            });
        // A press would only say what the page can say before it.
        let missing = editor.missing(self.saved, ui.cx).filter(|_| !busy);
        let verify = Press::from(Step::Verify).held(busy || missing.is_some());
        let fields: Vec<_> = editor.fields().map(|field| editor.field(field)).collect();
        let body = ui.on_return(body, &fields, verify.clone());

        let title = match (shows_saved, refused) {
            // Not while something below says otherwise.
            (true, false) if editor.problem.is_some() => ui
                .tr("Check the connection", "Проверьте подключение")
                .to_owned(),
            (true, false) if own_server => ui
                .tr("Your server is connected", "Ваш сервер подключён")
                .to_owned(),
            (_, _) if own_server => ui
                .tr("Connect your own server", "Подключите свой сервер")
                .to_owned(),
            (true, false) => match style.russian() {
                false => format!("{name} is connected"),
                true => format!("{name} подключён"),
            },
            (true, true) => match style.russian() {
                false => format!("Reconnect {name}"),
                true => format!("Подключите {name} заново"),
            },
            (false, _) => match style.russian() {
                false => format!("Connect {name}"),
                true => format!("Подключите {name}"),
            },
        };
        // Every service scrolls and keeps its focus by itself.
        let screen = self
            .back(ui.screen(provider.label(), title, body))
            .scroll(&editor.scroll);
        let screen = if busy {
            let working = ui.tr("Opening a connection…", "Открываем подключение…");
            screen.promise(working, ui.says(working))
        } else {
            ui.waits(
                screen,
                missing.map(|field| fill_in_first(field, provider, style)),
            )
        };
        ui.primary(
            screen,
            Next {
                id: "verify-cloud-speech",
                label: if busy {
                    checking(style)
                } else if provider.is_chunked() {
                    ui.tr("Continue", "Продолжить")
                } else {
                    test_and_connect(style)
                },
                press: verify,
            },
        )
    }

    /// A field with what to know about it, and what is wrong with it.
    fn field(
        &self,
        field: Field,
        id: &'static str,
        label: &'static str,
        note: Option<Div>,
    ) -> Stateful<Div> {
        let (editor, ui) = (self.editor, self.ui);
        // A running check only reads what it was started with.
        let input = editor.field(field);
        let holds = input.read(ui.cx).value();
        let control = if editor.verifying() {
            ui.locked(
                label,
                match field {
                    Field::Key => "••••••••".to_owned(),
                    _ => holds.to_owned(),
                },
            )
        } else {
            ui.field(id, label, Some(holds), input, Step::Focus(field))
        };
        self.entry(field, control, note)
    }

    /// What stands for a field, where a problem with it brings it into sight.
    fn entry(&self, field: Field, control: Adaptive, note: Option<Div>) -> Stateful<Div> {
        page::stack()
            .gap(px(space::S))
            .id(("speech-field", field as usize))
            .anchor_scroll(Some(self.editor.anchor(field).clone()))
            .child(control)
            .children(self.problem(Some(field)).map(under_field))
            .children(note.map(under_field))
    }

    fn key(&self) -> Stateful<Div> {
        let (editor, ui, style) = (self.editor, self.ui, self.ui.style);
        let provider = editor.provider;
        let label = credential_label(provider, style);
        if editor.holds_key() && !editor.verifying() {
            let held = ui.held_key("change-speech-key", Step::ReplaceKey);
            return self.entry(Field::Key, ui.labelled(label, held), None);
        }
        let fits = editor.saved_key_matches_scope(self.saved, ui.cx)
            && !editor.field(Field::Key).read(ui.cx).has_secret();
        // Nobody should keep a key the service refused.
        let keeps = fits && editor.allow_saved_key && !self.desktop.speech_rejected();
        let note = if keeps {
            ui.tr(
                "Saved in Windows Credential Manager. Leave this empty to keep it.",
                "Хранится в диспетчере учётных данных Windows. Чтобы оставить, не заполняйте поле.",
            )
        } else {
            credential_note(provider, style)
        };
        let reuse = (fits && !editor.allow_saved_key && editor.editing()).then(|| {
            div().flex().child(page::whole(ui.button(
                "use-saved-speech-key",
                ui.tr("Use the saved key", "Взять сохранённый ключ"),
                Role::Secondary,
                None,
                Step::UseSavedKey,
            )))
        });
        let get = OfficialPage::speech_key(provider)
            .filter(|_| !keeps && editor.editing())
            .map(|page| {
                let label = match provider {
                    Provider::GoogleCloudSpeech => ui.tr("Get a token", "Получить токен"),
                    _ => ui.tr("Get a key", "Получить ключ"),
                };
                ui.get("speech-get-key", label, page)
            });
        self.field(
            Field::Key,
            "speech-key-focus",
            label,
            Some(
                page::stack()
                    .gap(px(space::S))
                    .children(get)
                    .child(ui.sentence(note))
                    .children(reuse),
            ),
        )
    }

    /// How a compatible server knows who asks.
    fn authentication(&self) -> Adaptive {
        let ui = self.ui;
        let label = ui.tr("Sign in with", "Вход");
        let segment = |id, words: &'static str, mode| {
            ui.segment(
                id,
                words,
                format!("{label} · {words}"),
                self.editor.authentication == mode,
                Press::from(Step::SignIn(mode)).held(!self.editor.editing()),
            )
        };
        ui.labelled(
            label,
            div().flex().child(
                kit::segmented(ui.style.theme)
                    .child(segment(
                        "speech-auth-api-key",
                        ui.tr("API key", "Ключ API"),
                        Authentication::ApiKey,
                    ))
                    .child(segment(
                        "speech-auth-none",
                        ui.tr("No key", "Без ключа"),
                        Authentication::NoAuth,
                    )),
            ),
        )
    }

    /// Asks before the test file leaves: what it is, who gets it and what it
    /// may cost.
    fn test(&self, test: &TestFile) -> Screen {
        let (ui, style) = (self.ui, self.ui.style);
        let settings = &test.settings;
        let provider = speech_provider_label(settings.provider, style);
        let spoken = match test.language.as_deref() {
            Some("en") => ui.tr("English", "Английский"),
            Some("ru") => ui.tr("Russian", "Русский"),
            Some(code) => code,
            None => ui.tr("Provider default", "По умолчанию у провайдера"),
        };
        let key = match test.details.authentication {
            Authentication::ApiKey => credential_label(settings.provider, style),
            Authentication::NoAuth => ui.tr("No key is sent", "Ключ не отправляется"),
        };
        let endpoint = &test.details.recipient.endpoint;
        let to = match settings.provider {
            Provider::OpenAiCompatibleTranscription => endpoint.clone(),
            _ => format!(
                "{provider} · {}\n{endpoint}",
                region_label(settings.region, style)
            ),
        };
        let accepted = (settings.provider == Provider::AzureFast).then(|| {
            let copy = ui.tr(
                "Azure accepted the resource key for this region.",
                "Azure принял ключ ресурса для этого региона.",
            );
            ui.read(page::trouble(Tone::Success, copy, None), copy)
        });
        // What the test may cost is read before the details, also where
        // those need scrolling.
        let copy = format!(
            "{} {}",
            ui.tr(
                "Freely sends half a second of silence, not your voice.",
                "Freely отправит полсекунды тишины, а не ваш голос.",
            ),
            billing_note(settings.provider, &test.details, style)
        );
        let rows = vec![
            ui.told_value(Icon::Cloud, ui.tr("Goes to", "Куда"), &to),
            ui.told_value(
                Icon::Waveform,
                ui.tr("Recognized as", "Распознаётся"),
                &format!("{spoken} · {}", model_label(settings, style)),
            ),
            ui.told_value(Icon::Key, ui.tr("Signed in with", "Вход"), key),
        ];
        let body = page::stack()
            .gap(px(space::L))
            .child(ui.sentence(copy))
            .children(accepted)
            .child(ui.settings(rows));
        let busy = self.editor.verifying();
        let title = ui.tr("Send a test file?", "Отправить пробный файл?");
        let screen = self.back(ui.screen("speech-test-file", title, body));
        let screen = if busy {
            let working = ui.tr("Sending the test file…", "Отправляем пробный файл…");
            screen.promise(working, ui.says(working))
        } else {
            screen
        };
        ui.primary(
            screen,
            Next {
                id: "speech-send-test",
                label: match busy {
                    true => checking(style),
                    false => test_and_connect(style),
                },
                press: Press::from(Step::SendTest(test.id)).held(busy),
            },
        )
    }

    fn use_local(&self) -> Screen {
        let (ui, style) = (self.ui, self.ui.style);
        let provider = self
            .saved
            .map_or("", |saved| speech_provider_label(saved.provider, style));
        let copy = match style.russian() {
            false => format!(
                "Freely removes the saved credentials from Windows Credential Manager and stops sending audio to {provider}. Meetings then use the speech model on this PC."
            ),
            true => format!(
                "Freely удалит сохранённые данные из диспетчера учётных данных Windows и перестанет отправлять звук в {provider}. Встречи будет расшифровывать модель на этом компьютере."
            ),
        };
        let body = page::stack()
            .gap(px(space::L))
            .children(self.problem(None))
            .child(ui.sentence(copy));
        let title = ui.tr(
            "Transcribe on this PC?",
            "Расшифровывать на этом компьютере?",
        );
        let screen = ui.other(
            ui.screen("speech-use-this-pc", title, body),
            Next {
                id: "speech-stay-in-cloud",
                label: ui.tr("Stay in the cloud", "Остаться в облаке"),
                press: Step::Back(Page::UseLocal).into(),
            },
        );
        let label = ui.tr("Use this PC", "Использовать этот компьютер");
        let button = kit::button("use-local-speech", label)
            .role(Role::Destructive)
            .size(kit::Size::Large);
        let next = Next {
            id: "use-local-speech",
            label,
            press: Step::UseLocal.into(),
        };
        screen.primary(label, ui.large(button, next))
    }
}

/// Why a check has to wait for a field.
fn fill_in_first(field: Field, provider: Provider, style: Style) -> &'static str {
    match field {
        Field::Endpoint => style.t("Enter the address first", "Сначала введите адрес"),
        Field::Key if provider == Provider::GoogleCloudSpeech => {
            style.t("Enter the token first", "Сначала введите токен")
        }
        Field::Key => style.t("Enter the key first", "Сначала введите ключ"),
        Field::Locale => style.t(
            "Enter the speech language first",
            "Сначала укажите язык речи",
        ),
        Field::Project => style.t("Enter the project first", "Сначала укажите проект"),
        Field::Model => style.t("Enter the model first", "Сначала укажите модель"),
    }
}

fn checking(style: Style) -> &'static str {
    style.t("Checking…", "Проверяем…")
}

fn test_and_connect(style: Style) -> &'static str {
    style.t("Test and connect", "Проверить и подключить")
}

/// What someone needs to have before they choose this service.
fn needs(provider: Provider, style: Style) -> String {
    let access = match provider {
        Provider::AwsTranscribe => style.t("AWS account", "Аккаунт AWS"),
        Provider::GoogleCloudSpeech => style.t("Google Cloud project", "Проект Google Cloud"),
        Provider::AzureFast => style.t("Azure Speech resource", "Ресурс Azure Speech"),
        Provider::YandexSpeechKit => style.t(
            "Yandex Cloud service account",
            "Сервисный аккаунт Yandex Cloud",
        ),
        Provider::OpenAiCompatibleTranscription => {
            return style
                .t(
                    "Your address, key optional",
                    "Ваш адрес, ключ не обязателен",
                )
                .into()
        }
        _ => style.t("API key", "Ключ API"),
    };
    match provider {
        // These listen for one language, which is set here.
        Provider::AwsTranscribe | Provider::GoogleCloudSpeech | Provider::AzureFast => {
            format!("{access}, {}", style.t("one language", "один язык"))
        }
        // The places are worth knowing before the key is made.
        Provider::Deepgram | Provider::AssemblyAi | Provider::ElevenLabs => {
            let places: Vec<_> = provider
                .regions()
                .iter()
                .map(|region| region_label(*region, style))
                .collect();
            format!("{access} · {}", places.join(", "))
        }
        _ => access.into(),
    }
}

/// Who pays, as far as Freely knows.
fn bill(provider: Provider, style: Style) -> &'static str {
    match provider {
        Provider::AwsTranscribe => style.t(
            "It bills your AWS account.",
            "Плата списывается с вашего аккаунта AWS.",
        ),
        _ => style.t(
            "It may charge for transcription.",
            "Он может брать плату за расшифровку.",
        ),
    }
}

/// Who gets the audio, when, and who pays.
fn sharing(provider: Provider, style: Style) -> String {
    let own_server = provider == Provider::OpenAiCompatibleTranscription;
    let bill = bill(provider, style);
    match (style.russian(), own_server) {
        (false, true) => {
            format!("Audio goes to your server only in meetings where you allow it. {bill}")
        }
        (false, false) => format!(
            "Audio goes to {} only in meetings where you allow it. {bill}",
            provider.label()
        ),
        (true, true) => {
            format!("Звук уходит на ваш сервер только на встречах, где вы это разрешите. {bill}")
        }
        (true, false) => format!(
            "Звук уходит в {} только на встречах, где вы это разрешите. {bill}",
            provider.label()
        ),
    }
}

/// What the check itself sends.
fn test_note(provider: Provider, style: Style) -> &'static str {
    match provider {
        Provider::GoogleCloudSpeech => style.t(
            "The test reads the list of models in this region and sends no audio.",
            "Проверка читает список моделей региона и не отправляет звук.",
        ),
        Provider::AzureFast => style.t(
            "The key check sends no audio. Freely asks before it sends a test file.",
            "Проверка ключа не отправляет звук. Перед пробным файлом Freely спросит.",
        ),
        provider if provider.is_chunked() => style.t(
            "Freely asks before it sends a test file.",
            "Перед отправкой пробного файла Freely спросит.",
        ),
        _ => style.t(
            "The test opens a connection and sends no audio.",
            "Проверка открывает подключение и не отправляет звук.",
        ),
    }
}

fn credential_label(provider: Provider, style: Style) -> &'static str {
    match provider {
        Provider::AwsTranscribe => style.t("Access key JSON", "JSON с ключом"),
        Provider::GoogleCloudSpeech => style.t("Access token", "Токен доступа"),
        Provider::AzureFast => style.t("Resource key", "Ключ ресурса"),
        _ => style.t("API key", "Ключ API"),
    }
}

/// Which credential fits, and where Freely keeps it.
fn credential_note(provider: Provider, style: Style) -> &'static str {
    match provider {
        Provider::AwsTranscribe => style.t(
            "One line of IAM credentials JSON with accessKeyId and secretAccessKey, and sessionToken if it is temporary. Freely keeps it in Windows Credential Manager.",
            "Данные IAM одной строкой JSON: accessKeyId и secretAccessKey, а для временных данных и sessionToken. Freely хранит их в диспетчере учётных данных Windows.",
        ),
        Provider::GoogleCloudSpeech => style.t(
            "A short-lived OAuth token of your Google Cloud project. When it expires, paste a new one here. Freely keeps it in Windows Credential Manager.",
            "Временный токен OAuth вашего проекта Google Cloud. Когда он истечёт, вставьте здесь новый. Freely хранит его в диспетчере учётных данных Windows.",
        ),
        Provider::AzureFast => style.t(
            "The key of a Speech resource in this region. Freely keeps it in Windows Credential Manager.",
            "Ключ ресурса Speech в этом регионе. Freely хранит его в диспетчере учётных данных Windows.",
        ),
        Provider::YandexSpeechKit => style.t(
            "The key of a service account with the role ai.speechkit-stt.user. Its scope is yc.ai.speechkitStt.execute. Freely keeps it in Windows Credential Manager.",
            "Ключ сервисного аккаунта с ролью ai.speechkit-stt.user. Область ключа — yc.ai.speechkitStt.execute. Freely хранит ключ в диспетчере учётных данных Windows.",
        ),
        _ => style.t(
            "Freely keeps it in Windows Credential Manager on this PC.",
            "Freely хранит его в диспетчере учётных данных Windows на этом компьютере.",
        ),
    }
}

fn billing_note(provider: Provider, details: &ChunkedSpeechDetails, style: Style) -> String {
    if provider == Provider::AzureFast {
        return style
            .t(
                "Azure may bill the selected Speech resource for this audio.",
                "Azure может начислить плату за это аудио выбранному ресурсу Speech.",
            )
            .into();
    }
    let Some(minimum) = details.minimum_billed_audio_per_request else {
        return style
            .t(
                "Your server may charge for requests.",
                "Сервер может взимать плату за запросы.",
            )
            .into();
    };
    let seconds = minimum.as_secs();
    match style.russian() {
        false => format!("Groq bills at least {seconds} seconds of audio per request."),
        true => format!("Groq тарифицирует не менее {seconds} с аудио за запрос."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::InterfaceLanguage::{English, Russian};

    #[test]
    fn every_service_says_what_it_needs_and_who_gets_the_audio() {
        for style in [Style::for_tests(English), Style::for_tests(Russian)] {
            for provider in Provider::catalog() {
                let name = speech_provider_label(provider, style);
                assert!(!needs(provider, style).is_empty(), "{name}");
                assert!(!credential_note(provider, style).is_empty(), "{name}");
                let sharing = sharing(provider, style);
                if provider != Provider::OpenAiCompatibleTranscription {
                    assert!(sharing.contains(provider.label()), "{sharing}");
                }
            }
        }
        let style = Style::for_tests(English);
        assert_eq!(
            needs(Provider::Deepgram, style),
            "API key · Global, European Union"
        );
    }

    #[test]
    fn a_region_that_is_only_a_code_is_named_with_its_country() {
        let style = Style::for_tests(English);
        for provider in Provider::catalog() {
            for region in provider.regions() {
                let name = named_region(*region, style);
                let code = name.chars().any(|c| c.is_ascii_digit());
                assert!(!code || name.contains(" · "), "{name}");
                assert!(!name.starts_with(char::is_lowercase), "{name}");
            }
        }
    }
}
