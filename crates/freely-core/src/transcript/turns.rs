//! Group ordered transcript segments into stable turns. Preserve identity
//! through late prepends and corrections without reusing an ID after a split.

use super::{revision_fingerprint, SegmentReference};
use crate::domain::{
    AudioDiscontinuity, AudioSource, ConversationTurn, TranscriptFinality, TranscriptSegment,
    TurnId,
};
use crate::questions::IntentHeuristics;
use std::collections::{HashMap, HashSet};

pub(crate) const DEFAULT_GAP_THRESHOLD: f64 = 0.9;
pub(crate) const DEFAULT_STABILITY_DELAY: f64 = 0.3;

pub struct TurnBuilder;

impl TurnBuilder {
    /// The segments must be in the capture order returned by `TranscriptStore::segments`.
    pub fn build(
        segments: &[TranscriptSegment],
        now: f64,
        gap_threshold: f64,
        stability_delay: f64,
        gaps: &[AudioDiscontinuity],
        previous: &[ConversationTurn],
    ) -> Vec<ConversationTurn> {
        let previous_segment_count = previous.iter().map(|turn| turn.segment_ids.len()).sum();
        let mut previous_by_segment = HashMap::with_capacity(previous_segment_count);
        for turn in previous {
            for &id in &turn.segment_ids {
                previous_by_segment.insert(id, turn);
            }
        }

        let mut reused_ids = HashSet::with_capacity(previous.len());
        let mut turns = Vec::with_capacity(previous.len());
        let mut remaining = segments;
        let mut echo_candidates = segments;
        while let Some(first) = remaining.first() {
            let (length, end_time) = group_extent(remaining, gap_threshold, gaps);
            let (group, rest) = remaining.split_at(length);
            remaining = rest;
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
                let references: Vec<_> = group.iter().map(SegmentReference::from_segment).collect();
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
            let has_gap = gaps.iter().any(|gap| {
                gap.overlaps(first.source, first.stream_epoch, first.start_time, end_time)
            });

            let boundary = !remaining.is_empty() || now >= end_time + stability_delay;
            let possible_duplicate = first.source == AudioSource::LocalUser
                && text.chars().nth(23).is_some()
                && possible_echo(&mut echo_candidates, first.start_time, &text);
            turns.push(ConversationTurn {
                id: turn_id,
                source: first.source,
                segment_ids: group.iter().map(|s| s.id).collect(),
                revision,
                source_revision_fingerprint: fingerprint,
                start_time: first.start_time,
                end_time,
                text,
                is_final,
                is_stable: is_final && boundary,
                possible_cross_source_duplicate: possible_duplicate,
                has_audio_gap: has_gap,
            });
        }
        turns
    }

    pub fn build_default(segments: &[TranscriptSegment], now: f64) -> Vec<ConversationTurn> {
        Self::build(
            segments,
            now,
            DEFAULT_GAP_THRESHOLD,
            DEFAULT_STABILITY_DELAY,
            &[],
            &[],
        )
    }
}

/// The last segment by start time may be entirely inside an earlier segment.
/// Track the end of the whole group for stability, gap and time-window checks.
fn group_extent(
    segments: &[TranscriptSegment],
    gap_threshold: f64,
    gaps: &[AudioDiscontinuity],
) -> (usize, f64) {
    let first = &segments[0];
    let mut end = first.end_time;
    for (index, next) in segments.iter().enumerate().skip(1) {
        if first.source != next.source
            || first.stream_epoch != next.stream_epoch
            || next.start_time - end > gap_threshold
            || gaps
                .iter()
                .any(|gap| gap.overlaps(first.source, first.stream_epoch, end, next.start_time))
        {
            return (index, end);
        }
        end = end.max(next.end_time);
    }
    (segments.len(), end)
}

/// A possible echo annotates local speech, never suppresses it. Since turns
/// arrive in start order, expired candidates cannot match a later turn.
fn possible_echo(candidates: &mut &[TranscriptSegment], start: f64, text: &str) -> bool {
    while candidates
        .first()
        .is_some_and(|s| s.source != AudioSource::SystemAudio || s.end_time + 1.5 < start)
    {
        *candidates = &candidates[1..];
    }
    let local = IntentHeuristics::material_text(text);
    candidates
        .iter()
        .take_while(|s| s.start_time - 0.15 <= start)
        .any(|s| {
            s.source == AudioSource::SystemAudio
                && start <= s.end_time + 1.5
                && local == IntentHeuristics::material_text(&s.text)
        })
}
