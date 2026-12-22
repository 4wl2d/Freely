//! Labels and availability shared by both native action menus.
use crate::answer_actions::{AnswerAction, DETAIL_REASON};
use crate::audio_actions::{PanelSource, SourceAction};
use crate::icons::Icon;
use crate::ui::quick_actions::{self, QuickAction};
use gpui::SharedString;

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
            Self::AI => ("AI answers", "Ответы ИИ"),
            Self::Sharing => ("Screen and sharing", "Экран и показ"),
            Self::Interface => ("View and settings", "Вид и настройки"),
            // End meeting stands alone under a divider, without a heading.
            Self::End => ("End meeting", "Завершение встречи"),
        }
    }

    // Match whole category names only. In particular, "AI" is a category
    // even though the same two letters occur inside "More detail".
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

/// The Settings sections as the Actions palette names them, in the Settings
/// window's order. Each name is the section name with a trailing ellipsis.
pub const SETTINGS_SECTIONS: [(&str, &str, &str, Icon); 7] = [
    (
        "General…",
        "Основные…",
        "interface shortcuts appearance size language opacity интерфейс клавиши вид размер язык прозрачность",
        Icon::Settings,
    ),
    (
        "Sound and transcription…",
        "Звук и расшифровка…",
        "sound speech microphone audio stt звук речь микрофон",
        Icon::Waveform,
    ),
    (
        "AI answers…",
        "Ответы ИИ…",
        "answer models ai connection provider модели ответов ии подключение",
        Icon::Hint,
    ),
    (
        "Context and instructions…",
        "Контекст и инструкции…",
        "profile профиль",
        Icon::Document,
    ),
    (
        "Privacy…",
        "Защита…",
        "sharing screen показ экран конфиденциальность",
        Icon::Shield,
    ),
    (
        "Diagnostics…",
        "Диагностика…",
        "report export отчёт",
        Icon::Pulse,
    ),
    (
        "About and updates…",
        "О Freely и обновления…",
        "version update release версия обновление выпуск",
        Icon::Info,
    ),
];

pub struct Row<T> {
    pub(super) group: Option<Group>,
    pub(super) name: (&'static str, &'static str),
    search_text: String,
    pub(super) action: Option<T>,
    pub(super) reason: (&'static str, &'static str),
    pub(super) icon: Option<Icon>,
    pub(super) detail: Option<(&'static str, &'static str)>,
    pub(super) shortcut: Option<SharedString>,
    pub(super) confirm: Option<Confirm>,
}

/// What a row that loses something asks before it runs.
#[derive(Clone, Copy)]
pub(super) struct Confirm {
    pub(super) question: (&'static str, &'static str),
    /// The word on the button that does it.
    pub(super) verb: (&'static str, &'static str),
}

impl<T> Row<T> {
    pub fn new(en: &'static str, ru: &'static str, aliases: &'static str, action: T) -> Self {
        Self {
            group: None,
            name: (en, ru),
            search_text: Self::keywords((en, ru), aliases),
            action: Some(action),
            reason: ("", ""),
            icon: None,
            detail: None,
            shortcut: None,
            confirm: None,
        }
    }

    pub fn group(mut self, group: Group) -> Self {
        self.group = Some(group);
        self
    }

    /// The leading glyph. Rows without one keep the same text column.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A few words at the end of the row, such as what a command changes.
    pub fn detail(mut self, en: &'static str, ru: &'static str) -> Self {
        self.detail = Some((en, ru));
        self
    }

    /// Ask in the row before it runs: the first press shows the question
    /// and what the command changes, and only a second one runs it.
    pub fn confirm(
        mut self,
        question: (&'static str, &'static str),
        verb: (&'static str, &'static str),
    ) -> Self {
        self.confirm = Some(Confirm { question, verb });
        self
    }

    /// More words the row is found by, such as an earlier name.
    pub fn alias(mut self, aliases: &str) -> Self {
        self.search_text.push(' ');
        self.search_text.push_str(&aliases.to_lowercase());
        self
    }

    /// Keys drawn as a keycap at the end of the row, in the platform's glyphs.
    pub fn shortcut(mut self, keys: impl Into<SharedString>) -> Self {
        self.shortcut = Some(keys.into());
        self
    }

    /// Keep the command visible but explain why it cannot run now.
    pub fn unavailable(mut self, en: &'static str, ru: &'static str) -> Self {
        self.action = None;
        self.reason = (en, ru);
        self
    }

    pub fn action(&self) -> Option<&T> {
        self.action.as_ref()
    }

    /// Two rows show and do the same thing.
    pub(super) fn same(&self, other: &Self) -> bool
    where
        T: PartialEq,
    {
        self.name == other.name
            && self.action == other.action
            && self.reason == other.reason
            && self.detail == other.detail
            && self.shortcut == other.shortcut
            && self.group == other.group
    }

    pub fn capture_privacy(enabled: bool, action: T) -> Self {
        let (en, ru, glyph) = if enabled {
            (
                "Turn off screen privacy",
                "Выключить защиту экрана",
                Icon::ShieldOff,
            )
        } else {
            (
                "Turn on screen privacy",
                "Включить защиту экрана",
                Icon::Shield,
            )
        };
        Self::new(
            en,
            ru,
            "privacy mode capture screenshot recording sharing защита конфиденциальность запись снимок",
            action,
        ).group(Group::Sharing).icon(glyph)
    }

    pub fn position(locked: bool, action: T) -> Self {
        let (en, ru, glyph) = if locked {
            ("Unlock position", "Разблокировать положение", Icon::Unlock)
        } else {
            ("Lock position", "Заблокировать положение", Icon::Lock)
        };
        Self::new(en, ru, "panel window drag resize панель окно", action)
            .group(Group::Interface)
            .icon(glyph)
    }

    pub fn end_meeting(action: T) -> Self {
        Self::new(
            "End meeting…",
            "Завершить встречу…",
            "save export finish сохранить завершение",
            action,
        )
        .group(Group::End)
        .icon(Icon::End)
    }

    pub fn answer_commands(get: impl Fn(AnswerAction) -> Option<T>) -> Vec<Self> {
        let frozen = get(AnswerAction::Unfreeze).is_some();
        let answered = get(AnswerAction::Copy).is_some();
        AnswerAction::ALL
            .into_iter()
            .filter(|action| {
                !matches!(
                    (action, frozen),
                    (AnswerAction::Freeze, true) | (AnswerAction::Unfreeze, false)
                )
            })
            .map(|action| Self {
                // Clear answer sits with the other answer commands; End
                // meeting is the only command in the final section.
                group: Some(Group::AI),
                name: action.name(),
                search_text: Self::keywords(
                    action.name(),
                    match action {
                        AnswerAction::Copy => "clipboard буфер",
                        AnswerAction::Freeze | AnswerAction::Unfreeze => "pin answer ответ",
                        AnswerAction::Detailed => "detailed answer expand details подробный ответ",
                        AnswerAction::Clear => "remove delete удалить",
                    },
                ),
                action: get(action),
                reason: if frozen {
                    ("Unpin first", "Сначала открепите ответ")
                } else if action == AnswerAction::Detailed {
                    DETAIL_REASON
                } else if answered {
                    // Its words can be copied after the meeting broke off.
                    (
                        "Available while the meeting is listening",
                        "Доступно, пока идёт встреча",
                    )
                } else {
                    ("No answer available", "Нет ответа")
                },
                // The same glyph as the answer tool for the same command.
                icon: Some(action.icon()),
                detail: None,
                shortcut: None,
                confirm: None,
            })
            .collect()
    }

    pub fn quick(command: impl Fn(quick_actions::QuickAction) -> T) -> impl Iterator<Item = Self> {
        quick_actions::ALL.into_iter().map(move |item| {
            let (en, ru) = item.label;
            let glyph = match item.action {
                QuickAction::Hint => Icon::Hint,
                QuickAction::Say => Icon::Say,
                QuickAction::Clarify => Icon::Clarify,
                QuickAction::Summary => Icon::Summary,
            };
            Self::new(en, ru, item.aliases, command(item.action))
                .group(Group::AI)
                .icon(glyph)
        })
    }

    pub fn stop_answer(action: T) -> Self {
        Self::new("Stop answer", "Остановить ответ", "cancel отмена", action)
            .group(Group::AI)
            .icon(Icon::Stop)
    }

    pub fn retry_answer(action: T) -> Self {
        Self::new(
            "Try the answer again",
            "Повторить ответ",
            "retry error ошибка",
            action,
        )
        .group(Group::AI)
        .icon(Icon::Retry)
    }

    pub fn source(source: PanelSource, operation: SourceAction, action: T) -> Self {
        let (en, ru) = operation.name(source);
        let glyph = match (source, operation) {
            (_, SourceAction::Retry) => Icon::Retry,
            (PanelSource::SystemAudio, SourceAction::Pause) => Icon::CallAudioOff,
            (PanelSource::SystemAudio, SourceAction::Resume) => Icon::CallAudio,
            (_, SourceAction::Pause) => Icon::MicrophoneOff,
            (_, SourceAction::Resume) => Icon::Microphone,
        };
        // People may look for the computer's sound or for the call's.
        let aliases = match (source, operation) {
            (PanelSource::SystemAudio, SourceAction::Retry) => {
                "retry reconnect capture computer call звук повторить компьютер звонок"
            }
            (_, SourceAction::Retry) => "retry reconnect capture звук повторить",
            (PanelSource::SystemAudio, _) => "capture mute computer call звук компьютер звонок",
            _ => "capture mute звук",
        };
        Self::new(en, ru, aliases, action)
            .group(Group::Audio)
            .icon(glyph)
    }

    /// Each row opens a Settings page, so its name ends with an ellipsis.
    /// Pass the sections in the Settings window's order: General, Sound and
    /// transcription, AI answers, Context and instructions, Privacy,
    /// Diagnostics, About and updates. The names match the Settings window
    /// on both platforms; the earlier names stay searchable.
    pub fn settings(sections: [T; 7]) -> impl Iterator<Item = Self> {
        SETTINGS_SECTIONS
            .into_iter()
            .zip(sections)
            .map(|((en, ru, aliases, glyph), action)| {
                Self::new(en, ru, aliases, action)
                    .group(Group::Interface)
                    .icon(glyph)
            })
    }

    fn keywords((en, ru): (&str, &str), aliases: &str) -> String {
        format!("{en} {ru} {aliases}").to_lowercase()
    }

    /// Every word of the query occurs in the row. Joining words such as
    /// "and" are skipped while other words remain, so an earlier name like
    /// "Interface and shortcuts" still finds its row.
    pub(super) fn matches(&self, query: &str) -> bool {
        const JOINING: [&str; 4] = ["and", "or", "и", "или"];
        let words: Vec<&str> = query.split_whitespace().collect();
        let meaningful: Vec<&str> = words
            .iter()
            .copied()
            .filter(|word| !JOINING.contains(word))
            .collect();
        let words = if meaningful.is_empty() {
            words
        } else {
            meaningful
        };
        words.iter().all(|term| self.search_text.contains(term))
    }
}
