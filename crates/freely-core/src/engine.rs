//! The synchronous owner of one meeting's conversation. The application
//! serializes calls and handles I/O. This module publishes immutable snapshots
//! and reports which questions and selected answer contexts became stale.

mod summaries;
mod watch;

use summaries::Summaries;
use watch::GenerationContextWatch;

use crate::context::{
    ContextBuilder, ContextConfiguration, ContextSnapshot, LiveSpeech, PriorSuggestion,
    RollingSummary, SummaryRequest, TokenEstimator,
};
use crate::domain::{
    AppError, AppErrorCategory, AppErrorDomain, AudioDiscontinuity, AudioSource, ConversationTurn,
    QuestionId, QuestionState, SessionEpoch, SessionId, SourceEpoch, TranscriptEvent,
    TranscriptFinality, TranscriptSegment, TurnId,
};
use crate::questions::{QuestionDetector, HISTORY_BYTES, HISTORY_COUNT};
use crate::transcript::{
    ReconciliationResult, TranscriptLimits, TranscriptStore, TurnBuilder, DEFAULT_GAP_THRESHOLD,
    DEFAULT_STABILITY_DELAY,
};
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ConversationUpdate {
    pub segments: Arc<Vec<TranscriptSegment>>,
    pub turns: Arc<Vec<ConversationTurn>>,
    pub new_question: Option<QuestionState>,
    pub invalidated_question_ids: Vec<QuestionId>,
    /// The foreground answer context whose selected evidence changed or was withdrawn.
    pub invalidated_context_id: Option<Uuid>,
    /// A hidden prefix may depend on different evidence from the displayed answer.
    pub invalidated_speculative_context_id: Option<Uuid>,
    pub revision: u64,
    pub context_limited: bool,
    pub gaps: Vec<AudioDiscontinuity>,
    pub result: ReconciliationResult,
}

/// Apply source events and clock ticks, then prepare context from the same
/// reconciled revision. Each session starts with fresh state and an epoch
/// that fences late work from previous sessions.
#[derive(Debug, Clone, Default)]
pub struct ConversationEngine {
    session_id: Option<SessionId>,
    epoch: SessionEpoch,
    store: TranscriptStore,
    detector: QuestionDetector,
    turns: Arc<Vec<ConversationTurn>>,
    cached_segments: Arc<Vec<TranscriptSegment>>,
    reconciled_revision: Option<u64>,
    last_reconciliation_time: f64,
    next_stability_time: Option<f64>,
    summaries: Summaries,
    suggestions: Vec<PriorSuggestion>,
    generation_context: Option<GenerationContextWatch>,
    speculative_context: Option<GenerationContextWatch>,
}

impl ConversationEngine {
    pub fn new(limits: TranscriptLimits) -> Self {
        Self {
            store: TranscriptStore::new(limits),
            ..Self::default()
        }
    }

    pub fn begin(
        &mut self,
        session_id: SessionId,
        epoch: SessionEpoch,
        trigger_local_speech: bool,
    ) {
        if !(epoch > self.epoch
            || (self.session_id.is_none() && self.epoch.raw_value() == 0 && epoch.raw_value() == 0))
        {
            return;
        }
        *self = Self::new(self.store.limits);
        self.session_id = Some(session_id);
        self.epoch = epoch;
        self.detector.trigger_local_speech = trigger_local_speech;
    }

    pub fn stop(&mut self, invalidated_epoch: SessionEpoch) {
        if !(invalidated_epoch > self.epoch
            || (self.session_id.is_none() && invalidated_epoch == self.epoch))
        {
            return;
        }
        *self = Self::new(self.store.limits);
        self.epoch = invalidated_epoch;
    }

    /// Retire a recognizer together with the words it had not finished.
    pub fn set_source_epoch(
        &mut self,
        source_epoch: SourceEpoch,
        source: AudioSource,
        session_epoch: SessionEpoch,
    ) -> ConversationUpdate {
        self.advance_source(source_epoch, source, session_epoch, false)
    }

    /// Retire a recognizer because somebody paused or muted its source. The
    /// words heard until then stay as they were shown.
    pub fn pause_source_epoch(
        &mut self,
        source_epoch: SourceEpoch,
        source: AudioSource,
        session_epoch: SessionEpoch,
    ) -> ConversationUpdate {
        self.advance_source(source_epoch, source, session_epoch, true)
    }

    fn advance_source(
        &mut self,
        source_epoch: SourceEpoch,
        source: AudioSource,
        session_epoch: SessionEpoch,
        keep_live_words: bool,
    ) -> ConversationUpdate {
        if self.session_id.is_none() || session_epoch != self.epoch {
            return self.update(ReconciliationResult::WrongEpoch, None, Vec::new());
        }
        let revision = self.store.revision();
        if keep_live_words {
            self.store.cut_off_live_speech(source);
        }
        self.store.set_source_epoch(source_epoch, source);
        if revision == self.store.revision() {
            return self.update(ReconciliationResult::Duplicate, None, Vec::new());
        }
        self.summaries.cancel_pending();
        let retired: HashSet<_> = self
            .cached_segments
            .iter()
            .filter(|segment| {
                segment.source == source && segment.finality == TranscriptFinality::Partial
            })
            .map(|segment| segment.id)
            .collect();
        if retired.is_empty() {
            return self.current_update();
        }
        // Nothing may answer half a sentence unasked. A deliberate answer
        // rests on the same words as before when they stay.
        if let Some(watch) = &mut self.speculative_context {
            watch.retire(&retired);
        }
        let invalidated = if keep_live_words {
            Vec::new()
        } else {
            if let Some(watch) = &mut self.generation_context {
                watch.retire(&retired);
            }
            self.detector.retract_segments(&retired)
        };
        self.reconcile(self.last_reconciliation_time, invalidated)
    }

    pub fn apply(
        &mut self,
        event: TranscriptEvent,
        session_epoch: SessionEpoch,
        now: f64,
    ) -> ConversationUpdate {
        if self.session_id.is_none() || session_epoch != self.epoch {
            return self.update(ReconciliationResult::WrongEpoch, None, Vec::new());
        }
        let retract_id = match &event {
            TranscriptEvent::Retract { id, .. } => Some(*id),
            _ => None,
        };
        let result = self.store.apply(event.clone());
        // A late correction can still invalidate evidence retained by a
        // summary or a running answer after the transcript discarded it.
        if matches!(
            result,
            ReconciliationResult::Accepted | ReconciliationResult::RetiredSegment
        ) {
            for watch in self.context_watches_mut() {
                watch.observe(&event);
            }
            self.summaries.invalidate(&event);
        }
        if result != ReconciliationResult::Accepted {
            return self.update(result, None, Vec::new());
        }
        let explicitly_invalidated = match retract_id {
            Some(id) => self.detector.retract_segments(&[id].into()),
            None => Vec::new(),
        };
        let evicted = self.store.enforce_limits();
        if !evicted.is_empty() {
            self.summaries.compact(&self.store, evicted.iter());
        }
        self.reconcile(now, explicitly_invalidated)
    }

    pub fn tick(&mut self, now: f64, session_epoch: Option<SessionEpoch>) -> ConversationUpdate {
        if self.session_id.is_none() || session_epoch.is_some_and(|e| e != self.epoch) {
            return self.update(ReconciliationResult::WrongEpoch, None, Vec::new());
        }
        self.reconcile(now, Vec::new())
    }

    pub fn current_update(&self) -> ConversationUpdate {
        self.update(ReconciliationResult::Accepted, None, Vec::new())
    }

    /// Whether all that was heard so far is one sentence still being said.
    pub fn is_first_sentence_unfinished(&self) -> bool {
        !self.cached_segments.is_empty()
            && self
                .cached_segments
                .iter()
                .all(|segment| segment.finality == TranscriptFinality::Partial)
    }

    pub fn recent_questions(&self) -> &[QuestionState] {
        self.detector.questions()
    }

    pub fn rolling_summary(&self) -> Option<&RollingSummary> {
        self.summaries.current.as_ref()
    }

    pub fn context(
        &self,
        question: QuestionState,
        configuration: &ContextConfiguration,
    ) -> Result<ContextSnapshot, AppError> {
        let session_id = self.session_id.ok_or_else(|| {
            AppError::new(
                AppErrorDomain::Session,
                AppErrorCategory::Unavailable,
                "Start a session before requesting an answer.",
                "session_inactive",
            )
        })?;
        let settled;
        let turns = if configuration.live_speech == LiveSpeech::Omit {
            // The finalized start of a turn stays when only its end is live.
            let segments: Vec<_> = self
                .cached_segments
                .iter()
                .filter(|segment| segment.finality == TranscriptFinality::Final)
                .cloned()
                .collect();
            settled = self.build_turns(&segments, self.last_reconciliation_time);
            &settled
        } else {
            &*self.turns
        };
        ContextBuilder::build(
            session_id,
            self.epoch,
            self.store.revision(),
            question,
            turns,
            self.summaries.current.as_ref(),
            &self.suggestions,
            self.store.gaps(),
            self.store.context_limited(),
            configuration,
        )
    }

    /// Replace both evidence watches only after a successful foreground build.
    pub fn context_for_generation(
        &mut self,
        question: QuestionState,
        configuration: &ContextConfiguration,
    ) -> Result<(ContextSnapshot, Uuid), AppError> {
        let (snapshot, watch) = self.prepare_watch(question, configuration)?;
        let id = watch.id;
        self.generation_context = Some(watch);
        self.speculative_context = None;
        Ok((snapshot, id))
    }

    /// Watch at most one speculative prefix without displacing the evidence
    /// needed to retry or expand the previous answer.
    pub fn context_for_speculation(
        &mut self,
        question: QuestionState,
        configuration: &ContextConfiguration,
    ) -> Result<(ContextSnapshot, Uuid), AppError> {
        let (snapshot, watch) = self.prepare_watch(question, configuration)?;
        let id = watch.id;
        self.speculative_context = Some(watch);
        Ok((snapshot, id))
    }

    /// A confirmation promotes only the exact prefix whose evidence is still current.
    pub fn confirm_speculative_context(&mut self, id: Uuid) -> bool {
        if !self
            .speculative_context
            .as_ref()
            .is_some_and(|watch| watch.id == id && watch.valid)
        {
            return false;
        }
        self.generation_context = self.speculative_context.take();
        true
    }

    /// Late cancellation of an older prefix cannot retire its replacement.
    pub fn discard_speculative_context(&mut self, id: Uuid) {
        self.speculative_context.take_if(|watch| watch.id == id);
    }

    pub fn generation_context_is_current(&self, id: Uuid) -> bool {
        self.session_id.is_some()
            && [&self.generation_context, &self.speculative_context]
                .into_iter()
                .flatten()
                .any(|watch| watch.id == id && watch.valid)
    }

    fn prepare_watch(
        &self,
        question: QuestionState,
        configuration: &ContextConfiguration,
    ) -> Result<(ContextSnapshot, GenerationContextWatch), AppError> {
        let behind = self.detector.segments_behind(&question);
        let snapshot = self.context(question, configuration)?;
        let watch = GenerationContextWatch::new(
            &snapshot,
            &self.store,
            self.rolling_summary(),
            behind,
            configuration.live_speech == LiveSpeech::MayContinue,
        );
        Ok((snapshot, watch))
    }

    fn context_watches_mut(&mut self) -> impl Iterator<Item = &mut GenerationContextWatch> {
        self.generation_context
            .iter_mut()
            .chain(&mut self.speculative_context)
    }

    pub fn record_suggestion(
        &mut self,
        question: QuestionState,
        text: &str,
        session_epoch: SessionEpoch,
    ) {
        if self.session_id.is_none() || session_epoch != self.epoch {
            return;
        }
        self.suggestions.retain(|s| s.question.id != question.id);
        self.suggestions.push(PriorSuggestion {
            question,
            text: TokenEstimator::prefix(text, 16_384),
        });
        while self.suggestions.len() > HISTORY_COUNT
            || self
                .suggestions
                .iter()
                .map(|s| s.text.len() + s.question.retained_bytes())
                .sum::<usize>()
                > HISTORY_BYTES
        {
            self.suggestions.remove(0);
        }
    }

    pub fn discard_suggestions(&mut self, session_epoch: SessionEpoch) {
        if self.session_id.is_none() || session_epoch != self.epoch {
            return;
        }
        self.suggestions.clear();
    }

    pub fn prepare_summary(&mut self, now: f64) -> Option<SummaryRequest> {
        self.prepare_summary_with_budget(now, summaries::REQUEST_LIMIT)
    }

    /// Select whole referenced segments before building the request. Truncating
    /// the wire text afterwards would attribute a summary to unseen speech.
    pub fn prepare_summary_with_budget(
        &mut self,
        now: f64,
        text_budget: usize,
    ) -> Option<SummaryRequest> {
        self.session_id?;
        self.summaries.prepare(
            &self.store,
            &self.cached_segments,
            self.epoch,
            now,
            text_budget,
        )
    }

    /// Check the selected excerpt again at provider admission. A source
    /// change, correction, retraction, eviction or gap can retire it in queue.
    pub fn summary_request_is_current(&self, id: Uuid) -> bool {
        self.session_id.is_some() && self.summaries.is_current(id, &self.store)
    }

    pub fn commit_summary(
        &mut self,
        request: &SummaryRequest,
        facts: impl Into<String>,
        uncertainties: Vec<String>,
        unresolved_topics: Vec<String>,
        now: f64,
    ) -> bool {
        self.session_id.is_some()
            && self.summaries.commit(
                &self.store,
                request,
                facts,
                uncertainties,
                unresolved_topics,
                now,
            )
    }

    pub fn summary_failed(&mut self, request_id: Uuid) {
        self.summaries.failed(request_id, &self.store);
    }

    fn build_turns(&self, segments: &[TranscriptSegment], now: f64) -> Vec<ConversationTurn> {
        let mut turns = TurnBuilder::build(
            segments,
            now,
            DEFAULT_GAP_THRESHOLD,
            DEFAULT_STABILITY_DELAY,
            self.store.gaps(),
            &self.turns,
        );
        self.store.mark_earlier_interruptions(&mut turns);
        for turn in &mut turns {
            turn.is_stable &= !self.store.is_cut_off(turn);
        }
        turns
    }

    fn reconcile(&mut self, now: f64, invalidated: Vec<QuestionId>) -> ConversationUpdate {
        self.last_reconciliation_time = now;
        let transcript_changed = self.reconciled_revision != Some(self.store.revision());
        if !transcript_changed
            && invalidated.is_empty()
            && self.next_stability_time.is_none_or(|t| now < t)
        {
            return self.current_update();
        }
        if transcript_changed {
            self.cached_segments = Arc::new(self.store.segments());
        }
        let rebuilt = self.build_turns(&self.cached_segments, now);
        let rebuilt_ids: HashSet<TurnId> = rebuilt.iter().map(|t| t.id).collect();
        let structurally_removed: HashSet<TurnId> = self
            .turns
            .iter()
            .filter(|t| {
                !rebuilt_ids.contains(&t.id)
                    && t.segment_ids
                        .iter()
                        .any(|&id| self.store.segment(id).is_some())
            })
            .map(|t| t.id)
            .collect();
        let structural_invalidations = self.detector.retract_turns(&structurally_removed);
        self.turns = Arc::new(rebuilt);
        self.reconciled_revision = Some(self.store.revision());
        // Every earlier turn already has an explicit boundary.
        self.next_stability_time = self
            .turns
            .last()
            .filter(|t| t.is_final && !t.is_stable && !self.store.is_cut_off(t))
            .map(|t| t.end_time + DEFAULT_STABILITY_DELAY);
        let (question, det_invalidated) = self
            .detector
            .evaluate_with_turn_ids(&self.turns, &rebuilt_ids);
        let mut all_invalidated = invalidated;
        all_invalidated.extend(structural_invalidations);
        all_invalidated.extend(det_invalidated);
        // A corrected question keeps its ID. Do not offer its old answer to
        // follow-ups about the new revision.
        self.suggestions
            .retain(|s| !all_invalidated.contains(&s.question.id));
        self.update(ReconciliationResult::Accepted, question, all_invalidated)
    }

    fn update(
        &self,
        result: ReconciliationResult,
        question: Option<QuestionState>,
        invalidated: Vec<QuestionId>,
    ) -> ConversationUpdate {
        let invalidated_id = |watch: &Option<GenerationContextWatch>| {
            watch
                .as_ref()
                .filter(|watch| !watch.valid)
                .map(|watch| watch.id)
        };
        ConversationUpdate {
            segments: Arc::clone(&self.cached_segments),
            turns: Arc::clone(&self.turns),
            new_question: question,
            invalidated_question_ids: invalidated,
            invalidated_context_id: invalidated_id(&self.generation_context),
            invalidated_speculative_context_id: invalidated_id(&self.speculative_context),
            revision: self.store.revision(),
            context_limited: self.store.context_limited(),
            gaps: self.store.gaps().to_vec(),
            result,
        }
    }
}
