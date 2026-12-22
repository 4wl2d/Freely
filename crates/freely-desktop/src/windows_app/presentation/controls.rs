//! Presentation as a page of the meeting, which window others see and what
//! to share in the call, and as one line under the answer while it runs.
//! Every control is bound to the page or the output the person saw. Mouse
//! and UI Automation actions follow the same dispatch path.

use super::{
    can_present, completed_answer, LiveMeeting, OutputStatus, PresentationError, SetupWindow,
    SourcePicker,
};
use crate::windows_app::accessibility::{Choice, Frame};
use crate::windows_app::view::page;
use crate::windows_app::view::sheet::{line, line_words, Paint, Sheet};
use crate::windows_app::view::Style;
use freely_core::GenerationIdentity;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, text, Tone};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Context, Div, SharedString, Stateful, WindowId,
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Action {
    Open,
    /// Offers the windows again while one of them is shown.
    Another,
    /// Closes the message that Presentation ended or did not start.
    Dismiss,
    Refresh(Uuid),
    Close(Uuid),
    Select(Uuid, usize),
    Start(Uuid, usize),
    Approve(WindowId, GenerationIdentity),
    Clear(WindowId, GenerationIdentity),
    Stop(WindowId),
}

impl Action {
    pub(in crate::windows_app) fn invoke(
        self,
        view: &mut SetupWindow,
        cx: &mut Context<SetupWindow>,
    ) {
        match self {
            Self::Open => view.open_presentation(cx),
            Self::Another => view.open_presentation_picker(cx),
            Self::Dismiss => view.dismiss_presentation_error(cx),
            Self::Refresh(revision) | Self::Close(revision) => {
                let current = view
                    .presentation_meeting()
                    .and_then(|meeting| meeting.presentation.picker.as_ref())
                    .is_some_and(|picker| picker.revision == revision);
                if !current {
                    return;
                }
                if matches!(self, Self::Close(_)) {
                    view.close_presentation_picker(cx);
                } else {
                    view.open_presentation_picker(cx);
                }
            }
            Self::Select(revision, index) => view.select_presentation_source(revision, index, cx),
            Self::Start(revision, index) => view.start_presentation(revision, index, cx),
            Self::Approve(output, identity) => {
                view.approve_presentation_answer(output, identity, cx)
            }
            Self::Clear(output, _) | Self::Stop(output) => {
                if view
                    .presentation_meeting()
                    .and_then(|live| live.presentation.output)
                    .is_some_and(|handle| handle.window_id() == output)
                {
                    if let Self::Clear(_, identity) = self {
                        view.clear_presentation_answer(identity, cx);
                    } else {
                        view.stop_presentation(cx);
                    }
                }
            }
        }
    }
}

/// The page that takes the place of the answer while Presentation is set up
/// or looked after.
pub(in crate::windows_app) fn sheet(
    live: &LiveMeeting,
    privacy_enabled: bool,
    style: Style,
    frame: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Option<Sheet> {
    let picker = live.presentation.picker.as_ref()?;
    if !can_present(&live.status) {
        return None;
    }
    let page = Page {
        live,
        picker,
        privacy_enabled,
        paint: Paint { style, frame, cx },
    };
    let output = live.presentation.status(cx);
    match output {
        Some(output) if picker.running => Some(page.running(&output)),
        None if picker.running => None,
        output => Some(page.choose(output.as_ref())),
    }
}

struct Page<'a> {
    live: &'a LiveMeeting,
    picker: &'a SourcePicker,
    privacy_enabled: bool,
    paint: Paint<'a>,
}

impl Page<'_> {
    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        self.paint.style.t(english, russian)
    }

    fn sheet(&self, id: &'static str, title: &'static str, body: Div) -> Sheet {
        let close = Action::Close(self.picker.revision);
        Sheet {
            id,
            title: title.into(),
            place: self.live.presentation.place.clone(),
            body,
            back: self
                .paint
                .back("presentation-back", Choice::Presentation(close)),
            reason: None,
            other: None,
            primary: None,
            // Showing a window to the others takes the button itself.
            enter: None,
        }
    }

    /// What to share in the call, and that Privacy may leave it empty.
    fn sharing(&self) -> Div {
        let paint = self.paint;
        let hidden = self.tr(
            "Privacy is on and covers that window too. Others may see it empty, so check with them first.",
            "Защита включена и действует и на это окно. Участники могут видеть его пустым, проверьте это заранее.",
        );
        page::stack()
            .gap(px(space::XS))
            .child(paint.sentence(self.tr(
                "In your call, share only Freely Presentation. This panel isn't in it.",
                "Во встрече показывайте только Freely Presentation. Панели там нет.",
            )))
            .when(self.privacy_enabled, |words| {
                words.child(paint.spoken(page::status(Tone::Warning, hidden), hidden))
            })
    }

    fn choose(&self, output: Option<&OutputStatus>) -> Sheet {
        let paint = self.paint;
        let empty = self.picker.sources.is_empty();
        let line = if self.live.presentation.error.is_some() {
            let words = self.tr(
                "Freely couldn't read the list of windows. Try again.",
                "Freely не смог получить список окон. Попробуйте ещё раз.",
            );
            Some(paint.spoken(page::status(Tone::Danger, words), words))
        } else if empty {
            Some(paint.sentence(self.tr(
                "No other window is open. Open the one you want to present, then refresh the list.",
                "Других окон нет. Откройте то, которое хотите показать, и обновите список.",
            )))
        } else {
            output.map(|output| {
                let title = output.title;
                paint.sentence(match paint.style.russian() {
                    true => format!("Сейчас участники видят {title}."),
                    false => format!("Others see {title} now."),
                })
            })
        };
        let rows = page::choices().children(
            self.picker
                .sources
                .iter()
                .enumerate()
                .map(|(index, source)| self.source(index, source.title())),
        );
        let sharing = self.sharing();
        // Where only a few lines show, the windows come first. The page says
        // again what to share once Presentation runs.
        let body = page::stack().child(page::adaptive(move |room, _| {
            let list = page::stack().gap(px(space::M));
            if room.tight() {
                list.children(line).child(rows).child(sharing)
            } else {
                list.child(sharing).children(line).child(rows)
            }
        }));

        let revision = self.picker.revision;
        let refresh = self.tr("Refresh the list", "Обновить список");
        let again = Choice::Presentation(Action::Refresh(revision));
        let start = if output.is_some() {
            self.tr("Show this window", "Показать это окно")
        } else {
            self.tr("Start Presentation", "Начать презентацию")
        };
        let first = self.tr("Choose a window first", "Сначала выберите окно");
        let (other, primary) = if empty {
            let button = paint.primary("presentation-refresh", refresh, Some(again), None);
            (None, (refresh, button))
        } else {
            let selected = self
                .picker
                .selected
                .map(|index| Choice::Presentation(Action::Start(revision, index)));
            let wait = selected.is_none().then_some(Some(first));
            (
                Some((
                    refresh,
                    paint.secondary("presentation-refresh", refresh, again),
                )),
                (
                    start,
                    paint.primary("presentation-start", start, selected, wait),
                ),
            )
        };
        Sheet {
            other,
            primary: Some(primary),
            ..self.sheet(
                "presentation-choose",
                self.tr(
                    "Which window should others see?",
                    "Какое окно показать участникам?",
                ),
                body,
            )
        }
    }

    /// A window that others can see. It is read as one of a list.
    fn source(&self, index: usize, title: &str) -> Stateful<Div> {
        let theme = self.paint.style.theme;
        let chosen = self.picker.selected == Some(index);
        let choice = Choice::Presentation(Action::Select(self.picker.revision, index));
        let clicked = choice.clone();
        kit::choice_row(
            theme,
            ("presentation-source", index),
            Mark::Radio,
            chosen,
            false,
        )
        .relative()
        .child(
            page::text_lines::cut(1, {
                let title = SharedString::from(title.to_owned());
                move || title.clone()
            })
            .flex_1()
            .text_size(text::body())
            .text_color(rgb(theme.palette.ink)),
        )
        .child(page::row_bounds())
        .on_click(self.paint.cx.listener(move |view, _, window, cx| {
            if view.actions.is_none() && view.settings_accepts_control(window) {
                clicked.clone().invoke(view, window, cx);
            }
        }))
        .when_some(self.paint.frame, |row, frame| {
            row.child(frame.choice_row_marker(title.to_owned(), choice, Mark::Radio, chosen))
        })
    }

    /// Others see something. The answer has its own controls for it.
    fn running(&self, output: &OutputStatus) -> Sheet {
        let paint = self.paint;
        let answer = if output.approved.is_some() {
            self.tr("It also shows your answer.", "В ней же показан ваш ответ.")
        } else {
            self.tr(
                "To add an answer, press Show this answer under it.",
                "Чтобы добавить ответ, нажмите под ним «Показать этот ответ».",
            )
        };
        let glyph =
            icon_sized(Icon::Present, rems(1.)).text_color(rgb(paint.style.theme.palette.success));
        let words = page::stack()
            .child(paint.name(output.title.to_owned()))
            .children(output.ready.then(|| paint.sentence(answer)));
        let body = page::stack()
            .gap(px(space::M))
            .child(self.sharing())
            .child(page::beside(glyph, words).pt(px(space::M)));
        let another = self.tr("Choose another window", "Выбрать другое окно");
        let label = self.tr("Stop Presentation", "Остановить презентацию");
        let stop = paint.control(
            kit::button("presentation-stop", label)
                .size(Size::Large)
                .build(paint.style.theme),
            label,
            Choice::Presentation(Action::Stop(output.id)),
        );
        Sheet {
            other: Some((
                another,
                paint.secondary(
                    "presentation-another",
                    another,
                    Choice::Presentation(Action::Another),
                ),
            )),
            primary: Some((label, stop)),
            ..self.sheet(
                "presentation-running",
                if output.ready {
                    self.tr("Presentation is on", "Презентация идёт")
                } else {
                    self.tr("Starting Presentation…", "Запускаем презентацию…")
                },
                body,
            )
        }
    }
}

/// The window's name and the answer, as one line under that answer.
fn shows(title: &str, answer: bool, style: Style) -> String {
    let window = match title.trim() {
        "" => style.t("your window", "ваше окно"),
        title => title,
    };
    match (style.russian(), answer) {
        (true, false) => format!("В презентации: {window}"),
        (true, true) => format!("В презентации: этот ответ и {window}"),
        (false, false) => format!("In Presentation: {window}"),
        (false, true) => format!("In Presentation: this answer and {window}"),
    }
}

/// What others see, as one line under the answer, and the way to add the
/// answer, take it away and stop. A Presentation that did not start or ended
/// by itself says so there.
pub(in crate::windows_app) fn render_controls(
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let paint = Paint {
        style,
        frame: accessibility,
        cx,
    };
    let p = style.theme.palette;
    let button = |id: &'static str, label: &'static str| kit::button(id, label);
    let Some(output) = live.presentation.status(cx) else {
        return match live.presentation.error {
            Some(error) => ended(error, paint),
            None => div(),
        };
    };
    let approved = output.approved.is_some();
    let words = if output.ready {
        shows(output.title, approved, style)
    } else {
        style
            .t("Starting Presentation…", "Запускаем презентацию…")
            .to_owned()
    };
    let glyph: AnyElement = if output.ready {
        icon_sized(Icon::Present, rems(1.))
            .text_color(rgb(p.success))
            .into_any_element()
    } else {
        kit::spinner(style.theme, "presentation-pending").into_any_element()
    };
    let change = match output.approved {
        Some(identity) => Some(paint.small(
            button(
                "presentation-clear-answer",
                style.t("Remove answer", "Убрать ответ"),
            ),
            style.t(
                "Remove answer from Presentation",
                "Убрать ответ из презентации",
            ),
            Choice::Presentation(Action::Clear(output.id, identity)),
        )),
        None => completed_answer(&live.answer)
            .filter(|_| output.ready)
            .map(|answer| {
                paint.small(
                    button(
                        "presentation-show-answer",
                        style.t("Show this answer", "Показать этот ответ"),
                    ),
                    style.t(
                        "Show this answer in Presentation",
                        "Показать этот ответ в презентации",
                    ),
                    Choice::Presentation(Action::Approve(output.id, answer.identity)),
                )
            }),
    };
    let stop = paint.small(
        button("presentation-stop", style.t("Stop", "Остановить")).role(Role::Quiet),
        style.t("Stop Presentation", "Остановить презентацию"),
        Choice::Presentation(Action::Stop(output.id)),
    );
    let long = output.cut.then(|| {
        let words = paint.sentence(style.t(
            "Others see how this answer begins. A larger window shows more.",
            "Участники видят начало ответа. В окне побольше видно больше.",
        ));
        // It begins where the words of the line above it do.
        page::beside(div(), words)
    });
    let said = paint.spoken(line_words(style, words.clone()), words);
    page::stack()
        .gap(px(space::XS))
        .child(line(glyph, said, change.into_iter().chain([stop])))
        .children(long)
}

fn ended(error: PresentationError, paint: Paint) -> Div {
    let style = paint.style;
    let words = match error {
        PresentationError::CannotList => style.t(
            "Freely couldn't read the list of windows.",
            "Freely не смог получить список окон.",
        ),
        PresentationError::CannotStart => style.t(
            "Presentation couldn't start with that window.",
            "Не удалось начать презентацию с этим окном.",
        ),
        PresentationError::SourceLost => style.t(
            "The window is gone, so Presentation has ended.",
            "Окно закрылось, и презентация завершилась.",
        ),
    };
    let another = style.t("Choose a window", "Выбрать окно");
    let close = style.t("Dismiss", "Закрыть");
    let glyph = icon_sized(Icon::Error, rems(1.)).text_color(rgb(style.theme.palette.danger));
    line(
        glyph,
        paint.spoken(page::stack().child(page::sentence(words)), words),
        [
            paint.small(
                kit::button("presentation-open-again", another),
                another,
                Choice::Presentation(Action::Another),
            ),
            paint
                .small(
                    kit::icon_button("presentation-dismiss-error", Icon::Close).role(Role::Quiet),
                    close,
                    Choice::Presentation(Action::Dismiss),
                )
                .tooltip(kit::tooltip(style.theme, close)),
        ],
    )
}
