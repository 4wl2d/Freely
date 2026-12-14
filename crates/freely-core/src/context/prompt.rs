//! Budget and provenance for untrusted prompt sections. The instruction
//! string and complete current question are reserved before adding evidence.

use super::selection::select_turns;
use super::{
    insufficient_conversation_context, ContextConfiguration, ContextProvenance,
    ContextProvenanceKind, ContextTask, PriorSuggestion, RollingSummary, TokenEstimator,
};
use crate::domain::{AppError, AudioDiscontinuity, ConversationTurn, QuestionId, QuestionState};
use std::collections::BTreeSet;

pub(super) struct PromptBody {
    pub(super) text: String,
    pub(super) provenance: Vec<ContextProvenance>,
    pub(super) limitations: Vec<String>,
    remaining: usize,
}

impl PromptBody {
    pub(super) fn new(remaining: usize, context_limited: bool) -> Self {
        let mut limitations = Vec::new();
        if context_limited {
            limitations.push(
                "Earlier conversation was compacted or evicted; history is incomplete.".into(),
            );
        }
        Self {
            text: String::new(),
            provenance: Vec::new(),
            limitations,
            remaining,
        }
    }

    fn append_part(&mut self, text: &str) {
        if !self.text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(text);
    }

    /// Charge the heading and a conservative two bytes for the separator.
    /// Record provenance only when at least one complete grapheme fits.
    fn append_section(
        &mut self,
        heading: &str,
        text: &str,
        allocation: usize,
        source: ContextProvenance,
    ) {
        if text.is_empty() {
            return;
        }
        let framing = heading.len() + 2; // ":\n"
        let available = allocation
            .min(self.remaining.saturating_sub(2))
            .saturating_sub(framing);
        let selected = TokenEstimator::prefix_slice(text, available);
        if selected.is_empty() {
            self.limitations
                .push(format!("{heading} omitted to respect the input budget."));
            return;
        }
        if selected != text {
            self.limitations.push(format!(
                "{heading} was shortened to respect the input budget."
            ));
        }
        self.remaining -= 2 + framing + selected.len();
        self.append_part(heading);
        self.text.push_str(":\n");
        self.text.push_str(selected);
        self.provenance.push(source);
    }

    pub(super) fn add_preferences(&mut self, config: &ContextConfiguration) {
        let period_only = matches!(config.task, ContextTask::Summary(_));
        let mut language = format!(
            "Answer language: {}",
            TokenEstimator::prefix_slice(&config.answer_language, 80)
        );
        if !period_only && !config.selected_profile.is_empty() {
            language.push('\n');
            language.push_str(&config.selected_profile);
        }
        self.append_section(
            "Explicitly selected user context",
            &language,
            2_000,
            ContextProvenance::kind(ContextProvenanceKind::SelectedUserContext),
        );
        if period_only {
            return;
        }
        self.append_section(
            "Meeting notes (user-provided)",
            &config.session_notes,
            1_000,
            ContextProvenance::kind(ContextProvenanceKind::SessionNote),
        );
        self.append_section(
            "Pinned facts",
            &config.pinned_facts,
            1_000,
            ContextProvenance::kind(ContextProvenanceKind::PinnedFact),
        );
    }

    pub(super) fn add_summary(&mut self, summary: &RollingSummary) {
        let mut text = summary.facts.clone();
        if !summary.uncertainties.is_empty() {
            text.push_str("\nUncertainties: ");
            text.push_str(&summary.uncertainties.join("; "));
        }
        if !summary.unresolved_topics.is_empty() {
            text.push_str("\nUnresolved: ");
            text.push_str(&summary.unresolved_topics.join("; "));
        }
        let heading = if summary.is_extractive_fallback {
            "Extractive earlier conversation"
        } else {
            "Earlier conversation summary"
        };
        self.append_section(
            heading,
            &text,
            2_000,
            ContextProvenance {
                segment_ids: summary.references.iter().map(|r| r.id).collect(),
                revision: summary.source_revision_fingerprint,
                ..ContextProvenance::kind(ContextProvenanceKind::Summary)
            },
        );
    }

    pub(super) fn add_suggestions(&mut self, related: QuestionId, suggestions: &[PriorSuggestion]) {
        let mut selected: Vec<_> = suggestions
            .iter()
            .rev()
            .filter(|s| s.question.id == related)
            .take(2)
            .collect();
        selected.reverse();
        let Some(first) = selected.first() else {
            return;
        };
        let text = selected
            .iter()
            .map(|s| format!("Question: {}\nSuggestion: {}", s.question.text, s.text))
            .collect::<Vec<_>>()
            .join("\n");
        self.append_section(
            "Prior AI suggestions (not spoken evidence)",
            &text,
            2_000,
            ContextProvenance {
                question_id: Some(first.question.id),
                revision: first.question.revision,
                ..ContextProvenance::kind(ContextProvenanceKind::AiSuggestion)
            },
        );
    }

    pub(super) fn add_transcript(
        &mut self,
        turns: &[ConversationTurn],
        gaps: &[AudioDiscontinuity],
        question: &QuestionState,
        task: ContextTask,
    ) -> Result<(), AppError> {
        let (selected, omitted) = select_turns(turns, question, task, self.remaining);
        if task != ContextTask::Answer && selected.is_empty() {
            return Err(insufficient_conversation_context());
        }
        let mut gap_sources: BTreeSet<_> = gaps
            .iter()
            .filter(|g| {
                task.period()
                    .is_none_or(|period| period.overlaps(g.start_time, g.end_time))
            })
            .map(|g| g.source.label())
            .collect();

        for turn in selected {
            let heading = format!(
                "Observed {}{}",
                turn.source.label(),
                if turn.possible_cross_source_duplicate {
                    " (possible echo; uncertain)"
                } else {
                    ""
                }
            );
            self.append_section(
                &heading,
                &turn.text,
                self.remaining,
                ContextProvenance {
                    source: Some(turn.source),
                    segment_ids: turn.segment_ids.clone(),
                    revision: turn.revision,
                    ..ContextProvenance::kind(ContextProvenanceKind::Transcript)
                },
            );
            if turn.has_audio_gap {
                gap_sources.insert(turn.source.label());
            }
        }
        if omitted {
            self.limitations
                .push("Some verbatim conversation was omitted by relevance and budget.".into());
        }
        if !gap_sources.is_empty() {
            // Keep the safety-critical gap warning ahead of optional budget
            // notes, whose combined length can exceed the reserved space.
            let sources = gap_sources.into_iter().collect::<Vec<_>>().join(", ");
            self.limitations.insert(
                0,
                format!("Audio gaps occurred in {sources}; do not infer unheard speech."),
            );
            self.provenance
                .push(ContextProvenance::kind(ContextProvenanceKind::Gap));
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, question: &QuestionState, question_text: &str) {
        if !self.limitations.is_empty() {
            let text = format!("Context limitations: {}", self.limitations.join(" "));
            self.append_part(TokenEstimator::prefix_slice(&text, 450));
            self.provenance
                .push(ContextProvenance::kind(ContextProvenanceKind::Limitation));
        }
        self.append_part(question_text);
        self.provenance.push(ContextProvenance {
            source: question.source,
            question_id: Some(question.id),
            revision: question.revision,
            ..ContextProvenance::kind(ContextProvenanceKind::Question)
        });
    }
}
