use freely_core::{
    AudioSource, BoundedMetric, ContextConfiguration, ConversationEngine, MetricSnapshot,
    SegmentId, SessionEpoch, SessionId, SourceEpoch, TranscriptEvent, TranscriptFinality,
    TranscriptSegment,
};
use serde::Serialize;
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

#[cfg(target_os = "macos")]
fn resident_bytes() -> Option<u64> {
    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [u32; 2],
        system_time: [u32; 2],
        policy: i32,
        suspend_count: i32,
    }
    extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut libc::c_int,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }
    let mut info = MachTaskBasicInfo {
        virtual_size: 0,
        resident_size: 0,
        resident_size_max: 0,
        user_time: [0, 0],
        system_time: [0, 0],
        policy: 0,
        suspend_count: 0,
    };
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
    let kr = unsafe {
        task_info(
            mach_task_self(),
            20, // MACH_TASK_BASIC_INFO
            (&mut info as *mut MachTaskBasicInfo).cast::<libc::c_int>(),
            &mut count,
        )
    };
    if kr == 0 {
        Some(info.resident_size)
    } else {
        None
    }
}

#[cfg(not(target_os = "macos"))]
fn resident_bytes() -> Option<u64> {
    None
}

fn seg(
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get_arg = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let seconds = get_arg("--seconds")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(14_400.0)
        .clamp(60.0, 86_400.0);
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
    let mut stale_rejected = 0usize;
    let mut invariant_pass = true;
    let default_cfg = ContextConfiguration::default();

    let started = Instant::now();
    for index in 0..count {
        let time = (index as f64) * 2.0;
        let local = seg(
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
        let remote = seg(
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

        if let Some(question) = update.new_question {
            detected += 1;
            let at = Instant::now();
            let snapshot = engine.context(question, &default_cfg).expect("context");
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
                resident_bytes: resident_bytes(),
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

    engine.stop(SessionEpoch::new(2));
    engine.begin(SessionId::new(), SessionEpoch::new(3), false);
    for index in 0..100u64 {
        let stale = seg(
            AudioSource::SystemAudio,
            index,
            1.0,
            2.0,
            "Explain the obsolete session".to_string(),
        );
        let result = engine.apply(TranscriptEvent::Upsert(stale), epoch, 4.0);
        if result.result == freely_core::ReconciliationResult::WrongEpoch {
            stale_rejected += 1;
        }
    }
    invariant_pass = invariant_pass && detected == expected && stale_rejected == 100;

    let report = Report {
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
            "Synthetic text fixtures, not a speech-recognition accuracy corpus.".to_string(),
            "Accelerated execution does not measure real-time audio capture, model inference, thermal behavior, network latency, or native teardown.".to_string(),
            "Resident memory includes the benchmark runner and bounded full-run timing samples, but no STT assets.".to_string(),
            "Context token counts are conservative UTF-8 byte estimates, not provider usage.".to_string(),
        ],
    };

    let json = serde_json::to_string_pretty(&report).expect("encode report");
    if let Some(output) = get_arg("--output") {
        if let Some(parent) = std::path::Path::new(&output).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&output, &json).expect("write report");
    }
    println!("{json}");
    if !invariant_pass {
        std::process::exit(1);
    }
}
