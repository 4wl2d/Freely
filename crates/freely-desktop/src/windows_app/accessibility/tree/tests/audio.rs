use super::*;
use crate::windows_app::session::Meeting;
use freely_core::{AudioSource, SessionPhase};

#[test]
fn live_pause_and_resume_use_distinct_phase_bound_ui_actions() {
    let running = MeetingScope {
        can_invoke: false,
        pause_phase: Some(SessionPhase::Running),
        ..expanded_meeting()
    };
    let session = running.identity.session().unwrap();
    let interrupted = Scope::Meeting(MeetingScope {
        pause_phase: Some(SessionPhase::Paused),
        interruption_revision: 1,
        ..running.clone()
    });
    let paused = Scope::Meeting(MeetingScope {
        pause_phase: Some(SessionPhase::Paused),
        ..running.clone()
    });
    let running = Scope::Meeting(running);
    let bounds = Rect::new(1., 2., 80., 24.);
    let mut published = Published::default();
    published.update(
        Some(running.clone()),
        one_sample(Target::PauseMeeting, "Pause", bounds),
    );
    let pause = Target::PauseMeeting.id(published.generation);
    assert_eq!(
        published.invoke(pause, &running),
        Some(Invocation::MeetingAudio {
            session,
            expected: SessionPhase::Running,
            interruption_revision: 0
        })
    );
    assert_eq!(published.invoke(pause, &paused), None);

    published.update(
        Some(paused.clone()),
        one_sample(Target::ResumeMeeting, "Resume", bounds),
    );
    let resume = Target::ResumeMeeting.id(published.generation);
    assert_eq!(
        published.invoke(resume, &paused),
        Some(Invocation::MeetingAudio {
            session,
            expected: SessionPhase::Paused,
            interruption_revision: 0
        })
    );
    assert_eq!(published.invoke(resume, &running), None);
    assert_eq!(published.invoke(resume, &interrupted), None);
    published.update(
        Some(interrupted.clone()),
        one_sample(Target::ResumeMeeting, "Resume", bounds),
    );
    assert_eq!(published.invoke(resume, &interrupted), None);
    assert_eq!(
        published.invoke(Target::ResumeMeeting.id(published.generation), &interrupted),
        Some(Invocation::MeetingAudio {
            session,
            expected: SessionPhase::Paused,
            interruption_revision: 1
        })
    );

    published.update(
        Some(running.clone()),
        one_sample(Target::PauseMeeting, "Pause", bounds),
    );
    assert_eq!(published.invoke(pause, &running), None);
}

#[test]
fn stop_cloud_audio_tracks_starting_owner_and_retires_with_layout_phase_or_pending() {
    let worker = Meeting::surface_fixture();
    let other_worker = Meeting::surface_fixture();
    let preparing = MeetingScope {
        identity: MeetingIdentity::Starting(Arc::downgrade(&worker)),
        compact: true,
        can_invoke: false,
        cloud_revoke_phase: Some(SessionPhase::Preparing),
        ..expanded_meeting()
    };
    assert!(!preparing.allows_panel_button(Target::ExpandMeeting));
    let preparing_scope = Scope::Meeting(preparing.clone());
    let other = Scope::Meeting(MeetingScope {
        identity: MeetingIdentity::Starting(Arc::downgrade(&other_worker)),
        ..preparing.clone()
    });
    let recovering = MeetingScope {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        cloud_revoke_phase: Some(SessionPhase::Recovering),
        ..preparing
    };
    let compact = Scope::Meeting(recovering.clone());
    let expanded = Scope::Meeting(MeetingScope {
        compact: false,
        ..recovering.clone()
    });
    let running = Scope::Meeting(MeetingScope {
        cloud_revoke_phase: Some(SessionPhase::Running),
        ..recovering.clone()
    });
    let pending = Scope::Meeting(MeetingScope {
        cloud_revoke_phase: None,
        ..recovering
    });
    let target = Target::RevokeCloudSpeech;
    let samples = || one_sample(target, "Stop sending audio…", Rect::new(1., 2., 160., 24.));
    let mut published = Published::default();
    published.update(Some(preparing_scope.clone()), samples());
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &preparing_scope),
        Some(Invocation::MeetingPanel(target))
    );
    assert_eq!(published.invoke(id, &other), None);
    assert_eq!(published.invoke(id, &compact), None);

    published.update(Some(compact.clone()), samples());
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &compact),
        Some(Invocation::MeetingPanel(target))
    );
    for stale in [&expanded, &running, &pending] {
        assert_eq!(published.invoke(id, stale), None);
    }
    published.update(Some(pending), empty_samples());
    published.update(Some(compact.clone()), samples());
    assert_eq!(published.invoke(id, &compact), None);
}

#[test]
fn source_controls_require_the_published_direction_and_live_capture_authority() {
    use freely_app::SessionStatusSlice;
    use freely_core::SourceStatus;
    let mic = AudioSource::LocalUser;
    let computer = AudioSource::SystemAudio;
    let session = Uuid::new_v4();
    let status = SessionStatusSlice {
        session_id: Some(session),
        phase: SessionPhase::Running,
        sources: [
            (mic, SourceStatus::Running),
            (computer, SourceStatus::Paused),
        ]
        .into(),
        ..Default::default()
    };
    let meeting = MeetingScope {
        identity: MeetingIdentity::Session(session),
        can_invoke: false,
        pause_phase: Some(status.phase),
        microphone: SourceAction::available(&status, mic),
        computer_audio: SourceAction::available(&status, computer),
        ..expanded_meeting()
    };
    let scope = Scope::Meeting(meeting.clone());
    for (target, source, action) in [
        (Target::MicrophoneControl, mic, SourceAction::Pause),
        (Target::ComputerAudioControl, computer, SourceAction::Resume),
    ] {
        let mut published = Published::default();
        let sample = || one_sample(target, "Source", Rect::new(1., 3., 8., 16.));
        published.update(Some(scope.clone()), sample());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &scope),
            Some(Invocation::ControlSource {
                session,
                source,
                action,
                interruption_revision: 0,
            })
        );
        let interrupted = Scope::Meeting(MeetingScope {
            interruption_revision: 1,
            ..meeting.clone()
        });
        assert_eq!(published.invoke(id, &interrupted), None);
        let toggled = Scope::Meeting(MeetingScope {
            microphone: Some(SourceAction::Resume),
            computer_audio: Some(SourceAction::Pause),
            ..meeting.clone()
        });
        assert_eq!(published.invoke(id, &toggled), None);
        published.update(Some(toggled), sample());
        published.update(Some(scope.clone()), sample());
        assert_eq!(published.invoke(id, &scope), None);
    }
}

#[test]
fn source_retry_uia_only_invokes_the_current_failed_source() {
    let meeting = MeetingScope {
        can_invoke: false,
        computer_audio: Some(SourceAction::Retry),
        ..expanded_meeting()
    };
    let scope = Scope::Meeting(meeting.clone());
    let restored = Scope::Meeting(MeetingScope {
        computer_audio: None,
        ..meeting.clone()
    });
    let target = Target::ComputerAudioControl;
    let sample = || one_sample(target, "Retry computer audio", Rect::new(1., 2., 8., 9.));
    let mut published = Published::default();
    assert!(published.update(Some(scope.clone()), sample()));
    let id = target.id(published.generation);
    assert!(published
        .tree()
        .nodes
        .iter()
        .any(|(node_id, node)| *node_id == id && node.supports_action(Action::Click)));
    assert_eq!(
        published.invoke(id, &scope),
        Some(Invocation::ControlSource {
            session: meeting.identity.session().unwrap(),
            source: AudioSource::SystemAudio,
            action: SourceAction::Retry,
            interruption_revision: 0,
        })
    );
    assert_eq!(published.invoke(id, &restored), None);
    assert_eq!(
        published.invoke(
            id,
            &Scope::Meeting(MeetingScope {
                identity: MeetingIdentity::Session(Uuid::new_v4()),
                ..meeting
            }),
        ),
        None,
    );

    assert!(published.update(Some(restored), empty_samples()));
    assert!(published.update(Some(scope.clone()), sample()));
    assert_eq!(published.invoke(id, &scope), None);
}

#[test]
fn starting_a_local_or_cloud_meeting_offers_end_to_its_own_worker_only() {
    let worker = Meeting::surface_fixture();
    let replacement = Meeting::surface_fixture();
    for cloud in [false, true] {
        let preparing = MeetingScope {
            identity: MeetingIdentity::Starting(Arc::downgrade(&worker)),
            compact: true,
            can_invoke: false,
            cloud_revoke_phase: cloud.then_some(SessionPhase::Preparing),
            ..expanded_meeting()
        };
        let scope = Scope::Meeting(preparing.clone());
        let other = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Starting(Arc::downgrade(&replacement)),
            ..preparing.clone()
        });
        let started = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..preparing
        });
        for target in Target::ALL.iter().copied() {
            let allowed =
                target == Target::OfferEndMeeting || (cloud && target == Target::RevokeCloudSpeech);
            assert_eq!(
                scope.invocation(target),
                allowed.then_some(Invocation::MeetingPanel(target)),
                "{target:?}"
            );
        }
        let target = Target::OfferEndMeeting;
        let mut published = Published::default();
        let sample = || one_sample(target, "End meeting", Rect::new(1., 2., 120., 24.));
        published.update(Some(scope.clone()), sample());
        let control = target.id(published.generation);
        assert!(published.tree().nodes[0].1.supports_action(Action::Click));
        assert_eq!(
            published.invoke(control, &scope),
            Some(Invocation::MeetingPanel(target))
        );
        assert_eq!(published.invoke(control, &other), None);
        assert_eq!(published.invoke(control, &started), None);
        published.update(Some(started.clone()), sample());
        assert_eq!(published.invoke(control, &started), None);
    }
}

#[test]
fn starting_end_dialog_allows_continue_and_discard_but_never_exports() {
    use crate::windows_app::accessibility::EndDialog;
    use crate::windows_app::meeting_layout::EndCopy;
    let worker = Meeting::surface_fixture();
    let replacement = Meeting::surface_fixture();
    let dialog = EndDialog {
        identity: MeetingIdentity::Starting(Arc::downgrade(&worker)),
        generation: 1,
        saving: false,
        // A coalesced frame can already contain content while the UI still
        // has no session ID. File export requires a real session.
        transcript_available: true,
        summary: Some(freely_core::GenerationId::new()),
        copy: EndCopy::Nothing,
        plain_text: false,
    };
    let scope = Scope::EndDialog(dialog.clone());
    let stale = [
        Scope::EndDialog(EndDialog {
            identity: MeetingIdentity::Starting(Arc::downgrade(&replacement)),
            ..dialog.clone()
        }),
        Scope::EndDialog(EndDialog {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..dialog.clone()
        }),
        Scope::EndDialog(EndDialog {
            generation: 2,
            ..dialog
        }),
    ];
    for target in [
        Target::EndWithoutSaving,
        Target::ContinueMeeting,
        Target::EndSaveSummaryText,
        Target::EndSaveSummaryMarkdown,
        Target::EndSaveTranscriptText,
        Target::EndSaveTranscriptMarkdown,
    ] {
        let mut published = Published::default();
        let sample = || one_sample(target, "End dialog", Rect::new(1., 2., 160., 24.));
        published.update(Some(scope.clone()), sample());
        let id = target.id(published.generation);
        let expected = match target {
            Target::EndWithoutSaving => Some(Invocation::EndWithoutSaving),
            Target::ContinueMeeting => Some(Invocation::ContinueMeeting),
            _ => None,
        };
        assert_eq!(
            published.tree().nodes[0].1.supports_action(Action::Click),
            expected.is_some(),
            "{target:?}"
        );
        assert_eq!(published.invoke(id, &scope), expected);
        for replaced in &stale {
            assert_eq!(published.invoke(id, replaced), None);
        }
        published.update(Some(stale[2].clone()), sample());
        assert_eq!(published.invoke(id, &stale[2]), None);
    }
}
