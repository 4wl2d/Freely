//! The displayed answer is distinct from the latest question, draft and any
//! replacement streaming behind a pinned answer. The wire still calls a
//! pinned answer "frozen"; only the visible words say Pin.
use crate::icons::Icon;
use freely_llm::AnswerFailure;
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerAction {
    Copy,
    Freeze,
    Unfreeze,
    Detailed,
    Clear,
}

pub fn frozen_status(new_answer_available: bool) -> (&'static str, &'static str) {
    if new_answer_available {
        (
            "Pinned · New answer available",
            "Закреплён · Есть новый ответ",
        )
    } else {
        ("Answer pinned", "Ответ закреплён")
    }
}

/// Why More detail stays off for an answer that will never have it.
pub const DETAIL_REASON: (&str, &str) = (
    "Only for answers and hints that are not detailed yet",
    "Только для ответов и подсказок, которые ещё не подробные",
);

/// Words for a failed answer. They cross the process border in English. What
/// only a provider can have said stays in its words, with a first sentence
/// that says so.
pub fn failure_text(error: &str, russian: bool) -> String {
    if !russian {
        return error.to_owned();
    }
    error.lines().map(in_russian).collect::<Vec<_>>().join("\n")
}

fn in_russian(line: &str) -> Cow<'_, str> {
    const OWN: [(&str, &str); 6] = [
        (
            freely_app::CONVERSATION_CHANGED,
            "Транскрипт изменился, пока готовился ответ. Попробуйте ещё раз.",
        ),
        (
            freely_app::LOCAL_SERVER_STOPPED,
            "Запустите выбранный локальный сервер и попробуйте ещё раз.",
        ),
        (
            freely_core::QUESTION_TOO_LONG,
            "Вопрос слишком длинный. Сократите его и спросите ещё раз.",
        ),
        (
            freely_core::NO_ROOM_FOR_QUESTION,
            "В пределах этого подключения нет места для вопроса. Сократите его и спросите ещё раз.",
        ),
        (
            freely_core::NO_ROOM_FOR_CONTEXT,
            "Заметки и разговор не помещаются в эту модель. Сократите заметки к встрече и спросите ещё раз.",
        ),
        (
            "Select a screen and confirm sharing a frame for this question.",
            "Выберите экран и разрешите отправить кадр для этого вопроса.",
        ),
    ];
    let named = AnswerFailure::ALL.map(AnswerFailure::words);
    if let Some((_, russian)) = OWN
        .into_iter()
        .chain(named)
        .find(|(english, _)| line.contains(english))
    {
        return russian.into();
    }
    if line.contains(freely_app::RECONNECT_LATER) {
        return "Сервис отказал в доступе. Подключите его заново в настройках после встречи."
            .into();
    }
    let translated = line.is_empty() || line.chars().any(|letter| ('а'..='я').contains(&letter));
    if translated {
        line.into()
    } else {
        format!("Что-то пошло не так. Подробности: {line}").into()
    }
}

/// Whether the failure is about reaching the service, so the network of this
/// computer is the place to look. The error is the one that arrived, before
/// [`failure_text`].
pub fn connection_failed(error: &str) -> bool {
    AnswerFailure::named(error).is_some_and(AnswerFailure::is_about_the_network)
}

impl AnswerAction {
    pub const ALL: [Self; 5] = [
        Self::Copy,
        Self::Freeze,
        Self::Unfreeze,
        Self::Detailed,
        Self::Clear,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Copy => "answer-copy",
            Self::Freeze => "answer-freeze",
            Self::Unfreeze => "answer-unfreeze",
            Self::Detailed => "answer-detailed",
            Self::Clear => "answer-clear",
        }
    }

    pub fn name(self) -> (&'static str, &'static str) {
        match self {
            Self::Copy => ("Copy answer", "Копировать ответ"),
            Self::Freeze => ("Pin answer", "Закрепить ответ"),
            Self::Unfreeze => ("Unpin answer", "Открепить ответ"),
            Self::Detailed => ("More detail", "Подробнее"),
            Self::Clear => ("Clear answer", "Очистить ответ"),
        }
    }

    /// The one glyph for each command, on the answer toolbar and in the
    /// Actions palette on both platforms. None of them is shared with an
    /// unrelated command.
    pub fn icon(self) -> Icon {
        match self {
            Self::Copy => Icon::Copy,
            Self::Freeze | Self::Unfreeze => Icon::Pin,
            Self::Detailed => Icon::MoreDetail,
            Self::Clear => Icon::Trash,
        }
    }

    pub fn available(self, text: &str, frozen: bool, can_detail: bool) -> bool {
        match self {
            Self::Copy => !text.trim().is_empty(),
            Self::Freeze => !frozen && !text.trim().is_empty(),
            Self::Unfreeze => frozen,
            Self::Detailed => !frozen && can_detail && !text.trim().is_empty(),
            Self::Clear => !frozen,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AnswerAction;

    #[test]
    fn frozen_answers_cannot_replace_or_clear_a_hidden_generation() {
        let actions = AnswerAction::ALL
            .into_iter()
            .filter(|action| action.available("First answer", true, true))
            .collect::<Vec<_>>();
        assert_eq!(actions, [AnswerAction::Copy, AnswerAction::Unfreeze]);
        assert!(AnswerAction::Unfreeze.available("", true, false));
    }

    #[test]
    fn only_the_owner_can_offer_a_new_detailed_request() {
        assert!(!AnswerAction::Detailed.available("Completed", false, false));
        assert!(!AnswerAction::Detailed.available("   ", false, true));
        assert!(AnswerAction::Detailed.available("Completed", false, true));
        assert!(AnswerAction::Copy.available("Partial", false, false));
        assert!(AnswerAction::Freeze.available("Partial", false, false));
        assert!(!AnswerAction::Copy.available("", false, false));
    }

    #[test]
    fn a_failure_is_explained_in_the_interface_language() {
        use freely_llm::AnswerFailure;
        let text = |error: &str| super::failure_text(error, true);
        let changed = freely_app::CONVERSATION_CHANGED;
        assert_eq!(super::failure_text(changed, false), changed);
        // The host may put a warning of its own before the answer's error.
        assert!(
            text(&format!("Не удалось\n{changed}")).starts_with("Не удалось\nТранскрипт изменился")
        );
        for failure in AnswerFailure::ALL {
            let (english, russian) = failure.words();
            assert_eq!(text(english), russian);
            assert_eq!(super::failure_text(english, false), english);
        }
        let denied = format!("OpenAI denied access. {}", freely_app::RECONNECT_LATER);
        assert!(text(&denied).starts_with("Сервис отказал в доступе."));
        // What only the service knows keeps its words after a sentence that
        // anyone can read.
        assert_eq!(
            text("Quota 7 exceeded"),
            "Что-то пошло не так. Подробности: Quota 7 exceeded"
        );
    }

    #[test]
    fn the_network_is_blamed_only_for_a_lost_connection() {
        use freely_llm::AnswerFailure::*;
        for (failure, network) in [
            (BrokeOff, true),
            (Offline, true),
            (Stalled, true),
            (Late, false),
            (Busy, false),
            (LocalBrokeOff, false),
        ] {
            assert_eq!(super::connection_failed(failure.words().0), network);
        }
    }

    #[test]
    fn visible_words_say_pin_while_ids_keep_the_wire_name() {
        assert_eq!(
            AnswerAction::Freeze.name(),
            ("Pin answer", "Закрепить ответ")
        );
        assert_eq!(
            AnswerAction::Unfreeze.name(),
            ("Unpin answer", "Открепить ответ")
        );
        assert_eq!(AnswerAction::Freeze.id(), "answer-freeze");
        assert_eq!(AnswerAction::Unfreeze.id(), "answer-unfreeze");
        assert_eq!(super::frozen_status(false).0, "Answer pinned");
    }
}
