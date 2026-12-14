//! Stateless text normalization and English request detection. The language
//! rules share material text with turn deduplication and generation watches.

use super::russian;
use crate::domain::QuestionTrigger;

pub struct IntentHeuristics;

impl IntentHeuristics {
    /// Ignore cosmetic punctuation while preserving technical operators,
    /// decimal numbers and identifier separators in both supported languages.
    pub fn material_text(text: &str) -> String {
        let lowercase;
        let text = if text.is_ascii() {
            text
        } else {
            lowercase = text.to_lowercase();
            &lowercase
        };
        let mut chars = text.chars().peekable();
        let mut out = String::with_capacity(text.len());
        let mut previous_word = false;
        let mut need_space = false;
        while let Some(c) = chars.next() {
            let word = c.is_alphanumeric();
            let keep =
                word || matches!(
                    c,
                    '=' | '<' | '>' | '+' | '*' | '/' | '%' | '&' | '|' | '^' | '~'
                ) || (c == '!' && chars.peek() == Some(&'='))
                    || (matches!(c, '.' | '-' | '_')
                        && previous_word
                        && chars.peek().is_some_and(|c| c.is_alphanumeric()));
            previous_word = word;
            if keep {
                if need_space && !out.is_empty() {
                    out.push(' ');
                }
                out.push(c.to_ascii_lowercase());
            }
            need_space = !keep;
        }
        out
    }

    pub fn classify(text: &str, has_antecedent: bool) -> Option<QuestionTrigger> {
        if !text.is_ascii() {
            // Russian indirect speech routinely puts a comma before the
            // question word. Only consider an independent sentence here.
            let end = text.trim().trim_end_matches(['.', '?', '!', ';']);
            let sentence = end.rsplit(['?', '!', ';', '\n']).next()?.trim();
            let sentence = sentence.rsplit(". ").next()?.trim();
            if matches!(sentence.chars().next(), Some('А'..='я' | 'Ё' | 'ё')) {
                return russian::classify(sentence, has_antecedent, text.trim_end().ends_with('?'));
            }
        }
        if let Some(trigger) = Self::classify_leading(text, has_antecedent) {
            return Some(trigger);
        }
        let mut clauses = text
            .split(|c: char| ",;.!?\n—".contains(c))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        clauses.next()?;
        let final_clause = clauses.next_back()?;
        Self::classify_leading(final_clause, has_antecedent)
    }

    fn classify_leading(text: &str, has_antecedent: bool) -> Option<QuestionTrigger> {
        let normalized = Self::material_text(text);
        // Ignore repeated politeness markers without recursively normalizing
        // a potentially long transcript.
        let prompt = normalized.trim_start_matches("please ");
        let mut words = prompt.split_whitespace();
        let first = words.next()?;
        let second = words.next();
        let has_third = words.next().is_some();
        let has_fourth = words.next().is_some();

        if has_antecedent
            && matches!(
                prompt,
                "why" | "why not" | "how so" | "what else" | "what next" | "and then"
            )
        {
            return Some(QuestionTrigger::FollowUp);
        }
        if has_third && !has_fourth && matches!(second, Some("vs" | "versus")) {
            return Some(QuestionTrigger::Imperative);
        }
        if prompt.starts_with("difference between ") && has_fourth {
            return Some(QuestionTrigger::Imperative);
        }
        if second.is_some()
            && matches!(
                first,
                "explain"
                    | "compare"
                    | "describe"
                    | "implement"
                    | "design"
                    | "write"
                    | "demonstrate"
                    | "outline"
                    | "discuss"
            )
        {
            return Some(QuestionTrigger::Imperative);
        }
        if !has_third {
            return None;
        }
        const FOLLOWUPS: [&str; 12] = [
            "and what",
            "what about",
            "how about",
            "now assume",
            "now suppose",
            "and if",
            "but what",
            "would your previous",
            "would that",
            "does that",
            "could that",
            "what if",
        ];

        if has_antecedent
            && FOLLOWUPS.iter().any(|prefix| {
                prompt
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
            })
        {
            return Some(QuestionTrigger::FollowUp);
        }
        if matches!(
            first,
            "what" | "why" | "how" | "when" | "where" | "which" | "who"
        ) {
            return Some(QuestionTrigger::Interrogative);
        }
        if matches!(
            first,
            "can"
                | "could"
                | "would"
                | "should"
                | "will"
                | "do"
                | "does"
                | "did"
                | "is"
                | "are"
                | "have"
                | "has"
        ) && matches!(
            second,
            Some(
                "you"
                    | "we"
                    | "i"
                    | "it"
                    | "this"
                    | "that"
                    | "there"
                    | "the"
                    | "a"
                    | "an"
                    | "your"
                    | "our"
                    | "these"
                    | "those"
            )
        ) {
            return Some(QuestionTrigger::Interrogative);
        }
        if matches!(first, "show" | "tell" | "walk") {
            return Some(QuestionTrigger::Imperative);
        }
        None
    }
}
