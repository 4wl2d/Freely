//! Select whole turns by relevance within the remaining transcript budget,
//! then restore capture order before presenting evidence to a provider.

use super::ContextTask;
use crate::domain::{ConversationTurn, QuestionState};
use crate::questions::IntentHeuristics;
use std::collections::HashSet;

const TRANSCRIPT_BUDGET: usize = 6_000;
// Includes the optional echo warning, source framing and separators.
const TURN_OVERHEAD: usize = 48;

pub(super) fn select_turns<'a>(
    turns: &'a [ConversationTurn],
    question: &QuestionState,
    task: ContextTask,
    remaining: usize,
) -> (Vec<&'a ConversationTurn>, bool) {
    // "Clarify" describes an output format rather than a topic. Favor
    // recent decisions and open questions over matches for the action label.
    let query = if task == ContextTask::Clarify {
        String::new()
    } else {
        let text = match &question.antecedent {
            Some(prior) => format!("{} {prior}", question.text),
            None => question.text.clone(),
        };
        IntentHeuristics::material_text(&text)
    };
    let terms: HashSet<_> = query
        .split_whitespace()
        .filter(|word| word.chars().nth(3).is_some())
        .collect();
    let mut matches = HashSet::new();
    let mut ranked = Vec::new();
    for (index, turn) in turns.iter().enumerate() {
        if !eligible(task, turn) {
            continue;
        }
        let mut score = index;
        if !terms.is_empty() {
            let normalized = IntentHeuristics::material_text(&turn.text);
            matches.clear();
            matches.extend(
                normalized
                    .split_whitespace()
                    .filter_map(|word| terms.get(word).copied()),
            );
            score += matches.len() * 5;
        }
        let supports_question = question.supporting_turn_ids.contains(&turn.id);
        ranked.push((supports_question, score, index));
    }

    // The last tuple field breaks ties in favor of the more recent turn.
    ranked.sort_unstable();
    let eligible_count = ranked.len();
    let mut budget = remaining.min(TRANSCRIPT_BUDGET);
    let mut selected = Vec::new();
    for (_, _, index) in ranked.into_iter().rev() {
        let turn = &turns[index];
        let cost = turn.text.len() + turn.source.label().len() + TURN_OVERHEAD;
        if cost <= budget {
            selected.push(index);
            budget -= cost;
        }
    }
    selected.sort_unstable();
    let omitted = selected.len() < eligible_count;
    (
        selected.into_iter().map(|index| &turns[index]).collect(),
        omitted,
    )
}

fn eligible(task: ContextTask, turn: &ConversationTurn) -> bool {
    // Help with what is being said now needs the sentence that is being said.
    // A summary keeps to whole final turns of its period.
    !turn.text.trim().is_empty()
        && task
            .period()
            .is_none_or(|period| turn.is_final && period.contains(turn.start_time, turn.end_time))
}
