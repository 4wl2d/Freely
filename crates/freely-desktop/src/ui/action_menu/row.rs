//! Labels and availability shared by both native action menus.
use crate::answer_actions::AnswerAction;
use crate::audio_actions::{PanelSource, SourceAction};
use crate::ui::quick_actions;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Session,
    Audio,
    AI,
    Sharing,
    Interface,
    End,
}

impl Group {
    pub(super) fn title(self) -> (&'static str, &'static str) {
        match self {
            Self::Session => ("Meeting", "Встреча"),
            Self::Audio => ("Audio", "Звук"),
            Self::AI => ("AI and answers", "ИИ и ответы"),
            Self::Sharing => ("Screen and sharing", "Экран и показ"),
            Self::Interface => ("View and settings", "Вид и настройки"),
            Self::End => ("Finish", "Завершение"),
        }
    }

    // Match whole category names only. In particular, "AI" is a category
    // even though the same two letters occur inside "Detailed answer".
    pub(super) fn search(query: &str) -> Option<Self> {
        if query.is_empty() {
            return None;
        }
        // "Finish" is an alias for End meeting and its confirmation.
        // A section lookup must never select Clear answer instead.
        [
            (Self::Session, ""),
            (Self::Audio, ""),
            (Self::AI, "ai answers ии ответы"),
            (Self::Sharing, "screen sharing capture экран показ захват"),
            (
                Self::Interface,
                "view settings preferences interface вид настройки параметры интерфейс",
            ),
        ]
        .into_iter()
        .find_map(|(group, aliases)| {
            let (en, ru) = group.title();
            (en.eq_ignore_ascii_case(query)
                || ru.to_lowercase() == query
                || aliases.split_whitespace().any(|term| term == query))
            .then_some(group)
        })
    }
}

pub struct Row<T> {
    pub(super) group: Option<Group>,
    pub(super) name: (&'static str, &'static str),
    search_text: String,
    pub(super) action: Option<T>,
    pub(super) reason: (&'static str, &'static str),
}

impl<T> Row<T> {
    pub fn new(en: &'static str, ru: &'static str, aliases: &'static str, action: T) -> Self {
        Self {
            group: None,
            name: (en, ru),
            search_text: Self::keywords((en, ru), aliases),
            action: Some(action),
            reason: ("", ""),
        }
    }

    pub fn group(mut self, group: Group) -> Self {
        self.group = Some(group);
        self
    }

    pub fn capture_privacy(enabled: bool, action: T) -> Self {
        let (en, ru) = if enabled {
            ("Turn off screen privacy", "Выключить защиту экрана")
        } else {
            ("Turn on screen privacy", "Включить защиту экрана")
        };
        Self::new(
            en,
            ru,
            "privacy mode capture screenshot recording sharing защита конфиденциальность запись снимок",
            action,
        ).group(Group::Sharing)
    }

    pub fn position(locked: bool, action: T) -> Self {
        let (en, ru) = if locked {
            ("Unlock position", "Разблокировать положение")
        } else {
            ("Lock position", "Заблокировать положение")
        };
        Self::new(en, ru, "panel window drag resize панель окно", action).group(Group::Interface)
    }

    pub fn end_meeting(action: T) -> Self {
        Self::new(
            "End meeting…",
            "Завершить встречу…",
            "save export finish сохранить завершение",
            action,
        )
        .group(Group::End)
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
                group: Some(if action == AnswerAction::Clear {
                    Group::End
                } else {
                    Group::AI
                }),
                name: action.name(),
                search_text: Self::keywords(
                    action.name(),
                    match action {
                        AnswerAction::Copy => "clipboard буфер",
                        AnswerAction::Freeze | AnswerAction::Unfreeze => "pin answer ответ",
                        AnswerAction::Detailed => "expand details подробнее",
                        AnswerAction::Clear => "remove delete удалить",
                    },
                ),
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

    pub fn quick(command: impl Fn(quick_actions::QuickAction) -> T) -> impl Iterator<Item = Self> {
        quick_actions::ALL.into_iter().map(move |item| {
            let (en, ru) = item.label;
            Self::new(en, ru, item.aliases, command(item.action)).group(Group::AI)
        })
    }

    pub fn stop_answer(action: T) -> Self {
        Self::new("Stop answer", "Остановить ответ", "cancel отмена", action).group(Group::AI)
    }

    pub fn retry_answer(action: T) -> Self {
        Self::new(
            "Retry answer",
            "Повторить ответ",
            "error try again ошибка",
            action,
        )
        .group(Group::AI)
    }

    pub fn source(source: PanelSource, operation: SourceAction, action: T) -> Self {
        let (en, ru) = operation.name(source);
        Self::new(en, ru, "capture mute звук", action).group(Group::Audio)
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
        .map(|((en, ru, aliases), action)| {
            Self::new(en, ru, aliases, action).group(Group::Interface)
        })
    }

    fn keywords((en, ru): (&str, &str), aliases: &str) -> String {
        format!("{en} {ru} {aliases}").to_lowercase()
    }

    pub(super) fn matches(&self, query: &str) -> bool {
        query
            .split_whitespace()
            .all(|term| self.search_text.contains(term))
    }
}
