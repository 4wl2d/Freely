use freely_stt::tdt::{MAX_MODEL_SAMPLES, SAMPLE_RATE};
use freely_stt::SpeechDecodeIntent;
use serde::Serialize;
use std::time::Duration;

const MAX_SAMPLED_REQUESTS: usize = 4096;
// Inclusive upper bounds at 1, 3, 6, 10 and 15 seconds of PCM.
const UPPER_SAMPLES: [usize; 5] = [
    SAMPLE_RATE,
    3 * SAMPLE_RATE,
    6 * SAMPLE_RATE,
    10 * SAMPLE_RATE,
    MAX_MODEL_SAMPLES,
];

#[derive(Default)]
pub(super) struct DecodeTimingObserver {
    buckets: [[TimingSamples; UPPER_SAMPLES.len()]; 2],
    sampled_requests: usize,
    omitted_requests: usize,
}

#[derive(Default)]
struct TimingSamples {
    attempted: usize,
    succeeded: usize,
    invalid_native_times: usize,
    request_wall_ms: Vec<f64>,
    successful_request_wall_ms: Vec<f64>,
    native_decode_ms: Vec<f64>,
}

#[derive(Serialize)]
pub struct OrtDecodeTiming {
    sample_rate: usize,
    queue_before_request_measured: bool,
    request_sample_cap: usize,
    sampled_requests: usize,
    omitted_requests: usize,
    buckets: Vec<TimingBucket>,
}

#[derive(Serialize)]
struct TimingBucket {
    intent: &'static str,
    min_samples_inclusive: usize,
    max_samples_inclusive: usize,
    attempted: usize,
    succeeded: usize,
    failed_or_cancelled: usize,
    invalid_native_times: usize,
    // Wall includes the pipe transaction and worker processing after admission.
    request_wall_ms: Quantiles,
    successful_request_wall_ms: Quantiles,
    // Worker-measured TDT wall time, including any recovery, for successful replies only.
    native_decode_ms: Quantiles,
}

#[derive(Serialize)]
struct Quantiles {
    count: usize,
    p50: Option<f64>,
    p95: Option<f64>,
}

impl Quantiles {
    fn from_samples(mut samples: Vec<f64>) -> Self {
        samples.sort_unstable_by(f64::total_cmp);
        let percentile = |percent: usize| {
            (samples.len() * percent)
                .div_ceil(100)
                .checked_sub(1)
                .map(|index| samples[index])
        };
        Self {
            count: samples.len(),
            p50: percentile(50),
            p95: percentile(95),
        }
    }
}

impl DecodeTimingObserver {
    pub(super) fn record(
        &mut self,
        intent: SpeechDecodeIntent,
        samples: usize,
        request_wall: Duration,
        native_ms: Option<f64>,
    ) {
        let family = match intent {
            SpeechDecodeIntent::Partial => 0,
            SpeechDecodeIntent::Final => 1,
        };
        let index = UPPER_SAMPLES
            .iter()
            .position(|upper| samples <= *upper)
            .expect("validated ORT window fits the timing buckets");
        let bucket = &mut self.buckets[family][index];
        let valid_native = native_ms.filter(|ms| ms.is_finite() && *ms >= 0.0);
        bucket.attempted += 1;
        bucket.succeeded += usize::from(native_ms.is_some());
        bucket.invalid_native_times += usize::from(native_ms.is_some() && valid_native.is_none());
        if self.sampled_requests == MAX_SAMPLED_REQUESTS {
            self.omitted_requests += 1;
            return;
        }
        self.sampled_requests += 1;
        let wall_ms = request_wall.as_secs_f64() * 1_000.0;
        bucket.request_wall_ms.push(wall_ms);
        if native_ms.is_some() {
            bucket.successful_request_wall_ms.push(wall_ms);
        }
        if let Some(valid_native) = valid_native {
            bucket.native_decode_ms.push(valid_native);
        }
    }

    pub(super) fn finish(self) -> OrtDecodeTiming {
        let buckets = ["partial", "final"]
            .into_iter()
            .zip(self.buckets)
            .flat_map(|(intent, family)| {
                family
                    .into_iter()
                    .enumerate()
                    .map(move |(index, samples)| TimingBucket {
                        intent,
                        min_samples_inclusive: index
                            .checked_sub(1)
                            .map_or(1, |i| UPPER_SAMPLES[i] + 1),
                        max_samples_inclusive: UPPER_SAMPLES[index],
                        attempted: samples.attempted,
                        succeeded: samples.succeeded,
                        failed_or_cancelled: samples.attempted - samples.succeeded,
                        invalid_native_times: samples.invalid_native_times,
                        request_wall_ms: Quantiles::from_samples(samples.request_wall_ms),
                        successful_request_wall_ms: Quantiles::from_samples(
                            samples.successful_request_wall_ms,
                        ),
                        native_decode_ms: Quantiles::from_samples(samples.native_decode_ms),
                    })
            })
            .collect();
        OrtDecodeTiming {
            sample_rate: SAMPLE_RATE,
            queue_before_request_measured: false,
            request_sample_cap: MAX_SAMPLED_REQUESTS,
            sampled_requests: self.sampled_requests,
            omitted_requests: self.omitted_requests,
            buckets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bins_requests_by_original_intent_and_pcm_width_with_separate_native_times() {
        let mut observer = DecodeTimingObserver::default();
        observer.record(
            SpeechDecodeIntent::Partial,
            16_000,
            Duration::from_millis(50),
            Some(20.0),
        );
        observer.record(
            SpeechDecodeIntent::Partial,
            16_000,
            Duration::from_millis(100),
            Some(30.0),
        );
        observer.record(
            SpeechDecodeIntent::Partial,
            16_000,
            Duration::from_secs(8),
            None,
        );
        observer.record(
            SpeechDecodeIntent::Final,
            16_001,
            Duration::from_millis(50),
            Some(f64::NAN),
        );
        let result = observer.finish();
        let partial = &result.buckets[0];
        assert_eq!(
            (
                partial.attempted,
                partial.succeeded,
                partial.failed_or_cancelled
            ),
            (3, 2, 1)
        );
        assert_eq!(partial.request_wall_ms.count, 3);
        assert_eq!(partial.request_wall_ms.p95, Some(8_000.0));
        assert_eq!(partial.successful_request_wall_ms.p95, Some(100.0));
        assert_eq!(partial.native_decode_ms.p50, Some(20.0));
        assert_eq!(partial.native_decode_ms.p95, Some(30.0));
        let final_ = &result.buckets[6];
        assert_eq!(final_.min_samples_inclusive, 16_001);
        assert_eq!(
            (
                final_.attempted,
                final_.succeeded,
                final_.invalid_native_times
            ),
            (1, 1, 1)
        );
        assert_eq!(final_.native_decode_ms.p95, None);
    }

    #[test]
    fn limits_retained_samples_but_accounts_for_every_attempt() {
        let mut observer = DecodeTimingObserver::default();
        for _ in 0..MAX_SAMPLED_REQUESTS + 2 {
            observer.record(
                SpeechDecodeIntent::Final,
                MAX_MODEL_SAMPLES,
                Duration::ZERO,
                Some(0.0),
            );
        }
        let result = observer.finish();
        assert_eq!(result.sampled_requests, MAX_SAMPLED_REQUESTS);
        assert_eq!(result.omitted_requests, 2);
        assert_eq!(result.buckets[9].attempted, MAX_SAMPLED_REQUESTS + 2);
        assert_eq!(
            result.buckets[9].native_decode_ms.count,
            MAX_SAMPLED_REQUESTS
        );
    }
}
