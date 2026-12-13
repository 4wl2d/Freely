//! A transient menu. Search edits never enter a meeting draft or the saved panel snapshot.
use crate::answer_actions::AnswerAction;
use gpui::{div, prelude::*, px, rgb, rgba, App, Div, MouseButton, ScrollHandle, Window};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum Input {
    Toggle,
    Dismiss,
    Previous,
    Next,
    Backspace,
    Type(String),
    Enter,
    Click(Uuid, usize),
}

pub struct Row<T> {
    name: (&'static str, &'static str),
    aliases: &'static str,
    action: Option<T>,
    reason: (&'static str, &'static str),
}

impl<T> Row<T> {
    pub fn new(en: &'static str, ru: &'static str, aliases: &'static str, action: T) -> Self {
        Self {
            name: (en, ru),
            aliases,
            action: Some(action),
            reason: ("", ""),
        }
    }

    pub fn position(locked: bool, action: T) -> Self {
        let (en, ru) = if locked {
            ("Unlock position", "Разблокировать положение")
        } else {
            ("Lock position", "Заблокировать положение")
        };
        Self::new(en, ru, "panel window drag resize панель окно", action)
    }

    pub fn answer_commands(get: impl Fn(AnswerAction) -> Option<T>) -> Vec<Self> {
        let frozen = get(AnswerAction::Unfreeze).is_some();
        AnswerAction::ALL
            .into_iter()
            .filter(|action| {
                !matches!(
                    (action, frozen),
                    (AnswerAction::Freeze, true) | (AnswerAction::Unfreeze, false)
                )
            })
            .map(|action| Self {
                name: action.name(),
                aliases: match action {
                    AnswerAction::Copy => "clipboard буфер",
                    AnswerAction::Freeze | AnswerAction::Unfreeze => "pin answer ответ",
                    AnswerAction::Detailed => "expand details подробнее",
                    AnswerAction::Clear => "remove delete удалить",
                },
                action: get(action),
                reason: if frozen {
                    ("Unfreeze first", "Сначала открепите ответ")
                } else if action == AnswerAction::Detailed {
                    (
                        "Requires a question with an answer",
                        "Нужен вопрос с ответом",
                    )
                } else {
                    ("No answer available", "Нет ответа")
                },
            })
            .collect()
    }

    pub fn quick(actions: [T; 4]) -> impl Iterator<Item = Self> {
        [
            ("Hint", "Подсказать", "answer ответ"),
            ("What to say", "Что сказать", "reply ответ"),
            ("Clarify", "Уточнить", "question вопрос"),
            ("Summary · 5 min", "Итоги · 5 мин", "recap сводка"),
        ]
        .into_iter()
        .zip(actions)
        .map(|((en, ru, aliases), action)| Self::new(en, ru, aliases, action))
    }

    pub fn source(mic: bool, pause: bool, action: T) -> Self {
        let (en, ru) = match (mic, pause) {
            (true, true) => ("Pause microphone", "Приостановить микрофон"),
            (true, false) => ("Resume microphone", "Возобновить микрофон"),
            (false, true) => ("Pause computer audio", "Приостановить звук компьютера"),
            (false, false) => ("Resume computer audio", "Возобновить звук компьютера"),
        };
        Self::new(en, ru, "capture mute звук", action)
    }

    pub fn settings(sections: [T; 6]) -> impl Iterator<Item = Self> {
        [
            (
                "Sound and speech",
                "Звук и речь",
                "microphone audio stt микрофон",
            ),
            (
                "Answer models",
                "Модели ответов",
                "ai connection provider ии",
            ),
            (
                "Context and instructions",
                "Контекст и инструкции",
                "profile профиль",
            ),
            (
                "Interface and shortcuts",
                "Интерфейс и клавиши",
                "appearance size размер",
            ),
            (
                "Privacy",
                "Конфиденциальность",
                "sharing screen показ экран",
            ),
            ("Diagnostics", "Диагностика", "report export отчёт"),
        ]
        .into_iter()
        .zip(sections)
        .map(|((en, ru, aliases), action)| Self::new(en, ru, aliases, action))
    }

    fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let search = format!("{} {} {}", self.name.0, self.name.1, self.aliases).to_lowercase();
        query.split_whitespace().all(|term| search.contains(term))
    }
}

#[derive(Clone, Copy)]
pub struct Colors {
    pub panel: u32,
    pub ink: u32,
    pub muted: u32,
    pub accent: u32,
}

pub struct Menu<T> {
    id: Uuid,
    rows: Vec<Row<T>>,
    matches: Vec<usize>,
    selected: usize,
    query: String,
    russian: bool,
    scroll: ScrollHandle,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect<T> {
    Stay,
    Close,
    Invoke(T),
}

impl<T: Copy> Menu<T> {
    pub fn new(rows: Vec<Row<T>>, russian: bool) -> Self {
        Self {
            id: Uuid::new_v4(),
            selected: 0,
            query: String::new(),
            matches: (0..rows.len()).collect(),
            rows,
            russian,
            scroll: ScrollHandle::new(),
        }
    }

    fn label(&self, (en, ru): (&'static str, &'static str)) -> &'static str {
        if self.russian {
            ru
        } else {
            en
        }
    }

    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        self.matches = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.matches(&query).then_some(index))
            .collect();
        self.selected = 0;
    }

    pub fn input(&mut self, input: Input) -> Effect<T> {
        let count = self.matches.len();
        match input {
            Input::Toggle | Input::Dismiss => return Effect::Close,
            Input::Previous if count > 0 => self.selected = (self.selected + count - 1) % count,
            Input::Next if count > 0 => self.selected = (self.selected + 1) % count,
            Input::Type(text) => {
                for ch in text.chars().filter(|c| !c.is_control()) {
                    if self.query.len() + ch.len_utf8() > 128 {
                        break;
                    }
                    self.query.push(ch);
                }
                self.filter();
            }
            Input::Backspace => {
                self.query.pop();
                self.filter();
            }
            Input::Enter if count > 0 => return self.run(self.matches[self.selected]),
            Input::Click(id, index) if id == self.id && self.matches.contains(&index) => {
                return self.run(index);
            }
            _ => return Effect::Stay,
        }
        self.scroll.scroll_to_item(self.selected);
        Effect::Stay
    }

    fn run(&self, index: usize) -> Effect<T> {
        self.rows[index].action.map_or(Effect::Stay, Effect::Invoke)
    }

    pub fn filter_text(&self) -> String {
        if self.query.is_empty() {
            self.label(("Search actions", "Поиск действий")).into()
        } else {
            self.query.clone()
        }
    }

    pub fn selection_text(&self) -> String {
        match self.matches.get(self.selected) {
            Some(&i) => {
                let row = &self.rows[i];
                let mut value = format!(
                    "{} · {} / {}",
                    self.label(row.name),
                    self.selected + 1,
                    self.matches.len()
                );
                if row.action.is_none() {
                    value.push_str(" · ");
                    value.push_str(self.label(row.reason));
                }
                value
            }
            None => self
                .label(("No matching actions", "Ничего не найдено"))
                .into(),
        }
    }

    pub fn render(
        &self,
        window: &Window,
        colors: Colors,
        send: impl Fn(Input, &mut Window, &mut App) + Clone + 'static,
    ) -> Div {
        let id = self.id;
        let viewport = window.viewport_size();
        let width = (window.rem_size() * 21.25).min(viewport.width - px(24.));
        let height = px(360.).min(viewport.height - px(24.));
        let close = send.clone();
        let dismiss = send.clone();
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(rgba(0x00000044))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                dismiss(Input::Dismiss, window, cx);
            })
            .child(
                div()
                    .absolute()
                    .right(px(12.))
                    .bottom(px(12.))
                    .w(width)
                    .h(height)
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(colors.panel))
                    .text_color(rgb(colors.ink))
                    .border_1()
                    .border_color(rgb(colors.muted))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px_3()
                            .py_2()
                            .flex_none()
                            .border_b_1()
                            .border_color(rgb(colors.muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgb(colors.accent))
                                    .child(self.filter_text()),
                            )
                            .child(
                                div()
                                    .id("actions-dismiss")
                                    .cursor_pointer()
                                    .px_2()
                                    .child("Esc")
                                    .on_click(move |_, window, cx| {
                                        close(Input::Dismiss, window, cx)
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("actions-list")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .when(self.matches.is_empty(), |list| {
                                list.child(div().p_3().child(self.selection_text()))
                            })
                            .children(self.matches.iter().enumerate().map(|(position, &index)| {
                                let row = &self.rows[index];
                                let send = send.clone();
                                let selected = position == self.selected;
                                div()
                                    .id(("action-row", index))
                                    .px_3()
                                    .py_1()
                                    .when(selected, |item| {
                                        item.bg(rgb(colors.accent)).text_color(rgb(colors.panel))
                                    })
                                    .child(div().child(self.label(row.name)))
                                    .when(row.action.is_none(), |item| {
                                        item.child(
                                            div()
                                                .text_sm()
                                                .when(!selected, |d| {
                                                    d.text_color(rgb(colors.muted))
                                                })
                                                .child(self.label(row.reason)),
                                        )
                                    })
                                    .when(row.action.is_some(), |item| {
                                        item.cursor_pointer()
                                            .hover(move |style| style.underline())
                                            .on_click(move |_, window, cx| {
                                                send(Input::Click(id, index), window, cx)
                                            })
                                    })
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions() -> Menu<u8> {
        Menu::new(
            vec![
                Row::new("Pause microphone", "Пауза микрофона", "mute", 1),
                Row::new("Pause computer audio", "Пауза звука", "mute", 2),
            ],
            true,
        )
    }

    #[test]
    fn filtering_and_navigation_use_only_visible_rows() {
        let mut menu = actions();
        menu.input(Input::Previous);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(2));
        menu.input(Input::Type("mute МИКР".into()));
        menu.input(Input::Next);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
        menu.input(Input::Type("Я".into()));
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        menu.input(Input::Backspace);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
        assert_eq!(menu.input(Input::Dismiss), Effect::Close);
    }

    #[test]
    fn clicks_cannot_activate_a_replaced_menu_or_a_filtered_out_action() {
        let mut menu = actions();
        assert_eq!(menu.input(Input::Click(actions().id, 1)), Effect::Stay);
        menu.input(Input::Type("microphone".into()));
        assert_eq!(menu.input(Input::Click(menu.id, 1)), Effect::Stay);
        assert_eq!(menu.input(Input::Click(menu.id, 0)), Effect::Invoke(1));
    }

    #[test]
    fn unavailable_commands_explain_why_and_refuse_activation() {
        let mut menu = Menu::new(Row::<()>::answer_commands(|_| None), false);
        assert!(menu.selection_text().contains("No answer available"));
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        assert_eq!(menu.input(Input::Click(menu.id, 0)), Effect::Stay);
    }
}
