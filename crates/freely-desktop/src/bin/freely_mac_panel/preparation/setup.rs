//! Prepare, the page for returning users: one glance and one button. Four
//! rows say what the next meeting uses. A row opens its choices in place of
//! the rows, and a problem speaks inside its own row with its fix.
//!
//! Button callbacks only enqueue actions. The state checks in
//! preparation.rs also apply to retained accessibility elements.
use super::controls::{cancel_start_button, page_failure, show_settings_button, start_button};
use super::guide::{permission_note, speech_reason};
use super::page::{self, row_area, Adaptive, RowState, Sides, Water};
use super::speech::{
    self, missing_app, missing_microphone, model_action_button, ActionSize, ChoiceList,
};
use super::{Choice, Preparation, Section};
use crate::appearance::theme;
use crate::model::{ModelControlOrigin, ModelState};
use crate::native::meeting_accessibility::{ControlState, Frame as AccessibilityFrame, Target};
use crate::settings_window::AnswerSettingsEditor;
use crate::view::cloud_speech_ui;
use crate::view::local_answers::profile_name;
use crate::view::welcome::SetupPage;
use crate::view::{text, whisper_language, PanelView};
use freely_desktop::cloud_speech::chunked_speech_details;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, Tone};
use freely_mac_host::protocol::{
    AnswerRouteSelection, MeetingLanguage, MeetingMicrophone, MeetingSystemAudio,
};
use freely_storage::{local_answer_origin, CloudSpeechProvider, CloudSpeechSettings};
use gpui::{
    div, prelude::*, px, rems, AnyElement, Context, Div, ElementId, SharedString, Stateful,
};

/// One line of the setup, with what VoiceOver announces when it appears.
pub(super) struct SummaryRow {
    pub(super) shown: page::SummaryRow,
    notice: Option<(Target, String)>,
}

impl SummaryRow {
    pub(super) fn draw(
        &self,
        row: Stateful<Div>,
        fix: Option<AnyElement>,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Adaptive {
        let marker = self
            .notice
            .as_ref()
            .zip(accessibility)
            .map(|((target, words), frame)| {
                frame
                    .marker(*target, words.clone(), Some(words.clone()))
                    .into_any_element()
            });
        self.shown.draw(row, marker, fix)
    }
}

/// The four decisions a meeting needs, shared by Review and Prepare.
pub(super) struct Summary {
    pub(super) audio: SummaryRow,
    pub(super) speech: SummaryRow,
    pub(super) answers: SummaryRow,
    pub(super) notes: SummaryRow,
}

impl Summary {
    pub(super) fn new(prep: &Preparation, view: &PanelView) -> Self {
        Self {
            audio: audio_row(prep),
            speech: speech_row(prep, view),
            answers: answers_row(prep, view),
            notes: notes_row(prep, view),
        }
    }

    fn rows(&self) -> [&SummaryRow; 4] {
        [&self.audio, &self.speech, &self.answers, &self.notes]
    }

    /// A row needs the user, or a download has to finish first.
    pub(super) fn unfinished(&self) -> bool {
        self.rows().iter().any(|row| row.shown.unfinished())
    }

    pub(super) fn spoken(&self) -> String {
        self.rows().map(|row| row.shown.spoken()).join("\n")
    }
}

/// Why the chosen audio cannot be used, as what to do about it.
pub(super) fn audio_reason(prep: &Preparation) -> &'static str {
    let tr = |english, russian| text(prep.choices.interface_language, english, russian);
    if prep.no_source_chosen() {
        tr(
            "Choose a microphone or meeting audio",
            "Выберите микрофон или звук встречи",
        )
    } else {
        tr(
            "Refresh the list or change the source",
            "Обновите или смените источник",
        )
    }
}

/// A choice whose save nobody could confirm. The button beside it rereads
/// the settings.
fn unsure_it_was_saved(language: MeetingLanguage) -> RowState {
    RowState::Trouble(
        Tone::Warning,
        text(
            language,
            "Freely isn't sure this was saved",
            "Freely не уверен, что это сохранилось",
        )
        .into(),
    )
}

fn audio_row(prep: &Preparation) -> SummaryRow {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let microphone = match &prep.choices.microphone {
        MeetingMicrophone::Off => None,
        MeetingMicrophone::SystemDefault => {
            Some(tr("System default microphone", "Системный микрофон").to_owned())
        }
        MeetingMicrophone::Device { uid } => Some(prep.inventory.microphone_name(uid)),
    };
    let meeting = match &prep.choices.system_audio {
        MeetingSystemAudio::Off => None,
        MeetingSystemAudio::AllSystemAudio => {
            Some(tr("All system audio", "Весь системный звук").to_owned())
        }
        MeetingSystemAudio::Application { bundle_id } => Some(prep.inventory.app_name(bundle_id)),
    };
    let reset = prep.offers_all_system_audio();
    let heard = microphone.clone();
    let value = match (microphone, meeting) {
        // The button beside it brings the other side back, so the row says
        // only which side is left.
        (Some(_), None) if reset => tr("Only your microphone", "Только ваш микрофон").into(),
        (Some(microphone), Some(meeting)) => format!("{microphone} · {meeting}"),
        // One side only is a choice, but one worth seeing before the call.
        (Some(_), None) => tr(
            "Only you. The others won't be written down.",
            "Только вы. Собеседники в расшифровку не попадут.",
        )
        .into(),
        (None, Some(meeting)) => {
            format!("{meeting} · {}", tr("microphone off", "микрофон выключен"))
        }
        (None, None) => String::new(),
    };
    let state = if prep.no_source_chosen() {
        RowState::Trouble(Tone::Warning, audio_reason(prep).into())
    } else if prep.microphone_missing() {
        RowState::Trouble(Tone::Warning, missing_microphone(prep).into())
    } else if prep.meeting_app_missing() {
        RowState::Trouble(Tone::Warning, missing_app(prep))
    } else {
        RowState::Fine
    };
    SummaryRow {
        shown: page::SummaryRow {
            glyph: Icon::Microphone,
            lit: false,
            title: tr("Audio", "Звук"),
            value,
            empty: false,
            hint: if state != RowState::Fine {
                None
            } else if reset {
                Some(
                tr(
                    "Freely turns All system audio off after each meeting, so a new meeting never hears more than you chose.",
                    "Freely выключает весь системный звук после каждой встречи, чтобы новая встреча не слышала больше, чем вы выбрали.",
                )
                .to_owned(),
            )
            } else {
                heard.filter(|_| prep.hears_only_you())
            },
            state,
        },
        notice: reset.then(|| {
            (
                Target::BroadAudioNotice,
                tr(
                    "All system audio is off for this meeting",
                    "Весь системный звук выключен для этой встречи",
                )
                .to_owned(),
            )
        }),
    }
}

fn speech_row(prep: &Preparation, view: &PanelView) -> SummaryRow {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let cloud = &view.cloud_speech;
    let name = speech::local_model_name(prep);
    let (mut value, hint) = match &cloud.saved {
        Some(saved) => (
            format!("{} {}", tr("Cloud:", "Облако:"), cloud_name(saved)),
            Some(cloud_speech_ui::summary(saved, language)),
        ),
        None => (
            format!("{} · {name}", tr("On this Mac", "На этом Mac")),
            None,
        ),
    };
    // What has to be told the language says which one it listens for.
    if let Some(choice) = view
        .asks_speech_language(prep)
        .then(|| whisper_language::draft_choice(prep))
        .flatten()
    {
        let label = whisper_language::short_label(choice, language);
        value = format!(
            "{value} · {}",
            // Russian keeps the language lowercase inside a sentence.
            if language == MeetingLanguage::Russian {
                label.to_lowercase()
            } else {
                label.to_owned()
            }
        );
    }
    // A speech language saved from Settings reports here.
    let whisper = prep.next_whisper_language.status(language, false);
    let state = speech_state(prep, view, name).unwrap_or_else(|| match &whisper {
        Some(status) if !prep.next_whisper_language.is_saving() => {
            RowState::Trouble(Tone::Warning, status.clone())
        }
        _ => RowState::Fine,
    });
    SummaryRow {
        shown: page::SummaryRow {
            glyph: Icon::Waveform,
            lit: false,
            title: tr("Transcription", "Расшифровка"),
            value,
            empty: false,
            hint,
            state,
        },
        notice: whisper.map(|status| (Target::SetupSpeechLanguageStatus, status)),
    }
}

/// What keeps speech from starting, or None when it is ready.
fn speech_state(prep: &Preparation, view: &PanelView, name: &str) -> Option<RowState> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let cloud = &view.cloud_speech;
    if view.speech_ready_for_start(prep) {
        return None;
    }
    let trouble = |tone, words: String| Some(RowState::Trouble(tone, words));
    if cloud.invalid_saved_route() {
        return trouble(
            Tone::Danger,
            match cloud.saved.as_ref().map(cloud_name) {
                Some(name) if language == MeetingLanguage::Russian => {
                    format!("Сервис {name} отклонил доступ")
                }
                Some(name) => format!("{name} refused the saved key"),
                None => tr(
                    "The speech service refused access",
                    "Сервис расшифровки отклонил доступ",
                )
                .into(),
            },
        );
    }
    if cloud.needs_reload() || (cloud.saved.is_none() && prep.local_speech_needs_reload()) {
        return Some(unsure_it_was_saved(language));
    }
    if cloud.blocks_start() || prep.local_speech_busy() {
        return Some(RowState::Working(tr("Saving…", "Сохраняем…").into(), None));
    }
    let model = prep.model.as_ref();
    Some(match model.map(|model| &model.state) {
        Some(ModelState::Progress(progress)) => RowState::Working(
            model.map_or_else(String::new, |model| speech::model_status(model, language)),
            (progress.total_bytes > 0).then(|| progress.fraction() as f32),
        ),
        Some(ModelState::Downloading | ModelState::Cancelling | ModelState::Checking) => {
            RowState::Working(
                model.map_or_else(String::new, |model| speech::model_status(model, language)),
                None,
            )
        }
        None => RowState::Working(
            tr("Checking the speech model…", "Проверяем модель речи…").into(),
            None,
        ),
        Some(ModelState::Missing) => {
            let size = model
                .and_then(|model| model.info.as_ref())
                .map(|info| format!(" · {}", speech::size_label(info.total_bytes, language)))
                .unwrap_or_default();
            // A first download is a step, not a fault.
            RowState::Trouble(
                Tone::Neutral,
                match language {
                    MeetingLanguage::English => format!("{name} isn't downloaded yet{size}"),
                    MeetingLanguage::Russian => format!("{name} ещё не загружена{size}"),
                },
            )
        }
        Some(ModelState::Cancelled) => RowState::Trouble(
            Tone::Neutral,
            match language {
                MeetingLanguage::English => format!("{name} is only partly downloaded"),
                MeetingLanguage::Russian => format!("{name} загружена не полностью"),
            },
        ),
        Some(ModelState::Failed(error)) => {
            RowState::Trouble(Tone::Danger, speech::row_error(error, language))
        }
        _ => RowState::Trouble(
            Tone::Danger,
            match language {
                MeetingLanguage::English => format!("{name} can't run in this version"),
                MeetingLanguage::Russian => format!("{name} не работает в этой версии"),
            },
        ),
    })
}

/// The service that hears the call: its name, or the address of a
/// compatible server.
fn cloud_name(saved: &CloudSpeechSettings) -> String {
    match (saved.provider, chunked_speech_details(saved)) {
        (CloudSpeechProvider::OpenAiCompatibleTranscription, Ok(details)) => {
            bare_origin(&details.origin).to_owned()
        }
        _ => saved.provider.label().to_owned(),
    }
}

/// An address as people say it, without the scheme.
fn bare_origin(origin: &str) -> &str {
    origin
        .split_once("://")
        .map_or(origin, |(_, address)| address)
}

/// The saved AI: which model answers and who receives the text.
pub(crate) struct Connection {
    pub(crate) model: String,
    pub(super) provider: String,
    address: Option<String>,
    /// The provider bills every request to the person's key.
    by_key: bool,
    /// The text never leaves this Mac.
    pub(super) on_this_mac: bool,
}

impl Connection {
    /// "preview-model · LM Studio", with the address when the model runs
    /// somewhere else on the network.
    fn value(&self) -> String {
        format!("{} · {}", self.model, self.recipient())
    }

    /// Who answers, with the address when it is not this Mac. What that
    /// means for the text is said in [`sharing`].
    pub(crate) fn recipient(&self) -> String {
        match &self.address {
            Some(address) if !self.on_this_mac => {
                format!("{} · {}", self.provider, bare_origin(address))
            }
            _ => self.provider.clone(),
        }
    }
}

/// Whether a server address is this Mac itself.
fn is_loopback(host: Option<&str>) -> bool {
    host.is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

/// The saved AI, when it can answer.
pub(super) fn connection(view: &PanelView) -> Option<Connection> {
    saved_connection(view).filter(|_| view.has_answer_connection())
}

/// The saved AI, also while it cannot be used.
pub(crate) fn saved_connection(view: &PanelView) -> Option<Connection> {
    let language = view.settings_language();
    let route = view.answer_route_selection();
    let named = |model: &str, provider: &str| Connection {
        model: model.to_owned(),
        provider: provider.to_owned(),
        address: None,
        by_key: false,
        on_this_mac: false,
    };
    if let Some(local) = &route.local_answer {
        let origin = local_answer_origin(&local.endpoint);
        return Some(Connection {
            address: origin
                .as_ref()
                .map(|origin| origin.origin().ascii_serialization()),
            on_this_mac: is_loopback(origin.as_ref().and_then(|origin| origin.host_str())),
            ..named(&local.model, profile_name(local.profile))
        });
    }
    if let Some(api) = &route.api_answer {
        return Some(Connection {
            by_key: true,
            ..named(&api.model, api.provider.label())
        });
    }
    if let Some(custom) = &route.custom_answer {
        // A server path can carry an operator's routing value, so only the
        // origin is shown.
        return Some(Connection {
            address: custom
                .endpoint
                .parsed_base()
                .map(|base| base.origin().ascii_serialization()),
            ..named(
                &custom.model,
                text(language, "Custom server", "Свой сервер"),
            )
        });
    }
    if let Some(plan) = &route.chatgpt_answer {
        return Some(named(
            &plan.model_slug,
            text(language, "ChatGPT plan", "План ChatGPT"),
        ));
    }
    route
        .grok_build_answer
        .as_ref()
        .map(|grok| named(&grok.model, "Grok Build"))
}

/// The way the saved AI was connected. Its row in the list changes it.
pub(crate) fn saved_editor(route: &AnswerRouteSelection) -> Option<AnswerSettingsEditor> {
    [
        (
            route.chatgpt_answer.is_some(),
            AnswerSettingsEditor::ChatGpt,
        ),
        (route.api_answer.is_some(), AnswerSettingsEditor::Api),
        (
            route.grok_build_answer.is_some(),
            AnswerSettingsEditor::GrokBuild,
        ),
        (route.local_answer.is_some(), AnswerSettingsEditor::Local),
        (route.custom_answer.is_some(), AnswerSettingsEditor::Custom),
    ]
    .into_iter()
    .find_map(|(saved, editor)| saved.then_some(editor))
}

fn answers_row(prep: &Preparation, view: &PanelView) -> SummaryRow {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let connection = connection(view).filter(|_| !prep.transcription_only);
    // A meeting without AI answers is a normal choice, said plainly.
    let value = match &connection {
        Some(connection) => connection.value(),
        None if prep.transcription_only => {
            tr("Off · transcription only", "Выкл. · только расшифровка").to_owned()
        }
        None => tr(
            "Not connected · transcription only",
            "Не подключены · только расшифровка",
        )
        .to_owned(),
    };
    let state = if view.answers_ready_for_start(prep) {
        RowState::Fine
    } else if view.answer_access_denied() {
        RowState::Trouble(
            Tone::Danger,
            match saved_connection(view).map(|saved| saved.provider) {
                Some(name) => format!("{name}{}", tr(" refused access", ": доступ отклонён")),
                None => tr(
                    "The saved AI refused access",
                    "Сохранённый ИИ отклонил доступ",
                )
                .into(),
            },
        )
    } else if view.answer_settings_require_reload() {
        unsure_it_was_saved(language)
    } else {
        RowState::Trouble(
            Tone::Warning,
            tr(
                "The AI connection changed. Check it again.",
                "Подключение ИИ изменилось. Проверьте его ещё раз.",
            )
            .into(),
        )
    };
    SummaryRow {
        shown: page::SummaryRow {
            glyph: Icon::Hint,
            lit: connection.is_some(),
            title: tr("AI answers", "Ответы ИИ"),
            value,
            empty: connection.is_none(),
            hint: connection
                .and_then(|connection| connection.address)
                .filter(|_| state == RowState::Fine),
            state,
        },
        notice: None,
    }
}

fn notes_row(prep: &Preparation, view: &PanelView) -> SummaryRow {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let context = &view.meeting_context;
    let value = match (
        context.has_start_context(),
        prep.transcription_only || !view.has_answer_connection(),
    ) {
        (false, false) => tr("None", "Нет"),
        // Notes reach only the AI, so without it they wait.
        (false, true) => tr(
            "None · only AI answers use them",
            "Нет · нужны только для ответов ИИ",
        ),
        (true, true) => tr(
            "Added · not used without AI answers",
            "Добавлены · без ответов ИИ не используются",
        ),
        (true, false) => tr("Added for this meeting", "Добавлены для этой встречи"),
    };
    let state = if context.requires_reload() {
        unsure_it_was_saved(language)
    } else if context.blocks_start() {
        RowState::Working(tr("Saving…", "Сохраняем…").into(), None)
    } else {
        RowState::Fine
    };
    SummaryRow {
        shown: page::SummaryRow {
            glyph: Icon::Document,
            lit: false,
            title: tr("Meeting notes", "Заметки встречи"),
            value: value.into(),
            empty: !context.has_start_context(),
            hint: None,
            state,
        },
        notice: None,
    }
}

/// The way back from the choices behind a row. Nothing is undone there, so
/// it is a check mark and not the arrow of Back.
pub(crate) fn done(id: impl Into<ElementId>, label: &'static str, disabled: bool) -> Stateful<Div> {
    kit::button(id, label)
        .role(Role::Quiet)
        .icon(Icon::Check)
        .disabled(disabled)
        .build(theme())
        .ml(rems(-0.5625))
}

/// The name of a button in a row or a section: its visible word, then what it
/// belongs to, such as "Done · Audio".
pub(super) fn disclosure_name(action: &str, row: &str) -> String {
    format!("{action} · {row}")
}

/// The rows, with what they say as one text for VoiceOver.
pub(super) fn row_list(
    summary: &Summary,
    rows: [Adaptive; 4],
    accessibility: Option<&AccessibilityFrame>,
) -> Div {
    page::row_list(rows)
        .relative()
        .when_some(accessibility, |list, frame| {
            let spoken = summary.spoken();
            list.child(frame.marker(Target::WelcomeChoices, spoken.clone(), Some(spoken)))
        })
}

pub(crate) fn render(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&AccessibilityFrame>,
    _: &Context<PanelView>,
) -> Stateful<Div> {
    let list = ChoiceList {
        prep,
        origin: ModelControlOrigin::Preparation,
        accessibility,
        send: &view.send,
        held: view.settings_hold_setup(),
    };
    let prepare = Prepare { list: &list, view };
    let page = div()
        .id("meeting-preparation")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .tab_group();
    if prep.submitting {
        starting(page, &list, view)
    } else if let Some(section) = prep.expanded {
        prepare.section(page, section)
    } else {
        prepare.overview(page)
    }
}

/// The page while a start is on its way: what Freely is getting ready, what
/// macOS may ask, and the way out.
pub(super) fn starting(
    page: Stateful<Div>,
    list: &ChoiceList<'_>,
    view: &PanelView,
) -> Stateful<Div> {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let with = match (&view.cloud_speech.saved, language) {
        (Some(saved), MeetingLanguage::English) => {
            format!(
                "Opening your audio and connecting to {}…",
                cloud_name(saved)
            )
        }
        (Some(saved), MeetingLanguage::Russian) => {
            format!("Открываем звук и подключаемся к {}…", cloud_name(saved))
        }
        (None, MeetingLanguage::English) => {
            "Opening your audio and getting the speech model ready…".to_owned()
        }
        (None, MeetingLanguage::Russian) => "Открываем звук и готовим модель речи…".to_owned(),
    };
    let marker = list.accessibility.map(|frame| {
        let status = start_status(prep, view);
        frame.marker(
            Target::PreparationStatus,
            status.into(),
            Some(status.into()),
        )
    });
    page.child(page::headline(tr("Starting…", "Запуск…")).marker(marker))
        .child(page::list(
            "preparation-starting",
            div()
                .gap(px(space::L))
                .child(page::working_note("preparation-start-work", with))
                .children(permission_note(prep, false).map(|copy| page::note(Icon::Shield, copy))),
        ))
        .child(Water::default().lead(cancel_start_button(prep, view, list.accessibility)))
}

/// What an audio row without a problem still offers: the sources that fall
/// short of a whole call.
pub(super) fn audio_offer(
    prep: &Preparation,
    language: MeetingLanguage,
) -> Option<(&'static str, &'static str, Choice)> {
    let tr = |english, russian| text(language, english, russian);
    if prep.offers_all_system_audio() {
        let label = tr("Hear all system audio", "Слышать весь системный звук");
        return Some((
            "restore-all-system-audio",
            label,
            Choice::RestoreAllSystemAudio,
        ));
    }
    // On the first run nobody knows yet that the row leads to the apps.
    (prep.page == SetupPage::Ready && prep.hears_only_you()).then(|| {
        let label = tr("Choose the call's app", "Выбрать приложение звонка");
        ("choose-call-app", label, Choice::ChooseCallApp)
    })
}

/// The one control that settles a row's problem where it is shown.
pub(super) fn fix(
    list: &ChoiceList<'_>,
    view: &PanelView,
    section: Section,
    row: &SummaryRow,
) -> Option<AnyElement> {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    if row.shown.state == RowState::Fine {
        let offer = audio_offer(prep, language).filter(|_| section == Section::Audio);
        let (id, label, choice) = offer?;
        let button = list.small_action(id, label, label.to_owned(), Some(Icon::Others), choice);
        return Some(button.occlude().into_any_element());
    }
    let button = match section {
        Section::Audio => (!prep.no_source_chosen()).then(|| {
            let label = tr("Refresh", "Обновить");
            list.small_action(
                "refresh-sources",
                label,
                label.to_owned(),
                Some(Icon::Refresh),
                Choice::Refresh,
            )
        }),
        Section::Speech if view.cloud_speech.invalid_saved_route() => {
            let label = tr("Reconnect", "Подключить заново");
            Some(list.small_action(
                "reconnect-cloud-speech",
                label,
                disclosure_name(label, tr("Transcription", "Расшифровка")),
                None,
                Choice::CloudSpeech,
            ))
        }
        Section::Speech if view.cloud_speech.needs_reload() || prep.speech_needs_reload() => {
            view.reload_button("setup-speech", language, list.accessibility)
        }
        Section::Speech => model_action_button(
            view,
            list.origin,
            list.accessibility,
            language,
            ActionSize::Small,
        ),
        Section::Answers if view.answer_access_denied() => {
            let label = tr("Transcription only", "Только расшифровка");
            Some(list.small_action(
                "answers-transcription-only",
                label,
                label.to_owned(),
                None,
                Choice::TranscriptionOnly(true),
            ))
        }
        Section::Answers => view.reload_button("setup-answers", language, list.accessibility),
    };
    button.map(|button| button.occlude().into_any_element())
}

/// The same for the notes, which have a page of their own.
pub(super) fn notes_fix(list: &ChoiceList<'_>, view: &PanelView) -> Option<AnyElement> {
    view.meeting_context
        .requires_reload()
        .then(|| {
            view.reload_button(
                "setup-notes",
                list.prep.choices.interface_language,
                list.accessibility,
            )
        })
        .flatten()
        .map(|button| button.occlude().into_any_element())
}

struct Prepare<'a> {
    list: &'a ChoiceList<'a>,
    view: &'a PanelView,
}

impl Prepare<'_> {
    fn language(&self) -> MeetingLanguage {
        self.list.prep.choices.interface_language
    }

    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        text(self.language(), english, russian)
    }

    /// The identifier, row title and question of a section.
    fn names(&self, section: Section) -> (&'static str, &'static str, &'static str) {
        match section {
            Section::Audio => (
                "change-audio",
                self.tr("Audio", "Звук"),
                audio_question(self.language()),
            ),
            Section::Speech => (
                "change-transcription",
                self.tr("Transcription", "Расшифровка"),
                speech_question(self.language()),
            ),
            Section::Answers => (
                "change-answers",
                self.tr("AI answers", "Ответы ИИ"),
                answers_question(self.language()),
            ),
        }
    }

    fn overview(&self, page: Stateful<Div>) -> Stateful<Div> {
        let list = self.list;
        let prep = list.prep;
        let view = self.view;
        let language = self.language();
        let summary = Summary::new(prep, view);
        let failure = page_failure(prep, view);
        let receipt = view.ended_receipt(language, list.accessibility);
        let kept = *prep.kept.get_or_init(|| receipt.is_some());
        let headline = match &failure {
            Some(failure) => failure.headline(list),
            None => {
                let title = if summary.unfinished() {
                    self.tr("Almost ready", "Почти готово")
                } else {
                    self.tr("Ready when you are", "Можно начинать")
                };
                page::headline(title).marker(list.accessibility.map(|frame| {
                    frame.marker(Target::WelcomeTitle, title.into(), Some(title.into()))
                }))
            }
        };
        let nothing_kept = (prep.meeting_ran && !kept && failure.is_none()).then(|| {
            let copy = self.tr(
                "The meeting has ended. Nothing was saved.",
                "Встреча завершена. Ничего не сохранено.",
            );
            page::sentence(copy).relative().pb(px(space::M)).when_some(
                list.accessibility,
                |line, frame| {
                    line.child(frame.marker(Target::EndReceipt, copy.into(), Some(copy.into())))
                },
            )
        });
        let change = self.tr("Change", "Изменить");
        let open = |section: Section, row: &SummaryRow| {
            let (id, _, _) = self.names(section);
            let id = SharedString::from(id);
            let value = Choice::ToggleSection(section);
            let area = list.bind(
                row_area(id.clone(), list.inert(&value)),
                &id,
                row.shown.spoken(),
                value,
                ControlState::disclosure(false).help(change),
            );
            row.draw(area, fix(list, view, section, row), list.accessibility)
        };
        let notes = {
            let row = &summary.notes;
            let id = SharedString::from("change-notes");
            // Until the preset is read again its editor has nothing to edit.
            let held = list.held || view.meeting_context.blocks_start();
            let area = row_area(id.clone(), held);
            let area = if !list.held && held {
                // The row still speaks: about the reload, or the save.
                area.opacity(1.)
            } else if held {
                area
            } else {
                list.bind(
                    area,
                    &id,
                    row.shown.spoken(),
                    Choice::OpenNotes,
                    ControlState::button().help(change),
                )
            };
            row.draw(area, notes_fix(list, view), list.accessibility)
        };
        let rows = [
            open(Section::Audio, &summary.audio),
            open(Section::Speech, &summary.speech),
            open(Section::Answers, &summary.answers),
            notes,
        ];
        let body = div()
            .children(failure.as_ref().map(|failure| failure.body(list, view)))
            // What the last meeting left stays until it is dismissed or the
            // next one starts. It lives in panel memory only, so a fresh
            // launch never shows it.
            .children(receipt.map(|receipt| page::stack().pb(px(space::L)).child(receipt)))
            .children(nothing_kept)
            .child(row_list(&summary, rows, list.accessibility));
        page.child(headline)
            .child(page::list("preparation-scroll", body))
            .child(start_footer(prep, view, list.accessibility))
    }

    /// One row's choices as a page of their own. They apply at once, so the
    /// way back is Done, and Start stays where it was.
    fn section(&self, page: Stateful<Div>, section: Section) -> Stateful<Div> {
        let list = self.list;
        let prep = list.prep;
        let (id, title, question) = self.names(section);
        let id = SharedString::from(id);
        let value = Choice::ToggleSection(section);
        let label = self.tr("Done", "Готово");
        let done = list.bind(
            done(id.clone(), label, list.inert(&value)),
            &id,
            disclosure_name(label, title),
            value,
            ControlState::disclosure(true),
        );
        let body = match section {
            Section::Audio => {
                let (heard, sides) = audio_choices(list);
                page::list_under("preparation-audio", None, heard, sides).into_any_element()
            }
            Section::Speech => page::list("preparation-speech", self.speech()).into_any_element(),
            Section::Answers => {
                page::list("preparation-answers", self.answers()).into_any_element()
            }
        };
        page.child(
            page::headline(question).marker(list.accessibility.map(|frame| {
                frame.marker(Target::WelcomeTitle, question.into(), Some(question.into()))
            })),
        )
        .child(body)
        .child(start_footer(prep, self.view, list.accessibility).lead(Some(done)))
    }

    fn speech(&self) -> Div {
        let list = self.list;
        let view = self.view;
        let language = self.language();
        let cloud = &view.cloud_speech;
        let body = div().gap(px(space::L));
        if let Some(saved) = &cloud.saved {
            let state = if cloud.invalid_saved_route() {
                Some(page::trouble(
                    Tone::Danger,
                    self.tr(
                        "The service refused the saved key. Open it to connect again.",
                        "Сервис отклонил сохранённый ключ. Откройте его, чтобы подключить заново.",
                    ),
                    None,
                ))
            } else if cloud.needs_reload() {
                Some(view.reload_line(
                    "setup-speech",
                    Tone::Warning,
                    view.reload_copy(language),
                    language,
                    list.accessibility,
                ))
            } else {
                None
            };
            let selected = kit::choice_row(
                theme(),
                "open-cloud-speech",
                Mark::Radio,
                true,
                list.inert(&Choice::CloudSpeech),
            )
            .child(page::row_text(
                cloud_title(language),
                Some(cloud_speech_ui::summary(saved, language).into()),
            ));
            let local = kit::choice_row(
                theme(),
                "use-local-speech",
                Mark::Radio,
                false,
                list.inert(&Choice::LocalSpeech),
            )
            .child(page::row_text(
                local_title(language),
                Some(
                    self.tr(
                        "The audio never leaves it, and it works offline",
                        "Звук никуда не уходит, интернет не нужен",
                    )
                    .into(),
                ),
            ));
            return body
                .child(page::explained(
                    page::sentence(self.tr(
                        "You approve sending the audio before each meeting.",
                        "Отправку звука вы подтверждаете перед каждой встречей.",
                    )),
                    page::choices()
                        .child(list.bind(
                            page::opens(selected),
                            &"open-cloud-speech".into(),
                            cloud_title(language).into(),
                            Choice::CloudSpeech,
                            ControlState::radio(true),
                        ))
                        .child(list.bind(
                            page::opens(local),
                            &"use-local-speech".into(),
                            local_title(language).into(),
                            Choice::LocalSpeech,
                            ControlState::radio(false),
                        )),
                    space::L,
                ))
                .children(state)
                .children(speech::speech_language(list, view));
        }
        body.child(page::explained(
            page::sentence(self.tr(
                "The audio stays on this Mac, and it works offline.",
                "Звук остаётся на этом Mac, интернет не нужен.",
            )),
            page::rows().child(speech::local_speech_options(list, view)),
            space::L,
        ))
        .children(speech::speech_language(list, view))
        // High contrast outlines every row instead.
        .when(!theme().contrast, |body| {
            body.child(page::hairline_over(2.75))
        })
        .child(page::rows().child(list.link(
            "open-cloud-speech",
            Some(Icon::Cloud),
            cloud_title(language),
            Some(cloud_detail(language).into()),
            cloud_title(language).into(),
            Choice::CloudSpeech,
        )))
    }

    fn answers(&self) -> Div {
        let list = self.list;
        let prep = list.prep;
        let view = self.view;
        let language = self.language();
        let connection = connection(view);
        let reload = view.answer_settings_require_reload();
        let denied = view.answer_access_denied();
        let mut body = div().gap(px(space::L));
        let mut line = None;
        body = if reload && !prep.transcription_only {
            body.child(view.reload_line(
                "setup-answers",
                Tone::Warning,
                view.reload_copy(language),
                language,
                list.accessibility,
            ))
        } else if denied && !prep.transcription_only {
            body.child(page::trouble(
                Tone::Danger,
                super::reconnect_guidance(language),
                None,
            ))
        } else {
            line = Some(page::sentence(sharing(connection.as_ref(), language)));
            body
        };
        let settled = connection.is_some();
        // The connection in use is changed where it is shown, and the list
        // under it offers only other ones.
        let used = saved_editor(&view.answer_route_selection()).filter(|_| settled);
        let rows = (settled || reload || denied || prep.transcription_only).then(|| {
            page::choices()
                .children(connection.map(|connection| {
                    let change = used.map(|editor| {
                        // The same words and look as in the guide.
                        let label = self.tr("Change connection", "Изменить подключение");
                        let id = SharedString::from("change-connection");
                        let value = Choice::Connect(editor);
                        let busy =
                            editor == AnswerSettingsEditor::Custom && view.custom_answers.busy();
                        let button = kit::button(id.clone(), label)
                            .role(Role::Quiet)
                            .size(Size::Small)
                            .trailing(Icon::ChevronRight)
                            .disabled(busy || list.inert(&value))
                            .build(theme());
                        if busy {
                            return button;
                        }
                        list.bind(button, &id, label.into(), value, ControlState::button())
                    });
                    list.changeable_row(
                        "setup-use-answers",
                        connection.model.clone(),
                        Some(connection.recipient().into()),
                        change,
                        Choice::TranscriptionOnly(false),
                    )
                }))
                .child(
                    list.row(
                        "setup-transcription-only",
                        self.tr("Transcription only", "Только расшифровка"),
                        Some(
                            self.tr(
                                "No AI answers or screen questions in this meeting",
                                "Без ответов ИИ и вопросов по экрану на этой встрече",
                            )
                            .into(),
                        ),
                        Choice::TranscriptionOnly(true),
                    ),
                )
        });
        body = match (line, rows) {
            (Some(line), Some(rows)) => body.child(page::explained(line, rows, space::L)),
            (line, rows) => body.children(line).children(rows),
        };
        if prep.submitting {
            return body;
        }
        // The ways to connect wait behind one button once a choice is made.
        let shown = !settled || prep.more_connections;
        let opened = prep.show_connections.clone();
        let ways = page::stack()
            .gap(px(space::L))
            // Under the edge the press would seem to do nothing.
            .on_children_prepainted(move |rows, window, _| {
                if opened.take() {
                    page::show_here(rows, window);
                }
            });
        body.child(
            ways.when(settled, |ways| {
                ways.child(page::rows().child(list.disclosure(
                    "toggle-connections",
                    self.tr("Connect another AI", "Подключить другой ИИ"),
                    Choice::ToggleConnections,
                )))
            })
            .when(shown, |ways| {
                ways.child(
                    page::choices().children(
                        providers(language)
                            .into_iter()
                            .filter(|provider| {
                                Some(provider.editor) != used
                                    && (provider.editor != AnswerSettingsEditor::Custom
                                        || !view.custom_answers.busy())
                            })
                            .map(|provider| {
                                list.link(
                                    provider.id,
                                    Some(provider.glyph),
                                    provider.title,
                                    Some(provider.detail.into()),
                                    format!(
                                        "{} · {}",
                                        self.tr("AI connection", "Подключение ИИ"),
                                        provider.title
                                    ),
                                    Choice::Connect(provider.editor),
                                )
                            }),
                    ),
                )
            }),
        )
    }
}

pub(super) fn audio_question(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Who should Freely hear?",
        "Кого должен слышать Freely?",
    )
}

pub(super) fn speech_question(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Where should speech become text?",
        "Где превращать речь в текст?",
    )
}

pub(super) fn answers_question(language: MeetingLanguage) -> &'static str {
    text(language, "Want AI answers?", "Нужны ответы ИИ?")
}

pub(super) fn local_title(language: MeetingLanguage) -> &'static str {
    text(language, "On this Mac", "На этом Mac")
}

pub(super) fn cloud_title(language: MeetingLanguage) -> &'static str {
    text(language, "In the cloud", "В облаке")
}

/// What choosing a service means, in the same words wherever it is offered.
pub(super) fn cloud_detail(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "A service you choose receives the audio, usually for a fee. You approve every meeting.",
        "Звук получает выбранный вами сервис, обычно платно. Каждую встречу вы подтверждаете отдельно.",
    )
}

/// The same for a key, which is always billed.
pub(crate) fn sharing_by_key(provider: &str, language: MeetingLanguage) -> String {
    match language {
        MeetingLanguage::English => format!(
            "{provider} gets the parts of the call an answer needs and bills them as API use."
        ),
        MeetingLanguage::Russian => format!(
            "{provider} получает части разговора, нужные для ответа, и берёт за это плату как за API."
        ),
    }
}

/// Who receives the call's text when AI answers are on.
pub(crate) fn sharing(connection: Option<&Connection>, language: MeetingLanguage) -> String {
    match (connection, language) {
        (Some(connection), MeetingLanguage::English) if connection.on_this_mac => {
            "The model runs on this Mac. The call stays here.".into()
        }
        (Some(connection), MeetingLanguage::Russian) if connection.on_this_mac => {
            "Модель на этом Mac. Разговор остаётся здесь.".into()
        }
        (Some(connection), _) if connection.by_key => sharing_by_key(&connection.provider, language),
        (Some(connection), MeetingLanguage::English) => format!(
            "{} gets the parts of the call an answer needs, and may charge for it.",
            connection.provider
        ),
        (Some(connection), MeetingLanguage::Russian) => format!(
            "{} получает части разговора, нужные для ответа, и может брать за это плату.",
            connection.provider
        ),
        (None, MeetingLanguage::English) => {
            "Your AI gets the parts of the call an answer needs, and may charge for it. Local AI keeps them on this Mac.".into()
        }
        (None, MeetingLanguage::Russian) => {
            "ИИ получает части разговора, нужные для ответа, и может брать за это плату. С локальным ИИ они остаются на этом Mac.".into()
        }
    }
}

/// One way to connect AI, in the order both the guide and Prepare list it.
pub(crate) struct Provider {
    pub(crate) editor: AnswerSettingsEditor,
    /// The guide's target and Prepare's identifier.
    pub(super) target: Target,
    id: &'static str,
    /// Tells the ways apart before a word is read.
    pub(crate) glyph: Icon,
    pub(crate) title: &'static str,
    /// What it costs and where the text goes.
    pub(crate) detail: &'static str,
}

pub(crate) fn providers(language: MeetingLanguage) -> [Provider; 5] {
    let tr = |english, russian| text(language, english, russian);
    [
        Provider {
            editor: AnswerSettingsEditor::ChatGpt,
            target: Target::WelcomeChatGpt,
            id: "open-chatgpt-settings",
            glyph: Icon::Cloud,
            title: tr("ChatGPT plan", "План ChatGPT"),
            detail: tr(
                "Easiest with a subscription · text goes to OpenAI",
                "Проще всего, если есть подписка · текст получает OpenAI",
            ),
        },
        Provider {
            editor: AnswerSettingsEditor::Api,
            target: Target::WelcomeApiKey,
            id: "open-api-answers",
            glyph: Icon::Key,
            title: tr("API key", "Ключ API"),
            detail: tr(
                "OpenAI, Gemini, Mistral and others · needs a paid key",
                "OpenAI, Gemini, Mistral и другие · нужен платный ключ",
            ),
        },
        Provider {
            editor: AnswerSettingsEditor::GrokBuild,
            target: Target::WelcomeGrokBuild,
            id: "open-grok-build-settings",
            glyph: Icon::Cloud,
            title: "Grok Build",
            detail: tr(
                "Needs the Grok Build app · text goes to xAI",
                "Нужно приложение Grok Build · текст получает xAI",
            ),
        },
        Provider {
            editor: AnswerSettingsEditor::Local,
            target: Target::WelcomeLocalAi,
            id: "open-local-answers",
            glyph: Icon::Screen,
            title: tr("Local AI", "Локальный ИИ"),
            detail: tr(
                "Needs Ollama, LM Studio or llama-server · text stays here",
                "Нужны Ollama, LM Studio или llama-server · текст остаётся здесь",
            ),
        },
        Provider {
            editor: AnswerSettingsEditor::Custom,
            target: Target::WelcomeCustomServer,
            id: "open-custom-answer",
            glyph: Icon::Server,
            title: tr("Custom server", "Свой сервер"),
            detail: tr(
                "Any OpenAI-compatible server · text goes to its address",
                "Любой OpenAI-совместимый сервер · текст получает его адрес",
            ),
        },
    ]
}

/// One line that says what will be heard, and the two sides of the call.
pub(super) fn audio_choices(list: &ChoiceList<'_>) -> (Div, Sides) {
    let heard = super::guide::audio_guidance(list.prep);
    let line = page::sentence(heard.clone())
        .relative()
        .when_some(list.accessibility, |line, frame| {
            line.child(frame.marker(Target::WelcomeData, heard.clone(), Some(heard)))
        });
    (line, list.audio_options())
}

/// Why Start is unavailable, or the promise while it is not pressed.
pub(crate) fn start_status(prep: &Preparation, view: &PanelView) -> &'static str {
    let tr = |en, ru| text(prep.choices.interface_language, en, ru);
    if prep.submitting {
        tr("Starting…", "Запуск…")
    } else if view.settings_hold_setup() {
        // Settings holds every choice on this page until it closes.
        tr(
            "Close Settings to start the meeting",
            "Закройте настройки, чтобы начать встречу",
        )
    } else if !prep.selected_audio_available() {
        audio_reason(prep)
    } else if !view.speech_ready_for_start(prep) {
        speech_reason(prep, view)
    } else if !view.answers_ready_for_start(prep) {
        tr(
            "Review AI or choose transcription only",
            "Проверьте ИИ или выберите только расшифровку",
        )
    } else if view.meeting_context.requires_reload() {
        tr("Refresh settings first", "Сначала обновите настройки")
    } else if view.meeting_context.blocks_start() {
        tr("Saving…", "Сохраняем…")
    } else if !view.can_request_start() {
        tr("Review settings", "Проверьте настройки")
    } else {
        start_promise(prep.choices.interface_language)
    }
}

pub(crate) fn start_promise(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Nothing is heard until you start.",
        "До начала встречи Freely ничего не слышит.",
    )
}

/// The water under Prepare: the promise or the reason, then Start.
pub(super) fn start_footer(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&AccessibilityFrame>,
) -> Water {
    let status = start_status(prep, view);
    let marker = accessibility.map(|frame| {
        frame.marker(
            Target::PreparationStatus,
            status.into(),
            Some(status.into()),
        )
    });
    let water = Water::default();
    let water = if view.can_request_start() || prep.submitting {
        water.promise(status, marker)
    } else {
        water.reason(status, marker)
    };
    water
        .other(show_settings_button(prep, view, accessibility))
        .primary(Some(start_button(prep, view, accessibility)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_named_only_when_it_is_not_this_mac() {
        assert!(is_loopback(Some("localhost")));
        assert!(is_loopback(Some("127.0.0.1")));
        assert!(is_loopback(Some("[::1]")));
        assert!(!is_loopback(Some("192.168.1.20")));
        assert!(!is_loopback(Some("studio.local")));
        assert!(!is_loopback(None));
        let model = |address: &str, on_this_mac| {
            Connection {
                model: "preview-model".into(),
                provider: "LM Studio".into(),
                address: Some(address.into()),
                by_key: false,
                on_this_mac,
            }
            .value()
        };
        assert_eq!(
            model("http://127.0.0.1:1234", true),
            "preview-model · LM Studio"
        );
        assert_eq!(
            model("http://192.168.1.20:1234", false),
            "preview-model · LM Studio · 192.168.1.20:1234"
        );
    }

    #[test]
    fn a_key_is_always_billed_and_other_services_may_charge() {
        let to = |by_key| {
            let connection = Connection {
                model: "preview-model".into(),
                provider: "OpenAI".into(),
                address: None,
                by_key,
                on_this_mac: false,
            };
            sharing(Some(&connection), MeetingLanguage::English)
        };
        assert!(to(true).ends_with("bills them as API use."));
        assert!(to(false).ends_with("may charge for it."));
    }
}
