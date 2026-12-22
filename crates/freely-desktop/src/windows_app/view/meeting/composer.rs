//! The question composer: one field across the page, with the one button in
//! its right part that says what pressing it does now.
use super::notice::NO_QUESTIONS;
use super::{text_rows, Page};
use crate::windows_app::accessibility::{Choice, Target};
use crate::windows_app::screen_context;
use crate::windows_app::view::appearance::hint_label;
use crate::windows_app::{hotkey, CloudAudio};
use freely_app::QuickAction;
use freely_core::GenerationId;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::words_width;
use freely_desktop::quick_actions;
use freely_desktop::theme::{radius, space, text};
use gpui::{
    div, prelude::*, px, rems, rgb, Div, Focusable, FontWeight, MouseButton, Stateful, Window,
};

/// The field at 100%, in points. Three lines of a question fit into it, and
/// one in a very low window.
const HEIGHT: [f32; 2] = [62., 46.];
/// The button at 100%. It grows with the text and stays inside the field.
const BUTTON: [f32; 2] = [92., 38.];
const TALLEST: f32 = 50.;
/// The button with its icon alone, in points on screen.
const ICON_ONLY: f32 = 56.;
/// Between the button and the end of the field.
const EDGE: f32 = 11.;
/// Where the words of the question begin.
const LINE_START: f32 = 14.;

/// What the composer's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app::view) enum Deed {
    Ask,
    /// Stop the answer that is being written.
    Stop(GenerationId),
    Hint,
}

/// Words that wait to be sent come first, then stopping, then a hint.
fn deed(written: bool, writing: Option<GenerationId>) -> Deed {
    match writing {
        _ if written => Deed::Ask,
        Some(generation) => Deed::Stop(generation),
        None => Deed::Hint,
    }
}

/// The part of the field that holds the button. The Russian words are longer,
/// and with very large text the question needs their room more.
fn column(russian: bool, scale: f32) -> f32 {
    if russian && scale <= 1.5 {
        144.
    } else {
        112.
    }
}

/// The column on screen in a line `room` points wide, and whether the button
/// has its word in it. A field that has no place for its own `name` leaves
/// the button the icon alone.
fn placed_column(russian: bool, scale: f32, name: f32, room: f32) -> (f32, bool) {
    let column = column(russian, scale) * scale;
    if room - column >= name {
        (column, true)
    } else {
        (ICON_ONLY + EDGE, false)
    }
}

/// What fits beside the button's word: its icon, and the size of the word.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ButtonFit {
    icon: bool,
    large: bool,
    /// In points at 100%.
    width: f32,
}

/// `word` is the width of the word in the two sizes it may have, `icon` that
/// of its icon with the gap, and `column` holds the button, all at 100%.
fn button_fit([large, body]: [f32; 2], icon: f32, column: f32) -> ButtonFit {
    let most = column - EDGE - 1.;
    let room = 2. * space::S;
    if large + icon + 2. * space::L <= BUTTON[0] {
        ButtonFit {
            icon: true,
            large: true,
            width: BUTTON[0],
        }
    } else if large + icon + room <= most {
        // The wide column keeps one width, so the button never moves its
        // edge while its word changes.
        ButtonFit {
            icon: true,
            large: true,
            width: most,
        }
    } else if large + room <= most {
        ButtonFit {
            icon: false,
            large: true,
            width: (large + room).max(BUTTON[0]),
        }
    } else {
        ButtonFit {
            icon: false,
            large: false,
            width: (body + room).clamp(BUTTON[0], most),
        }
    }
}

impl Page<'_> {
    /// Whether words wait in the field.
    pub(in crate::windows_app::view) fn typed(self) -> bool {
        self.live
            .question
            .as_ref()
            .is_some_and(|question| question.input.read(self.cx).question_to_send().is_some())
    }

    pub(in crate::windows_app::view) fn deed(self) -> Deed {
        deed(self.typed(), self.live.answer_controls().stop)
    }

    /// The keys of Hint, when they are set.
    pub(super) fn hint_keys(self) -> Option<String> {
        self.live
            .hotkey
            .as_ref()
            .and(self.live.hotkey_chord)
            .and_then(hotkey::label)
    }

    /// Why nothing can be asked now, or `None` while it can.
    pub(super) fn blocker(self) -> Option<&'static str> {
        let live = self.live;
        let style = self.style;
        if live.can_request_answer() {
            return None;
        }
        Some(if live.broke_off() {
            style.t(NO_QUESTIONS.0, NO_QUESTIONS.1)
        } else if live.waits_for_resume() {
            style.t("Resume the meeting first", "Сначала продолжите встречу")
        } else if live.screen_blocks() {
            style.t(
                "Finish choosing a screen first",
                "Сначала завершите выбор экрана",
            )
        } else if live.saving {
            style.t(
                "Available after the file is saved",
                "Доступно после сохранения файла",
            )
        } else if live.cloud_audio == CloudAudio::Revoking {
            style.t(
                "Wait until cloud audio stops",
                "Дождитесь, пока отправка звука остановится",
            )
        } else {
            style.t(
                "Available while the meeting is listening",
                "Доступно, пока идёт встреча",
            )
        })
    }

    /// What the empty field says, and a short form for a narrow one.
    fn prompt(self) -> [String; 2] {
        let style = self.style;
        let same = |words: &str| [words.to_owned(), words.to_owned()];
        let pair = |whole: &str, short: &str| [whole.to_owned(), short.to_owned()];
        if self.live.waits_for_resume() {
            return pair(
                style.t(
                    "Paused. Resume to ask a question",
                    "Пауза. Продолжите встречу, чтобы спросить",
                ),
                style.t("Paused", "Пауза"),
            );
        }
        if self.live.broke_off() {
            return pair(
                style.t(NO_QUESTIONS.0, NO_QUESTIONS.1),
                style.t("Not available", "Недоступно"),
            );
        }
        if self.live.screen_blocks() {
            return same(style.t("Your question about the picture", "Ваш вопрос о кадре"));
        }
        if self.live.answer.controls.stop.is_some() {
            return pair(
                style.t(
                    "You can type your next question",
                    "Можно набрать следующий вопрос",
                ),
                style.t("Your next question", "Следующий вопрос"),
            );
        }
        let short = style.t("Ask anything", "Ваш вопрос");
        match self.hint_keys() {
            None => pair(
                style.t("Ask anything about this call", "Спросите о чём угодно"),
                short,
            ),
            Some(keys) if style.russian() => pair(
                &format!("Спросите о чём угодно или нажмите {keys} для подсказки"),
                short,
            ),
            Some(keys) => pair(&format!("Ask anything, or press {keys} for a hint"), short),
        }
    }

    /// The field. Its room is as wide as the page.
    pub(super) fn composer(self, window: &mut Window) -> Option<Div> {
        let question = self.live.question.as_ref()?;
        let theme = self.style.theme;
        let p = theme.palette;
        let scale = self.room.scale;
        let focus = question.input.focus_handle(self.cx);
        let lit = focus.is_focused(window);
        let room = f32::from(window.viewport_size().width)
            - 2. * freely_desktop::page::PANEL_INSET
            - LINE_START;
        let short = self.style.t("Question", "Вопрос");
        let least = words_width(short.into(), text::body(), window);
        let (column, worded) = placed_column(self.style.russian(), scale, least, room);
        let words = room - column;
        let prompt = question.input.read(self.cx).value().is_empty().then(|| {
            let [whole, short] = self.prompt();
            // The words are measured bold, which leaves a little room.
            let words = if words_width(whole.clone().into(), text::body(), window) <= words {
                whole
            } else if self.live.can_request_answer() && text_rows(&short, 0, words, window) > 1 {
                self.style.t("Question", "Вопрос").to_owned()
            } else {
                short
            };
            div()
                .absolute()
                .left(px(LINE_START))
                .right_0()
                .truncate()
                .text_color(theme.alpha(p.ink, if theme.contrast { 1. } else { 0.55 }))
                .child(words)
        });
        let name = self.style.t("Focus question", "Поле вопроса");
        let field = div()
            .id("focus-question")
            .relative()
            .flex()
            .flex_1()
            .items_center()
            .min_w_0()
            .h_full()
            .pl(px(LINE_START))
            .py(px(space::XS))
            .text_size(text::body())
            .line_height(rems(1.25))
            .text_color(rgb(p.ink))
            .cursor_text()
            // A press beside the line means the line.
            .on_mouse_down(
                MouseButton::Left,
                self.cx.listener(|view, _, window, cx| {
                    view.focus_question(window, cx);
                }),
            )
            // The words lie under the caret, so it blinks in front of them.
            .children(prompt)
            .child(div().flex_1().min_w_0().child(question.input.clone()))
            .when_some(self.frame, |field, frame| {
                field.child(frame.marker(Target::FocusQuestion, name.into(), None))
            });
        let height = if self.room.low() {
            HEIGHT[1]
        } else {
            HEIGHT[0]
        };
        Some(
            kit::field(theme, lit)
                .flex()
                .flex_none()
                .items_center()
                .min_h(px(height))
                .child(field)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_end()
                        .w(px(column))
                        .pr(px((EDGE * scale.min(1.3)).min(if self.room.low() {
                            space::S
                        } else {
                            EDGE * 1.3
                        })))
                        .child(self.composer_button(worded, window)),
                ),
        )
    }

    /// The button, with its word if it is `worded`.
    fn composer_button(self, worded: bool, window: &mut Window) -> Stateful<Div> {
        let theme = self.style.theme;
        let style = self.style;
        let scale = self.room.scale;
        let deed = self.deed();
        let blocker = self.blocker();
        let (en, ru) = quick_actions::HINT.label;
        let (word, name, reason) = match deed {
            Deed::Ask => {
                let word = style.t("Ask", "Спросить");
                (word, word.to_owned(), blocker)
            }
            Deed::Stop(_) => (
                style.t("Stop", "Остановить"),
                style.t(STOP.0, STOP.1).to_owned(),
                None,
            ),
            Deed::Hint => (style.t(en, ru), hint_label(self.live, style), blocker),
        };
        let sizes = [text::heading(), text::body()]
            .map(|size| words_width(word.into(), size, window) / scale);
        let icon = match deed {
            Deed::Ask => 0.,
            _ => 18. + space::S / scale,
        };
        let fit = button_fit(sizes, icon, column(style.russian(), scale));
        let width = if worded { fit.width * scale } else { ICON_ONLY };
        let (id, glyph, role) = match deed {
            Deed::Ask => ("ask", Icon::ArrowRight, Role::Primary),
            Deed::Stop(_) => ("answer-stop", Icon::Stop, Role::Secondary),
            // One filled action to a page: Resume and Try again come before a
            // hint.
            Deed::Hint if reason.is_some() || self.offers_another_try() => {
                (quick_actions::HINT.id, Icon::Hint, Role::Insight)
            }
            Deed::Hint => (quick_actions::HINT.id, Icon::Hint, Role::InsightPrimary),
        };
        let button = if !worded {
            kit::icon_button(id, glyph)
        } else if fit.icon && deed != Deed::Ask {
            kit::button(id, word).icon(glyph)
        } else {
            kit::button(id, word)
        }
        .role(role);
        let tip = match (deed, reason) {
            (_, Some(reason)) => format!("{word}\n{reason}"),
            (Deed::Ask, None) => format!("{word} · Enter"),
            _ => name.clone(),
        };
        let height = (BUTTON[1] * scale).min(TALLEST);
        let height = if self.room.low() {
            height.min(HEIGHT[1] - 10.)
        } else {
            height
        };
        let button = button
            .size(Size::Large)
            .disabled(reason.is_some())
            .build(theme)
            .w(px(width))
            .h(px(height))
            .min_h(px(height))
            .px_0()
            .rounded(px(radius::CONTROL + 2.))
            .text_size(if fit.large {
                text::heading()
            } else {
                text::body()
            })
            .when(deed == Deed::Hint, |button| {
                button.font_weight(FontWeight::SEMIBOLD)
            })
            .when(theme.contrast && reason.is_some(), |button| {
                button.text_color(rgb(theme.palette.disabled))
            })
            .tooltip(kit::tooltip(theme, tip))
            .relative();
        let target = match deed {
            Deed::Ask => Target::SendQuestion,
            Deed::Stop(_) => Target::StopAnswer,
            Deed::Hint => Target::Hint,
        };
        if let Some(reason) = reason {
            let name = format!("{name} · {reason}");
            return button.when_some(self.frame, |button, frame| {
                button.child(frame.disabled_marker(target, name))
            });
        }
        let button = self.act_once(button, move |view, window, cx| match deed {
            Deed::Ask => view.submit_question(cx),
            Deed::Stop(generation) => view.stop_answer(generation, cx),
            Deed::Hint => view.hint_in_place_of_stop(window, cx),
        });
        self.named(button, target, name)
    }

    /// Say, Clarify or Summary, or why it has to wait.
    pub(super) fn quick(
        self,
        action: QuickAction,
        button: kit::Button,
        name: &str,
    ) -> Stateful<Div> {
        let target = match action {
            QuickAction::Say => Target::Say,
            QuickAction::Clarify => Target::Clarify,
            _ => Target::Summary,
        };
        if let Some(reason) = self.blocker() {
            return self.waiting(button, target, name, reason);
        }
        let button = self.act_once(button.build(self.style.theme), move |view, _, cx| {
            view.request_quick_action(action, cx);
        });
        self.named(button, target, name)
            .tooltip(kit::tooltip(self.style.theme, name.to_owned()))
    }

    /// Opens the question about a screen.
    pub(super) fn screen_question(self, button: kit::Button, name: &str) -> Stateful<Div> {
        let theme = self.style.theme;
        let choice = Choice::Screen(screen_context::Action::Open);
        if let Some(reason) = self.blocker() {
            let label = format!("{name} · {reason}");
            return button
                .disabled(true)
                .build(theme)
                .tooltip(kit::tooltip(theme, format!("{name}\n{reason}")))
                .relative()
                .when_some(self.frame, |button, frame| {
                    button.child(frame.disabled_choice_marker(label, choice))
                });
        }
        self.choice(button.build(theme), name, choice)
            .tooltip(kit::tooltip(theme, name.to_owned()))
    }
}

/// The full name of the composer's Stop.
pub(in crate::windows_app::view) const STOP: (&str, &str) = ("Stop answer", "Остановить ответ");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_words_come_before_stopping_and_stopping_before_a_hint() {
        let answer = GenerationId::new();
        assert_eq!(deed(true, Some(answer)), Deed::Ask);
        assert_eq!(deed(false, Some(answer)), Deed::Stop(answer));
        assert_eq!(deed(false, None), Deed::Hint);
    }

    #[test]
    fn the_button_keeps_its_word_and_gives_up_the_icon_first() {
        // "Hint" and "Подсказать" at 100%, then a word that is too wide.
        let short = button_fit([31., 29.], 24., column(false, 1.));
        assert!(short.icon && short.large);
        assert_eq!(short.width, BUTTON[0]);
        let russian = button_fit([88., 82.], 24., column(true, 1.));
        assert!(russian.icon && russian.large);
        assert!(russian.width <= column(true, 1.) - EDGE);
        let narrow = button_fit([88., 82.], 24., column(true, 2.));
        assert!(!narrow.icon);
        assert!(narrow.width <= column(true, 2.) - EDGE);
    }

    #[test]
    fn the_button_leaves_the_question_a_field_in_the_smallest_window() {
        // "Вопрос" in a window 360 points wide, at 100% and at 200%.
        let room = 360. - 2. * freely_desktop::page::PANEL_INSET - LINE_START;
        assert_eq!(placed_column(true, 1., 52., room), (column(true, 1.), true));
        let (column, worded) = placed_column(true, 2., 104., room);
        assert!(!worded);
        assert!(room - column > 2. * 104.);
    }
}
