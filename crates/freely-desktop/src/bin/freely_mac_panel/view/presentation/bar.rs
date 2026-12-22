//! What Freely Presentation shows, under the answer: the window, whether
//! this answer is on it, and the way to add, remove and stop. It stays while
//! the output exists, also without its page.
use super::{error_label, pending_label, phase_label, state_value, Action, Pending};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::view::meeting::messages::note;
use crate::view::meeting::{labelled_width, text_width};
use crate::view::{text, PanelView};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page;
use freely_desktop::theme::{space, text as type_scale, weight, Tone};
use freely_mac_host::protocol::{MeetingLanguage, PresentationPhase, PresentationStatus};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Context, Div, Stateful};

fn window_name(status: &PresentationStatus, language: MeetingLanguage) -> &str {
    status
        .source
        .as_ref()
        .map(|source| source.label.trim())
        .filter(|label| !label.is_empty())
        .unwrap_or(text(language, "your window", "ваше окно"))
}

/// What others see, away from the answer.
fn others_see(status: &PresentationStatus, language: MeetingLanguage) -> String {
    let window = window_name(status, language);
    match (language, status.shows_answer) {
        (MeetingLanguage::Russian, false) => format!("Участники видят {window}."),
        (MeetingLanguage::Russian, true) => format!("Участники видят {window} и ваш ответ."),
        (_, false) => format!("Others see {window}."),
        (_, true) => format!("Others see {window} and your answer."),
    }
}

/// What others see now, in a sentence, while there is an output.
pub(in crate::view) fn others(view: &PanelView, language: MeetingLanguage) -> Option<String> {
    let status = view.presentation_status()?;
    Some(match status.phase {
        PresentationPhase::Idle => return None,
        PresentationPhase::Live => others_see(status, language),
        phase => phase_label(phase, language).to_owned(),
    })
}

/// The window's name and the answer, as one line under that answer.
fn shows(status: &PresentationStatus, language: MeetingLanguage) -> String {
    let window = window_name(status, language);
    match (language, status.shows_answer) {
        (MeetingLanguage::Russian, false) => format!("В презентации: {window}"),
        (MeetingLanguage::Russian, true) => format!("В презентации: этот ответ и {window}"),
        (_, false) => format!("In Presentation: {window}"),
        (_, true) => format!("In Presentation: this answer and {window}"),
    }
}

/// The least width of the words in the bar, in rems. With less, buttons go
/// under them.
const WORDS: f32 = 12.;

/// The bar's height in a line of that width, in points at 100% text.
/// `buttons` are the widths of its buttons.
fn height(line: f32, buttons: &[f32], error: Option<&str>, long: Option<&str>) -> f32 {
    const BUTTON: f32 = 26.;
    const LINE: f32 = 20. + space::XS;
    let row = buttons
        .iter()
        .fold(WORDS * 16., |row, button| row + space::M + button);
    let long = match long {
        Some(long) if text_width(long, 16.) > line => 2. * LINE,
        Some(_) => LINE,
        None => 0.,
    };
    // Beside the icon of the error and its Close.
    let error = error.map_or(0., |error| {
        let lines = (text_width(error, 16.) / (line - 24. - space::M - BUTTON)).ceil();
        BUTTON.max(20. * lines) + space::XS
    });
    BUTTON + if row > line { space::XS + BUTTON } else { 0. } + error + long
}

/// The bar and its height. `line` is the width it gets. Both are in points
/// at 100% text.
pub(in crate::view) fn render(
    view: &PanelView,
    line: f32,
    language: MeetingLanguage,
    frame: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<(Div, f32)> {
    let status = view.presentation_status()?;
    let presentation = &view.presentation_picker;
    let picker = presentation.controller(status);
    let pending = picker.and_then(super::Picker::pending);
    let error = picker
        .and_then(|picker| picker.error)
        .filter(|_| pending.is_none());
    // A start that failed after its page was closed still says so.
    let off = status.phase == PresentationPhase::Idle;
    if off && pending != Some(Pending::Start) && error.is_none() {
        return None;
    }
    let theme = theme();
    let p = theme.palette;
    let tr = |english, russian| text(language, english, russian);
    let lost = status.phase == PresentationPhase::Neutral;
    let words = if let Some(pending) = pending {
        pending_label(pending, language).to_owned()
    } else if lost {
        // The room is for the ways out.
        tr("The window is gone", "Окно закрылось").to_owned()
    } else if off || status.phase == PresentationPhase::Starting {
        phase_label(status.phase, language).to_owned()
    } else {
        shows(status, language)
    };
    let glyph: AnyElement = if pending.is_some() || status.phase == PresentationPhase::Starting {
        kit::spinner(theme, "presentation-pending")
    } else if lost {
        icon_sized(Icon::Warning, rems(1.))
            .text_color(rgb(p.warning))
            .into_any_element()
    } else {
        icon_sized(Icon::Present, rems(1.))
            .text_color(rgb(if off { p.muted } else { p.success }))
            .into_any_element()
    };
    // Others see the first lines of a long answer, and more of it in a
    // larger window.
    let long = status.shows_answer
        && status.current_answer_id.as_deref() == view.presentation_answer_id()
        && super::overflows_output(&view.session.answer);
    let long = long.then(|| {
        tr(
            "Others see how this answer begins. A larger window shows more.",
            "Участники видят начало ответа. В окне побольше видно больше.",
        )
    });
    let mut value = state_value(picker, status, language);
    if let Some(long) = long {
        value.push_str(" · ");
        value.push_str(long);
    }

    let small = |id: &'static str, visible: &'static str, name, role, action: Action| {
        let button = kit::button(id, visible)
            .role(role)
            .size(Size::Small)
            .build(theme);
        (
            view.bind_choice(button, id, name, action, frame, cx),
            labelled_width(visible, 16., false),
        )
    };
    let show = answer_to_show(view, status).map(|id| {
        small(
            "freely-presentation-approve-answer",
            tr("Show this answer", "Показать этот ответ"),
            tr(
                "Show this answer in Presentation",
                "Показать этот ответ в презентации",
            ),
            Role::Secondary,
            Action::ApproveAnswer {
                output_revision: status.output_revision,
                answer_id: id.to_owned(),
            },
        )
    });
    let can_clear = picker.map_or(status.shows_answer, |picker| picker.can_clear(status));
    let clear = can_clear.then(|| {
        small(
            "freely-presentation-clear-answer",
            tr("Remove answer", "Убрать ответ"),
            tr(
                "Remove answer from Presentation",
                "Убрать ответ из презентации",
            ),
            Role::Secondary,
            Action::ClearAnswer,
        )
    });
    let another = ((lost || off) && pending.is_none()).then(|| {
        let label = if off {
            tr("Choose a window", "Выбрать окно")
        } else {
            tr("Choose another window", "Выбрать другое окно")
        };
        small(
            "freely-presentation",
            label,
            label,
            Role::Secondary,
            Action::Open,
        )
    });
    let stop = presentation.can_stop(Some(status)).then(|| {
        small(
            "freely-presentation-stop",
            tr("Stop", "Остановить"),
            tr("Stop Presentation", "Остановить презентацию"),
            Role::Quiet,
            Action::Stop,
        )
    });
    let said = |line: Div, target: Target, value: String| {
        line.relative().when_some(frame, |line, frame| {
            line.child(frame.marker(target, "Freely Presentation".into(), Some(value)))
        })
    };
    let state = div()
        .flex()
        .flex_1()
        .min_w(rems(WORDS))
        .items_center()
        .gap(px(space::M))
        .child(div().flex().flex_none().child(glyph))
        .child(
            page::text_lines::cut(1, {
                let words = words.clone();
                move || words.clone()
            })
            .flex_1()
            .text_size(type_scale::body())
            .font_weight(weight::CONTROL)
            .text_color(rgb(p.ink)),
        );
    let (buttons, widths): (Vec<Stateful<Div>>, Vec<f32>) =
        [show, clear, another, stop].into_iter().flatten().unzip();
    let error = error.map(|error| error_label(error, language));
    let height = height(line, &widths, error, long);
    Some((
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(space::XS))
            .children(error.map(|words| {
                let id = "freely-presentation-dismiss-error";
                let close = tr("Dismiss", "Закрыть");
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(div().flex_1().min_w_0().child(said(
                        kit::status_line(theme, Tone::Danger, words),
                        Target::PresentationNotice,
                        words.to_owned(),
                    )))
                    .child(
                        view.bind_choice(
                            kit::icon_button(id, Icon::Close)
                                .size(Size::Small)
                                .build(theme)
                                .tooltip(kit::tooltip(theme, close)),
                            id,
                            &format!("{close}: {words}"),
                            Action::DismissError,
                            frame,
                            cx,
                        ),
                    )
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(space::M))
                    .gap_y(px(space::XS))
                    .child(match pending {
                        Some(_) => div().flex().flex_1().min_w(rems(WORDS)).child(said(
                            state,
                            Target::PresentationNotice,
                            words,
                        )),
                        None => said(state, Target::PresentationState, value),
                    })
                    .children(buttons),
            )
            .children(long.map(|long| {
                div()
                    .text_size(type_scale::body())
                    .line_height(rems(1.25))
                    .text_color(rgb(p.muted))
                    .child(long)
            })),
        height,
    ))
}

/// What others see, as a line over the Transcript, and the way to change it.
pub(in crate::view) fn transcript_note(
    view: &PanelView,
    language: MeetingLanguage,
    frame: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<Div> {
    let status = view.presentation_status()?;
    if view.presentation_picker.is_open() {
        return None;
    }
    let tr = |english, russian| text(language, english, russian);
    let picker = view.presentation_picker.controller(status);
    let failed = picker
        .filter(|picker| picker.pending.is_none())
        .and_then(|picker| picker.error);
    if status.phase == PresentationPhase::Idle && failed.is_none() {
        return None;
    }
    let (tone, title, body) = match status.phase {
        PresentationPhase::Neutral => (
            Tone::Warning,
            tr("The presented window is gone", "Окно презентации закрылось"),
            tr(
                "Others see an empty page.",
                "Участники видят пустую страницу.",
            )
            .to_owned(),
        ),
        PresentationPhase::Live => (
            Tone::Accent,
            phase_label(status.phase, language),
            others_see(status, language),
        ),
        PresentationPhase::Starting => (
            Tone::Accent,
            phase_label(status.phase, language),
            tr("Others see nothing yet.", "Участники пока ничего не видят.").to_owned(),
        ),
        PresentationPhase::Idle => (
            Tone::Danger,
            phase_label(status.phase, language),
            failed.map_or_else(String::new, |error| error_label(error, language).to_owned()),
        ),
    };
    let button = kit::button("presentation-manage", tr("Manage", "Управлять"))
        .role(Role::Secondary)
        .size(Size::Small)
        .build(theme());
    let button = view.bind_choice(
        button,
        "freely-presentation",
        tr("Manage presentation", "Управлять презентацией"),
        Action::Open,
        frame,
        cx,
    );
    Some(note(tone, title, &body, Some(button), None::<Div>))
}

/// The answer on screen, if it can be shown and is not shown yet.
fn answer_to_show<'a>(view: &'a PanelView, status: &PresentationStatus) -> Option<&'a str> {
    let ready = view
        .presentation_picker
        .controller(status)
        .is_none_or(|picker| picker.pending.is_none());
    let live = status.phase == PresentationPhase::Live;
    view.presentation_answer_id()
        .filter(|_| ready && live)
        .filter(|id| !(status.shows_answer && status.current_answer_id.as_deref() == Some(*id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::PresentationSource;

    #[test]
    fn the_bar_knows_how_much_room_it_takes() {
        // The least window has a line of 480 points at 100% text, and half
        // of it at 200%.
        let buttons = [150., 60.];
        assert_eq!(height(480., &buttons, None, None), 26.);
        assert_eq!(height(240., &buttons, None, None), 56.);
        assert_eq!(height(480., &buttons, Some("Gone"), Some("Others")), 80.);
        let long = "Others see how this answer begins. A larger window shows more.";
        let one = height(480., &buttons, None, Some(long));
        assert_eq!(height(240., &buttons, None, Some(long)), one + 54.);
    }

    #[test]
    fn the_bar_says_what_others_can_see() {
        let mut status = PresentationStatus {
            session_id: "meeting".into(),
            output_revision: 1,
            phase: PresentationPhase::Live,
            source: Some(PresentationSource {
                id: "window-1".into(),
                label: "Slides".into(),
                is_display: false,
            }),
            current_answer_id: None,
            shows_answer: false,
        };
        let english = MeetingLanguage::English;
        assert_eq!(shows(&status, english), "In Presentation: Slides");
        status.shows_answer = true;
        assert_eq!(
            shows(&status, english),
            "In Presentation: this answer and Slides"
        );
        // A window without a title still reads as one.
        status.source.as_mut().unwrap().label = "  ".into();
        assert_eq!(
            shows(&status, MeetingLanguage::Russian),
            "В презентации: этот ответ и ваше окно"
        );
    }
}
