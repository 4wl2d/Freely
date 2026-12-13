use crate::domain::{
    AudioSource, ConversationTurn, QuestionId, QuestionState, QuestionTrigger, SegmentId, TurnId,
};
use std::collections::{HashMap, HashSet, VecDeque};

pub struct IntentHeuristics;

impl IntentHeuristics {
    pub fn material_text(text: &str) -> String {
        if text.is_ascii() {
            let bytes = text.as_bytes();
            let mut out = String::with_capacity(bytes.len());
            let mut need_space = false;
            for (i, &b) in bytes.iter().enumerate() {
                let c = b.to_ascii_lowercase();
                let keep = c.is_ascii_alphanumeric()
                    || matches!(
                        c,
                        b'=' | b'<' | b'>' | b'+' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'~'
                    )
                    || (c == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'=')
                    || (matches!(c, b'.' | b'-' | b'_')
                        && i > 0
                        && i + 1 < bytes.len()
                        && bytes[i - 1].is_ascii_alphanumeric()
                        && bytes[i + 1].is_ascii_alphanumeric());
                if keep {
                    if need_space && !out.is_empty() {
                        out.push(' ');
                    }
                    need_space = false;
                    out.push(c as char);
                } else {
                    need_space = true;
                }
            }
            return out;
        }
        let lower = text.to_lowercase();
        let scalars: Vec<char> = lower.chars().collect();
        let mut out = String::with_capacity(lower.len());
        let mut need_space = false;
        for (i, &c) in scalars.iter().enumerate() {
            let keep = c.is_alphanumeric()
                || "=<>+*/%&|^~".contains(c)
                || (c == '!' && i + 1 < scalars.len() && scalars[i + 1] == '=')
                || (matches!(c, '.' | '-' | '_')
                    && i > 0
                    && i + 1 < scalars.len()
                    && scalars[i - 1].is_alphanumeric()
                    && scalars[i + 1].is_alphanumeric());
            if keep {
                if need_space && !out.is_empty() {
                    out.push(' ');
                }
                need_space = false;
                out.push(c);
            } else {
                need_space = true;
            }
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
                return Self::classify_russian(
                    sentence,
                    has_antecedent,
                    text.trim_end().ends_with('?'),
                );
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

    fn classify_russian(
        sentence: &str,
        has_antecedent: bool,
        question_mark: bool,
    ) -> Option<QuestionTrigger> {
        let normalized = Self::material_text(sentence);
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

    fn classify_leading(text: &str, has_antecedent: bool) -> Option<QuestionTrigger> {
        let normalized = Self::material_text(text);
        let mut words = normalized.split_whitespace();
        let first = words.next()?;
        let second = words.next();
        let has_third = words.next().is_some();
        let has_fourth = words.next().is_some();

        if has_antecedent
            && matches!(
                normalized.as_str(),
                "why" | "why not" | "how so" | "what else" | "what next" | "and then"
            )
        {
            return Some(QuestionTrigger::FollowUp);
        }
        if has_third && !has_fourth && matches!(second, Some("vs" | "versus")) {
            return Some(QuestionTrigger::Imperative);
        }
        if normalized.starts_with("difference between ") && has_fourth {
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
        if has_antecedent && FOLLOWUPS.iter().any(|p| normalized.starts_with(p)) {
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
        ) {
            if matches!(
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
        }
        if matches!(
            first,
            "explain"
                | "compare"
                | "describe"
                | "implement"
                | "design"
                | "write"
                | "demonstrate"
                | "show"
                | "tell"
                | "walk"
                | "outline"
                | "discuss"
        ) {
            return Some(QuestionTrigger::Imperative);
        }
        if let Some(rest) = normalized.strip_prefix("please ") {
            return Self::classify(rest, has_antecedent);
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct QuestionDetector {
    pub trigger_local_speech: bool,
    questions: Vec<QuestionState>,
    by_turn: HashMap<TurnId, QuestionState>,
    question_revisions: HashMap<TurnId, u64>,
    revision_order: VecDeque<TurnId>,
    maximum_questions: usize,
    maximum_bytes: usize,
}

impl Default for QuestionDetector {
    fn default() -> Self {
        Self::new(20, 128 * 1_024)
    }
}

impl QuestionDetector {
    pub fn new(maximum_questions: usize, maximum_bytes: usize) -> Self {
        Self {
            trigger_local_speech: false,
            questions: Vec::new(),
            by_turn: HashMap::new(),
            question_revisions: HashMap::new(),
            revision_order: VecDeque::new(),
            maximum_questions: maximum_questions.max(1),
            maximum_bytes: maximum_bytes.max(256),
        }
    }

    pub fn questions(&self) -> &[QuestionState] {
        &self.questions
    }

    pub fn evaluate(
        &mut self,
        turns: &[ConversationTurn],
    ) -> (Option<QuestionState>, Vec<QuestionId>) {
        let turn_ids: HashSet<TurnId> = turns.iter().map(|t| t.id).collect();
        self.evaluate_with_turn_ids(turns, &turn_ids)
    }

    pub(crate) fn evaluate_with_turn_ids(
        &mut self,
        turns: &[ConversationTurn],
        turn_ids: &HashSet<TurnId>,
    ) -> (Option<QuestionState>, Vec<QuestionId>) {
        let mut invalidated = Vec::new();
        self.by_turn.retain(|k, _| turn_ids.contains(k));
        let mut changed: HashSet<QuestionId> = HashSet::new();
        let mut preceding: Option<QuestionState> = self
            .questions
            .iter()
            .rev()
            .find(|q| !q.supporting_turn_ids.iter().any(|id| turn_ids.contains(id)))
            .cloned();

        let trigger_local = self.trigger_local_speech;
        for turn in turns
            .iter()
            .filter(|t| t.is_stable && (t.source == AudioSource::SystemAudio || trigger_local))
        {
            if turn.has_audio_gap {
                let mut single = HashSet::new();
                single.insert(turn.id);
                invalidated.extend(self.retract_turns(&single));
                preceding = None;
                continue;
            }
            let old = self.by_turn.get(&turn.id).cloned();
            let has_ant =
                preceding.is_some() || old.as_ref().and_then(|o| o.antecedent.as_ref()).is_some();
            let Some(trigger) = IntentHeuristics::classify(&turn.text, has_ant) else {
                if let Some(old_q) = self.by_turn.remove(&turn.id) {
                    self.questions.retain(|q| q.id != old_q.id);
                    invalidated.push(old_q.id);
                }
                continue;
            };
            let related = if trigger == QuestionTrigger::FollowUp {
                preceding.as_ref()
            } else {
                None
            };
            let new_antecedent = if let Some(rel) = related {
                let mut parts = Vec::new();
                if let Some(ant) = &rel.antecedent {
                    parts.push(ant.as_str());
                }
                parts.push(rel.text.as_str());
                Some(parts.join("\n"))
            } else if trigger == QuestionTrigger::FollowUp {
                old.as_ref().and_then(|o| o.antecedent.clone())
            } else {
                None
            };
            let antecedent = Self::bounded_antecedent(new_antecedent);
            if let Some(ref old_q) = old {
                if IntentHeuristics::material_text(&old_q.text)
                    == IntentHeuristics::material_text(&turn.text)
                    && IntentHeuristics::material_text(old_q.antecedent.as_deref().unwrap_or(""))
                        == IntentHeuristics::material_text(antecedent.as_deref().unwrap_or(""))
                {
                    preceding = Some(old_q.clone());
                    continue;
                }
            }

            let next_revision = self
                .question_revisions
                .get(&turn.id)
                .copied()
                .or_else(|| old.as_ref().map(|o| o.revision))
                .unwrap_or(0)
                + 1;
            if !self.question_revisions.contains_key(&turn.id) {
                self.revision_order.push_back(turn.id);
            }
            self.question_revisions.insert(turn.id, next_revision);
            while self.revision_order.len() > 2_000 {
                if let Some(evicted_turn) = self.revision_order.pop_front() {
                    self.question_revisions.remove(&evicted_turn);
                }
            }

            let value = QuestionState {
                id: old
                    .as_ref()
                    .map(|o| o.id)
                    .unwrap_or_else(|| QuestionId::from_uuid(turn.id.raw_value())),
                revision: next_revision,
                supporting_turn_ids: vec![turn.id],
                text: turn.text.clone(),
                trigger_reason: trigger,
                related_prior_question: related.map(|r| r.id).or_else(|| {
                    if trigger == QuestionTrigger::FollowUp {
                        old.as_ref().and_then(|o| o.related_prior_question)
                    } else {
                        None
                    }
                }),
                antecedent,
                source: Some(turn.source),
            };

            if let Some(ref old_q) = old {
                if let Some(pos) = self.questions.iter().position(|q| q.id == old_q.id) {
                    self.questions[pos] = value.clone();
                    invalidated.push(old_q.id);
                } else {
                    self.questions.push(value.clone());
                }
            } else {
                self.questions.push(value.clone());
            }
            self.by_turn.insert(turn.id, value.clone());
            changed.insert(value.id);
            preceding = Some(value);
        }

        while !self.questions.is_empty()
            && (self.questions.len() > self.maximum_questions
                || self
                    .questions
                    .iter()
                    .map(|q| q.text.len() + q.antecedent.as_ref().map_or(0, String::len))
                    .sum::<usize>()
                    > self.maximum_bytes)
        {
            self.questions.remove(0);
        }

        let new_q = preceding.and_then(|q| {
            if changed.contains(&q.id) {
                Some(q)
            } else {
                None
            }
        });
        (new_q, invalidated)
    }

    pub fn retract_segments(&mut self, segment_ids: &HashSet<SegmentId>) -> Vec<QuestionId> {
        let turn_ids: HashSet<TurnId> = segment_ids
            .iter()
            .map(|id| TurnId::from_uuid(id.raw_value()))
            .collect();
        self.retract_turns(&turn_ids)
    }

    pub fn retract_turns(&mut self, turn_ids: &HashSet<TurnId>) -> Vec<QuestionId> {
        let mut ids: HashSet<QuestionId> = self
            .questions
            .iter()
            .filter(|q| q.supporting_turn_ids.iter().any(|id| turn_ids.contains(id)))
            .map(|q| q.id)
            .collect();
        let mut prior_count = usize::MAX;
        while prior_count != ids.len() {
            prior_count = ids.len();
            for q in &self.questions {
                if let Some(rel) = q.related_prior_question {
                    if ids.contains(&rel) {
                        ids.insert(q.id);
                    }
                }
            }
        }
        self.questions.retain(|q| !ids.contains(&q.id));
        self.by_turn.retain(|_, q| !ids.contains(&q.id));
        ids.into_iter().collect()
    }

    fn bounded_antecedent(value: Option<String>) -> Option<String> {
        let value = value?;
        let mut lines: Vec<&str> = value.split('\n').filter(|s| !s.is_empty()).collect();
        while lines.len() > 1
            && (lines.iter().map(|s| s.len()).sum::<usize>() + lines.len().saturating_sub(1))
                > 1_000
        {
            lines.remove(1);
        }
        Some(lines.join("\n"))
    }
}
