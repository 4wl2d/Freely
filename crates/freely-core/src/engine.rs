use crate::context::{
    ContextBuilder, ContextConfiguration, ContextSnapshot, PriorSuggestion, RollingSummary,
    SummaryRequest, TokenEstimator,
};
use crate::domain::{
    AppError, AppErrorCategory, AppErrorDomain, AudioDiscontinuity, AudioSource, ConversationTurn,
    QuestionId, QuestionState, SegmentId, SessionEpoch, SessionId, SourceEpoch, TranscriptEvent,
    TranscriptFinality, TranscriptSegment, TurnId,
};
use crate::questions::{IntentHeuristics, QuestionDetector};
use crate::transcript::{
    ReconciliationResult, SegmentReference, TranscriptLimits, TranscriptStore, TurnBuilder,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ConversationUpdate {
    pub segments: Arc<Vec<TranscriptSegment>>,
    pub turns: Arc<Vec<ConversationTurn>>,
    pub new_question: Option<QuestionState>,
    pub invalidated_question_ids: Vec<QuestionId>,
    /// The prepared answer context whose selected evidence changed or was withdrawn.
    pub invalidated_context_id: Option<Uuid>,
    pub revision: u64,
    pub context_limited: bool,
    pub gaps: Vec<AudioDiscontinuity>,
    pub result: ReconciliationResult,
}

#[derive(Debug, Clone)]
struct GenerationContextWatch {
    id: Uuid,
    references: HashMap<SegmentId, SegmentReference>,
    material_text: HashMap<SegmentId, String>,
    valid: bool,
}

#[derive(Debug, Clone)]
pub struct ConversationEngine {
    session_id: Option<SessionId>,
    epoch: SessionEpoch,
    limits: TranscriptLimits,
    store: TranscriptStore,
    detector: QuestionDetector,
    turns: Arc<Vec<ConversationTurn>>,
    cached_segments: Arc<Vec<TranscriptSegment>>,
    reconciled_revision: Option<u64>,
    last_reconciliation_time: f64,
    next_stability_time: Option<f64>,
    summary: Option<RollingSummary>,
    pending_summary: Option<SummaryRequest>,
    suggestions: Vec<PriorSuggestion>,
    last_summary_time: f64,
    generation_context: Option<GenerationContextWatch>,
}

impl Default for ConversationEngine {
    fn default() -> Self {
        Self::new(TranscriptLimits::default())
    }
}

impl ConversationEngine {
    pub fn new(limits: TranscriptLimits) -> Self {
        Self {
            session_id: None,
            epoch: SessionEpoch::default(),
            limits,
            store: TranscriptStore::new(limits),
            detector: QuestionDetector::default(),
            turns: Arc::default(),
            cached_segments: Arc::default(),
            reconciled_revision: None,
            last_reconciliation_time: 0.0,
            next_stability_time: None,
            summary: None,
            pending_summary: None,
            suggestions: Vec::new(),
            last_summary_time: 0.0,
            generation_context: None,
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
        self.session_id = Some(session_id);
        self.epoch = epoch;
        self.store = TranscriptStore::new(self.limits);
        self.detector = QuestionDetector::default();
        self.detector.trigger_local_speech = trigger_local_speech;
        self.turns = Arc::default();
        self.cached_segments = Arc::default();
        self.reconciled_revision = None;
        self.last_reconciliation_time = 0.0;
        self.next_stability_time = None;
        self.summary = None;
        self.pending_summary = None;
        self.suggestions.clear();
        self.last_summary_time = 0.0;
        self.generation_context = None;
    }

    pub fn stop(&mut self, invalidated_epoch: SessionEpoch) {
        if !(invalidated_epoch > self.epoch
            || (self.session_id.is_none() && invalidated_epoch == self.epoch))
        {
            return;
        }
        self.session_id = None;
        self.epoch = invalidated_epoch;
        self.store = TranscriptStore::new(self.limits);
        self.detector = QuestionDetector::default();
        self.turns = Arc::default();
        self.cached_segments = Arc::default();
        self.reconciled_revision = None;
        self.next_stability_time = None;
        self.summary = None;
        self.pending_summary = None;
        self.suggestions.clear();
        self.generation_context = None;
    }

    pub fn set_source_epoch(
        &mut self,
        source_epoch: SourceEpoch,
        source: AudioSource,
        session_epoch: SessionEpoch,
    ) -> ConversationUpdate {
        if self.session_id.is_none() || session_epoch != self.epoch {
            return self.update(ReconciliationResult::WrongEpoch, None, Vec::new());
        }
        let revision = self.store.revision();
        self.store.set_source_epoch(source_epoch, source);
        if revision == self.store.revision() {
            return self.update(ReconciliationResult::Duplicate, None, Vec::new());
        }
        self.pending_summary = None;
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
        if let Some(watch) = &mut self.generation_context {
            if retired.iter().any(|id| watch.references.contains_key(id)) {
                watch.valid = false;
            }
        }
        let affected = self
            .turns
            .iter()
            .filter(|turn| turn.segment_ids.iter().any(|id| retired.contains(id)))
            .map(|turn| turn.id)
            .collect();
        let invalidated = self.detector.retract_turns(&affected);
        self.reconcile(
            self.last_reconciliation_time,
            ReconciliationResult::Accepted,
            invalidated,
        )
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
        if result == ReconciliationResult::Accepted
            || result == ReconciliationResult::RetiredSegment
        {
            self.invalidate_generation_context_if_needed(&event);
            self.invalidate_summary_if_needed(&event);
        }
        if result != ReconciliationResult::Accepted {
            return self.update(result, None, Vec::new());
        }
        let mut explicitly_invalidated = Vec::new();
        if let Some(id) = retract_id {
            let affected: HashSet<TurnId> = self
                .turns
                .iter()
                .filter(|t| t.segment_ids.contains(&id))
                .map(|t| t.id)
                .collect();
            explicitly_invalidated = self.detector.retract_turns(&affected);
        }
        let evicted = self.store.enforce_limits();
        if !evicted.is_empty() {
            self.compact_extractively(&evicted);
        }
        self.reconcile(now, result, explicitly_invalidated)
    }

    pub fn tick(&mut self, now: f64, session_epoch: Option<SessionEpoch>) -> ConversationUpdate {
        if self.session_id.is_none() || session_epoch.is_some_and(|e| e != self.epoch) {
            return self.update(ReconciliationResult::WrongEpoch, None, Vec::new());
        }
        self.reconcile(now, ReconciliationResult::Accepted, Vec::new())
    }

    pub fn current_update(&self) -> ConversationUpdate {
        self.update(ReconciliationResult::Accepted, None, Vec::new())
    }

    pub fn recent_questions(&self) -> &[QuestionState] {
        self.detector.questions()
    }

    pub fn rolling_summary(&self) -> Option<&RollingSummary> {
        self.summary.as_ref()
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
        ContextBuilder::build(
            session_id,
            self.epoch,
            self.store.revision(),
            question,
            &self.turns,
            self.summary.as_ref(),
            &self.suggestions,
            self.store.gaps(),
            self.store.context_limited(),
            configuration,
        )
    }

    pub fn context_for_generation(
        &mut self,
        question: QuestionState,
        configuration: &ContextConfiguration,
    ) -> Result<(ContextSnapshot, Uuid), AppError> {
        let snapshot = self.context(question, configuration)?;
        let selected_ids: HashSet<SegmentId> = snapshot
            .provenance
            .iter()
            .flat_map(|p| p.segment_ids.iter().copied())
            .collect();
        let mut references = HashMap::new();
        let mut material_text = HashMap::new();
        for &id in &selected_ids {
            if let Some(seg) = self.store.segment(id) {
                references.insert(id, SegmentReference::from_segment(seg));
                material_text.insert(id, IntentHeuristics::material_text(&seg.text));
            }
        }
        if let Some(sum) = &self.summary {
            for r in &sum.references {
                if selected_ids.contains(&r.id) {
                    references.entry(r.id).or_insert_with(|| r.clone());
                }
            }
        }
        let id = Uuid::new_v4();
        self.generation_context = Some(GenerationContextWatch {
            id,
            references,
            material_text,
            valid: true,
        });
        Ok((snapshot, id))
    }

    pub fn generation_context_is_current(&self, id: Uuid) -> bool {
        self.session_id.is_some()
            && self
                .generation_context
                .as_ref()
                .is_some_and(|w| w.id == id && w.valid)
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
        while self.suggestions.len() > 20
            || self
                .suggestions
                .iter()
                .map(|s| s.text.len() + s.question.text.len())
                .sum::<usize>()
                > 128 * 1_024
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
        self.prepare_summary_with_budget(now, 8_000)
    }

    /// Select whole referenced segments before building the request. Truncating
    /// the wire text afterwards would attribute a summary to unseen speech.
    pub fn prepare_summary_with_budget(
        &mut self,
        now: f64,
        text_budget: usize,
    ) -> Option<SummaryRequest> {
        let text_budget = text_budget.min(8_000);
        if self.session_id.is_none() || self.pending_summary.is_some() {
            return None;
        }
        // Accepted events already publish an ordered, immutable transcript.
        // The once-a-second summary check need not sort and copy it again.
        let segments = &self.cached_segments;
        let threshold = ((self.limits.maximum_segments as f64) * 0.75) as usize;
        if segments.len() < 4
            || !(segments.len() >= threshold || now - self.last_summary_time >= 300.0)
        {
            return None;
        }
        let older = segments
            .iter()
            .filter(|s| {
                s.finality == TranscriptFinality::Final
                    && s.end_time < now - 30.0
                    && s.text.len() + 32 <= text_budget
                    && !self.overlaps_gap(s)
            })
            .take(256);
        let mut included = Vec::new();
        let mut bytes = 0usize;
        for value in older {
            if bytes + value.text.len() + 32 > text_budget {
                break;
            }
            bytes += value.text.len() + 32;
            included.push(value);
        }
        if included.is_empty()
            || self.summary.as_ref().is_some_and(|summary| {
                !summary.is_extractive_fallback
                    && included
                        .iter()
                        .map(|s| SegmentReference::from_segment(s))
                        .eq(summary.references.iter().cloned())
            })
        {
            return None;
        }
        let request = SummaryRequest {
            id: Uuid::new_v4(),
            session_epoch: self.epoch,
            references: included
                .iter()
                .map(|s| SegmentReference::from_segment(s))
                .collect(),
            text: included
                .iter()
                .map(|s| format!("[{}] {}", s.source.label(), s.text))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        self.pending_summary = Some(request.clone());
        Some(request)
    }

    /// Check the selected excerpt again at provider admission. A source
    /// change, correction, retraction, eviction or gap can retire it in queue.
    pub fn summary_request_is_current(&self, id: Uuid) -> bool {
        self.pending_summary.as_ref().is_some_and(|pending| {
            pending.id == id
                && self.session_id.is_some()
                && pending.session_epoch == self.epoch
                && self.store.matches(&pending.references)
        })
    }

    pub fn commit_summary(
        &mut self,
        request: &SummaryRequest,
        facts: impl Into<String>,
        uncertainties: Vec<String>,
        unresolved_topics: Vec<String>,
        now: f64,
    ) -> bool {
        if self.session_id.is_none()
            || request.session_epoch != self.epoch
            || self.pending_summary.as_ref().map(|p| p.id) != Some(request.id)
        {
            return false;
        }
        self.pending_summary = None;
        if !self.store.matches(&request.references) {
            return false;
        }
        let facts = facts.into();
        let total_bytes = facts.len()
            + uncertainties.iter().map(String::len).sum::<usize>()
            + unresolved_topics.iter().map(String::len).sum::<usize>();
        if total_bytes > 2_000 {
            return false;
        }
        self.summary = Some(RollingSummary::new(
            request.references.clone(),
            facts,
            uncertainties,
            unresolved_topics,
            false,
        ));
        self.last_summary_time = now;
        true
    }

    pub fn summary_failed(&mut self, request_id: Uuid) {
        if self.pending_summary.as_ref().map(|p| p.id) != Some(request_id) {
            return;
        }
        if let Some(req) = self.pending_summary.take() {
            let segs: Vec<TranscriptSegment> = req
                .references
                .iter()
                .filter_map(|r| self.store.segment(r.id).cloned())
                .collect();
            self.compact_extractively(&segs);
        }
    }

    fn reconcile(
        &mut self,
        now: f64,
        result: ReconciliationResult,
        invalidated: Vec<QuestionId>,
    ) -> ConversationUpdate {
        self.last_reconciliation_time = now;
        let transcript_changed = self.reconciled_revision != Some(self.store.revision());
        if !transcript_changed
            && invalidated.is_empty()
            && self.next_stability_time.is_none_or(|t| now < t)
        {
            return self.update(result, None, Vec::new());
        }
        if transcript_changed {
            self.cached_segments = Arc::new(self.store.segments());
        }
        let rebuilt = TurnBuilder::build(
            &self.cached_segments,
            now,
            0.9,
            0.3,
            self.store.gaps(),
            &self.turns,
        );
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
        self.next_stability_time = self
            .turns
            .iter()
            .filter(|t| t.is_final && !t.is_stable)
            .map(|t| t.end_time + 0.3)
            .reduce(f64::min);
        let (question, det_invalidated) = self
            .detector
            .evaluate_with_turn_ids(&self.turns, &rebuilt_ids);
        let mut all_invalidated = invalidated;
        all_invalidated.extend(structural_invalidations);
        all_invalidated.extend(det_invalidated);
        self.update(result, question, all_invalidated)
    }

    fn update(
        &self,
        result: ReconciliationResult,
        question: Option<QuestionState>,
        invalidated: Vec<QuestionId>,
    ) -> ConversationUpdate {
        let invalidated_context_id = self
            .generation_context
            .as_ref()
            .filter(|w| !w.valid)
            .map(|w| w.id);
        ConversationUpdate {
            segments: Arc::clone(&self.cached_segments),
            turns: Arc::clone(&self.turns),
            new_question: question,
            invalidated_question_ids: invalidated,
            invalidated_context_id,
            revision: self.store.revision(),
            context_limited: self.store.context_limited(),
            gaps: self.store.gaps().to_vec(),
            result,
        }
    }

    fn invalidate_generation_context_if_needed(&mut self, event: &TranscriptEvent) {
        let Some(watch) = self.generation_context.as_mut() else {
            return;
        };
        if !watch.valid {
            return;
        }
        let affected = match event {
            TranscriptEvent::Upsert(seg)
            | TranscriptEvent::Insert(seg)
            | TranscriptEvent::Update(seg)
            | TranscriptEvent::Finalize(seg)
            | TranscriptEvent::Revise(seg) => {
                if let Some(prev) = watch.references.get(&seg.id) {
                    seg.source == prev.source
                        && seg.stream_epoch == prev.stream_epoch
                        && seg.sequence == prev.sequence
                        && seg.revision > prev.revision
                        && watch.material_text.get(&seg.id).is_none_or(|selected| {
                            let revised = IntentHeuristics::material_text(&seg.text);
                            // Ongoing speech can append words while an answer
                            // runs. A replacement or a changed final still
                            // invalidates the original selection.
                            revised != *selected
                                && (seg.finality == TranscriptFinality::Final
                                    || !revised.starts_with(selected))
                        })
                } else {
                    false
                }
            }
            TranscriptEvent::Retract {
                id,
                source,
                stream_epoch: epoch,
                revision,
                sequence,
            } => {
                if let Some(prev) = watch.references.get(id) {
                    *source == prev.source
                        && *epoch == prev.stream_epoch
                        && *revision > prev.revision
                        && sequence.is_none_or(|s| s == prev.sequence)
                } else {
                    false
                }
            }
            TranscriptEvent::Gap(gap) => watch.references.values().any(|r| {
                r.source == gap.source
                    && r.stream_epoch == gap.stream_epoch
                    && r.start_time < gap.end_time
                    && r.end_time > gap.start_time
            }),
        };
        if affected {
            watch.valid = false;
        }
    }

    fn invalidate_summary_if_needed(&mut self, event: &TranscriptEvent) {
        let (id, revision) = match event {
            TranscriptEvent::Upsert(seg)
            | TranscriptEvent::Insert(seg)
            | TranscriptEvent::Update(seg)
            | TranscriptEvent::Finalize(seg)
            | TranscriptEvent::Revise(seg) => (seg.id, seg.revision),
            TranscriptEvent::Retract { id, revision, .. } => (*id, *revision),
            TranscriptEvent::Gap(gap) => {
                let overlaps = |r: &SegmentReference| {
                    r.source == gap.source
                        && r.stream_epoch == gap.stream_epoch
                        && r.start_time < gap.end_time
                        && r.end_time > gap.start_time
                };
                if self
                    .pending_summary
                    .as_ref()
                    .is_some_and(|p| p.references.iter().any(overlaps))
                {
                    self.pending_summary = None;
                }
                if self
                    .summary
                    .as_ref()
                    .is_some_and(|s| s.references.iter().any(overlaps))
                {
                    self.summary = Some(RollingSummary::new(
                        Vec::new(),
                        "",
                        vec!["An earlier summary overlapped a newly reported audio gap; older context is incomplete.".to_string()],
                        Vec::new(),
                        true,
                    ));
                }
                return;
            }
        };
        if self.summary.as_ref().is_some_and(|s| {
            s.references
                .iter()
                .any(|r| r.id == id && revision > r.revision)
        }) {
            self.summary = Some(RollingSummary::new(
                Vec::new(),
                "",
                vec!["An earlier summary was invalidated by a transcript correction; older context is incomplete.".to_string()],
                Vec::new(),
                true,
            ));
        }
    }

    fn compact_extractively(&mut self, segments: &[TranscriptSegment]) {
        let stable: Vec<&TranscriptSegment> = segments
            .iter()
            .filter(|s| s.finality == TranscriptFinality::Final && !self.overlaps_gap(s))
            .collect();
        if stable.is_empty() {
            return;
        }
        let mut selected = Vec::new();
        let mut bytes = 0usize;
        for value in stable.into_iter().rev() {
            let cost = value.text.len() + value.source.label().len() + 4;
            if bytes + cost <= 1_700 {
                selected.push(value);
                bytes += cost;
            }
        }
        selected.reverse();
        let refs = selected
            .iter()
            .map(|s| SegmentReference::from_segment(s))
            .collect();
        let facts = selected
            .iter()
            .map(|s| format!("[{}] {}", s.source.label(), s.text))
            .collect::<Vec<_>>()
            .join("\n");
        self.summary = Some(RollingSummary::new(
            refs,
            facts,
            vec!["Extractive fallback retains selected recent older statements; earlier context may be missing.".to_string()],
            Vec::new(),
            true,
        ));
    }

    fn overlaps_gap(&self, segment: &TranscriptSegment) -> bool {
        self.store.gaps().iter().any(|g| {
            g.source == segment.source
                && g.stream_epoch == segment.stream_epoch
                && g.start_time < segment.end_time
                && g.end_time > segment.start_time
        })
    }
}
