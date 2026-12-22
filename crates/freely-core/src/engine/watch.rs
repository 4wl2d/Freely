//! Track the evidence selected for one answer or one unconfirmed prefix.
//! Unrelated speech and routine eviction do not cancel a useful answer.

use crate::context::{ContextSnapshot, RollingSummary};
use crate::domain::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use crate::questions::IntentHeuristics;
use crate::transcript::{SegmentReference, TranscriptStore};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone)]
struct SelectedSegment {
    reference: SegmentReference,
    // Summary-only evidence may have left the transcript already.
    material_text: Option<String>,
}

impl SelectedSegment {
    fn changed(&self, segment: &TranscriptSegment, may_continue: bool) -> bool {
        let original = &self.reference;
        if segment.source != original.source
            || segment.stream_epoch != original.stream_epoch
            || segment.sequence != original.sequence
            || segment.revision <= original.revision
        {
            return false;
        }
        let Some(selected) = &self.material_text else {
            return true;
        };
        let revised = IntentHeuristics::material_text(&segment.text);
        if revised == *selected {
            return false;
        }
        // A growing partial can append words. Replacing the final word
        // (including changing "20" to "200") changes the selected evidence.
        (segment.finality == TranscriptFinality::Final && !may_continue)
            || !revised
                .strip_prefix(selected)
                .is_some_and(|tail| tail.starts_with(' '))
    }
}

#[derive(Debug, Clone)]
pub(super) struct GenerationContextWatch {
    pub(super) id: Uuid,
    selected: HashMap<SegmentId, SelectedSegment>,
    /// Whether words added when a selected segment is finalized leave the
    /// evidence as it was.
    may_continue: bool,
    pub(super) valid: bool,
}

impl GenerationContextWatch {
    /// `question` lists the speech a detected question was taken from. Its
    /// words are evidence even when the budget left their turn out.
    pub(super) fn new(
        snapshot: &ContextSnapshot,
        store: &TranscriptStore,
        summary: Option<&RollingSummary>,
        question: Vec<SegmentId>,
        may_continue: bool,
    ) -> Self {
        let ids: HashSet<_> = snapshot
            .provenance
            .iter()
            .flat_map(|p| p.segment_ids.iter().copied())
            .chain(question)
            .collect();
        let mut selected = HashMap::with_capacity(ids.len());
        for &id in &ids {
            if let Some(segment) = store.segment(id) {
                selected.insert(
                    id,
                    SelectedSegment {
                        reference: SegmentReference::from_segment(segment),
                        material_text: Some(IntentHeuristics::material_text(&segment.text)),
                    },
                );
            }
        }
        if let Some(summary) = summary {
            for reference in &summary.references {
                if ids.contains(&reference.id) {
                    selected
                        .entry(reference.id)
                        .or_insert_with(|| SelectedSegment {
                            reference: reference.clone(),
                            material_text: None,
                        });
                }
            }
        }
        Self {
            id: Uuid::new_v4(),
            selected,
            may_continue,
            valid: true,
        }
    }

    pub(super) fn retire(&mut self, ids: &HashSet<SegmentId>) {
        if ids.iter().any(|id| self.selected.contains_key(id)) {
            self.valid = false;
        }
    }

    pub(super) fn observe(&mut self, event: &TranscriptEvent) {
        if !self.valid {
            return;
        }
        let affected = match event {
            TranscriptEvent::Upsert(segment)
            | TranscriptEvent::Insert(segment)
            | TranscriptEvent::Update(segment)
            | TranscriptEvent::Finalize(segment)
            | TranscriptEvent::Revise(segment) => self
                .selected
                .get(&segment.id)
                .is_some_and(|evidence| evidence.changed(segment, self.may_continue)),
            TranscriptEvent::Retract {
                id,
                source,
                stream_epoch,
                revision,
                sequence,
            } => self.selected.get(id).is_some_and(|evidence| {
                let original = &evidence.reference;
                *source == original.source
                    && *stream_epoch == original.stream_epoch
                    && *revision > original.revision
                    && sequence.is_none_or(|s| s == original.sequence)
            }),
            TranscriptEvent::Gap(gap) => self
                .selected
                .values()
                .any(|evidence| evidence.reference.overlaps(gap)),
        };
        self.valid = !affected;
    }
}
