//! Labels and availability shared by both native action menus.
use crate::answer_actions::AnswerAction;
use crate::audio_actions::{PanelSource, SourceAction};
use crate::ui::quick_actions;

pub struct Row<T> {
    pub(super) name: (&'static str, &'static str),
    search_text: String,
    pub(super) action: Option<T>,
    pub(super) reason: (&'static str, &'static str),
}

impl<T> Row<T> {
    pub fn new(en: &'static str, ru: &'static str, aliases: &'static str, action: T) -> Self {
        Self {
            name: (en, ru),
            search_text: Self::keywords((en, ru), aliases),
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
            Self::new(en, ru, item.aliases, command(item.action))
        })
    }

    pub fn stop_answer(action: T) -> Self {
        Self::new("Stop answer", "Остановить ответ", "cancel отмена", action)
    }

    pub fn retry_answer(action: T) -> Self {
        Self::new(
            "Retry answer",
            "Повторить ответ",
            "error try again ошибка",
            action,
        )
    }

    pub fn source(source: PanelSource, operation: SourceAction, action: T) -> Self {
        let (en, ru) = operation.name(source);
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

    fn keywords((en, ru): (&str, &str), aliases: &str) -> String {
        format!("{en} {ru} {aliases}").to_lowercase()
    }

    pub(super) fn matches(&self, query: &str) -> bool {
        query
            .split_whitespace()
            .all(|term| self.search_text.contains(term))
    }
}
