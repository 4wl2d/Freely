//! One ordering and translation for the action menu and both meeting panels.
//! The Mac panel sends a host command. The Windows panel calls the coordinator
//! adapter directly. Keep their wire representations at the process boundary.

#[cfg(target_os = "windows")]
pub(super) use freely_app::QuickAction;
#[cfg(target_os = "macos")]
pub(super) use freely_mac_host::protocol::MeetingQuickAction as QuickAction;

use crate::icons::Icon;

pub struct QuickControl {
    pub id: &'static str,
    pub action: QuickAction,
    pub label: (&'static str, &'static str),
    /// The same command in a word, for narrow toolbars.
    pub short: (&'static str, &'static str),
    pub icon: Icon,
    pub(super) aliases: &'static str,
}

/// The control painted for a quick action.
pub fn control(action: QuickAction) -> &'static QuickControl {
    ALL.iter()
        .find(|item| item.action == action)
        .unwrap_or(&HINT)
}

pub const HINT: QuickControl = QuickControl {
    id: "quick-hint",
    action: QuickAction::Hint,
    label: ("Hint", "Подсказать"),
    short: ("Hint", "Подсказать"),
    icon: Icon::Hint,
    aliases: "answer ответ",
};

pub const ALL: [QuickControl; 4] = [
    HINT,
    QuickControl {
        id: "quick-say",
        action: QuickAction::Say,
        label: ("What to say", "Что сказать"),
        short: ("Say", "Сказать"),
        icon: Icon::Say,
        aliases: "reply ответ",
    },
    QuickControl {
        id: "quick-clarify",
        action: QuickAction::Clarify,
        label: ("Clarify", "Уточнить"),
        short: ("Clarify", "Уточнить"),
        icon: Icon::Clarify,
        aliases: "question вопрос",
    },
    QuickControl {
        id: "quick-summary",
        action: QuickAction::Summary,
        label: ("Summary · 5 min", "Итоги · 5 мин"),
        short: ("Summary", "Итоги"),
        icon: Icon::Summary,
        aliases: "recap сводка",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action_menu::{Effect, Input, Menu, Row};

    #[test]
    fn bilingual_search_invokes_the_command_painted_on_each_button() {
        for (query, expected) in [
            ("подсказ", QuickAction::Hint),
            ("reply", QuickAction::Say),
            ("уточнить", QuickAction::Clarify),
            ("recap", QuickAction::Summary),
        ] {
            let mut menu = Menu::new(Row::quick(|action| action).collect(), false);
            menu.input(Input::Type(query.to_owned()));
            assert_eq!(menu.input(Input::Enter), Effect::Invoke(expected));
        }
    }
}
