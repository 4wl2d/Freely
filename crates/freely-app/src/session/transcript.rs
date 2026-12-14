//! Accept transcript changes from the current capture only. Retire stale
//! answers before publishing transcript changes or admitting the next question.

use super::{SessionCoordinator, SessionState, SourceMetricsSlice};
use freely_audio::monotonic_uptime_seconds;
use freely_core::{
    AudioDiscontinuity, AudioSource, ConversationUpdate, ReconciliationResult, SessionEpoch,
    SessionPhase, SourceEpoch, SourceStatus, TranscriptEvent, TranscriptFinality,
};
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Preserve only diagnostic metadata when moving the event into the engine.
enum EventTrace {
    Segment {
        name: DiagnosticName,
        id: Uuid,
        revision: u64,
        end_time: f64,
    },
    Gap(AudioDiscontinuity),
    Silent,
}

impl EventTrace {
    fn inspect(event: &TranscriptEvent) -> (AudioSource, SourceEpoch, Self) {
        match event {
            TranscriptEvent::Upsert(segment)
            | TranscriptEvent::Insert(segment)
            | TranscriptEvent::Update(segment)
            | TranscriptEvent::Finalize(segment)
            | TranscriptEvent::Revise(segment) => {
                let name = match segment.finality {
                    TranscriptFinality::Final => Some(DiagnosticName::TranscriptFinal),
                    TranscriptFinality::Partial if freely_diag::FREELY_LOG.is_verbose() => {
                        Some(DiagnosticName::TranscriptPartial)
                    }
                    TranscriptFinality::Partial => None,
                };
                let trace = name.map_or(Self::Silent, |name| Self::Segment {
                    name,
                    id: segment.id.raw_value(),
                    revision: segment.revision,
                    end_time: segment.end_time,
                });
                (segment.source, segment.stream_epoch, trace)
            }
            TranscriptEvent::Gap(gap) => (gap.source, gap.stream_epoch, Self::Gap(gap.clone())),
            TranscriptEvent::Retract {
                source,
                stream_epoch,
                ..
            } => (*source, *stream_epoch, Self::Silent),
        }
    }

    fn record(self, scope: DiagnosticScope, epoch: SourceEpoch, received_at: f64) {
        match self {
            Self::Segment {
                name,
                id,
                revision,
                end_time,
            } => freely_diag::record(
                name,
                DiagnosticLevel::Debug,
                scope,
                &[
                    (DiagnosticField::SegmentId, DiagnosticValue::id(id)),
                    (DiagnosticField::Revision, DiagnosticValue::int(revision)),
                    (
                        DiagnosticField::Epoch,
                        DiagnosticValue::int(epoch.raw_value()),
                    ),
                    (
                        DiagnosticField::CaptureClockSeconds,
                        DiagnosticValue::number(received_at),
                    ),
                    (
                        DiagnosticField::AudioEndSessionSeconds,
                        DiagnosticValue::number(end_time),
                    ),
                ],
                None,
            ),
            Self::Gap(gap) => freely_diag::record(
                DiagnosticName::AudioGap,
                DiagnosticLevel::Warning,
                scope,
                &[
                    (
                        DiagnosticField::Reason,
                        DiagnosticValue::gap_cause(gap.cause),
                    ),
                    (
                        DiagnosticField::DroppedSeconds,
                        DiagnosticValue::number(gap.dropped_duration()),
                    ),
                ],
                Some((gap.end_time - gap.start_time).max(0.0)),
            ),
            Self::Silent => {}
        }
    }
}

impl SessionCoordinator {
    pub fn receive_event(
        &self,
        event: TranscriptEvent,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
    ) {
        let mut st = self.inner.lock();
        self.receive_event_locked(&mut st, event, source, epoch, source_epoch);
    }

    pub(super) fn receive_event_locked(
        &self,
        st: &mut SessionState,
        event: TranscriptEvent,
        source: AudioSource,
        epoch: SessionEpoch,
        source_epoch: SourceEpoch,
    ) {
        if !st.accepts_source(epoch, source, source_epoch)
            || st.lifecycle.sources().get(&source) != Some(&SourceStatus::Running)
        {
            return;
        }
        let (event_source, event_epoch, trace) = EventTrace::inspect(&event);
        if event_source != source || event_epoch != source_epoch {
            return;
        }

        #[cfg(feature = "speech-benchmark")]
        let benchmark_event = self
            .benchmark_transcript_observer
            .get()
            .map(|observer| (observer, event.clone()));
        let received_at = monotonic_uptime_seconds();
        let now = (received_at - st.session_origin).max(0.0);
        let update = self.conversation.lock().apply(event, epoch, now);
        if update.result == ReconciliationResult::Accepted {
            #[cfg(feature = "speech-benchmark")]
            if let Some((observer, event)) = benchmark_event {
                observer(event, monotonic_uptime_seconds());
            }
            let scope = DiagnosticScope {
                session: st.lifecycle.session_id().map(|id| id.raw_value()),
                request: None,
                source: Some(source),
            };
            trace.record(scope, source_epoch, received_at);
        }

        if update.result == ReconciliationResult::Accepted
            || update.invalidated_context_id.is_some()
            || update.invalidated_speculative_context_id.is_some()
        {
            self.apply_conversation_update_locked(st, update, Some(now));
        }
    }

    pub(super) fn apply_conversation_update_locked(
        &self,
        st: &mut SessionState,
        update: ConversationUpdate,
        observation_time: Option<f64>,
    ) {
        if st
            .last_question
            .as_ref()
            .is_some_and(|question| update.invalidated_question_ids.contains(&question.id))
        {
            st.last_question = None;
        }
        if let Some(question) = &update.new_question {
            st.last_question = Some(question.clone());
        }

        if let Some(generator) = &st.generation {
            // A correction may invalidate both the displayed answer and a prefix.
            // Withdraw visible controls before any hidden cancellation is published.
            if let Some(context_id) = update.invalidated_context_id {
                generator.context_invalidated(context_id);
            }
            if let Some(context_id) = update.invalidated_speculative_context_id {
                generator.context_invalidated(context_id);
            }
            for id in &update.invalidated_question_ids {
                generator.question_invalidated(*id);
            }
            if let Some(now) = observation_time {
                generator.observe_transcript(&update, now);
                if let Some(question) = &update.new_question {
                    if st.preferences.ai.automatic_answers {
                        generator.request(question.clone(), false, false, false);
                    }
                }
            }
        }

        self.slices.transcript.send_if_modified(|slice| {
            if slice.segments == update.segments
                && slice.turns == update.turns
                && slice.context_limited == update.context_limited
                && slice.gaps == update.gaps
                && slice.last_question == st.last_question
            {
                return false;
            }
            slice.segments = update.segments;
            slice.turns = update.turns;
            slice.context_limited = update.context_limited;
            slice.gaps = update.gaps;
            slice.last_question = st.last_question.clone();
            true
        });
    }

    pub(super) fn start_monitoring_locked(
        self: &Arc<Self>,
        st: &mut SessionState,
        epoch: SessionEpoch,
    ) {
        let me = Arc::clone(self);
        st.monitor_task = Some(tokio::spawn(async move {
            let mut last_summary_check = 0.0;
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let mut st = me.inner.lock();
                if st.lifecycle.epoch() != epoch {
                    break;
                }
                let now = (monotonic_uptime_seconds() - st.session_origin).max(0.0);
                me.publish_metrics(&mut st, now);
                if !matches!(
                    st.lifecycle.phase(),
                    SessionPhase::Running | SessionPhase::Recovering
                ) {
                    continue;
                }
                let update = me.conversation.lock().tick(now, Some(epoch));
                me.apply_conversation_update_locked(&mut st, update, Some(now));
                if now - last_summary_check >= 1.0 {
                    last_summary_check = now;
                    me.refresh_summary(&st, now);
                }
            }
        }));
    }

    fn publish_metrics(&self, st: &mut SessionState, now: f64) {
        let mut metrics = HashMap::new();
        for (&source, capture) in &mut st.sources {
            if st.lifecycle.sources().get(&source) != Some(&SourceStatus::Running) {
                continue;
            }
            if let Some(active) = &mut capture.active {
                let snapshot = active.pipeline.snapshot();
                active
                    .meter
                    .observe(now, snapshot.received_frames, snapshot.peak);
                metrics.insert(source, snapshot);
            }
        }
        if !metrics.is_empty() || !self.slices.source_metrics.borrow().metrics.is_empty() {
            self.slices
                .source_metrics
                .send_replace(SourceMetricsSlice { metrics });
        }

        let input_levels = st.input_levels();
        self.slices.session_status.send_if_modified(|status| {
            if status.elapsed_seconds as u64 == now as u64 && status.input_levels == input_levels {
                return false;
            }
            status.elapsed_seconds = now;
            status.input_levels = input_levels;
            true
        });
    }

    fn refresh_summary(&self, st: &SessionState, now: f64) {
        if let Some(generator) = &st.generation {
            generator.compact_if_needed(now);
        }
        let summary_coverage = self
            .conversation
            .lock()
            .rolling_summary()
            .map(|summary| {
                let mut coverage = summary
                    .covered_sequence_range
                    .as_ref()
                    .map(|range| format!("Sequences {}–{}", range.start(), range.end()))
                    .unwrap_or_else(|| "Incomplete".to_string());
                if summary.is_extractive_fallback {
                    coverage.push_str(" · extractive fallback");
                }
                coverage
            })
            .unwrap_or_else(|| "None".to_string());
        self.slices.transcript.send_if_modified(|slice| {
            if slice.summary_coverage == summary_coverage {
                return false;
            }
            slice.summary_coverage = summary_coverage;
            true
        });
    }
}
