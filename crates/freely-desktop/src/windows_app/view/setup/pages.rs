//! The choices behind the rows of Prepare. They apply at once, so the way
//! back is Done, and Start meeting stays where it was.
use super::super::answers::choices;
use super::super::audio;
use super::super::controls::{self, Row};
use super::super::languages::speech_language;
use super::super::page::{self, Adaptive, Screen};
use super::super::speech::{cloud_offer, cloud_title, saved_places};
use super::super::Style;
use super::failure;
use super::parts::{Kind, Ui};
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::preparation::Part;
use crate::windows_app::{
    can_choose_whisper_language, context_settings, meeting_context, Desktop, SetupWindow,
};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role};
use freely_desktop::theme::space;
use gpui::{div, prelude::*, px, Context, Div};

pub(super) fn render(
    part: Part,
    desktop: &Desktop,
    view: &SetupWindow,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui { style, frame, cx };
    // Each page keeps its own place in its list.
    let (id, question, body) = match part {
        Part::Audio => (
            "preparation-audio",
            style.t("Who should Freely hear?", "Кого должен слышать Freely?"),
            audio::audio_page(desktop, None, ui),
        ),
        Part::Transcription => (
            "preparation-speech",
            style.t(
                "Where should speech become text?",
                "Где превращать речь в текст?",
            ),
            transcription(desktop, ui),
        ),
        Part::Answers => (
            "preparation-answers",
            style.t("Want AI answers?", "Нужны ответы ИИ?"),
            choices(desktop, view.transcription_only, frame, style, cx),
        ),
        Part::Notes => (
            "preparation-notes",
            style.t("What should Freely know?", "Что стоит знать Freely?"),
            notes(desktop, view, frame, style, cx),
        ),
    };
    let marker = frame.map(|frame| frame.choice_marker(question.to_owned(), None));
    // The list of sources reports its own failure as the window feedback.
    let failure = failure(
        Some(part),
        desktop,
        frame.filter(|_| part != Part::Audio || desktop.sources.error.is_none()),
        style,
        cx,
    );
    let screen = match part {
        Part::Answers => Screen::new(id, question, body).scroll(&desktop.more_connections.scroll),
        _ => Screen::new(id, question, body),
    };
    screen
        .named(marker)
        .held(failure)
        // The primary beside it is Start meeting, which the caller adds.
        .controls(done(ui), div())
}

/// The way back to the rows. What was chosen is saved already, so it has a
/// check mark; an arrow belongs to Back.
fn done(ui: Ui<'_>) -> Adaptive {
    let (id, label) = ("close-part", ui.tr("Done", "Готово"));
    let theme = ui.style.theme;
    let press = |button| ui.wire(button, label, Kind::Button, AccessibilityTarget::ClosePart);
    let words = kit::button(id, label)
        .role(Role::Quiet)
        .icon(Icon::Check)
        .build(theme)
        .ml(ui.outdent(9.));
    let mark = kit::icon_button(id, Icon::Check)
        .build(theme)
        .tooltip(kit::tooltip(theme, label));
    let (words, mark) = (press(words), press(mark));
    page::adaptive(move |room, _| div().child(if room.narrow() { mark } else { words }))
}

/// The models of this PC and the cloud as the other place, or the service in
/// use with this PC one press away.
fn transcription(desktop: &Desktop, ui: Ui<'_>) -> Div {
    let settings = &desktop.settings;
    let language = can_choose_whisper_language(settings)
        .then(|| speech_language(&settings.preferences.audio.speech_language, None, ui));
    let page = page::stack().gap(px(space::L));
    if settings.cloud_speech.is_some() {
        return page.child(saved_places(desktop, ui)).children(language);
    }
    let here = ui.tr(
        "The audio stays on this PC, and it works offline.",
        "Звук остаётся на этом компьютере, интернет не нужен.",
    );
    let cloud = ui.opens(
        "transcription-cloud",
        Some(Icon::Cloud),
        cloud_title(ui.style),
        Some(cloud_offer(ui.style).into()),
        AudioChoice::SpeechSettings,
    );
    page.child(page::explained(
        ui.sentence(here),
        audio::model_choices(desktop, false, ui),
        space::M,
    ))
    .children(language)
    .child(
        page::rows()
            .gap(px(space::S))
            // High contrast outlines the row instead.
            .when(!ui.style.theme.contrast, |rows| {
                rows.child(page::hairline(ui.style.theme).mx(px(page::ROW_REACH)))
            })
            .child(cloud),
    )
}

fn notes(
    desktop: &Desktop,
    view: &SetupWindow,
    frame: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let instructions = controls::target_row(
        style,
        cx,
        frame,
        Row::new(
            "change-context",
            Mark::Disclosure,
            false,
            context_settings::title(style),
        )
        .detail(context_settings::in_use(
            &desktop.settings.preferences,
            style,
        )),
        AccessibilityTarget::OpenMeetingContext,
    );
    page::stack().child(meeting_context::render(
        desktop,
        view.meeting_context_draft.as_ref(),
        view.transcription_only,
        instructions,
        Ui { style, frame, cx },
    ))
}
