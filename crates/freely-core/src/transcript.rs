//! Source-epoch validation, transcript reconciliation, and bounded retention.
//!
//! The store accepts out-of-order callbacks, but publishes speech in capture
//! order. A retraction leaves a version behind to reject late callbacks. When
//! those records roll over, a per-source sequence floor bounds the memory cost.

mod turns;

pub use turns::TurnBuilder;
pub(crate) use turns::{DEFAULT_GAP_THRESHOLD, DEFAULT_STABILITY_DELAY};

use crate::domain::{
    AudioDiscontinuity, AudioSource, SegmentId, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscriptLimits {
    pub maximum_age: f64,
    pub maximum_segments: usize,
    pub maximum_text_bytes: usize,
    pub maximum_gaps: usize,
}

impl Default for TranscriptLimits {
    fn default() -> Self {
        Self::new(600.0, 2_000, 2 * 1_024 * 1_024, 128)
    }
}

impl TranscriptLimits {
    pub fn new(
        maximum_age: f64,
        maximum_segments: usize,
        maximum_text_bytes: usize,
        maximum_gaps: usize,
    ) -> Self {
        Self {
            maximum_age: maximum_age.max(1.0),
            maximum_segments: maximum_segments.max(1),
            maximum_text_bytes: maximum_text_bytes.max(128),
            maximum_gaps: maximum_gaps.max(1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReconciliationResult {
    Accepted,
    Duplicate,
    StaleRevision,
    WrongEpoch,
    InvalidSegment,
    RetiredSegment,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SegmentReference {
    pub id: SegmentId,
    pub source: AudioSource,
    pub stream_epoch: SourceEpoch,
    pub sequence: u64,
    pub revision: u64,
    pub start_time: f64,
    pub end_time: f64,
}

impl SegmentReference {
    pub fn from_segment(segment: &TranscriptSegment) -> Self {
        Self {
            id: segment.id,
            source: segment.source,
            stream_epoch: segment.stream_epoch,
            sequence: segment.sequence,
            revision: segment.revision,
            start_time: segment.start_time,
            end_time: segment.end_time,
        }
    }

    pub(crate) fn overlaps(&self, gap: &AudioDiscontinuity) -> bool {
        gap.overlaps(
            self.source,
            self.stream_epoch,
            self.start_time,
            self.end_time,
        )
    }
}

/// Identity survives retraction even when the corresponding text is gone.
#[derive(Debug, Clone, Copy)]
struct SegmentVersion {
    source: AudioSource,
    stream_epoch: SourceEpoch,
    sequence: u64,
    revision: u64,
}

impl From<&TranscriptSegment> for SegmentVersion {
    fn from(segment: &TranscriptSegment) -> Self {
        Self {
            source: segment.source,
            stream_epoch: segment.stream_epoch,
            sequence: segment.sequence,
            revision: segment.revision,
        }
    }
}

/// A value store owned by ConversationEngine. No callback-arrival order is exposed as transcript order.
#[derive(Debug, Clone)]
pub struct TranscriptStore {
    pub limits: TranscriptLimits,
    revision: u64,
    context_limited: bool,
    gaps: Vec<AudioDiscontinuity>,
    earlier_interruptions: HashSet<SegmentId>,
    /// Sentences that ended because somebody stopped listening. Their words
    /// are as good as any others, but half a sentence asks nothing by itself.
    cut_off: HashSet<SegmentId>,
    entries: HashMap<SegmentId, TranscriptSegment>,
    tombstones: HashMap<SegmentId, SegmentVersion>,
    tombstone_order: VecDeque<SegmentId>,
    retired_sequence: HashMap<AudioSource, u64>,
    source_epochs: HashMap<AudioSource, SourceEpoch>,
    newest_time: f64,
}

impl Default for TranscriptStore {
    fn default() -> Self {
        Self::new(TranscriptLimits::default())
    }
}

impl TranscriptStore {
    pub fn new(limits: TranscriptLimits) -> Self {
        Self {
            limits,
            revision: 0,
            context_limited: false,
            gaps: Vec::new(),
            earlier_interruptions: HashSet::new(),
            cut_off: HashSet::new(),
            entries: HashMap::new(),
            tombstones: HashMap::new(),
            tombstone_order: VecDeque::new(),
            retired_sequence: HashMap::new(),
            source_epochs: HashMap::new(),
            newest_time: 0.0,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn context_limited(&self) -> bool {
        self.context_limited
    }

    pub fn gaps(&self) -> &[AudioDiscontinuity] {
        &self.gaps
    }

    pub(crate) fn interrupted(&self, segment: &TranscriptSegment) -> bool {
        self.earlier_interruptions.contains(&segment.id)
            || self.gaps.iter().any(|gap| {
                gap.overlaps(
                    segment.source,
                    segment.stream_epoch,
                    segment.start_time,
                    segment.end_time,
                )
            })
    }

    pub(crate) fn mark_earlier_interruptions(&self, turns: &mut [crate::ConversationTurn]) {
        if self.earlier_interruptions.is_empty() {
            return;
        }
        for turn in turns {
            turn.has_audio_gap |= turn
                .segment_ids
                .iter()
                .any(|id| self.earlier_interruptions.contains(id));
        }
    }

    /// Keep the unfinished words of a source as they stand, because no
    /// recognizer will ever finish them.
    pub(crate) fn cut_off_live_speech(&mut self, source: AudioSource) {
        self.cut_off.retain(|id| self.entries.contains_key(id));
        for segment in self.entries.values_mut() {
            if segment.source == source && segment.finality == TranscriptFinality::Partial {
                segment.finality = TranscriptFinality::Final;
                segment.revision = segment.revision.wrapping_add(1);
                self.cut_off.insert(segment.id);
            }
        }
    }

    pub(crate) fn is_cut_off(&self, turn: &crate::ConversationTurn) -> bool {
        turn.segment_ids.iter().any(|id| self.cut_off.contains(id))
    }

    pub fn segments(&self) -> Vec<TranscriptSegment> {
        self.ordered_segments().into_iter().cloned().collect()
    }

    fn ordered_segments(&self) -> Vec<&TranscriptSegment> {
        let mut segments: Vec<_> = self.entries.values().collect();
        segments.sort_unstable_by(|lhs, rhs| Self::ordered(lhs, rhs));
        segments
    }

    pub fn text_bytes(&self) -> usize {
        self.entries.values().map(|s| s.text.len()).sum()
    }

    pub fn segment(&self, id: SegmentId) -> Option<&TranscriptSegment> {
        self.entries.get(&id)
    }

    pub fn matches(&self, references: &[SegmentReference]) -> bool {
        references.iter().all(|r| {
            self.entries.get(&r.id).is_some_and(|value| {
                value.revision == r.revision
                    && value.source == r.source
                    && value.stream_epoch == r.stream_epoch
                    && value.sequence == r.sequence
            })
        })
    }

    fn source_epoch(&self, source: AudioSource) -> SourceEpoch {
        self.source_epochs.get(&source).copied().unwrap_or_default()
    }

    pub fn set_source_epoch(&mut self, epoch: SourceEpoch, source: AudioSource) {
        if epoch <= self.source_epoch(source) {
            return;
        }
        self.source_epochs.insert(source, epoch);
        self.retired_sequence.remove(&source);
        // Old-epoch finals and retractions will be rejected. Only committed
        // speech may outlive the recognizer that produced it.
        self.entries.retain(|_, segment| {
            segment.source != source || segment.finality == TranscriptFinality::Final
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn apply(&mut self, event: TranscriptEvent) -> ReconciliationResult {
        let result = match event {
            TranscriptEvent::Upsert(segment)
            | TranscriptEvent::Insert(segment)
            | TranscriptEvent::Update(segment)
            | TranscriptEvent::Finalize(segment)
            | TranscriptEvent::Revise(segment) => self.upsert(segment),
            TranscriptEvent::Retract {
                id,
                source,
                stream_epoch,
                revision,
                sequence,
            } => self.retract(id, source, stream_epoch, revision, sequence),
            TranscriptEvent::Gap(gap) => self.record_gap(gap),
        };
        if result == ReconciliationResult::Accepted {
            self.revision = self.revision.wrapping_add(1);
        }
        result
    }

    fn version(&self, id: SegmentId) -> Option<SegmentVersion> {
        self.entries
            .get(&id)
            .map(SegmentVersion::from)
            .or_else(|| self.tombstones.get(&id).copied())
    }

    fn upsert(&mut self, segment: TranscriptSegment) -> ReconciliationResult {
        if self.source_epoch(segment.source) != segment.stream_epoch {
            return ReconciliationResult::WrongEpoch;
        }
        if !segment.start_time.is_finite()
            || !segment.end_time.is_finite()
            || segment.start_time < 0.0
            || segment.end_time < segment.start_time
            || segment.text.len() > self.limits.maximum_text_bytes
            || segment
                .confidence
                .is_some_and(|c| !(0.0..=1.0).contains(&c))
        {
            return ReconciliationResult::InvalidSegment;
        }
        if let Some(old) = self.version(segment.id) {
            if old.source != segment.source
                || old.stream_epoch != segment.stream_epoch
                || old.sequence != segment.sequence
            {
                return ReconciliationResult::InvalidSegment;
            }
            if segment.revision <= old.revision {
                return if self.entries.get(&segment.id) == Some(&segment) {
                    ReconciliationResult::Duplicate
                } else {
                    ReconciliationResult::StaleRevision
                };
            }
        }
        if let Some(old) = self.entries.get(&segment.id) {
            if old.finality == TranscriptFinality::Final
                && segment.finality != TranscriptFinality::Final
            {
                return ReconciliationResult::StaleRevision;
            }
        } else if self
            .retired_sequence
            .get(&segment.source)
            .is_some_and(|&floor| segment.sequence <= floor)
            || segment.end_time < self.newest_time - self.limits.maximum_age
        {
            return ReconciliationResult::RetiredSegment;
        }

        self.newest_time = self.newest_time.max(segment.end_time);
        self.entries.insert(segment.id, segment);
        ReconciliationResult::Accepted
    }

    fn retract(
        &mut self,
        id: SegmentId,
        source: AudioSource,
        stream_epoch: SourceEpoch,
        revision: u64,
        supplied_sequence: Option<u64>,
    ) -> ReconciliationResult {
        if self.source_epoch(source) != stream_epoch {
            return ReconciliationResult::WrongEpoch;
        }
        let sequence = if let Some(old) = self.version(id) {
            if old.source != source
                || old.stream_epoch != stream_epoch
                || supplied_sequence.is_some_and(|s| s != old.sequence)
            {
                return ReconciliationResult::InvalidSegment;
            }
            if revision <= old.revision {
                return ReconciliationResult::StaleRevision;
            }
            old.sequence
        } else if let Some(sequence) = supplied_sequence {
            sequence
        } else {
            // A retraction arriving before the insert needs its own sequence.
            return ReconciliationResult::InvalidSegment;
        };

        self.entries.remove(&id);
        let version = SegmentVersion {
            source,
            stream_epoch,
            sequence,
            revision,
        };
        if self.tombstones.insert(id, version).is_none() {
            self.tombstone_order.push_back(id);
        }
        while self.tombstone_order.len() > self.limits.maximum_segments {
            let id = self.tombstone_order.pop_front().expect("non-empty queue");
            if let Some(retired) = self.tombstones.remove(&id) {
                self.retire(retired);
            }
        }
        ReconciliationResult::Accepted
    }

    fn record_gap(&mut self, gap: AudioDiscontinuity) -> ReconciliationResult {
        if self.source_epoch(gap.source) != gap.stream_epoch {
            return ReconciliationResult::WrongEpoch;
        }
        let lost_ok = gap.lost_duration.is_none_or(|d| {
            d.is_finite() && d >= 0.0 && d <= gap.end_time - gap.start_time + 0.001
        });
        if !gap.start_time.is_finite()
            || !gap.end_time.is_finite()
            || gap.start_time < 0.0
            || gap.end_time < gap.start_time
            || !lost_ok
        {
            return ReconciliationResult::InvalidSegment;
        }
        if self.gaps.last() == Some(&gap) {
            return ReconciliationResult::Duplicate;
        }
        self.gaps.push(gap);
        if self.gaps.len() > self.limits.maximum_gaps {
            let drop_n = self.gaps.len() - self.limits.maximum_gaps;
            self.context_limited = true;
            // Rotating the diagnostic log must not make interrupted speech
            // eligible for automatic answers or summaries again. Keep just
            // the affected IDs and prune them on every rotation, bounding
            // the set to one transcript window even during a gap storm.
            self.earlier_interruptions
                .retain(|id| self.entries.contains_key(id));
            for gap in self.gaps.drain(0..drop_n) {
                self.earlier_interruptions.extend(
                    self.entries
                        .values()
                        .filter(|s| {
                            gap.overlaps(s.source, s.stream_epoch, s.start_time, s.end_time)
                        })
                        .map(|s| s.id),
                );
            }
        }

        ReconciliationResult::Accepted
    }

    fn retire(&mut self, version: SegmentVersion) {
        self.context_limited = true;
        // A new recognizer can start numbering from zero while older finals
        // are still retained. Their retirement must not affect the new stream.
        if self.source_epoch(version.source) == version.stream_epoch {
            let floor = self.retired_sequence.entry(version.source).or_default();
            *floor = (*floor).max(version.sequence);
        }
    }

    /// Return evicted segments in capture order for extractive compaction.
    pub fn enforce_limits(&mut self) -> Vec<TranscriptSegment> {
        // Start order and end order can differ when two sources overlap. Age
        // out every expired segment before applying count and byte limits.
        let cutoff = self.newest_time - self.limits.maximum_age;
        let mut bytes = 0;
        let mut evicted: Vec<_> = self
            .entries
            .extract_if(|_, segment| {
                if segment.end_time < cutoff {
                    true
                } else {
                    bytes += segment.text.len();
                    false
                }
            })
            .map(|(_, segment)| segment)
            .collect();

        // In the common case reconciliation will sort the retained transcript
        // once. Only sort here if we must remove extra entries oldest first.
        let count = self.entries.len();
        if count > self.limits.maximum_segments || bytes > self.limits.maximum_text_bytes {
            let mut ids = Vec::new();
            for segment in self.ordered_segments() {
                if count - ids.len() <= self.limits.maximum_segments
                    && bytes <= self.limits.maximum_text_bytes
                {
                    break;
                }
                bytes -= segment.text.len();
                ids.push(segment.id);
            }
            evicted.extend(ids.into_iter().filter_map(|id| self.entries.remove(&id)));
        }
        if !evicted.is_empty() {
            evicted.sort_unstable_by(Self::ordered);
            for segment in &evicted {
                self.retire(SegmentVersion::from(segment));
            }
            self.revision = self.revision.wrapping_add(1);
        }
        evicted
    }

    fn ordered(lhs: &TranscriptSegment, rhs: &TranscriptSegment) -> Ordering {
        if lhs.start_time != rhs.start_time {
            return lhs
                .start_time
                .partial_cmp(&rhs.start_time)
                .unwrap_or(Ordering::Equal);
        }
        if lhs.source != rhs.source {
            return lhs.source.raw_value().cmp(rhs.source.raw_value());
        }
        if lhs.sequence != rhs.sequence {
            return lhs.sequence.cmp(&rhs.sequence);
        }
        // Hexadecimal hyphenated UUID order is identical to raw big-endian 16-byte order.
        lhs.id
            .raw_value()
            .as_bytes()
            .cmp(rhs.id.raw_value().as_bytes())
    }
}

/// Deterministic noncryptographic FNV-1a 64-bit revision fingerprint; never used as a security/content hash.
pub fn revision_fingerprint(references: &[SegmentReference]) -> u64 {
    let mut hash = RevisionHash(14_695_981_039_346_656_037);
    match references {
        [] => {}
        [reference] => hash.add(reference),
        _ => {
            let mut sorted: Vec<_> = references.iter().collect();
            sorted.sort_by_key(|reference| reference.id.raw_value());
            for reference in sorted {
                hash.add(reference);
            }
        }
    }
    hash.0
}

struct RevisionHash(u64);

impl RevisionHash {
    fn add(&mut self, reference: &SegmentReference) {
        let mut uuid_buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
        let id = reference
            .id
            .raw_value()
            .hyphenated()
            .encode_upper(&mut uuid_buf);
        write!(
            self,
            "{id}:{}:{}:{}:{};",
            reference.source.raw_value(),
            reference.stream_epoch.raw_value(),
            reference.sequence,
            reference.revision
        )
        .expect("hash formatting is infallible");
    }
}

impl Write for RevisionHash {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        for &byte in value.as_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(1_099_511_628_211);
        }
        Ok(())
    }
}
