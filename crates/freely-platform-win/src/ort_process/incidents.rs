use serde::Serialize;
use std::collections::VecDeque;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkerPhase {
    Startup,
    Availability,
    Decode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkerReason {
    Unavailable,
    PipeDisconnected,
    Deadline,
    InvalidReply,
    WorkerReportedFailure,
    OtherTransport,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct WorkerIncident {
    phase: WorkerPhase,
    reason: WorkerReason,
    pid: u32,
    milliseconds_since_observation_started: u64,
    exit_code: Option<i32>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct OrtWorkerIncidents {
    count: u64,
    recent: VecDeque<WorkerIncident>,
}

pub(super) struct IncidentObserver {
    started: Instant,
    incidents: OrtWorkerIncidents,
}

impl IncidentObserver {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            incidents: OrtWorkerIncidents::default(),
        }
    }

    pub(super) fn record(
        &mut self,
        phase: WorkerPhase,
        reason: WorkerReason,
        pid: u32,
        exit_code: Option<i32>,
    ) {
        const CAPACITY: usize = 4;
        self.incidents.count = self.incidents.count.saturating_add(1);
        if self.incidents.recent.len() == CAPACITY {
            self.incidents.recent.pop_front();
        }
        self.incidents.recent.push_back(WorkerIncident {
            phase,
            reason,
            pid,
            milliseconds_since_observation_started: self.started.elapsed().as_millis() as u64,
            exit_code,
        });
    }

    pub(super) fn snapshot(&self) -> OrtWorkerIncidents {
        self.incidents.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incident_history_retains_only_the_latest_four_typed_observations() {
        let mut observer = IncidentObserver::new();
        for (index, (phase, reason)) in [
            (WorkerPhase::Startup, WorkerReason::OtherTransport),
            (WorkerPhase::Startup, WorkerReason::PipeDisconnected),
            (WorkerPhase::Availability, WorkerReason::Unavailable),
            (WorkerPhase::Decode, WorkerReason::Deadline),
            (WorkerPhase::Decode, WorkerReason::InvalidReply),
            (WorkerPhase::Decode, WorkerReason::WorkerReportedFailure),
        ]
        .into_iter()
        .enumerate()
        {
            observer.record(phase, reason, (index + 1) as u32, Some(10));
        }
        let receipt = serde_json::to_value(observer.snapshot()).unwrap();
        assert_eq!(receipt["count"], 6);
        let recent = receipt["recent"].as_array().unwrap();
        assert_eq!(recent.len(), 4);
        assert_eq!(recent[0]["pid"], 3);
        assert_eq!(recent[0]["phase"], "availability");
        assert_eq!(recent[0]["reason"], "unavailable");
        assert_eq!(recent[1]["reason"], "deadline");
        assert_eq!(recent[2]["reason"], "invalid_reply");
        assert_eq!(recent[3]["reason"], "worker_reported_failure");
        assert_eq!(recent[3]["exit_code"], 10);
        assert!(recent[3]["milliseconds_since_observation_started"].is_u64());
    }
}
