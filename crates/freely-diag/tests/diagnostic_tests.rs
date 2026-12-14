use freely_diag::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use uuid::Uuid;

#[test]
fn answer_timing_names_distinguish_provider_and_publication() {
    let stages = [
        (
            DiagnosticName::GenerationProviderRequestAdmitted,
            "llm.provider_request_admitted",
        ),
        (
            DiagnosticName::GenerationProviderFirstText,
            "llm.provider_first_text",
        ),
        (
            DiagnosticName::GenerationFirstText,
            "llm.first_text_published",
        ),
    ];
    for (event, wire_name) in stages {
        assert_eq!(event.raw_value(), wire_name);
        let encoded = serde_json::json!(wire_name);
        assert_eq!(serde_json::to_value(event).unwrap(), encoded);
        assert_eq!(
            serde_json::from_value::<DiagnosticName>(encoded).unwrap(),
            event
        );
    }
    assert_eq!(
        serde_json::from_str::<DiagnosticName>(r#""llm.first_visible_text""#).unwrap(),
        DiagnosticName::GenerationFirstText
    );
}

#[test]
fn ring_retains_newest_events_and_accounts_for_eviction() {
    let recorder = DiagnosticRecorder::new(3, false);
    for index in 0..8 {
        recorder.record(
            DiagnosticName::DebugMarker,
            DiagnosticLevel::Info,
            DiagnosticScope::default(),
            &[(DiagnosticField::Count, DiagnosticValue::int(index))],
            None,
        );
    }
    let snapshot = recorder.snapshot();
    let ids: Vec<u64> = snapshot.events.iter().map(|e| e.id).collect();
    let counts: Vec<&str> = snapshot
        .events
        .iter()
        .map(|e| e.fields["count"].as_str())
        .collect();
    assert_eq!(ids, vec![6, 7, 8]);
    assert_eq!(counts, vec!["5", "6", "7"]);
    assert_eq!(snapshot.total_recorded, 8);
    assert_eq!(snapshot.evicted, 5);
    assert_eq!(snapshot.counts.get("info"), Some(&8));

    recorder.clear();
    recorder.record(
        DiagnosticName::DebugMarker,
        DiagnosticLevel::Info,
        DiagnosticScope::default(),
        &[],
        None,
    );
    let after = recorder.snapshot();
    assert_eq!(after.events[0].id, 9);
    assert_eq!(after.total_recorded, 1);
    assert_eq!(after.evicted, 0);
}

#[test]
fn concurrent_producers_preserve_unique_ordered_ids_and_bounded_retention() {
    let recorder = Arc::new(DiagnosticRecorder::new(127, false));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let rec = Arc::clone(&recorder);
            thread::spawn(move || {
                for _ in 0..500 {
                    rec.record(
                        DiagnosticName::DebugMarker,
                        DiagnosticLevel::Info,
                        DiagnosticScope::default(),
                        &[],
                        None,
                    );
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let snapshot = recorder.snapshot();
    assert_eq!(snapshot.total_recorded, 4_000);
    assert_eq!(snapshot.events.len(), 127);
    assert_eq!(snapshot.evicted, 3_873);
    let ids: Vec<u64> = snapshot.events.iter().map(|e| e.id).collect();
    let expected: Vec<u64> = (3_874..=4_000).collect();
    assert_eq!(ids, expected);
}

#[test]
fn suppressed_debug_still_measures_valid_bounded_timing_samples() {
    let recorder = DiagnosticRecorder::default();
    for index in 1..=300 {
        recorder.record(
            DiagnosticName::DecodeCompleted,
            DiagnosticLevel::Debug,
            DiagnosticScope::default(),
            &[],
            Some(index as f64),
        );
    }
    for value in [f64::NAN, f64::INFINITY, -1.0] {
        recorder.record(
            DiagnosticName::DecodeCompleted,
            DiagnosticLevel::Debug,
            DiagnosticScope::default(),
            &[],
            Some(value),
        );
    }
    let snapshot = recorder.snapshot();
    assert!(snapshot.events.is_empty());
    assert_eq!(snapshot.suppressed_debug, 303);
    assert_eq!(snapshot.timings[0].count, 300);
    assert_eq!(snapshot.timings[0].retained_samples, 256);
    assert_eq!(snapshot.timings[0].p50, Some(172.0));
    assert_eq!(snapshot.timings[0].p95, Some(288.0));
    assert_eq!(snapshot.timings[0].maximum, Some(300.0));

    recorder.set_verbose(true);
    recorder.record(
        DiagnosticName::DecodeCompleted,
        DiagnosticLevel::Debug,
        DiagnosticScope::default(),
        &[],
        Some(0.125),
    );
    assert_eq!(recorder.snapshot().events.len(), 1);
    recorder.clear();
    assert!(recorder.snapshot().timings.is_empty());
    assert!(recorder.snapshot().verbose);
}

#[test]
fn error_projection_and_export_exclude_untrusted_content() {
    let secret = "SECRET-token-email-window-path-transcript";
    let recorder = DiagnosticRecorder::default();
    recorder.record(
        DiagnosticName::SourceFailed,
        DiagnosticLevel::Error,
        DiagnosticScope::default(),
        &[(
            DiagnosticField::Failure,
            DiagnosticValue::failure(ClassifiedFailure::native(
                "com.apple.ScreenCaptureKit.SCStreamErrorDomain",
                -3801,
            )),
        )],
        None,
    );
    recorder.record(
        DiagnosticName::OperationFailed,
        DiagnosticLevel::Info,
        DiagnosticScope::default(),
        &[(
            DiagnosticField::Failure,
            DiagnosticValue::failure(ClassifiedFailure::native(secret, 42)),
        )],
        None,
    );
    recorder.record(
        DiagnosticName::OperationFailed,
        DiagnosticLevel::Info,
        DiagnosticScope::default(),
        &[(
            DiagnosticField::Failure,
            DiagnosticValue::failure(ClassifiedFailure::AudioConfiguration),
        )],
        None,
    );
    recorder.record(
        DiagnosticName::RequestFailed,
        DiagnosticLevel::Info,
        DiagnosticScope::default(),
        &[(
            DiagnosticField::Failure,
            DiagnosticValue::failure(ClassifiedFailure::XaiUnauthorized(401)),
        )],
        None,
    );
    recorder.record(
        DiagnosticName::DebugMarker,
        DiagnosticLevel::Info,
        DiagnosticScope::default(),
        &[(
            DiagnosticField::DurationSeconds,
            DiagnosticValue::number(f64::NAN),
        )],
        None,
    );

    let mut state = BTreeMap::new();
    state.insert("ready", DiagnosticValue::flag(false));
    state.insert(
        "fallback",
        DiagnosticValue::failure(ClassifiedFailure::NativeError {
            domain: secret,
            code: 43,
        }),
    );
    let data = DiagnosticReport::new(&recorder, state)
        .to_json_bytes()
        .unwrap();
    let json = String::from_utf8(data).unwrap();
    assert!(!json.contains(secret));
    assert!(json.contains("-3801"));
    assert!(json.contains("other.42"));
    assert!(json.contains("other.43"));
    assert!(json.contains("xai.unauthorized.401"));
    let val: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(val["schemaVersion"].as_u64(), Some(1));
}

#[test]
fn application_errors_keep_stable_classifications() {
    for (failure, code) in [
        (
            ClassifiedFailure::AnswerContextRejected,
            "answer.context_rejected",
        ),
        (
            ClassifiedFailure::AnswerStreamClosed,
            "answer.stream_closed",
        ),
        (
            ClassifiedFailure::AnswerBufferOverflow,
            "answer.buffer_overflow",
        ),
        (
            ClassifiedFailure::XaiContextTooLarge,
            "xai.context_too_large",
        ),
        (ClassifiedFailure::XaiEarlyEof, "xai.early_eof"),
        (
            ClassifiedFailure::XaiOutputBufferOverflow,
            "xai.output_buffer_overflow",
        ),
    ] {
        assert_eq!(DiagnosticValue::failure(failure).as_str(), code);
    }
    assert_eq!(
        DiagnosticValue::failure(ClassifiedFailure::GrokBuildIncompatibleRuntime).as_str(),
        "grok_build.incompatible_runtime"
    );
    assert_eq!(
        DiagnosticValue::failure(ClassifiedFailure::GrokBuildTimedOut).as_str(),
        "grok_build.timed_out"
    );
    assert_eq!(
        DiagnosticValue::failure(ClassifiedFailure::OAuthClientRejected).as_str(),
        "oauth.client_rejected"
    );
    assert_eq!(
        DiagnosticValue::failure(ClassifiedFailure::ModelChecksumMismatch).as_str(),
        "model.checksum_mismatch"
    );
    assert_eq!(
        DiagnosticValue::failure(ClassifiedFailure::ScreenStale).as_str(),
        "screen.stale"
    );
    assert_eq!(
        DiagnosticValue::failure(ClassifiedFailure::AudioConfiguration).as_str(),
        "audio.configuration"
    );
}

#[test]
fn filters_match_severity_category_and_full_correlation_id() {
    let recorder = DiagnosticRecorder::default();
    let request_id = Uuid::new_v4();
    recorder.record(
        DiagnosticName::RequestFailed,
        DiagnosticLevel::Error,
        DiagnosticScope {
            session: None,
            request: Some(request_id),
            source: None,
        },
        &[(
            DiagnosticField::Failure,
            DiagnosticValue::failure(ClassifiedFailure::XaiOffline),
        )],
        None,
    );
    let snap = recorder.snapshot();
    let event = &snap.events[0];
    assert!(event.matches(
        &request_id.to_string().to_lowercase(),
        DiagnosticLevel::Warning,
        "network"
    ));
    assert!(event.matches("offline", DiagnosticLevel::Error, ""));
    assert!(!event.matches("", DiagnosticLevel::Debug, "audio"));
    assert!(!event.matches("missing", DiagnosticLevel::Debug, ""));
}

#[test]
fn retained_events_and_timing_snapshots_are_independent_of_their_callers() {
    let recorder = DiagnosticRecorder::new(2, true);
    let session = Uuid::from_u128(0x1234_abcd);
    let mut first = recorder
        .record(
            DiagnosticName::SessionStarted,
            DiagnosticLevel::Info,
            DiagnosticScope {
                session: Some(session),
                ..Default::default()
            },
            &[(DiagnosticField::QuestionId, DiagnosticValue::id(session))],
            Some(0.25),
        )
        .unwrap();
    first.fields.clear();
    recorder.record(
        DiagnosticName::AudioStarted,
        DiagnosticLevel::Debug,
        DiagnosticScope::default(),
        &[],
        Some(0.5),
    );
    let snapshot = recorder.snapshot();
    recorder.clear();
    assert!(recorder.snapshot().events.is_empty());
    assert_eq!(
        snapshot.events[0].fields["questionID"],
        "00000000-0000-0000-0000-00001234ABCD"
    );
    assert_eq!(snapshot.events[0].fields["durationSeconds"], "0.25");
    assert_eq!(snapshot.timings[0].name, DiagnosticName::AudioStarted);
    assert_eq!(snapshot.timings[1].name, DiagnosticName::SessionStarted);
    assert_eq!(snapshot.timings[0].maximum, Some(0.5));
}

#[test]
fn shrinking_the_retention_limit_keeps_a_bounded_suffix() {
    let mut recorder = DiagnosticRecorder::new(3, false);
    let record = |recorder: &DiagnosticRecorder| {
        recorder.record(
            DiagnosticName::DebugMarker,
            DiagnosticLevel::Info,
            DiagnosticScope::default(),
            &[],
            None,
        )
    };
    for _ in 0..3 {
        record(&recorder);
    }
    recorder.capacity = 1;
    record(&recorder);
    let snapshot = recorder.snapshot();
    assert_eq!(snapshot.events.len(), 1);
    assert_eq!(snapshot.events[0].id, 4);
    assert_eq!(snapshot.evicted, 3);
}
