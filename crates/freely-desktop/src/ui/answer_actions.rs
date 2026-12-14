//! The displayed answer is distinct from the latest question, draft and any
//! replacement streaming behind a frozen answer.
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
            "Frozen · New answer available",
            "Закреплено · Есть новый ответ",
        )
    } else {
        ("Answer frozen", "Ответ закреплён")
    }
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
            Self::Freeze => ("Freeze", "Закрепить"),
            Self::Unfreeze => ("Unfreeze", "Открепить"),
            Self::Detailed => ("Detailed answer", "Подробный ответ"),
            Self::Clear => ("Clear answer", "Очистить ответ"),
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
}
