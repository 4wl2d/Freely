//! The question composer: one field across the page. The native editor lies
//! in its left part, and the right part holds the one button that says what
//! pressing it does now.
use super::measure::{keycap_width, text_width, HEADING, SEMIBOLD};
use super::{HeardQuestion, Page, PanelView};
use crate::appearance::{question_actions, scaled_length, theme, EDITOR_HEIGHT};
use crate::native::meeting_accessibility::{
    AnswerControl, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::session::{Receipt, SentAt};
use crate::view::{meant, text};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size, States};
use freely_desktop::macos_question_input::LINE_START;
use freely_desktop::quick_actions;
use freely_desktop::theme::{radius, space, text as type_scale};
use freely_mac_host::protocol::{AnswerGenerationId, MeetingLanguage, SessionSnapshot};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, FontWeight, Stateful};

/// The button at 100%, in points. It grows with the text and stays inside
/// the field.
const BUTTON: [f32; 2] = [92., 38.];
const TALLEST: f32 = 50.;
/// Between the button and the end of the field.
const EDGE: f32 = 11.;

/// What the composer's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Deed {
    Ask,
    /// Stop the answer that is being written.
    Stop(AnswerGenerationId),
    Hint,
}

/// Words that wait to be sent come first, then stopping, then a hint.
fn deed(written: bool, writing: Option<AnswerGenerationId>) -> Deed {
    match writing {
        _ if written => Deed::Ask,
        Some(generation) => Deed::Stop(generation),
        None => Deed::Hint,
    }
}

/// What fits beside the button's word: its icon or keycap, and the size of
/// the word.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ButtonFit {
    extra: bool,
    large: bool,
    /// In points at 100%.
    width: f32,
}

/// `extra` is the width of the icon or the keycap with its gap, and `column`
/// the one that holds the button, at 100%.
fn button_fit(word: &str, extra: f32, column: f32) -> ButtonFit {
    let most = column - EDGE - 1.;
    let large = SEMIBOLD * HEADING * text_width(word, 16.);
    let body = SEMIBOLD * text_width(word, 16.);
    let room = 2. * space::S;
    if large + extra + 2. * space::L <= BUTTON[0] {
        ButtonFit {
            extra: true,
            large: true,
            width: BUTTON[0],
        }
    } else if large + extra + room <= most {
        // The wide column keeps one width, so the button never moves its
        // edge while its word changes.
        ButtonFit {
            extra: true,
            large: true,
            width: most,
        }
    } else if large + room <= most {
        ButtonFit {
            extra: false,
            large: true,
            width: (large + room).max(BUTTON[0]),
        }
    } else {
        ButtonFit {
            extra: false,
            large: false,
            width: (body + room).clamp(BUTTON[0], most),
        }
    }
}

/// A question on its way to the host. Whoever asked it lets go of it when it
/// is sent and takes it back if the host refuses it.
pub(super) struct Sent {
    question: String,
    /// The other side said it and Answer this sent it, not the editor.
    heard: Option<HeardQuestion>,
    at: SentAt,
}

impl Page {
    pub(crate) fn sent(&mut self, draft: String, session: &SessionSnapshot) {
        self.sent.push(Sent {
            question: draft,
            heard: None,
            at: SentAt::now(session),
        });
    }

    /// The last question never reached an answer, and the editor kept it.
    pub(crate) fn unsent(&mut self) {
        self.sent.pop();
    }

    /// Answer this goes with its question. A refusal brings it back.
    pub(super) fn sent_heard(
        &mut self,
        asked: HeardQuestion,
        question: String,
        session: &SessionSnapshot,
    ) {
        self.sent.push(Sent {
            question: question.clone(),
            heard: Some(asked),
            at: SentAt::now(session),
        });
        self.remember_heard(asked, question);
    }

    /// The words of a refused draft, once. New words in the editor, which
    /// `written` tells, win over them.
    pub(crate) fn returned_draft(
        &mut self,
        session: &SessionSnapshot,
        written: bool,
    ) -> Option<String> {
        let mut returned: Option<String> = None;
        for sent in std::mem::take(&mut self.sent) {
            match sent.at.receipt(session) {
                Receipt::Waiting => self.sent.push(sent),
                Receipt::Taken(_) => {}
                Receipt::Refused => match sent.heard {
                    Some(asked) => self.heard.retain(|(heard, _)| *heard != asked),
                    None => {
                        returned = Some(match returned.take() {
                            Some(before) => format!("{before}\n{}", sent.question),
                            None => sent.question,
                        })
                    }
                },
            }
        }
        returned.filter(|_| !written)
    }
}

impl PanelView {
    pub(super) fn deed(&self) -> Deed {
        let stop = self
            .session
            .answer_controls
            .stop
            .filter(|generation| self.can_stop_answer(*generation));
        // The preview fixture has no hints, only questions.
        deed(self.page.editor.written || self.preparation.is_none(), stop)
    }

    /// What the empty editor says, and a short form for a narrow field.
    pub(crate) fn question_prompt(&self) -> [String; 2] {
        let tr = |en, ru| text(self.settings_language(), en, ru);
        if self.session.is_paused() {
            return [
                tr(
                    "Paused. Resume to ask a question",
                    "Пауза. Продолжите встречу, чтобы спросить",
                )
                .to_owned(),
                tr("Paused", "Пауза").to_owned(),
            ];
        }
        if self.screen_picker.is_open() {
            return [
                tr("Your question about the picture", "Ваш вопрос о кадре").to_owned(),
                tr("About the picture", "О кадре").to_owned(),
            ];
        }
        if self.session.answer_controls.stop.is_some() {
            return [
                tr(
                    "You can type your next question",
                    "Можно набрать следующий вопрос",
                )
                .to_owned(),
                tr("Your next question", "Следующий вопрос").to_owned(),
            ];
        }
        let short = tr("Ask anything", "Ваш вопрос");
        match (self.hint_keys(), self.settings_language()) {
            (None, _) => [
                tr("Ask anything about this call", "Спросите о чём угодно").to_owned(),
                short.to_owned(),
            ],
            (Some(keys), MeetingLanguage::Russian) => [
                format!("Спросите о чём угодно или нажмите {keys} для подсказки"),
                short.to_owned(),
            ],
            (Some(keys), _) => [
                format!("Ask anything, or press {keys} for a hint"),
                short.to_owned(),
            ],
        }
    }

    pub(super) fn composer(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let scale = self.text_scale();
        let covered = self.actions.is_some();
        let lit = self.page.editor.focused && self.page.active && !covered;
        // The editor draws its own words over this part of the field.
        let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
        let words = div()
            .id("focus-question")
            .tab_index(0)
            .flex_1()
            .h_full()
            .rounded(px(radius::SHEET))
            .focused(&focus)
            .on_click(cx.listener(|view, _, _, _| {
                let _ = view.send.send(MeetingPanelControl::FocusQuestion.message());
            }))
            .relative()
            // The editor hides under Actions. Its place keeps the prompt, or
            // says that the draft is still there.
            .when(covered, |words| {
                words
                    .flex()
                    .items_center()
                    // The edge of the field moves its content by a point.
                    .pl(px(LINE_START - 1.))
                    .pr(px(space::S))
                    .text_size(type_scale::body())
                    .line_height(rems(1.0625))
                    .text_color(theme.alpha(p.ink, 0.55))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(if self.page.editor.written {
                                text(language, "Your draft is kept", "Черновик сохранён").to_owned()
                            } else {
                                let [whole, _] = self.question_prompt();
                                whole
                            }),
                    )
            })
            .when_some(frame, |words, frame| {
                words.child(frame.meeting_panel_marker(
                    text(language, "Focus question", "Поле вопроса"),
                    MeetingPanelControl::FocusQuestion,
                    None,
                ))
            });
        kit::field(theme, lit)
            .flex()
            .flex_none()
            .h(px(EDITOR_HEIGHT as f32))
            .child(words)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_end()
                    .w(scaled_length(question_actions(language, scale)))
                    .pr(px(EDGE * scale.min(1.3)))
                    .child(self.composer_button(language, frame, cx)),
            )
    }

    fn composer_button(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let scale = self.text_scale();
        let tr = |(en, ru): (&'static str, &'static str)| text(language, en, ru);
        let icon = 18. + space::S;
        let session = self.question_session();
        let deed = self.deed();
        // Without an action, a reason and the target that still names it.
        let (word, extra, action, reason) = match deed {
            Deed::Ask => (
                tr(("Ask", "Спросить")),
                keycap_width("↩", 16.) + space::S,
                MeetingPanelControl::SubmitDraft(session),
                (!self.can_submit_draft(session)).then(|| tr(self.ask_blocker())),
            ),
            Deed::Stop(_) => (
                tr(("Stop", "Остановить")),
                icon,
                MeetingPanelControl::Hint,
                None,
            ),
            Deed::Hint => (
                tr(quick_actions::HINT.label),
                icon,
                MeetingPanelControl::Hint,
                (!self.can_quick_actions()).then(|| tr(self.question_blocker())),
            ),
        };
        let fit = button_fit(word, extra, question_actions(language, scale));
        let button = match deed {
            Deed::Ask => kit::button("ask", word)
                .role(Role::Primary)
                .shortcut_when(fit.extra.then_some("↩")),
            Deed::Stop(_) => {
                let button = kit::button("answer-stop", word).role(Role::Secondary);
                if fit.extra {
                    button.icon(Icon::Stop)
                } else {
                    button
                }
            }
            Deed::Hint => {
                let button = kit::button(quick_actions::HINT.id, word).role(
                    // One filled action to a page: Resume and Try again
                    // come before a hint.
                    if reason.is_some() || self.offers_another_try() {
                        Role::Insight
                    } else {
                        Role::InsightPrimary
                    },
                );
                if fit.extra {
                    button.icon(Icon::Hint)
                } else {
                    button
                }
            }
        };
        let tip = match (deed, reason) {
            (_, Some(reason)) => format!("{word}\n{reason}"),
            (Deed::Ask, None) => format!("{word} · ↩"),
            (Deed::Stop(_), None) => tr(STOP).to_owned(),
            (Deed::Hint, None) => match self.hint_keys() {
                Some(keys) => format!("{word} · {keys}"),
                None => word.to_owned(),
            },
        };
        let height = (BUTTON[1] * scale).min(TALLEST);
        let button = button
            .size(Size::Large)
            .disabled(reason.is_some())
            .build(theme)
            .w(px(fit.width * scale))
            .h(px(height))
            .min_h(px(height))
            .px_0()
            .rounded(px(radius::CONTROL + 2.))
            .text_size(if fit.large {
                type_scale::heading()
            } else {
                type_scale::body()
            })
            .when(deed == Deed::Hint, |button| {
                button.font_weight(FontWeight::SEMIBOLD)
            })
            .when(theme.contrast && reason.is_some(), |button| {
                button.text_color(rgb(theme.palette.disabled))
            })
            .tooltip(kit::tooltip(theme, tip))
            .relative();
        if deed == Deed::Hint && reason.is_none() {
            return self.bind_hint(button, self.hint_accessible_label(language), frame, cx);
        }
        let message = move || match deed {
            Deed::Stop(generation) => AnswerControl::Stop(generation).message(),
            _ => action.message(),
        };
        button
            .when(reason.is_none(), |button| {
                button.on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, _| {
                    // The button changes what it does as soon as it is
                    // pressed, so a double click counts once.
                    if meant(event) {
                        let _ = view.send.send(message());
                    }
                }))
            })
            .when_some(frame, |button, frame| match (deed, reason) {
                (Deed::Stop(generation), _) => {
                    button.child(frame.answer_marker(tr(STOP), AnswerControl::Stop(generation)))
                }
                (Deed::Ask, None) => button.child(frame.meeting_panel_marker(word, action, None)),
                (Deed::Ask, Some(reason)) => button.child(frame.marker(
                    Target::SubmitDraft,
                    word.into(),
                    Some(reason.into()),
                )),
                (Deed::Hint, reason) => button.child(frame.marker(
                    Target::Hint,
                    self.hint_accessible_label(language),
                    reason.map(str::to_owned),
                )),
            })
    }
}

pub(super) const STOP: (&str, &str) = ("Stop answer", "Остановить ответ");

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::AnswerControls;

    #[test]
    fn the_button_asks_what_is_typed_then_stops_then_hints() {
        let writing = Some([1; 16]);
        assert_eq!(deed(true, writing), Deed::Ask);
        assert_eq!(deed(true, None), Deed::Ask);
        assert_eq!(deed(false, writing), Deed::Stop([1; 16]));
        assert_eq!(deed(false, None), Deed::Hint);
    }

    #[test]
    fn the_buttons_words_are_never_cut() {
        let icon = 18. + space::S;
        let english = question_actions(MeetingLanguage::English, 1.);
        for word in ["Hint", "Stop"] {
            let fit = button_fit(word, icon, english);
            assert!(fit.extra && fit.large, "{word}");
            assert_eq!(fit.width, BUTTON[0]);
        }
        assert!(button_fit("Ask", keycap_width("↩", 16.) + space::S, english).extra);
        // The Russian words are longer, so their column is wider. With very
        // large text the question needs that room, and the icon goes.
        let words = [
            ("Подсказать", 80.8),
            ("Остановить", 78.),
            ("Спросить", 67.7),
        ];
        for (word, measured) in words {
            let column = question_actions(MeetingLanguage::Russian, 1.);
            let fit = button_fit(word, icon, column);
            assert!(fit.extra && fit.large, "{word}");
            assert_eq!(fit.width, column - EDGE - 1.);
            let column = question_actions(MeetingLanguage::Russian, 2.);
            let fit = button_fit(word, icon, column);
            let size = if fit.large { HEADING } else { 1. };
            assert!(!fit.extra, "{word}");
            assert!(SEMIBOLD * size * measured + 8. <= fit.width, "{word}");
            assert!(fit.width <= column - EDGE, "{word}");
        }
    }

    #[test]
    fn a_refused_question_comes_back_unless_a_new_one_is_typed() {
        let session = SessionSnapshot::default();
        let refused = SessionSnapshot {
            refusal_revision: 1,
            ..Default::default()
        };
        let taken = SessionSnapshot {
            answer_controls: AnswerControls {
                stop: Some([1; 16]),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut page = Page::default();
        page.sent("Why?".into(), &session);
        assert_eq!(page.returned_draft(&session, false), None);
        assert_eq!(
            page.returned_draft(&refused, false).as_deref(),
            Some("Why?")
        );
        assert_eq!(page.returned_draft(&refused, false), None);
        // An answer has begun, so a later refusal is about something else.
        page.sent("Why?".into(), &session);
        assert_eq!(page.returned_draft(&taken, false), None);
        assert_eq!(page.returned_draft(&refused, false), None);
        page.sent("Why?".into(), &session);
        assert_eq!(page.returned_draft(&refused, true), None);
        assert_eq!(page.returned_draft(&refused, false), None);
        // A question about the screen that was called off is still in its own
        // editor, so a later refusal brings nothing back.
        page.sent("What is this?".into(), &session);
        page.unsent();
        assert_eq!(page.returned_draft(&refused, false), None);
        // A question of the other side never lands in the editor. It can be
        // asked again instead.
        let asked = HeardQuestion::new(uuid::Uuid::new_v4(), Some(3), "Who pays?");
        page.sent_heard(asked, "Who pays?".into(), &session);
        assert_eq!(page.heard, [(asked, "Who pays?".to_owned())]);
        assert_eq!(page.returned_draft(&refused, false), None);
        assert!(page.heard.is_empty());
        page.sent_heard(asked, "Who pays?".into(), &session);
        assert_eq!(page.returned_draft(&taken, false), None);
        assert_eq!(page.returned_draft(&refused, false), None);
        assert_eq!(page.heard, [(asked, "Who pays?".to_owned())]);
        // An automatic answer that starts in the same moment is no receipt,
        // and a question of the other side leaves the own one on its way.
        let automatic = SessionSnapshot {
            answer_controls: AnswerControls {
                stop: Some([2; 16]),
                automatic: true,
                ..Default::default()
            },
            ..Default::default()
        };
        page.sent("Why?".into(), &session);
        page.sent_heard(asked, "Who pays?".into(), &session);
        assert_eq!(page.returned_draft(&automatic, false), None);
        assert_eq!(
            page.returned_draft(&refused, false).as_deref(),
            Some("Why?")
        );
    }
}
