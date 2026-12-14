//! Russian direct requests, short follow-ups, and exclusions for indirect speech.

use super::IntentHeuristics;
use crate::domain::QuestionTrigger;

pub(super) fn classify(
    sentence: &str,
    has_antecedent: bool,
    question_mark: bool,
) -> Option<QuestionTrigger> {
    let normalized = IntentHeuristics::material_text(sentence);
    let prompt = normalized
        .strip_prefix("пожалуйста ")
        .unwrap_or(&normalized);
    let continuation = prompt.strip_prefix("а ");
    let prompt = continuation.unwrap_or(prompt);
    if matches!(
        prompt,
        "почему"
            | "зачем"
            | "как так"
            | "почему нет"
            | "что дальше"
            | "что ещё"
            | "что еще"
    ) || (continuation.is_some() && prompt.starts_with("если "))
    {
        return has_antecedent.then_some(QuestionTrigger::FollowUp);
    }
    if has_antecedent
        && (prompt.starts_with("что если ")
            || prompt.starts_with("как насчёт ")
            || prompt.starts_with("как насчет "))
    {
        return Some(QuestionTrigger::FollowUp);
    }

    let mut words = prompt.split_whitespace();
    let first = words.next()?;
    let second = words.next()?;
    let third = words.next();
    // Frequent discourse markers, subordinate clauses and rhetorical
    // questions can look like requests even with accurate punctuation.
    if matches!(
        (first, second),
        (
            "как",
            "только" | "обычно" | "правило" | "раз" | "минимум" | "известно" | "и"
        ) | ("что", "касается" | "ж" | "же" | "тут")
            | ("кто", "бы" | "же")
            | ("почему", "бы")
            | ("сколько", "можно")
    ) || (matches!(first, "как" | "когда") && sentence.contains(',') && !question_mark)
        || matches!(prompt, "кому это нужно" | "кто знает" | "что поделаешь")
    {
        return None;
    }
    let imperative = first.strip_suffix("те").unwrap_or(first);
    if [
        "объясни",
        "поясни",
        "расскажи",
        "сравни",
        "опиши",
        "покажи",
        "напиши",
        "предложи",
        "приведи",
        "перечисли",
        "уточни",
        "подскажи",
        "скажи",
    ]
    .contains(&imperative)
    {
        return Some(QuestionTrigger::Imperative);
    }
    let interrogative = [
        "почему",
        "зачем",
        "как",
        "что",
        "кто",
        "когда",
        "где",
        "куда",
        "откуда",
        "сколько",
        "насколько",
        "чем",
        "какой",
        "какая",
        "какое",
        "какие",
        "какую",
        "каким",
        "каких",
        "какими",
        "какого",
        "какому",
        "чей",
        "чья",
        "чьи",
        "чьё",
        "кому",
        "кого",
    ]
    .contains(&first);
    // Word order alone cannot distinguish a Russian yes/no question
    // from a statement. Require both punctuation and direct address.
    if question_mark
        && third.is_some()
        && !sentence.contains([':', '«', '»', '"'])
        && !matches!(second, "же" | "ведь" | "разве")
        && !second.starts_with("спроси")
        && !second.starts_with("сказа")
        && matches!(
            (first, second),
            ("вы" | "ты" | "вам" | "тебе", _) | ("у", "вас" | "тебя")
        )
    {
        return Some(QuestionTrigger::Interrogative);
    }
    let request_verb = match (first, second) {
        ("вы", "можете") | ("ты", "можешь") => third,
        ("можешь" | "можете", verb) => Some(verb),
        _ => None,
    };
    let request = matches!(
        (first, second),
        ("в", "чём" | "чем" | "каком" | "какой")
            | ("на", "что" | "каком" | "какой")
            | ("для", "чего")
            | ("с", "чем" | "кем" | "какой" | "какими" | "какого")
            | ("о", "чём" | "чем" | "ком" | "какой" | "каких")
            | ("по", "какой" | "каким")
    ) || request_verb.is_some_and(|verb| {
        verb != "не"
            && (question_mark
                || matches!(
                    verb,
                    "объяснить"
                        | "пояснить"
                        | "показать"
                        | "подсказать"
                        | "рассказать"
                        | "описать"
                        | "сравнить"
                        | "уточнить"
                        | "привести"
                ))
    }) || (matches!(
        (first, second, third),
        ("не", "могли" | "мог" | "могла", Some("бы"))
    ) && words.next().is_some())
        || second == "ли";
    if (interrogative && (third.is_some() || question_mark)) || (request && third.is_some()) {
        return Some(QuestionTrigger::Interrogative);
    }
    None
}
