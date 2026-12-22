//! The panel's page for what the AI should know about one meeting: its notes
//! and the facts that must be right. AppKit writes in both fields. The page
//! draws them and says what becomes of the words.
use super::{Action, MeetingNoteField, NotesPage};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{Choice, Frame as AccessibilityFrame, Target};
use crate::native::meeting_context_editor::InstructionsSlot;
use crate::preparation;
use crate::preparation::page::{self, Fit, Water};
use crate::view::{meant, text, PanelView};
use crate::Message;
use freely_desktop::backdrop::Backdrop;
use freely_desktop::kit::{self, Role, Size, States};
use freely_desktop::theme::{space, text as type_scale, Theme};
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, rems, rgb, Div, FocusHandle, ScrollHandle, Stateful};
use tokio::sync::mpsc::UnboundedSender;

/// The least height of the words in a field: two lines, in rems.
const LEAST: f32 = 2.125;

/// The page's own controls.
struct Way<'a> {
    language: MeetingLanguage,
    send: UnboundedSender<Message>,
    accessibility: Option<&'a AccessibilityFrame>,
}

impl Way<'_> {
    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        text(self.language, english, russian)
    }

    fn russian(&self) -> bool {
        self.language == MeetingLanguage::Russian
    }

    fn bind(
        &self,
        button: Stateful<Div>,
        id: &'static str,
        label: &'static str,
        action: Action,
    ) -> Stateful<Div> {
        let send = self.send.clone();
        button
            .relative()
            .on_click(move |event, _, _| {
                if meant(event) {
                    let _ = send.send(Message::MeetingContext(action));
                }
            })
            .when_some(self.accessibility, |button, frame| {
                button.child(frame.choice_marker(id.into(), label.into(), Choice::Context(action)))
            })
    }
}

/// Why the page waits, beside its actions.
fn reason(page: NotesPage, too_long: bool, language: MeetingLanguage) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    match page {
        NotesPage::Leaving => Some(tr("Your changes aren't used yet.", "Ещё не применено.")),
        _ if too_long => Some(tr("Shorten the text to use it.", "Сократите текст.")),
        NotesPage::Composing => Some(tr(
            "Finish composing the text first.",
            "Сначала завершите ввод текста.",
        )),
        NotesPage::Writing => None,
    }
}

/// What to write in a field.
fn hint(field: MeetingNoteField, language: MeetingLanguage) -> &'static str {
    match field {
        MeetingNoteField::Notes => text(
            language,
            "Who is there, and what you want from them",
            "Кто участвует и чего вы хотите добиться",
        ),
        MeetingNoteField::PinnedFacts => text(
            language,
            "Names, numbers and dates that must be right",
            "Имена, цифры и даты, где нельзя ошибиться",
        ),
    }
}

/// A labelled field that takes `share` parts of the free height. AppKit
/// writes inside its edge.
fn field(
    field: MeetingNoteField,
    (slot, stop): &(InstructionsSlot, FocusHandle),
    share: f32,
    language: MeetingLanguage,
    scroll: &ScrollHandle,
    send: &UnboundedSender<Message>,
) -> Div {
    let theme = theme();
    let p = theme.palette;
    let state = slot.state();
    let label = kit::row_title(theme, field.label(language)).flex_none();
    let russian = language == MeetingLanguage::Russian;
    let words = state.room.words(russian);
    let short = state.room.short_words(russian);
    let over = state.room.too_long();
    let hint = hint(field, language);
    let line = page::adaptive(move |room, _| {
        let words = if room.narrow() { short } else { words };
        div()
            .flex()
            .flex_none()
            .items_baseline()
            .gap(px(space::M))
            .mt(px(if room.tight() { space::S } else { space::L }))
            .child(label)
            .map(|line| match words {
                Some(words) => line.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_right()
                        .text_size(type_scale::body())
                        .text_color(rgb(if over { p.danger } else { p.muted }))
                        .when(over, |words| {
                            words.font_weight(freely_desktop::theme::weight::NAME)
                        })
                        .child(words),
                ),
                None => line.when(room.wide(), |line| {
                    line.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(type_scale::body())
                            .text_color(rgb(p.muted))
                            .child(hint),
                    )
                }),
            })
    });
    let send = send.clone();
    let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
    // The waiting sun's glow is a see-through layer already, and a second one
    // over it would turn grey. So this field is opaque.
    let paper = Theme {
        backdrop: Backdrop::new(p.canvas, 0.),
        ..theme
    };
    let surface = kit::field(paper, state.focused)
        .id(field.identifier())
        .track_focus(stop)
        .focused(&focus)
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        // Words that scroll keep clear of the round corners.
        .py(px(space::S))
        .on_click(move |_, _, _| {
            let _ = send.send(Message::MeetingContext(Action::FocusNote(field)));
        })
        .child(
            div()
                .relative()
                .flex_1()
                .min_h(rems(LEAST))
                .child(slot.marker(scroll.clone())),
        );
    let mut block = page::stack()
        .flex_shrink_0()
        .gap(px(space::S))
        .child(page::whole(line))
        .child(surface);
    block.style().flex_grow = Some(share);
    block
}

pub(crate) fn render(
    view: &PanelView,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
) -> Div {
    let context = &view.meeting_context;
    let (Some(page), Some(fields), Some(prep)) =
        (context.notes_page, &context.fields, &view.preparation)
    else {
        return page::stack().flex_1();
    };
    let way = Way {
        language,
        send: view.send.clone(),
        accessibility,
    };
    let title = way.tr("What should Freely know?", "Что стоит знать Freely?");
    let about = if view.has_answer_connection() && !prep.transcription_only {
        way.tr(
            "Sent to your AI with every question, in this meeting only.",
            "ИИ получает это с каждым вопросом, но только на этой встрече.",
        )
    } else {
        way.tr(
            "Only AI answers use this, and the next meeting has none.",
            "Это нужно только для ответов ИИ, а на следующей встрече их не будет.",
        )
    };
    let too_long = fields.iter().any(|(slot, _)| slot.state().room.too_long());
    let leaving = page == NotesPage::Leaving;
    let waits = reason(page, too_long, language);
    let marker = accessibility.map(|frame| {
        frame.marker(
            Target::ContextStatus,
            title.into(),
            Some(waits.unwrap_or(about).into()),
        )
    });
    let [notes, facts] = fields;
    let scroll = &context.notes_scroll;
    let one = |at, place, share| field(at, place, share, language, scroll, &way.send);
    let body = page::stack()
        .child(page::adaptive(move |room, _| {
            // The reason the page waits needs these lines more.
            if waits.is_some() && room.tight() {
                div()
            } else {
                page::sentence(about).flex_none()
            }
        }))
        .child(one(MeetingNoteField::Notes, notes, 3.))
        .child(one(MeetingNoteField::PinnedFacts, facts, 2.));

    // Prepare opens the notes behind a row of its own, like its other
    // choices. In the guide they belong to Review.
    let prepares = prep.is_preparing();
    let discard = leaving.then(|| {
        let label = way.tr("Discard", "Не сохранять");
        let button = kit::button("meeting-notes-discard", label)
            .role(Role::DestructiveQuiet)
            .build(theme());
        let button = way.bind(button, "freely-notes-discard", label, Action::DiscardNotes);
        page::snug(button, label, Fit::Secondary)
    });
    let back =
        |button: Stateful<Div>, label| way.bind(button, "freely-notes-back", label, Action::Close);
    let (lead, short) = if leaving {
        let label = way.tr("Keep editing", "Продолжить");
        let [long, short] = [page::way_back, page::short_way_back]
            .map(|look| back(look("meeting-notes-back", label, false), label));
        (Some(long), Some(short))
    } else {
        let label = way.tr("Done", "Готово");
        let done = || preparation::done("meeting-notes-back", label, false);
        (prepares.then(|| back(done(), label)), None)
    };
    let ready = !too_long && (!prepares || view.all_set());
    let words = waits.unwrap_or_else(|| {
        if prepares && !ready {
            preparation::start_status(prep, view)
        } else if prepares {
            preparation::start_promise(language)
        } else {
            ""
        }
    });
    let (id, label, action) = if prepares {
        let label = freely_desktop::onboarding::Step::Ready.next(way.russian());
        ("freely-notes-start", label, Action::StartWithNotes)
    } else {
        let label = way.tr("Back to review", "Вернуться к проверке");
        ("freely-notes-use", label, Action::UseNotes)
    };
    let button = kit::button("meeting-notes-use", label)
        .role(Role::Primary)
        .size(Size::Large)
        .disabled(!ready)
        .build(theme())
        .py(px(space::XS));
    // Return outside the fields closes the page and starts nothing.
    view.on_return
        .note((!too_long).then_some(Choice::Context(Action::UseNotes)));
    let primary = if ready {
        way.bind(button, id, label, action)
    } else {
        button.relative().when_some(accessibility, |button, frame| {
            button.child(frame.waiting_choice_marker(
                id.into(),
                label.into(),
                Choice::Context(action),
                words,
            ))
        })
    };
    let water = Water::default()
        .lead(lead)
        .short_lead(short)
        .other(discard)
        .primary(Some(page::snug(primary, label, Fit::Primary)));
    let water = if waits.is_some() || !ready {
        water.reason(words, None::<Div>)
    } else if words.is_empty() {
        water
    } else {
        water.promise(words, None::<Div>)
    };
    page::stack()
        .flex_1()
        .min_h_0()
        .child(page::headline(title).marker(marker))
        .child(page::filling("meeting-notes-page", scroll, body))
        .child(water)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_about_leaving_comes_before_any_other_reason() {
        let english = MeetingLanguage::English;
        assert_eq!(reason(NotesPage::Writing, false, english), None);
        let leaving = reason(NotesPage::Leaving, false, english);
        assert!(leaving.is_some());
        assert_eq!(reason(NotesPage::Leaving, true, english), leaving);
        // A field that is too long says why Use cannot run, also when Use
        // had to wait for a word.
        assert_eq!(
            reason(NotesPage::Composing, true, english),
            reason(NotesPage::Writing, true, english)
        );
    }
}
