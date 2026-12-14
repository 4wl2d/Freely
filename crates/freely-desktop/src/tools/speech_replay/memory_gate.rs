pub const SAMPLE_INTERVAL_SECONDS: u64 = 5;
pub const WARMUP_SECONDS: u64 = 30;
pub const WINDOW_SECONDS: u64 = 60;
pub const COMPARISON_OFFSET_SECONDS: u64 = 4 * 60 * 60;
pub const RUN_SECONDS: u64 = WARMUP_SECONDS + COMPARISON_OFFSET_SECONDS + WINDOW_SECONDS;
pub const LIMIT_PERCENT: u64 = 5;

const WINDOW_SAMPLES: usize = (WINDOW_SECONDS / SAMPLE_INTERVAL_SECONDS) as usize;

pub struct MemoryGate {
    windows: [Vec<u64>; 2],
    samples: u64,
    complete: bool,
    worker_pid: Option<u32>,
}

pub struct MemoryGateReport {
    pub complete: bool,
    pub start_median_rss_bytes: Option<f64>,
    pub end_median_rss_bytes: Option<f64>,
    pub growth_percent: Option<f64>,
    pub passed: bool,
}

impl MemoryGateReport {
    pub(super) fn summary(self) -> serde_json::Value {
        serde_json::json!({
            "elapsed_axis": "paced_audio_seconds",
            "metric": if cfg!(target_os = "windows") {
                "median sum of host and worker Win32 working sets"
            } else {
                "median summed host and worker RSS"
            },
            "warmup_seconds": WARMUP_SECONDS,
            "window_seconds": WINDOW_SECONDS,
            "comparison_offset_seconds": COMPARISON_OFFSET_SECONDS,
            "sample_interval_seconds": SAMPLE_INTERVAL_SECONDS,
            "limit_percent_exclusive": LIMIT_PERCENT,
            "complete_same_worker": self.complete,
            "start_median_rss_bytes": self.start_median_rss_bytes,
            "end_median_rss_bytes": self.end_median_rss_bytes,
            "growth_percent": self.growth_percent,
        })
    }
}

impl MemoryGate {
    pub fn new() -> Self {
        Self {
            windows: std::array::from_fn(|_| Vec::with_capacity(WINDOW_SAMPLES)),
            samples: 0,
            complete: true,
            worker_pid: None,
        }
    }

    pub fn record(&mut self, second: u64, host_rss: u64, worker: Option<(u32, u64)>) {
        self.complete &= second == self.samples * SAMPLE_INTERVAL_SECONDS;
        self.samples += 1;
        let Some((pid, worker_rss)) = worker else {
            self.complete = false;
            return;
        };
        self.complete &= *self.worker_pid.get_or_insert(pid) == pid;
        self.complete &= host_rss > 0 && worker_rss > 0;
        let Some(total_rss) = host_rss.checked_add(worker_rss) else {
            self.complete = false;
            return;
        };
        for (index, window) in self.windows.iter_mut().enumerate() {
            let start = WARMUP_SECONDS + index as u64 * COMPARISON_OFFSET_SECONDS;
            if (start..start + WINDOW_SECONDS).contains(&second) && window.len() < WINDOW_SAMPLES {
                window.push(total_rss);
            }
        }
    }

    pub fn finish(self) -> MemoryGateReport {
        let [start, end] = self.windows.map(twice_median);
        let complete = self.complete
            && self.samples == RUN_SECONDS / SAMPLE_INTERVAL_SECONDS
            && start.is_some()
            && end.is_some();
        let (growth_percent, within_limit) = match (start, end) {
            (Some(start), Some(end)) if start > 0 => (
                Some((end as f64 / start as f64 - 1.0) * 100.0),
                end * 100 < start * u128::from(100 + LIMIT_PERCENT),
            ),
            _ => (None, false),
        };
        MemoryGateReport {
            complete,
            start_median_rss_bytes: start.map(|value| value as f64 / 2.0),
            end_median_rss_bytes: end.map(|value| value as f64 / 2.0),
            growth_percent,
            passed: complete && within_limit,
        }
    }
}

fn twice_median(mut window: Vec<u64>) -> Option<u128> {
    if window.len() != WINDOW_SAMPLES {
        return None;
    }
    window.sort_unstable();
    let middle = WINDOW_SAMPLES / 2;
    Some(u128::from(window[middle - 1]) + u128::from(window[middle]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_window(
        end_rss: u64,
        worker: impl Fn(u64, u64) -> Option<(u32, u64)>,
    ) -> MemoryGateReport {
        let mut gate = MemoryGate::new();
        for second in (0..RUN_SECONDS).step_by(SAMPLE_INTERVAL_SECONDS as usize) {
            let total = match second {
                0..WARMUP_SECONDS => 10,
                WARMUP_SECONDS => 200,
                n if n >= WARMUP_SECONDS + COMPARISON_OFFSET_SECONDS => end_rss,
                n if n < WARMUP_SECONDS + WINDOW_SECONDS => 100,
                _ => 150,
            };
            gate.record(second, 5, worker(second, total - 5));
        }
        gate.finish()
    }

    #[test]
    fn compares_equal_windows_and_excludes_warmup() {
        let result = sample_window(104, |_, rss| Some((17, rss)));
        assert!(result.complete && result.passed);
        assert_eq!(result.start_median_rss_bytes, Some(100.0));
        assert_eq!(result.end_median_rss_bytes, Some(104.0));
        assert!((result.growth_percent.unwrap() - 4.0).abs() < f64::EPSILON * 64.0);
    }

    #[test]
    fn exact_growth_limit_fails() {
        let result = sample_window(105, |_, rss| Some((17, rss)));
        assert!(result.complete);
        assert!(!result.passed);
    }

    #[test]
    fn worker_loss_or_restart_invalidates_comparison() {
        let missing = sample_window(104, |second, rss| (second != 300).then_some((17, rss)));
        let restarted = sample_window(104, |second, rss| {
            Some((17 + u32::from(second >= 300), rss))
        });
        assert!(!missing.complete && !missing.passed);
        assert!(!restarted.complete && !restarted.passed);
    }
}
