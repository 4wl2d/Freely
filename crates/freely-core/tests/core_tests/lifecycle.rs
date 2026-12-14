use freely_core::*;

#[test]
fn lifecycle_stop_during_start_and_rapid_restart() {
    let mut lifecycle = SessionLifecycle::new();
    let first = lifecycle.start().expect("first");
    assert_eq!(lifecycle.phase(), SessionPhase::Preparing);
    assert!(lifecycle.start().is_none());
    let invalidating = lifecycle.stop().expect("stop");
    assert!(invalidating > first);
    assert!(!lifecycle.ready(first));
    assert!(lifecycle.stop().is_none());
    lifecycle.did_stop(first);
    assert_eq!(lifecycle.phase(), SessionPhase::Stopping);
    lifecycle.did_stop(invalidating);
    assert_eq!(lifecycle.phase(), SessionPhase::Idle);
    let second = lifecycle.start().expect("second");
    assert!(second > invalidating);
    assert!(lifecycle.ready(second));
    assert!(lifecycle.pause());
    assert!(!lifecycle.accepts(second));
    assert!(lifecycle.resume());
    assert!(lifecycle.recovering(second));
    assert!(lifecycle.ready(second));
}

#[test]
fn source_failure_does_not_stop_healthy_source() {
    let mut lifecycle = SessionLifecycle::new();
    let epoch = lifecycle.start().expect("epoch");
    lifecycle.set_source(AudioSource::LocalUser, SourceStatus::Running, epoch);
    lifecycle.set_source(
        AudioSource::SystemAudio,
        SourceStatus::Failed(AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::PermissionDenied,
            "Grant recording permission",
            "permission_denied",
        )),
        epoch,
    );
    assert!(lifecycle.ready(epoch));
    assert_eq!(lifecycle.phase(), SessionPhase::Running);
    assert_eq!(
        lifecycle.sources().get(&AudioSource::LocalUser),
        Some(&SourceStatus::Running)
    );
}

#[test]
fn bounded_request_starts_backoff_and_manual_priority() {
    let mut limit = RequestLimiter::new(2);
    assert!(limit.acquire(1.0));
    assert!(limit.acquire(2.0));
    assert!(!limit.acquire(3.0));
    assert_eq!(limit.next_allowed_time(3.0), 61.0);
    limit.impose_backoff(70.0);
    assert!(!limit.acquire(62.0));
    assert!(limit.acquire(70.0));

    let mut intents = IntentArbitrator::new();
    let automatic = QuestionState::manual("How would A work?");
    let manual = QuestionState::manual("Explain B now");
    intents.submit(PendingIntent {
        question: automatic.clone(),
        manual: false,
        created_at: 1.0,
    });
    intents.submit(PendingIntent {
        question: manual.clone(),
        manual: true,
        created_at: 2.0,
    });
    intents.submit(PendingIntent {
        question: automatic.clone(),
        manual: false,
        created_at: 3.0,
    });
    assert_eq!(intents.take(4.0, 5.0).unwrap().question, manual);
    assert!(intents.pending().is_none());
    intents.submit(PendingIntent {
        question: automatic,
        manual: false,
        created_at: 5.0,
    });
    assert!(intents.take(30.0, 5.0).is_none());
}

#[test]
fn retry_policy_is_bounded_and_never_retries_visible_or_auth_failures() {
    for status in [401, 403, 400, 404] {
        assert_eq!(
            RetryPolicy::decision(Some(status), 0, false, false, None, 0.0, 60.0, 0.5),
            RetryDecision::Stop
        );
    }
    assert_eq!(
        RetryPolicy::decision(Some(429), 0, false, false, Some(12.0), 0.0, 60.0, 0.5),
        RetryDecision::Retry { after: 12.0 }
    );
    assert_eq!(
        RetryPolicy::decision(Some(503), 2, false, false, None, 0.0, 60.0, 0.5),
        RetryDecision::Stop
    );
    assert_eq!(
        RetryPolicy::decision(Some(503), 0, true, false, None, 0.0, 60.0, 0.5),
        RetryDecision::Stop
    );
    assert_eq!(
        RetryPolicy::decision(None, 0, false, true, None, 0.0, 60.0, 0.5),
        RetryDecision::Stop
    );
    assert_eq!(
        RetryPolicy::decision(Some(429), 0, false, false, Some(61.0), 0.0, 60.0, 0.5),
        RetryDecision::Stop
    );
}

#[test]
fn resuming_session_waits_for_native_capture_acknowledgement() {
    let mut lifecycle = SessionLifecycle::new();
    let epoch = lifecycle.start().expect("epoch");
    lifecycle.set_source(AudioSource::LocalUser, SourceStatus::Stopped, epoch);
    lifecycle.set_source(AudioSource::SystemAudio, SourceStatus::Running, epoch);
    assert!(lifecycle.ready(epoch));
    assert!(lifecycle.pause());
    assert!(lifecycle.resume());
    assert_eq!(
        lifecycle.sources().get(&AudioSource::LocalUser),
        Some(&SourceStatus::Stopped)
    );
    assert_eq!(
        lifecycle.sources().get(&AudioSource::SystemAudio),
        Some(&SourceStatus::Paused)
    );
    lifecycle.set_source(AudioSource::SystemAudio, SourceStatus::Running, epoch);
    assert_eq!(
        lifecycle.sources().get(&AudioSource::SystemAudio),
        Some(&SourceStatus::Running)
    );
}

#[test]
fn invalid_clock_samples_cannot_erase_the_request_window() {
    for invalid in [f64::NAN, f64::INFINITY] {
        let mut limiter = RequestLimiter::new(1);
        assert!(limiter.acquire(10.0));
        assert!(!limiter.acquire(invalid));
        assert!(!limiter.acquire(11.0));
        assert!(limiter.acquire(70.0));
    }
}
