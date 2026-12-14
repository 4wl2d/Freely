//! A recorder serializes admission of events from worker threads. Readers
//! retain immutable event handles while they format reports off the lock.

use crate::{
    DiagnosticEvent, DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope,
    DiagnosticValue,
};
use chrono::{DateTime, Utc};
use freely_core::BoundedMetric;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, LazyLock};
use std::time::Instant;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticTiming {
    pub name: DiagnosticName,
    pub count: u64,
    pub retained_samples: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub maximum: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticSnapshot {
    #[serde(rename = "runID")]
    pub run_id: Uuid,
    pub started_at: DateTime<Utc>,
    pub capacity: usize,
    pub total_recorded: u64,
    pub evicted: u64,
    pub suppressed_debug: u64,
    pub verbose: bool,
    pub counts: BTreeMap<String, u64>,
    pub events: Vec<DiagnosticEvent>,
    pub timings: Vec<DiagnosticTiming>,
}

#[derive(Clone, Default)]
struct RecorderState {
    events: VecDeque<Arc<DiagnosticEvent>>,
    next_id: u64,
    total: u64,
    suppressed: u64,
    verbose: bool,
    counts: BTreeMap<&'static str, u64>,
    timings: HashMap<DiagnosticName, BoundedMetric>,
}

/// Bounded in-memory recorder. Use it on control and worker threads, outside
/// real-time audio callbacks. Clearing retains the ID sequence and verbosity.
pub struct DiagnosticRecorder {
    pub run_id: Uuid,
    pub started_at: DateTime<Utc>,
    started_instant: Instant,
    /// Changes to this limit take effect on the next insertion.
    pub capacity: usize,
    state: Mutex<RecorderState>,
}

impl Default for DiagnosticRecorder {
    fn default() -> Self {
        Self::new(2_000, false)
    }
}

impl DiagnosticRecorder {
    pub fn new(capacity: usize, verbose: bool) -> Self {
        Self {
            run_id: Uuid::new_v4(),
            started_at: Utc::now(),
            started_instant: Instant::now(),
            capacity: capacity.clamp(1, 10_000),
            state: Mutex::new(RecorderState {
                verbose,
                ..Default::default()
            }),
        }
    }

    pub fn set_verbose(&self, enabled: bool) {
        self.state.lock().verbose = enabled;
    }

    pub fn is_verbose(&self) -> bool {
        self.state.lock().verbose
    }

    pub fn record(
        &self,
        name: DiagnosticName,
        level: DiagnosticLevel,
        scope: DiagnosticScope,
        fields: &[(DiagnosticField, DiagnosticValue)],
        duration: Option<f64>,
    ) -> Option<DiagnosticEvent> {
        self.append(name, level, scope, fields, duration)
            .map(Arc::unwrap_or_clone)
    }

    // The process-wide record() caller needs no owned event copy.
    fn append(
        &self,
        name: DiagnosticName,
        level: DiagnosticLevel,
        scope: DiagnosticScope,
        fields: &[(DiagnosticField, DiagnosticValue)],
        duration: Option<f64>,
    ) -> Option<Arc<DiagnosticEvent>> {
        let mut state = self.state.lock();
        // Timing samples are independent of debug event retention.
        if let Some(seconds) = duration.filter(|value| value.is_finite() && *value >= 0.0) {
            state
                .timings
                .entry(name)
                .or_insert_with(|| BoundedMetric::new(256))
                .record(seconds);
        }
        if level == DiagnosticLevel::Debug && !state.verbose {
            state.suppressed = state.suppressed.wrapping_add(1);
            return None;
        }
        state.next_id = state.next_id.wrapping_add(1);
        state.total = state.total.wrapping_add(1);
        *state.counts.entry(level.raw_value()).or_default() += 1;

        let mut safe_fields = BTreeMap::new();
        for (k, v) in fields {
            safe_fields.insert(k.raw_value().to_string(), v.as_str().to_string());
        }
        if let Some(d) = duration {
            safe_fields.insert(
                DiagnosticField::DurationSeconds.raw_value().to_string(),
                DiagnosticValue::number(d).into_string(),
            );
        }
        let event = Arc::new(DiagnosticEvent {
            id: state.next_id,
            date: Utc::now(),
            uptime: self.started_instant.elapsed().as_secs_f64(),
            level,
            name,
            scope,
            fields: safe_fields,
        });
        let capacity = self.capacity.clamp(1, 10_000);
        while state.events.len() >= capacity {
            state.events.pop_front();
        }
        state.events.push_back(Arc::clone(&event));
        Some(event)
    }

    /// Capture verbosity and the selected session at a single point in time.
    pub(crate) fn session_events(&self, session_id: Uuid) -> (bool, Vec<Arc<DiagnosticEvent>>) {
        let state = self.state.lock();
        let events = state
            .events
            .iter()
            .filter(|event| event.scope.session == Some(session_id))
            .cloned()
            .collect();
        (state.verbose, events)
    }

    pub fn snapshot(&self) -> DiagnosticSnapshot {
        let state = self.state.lock().clone();
        // Sorting timing samples and copying field maps can be expensive.
        // Both happen after releasing the recorder lock.
        let mut timings: Vec<_> = state
            .timings
            .into_iter()
            .map(|(name, metric)| {
                let snap = metric.snapshot();
                DiagnosticTiming {
                    name,
                    count: snap.count,
                    retained_samples: snap.retained_samples,
                    p50: snap.p50,
                    p95: snap.p95,
                    maximum: snap.maximum,
                }
            })
            .collect();
        timings.sort_unstable_by_key(|timing| timing.name.raw_value());
        DiagnosticSnapshot {
            run_id: self.run_id,
            started_at: self.started_at,
            capacity: self.capacity.clamp(1, 10_000),
            total_recorded: state.total,
            evicted: state.total.saturating_sub(state.events.len() as u64),
            suppressed_debug: state.suppressed,
            verbose: state.verbose,
            counts: state
                .counts
                .into_iter()
                .map(|(level, count)| (level.to_owned(), count))
                .collect(),
            events: state.events.into_iter().map(Arc::unwrap_or_clone).collect(),
            timings,
        }
    }

    pub fn clear(&self) {
        let mut state = self.state.lock();
        let fresh = RecorderState {
            next_id: state.next_id,
            verbose: state.verbose,
            ..Default::default()
        };
        let old = std::mem::replace(&mut *state, fresh);
        drop(state);
        drop(old);
    }
}

pub static FREELY_LOG: LazyLock<DiagnosticRecorder> = LazyLock::new(DiagnosticRecorder::default);

pub fn record(
    name: DiagnosticName,
    level: DiagnosticLevel,
    scope: DiagnosticScope,
    fields: &[(DiagnosticField, DiagnosticValue)],
    duration: Option<f64>,
) {
    let _ = FREELY_LOG.append(name, level, scope, fields, duration);
}
