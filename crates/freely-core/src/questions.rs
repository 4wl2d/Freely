//! Reconcile recognized questions in turn order. The recent history is bounded
//! independently from active transcript turns so evicting a history item must
//! neither trigger it again nor sever its follow-up dependencies.

mod intent;
mod russian;

pub use intent::IntentHeuristics;

use crate::domain::{
    AudioSource, ConversationTurn, QuestionId, QuestionState, QuestionTrigger, SegmentId, TurnId,
};
use std::collections::{HashMap, HashSet, VecDeque};

pub(crate) const HISTORY_COUNT: usize = 20;
pub(crate) const HISTORY_BYTES: usize = 128 * 1_024;

/// Preserve the actual supporting segment IDs. A late prepend or a split
/// means the turn ID may not match any one segment's ID.
#[derive(Debug, Clone)]
struct TrackedQuestion {
    question: QuestionState,
    segments: Vec<SegmentId>,
}

#[derive(Debug, Clone)]
pub struct QuestionDetector {
    pub trigger_local_speech: bool,
    questions: Vec<QuestionState>,
    by_turn: HashMap<TurnId, TrackedQuestion>,
    question_revisions: HashMap<TurnId, u64>,
    revision_order: VecDeque<TurnId>,
    maximum_questions: usize,
    maximum_bytes: usize,
}

impl Default for QuestionDetector {
    fn default() -> Self {
        Self::new(HISTORY_COUNT, HISTORY_BYTES)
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

    /// The speech behind a detected question and the questions it follows up.
    pub(crate) fn segments_behind(&self, question: &QuestionState) -> Vec<SegmentId> {
        let tracked = |id: QuestionId| self.by_turn.values().find(|e| e.question.id == id);
        std::iter::successors(tracked(question.id), |entry| {
            tracked(entry.question.related_prior_question?)
        })
        .take(HISTORY_COUNT)
        .flat_map(|entry| entry.segments.iter().copied())
        .collect()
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
        // A turn can age out of the transcript while its question remains
        // useful to the first follow-up still in the active window.
        let mut preceding = self
            .questions
            .iter()
            .rev()
            .find(|q| !q.supporting_turn_ids.iter().any(|id| turn_ids.contains(id)))
            .cloned();
        let mut latest_changed = false;
        let local = self.trigger_local_speech;
        for turn in turns
            .iter()
            .filter(|t| t.source == AudioSource::SystemAudio || local)
        {
            let old = self.by_turn.get_mut(&turn.id).map(|entry| {
                if entry.segments != turn.segment_ids {
                    entry.segments.clone_from(&turn.segment_ids);
                }
                &entry.question
            });
            if !turn.is_stable {
                continue;
            }
            if turn.has_audio_gap {
                if old.is_some() {
                    invalidated.extend(self.retract_turns(&[turn.id].into()));
                }
                preceding = None;
                latest_changed = false;
                continue;
            }
            let has_antecedent = preceding.is_some() || old.is_some_and(|q| q.antecedent.is_some());
            let trigger = IntentHeuristics::classify(&turn.text, has_antecedent);
            let (related_prior_question, antecedent) = if trigger == Some(QuestionTrigger::FollowUp)
            {
                match preceding.as_ref() {
                    Some(prior) => (Some(prior.id), bounded_antecedent(prior)),
                    None => (
                        old.and_then(|q| q.related_prior_question),
                        old.and_then(|q| q.antecedent.clone()),
                    ),
                }
            } else {
                (None, None)
            };
            // Never submit a dependent question without its subject. A
            // correction to a statement likewise withdraws its dependents.
            let Some(trigger) =
                trigger.filter(|kind| *kind != QuestionTrigger::FollowUp || antecedent.is_some())
            else {
                if old.is_some() {
                    invalidated.extend(self.retract_turns(&[turn.id].into()));
                }
                continue;
            };
            if let Some(old) = old {
                if old.trigger_reason == trigger
                    && old.related_prior_question == related_prior_question
                    && equivalent(&old.text, &turn.text)
                    && equivalent(
                        old.antecedent.as_deref().unwrap_or_default(),
                        antecedent.as_deref().unwrap_or_default(),
                    )
                {
                    preceding = Some(old.clone());
                    latest_changed = false;
                    continue;
                }
                invalidated.push(old.id);
            }

            let value = QuestionState {
                id: QuestionId::from_uuid(turn.id.raw_value()),
                revision: self.next_revision(turn.id),
                supporting_turn_ids: vec![turn.id],
                text: turn.text.clone(),
                trigger_reason: trigger,
                related_prior_question,
                antecedent,
                source: Some(turn.source),
            };
            if let Some(stored) = self.questions.iter_mut().find(|q| q.id == value.id) {
                *stored = value.clone();
            } else {
                self.questions.push(value.clone());
            }
            self.by_turn.insert(
                turn.id,
                TrackedQuestion {
                    question: value.clone(),
                    segments: turn.segment_ids.clone(),
                },
            );
            preceding = Some(value);
            latest_changed = true;
        }
        self.trim_history();
        // Keep deduplication for every active turn and provenance for each
        // recent question whose original speech has already been evicted.
        self.by_turn.retain(|id, entry| {
            turn_ids.contains(id) || self.questions.iter().any(|q| q.id == entry.question.id)
        });
        // Correcting an older question must not replay a newer unchanged one.
        (preceding.filter(|_| latest_changed), invalidated)
    }

    fn next_revision(&mut self, id: TurnId) -> u64 {
        let next = self
            .question_revisions
            .get(&id)
            .copied()
            .or_else(|| self.by_turn.get(&id).map(|entry| entry.question.revision))
            .unwrap_or_default()
            + 1;
        if self.question_revisions.insert(id, next).is_none() {
            self.revision_order.push_back(id);
        }
        if self.revision_order.len() > 2_000 {
            if let Some(expired) = self.revision_order.pop_front() {
                self.question_revisions.remove(&expired);
            }
        }
        next
    }

    fn trim_history(&mut self) {
        let mut bytes = 0;
        let retained = self
            .questions
            .iter()
            .rev()
            .take(self.maximum_questions)
            .take_while(|q| {
                bytes += q.retained_bytes();
                bytes <= self.maximum_bytes
            })
            .count();
        self.questions.drain(..self.questions.len() - retained);
    }

    pub fn retract_segments(&mut self, segment_ids: &HashSet<SegmentId>) -> Vec<QuestionId> {
        let affected = self
            .by_turn
            .iter()
            .filter(|(_, entry)| entry.segments.iter().any(|id| segment_ids.contains(id)))
            .map(|(&turn_id, _)| turn_id)
            .collect();
        self.retract_turns(&affected)
    }

    pub fn retract_turns(&mut self, turn_ids: &HashSet<TurnId>) -> Vec<QuestionId> {
        if turn_ids.is_empty() {
            return Vec::new();
        }
        let mut ids: HashSet<_> = turn_ids
            .iter()
            .filter_map(|id| self.by_turn.get(id).map(|entry| entry.question.id))
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        // Reconstruct the dependency graph only when a question was actually withdrawn.
        let mut children: HashMap<QuestionId, Vec<QuestionId>> = HashMap::new();
        for entry in self.by_turn.values() {
            if let Some(parent) = entry.question.related_prior_question {
                children.entry(parent).or_default().push(entry.question.id);
            }
        }
        let mut pending: Vec<_> = ids.iter().copied().collect();
        while let Some(parent) = pending.pop() {
            if let Some(dependents) = children.remove(&parent) {
                pending.extend(dependents.into_iter().filter(|id| ids.insert(*id)));
            }
        }
        self.questions.retain(|q| !ids.contains(&q.id));
        self.by_turn
            .retain(|_, entry| !ids.contains(&entry.question.id));
        ids.into_iter().collect()
    }
}

fn equivalent(left: &str, right: &str) -> bool {
    left == right || IntentHeuristics::material_text(left) == IntentHeuristics::material_text(right)
}

/// Keep the original subject and as many of the most recent constraints as fit.
/// Preserve whole lines so a cut-off negation cannot change the question.
fn bounded_antecedent(prior: &QuestionState) -> Option<String> {
    let mut lines = prior
        .antecedent
        .iter()
        .chain(std::iter::once(&prior.text))
        .flat_map(|part| part.split('\n'))
        .filter(|line| !line.is_empty());
    let subject = lines.next()?;
    // An unanswerable multi-kilobyte question must not be multiplied by
    // every subsequent "Why?" in the transcript. Keep the original intact
    // so its caller still receives the normal capacity error.
    if subject.len() > QuestionState::MAX_PROMPT_BYTES {
        return None;
    }
    let mut bytes = subject.len();
    let mut recent = Vec::new();
    for line in lines.rev() {
        bytes += 1 + line.len();
        if bytes > 1_000 {
            break;
        }
        recent.push(line);
    }
    recent.push(subject);
    recent.reverse();
    Some(recent.join("\n"))
}
