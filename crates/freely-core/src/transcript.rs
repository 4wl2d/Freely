use crate::domain::{
    AudioDiscontinuity, AudioSource, ConversationTurn, SegmentId, SourceEpoch, TranscriptEvent,
    TranscriptFinality, TranscriptSegment, TurnId,
};
use crate::questions::IntentHeuristics;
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
}

#[derive(Debug, Clone)]
struct Tombstone {
    revision: u64,
    source: AudioSource,
    epoch: SourceEpoch,
    sequence: Option<u64>,
}

/// A value store owned by ConversationEngine. No callback-arrival order is exposed as transcript order.
#[derive(Debug, Clone)]
pub struct TranscriptStore {
    pub limits: TranscriptLimits,
    revision: u64,
    context_limited: bool,
    gaps: Vec<AudioDiscontinuity>,
    entries: HashMap<SegmentId, TranscriptSegment>,
    tombstones: HashMap<SegmentId, Tombstone>,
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

    pub fn set_source_epoch(&mut self, epoch: SourceEpoch, source: AudioSource) {
        let current = self.source_epochs.get(&source).copied().unwrap_or_default();
        if epoch.raw_value() <= current.raw_value() {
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
        match event {
            TranscriptEvent::Upsert(segment)
            | TranscriptEvent::Insert(segment)
            | TranscriptEvent::Update(segment)
            | TranscriptEvent::Finalize(segment)
            | TranscriptEvent::Revise(segment) => {
                let current_epoch = self
                    .source_epochs
                    .get(&segment.source)
                    .copied()
                    .unwrap_or_default();
                if current_epoch != segment.stream_epoch {
                    return ReconciliationResult::WrongEpoch;
                }
                let confidence_ok = segment
                    .confidence
                    .is_none_or(|c| c.is_finite() && (0.0..=1.0).contains(&c));
                if !segment.start_time.is_finite()
                    || !segment.end_time.is_finite()
                    || segment.start_time < 0.0
                    || segment.end_time < segment.start_time
                    || segment.text.len() > self.limits.maximum_text_bytes
                    || !confidence_ok
                {
                    return ReconciliationResult::InvalidSegment;
                }
                if let Some(old) = self.entries.get(&segment.id) {
                    if old.source != segment.source
                        || old.stream_epoch != segment.stream_epoch
                        || old.sequence != segment.sequence
                    {
                        return ReconciliationResult::InvalidSegment;
                    }
                    if *old == segment {
                        return ReconciliationResult::Duplicate;
                    }
                    if segment.revision <= old.revision {
                        return ReconciliationResult::StaleRevision;
                    }
                    if old.finality == TranscriptFinality::Final
                        && segment.finality != TranscriptFinality::Final
                    {
                        return ReconciliationResult::StaleRevision;
                    }
                } else {
                    if let Some(tombstone) = self.tombstones.get(&segment.id) {
                        if tombstone.source != segment.source
                            || tombstone.epoch != segment.stream_epoch
                        {
                            return ReconciliationResult::InvalidSegment;
                        }
                        if segment.revision <= tombstone.revision {
                            return ReconciliationResult::StaleRevision;
                        }
                    }
                    if let Some(&floor) = self.retired_sequence.get(&segment.source) {
                        if segment.sequence <= floor {
                            return ReconciliationResult::RetiredSegment;
                        }
                    }
                    if segment.end_time < self.newest_time - self.limits.maximum_age {
                        return ReconciliationResult::RetiredSegment;
                    }
                }
                if segment.end_time > self.newest_time {
                    self.newest_time = segment.end_time;
                }
                self.entries.insert(segment.id, segment);
            }
            TranscriptEvent::Retract {
                id,
                source,
                stream_epoch: epoch,
                revision: value,
                sequence: supplied_sequence,
            } => {
                let current_epoch = self.source_epochs.get(&source).copied().unwrap_or_default();
                if current_epoch != epoch {
                    return ReconciliationResult::WrongEpoch;
                }
                if let Some(old) = self.entries.get(&id) {
                    if old.source != source || old.stream_epoch != epoch {
                        return ReconciliationResult::InvalidSegment;
                    }
                    if value <= old.revision {
                        return ReconciliationResult::StaleRevision;
                    }
                    if let Some(sup) = supplied_sequence {
                        if sup != old.sequence {
                            return ReconciliationResult::InvalidSegment;
                        }
                    }
                } else if let Some(old) = self.tombstones.get(&id) {
                    if old.source != source || old.epoch != epoch {
                        return ReconciliationResult::InvalidSegment;
                    }
                    if value <= old.revision {
                        return ReconciliationResult::StaleRevision;
                    }
                }
                let sequence = self
                    .entries
                    .get(&id)
                    .map(|s| s.sequence)
                    .or(supplied_sequence)
                    .or_else(|| self.tombstones.get(&id).and_then(|t| t.sequence));
                if sequence.is_none() {
                    return ReconciliationResult::InvalidSegment;
                }
                self.entries.remove(&id);
                if !self.tombstones.contains_key(&id) {
                    self.tombstone_order.push_back(id);
                }
                self.tombstones.insert(
                    id,
                    Tombstone {
                        revision: value,
                        source,
                        epoch,
                        sequence,
                    },
                );
                while self.tombstone_order.len() > self.limits.maximum_segments {
                    if let Some(retired_id) = self.tombstone_order.pop_front() {
                        if let Some(retired) = self.tombstones.remove(&retired_id) {
                            let cur = self
                                .source_epochs
                                .get(&retired.source)
                                .copied()
                                .unwrap_or_default();
                            if cur == retired.epoch {
                                if let Some(seq) = retired.sequence {
                                    let entry =
                                        self.retired_sequence.entry(retired.source).or_insert(0);
                                    *entry = (*entry).max(seq);
                                }
                            }
                        }
                        self.context_limited = true;
                    }
                }
            }
            TranscriptEvent::Gap(gap) => {
                let current_epoch = self
                    .source_epochs
                    .get(&gap.source)
                    .copied()
                    .unwrap_or_default();
                if current_epoch != gap.stream_epoch {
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
                    self.gaps.drain(0..drop_n);
                }
            }
        }
        self.revision = self.revision.wrapping_add(1);
        ReconciliationResult::Accepted
    }

    pub fn enforce_limits(&mut self) -> Vec<TranscriptSegment> {
        let ordered = self.ordered_segments();
        let mut bytes = self.text_bytes();
        let mut evicted_ids = Vec::new();
        for (index, segment) in ordered.iter().enumerate() {
            if ordered.len() - index > self.limits.maximum_segments
                || bytes > self.limits.maximum_text_bytes
                || segment.end_time < self.newest_time - self.limits.maximum_age
            {
                bytes -= segment.text.len();
                evicted_ids.push(segment.id);
            } else {
                break;
            }
        }
        let mut evicted = Vec::with_capacity(evicted_ids.len());
        for id in evicted_ids {
            let segment = self.entries.remove(&id).expect("evicted segment in store");
            let current_epoch = self
                .source_epochs
                .get(&segment.source)
                .copied()
                .unwrap_or_default();
            if current_epoch == segment.stream_epoch {
                let entry = self.retired_sequence.entry(segment.source).or_insert(0);
                *entry = (*entry).max(segment.sequence);
            }
            evicted.push(segment);
        }
        if !evicted.is_empty() {
            self.context_limited = true;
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

pub struct TurnBuilder;

impl TurnBuilder {
    pub fn build(
        segments: &[TranscriptSegment],
        now: f64,
        gap_threshold: f64,
        stability_delay: f64,
        gaps: &[AudioDiscontinuity],
        previous: &[ConversationTurn],
    ) -> Vec<ConversationTurn> {
        if segments.is_empty() {
            return Vec::new();
        }
        let mut groups = Vec::new();
        let mut start = 0;
        for (index, adjacent) in segments.windows(2).enumerate() {
            let last = &adjacent[0];
            let next = &adjacent[1];
            let connected = last.source == next.source
                && last.stream_epoch == next.stream_epoch
                && next.start_time - last.end_time <= gap_threshold
                && !gaps.iter().any(|gap| {
                    gap.source == next.source
                        && gap.stream_epoch == next.stream_epoch
                        && gap.start_time < next.start_time
                        && gap.end_time > last.end_time
                });
            if !connected {
                groups.push(&segments[start..=index]);
                start = index + 1;
            }
        }
        groups.push(&segments[start..]);

        let previous_segment_count = previous.iter().map(|turn| turn.segment_ids.len()).sum();
        let mut previous_by_segment = HashMap::with_capacity(previous_segment_count);
        for turn in previous {
            for &id in &turn.segment_ids {
                previous_by_segment.insert(id, turn);
            }
        }

        let mut reused_ids = HashSet::with_capacity(groups.len());
        let group_count = groups.len();
        groups
            .into_iter()
            .enumerate()
            .map(|(index, group)| {
                let first = &group[0];
                let last = &group[group.len() - 1];
                let prior = group
                    .iter()
                    .filter_map(|seg| previous_by_segment.get(&seg.id).copied())
                    .find(|t| !reused_ids.contains(&t.id));
                let candidate_id = prior
                    .map(|t| t.id)
                    .unwrap_or_else(|| TurnId::from_uuid(first.id.raw_value()));
                let turn_id = if reused_ids.contains(&candidate_id) {
                    TurnId::new()
                } else {
                    candidate_id
                };
                reused_ids.insert(turn_id);

                let fingerprint = if group.len() == 1 {
                    revision_fingerprint(&[SegmentReference::from_segment(first)])
                } else {
                    let references: Vec<_> =
                        group.iter().map(SegmentReference::from_segment).collect();
                    revision_fingerprint(&references)
                };
                let revision = match prior {
                    Some(p) if p.source_revision_fingerprint == fingerprint => p.revision,
                    Some(p) => p.revision + 1,
                    None => 1,
                };
                let text = if group.len() == 1 {
                    first.text.clone()
                } else {
                    group
                        .iter()
                        .map(|s| s.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let is_final = group
                    .iter()
                    .all(|s| s.finality == TranscriptFinality::Final);
                let has_gap = gaps.iter().any(|g| {
                    g.source == first.source
                        && g.stream_epoch == first.stream_epoch
                        && g.start_time < last.end_time
                        && g.end_time > first.start_time
                });
                let boundary = index + 1 < group_count || now - last.end_time >= stability_delay;
                let long_enough = text.chars().count() >= 24;
                let local_material = if first.source == AudioSource::LocalUser && long_enough {
                    Some(IntentHeuristics::material_text(&text))
                } else {
                    None
                };
                let possible_duplicate = local_material.as_ref().is_some_and(|lm| {
                    let upper_idx =
                        segments.partition_point(|s| s.start_time <= first.start_time + 0.15);
                    segments[..upper_idx].iter().rev().any(|other| {
                        other.source == AudioSource::SystemAudio
                            && first.start_time >= other.start_time - 0.15
                            && first.start_time <= other.end_time + 1.5
                            && *lm == IntentHeuristics::material_text(&other.text)
                    })
                });
                ConversationTurn {
                    id: turn_id,
                    source: first.source,
                    segment_ids: group.iter().map(|s| s.id).collect(),
                    revision,
                    source_revision_fingerprint: fingerprint,
                    start_time: first.start_time,
                    end_time: last.end_time,
                    text,
                    is_final,
                    is_stable: is_final && boundary,
                    possible_cross_source_duplicate: possible_duplicate,
                    has_audio_gap: has_gap,
                }
            })
            .collect()
    }

    pub fn build_default(segments: &[TranscriptSegment], now: f64) -> Vec<ConversationTurn> {
        Self::build(segments, now, 0.9, 0.3, &[], &[])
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
