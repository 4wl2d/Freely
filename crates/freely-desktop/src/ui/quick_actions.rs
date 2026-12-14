//! One ordering and translation for the action menu and both meeting panels.
//! The Mac panel sends a host command. The Windows panel calls the coordinator
//! adapter directly. Keep their wire representations at the process boundary.

#[cfg(target_os = "windows")]
pub(super) use freely_app::QuickAction;
#[cfg(target_os = "macos")]
pub(super) use freely_mac_host::protocol::MeetingQuickAction as QuickAction;

pub struct QuickControl {
    pub id: &'static str,
    pub action: QuickAction,
    pub label: (&'static str, &'static str),
    pub(super) aliases: &'static str,
}

pub const HINT: QuickControl = QuickControl {
    id: "quick-hint",
    action: QuickAction::Hint,
    label: ("Hint", "Подсказать"),
    aliases: "answer ответ",
};

pub const ALL: [QuickControl; 4] = [
    HINT,
    QuickControl {
        id: "quick-say",
        action: QuickAction::Say,
        label: ("What to say", "Что сказать"),
        aliases: "reply ответ",
    },
    QuickControl {
        id: "quick-clarify",
        action: QuickAction::Clarify,
        label: ("Clarify", "Уточнить"),
        aliases: "question вопрос",
    },
    QuickControl {
        id: "quick-summary",
        action: QuickAction::Summary,
        label: ("Summary · 5 min", "Итоги · 5 мин"),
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
