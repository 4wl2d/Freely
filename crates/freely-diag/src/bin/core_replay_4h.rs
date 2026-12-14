//! Accelerated synthetic transcript replay. The replay clock advances two
//! seconds per pair of final segments. Wall time measures only the work done.

use freely_core::{
    AudioSource, BoundedMetric, ContextConfiguration, ConversationEngine, MetricSnapshot,
    SegmentId, SessionEpoch, SessionId, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use freely_diag::resident_memory_bytes;
use serde::Serialize;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Timing {
    measured_operations: u64,
    retained_samples: usize,
    p50_milliseconds: Option<f64>,
    p95_milliseconds: Option<f64>,
    maximum_milliseconds: Option<f64>,
}

impl From<MetricSnapshot> for Timing {
    fn from(v: MetricSnapshot) -> Self {
        Self {
            measured_operations: v.count,
            retained_samples: v.retained_samples,
            p50_milliseconds: v.p50,
            p95_milliseconds: v.p95,
            maximum_milliseconds: v.maximum,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GrowthSample {
    replay_seconds: f64,
    resident_bytes: Option<u64>,
    retained_segments: usize,
    retained_transcript_bytes: usize,
    retained_questions: usize,
    retained_summary_bytes: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    schema_version: u32,
    fixture_version: String,
    evidence_type: String,
    os: String,
    cpu_count: usize,
    replay_seconds: f64,
    actual_elapsed_seconds: f64,
    events_processed: usize,
    automatic_questions_detected: usize,
    expected_automatic_questions: usize,
    maximum_retained_segments: usize,
    maximum_retained_transcript_bytes: usize,
    maximum_retained_questions: usize,
    maximum_estimated_context_tokens: usize,
    stale_callbacks_rejected: usize,
    core_apply: Timing,
    stable_tick: Timing,
    context_build: Timing,
    growth: Vec<GrowthSample>,
    passed_invariants: bool,
    limitations: Vec<String>,
}

const USAGE: &str = "Usage: core_replay_4h [--seconds 60..86400] [--output PATH]";
const DEFAULT_SECONDS: f64 = 14_400.0;
const STALE_CALLBACKS: usize = 100;

#[derive(Debug)]
struct Options {
    seconds: f64,
    output: Option<PathBuf>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, &'static str> {
        let mut args = args.into_iter();
        let mut seconds = None;
        let mut output = None;
        while let Some(flag) = args.next() {
            match flag.to_str() {
                Some("--seconds") if seconds.is_none() => {
                    let value = args.next().ok_or("--seconds needs a value")?;
                    let value = value
                        .to_str()
                        .and_then(|value| value.parse::<f64>().ok())
                        .filter(|value| (60.0..=86_400.0).contains(value))
                        .ok_or("--seconds must be a finite number from 60 to 86400")?;
                    seconds = Some(value);
                }
                Some("--output") if output.is_none() => {
                    let path = args
                        .next()
                        .filter(|path| {
                            !path.is_empty() && !path.to_string_lossy().starts_with("--")
                        })
                        .ok_or("--output needs a file path")?;
                    output = Some(PathBuf::from(path));
                }
                _ => return Err("unknown or repeated argument"),
            }
        }
        Ok(Self {
            seconds: seconds.unwrap_or(DEFAULT_SECONDS),
            output,
        })
    }
}

fn segment(
    source: AudioSource,
    sequence: u64,
    start_time: f64,
    end_time: f64,
    text: String,
) -> TranscriptSegment {
    TranscriptSegment {
        id: SegmentId::new(),
        source,
        stream_epoch: SourceEpoch::default(),
        sequence,
        start_time,
        end_time,
        text,
        confidence: None,
        finality: TranscriptFinality::Final,
        revision: 1,
    }
}

fn replay(seconds: f64) -> Result<Report, freely_core::AppError> {
    let count = (seconds / 2.0) as usize;

    let mut engine = ConversationEngine::default();
    let epoch = SessionEpoch::new(1);
    engine.begin(SessionId::new(), epoch, false);

    let mut apply = BoundedMetric::new(count * 2);
    let mut tick = BoundedMetric::new(count);
    let mut context = BoundedMetric::new(count);
    let mut samples = Vec::new();

    let mut detected = 0usize;
    let mut expected = 0usize;
    let mut max_segments = 0usize;
    let mut max_bytes = 0usize;
    let mut max_questions = 0usize;
    let mut max_tokens = 0usize;
    let mut invariant_pass = true;
    let default_cfg = ContextConfiguration::default();

    let started = Instant::now();
    for index in 0..count {
        let time = (index as f64) * 2.0;
        let local = segment(
            AudioSource::LocalUser,
            (index + 1) as u64,
            time,
            time + 0.6,
            format!(
                "Our worker persists the tenant {} request before acknowledging delivery.",
                index % 17
            ),
        );
        let at = Instant::now();
        let local_update = engine.apply(TranscriptEvent::Upsert(local), epoch, time + 0.9);
        apply.record(at.elapsed().as_secs_f64() * 1_000.0);
        invariant_pass = invariant_pass && local_update.new_question.is_none();

        let is_question = index % 30 == 0;
        if is_question {
            expected += 1;
        }
        let remote = segment(
            AudioSource::SystemAudio,
            (index + 1) as u64,
            time + 0.7,
            time + 1.3,
            if is_question {
                format!(
                    "How would you preserve ordering after worker {} restarts?",
                    index % 11
                )
            } else {
                format!(
                    "The remote service reported retry attempt {} for an unavailable partition.",
                    index % 4
                )
            },
        );
        let at = Instant::now();
        let update = engine.apply(TranscriptEvent::Upsert(remote), epoch, time + 1.7);
        apply.record(at.elapsed().as_secs_f64() * 1_000.0);

        // A spurious question must not compensate for a missed one elsewhere.
        invariant_pass &= update.new_question.is_some() == is_question;
        if let Some(question) = update.new_question {
            detected += 1;
            let at = Instant::now();
            let snapshot = engine.context(question, &default_cfg)?;
            context.record(at.elapsed().as_secs_f64() * 1_000.0);
            max_tokens = max_tokens.max(snapshot.estimated_tokens);
            invariant_pass = invariant_pass && snapshot.estimated_tokens <= 16_000;
        }

        let at = Instant::now();
        let idle = engine.tick(time + 1.8, Some(epoch));
        tick.record(at.elapsed().as_secs_f64() * 1_000.0);
        invariant_pass = invariant_pass && idle.new_question.is_none();

        let retained_bytes: usize = update.segments.iter().map(|s| s.text.len()).sum();
        let questions = engine.recent_questions().len();
        max_segments = max_segments.max(update.segments.len());
        max_bytes = max_bytes.max(retained_bytes);
        max_questions = max_questions.max(questions);
        invariant_pass = invariant_pass
            && update.segments.len() <= 2_000
            && retained_bytes <= 2 * 1_024 * 1_024
            && questions <= 20;

        if index % 300 == 0 || index == count - 1 {
            samples.push(GrowthSample {
                replay_seconds: time + 2.0,
                resident_bytes: resident_memory_bytes(),
                retained_segments: update.segments.len(),
                retained_transcript_bytes: retained_bytes,
                retained_questions: questions,
                retained_summary_bytes: engine
                    .rolling_summary()
                    .map(|s| s.facts.len())
                    .unwrap_or(0),
            });
        }
    }

    let stale_rejected = check_session_restart(&mut engine, epoch);
    invariant_pass &= detected == expected && stale_rejected == STALE_CALLBACKS;

    Ok(Report {
        schema_version: 1,
        fixture_version: "two-source-domain-v1".to_string(),
        evidence_type: "accelerated-domain-replay-rust".to_string(),
        os: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        cpu_count: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        replay_seconds: (count * 2) as f64,
        actual_elapsed_seconds: started.elapsed().as_secs_f64(),
        events_processed: count * 2,
        automatic_questions_detected: detected,
        expected_automatic_questions: expected,
        maximum_retained_segments: max_segments,
        maximum_retained_transcript_bytes: max_bytes,
        maximum_retained_questions: max_questions,
        maximum_estimated_context_tokens: max_tokens,
        stale_callbacks_rejected: stale_rejected,
        core_apply: apply.snapshot().into(),
        stable_tick: tick.snapshot().into(),
        context_build: context.snapshot().into(),
        growth: samples,
        passed_invariants: invariant_pass,
        limitations: vec![
            "Synthetic text fixtures measure domain behavior only.".to_string(),
            "Accelerated execution does not measure real-time audio capture, model inference, thermal behavior, network latency, or native teardown.".to_string(),
            "Resident memory includes the benchmark runner and bounded full-run timing samples, but no STT assets.".to_string(),
            "Context token counts are conservative UTF-8 byte estimates.".to_string(),
        ],
    })
}

fn check_session_restart(engine: &mut ConversationEngine, previous: SessionEpoch) -> usize {
    let mut stale_rejected = 0;
    engine.stop(SessionEpoch::new(2));
    engine.begin(SessionId::new(), SessionEpoch::new(3), false);
    for index in 0..STALE_CALLBACKS as u64 {
        let stale = segment(
            AudioSource::SystemAudio,
            index,
            1.0,
            2.0,
            "Explain the obsolete session".to_string(),
        );
        let result = engine.apply(TranscriptEvent::Upsert(stale), previous, 4.0);
        if result.result == freely_core::ReconciliationResult::WrongEpoch {
            stale_rejected += 1;
        }
    }
    stale_rejected
}

fn run(options: Options) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let report = replay(options.seconds)?;
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(output) = options.output {
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(output, &json)?;
    }
    println!("{json}");
    Ok(if report.passed_invariants {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|flag| flag == "--help" || flag == "-h")
    {
        println!("{USAGE}\nReplays synthetic transcript pairs in two-second steps. The default is 14,400 simulated seconds.");
        return ExitCode::SUCCESS;
    }
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    run(options).unwrap_or_else(|error| {
        eprintln!("Replay failed: {error}");
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_inputs_cannot_create_successful_empty_or_unintended_replays() {
        for args in [
            &["--seconds", "NaN"][..],
            &["--seconds", "inf"],
            &["--seconds", "0"],
            &["--seconds", "86401"],
            &["--seconds", "x"],
            &["--seconds"],
            &["--output"],
            &["--output", "--seconds"],
            &["--seconds", "60", "--seconds", "60"],
            &["--unknown"],
        ] {
            assert!(
                Options::parse(args.iter().map(OsString::from)).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn valid_options_run_the_requested_fixture_and_check_session_fencing() {
        assert_eq!(Options::parse([]).unwrap().seconds, 14_400.0);
        let options =
            Options::parse(["--output", "replay.json", "--seconds", "60"].map(OsString::from))
                .unwrap();
        assert_eq!(options.output, Some(PathBuf::from("replay.json")));
        let report = replay(options.seconds).unwrap();
        assert!(report.passed_invariants);
        assert_eq!(report.events_processed, 60);
        assert_eq!(report.replay_seconds, 60.0);
        assert_eq!(report.automatic_questions_detected, 1);
        assert_eq!(report.stale_callbacks_rejected, 100);
    }
}
