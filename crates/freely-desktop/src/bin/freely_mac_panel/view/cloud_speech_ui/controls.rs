//! GPUI layout and user-facing text for provider setup and per-meeting consent.
use super::editor::{self, Back, Editor, Next, Outcome, Question};
use super::places::place;
use super::{
    credential_label, uses_locale, Action, CloudSpeechPanel, Failure, Part, StartConsent, Status,
    Step,
};
use crate::native::meeting_accessibility::{Choice, ControlState, Frame, Target};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::official_page::OfficialPage;
use crate::preparation::page::{self, Water};
use crate::view::{meant, text, whisper_language, PanelView};
use crate::Message;
use freely_desktop::cloud_speech::{
    chunked_speech_details, uses_speech_language, ChunkedSpeechDetails,
};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, text as type_size};
use freely_mac_host::protocol::{MeetingLanguage, WhisperLanguage};
use freely_storage::{
    CloudSpeechProvider as Provider, CloudSpeechRegion as Region, CloudSpeechSettings,
    CompatibleSpeechAuthentication as Authentication,
};
use freely_stt::CloudSpeechError;
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, SharedString, Stateful};

pub(crate) fn summary(saved: &CloudSpeechSettings, language: MeetingLanguage) -> String {
    let mut summary = format!(
        "{} · {} · {}",
        provider_label(saved.provider, language),
        region_label(saved.region, language),
        model_label(saved, language)
    );
    if let Some(code) = saved.aws_language_code.as_ref().or(saved.locale.as_ref()) {
        summary.push_str(" · ");
        summary.push_str(code);
    }
    if let Some(project) = &saved.google_project {
        summary.push_str(" · ");
        summary.push_str(project);
    }
    if saved.provider == Provider::OpenAiCompatibleTranscription {
        if let Ok(details) = chunked_speech_details(saved) {
            summary.push_str(" · ");
            summary.push_str(&details.origin);
        }
    }
    summary
}

fn provider_label(provider: Provider, language: MeetingLanguage) -> &'static str {
    if provider == Provider::OpenAiCompatibleTranscription {
        text(language, "Compatible server", "Совместимый сервер")
    } else {
        provider.label()
    }
}

fn model_label(settings: &CloudSpeechSettings, language: MeetingLanguage) -> &str {
    if settings.provider == Provider::AzureFast {
        text(language, "Managed by Azure", "Модель под управлением Azure")
    } else {
        &settings.model
    }
}

fn region_label(region: Region, language: MeetingLanguage) -> &'static str {
    match region {
        Region::Global => text(language, "Global", "Глобальный"),
        Region::UnitedStates => text(language, "United States", "США"),
        Region::EuropeanUnion => text(language, "European Union", "Европейский союз"),
        Region::India => text(language, "India", "Индия"),
        Region::Singapore => text(language, "Singapore", "Сингапур"),
        Region::AwsTranscribe(region) => region.code(),
        Region::GoogleCloudSpeech(region) => region.code(),
        Region::AzureSpeech(region) => region.code(),
        Region::YandexSpeechKit(region) => region.code(),
        Region::CustomEndpoint => text(language, "Configured server", "Настроенный сервер"),
    }
}

/// The region with the country it is in, where only its code is its name.
fn named_region(region: Region, language: MeetingLanguage) -> String {
    let name = region_label(region, language);
    match place(region, language) {
        Some(place) => format!("{place} · {name}"),
        // Google writes it as a code.
        None if name == "global" => region_label(Region::Global, language).to_owned(),
        None => name.to_owned(),
    }
}

/// `reload` is the panel's Refresh settings, shown beside the result while
/// only a fresh read of the saved settings can settle it.
pub(crate) fn render(
    view: &CloudSpeechPanel,
    ui: Editor<'_>,
    fields: &ProviderFields,
    reload: Option<Stateful<Div>>,
) -> Div {
    let pages = Pages { view, ui, fields };
    match (view.step(), view.provider) {
        (Step::UseLocal, _) => pages.use_local(),
        (Step::Test, _) => pages.test(),
        (Step::Region, Some(provider)) => pages.region(provider),
        (Step::Details, Some(provider)) => pages.details(provider, reload),
        _ => pages.services(reload),
    }
}

struct Pages<'a> {
    view: &'a CloudSpeechPanel,
    ui: Editor<'a>,
    fields: &'a ProviderFields,
}

impl Pages<'_> {
    fn locked(&self) -> bool {
        self.view.busy() || self.view.needs_reload()
    }

    /// `leaves` is set where Back closes the editor.
    fn back(&self, leaves: bool) -> Back {
        Back {
            id: "speech-close",
            leaves: leaves.then_some(self.view.origin),
            disabled: self.view.awaiting_save_receipt(),
            choice: Choice::CloudSpeech(Action::Close),
        }
    }

    fn result_name(&self) -> (Target, &'static str) {
        (
            Target::CloudSpeechStatus,
            self.ui
                .tr("Speech connection", "Подключение для расшифровки"),
        )
    }

    fn working(&self) -> Option<(Target, &'static str, String)> {
        let (outcome, copy) = status_label(self.view, self.ui.language)?;
        let (target, label) = self.result_name();
        (outcome == Outcome::Working).then_some((target, label, copy))
    }

    /// The last result, if it is about this part of the page.
    fn result(&self, part: Part, reload: &mut Option<Stateful<Div>>) -> Option<Div> {
        let (outcome, copy) = status_label(self.view, self.ui.language)?;
        let about = match &self.view.status {
            Status::Error(error) => error.part(),
            _ => Part::Connection,
        };
        if outcome == Outcome::Working || about != part {
            return None;
        }
        let fix = match &self.view.status {
            Status::UnusedKey { .. } => Some(self.ui.remove_unused_key(
                "cloud-speech-remove-unused-key",
                Choice::CloudSpeech(Action::RemoveUnusedKey(self.view.revision)),
            )),
            _ => reload.take_if(|_| self.view.needs_reload()),
        };
        let fix = fix.map(IntoElement::into_any_element);
        Some(self.ui.status(self.result_name(), outcome, copy, fix))
    }

    /// This Mac first, then the services, parted by when their text appears.
    fn services(&self, mut reload: Option<Stateful<Div>>) -> Div {
        let (view, ui) = (self.view, self.ui);
        let in_use = |detail: String, used: bool| {
            SharedString::from(if used {
                format!("{} · {detail}", ui.tr("In use", "Используется"))
            } else {
                detail
            })
        };
        let local = ui.opens(
            "speech-local",
            ui.tr("This Mac", "Этот Mac"),
            Some(in_use(
                ui.tr("Audio stays here. Free.", "Звук остаётся здесь. Бесплатно.")
                    .into(),
                view.saved.is_none(),
            )),
            self.locked(),
            // Leaving a service that is in use asks first.
            Choice::CloudSpeech(if view.saved.is_some() {
                Action::AskUseLocal
            } else {
                Action::Select(None)
            }),
        );
        let group = |title: &'static str, chunked: bool| {
            page::stack()
                .gap(px(space::XS))
                .child(editor::heading(title))
                .child(
                    editor::choices().children(
                        Provider::catalog()
                            .filter(|provider| provider.is_chunked() == chunked)
                            .map(|provider| {
                                let used = view
                                    .saved
                                    .as_ref()
                                    .is_some_and(|saved| saved.provider == provider);
                                ui.opens(
                                    provider.label(),
                                    provider_label(provider, ui.language),
                                    Some(in_use(needs(provider, ui.language), used)),
                                    self.locked(),
                                    Choice::CloudSpeech(Action::Select(Some(provider))),
                                )
                            }),
                    ),
                )
        };
        let body = editor::body()
            .children(self.result(Part::Connection, &mut reload))
            .child(editor::choices().child(local))
            .child(group(
                ui.tr(
                    "Text appears while people speak",
                    "Текст появляется во время речи",
                ),
                false,
            ))
            .child(group(
                ui.tr(
                    "Text appears after each phrase",
                    "Текст появляется после каждой фразы",
                ),
                true,
            ));
        editor::frame(
            page::headline(ui.tr(
                "What should turn speech into text?",
                "Чем расшифровывать речь?",
            )),
            page::list("speech-providers", body),
            ui.water(self.back(view.saved.is_none()), None, self.working(), None),
        )
    }

    /// Where the service processes audio, before the key that belongs there.
    fn region(&self, provider: Provider) -> Div {
        let (view, ui) = (self.view, self.ui);
        let rows = editor::choices().children(provider.regions().iter().copied().map(|region| {
            ui.choice(
                region.label(),
                named_region(region, ui.language),
                None,
                (Mark::Radio, view.region == region, self.locked()),
                Choice::CloudSpeech(Action::Region(region)),
            )
        }));
        editor::frame(
            page::headline(ui.tr("Where is the audio processed?", "Где обрабатывать звук?")),
            page::list("speech-regions", rows),
            ui.water(self.back(false), None, None, None),
        )
    }

    fn details(&self, provider: Provider, mut reload: Option<Stateful<Div>>) -> Div {
        let (view, ui) = (self.view, self.ui);
        let locked = self.locked();
        let saved = view.shows_saved();
        let name = provider_label(provider, ui.language);
        let general = self.result(Part::Connection, &mut reload);
        let mut form = page::stack().gap(px(space::L));
        if provider == Provider::OpenAiCompatibleTranscription {
            form = form
                .child(self.field(
                    Field::Route,
                    "speech-url-focus",
                    ui.tr("Server address", "Адрес сервера"),
                    Action::FocusRouteDetail,
                    (Part::Route, None),
                    &mut reload,
                ))
                .child(
                    page::stack()
                        .gap(px(space::S))
                        .child(self.authentication())
                        // Without a key field its refusal is told where the
                        // choice is.
                        .children(
                            (view.authentication == Authentication::NoAuth)
                                .then(|| self.result(Part::Key, &mut reload))
                                .flatten()
                                .map(|result| ui.under_field(result)),
                        ),
                )
                .children(
                    (view.authentication == Authentication::ApiKey)
                        .then(|| self.key(provider, &mut reload)),
                );
        } else {
            form = form.child(self.key(provider, &mut reload));
        }
        if uses_locale(provider) {
            let (id, label) = if provider == Provider::AwsTranscribe {
                (
                    "speech-aws-language-focus",
                    ui.tr("Speech language", "Язык речи"),
                )
            } else {
                ("speech-locale-focus", ui.tr("Speech language", "Язык речи"))
            };
            form = form.child(self.field(
                Field::Route,
                id,
                label,
                Action::FocusRouteDetail,
                (Part::Route, None),
                &mut reload,
            ));
        }
        if provider == Provider::GoogleCloudSpeech {
            form = form.child(ui.field(
                self.fields,
                Field::Project,
                "speech-project-focus",
                ui.tr("Project", "Проект"),
                None,
                locked,
                Choice::CloudSpeech(Action::FocusProject),
            ));
        }
        if provider != Provider::AzureFast {
            let note = (provider == Provider::AwsTranscribe).then(|| {
                ui.tr(
                    "Keep (standard), or enter the exact name of your own language model.",
                    "Оставьте (standard) или введите точное имя своей языковой модели.",
                )
            });
            form = form.child(self.field(
                Field::Model,
                "speech-model-focus",
                ui.tr("Model", "Модель"),
                Action::FocusModel,
                (Part::Model, note),
                &mut reload,
            ));
        }
        let mut routes = Vec::new();
        if saved {
            routes.push(ui.form_setting(
                "speech-provider",
                Icon::Cloud,
                ui.tr("Service", "Сервис"),
                name,
                locked,
                Choice::CloudSpeech(Action::ChooseProvider),
            ));
        }
        if provider.regions().len() > 1 {
            routes.push(ui.form_setting(
                "speech-region",
                Icon::Language,
                ui.tr("Processed in", "Обработка"),
                &named_region(view.region, ui.language),
                locked,
                Choice::CloudSpeech(Action::ChooseRegion),
            ));
        }
        let facts = [
            (Icon::Lock, sharing(provider, ui.language)),
            (Icon::Info, test_note(provider, ui.language).to_owned()),
        ];
        let leads = general.is_none() && routes.is_empty();
        let mut body = editor::body()
            .children(general)
            .when(!routes.is_empty(), |body| body.child(ui.settings(routes)))
            .child(if leads {
                editor::form(form).into_any_element()
            } else {
                form.into_any_element()
            })
            .child(editor::facts(
                facts.iter().map(|(glyph, copy)| (*glyph, copy.as_str())),
            ));
        if saved {
            body = body.child(ui.leave(
                "speech-use-local",
                ui.tr("Use this Mac instead…", "Расшифровывать на этом Mac…"),
                locked,
                Choice::CloudSpeech(Action::AskUseLocal),
            ));
        }
        let refused = view.invalid_saved_route();
        let uncertain = matches!(view.status, Status::Error(_) | Status::Reload);
        let own_server = provider == Provider::OpenAiCompatibleTranscription;
        let title = match (saved, refused, ui.language) {
            // Not while something below says otherwise.
            (true, false, _) if uncertain => editor::uncertain(ui.language).to_owned(),
            (true, false, language) if own_server => {
                text(language, "Your server is connected", "Ваш сервер подключён").to_owned()
            }
            (_, _, language) if own_server => text(
                language,
                "Connect your own server",
                "Подключите свой сервер",
            )
            .to_owned(),
            (true, false, MeetingLanguage::English) => format!("{name} is connected"),
            (true, false, MeetingLanguage::Russian) => format!("{name} подключён"),
            (true, true, MeetingLanguage::English) => format!("Reconnect {name}"),
            (true, true, MeetingLanguage::Russian) => format!("Подключите {name} заново"),
            (false, _, MeetingLanguage::English) => format!("Connect {name}"),
            (false, _, MeetingLanguage::Russian) => format!("Подключите {name}"),
        };
        // A press would only say what the page can say before it.
        let missing = view
            .missing(
                |field| self.fields.text(field),
                !self.fields.blank(Field::Key),
            )
            .filter(|_| !locked)
            .map(|field| fill_in_first(field, provider, ui.language));
        let next = (!view.needs_reload()).then(|| Next {
            id: "speech-verify",
            label: if view.busy() {
                editor::checking(ui.language)
            } else if provider.is_chunked() {
                ui.tr("Continue", "Продолжить")
            } else {
                editor::test_and_connect(ui.language)
            },
            disabled: locked || missing.is_some(),
            choice: Choice::CloudSpeech(Action::Verify),
        });
        editor::frame(
            page::headline(title),
            page::list(
                SharedString::from(format!("speech-settings-details-{}", provider.label())),
                body,
            )
            .track_scroll(self.fields.scroll()),
            ui.water(self.back(saved), next, self.working(), missing),
        )
    }

    /// A field with what is wrong with it, or else what to know about it.
    fn field(
        &self,
        field: Field,
        id: &'static str,
        label: &'static str,
        action: Action,
        (part, note): (Part, Option<&'static str>),
        reload: &mut Option<Stateful<Div>>,
    ) -> Div {
        let ui = self.ui;
        page::stack()
            .gap(px(space::S))
            .child(ui.field(
                self.fields,
                field,
                id,
                label,
                None,
                self.locked(),
                Choice::CloudSpeech(action),
            ))
            .children(note.map(|note| ui.under_field(page::sentence(note))))
            .children(
                self.result(part, reload)
                    .map(|result| ui.under_field(result)),
            )
    }

    fn key(&self, provider: Provider, reload: &mut Option<Stateful<Div>>) -> Div {
        let (view, ui) = (self.view, self.ui);
        let locked = self.locked();
        let label = credential_label(provider, ui.language);
        let problem = self
            .result(Part::Key, reload)
            .map(|result| ui.under_field(result));
        if view.holds_key() {
            return page::stack()
                .gap(px(space::S))
                .child(ui.held_key(
                    "change-speech-key",
                    label,
                    locked,
                    Choice::CloudSpeech(Action::UseAnotherKey),
                ))
                .children(problem);
        }
        let fits =
            view.saved_key_fits(&|field| self.fields.text(field)) && self.fields.blank(Field::Key);
        // Nobody should keep a key the service refused.
        let keeps = fits && view.allow_saved_key && !view.invalid_saved_route();
        let note = if keeps {
            ui.tr(
                "Saved in Keychain. Leave this empty to keep it.",
                "Хранится в Связке ключей. Чтобы оставить, не заполняйте поле.",
            )
        } else {
            credential_note(provider, ui.language)
        };
        let get = OfficialPage::speech_key(provider)
            .filter(|_| !keeps && !locked)
            .map(|page| {
                let label = match provider {
                    Provider::GoogleCloudSpeech => ui.tr("Get a token", "Получить токен"),
                    _ => ui.tr("Get a key", "Получить ключ"),
                };
                ui.under_field(ui.get("speech-get-key", label, page))
            });
        let reuse = (fits && !view.allow_saved_key && !locked).then(|| {
            ui.under_field(div().flex().child(page::whole(ui.button(
                "use-saved-speech-key",
                ui.tr("Use the saved key", "Взять сохранённый ключ"),
                Role::Secondary,
                None,
                false,
                Choice::CloudSpeech(Action::UseSavedKey),
            ))))
        });
        page::stack()
            .gap(px(space::S))
            .child(ui.field(
                self.fields,
                Field::Key,
                "speech-key-focus",
                label,
                None,
                locked,
                Choice::CloudSpeech(Action::FocusKey),
            ))
            .children(problem)
            .children(get)
            .child(ui.under_field(page::sentence(note)))
            .children(reuse)
    }

    /// How a compatible server knows who asks.
    fn authentication(&self) -> page::Adaptive {
        let ui = self.ui;
        let segment = |id, label, mode| {
            ui.segment(
                id,
                label,
                self.view.authentication == mode,
                self.locked(),
                Choice::CloudSpeech(Action::SetAuthentication(mode)),
            )
        };
        ui.labelled(
            ui.tr("Sign in with", "Вход"),
            div().flex().child(
                kit::segmented(editor::theme())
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
    fn test(&self) -> Div {
        let (view, ui) = (self.view, self.ui);
        let Some(test) = view.test() else {
            return div();
        };
        let settings = &test.settings;
        let provider = provider_label(settings.provider, ui.language);
        let spoken =
            freely_desktop::cloud_speech::recognition_language(settings, &test.verified_language)
                .unwrap_or_else(|| {
                    ui.tr("Provider default", "По умолчанию у провайдера")
                        .into()
                });
        let spoken = match spoken.as_str() {
            "en" => ui.tr("English", "Английский"),
            "ru" => ui.tr("Russian", "Русский"),
            tag => tag,
        };
        let key = match test.details.authentication {
            Authentication::ApiKey => credential_label(settings.provider, ui.language),
            Authentication::NoAuth => ui.tr("No key is sent", "Ключ не отправляется"),
        };
        let checked = (settings.provider == Provider::AzureFast).then(|| {
            ui.status(
                (
                    Target::CloudSpeechKeyCheck,
                    ui.tr("Azure key check", "Проверка ключа Azure"),
                ),
                Outcome::Done,
                ui.tr(
                    "Azure accepted the resource key for this region.",
                    "Azure принял ключ ресурса для этого региона.",
                )
                .into(),
                None,
            )
        });
        let spoken = format!("{spoken} · {}", model_label(settings, ui.language));
        let to = if settings.provider == Provider::OpenAiCompatibleTranscription {
            test.details.recipient.endpoint.clone()
        } else {
            format!(
                "{provider} · {}\n{}",
                region_label(settings.region, ui.language),
                test.details.recipient.endpoint
            )
        };
        let rows = vec![
            ui.told(
                Icon::Cloud,
                ui.tr("Goes to", "Куда"),
                page::sentence(to.clone()),
                None,
            ),
            ui.told(
                Icon::Waveform,
                ui.tr("Recognized as", "Распознаётся"),
                page::sentence(spoken.clone()),
                None,
            ),
            ui.told(
                Icon::Key,
                ui.tr("Signed in with", "Вход"),
                page::sentence(key),
                None,
            ),
        ];
        let billing = billing_note(settings.provider, &test.details, ui.language);
        let copy = ui.tr(
            "Freely sends half a second of silence, not your voice.",
            "Freely отправит полсекунды тишины, а не ваш голос.",
        );
        // What the test may cost is read before the details, also where
        // those need scrolling.
        let body = editor::body()
            .gap(px(space::L))
            .child(page::sentence(format!("{copy} {billing}")))
            .children(checked)
            .child(ui.settings(rows));
        let busy = view.busy();
        let revision = view.revision;
        let back = Back {
            id: "speech-edit-test",
            leaves: None,
            disabled: view.awaiting_save_receipt(),
            choice: Choice::CloudSpeech(Action::CancelChunkedProbe(revision)),
        };
        let next = Next {
            id: "speech-send-test",
            label: if busy {
                editor::checking(ui.language)
            } else {
                editor::test_and_connect(ui.language)
            },
            disabled: busy,
            choice: Choice::CloudSpeech(Action::ConfirmChunkedProbe(revision)),
        };
        let title = ui.tr("Send a test file?", "Отправить пробный файл?");
        let marker = ui.accessibility.map(|frame| {
            frame.marker(
                Target::EditorQuestion,
                title.into(),
                // Who gets the file is part of the question.
                Some(format!("{title} {to}. {spoken}. {key}. {copy} {billing}")),
            )
        });
        editor::frame(
            page::headline(title).marker(marker),
            page::list("speech-test-consent", body),
            ui.water(back, Some(next), self.working(), None),
        )
    }

    fn use_local(&self) -> Div {
        let (view, ui) = (self.view, self.ui);
        let provider = view
            .saved
            .as_ref()
            .map_or("", |saved| provider_label(saved.provider, ui.language));
        let body = match ui.language {
            MeetingLanguage::English => format!(
                "Freely removes the saved credentials from Keychain and stops sending audio to {provider}. Meetings then use the speech model on this Mac."
            ),
            MeetingLanguage::Russian => format!(
                "Freely удалит сохранённые данные из Связки ключей и перестанет отправлять звук в {provider}. Встречи будет расшифровывать модель на этом Mac."
            ),
        };
        ui.question(Question {
            title: ui
                .tr("Transcribe on this Mac?", "Расшифровывать на этом Mac?")
                .into(),
            body,
            confirm: Next {
                id: "speech-confirm-local",
                label: ui.tr("Use this Mac", "Использовать Mac"),
                disabled: false,
                choice: Choice::CloudSpeech(Action::UseLocal),
            },
            destructive: true,
            keep: (
                "speech-cancel-local",
                ui.tr("Stay in the cloud", "Остаться в облаке"),
                Choice::CloudSpeech(Action::CancelUseLocal),
            ),
            working: view
                .busy()
                .then(|| ui.tr("Saving…", "Сохраняем…").to_owned()),
        })
    }
}

/// What someone needs to have before they choose this service.
fn needs(provider: Provider, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    let access = match provider {
        Provider::AwsTranscribe => tr("AWS account", "Аккаунт AWS"),
        Provider::GoogleCloudSpeech => tr("Google Cloud project", "Проект Google Cloud"),
        Provider::AzureFast => tr("Azure Speech resource", "Ресурс Azure Speech"),
        Provider::YandexSpeechKit => tr(
            "Yandex Cloud service account",
            "Сервисный аккаунт Yandex Cloud",
        ),
        Provider::OpenAiCompatibleTranscription => {
            return tr(
                "Your address, key optional",
                "Ваш адрес, ключ не обязателен",
            )
            .into()
        }
        _ => tr("API key", "Ключ API"),
    };
    match provider {
        // These listen for one language, which is set here.
        Provider::AwsTranscribe | Provider::GoogleCloudSpeech | Provider::AzureFast => {
            format!("{access}, {}", tr("one language", "один язык"))
        }
        // The places are worth knowing before the key is made.
        Provider::Deepgram | Provider::AssemblyAi | Provider::ElevenLabs => {
            let places: Vec<_> = provider
                .regions()
                .iter()
                .map(|region| region_label(*region, language))
                .collect();
            format!("{access} · {}", places.join(", "))
        }
        _ => access.into(),
    }
}

/// Who pays, as far as Freely knows.
fn bill(provider: Provider, language: MeetingLanguage) -> &'static str {
    match provider {
        Provider::AwsTranscribe => text(
            language,
            "It bills your AWS account.",
            "Плата списывается с вашего аккаунта AWS.",
        ),
        _ => text(
            language,
            "It may charge for transcription.",
            "Он может брать плату за расшифровку.",
        ),
    }
}

/// Who gets the audio, when, and who pays.
fn sharing(provider: Provider, language: MeetingLanguage) -> String {
    let name = match (provider, language) {
        (Provider::OpenAiCompatibleTranscription, _) => {
            text(language, "your server", "на ваш сервер").to_owned()
        }
        (_, MeetingLanguage::English) => provider.label().to_owned(),
        (_, MeetingLanguage::Russian) => format!("в {}", provider.label()),
    };
    let bill = bill(provider, language);
    match language {
        MeetingLanguage::English => {
            format!("Audio goes to {name} only in meetings where you allow it. {bill}")
        }
        MeetingLanguage::Russian => {
            format!("Звук уходит {name} только на встречах, где вы это разрешите. {bill}")
        }
    }
}

/// What the check itself sends.
fn test_note(provider: Provider, language: MeetingLanguage) -> &'static str {
    match provider {
        Provider::GoogleCloudSpeech => text(
            language,
            "The test reads the list of models in this region and sends no audio.",
            "Проверка читает список моделей региона и не отправляет звук.",
        ),
        Provider::AzureFast => text(
            language,
            "The key check sends no audio. Freely asks before it sends a test file.",
            "Проверка ключа не отправляет звук. Перед пробным файлом Freely спросит.",
        ),
        provider if provider.is_chunked() => text(
            language,
            "Freely asks before it sends a test file.",
            "Перед отправкой пробного файла Freely спросит.",
        ),
        _ => text(
            language,
            "The test opens a connection and sends no audio.",
            "Проверка открывает подключение и не отправляет звук.",
        ),
    }
}

/// Which credential fits, and where Freely keeps it.
fn credential_note(provider: Provider, language: MeetingLanguage) -> &'static str {
    match provider {
        Provider::AwsTranscribe => text(
            language,
            "One line of IAM credentials JSON with accessKeyId and secretAccessKey, and sessionToken if it is temporary. Freely keeps it in Keychain.",
            "Данные IAM одной строкой JSON: accessKeyId и secretAccessKey, а для временных данных и sessionToken. Freely хранит их в Связке ключей.",
        ),
        Provider::GoogleCloudSpeech => text(
            language,
            "A short-lived OAuth token of your Google Cloud project. When it expires, paste a new one here. Freely keeps it in Keychain.",
            "Временный токен OAuth вашего проекта Google Cloud. Когда он истечёт, вставьте здесь новый. Freely хранит его в Связке ключей.",
        ),
        Provider::AzureFast => text(
            language,
            "The key of a Speech resource in this region. Freely keeps it in Keychain.",
            "Ключ ресурса Speech в этом регионе. Freely хранит его в Связке ключей.",
        ),
        Provider::YandexSpeechKit => text(
            language,
            "The key of a service account with the role ai.speechkit-stt.user. Its scope is yc.ai.speechkitStt.execute. Freely keeps it in Keychain.",
            "Ключ сервисного аккаунта с ролью ai.speechkit-stt.user. Область ключа — yc.ai.speechkitStt.execute. Freely хранит ключ в Связке ключей.",
        ),
        _ => text(
            language,
            "Freely keeps it in Keychain on this Mac.",
            "Freely хранит его в Связке ключей на этом Mac.",
        ),
    }
}

fn billing_note(
    provider: Provider,
    details: &ChunkedSpeechDetails,
    language: MeetingLanguage,
) -> String {
    if provider == Provider::AzureFast {
        return text(
            language,
            "Azure may bill the selected Speech resource for this audio.",
            "Azure может начислить плату за это аудио выбранному ресурсу Speech.",
        )
        .into();
    }
    if let Some(minimum) = details.minimum_billed_audio_per_request {
        let seconds = minimum.as_secs();
        match language {
            MeetingLanguage::English => {
                format!("Groq bills at least {seconds} seconds of audio per request.")
            }
            MeetingLanguage::Russian => {
                format!("Groq тарифицирует не менее {seconds} с аудио за запрос.")
            }
        }
    } else {
        text(
            language,
            "Your server may charge for requests.",
            "Сервер может взимать плату за запросы.",
        )
        .into()
    }
}

/// Asks before a meeting's audio leaves this Mac: what is sent, where, and
/// until when.
/// Why a check has to wait for a field.
fn fill_in_first(field: Field, provider: Provider, language: MeetingLanguage) -> &'static str {
    match field {
        Field::Key if provider == Provider::GoogleCloudSpeech => {
            text(language, "Enter the token first", "Сначала введите токен")
        }
        Field::Key => editor::key_first(language),
        Field::Project => text(
            language,
            "Enter the project first",
            "Сначала укажите проект",
        ),
        Field::Model => editor::model_first(language),
        _ if uses_locale(provider) => text(
            language,
            "Enter the speech language first",
            "Сначала укажите язык речи",
        ),
        _ => editor::address_first(language),
    }
}

pub(crate) fn render_consent(
    view: &CloudSpeechPanel,
    language: MeetingLanguage,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    use super::ConsentDecision;

    let tr = |english, russian| text(language, english, russian);
    let Some(consent) = view.consent.as_ref() else {
        return div();
    };
    let connection = &consent.connection;
    let provider = provider_label(connection.provider, language);
    let title = match (connection.provider, language) {
        (Provider::OpenAiCompatibleTranscription, _) => tr(
            "Send this meeting's audio to your server?",
            "Отправлять звук этой встречи на ваш сервер?",
        )
        .to_owned(),
        (_, MeetingLanguage::English) => format!("Send this meeting's audio to {provider}?"),
        (_, MeetingLanguage::Russian) => format!("Отправлять звук этой встречи в {provider}?"),
    };
    let chunks = consent.disclosure.chunks();

    // What is sent: the chosen sources, in the language they are heard in.
    let effective_language = match consent.disclosure.language.as_deref() {
        Some("en") => tr("English", "английский"),
        Some("ru") => tr("Russian", "русский"),
        Some("multi") | None => tr("detected automatically", "определяется автоматически"),
        // Any other language keeps the exact code the provider gets.
        Some(code) => code,
    };
    let mut what = consent.source_labels.to_vec();
    let sources = what.len();
    let spoken = format!(
        "{} · {effective_language}",
        tr("Speech language", "Язык речи")
    );
    what.extend(chunks.map(|_| {
        tr(
            "Text appears after each phrase, not while people speak.",
            "Текст появляется после каждой фразы, а не по ходу речи.",
        )
        .to_owned()
    }));
    // A service that takes Freely's language can still get another one here;
    // the others keep theirs with the connection.
    let languages = uses_speech_language(connection.provider)
        .then(|| consent_languages(consent, language, accessibility, cx));
    if languages.is_none() {
        what.insert(sources, spoken.clone());
    }

    // Where: who receives it, the exact address and who pays.
    // A server of one's own is known by its name on the network.
    let host = chunks
        .filter(|_| connection.provider == Provider::OpenAiCompatibleTranscription)
        .and_then(|route| Some(route.origin.split_once("://")?.1.to_owned()));
    let mut place = vec![
        match host {
            Some(host) => format!("{} · {host}", tr("Your server", "Ваш сервер")),
            None => format!("{provider} · {}", region_label(connection.region, language)),
        },
        format!(
            "{} · {}",
            tr("Model", "Модель"),
            model_label(connection, language)
        ),
    ];
    place.extend(connection.google_project.as_ref().map(|project| {
        format!(
            "{} · {project}",
            tr("Google Cloud project", "Проект Google Cloud")
        )
    }));
    place.extend(
        consent
            .disclosure
            .endpoint()
            .map(|url| format!("{} · {url}", tr("Address", "Адрес"))),
    );
    place.push(match chunks {
        Some(route) => billing_note(connection.provider, route, language),
        None => bill(connection.provider, language).to_owned(),
    });

    let until = vec![
        tr(
            "Until this meeting ends",
            "До конца этой встречи",
        )
        .to_owned(),
        tr(
            "You can stop sending at any time in the meeting panel. The next meeting asks again.",
            "Отправку можно остановить в любой момент в панели встречи. Перед следующей Freely спросит снова.",
        )
        .into(),
    ];
    let rows = [
        (
            Icon::CallAudio,
            tr("What is sent", "Что отправляется"),
            what,
            sources,
        ),
        (Icon::Cloud, tr("Where", "Куда"), place, 1),
        (Icon::Clock, tr("Until when", "До какого момента"), until, 1),
    ];
    let label = accessibility.map(|frame| {
        let mut copy: Vec<String> = rows
            .iter()
            .flat_map(|(_, title, lines, _)| {
                std::iter::once((*title).to_owned()).chain(lines.iter().cloned())
            })
            .collect();
        if languages.is_some() {
            copy.insert(1 + sources, spoken);
        }
        frame.marker(Target::SpeechConsent, title.clone(), Some(copy.join("\n")))
    });

    let theme = editor::theme();
    let mut disclosure = div();
    let mut languages = languages;
    for (index, (glyph, title, lines, answers)) in rows.into_iter().enumerate() {
        if index > 0 {
            disclosure = disclosure.child(page::hairline_over(2.125));
        }
        // The language is part of what is sent.
        disclosure = disclosure.child(consent_row(glyph, title, lines, answers, languages.take()));
    }
    let button = |label: &'static str, button: Stateful<Div>, choice| {
        button
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.speech_consent_marker(label, choice))
            })
            // This page opens under the pointer that pressed Start.
            .on_click(cx.listener(move |view, press, _, _| {
                if meant(press) {
                    let _ = view
                        .send
                        .send(Message::CloudSpeech(Action::Consent(choice)));
                }
            }))
    };
    let request_id = consent.start.request_id;
    let cancel = tr("Cancel", "Отмена");
    let send = tr("Send audio and start", "Отправить звук и начать");
    editor::frame(
        page::headline(title).marker(label),
        page::list("speech-consent-details", disclosure),
        Water::default()
            .lead(Some(button(
                cancel,
                page::way_back("speech-cancel-start", cancel, false),
                ConsentDecision::Cancel(request_id),
            )))
            .primary(Some(page::snug(
                button(
                    send,
                    kit::button("speech-confirm-start", send)
                        .role(Role::Primary)
                        .size(Size::Large)
                        .build(theme)
                        .py(px(space::XS)),
                    ConsentDecision::Allow(request_id),
                ),
                send,
                page::Fit::Primary,
            ))),
    )
}

/// The languages a service can listen for in this meeting. A press saves the
/// choice and asks the question again with it.
fn consent_languages(
    consent: &StartConsent,
    language: MeetingLanguage,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let request = consent.start.request_id;
    let label = text(language, "Speech language", "Язык речи");
    let current = whisper_language::saved_choice(&consent.fallback_language);
    let segments = [
        (WhisperLanguage::Auto, "speech-consent-language-auto"),
        (WhisperLanguage::English, "speech-consent-language-english"),
        (WhisperLanguage::Russian, "speech-consent-language-russian"),
    ]
    .map(|(choice, id)| {
        let words = whisper_language::short_label(choice, language);
        let selected = current == Some(choice);
        let action = Action::ConsentLanguage(request, choice);
        kit::segment_state(editor::theme(), id, words, selected, false)
            .relative()
            .when_some(accessibility, |segment, frame| {
                segment.child(frame.choice_marker_with_state(
                    format!("freely-{id}"),
                    format!("{label} · {words}"),
                    Choice::CloudSpeech(action),
                    ControlState::radio(selected),
                ))
            })
            .when(!selected, |segment| {
                segment.on_click(cx.listener(move |view, press, _, _| {
                    if meant(press) {
                        let _ = view.send.send(Message::CloudSpeech(action));
                    }
                }))
            })
    });
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(space::M))
        .py(px(space::XS))
        .child(page::whole(page::sentence(label)))
        .child(page::whole(
            kit::segmented(editor::theme()).children(segments),
        ))
}

/// One answer of the consent page: its question, the short answer in its
/// first `answers` lines, then the exact names it rests on. A `choice` stands
/// between them.
fn consent_row(
    glyph: Icon,
    title: &'static str,
    lines: Vec<String>,
    answers: usize,
    choice: Option<Div>,
) -> page::Adaptive {
    let theme = editor::theme();
    let p = theme.palette;
    page::adaptive(move |room, _| {
        let label = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::L))
            .child(
                icon_sized(glyph, rems(1.125))
                    .flex_none()
                    .text_color(rgb(p.muted)),
            )
            // The question is muted and its answer is in ink, on one line.
            .child(page::paragraph(
                title,
                type_size::body(),
                rems(1.375),
                p.muted,
            ));
        let answer =
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(space::XXS))
                .map(|answer| {
                    // A long address wraps, so nothing of it is ever hidden.
                    let mut lines = lines.into_iter();
                    let short: Vec<_> = lines.by_ref().take(answers).collect();
                    answer
                        .children(short.into_iter().map(|line| {
                            page::paragraph(line, type_size::body(), rems(1.375), p.ink)
                        }))
                        .children(choice)
                        .children(lines.map(|line| {
                            page::paragraph(line, type_size::caption(), rems(1.125), p.muted)
                        }))
                });
        div().flex().py(px(space::L)).map(|row| {
            if room.wide() {
                row.items_start()
                    .gap(px(space::L))
                    .child(label.w(rems(11.5)))
                    .child(answer.flex_1())
            } else {
                row.flex_col()
                    .gap(px(space::S))
                    .child(label)
                    .child(answer.pl(rems(1.125)).ml(px(space::L)))
            }
        })
    })
}

fn status_label(view: &CloudSpeechPanel, language: MeetingLanguage) -> Option<(Outcome, String)> {
    let tr = |english, russian| text(language, english, russian);
    let copy = match &view.status {
        Status::Idle | Status::ConfirmingChunked(_) | Status::Saved => return None,
        Status::Verifying => {
            let copy = if view.sent.is_some() {
                tr("Sending the test file…", "Отправляем пробный файл…")
            } else {
                tr("Opening a connection…", "Открываем подключение…")
            };
            return Some((Outcome::Working, copy.into()));
        }
        Status::Saving(_) => return Some((Outcome::Working, tr("Saving…", "Сохраняем…").into())),
        Status::Reload => {
            return Some((
                Outcome::Attention,
                crate::view::reload_copy(false, language)
                .into(),
            ))
        }
        Status::UnusedKey { again, .. } => {
            let copy = editor::unused_key(*again, language);
            return Some((Outcome::Attention, copy.into()));
        }
        Status::KeyRemoved => {
            return Some((Outcome::Done, editor::unused_key_removed(language).into()))
        }
        Status::Error(error) => match error {
            Failure::InvalidSavedRoute | Failure::SelectionChanged => tr(
                "Test the connection again, or use this Mac instead.",
                "Проверьте подключение заново или перейдите на расшифровку на этом Mac.",
            ),
            Failure::MissingSavedCredential => tr(
                "The saved credentials are missing. Enter them again and verify the connection.",
                "Сохранённые данные не найдены. Введите их заново и проверьте подключение.",
            ),
            Failure::SavedAuthentication => tr(
                "Freely couldn't authenticate with the saved credentials. Check Keychain access or enter new credentials, then verify again.",
                "Не удалось войти с сохранёнными данными. Проверьте доступ к Связке ключей или введите новые данные, затем повторите проверку.",
            ),
            Failure::ReenterReplacement => tr(
                "Re-enter the new credentials to retry. To use the saved ones, go back and open the transcription settings again.",
                "Для повторной проверки введите новые данные. Чтобы использовать сохранённые, вернитесь и снова откройте настройки расшифровки.",
            ),
            Failure::Model => tr("Enter an exact model ID.", "Введите точный ID модели."),
            Failure::Key => tr(
                "Enter the service's API key.",
                "Введите ключ API сервиса.",
            ),
            Failure::Endpoint => tr(
                "Enter the full address, up to /audio/transcriptions. It starts with https://. On this Mac, http:// works too.",
                "Введите полный адрес до /audio/transcriptions. Он начинается с https://. На этом Mac подойдёт и http://.",
            ),
            Failure::AwsCredential => tr(
                "Enter the access key JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
                "Введите JSON с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
            ),
            Failure::AwsLanguage => tr(
                "Enter an AWS speech language code, such as en-US.",
                "Введите код языка речи AWS, например en-US.",
            ),
            Failure::RegionalFields(provider) => match provider {
                Provider::GoogleCloudSpeech => tr(
                    "Check the speech language, the Google Cloud project and the model.",
                    "Проверьте язык речи, проект Google Cloud и модель.",
                ),
                Provider::AzureFast => tr(
                    "Enter a speech language Azure supports, such as en-US.",
                    "Введите язык речи, который поддерживает Azure, например en-US.",
                ),
                _ => tr(
                    "Enter a speech language such as ru-RU, or auto, and the exact model ID.",
                    "Введите язык речи, например ru-RU или auto, и точный ID модели.",
                ),
            },
            Failure::RegionalCredential(provider) => match provider {
                Provider::GoogleCloudSpeech => tr(
                    "Enter a valid Google Cloud OAuth access token for the selected project.",
                    "Введите действующий токен OAuth Google Cloud для выбранного проекта.",
                ),
                Provider::AzureFast => tr(
                    "Enter the Speech resource key for the selected Azure region.",
                    "Введите ключ ресурса Speech для выбранного региона Azure.",
                ),
                _ => tr(
                    "Enter the API key of a service account in the selected Yandex Cloud region.",
                    "Введите ключ API сервисного аккаунта выбранного региона Yandex Cloud.",
                ),
            },
            Failure::Connection(CloudSpeechError::Authentication) => {
                tr(
                    "The service didn't accept these details. Check the region and the account's permissions, or enter them again.",
                    "Сервис не принял эти данные. Проверьте регион и права аккаунта или введите их заново.",
                )
            }
            Failure::AuthenticationRequired => tr(
                "The server wants a key. Check the address or choose API key.",
                "Сервер требует ключ. Проверьте адрес или выберите «Ключ API».",
            ),
            Failure::Connection(CloudSpeechError::RateLimited) => tr(
                "The service is busy or your limit is used up. Try again later.",
                "Сервис перегружен или лимит исчерпан. Повторите позже.",
            ),
            Failure::Connection(CloudSpeechError::Configuration | CloudSpeechError::Rejected) => {
                tr(
                    "Check the model, region, and speech language.",
                    "Проверьте модель, регион и язык речи.",
                )
            }
            Failure::Connection(_) => tr(
                "Freely couldn't reach the speech service. Check your internet connection and try again.",
                "Не удалось связаться с сервисом расшифровки. Проверьте интернет и повторите попытку.",
            ),
            Failure::Vault => tr(
                "Freely couldn't open the speech key in Keychain.",
                "Freely не удалось открыть ключ сервиса расшифровки в Связке ключей.",
            ),
            Failure::Settings => tr(
                "Freely couldn't read the saved transcription settings.",
                "Не удалось прочитать сохранённые настройки расшифровки.",
            ),
            Failure::Worker => tr(
                "The connection check couldn't start. Try again.",
                "Не удалось запустить проверку подключения. Повторите попытку.",
            ),
            Failure::Publication => tr(
                "The transcription settings couldn't be saved.",
                "Не удалось сохранить настройки расшифровки.",
            ),
        },
    };
    Some((Outcome::Failed, copy.to_owned()))
}
