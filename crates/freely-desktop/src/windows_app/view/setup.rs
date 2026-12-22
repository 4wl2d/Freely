//! Prepare, the page for returning people: one glance and one button. Four
//! rows say what the next meeting uses, and a problem speaks inside its own
//! row with its fix. A row opens its choices as a page of their own; those
//! are in `pages`.
mod keyboard;
mod pages;
pub(in crate::windows_app) mod parts;

use super::answers::selected_answer;
use super::audio::{
    missing_app, missing_microphone, model_name, search_failure, size_label, transfer_label,
};
use super::controls;
use super::feedback;
use super::languages::whisper_language_name;
use super::page::{self, Adaptive, RowState, Screen, SummaryRow};
use super::speech::saved_summary;
use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::preparation::Part;
use crate::windows_app::session::model_bytes;
use crate::windows_app::{
    can_choose_whisper_language, Desktop, MeetingFile, ModelState, SetupWindow, Step,
};
use freely_desktop::cloud_speech::chunked_speech_details;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::theme::{space, Tone};
use freely_storage::{CloudSpeechProvider, CloudSpeechSettings, SystemAudioScope};
use gpui::{div, prelude::*, px, Context, Div, Stateful};
use parts::{Kind, Next, Press, Ui};
use std::sync::atomic::Ordering;

/// Something that keeps Start meeting unavailable, in the order a person
/// would fix it. The page shows the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Requirement {
    PreviousMeeting,
    Sources,
    /// A chosen source is not there.
    MissingSource,
    SpeechModel(ModelProgress),
    SpeechConnection,
    ReconnectAnswers,
    Notes,
}

/// Where the selected local speech model stands while it is not ready.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ModelProgress {
    #[default]
    Missing,
    /// Chosen in Settings, and nobody looked at its files since.
    Unchecked,
    Checking,
    Downloading,
    Stopping,
    /// This version of Freely cannot run it.
    Unusable,
}

impl ModelProgress {
    pub(super) fn of(desktop: &Desktop) -> Self {
        let model = &desktop.local_model;
        if model.selection != desktop.settings.local_speech {
            return Self::Unchecked;
        }
        match model.state {
            ModelState::Checking => Self::Checking,
            ModelState::Downloading => {
                let stopping = model
                    .cancel
                    .as_ref()
                    .is_some_and(|cancel| cancel.load(Ordering::Acquire));
                if stopping {
                    Self::Stopping
                } else {
                    Self::Downloading
                }
            }
            ModelState::WhisperUnlinked => Self::Unusable,
            _ => Self::Missing,
        }
    }
}

/// The facts `Desktop::can_start` and the Start accessibility scope check.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct StartFacts {
    pub(super) stopping: bool,
    pub(super) source_enabled: bool,
    pub(super) source_missing: bool,
    pub(super) cloud_speech: bool,
    pub(super) speech_ready: bool,
    pub(super) model_progress: ModelProgress,
    pub(super) answers_rejected: bool,
    pub(super) transcription_only: bool,
    pub(super) notes_committed: bool,
}

impl StartFacts {
    fn new(desktop: &Desktop, view: &SetupWindow, cx: &Context<SetupWindow>) -> Self {
        Self {
            stopping: desktop.stopping,
            source_enabled: desktop.settings.preferences.audio.microphone_enabled
                || desktop.settings.preferences.audio.system_audio_enabled,
            source_missing: desktop.sources.lack(&desktop.settings.preferences.audio),
            cloud_speech: desktop.settings.cloud_speech.is_some(),
            speech_ready: desktop.speech_ready(),
            model_progress: ModelProgress::of(desktop),
            answers_rejected: desktop.answers_rejected(),
            transcription_only: view.transcription_only,
            notes_committed: view.notes_committed(cx),
        }
    }
}

fn requirements(facts: StartFacts) -> impl Iterator<Item = Requirement> {
    [
        (facts.stopping, Requirement::PreviousMeeting),
        (!facts.source_enabled, Requirement::Sources),
        (facts.source_missing, Requirement::MissingSource),
        (
            !facts.speech_ready && !facts.cloud_speech,
            Requirement::SpeechModel(facts.model_progress),
        ),
        (
            !facts.speech_ready && facts.cloud_speech,
            Requirement::SpeechConnection,
        ),
        (
            facts.answers_rejected && !facts.transcription_only,
            Requirement::ReconnectAnswers,
        ),
        (!facts.notes_committed, Requirement::Notes),
    ]
    .into_iter()
    .filter_map(|(unmet, requirement)| unmet.then_some(requirement))
}

impl Requirement {
    pub(super) fn copy(self, style: Style) -> &'static str {
        match self {
            Self::PreviousMeeting => style.t(
                "The previous meeting is still ending",
                "Предыдущая встреча ещё завершается",
            ),
            Self::Sources => no_source(style),
            Self::MissingSource => missing_source(style),
            Self::SpeechModel(ModelProgress::Missing) => style.t(
                "Download the speech model first",
                "Сначала загрузите модель речи",
            ),
            Self::SpeechModel(ModelProgress::Unchecked) => style.t(
                "Check the speech model first",
                "Сначала проверьте модель речи",
            ),
            Self::SpeechModel(ModelProgress::Checking) => checking_model(style),
            Self::SpeechModel(ModelProgress::Downloading) => style.t(
                "Available after the download",
                "Станет доступно после загрузки",
            ),
            Self::SpeechModel(ModelProgress::Stopping) => stopping_download(style),
            Self::SpeechModel(ModelProgress::Unusable) => style.t(
                "Choose another speech model first",
                "Сначала выберите другую модель речи",
            ),
            Self::SpeechConnection => style.t(
                "Reconnect the speech service first",
                "Сначала заново подключите сервис расшифровки",
            ),
            Self::ReconnectAnswers => style.t(
                "Review AI or choose transcription only",
                "Проверьте ИИ или выберите только расшифровку",
            ),
            Self::Notes => style.t(
                "Finish the text in Meeting notes first",
                "Сначала завершите ввод в заметках встречи",
            ),
        }
    }
}

pub(super) fn no_source(style: Style) -> &'static str {
    style.t(
        "Choose a microphone or meeting audio",
        "Выберите микрофон или звук встречи",
    )
}

pub(super) fn missing_source(style: Style) -> &'static str {
    style.t(
        "Refresh the list or change the source",
        "Обновите или смените источник",
    )
}

fn checking_model(style: Style) -> &'static str {
    style.t("Checking the speech model…", "Проверяем модель речи…")
}

fn stopping_download(style: Style) -> &'static str {
    style.t("Stopping the download…", "Останавливаем загрузку…")
}

/// Why Start meeting waits, as the one reason that helps most, or None when
/// it can start.
pub(super) fn start_reason(
    desktop: &Desktop,
    view: &SetupWindow,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<&'static str> {
    if view.ready_to_start(cx) {
        return None;
    }
    let first = requirements(StartFacts::new(desktop, view, cx)).next();
    Some(first.map_or_else(
        || style.t("Review settings", "Проверьте настройки"),
        |requirement| requirement.copy(style),
    ))
}

/// Puts Start meeting into the water, with `reason` when it cannot start and
/// the promise that Freely hears nothing yet when it can. Start stays
/// visible either way; UI Automation reports it through the same scope.
pub(super) fn with_start(
    screen: Screen,
    reason: Option<&'static str>,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    // A page before this one had its own button here, so Start takes only the
    // first press of a double click.
    let start = Next {
        id: "start",
        label: style.t("Start meeting", "Начать встречу"),
        press: Press::from(AccessibilityTarget::StartMeeting).held(reason.is_some()),
    };
    let screen = match reason {
        Some(reason) => screen.reason(
            reason,
            frame.map(|frame| {
                frame.marker(AccessibilityTarget::StartRequirements, reason.into(), None)
            }),
        ),
        None => {
            let promise = style.t(
                "Nothing is heard until you start.",
                "До начала встречи Freely ничего не слышит.",
            );
            let marker = frame.map(|frame| frame.choice_marker(promise.to_owned(), None));
            screen.promise(promise, marker)
        }
    };
    Ui { style, frame, cx }.primary(screen, start).keycap()
}

/// The start that failed as the page's headline, with a way to put it away.
/// What to do about it opens the page.
pub(super) fn failed_start(
    screen: impl FnOnce(&'static str, Div) -> Screen,
    error: &str,
    body: Div,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let failure = feedback::describe(error, style.russian());
    let headline = style.t("Couldn't start the meeting", "Не удалось начать встречу");
    let spoken = format!("{headline}. {}", failure.label());
    let marker = frame.map(|frame| frame.marker(AccessibilityTarget::WindowFeedback, spoken, None));
    let why = page::stack()
        .gap(px(space::XS))
        .pb(px(space::L))
        .child(page::sentence(failure.title))
        .children(failure.detail.map(page::sentence));
    screen(headline, page::stack().child(why).child(body))
        .named(marker)
        .trouble(Some(dismiss_failure(frame, style, cx)))
}

/// The four decisions a meeting needs, in the words of the Mac.
pub(super) struct Summary {
    pub(super) audio: SummaryRow,
    pub(super) speech: SummaryRow,
    pub(super) answers: SummaryRow,
    pub(super) notes: SummaryRow,
}

impl Summary {
    pub(super) fn new(
        desktop: &Desktop,
        view: &SetupWindow,
        style: Style,
        cx: &Context<SetupWindow>,
    ) -> Self {
        Self {
            audio: audio_row(desktop, style),
            speech: speech_row(desktop, style),
            answers: answers_row(desktop, view.transcription_only, style),
            notes: notes_row(desktop, view, style, cx),
        }
    }

    /// A row needs the person, or a download has to finish first.
    pub(super) fn unfinished(&self) -> bool {
        [&self.audio, &self.speech, &self.answers, &self.notes]
            .iter()
            .any(|row| row.unfinished())
    }
}

fn audio_row(desktop: &Desktop, style: Style) -> SummaryRow {
    let audio = &desktop.settings.preferences.audio;
    let sources = &desktop.sources;
    let microphone =
        audio
            .microphone_enabled
            .then(|| match audio.microphone_device_uid.as_deref() {
                None => Some(style.t("Default microphone", "Микрофон по умолчанию")),
                Some(id) => sources.microphone_name(id),
            });
    let computer = audio
        .system_audio_enabled
        .then(|| match audio.system_scope {
            SystemAudioScope::AllSystemAudio => {
                Some(style.t("All system audio", "Весь системный звук"))
            }
            SystemAudioScope::Application => audio
                .application_bundle_id
                .as_deref()
                .and_then(|id| sources.application_name(id)),
        });
    let unknown = microphone == Some(None) || computer == Some(None);
    let trouble = |words: String| RowState::Trouble(Tone::Warning, words);
    let state = if microphone.is_none() && computer.is_none() {
        trouble(no_source(style).into())
    } else if unknown && sources.busy {
        let words = style.t("Looking for sources…", "Ищем источники звука…");
        RowState::Working(words.into(), None)
    } else if let Some(failure) = search_failure(desktop, style) {
        trouble(failure.title.to_string())
    } else if let Some(words) = missing_microphone(desktop, style) {
        trouble(words.into())
    } else if let Some(words) = missing_app(desktop, style) {
        trouble(words)
    } else {
        RowState::Fine
    };
    let mut hint = None;
    let value = match (microphone.flatten(), computer.flatten()) {
        (Some(microphone), Some(computer)) => format!("{microphone} · {computer}"),
        // One side only is a choice, but one worth seeing before the call.
        (Some(microphone), None) => {
            hint = (state == RowState::Fine).then(|| microphone.to_owned());
            style
                .t(
                    "Only you. The others won't be written down.",
                    "Только вы. Собеседники в расшифровку не попадут.",
                )
                .to_owned()
        }
        (None, Some(computer)) => {
            format!(
                "{computer} · {}",
                style.t("microphone off", "микрофон выключен")
            )
        }
        (None, None) => String::new(),
    };
    SummaryRow {
        glyph: Icon::Microphone,
        lit: false,
        title: Part::Audio.title(style.russian()),
        value,
        empty: false,
        hint,
        state,
    }
}

/// Only the microphone is chosen, so the others will not be written down.
fn hears_only_you(desktop: &Desktop) -> bool {
    let audio = &desktop.settings.preferences.audio;
    audio.microphone_enabled && !audio.system_audio_enabled
}

/// The service that hears the call: its name, or the address of a
/// compatible server.
fn cloud_name(saved: &CloudSpeechSettings) -> String {
    match (saved.provider, chunked_speech_details(saved)) {
        (CloudSpeechProvider::OpenAiCompatibleTranscription, Ok(details)) => details
            .origin
            .split_once("://")
            .map_or(details.origin.as_str(), |(_, address)| address)
            .to_owned(),
        _ => saved.provider.label().to_owned(),
    }
}

fn speech_row(desktop: &Desktop, style: Style) -> SummaryRow {
    let settings = &desktop.settings;
    let name = model_name(desktop, true);
    let (mut value, hint) = match &settings.cloud_speech {
        Some(saved) => (
            format!("{} {}", style.t("Cloud:", "Облако:"), cloud_name(saved)),
            Some(saved_summary(saved, style)),
        ),
        None => {
            let here = style.t("On this PC", "На этом компьютере");
            (format!("{here} · {name}"), None)
        }
    };
    // What has to be told the language says which one it listens for.
    if can_choose_whisper_language(settings) {
        let language = whisper_language_name(&settings.preferences.audio.speech_language, style);
        value = match style.russian() {
            // Russian keeps the language lowercase inside a sentence.
            true => format!("{value} · {}", language.to_lowercase()),
            false => format!("{value} · {language}"),
        };
    }
    SummaryRow {
        glyph: Icon::Waveform,
        lit: false,
        title: Part::Transcription.title(style.russian()),
        value,
        empty: false,
        hint,
        state: speech_state(desktop, &name, style),
    }
}

/// What keeps speech from starting.
fn speech_state(desktop: &Desktop, name: &str, style: Style) -> RowState {
    if desktop.speech_ready() {
        return RowState::Fine;
    }
    let russian = style.russian();
    let trouble = |tone, words: String| RowState::Trouble(tone, words);
    if let Some(saved) = &desktop.settings.cloud_speech {
        let service = cloud_name(saved);
        return trouble(
            Tone::Danger,
            match russian {
                true => format!("Сервис {service} отклонил доступ"),
                false => format!("{service} refused the saved key"),
            },
        );
    }
    let model = &desktop.local_model;
    let (current, total) = model.installation.as_deref().map_or((0, 0), model_bytes);
    match ModelProgress::of(desktop) {
        ModelProgress::Unchecked => trouble(
            Tone::Warning,
            match russian {
                true => format!("{name} ещё не проверена"),
                false => format!("{name} hasn't been checked yet"),
            },
        ),
        ModelProgress::Checking => RowState::Working(checking_model(style).into(), None),
        ModelProgress::Stopping => RowState::Working(stopping_download(style).into(), None),
        ModelProgress::Downloading => {
            let words = style.t("Downloading", "Загрузка");
            if total == 0 {
                return RowState::Working(format!("{words}…"), None);
            }
            let share = current as f32 / total as f32;
            let done = transfer_label(current, total, style);
            RowState::Working(format!("{words} · {done}"), Some(share))
        }
        ModelProgress::Unusable => trouble(
            Tone::Danger,
            match russian {
                true => format!("{name} не работает в этой версии"),
                false => format!("{name} can't run in this version"),
            },
        ),
        ModelProgress::Missing => {
            if let ModelState::Failed(error) = &model.state {
                let words = feedback::describe(error, russian).title;
                return trouble(Tone::Danger, words.to_string());
            }
            let size = match total {
                0 => String::new(),
                total => format!(" · {}", size_label(total, style)),
            };
            // The first download is a fact, not a warning.
            trouble(
                Tone::Neutral,
                match (current > 0, russian) {
                    (true, true) => format!("{name} загружена не полностью"),
                    (true, false) => format!("{name} is only partly downloaded"),
                    (false, true) => format!("{name} ещё не загружена{size}"),
                    (false, false) => format!("{name} isn't downloaded yet{size}"),
                },
            )
        }
    }
}

/// The saved AI: which model answers and who receives the text.
pub(super) fn answer_model(desktop: &Desktop, style: Style) -> Option<(String, String)> {
    let settings = &desktop.settings;
    let named = |model: &str, provider: &str| Some((model.to_owned(), provider.to_owned()));
    if let Some(saved) = &settings.chatgpt_answer {
        return named(&saved.model_slug, style.t("ChatGPT plan", "План ChatGPT"));
    }
    if let Some(saved) = &settings.grok_build_answer {
        return named(&saved.model, "Grok Build");
    }
    if let Some(saved) = &settings.custom_answer {
        return named(&saved.model, style.t("Custom server", "Свой сервер"));
    }
    if let Some(saved) = &settings.api_answer {
        return named(&saved.model, saved.provider.label());
    }
    let saved = settings.local_answer.as_ref()?;
    named(
        &saved.model,
        super::answers::local_profile_name(saved.profile),
    )
}

fn answers_row(desktop: &Desktop, transcription_only: bool, style: Style) -> SummaryRow {
    let model = answer_model(desktop, style);
    let on = model.as_ref().filter(|_| !transcription_only);
    // A meeting without AI answers is a normal choice, said plainly.
    let value = match &on {
        Some((model, provider)) => format!("{model} · {provider}"),
        None if model.is_some() => style
            .t("Off · transcription only", "Выкл. · только расшифровка")
            .to_owned(),
        None => style
            .t(
                "Not connected · transcription only",
                "Не подключены · только расшифровка",
            )
            .to_owned(),
    };
    let state = match &on {
        Some((_, provider)) if desktop.answers_rejected() => RowState::Trouble(
            Tone::Danger,
            match style.russian() {
                true => format!("{provider}: доступ отклонён"),
                false => format!("{provider} refused access"),
            },
        ),
        _ => RowState::Fine,
    };
    SummaryRow {
        glyph: Icon::Hint,
        lit: on.is_some() && state == RowState::Fine,
        title: Part::Answers.title(style.russian()),
        value,
        empty: on.is_none(),
        hint: on
            .filter(|_| state == RowState::Fine)
            .and_then(|_| selected_answer(desktop, style)),
        state,
    }
}

fn notes_row(
    desktop: &Desktop,
    view: &SetupWindow,
    style: Style,
    cx: &Context<SetupWindow>,
) -> SummaryRow {
    let added = view
        .meeting_context_draft
        .as_ref()
        .is_some_and(|draft| !draft.is_empty(cx));
    let answers = desktop.settings.has_answer_provider() && !view.transcription_only;
    let value = match (added, answers) {
        (false, true) => style.t("None", "Нет"),
        // Notes reach only the AI, so without it they wait.
        (false, false) => style.t(
            "None · only AI answers use them",
            "Нет · нужны только для ответов ИИ",
        ),
        (true, false) => style.t(
            "Added · not used without AI answers",
            "Добавлены · без ответов ИИ не используются",
        ),
        (true, true) => style.t("Added for this meeting", "Добавлены для этой встречи"),
    };
    SummaryRow {
        glyph: Icon::Document,
        lit: false,
        title: Part::Notes.title(style.russian()),
        value: value.into(),
        empty: !added,
        hint: None,
        state: if view.notes_committed(cx) {
            RowState::Fine
        } else {
            RowState::Trouble(Tone::Warning, Requirement::Notes.copy(style).into())
        },
    }
}

/// The page or, while one is open, the choices behind a row.
pub(super) fn render_setup(
    desktop: &Desktop,
    view: &SetupWindow,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let screen = match view.prepare_part {
        Some(part) => pages::render(part, desktop, view, frame, style, cx),
        None => overview(desktop, view, frame, style, cx),
    };
    let reason = start_reason(desktop, view, style, cx);
    with_start(screen, reason, frame, style, cx)
}

fn overview(
    desktop: &Desktop,
    view: &SetupWindow,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui { style, frame, cx };
    let summary = Summary::new(desktop, view, style, cx);
    let failed = desktop.start_failure();
    let unsaved = (desktop.ended_unsaved && failed.is_none()).then(|| {
        let copy = style.t(
            "The meeting has ended. Nothing was saved.",
            "Встреча завершена. Ничего не сохранено.",
        );
        controls::readable(frame, page::sentence(copy).pb(px(space::M)), copy.into())
    });
    let body = page::stack()
        .children(receipt(desktop, frame, style, cx))
        .children(unsaved)
        .child(rows(&summary, desktop, false, ui));
    let id = "preparation";
    let Some(error) = failed else {
        let headline = if summary.unfinished() {
            style.t("Almost ready", "Почти готово")
        } else {
            style.t("Ready when you are", "Можно начинать")
        };
        let marker = frame.map(|frame| frame.choice_marker(headline.to_owned(), None));
        return Screen::new(id, headline, body)
            .named(marker)
            .held(failure(None, desktop, frame, style, cx));
    };
    let screen = |headline, body| Screen::new(id, headline, body);
    failed_start(screen, error, body, frame, style, cx)
}

/// The four rows, one decision each. On Prepare a row opens its page. On the
/// last page of the guide it goes back to its step, and the step leads back.
pub(super) fn rows(summary: &Summary, desktop: &Desktop, guided: bool, ui: Ui<'_>) -> Div {
    page::row_list(
        [
            (Part::Audio, &summary.audio),
            (Part::Transcription, &summary.speech),
            (Part::Answers, &summary.answers),
            (Part::Notes, &summary.notes),
        ]
        .map(|(part, row)| summary_row(part, row, desktop, guided, ui)),
    )
}

/// One decision: what it is, its value or its problem, and the control that
/// settles the problem without leaving the page.
fn summary_row(
    part: Part,
    row: &SummaryRow,
    desktop: &Desktop,
    guided: bool,
    ui: Ui<'_>,
) -> Adaptive {
    let review = |step| Press::from(AudioChoice::Review(step));
    let (id, press): (_, Press) = match (part, guided) {
        (Part::Audio, false) => ("change-audio", AccessibilityTarget::ChangeAudio.into()),
        (Part::Audio, true) => ("review-audio", review(Step::Audio)),
        (Part::Transcription, false) => (
            "change-transcription",
            AccessibilityTarget::ChangeTranscription.into(),
        ),
        (Part::Transcription, true) => ("review-transcription", review(Step::Speech)),
        (Part::Answers, false) => ("change-answers", AccessibilityTarget::ChangeAnswers.into()),
        (Part::Answers, true) => ("review-answers", review(Step::Answers)),
        (Part::Notes, false) => ("change-notes", AccessibilityTarget::ChangeNotes.into()),
        (Part::Notes, true) => ("review-notes", AudioChoice::ReviewNotes.into()),
    };
    let area = page::row_area(id, press.is_held());
    let area = ui.wire(area, row.spoken(), Kind::Button, press);
    // Progress and problems are announced when they appear.
    let status = match part {
        Part::Transcription => Some(AccessibilityTarget::ModelStatus),
        Part::Answers => Some(AccessibilityTarget::AnswerModeStatus),
        Part::Audio | Part::Notes => None,
    };
    let marker = status.and_then(|status| match &row.state {
        RowState::Fine => None,
        RowState::Working(words, _) | RowState::Trouble(_, words) => ui.announces(status, words),
    });
    row.draw(
        area,
        marker.map(IntoElement::into_any_element),
        fix(part, row, desktop, guided, ui).map(IntoElement::into_any_element),
    )
}

/// The control that settles what a row says is wrong.
fn fix(
    part: Part,
    row: &SummaryRow,
    desktop: &Desktop,
    guided: bool,
    ui: Ui<'_>,
) -> Option<Stateful<Div>> {
    let button = |id, label, glyph, press: Press| {
        // The row under it must not open as well.
        Some(
            ui.button(id, label, Role::Secondary, glyph, press)
                .occlude(),
        )
    };
    if row.state == RowState::Fine {
        // On the first run nobody knows yet that the row leads to the apps.
        return (part == Part::Audio && guided && hears_only_you(desktop))
            .then(|| {
                button(
                    "choose-call-app",
                    ui.tr("Choose the call's app", "Выбрать приложение звонка"),
                    Some(Icon::Others),
                    AudioChoice::Review(Step::Audio).into(),
                )
            })
            .flatten();
    }
    let problem = matches!(row.state, RowState::Trouble(..));
    match part {
        Part::Audio => {
            let audio = &desktop.settings.preferences.audio;
            let chosen = audio.microphone_enabled || audio.system_audio_enabled;
            if !problem || !chosen {
                return None;
            }
            button(
                "refresh-sources",
                ui.tr("Refresh", "Обновить"),
                Some(Icon::Refresh),
                AccessibilityTarget::GuideRefresh.into(),
            )
        }
        Part::Transcription if desktop.settings.cloud_speech.is_some() => button(
            "reconnect-cloud-speech",
            ui.tr("Reconnect", "Подключить заново"),
            None,
            AudioChoice::SpeechSettings.into(),
        ),
        Part::Transcription => {
            let model = &desktop.local_model;
            let installable = model.installation.is_some();
            match ModelProgress::of(desktop) {
                ModelProgress::Unchecked => button(
                    "verify-new-local-model",
                    ui.tr("Check", "Проверить"),
                    None,
                    AccessibilityTarget::VerifyModel.into(),
                ),
                ModelProgress::Downloading => button(
                    "cancel-download",
                    ui.tr("Cancel", "Отмена"),
                    None,
                    AccessibilityTarget::CancelModel.into(),
                ),
                ModelProgress::Missing if !installable => None,
                ModelProgress::Missing if matches!(model.state, ModelState::Failed(_)) => button(
                    "retry-download",
                    ui.tr("Try again", "Повторить"),
                    Some(Icon::Retry),
                    AccessibilityTarget::RetryModel.into(),
                ),
                ModelProgress::Missing => button(
                    "download",
                    ui.tr("Download", "Загрузить"),
                    Some(Icon::Download),
                    AccessibilityTarget::DownloadModel.into(),
                ),
                ModelProgress::Checking | ModelProgress::Stopping | ModelProgress::Unusable => None,
            }
        }
        Part::Answers => button(
            "answers-transcription-only",
            ui.tr("Transcription only", "Только расшифровка"),
            None,
            AccessibilityTarget::UseTranscriptionOnly.into(),
        ),
        Part::Notes => None,
    }
}

/// Puts the failure on screen away.
fn dismiss_failure(
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Stateful<Div> {
    controls::tool_button(
        style,
        cx,
        frame,
        AccessibilityTarget::DismissFailure,
        "dismiss-failure",
        Icon::Close,
        style.t("Dismiss", "Закрыть"),
    )
}

/// A failure that is not about the start, on one line over the page: in line
/// with the four rows, or with the choices of a `part`.
fn failure(
    part: Option<Part>,
    desktop: &Desktop,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<Div> {
    let failure = feedback::describe(desktop.error.as_deref()?, style.russian());
    let label = failure.label();
    let dismiss = dismiss_failure(frame, style, cx);
    // A screen reader hears what failed before the way to dismiss it.
    let line = page::stack().relative().children(
        frame.map(|frame| frame.marker(AccessibilityTarget::WindowFeedback, label.clone(), None)),
    );
    Some(match part {
        None => line.child(page::over_rows(Tone::Danger, label, dismiss)),
        Some(_) => line.child(page::trouble(
            Tone::Danger,
            label,
            Some(dismiss.into_any_element()),
        )),
    })
}

/// Where the last meeting's file went, until it is dismissed or the next
/// meeting starts.
fn receipt(
    desktop: &Desktop,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<impl IntoElement> {
    let saved = desktop.last_saved.as_ref()?;
    let title = match saved.kind {
        MeetingFile::Transcript => style.t(
            "Meeting ended · Transcript saved",
            "Встреча завершена · Транскрипт сохранён",
        ),
        MeetingFile::TranscriptAndSummary => style.t(
            "Meeting ended · Transcript and summary saved",
            "Встреча завершена · Транскрипт и итоги сохранены",
        ),
        MeetingFile::Summary => style.t(
            "Meeting ended · Summary saved",
            "Встреча завершена · Итоги сохранены",
        ),
    };
    let path = saved.path.display().to_string();
    let label = format!("{title} · {path}");
    let reveal = style.t("Show in folder", "Показать в папке");
    let button = kit::button("reveal-last-saved", reveal)
        .role(Role::Quiet)
        .icon(Icon::Folder)
        .size(Size::Small);
    let tools = div()
        .flex()
        .items_center()
        .gap(px(space::XS))
        .child(controls::target_button(
            style,
            cx,
            frame,
            AccessibilityTarget::RevealLastSaved,
            reveal,
            button,
            true,
        ))
        .child(controls::tool_button(
            style,
            cx,
            frame,
            AccessibilityTarget::DismissLastSaved,
            "dismiss-last-saved",
            Icon::Close,
            style.t("Dismiss", "Закрыть"),
        ));
    // A failure, when shown, is the window feedback instead.
    let marker = frame.map(|frame| match desktop.error {
        None => frame
            .marker(AccessibilityTarget::WindowFeedback, label, None)
            .into_any_element(),
        Some(_) => frame.choice_marker(label, None).into_any_element(),
    });
    let line = page::stack()
        .id("last-saved")
        .relative()
        .tooltip(kit::tooltip(style.theme, path))
        .children(marker)
        .child(page::over_rows(Tone::Success, title, tools));
    Some(page::stack().pb(px(space::L)).child(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> StartFacts {
        StartFacts {
            source_enabled: true,
            speech_ready: true,
            notes_committed: true,
            ..StartFacts::default()
        }
    }

    fn unmet(facts: StartFacts) -> Vec<Requirement> {
        requirements(facts).collect()
    }

    #[test]
    fn a_ready_meeting_has_no_unmet_requirement() {
        assert!(unmet(ready()).is_empty());
        let rejected_but_opted_out = StartFacts {
            answers_rejected: true,
            transcription_only: true,
            ..ready()
        };
        assert!(unmet(rejected_but_opted_out).is_empty());
    }

    #[test]
    fn a_blocked_start_names_what_to_fix_first() {
        let blocked = StartFacts {
            stopping: true,
            answers_rejected: true,
            ..StartFacts::default()
        };
        assert_eq!(
            unmet(blocked),
            [
                Requirement::PreviousMeeting,
                Requirement::Sources,
                Requirement::SpeechModel(ModelProgress::Missing),
                Requirement::ReconnectAnswers,
                Requirement::Notes,
            ]
        );
        let cloud = StartFacts {
            cloud_speech: true,
            speech_ready: false,
            ..ready()
        };
        assert_eq!(unmet(cloud), [Requirement::SpeechConnection]);
        // One side of the call would be missing from the transcript.
        let gone = StartFacts {
            source_missing: true,
            ..ready()
        };
        assert_eq!(unmet(gone), [Requirement::MissingSource]);
    }

    #[test]
    fn a_model_that_is_not_ready_says_whether_to_wait_or_to_act() {
        let style = Style::for_tests(freely_storage::InterfaceLanguage::English);
        for (progress, copy) in [
            (ModelProgress::Missing, "Download the speech model first"),
            (ModelProgress::Unchecked, "Check the speech model first"),
            (ModelProgress::Checking, "Checking the speech model…"),
            (ModelProgress::Downloading, "Available after the download"),
            (ModelProgress::Stopping, "Stopping the download…"),
            (ModelProgress::Unusable, "Choose another speech model first"),
        ] {
            let facts = StartFacts {
                speech_ready: false,
                model_progress: progress,
                ..ready()
            };
            assert_eq!(unmet(facts), [Requirement::SpeechModel(progress)]);
            assert_eq!(Requirement::SpeechModel(progress).copy(style), copy);
        }
    }
}
