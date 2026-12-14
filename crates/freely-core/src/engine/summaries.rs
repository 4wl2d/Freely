//! Older speech has two representations. The provider summarizes an immutable
//! excerpt, while local compaction retains whole statements when speech ages
//! out of the transcript or the provider is unavailable.

use crate::context::{RollingSummary, SummaryRequest};
use crate::domain::{SessionEpoch, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use crate::transcript::{SegmentReference, TranscriptStore};
use uuid::Uuid;

pub(super) const REQUEST_LIMIT: usize = 8_000;
const RESULT_LIMIT: usize = 2_000;
const EXTRACT_LIMIT: usize = 1_700;

#[derive(Debug, Clone, Default)]
pub(super) struct Summaries {
    pub(super) current: Option<RollingSummary>,
    pending: Option<SummaryRequest>,
    last_commit: f64,
}

impl Summaries {
    pub(super) fn prepare(
        &mut self,
        store: &TranscriptStore,
        segments: &[TranscriptSegment],
        session_epoch: SessionEpoch,
        now: f64,
        text_budget: usize,
    ) -> Option<SummaryRequest> {
        let threshold = (store.limits.maximum_segments as f64 * 0.75) as usize;
        if !now.is_finite()
            || self.pending.is_some()
            || segments.len() < 4
            || (segments.len() < threshold && now - self.last_commit < 300.0)
        {
            return None;
        }

        // The engine already publishes these segments in capture order. Keep
        // each label and utterance together so the references match the text.
        let text_budget = text_budget.min(REQUEST_LIMIT);
        let mut remaining = text_budget;
        let mut selected = Vec::new();
        for segment in segments {
            let cost = segment.text.len() + 32; // Reserve room for the source label and separators.
            if segment.finality != TranscriptFinality::Final
                || segment.end_time >= now - 30.0
                || cost > text_budget
                || store.interrupted(segment)
            {
                continue;
            }
            if cost > remaining || selected.len() == 256 {
                break;
            }
            remaining -= cost;
            selected.push(segment);
        }
        if selected.is_empty() {
            return None;
        }
        let references = references(&selected);
        if self.current.as_ref().is_some_and(|summary| {
            !summary.is_extractive_fallback && references == summary.references
        }) {
            return None;
        }
        let request = SummaryRequest {
            id: Uuid::new_v4(),
            session_epoch,
            references,
            text: labeled_text(&selected),
        };
        self.pending = Some(request.clone());
        Some(request)
    }

    pub(super) fn is_current(&self, id: Uuid, store: &TranscriptStore) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|request| id == request.id && store.matches(&request.references))
    }

    pub(super) fn cancel_pending(&mut self) {
        self.pending = None;
    }

    pub(super) fn commit(
        &mut self,
        store: &TranscriptStore,
        request: &SummaryRequest,
        facts: impl Into<String>,
        uncertainties: Vec<String>,
        unresolved_topics: Vec<String>,
        now: f64,
    ) -> bool {
        // Validate the exact excerpt. A late or modified response cannot
        // consume a newer request, even when the caller reuses an ID.
        if self.pending.as_ref() != Some(request) {
            return false;
        }
        self.pending = None;
        if !store.matches(&request.references) {
            return false;
        }
        let facts = facts.into();
        let total_bytes = facts.len()
            + uncertainties.iter().map(String::len).sum::<usize>()
            + unresolved_topics.iter().map(String::len).sum::<usize>();
        if total_bytes > RESULT_LIMIT {
            return false;
        }
        self.current = Some(RollingSummary::new(
            request.references.clone(),
            facts,
            uncertainties,
            unresolved_topics,
            false,
        ));
        self.last_commit = now;
        true
    }

    pub(super) fn failed(&mut self, id: Uuid, store: &TranscriptStore) {
        let Some(request) = self.pending.take_if(|request| request.id == id) else {
            return;
        };
        if store.matches(&request.references) {
            self.compact(
                store,
                request
                    .references
                    .iter()
                    .filter_map(|r| store.segment(r.id)),
            );
        }
    }

    pub(super) fn compact<'a>(
        &mut self,
        store: &TranscriptStore,
        segments: impl DoubleEndedIterator<Item = &'a TranscriptSegment>,
    ) {
        let mut selected = Vec::new();
        let mut remaining = EXTRACT_LIMIT;
        let mut has_stable_speech = false;
        for segment in segments.rev() {
            if segment.finality != TranscriptFinality::Final || store.interrupted(segment) {
                continue;
            }
            has_stable_speech = true;
            let cost = segment.text.len() + segment.source.label().len() + 4;
            if cost <= remaining {
                selected.push(segment);
                remaining -= cost;
            }
        }
        if !has_stable_speech {
            return;
        }
        selected.reverse();
        self.current = Some(RollingSummary::new(
            references(&selected),
            labeled_text(&selected),
            vec!["Extractive fallback retains selected recent older statements; earlier context may be missing.".to_string()],
            Vec::new(),
            true,
        ));
    }

    pub(super) fn invalidate(&mut self, event: &TranscriptEvent) {
        if self.pending.is_none() && self.current.is_none() {
            return;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|request| affects(event, &request.references))
        {
            self.pending = None;
        }
        if self
            .current
            .as_ref()
            .is_some_and(|summary| affects(event, &summary.references))
        {
            let reason = match event {
                TranscriptEvent::Gap(_) => "An earlier summary overlapped a newly reported audio gap; older context is incomplete.",
                _ => "An earlier summary was invalidated by a transcript correction; older context is incomplete.",
            };
            self.current = Some(RollingSummary::new(
                Vec::new(),
                "",
                vec![reason.to_owned()],
                Vec::new(),
                true,
            ));
        }
    }
}

fn affects(event: &TranscriptEvent, references: &[SegmentReference]) -> bool {
    let (id, revision) = match event {
        TranscriptEvent::Upsert(segment)
        | TranscriptEvent::Insert(segment)
        | TranscriptEvent::Update(segment)
        | TranscriptEvent::Finalize(segment)
        | TranscriptEvent::Revise(segment) => (segment.id, segment.revision),
        TranscriptEvent::Retract { id, revision, .. } => (*id, *revision),
        TranscriptEvent::Gap(gap) => return references.iter().any(|r| r.overlaps(gap)),
    };
    references
        .iter()
        .any(|r| r.id == id && revision > r.revision)
}

fn references(segments: &[&TranscriptSegment]) -> Vec<SegmentReference> {
    segments
        .iter()
        .map(|s| SegmentReference::from_segment(s))
        .collect()
}

fn labeled_text(segments: &[&TranscriptSegment]) -> String {
    segments
        .iter()
        .map(|s| format!("[{}] {}", s.source.label(), s.text))
        .collect::<Vec<_>>()
        .join("\n")
}
