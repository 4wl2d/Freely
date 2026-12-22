use super::*;
use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, DEFAULT_TEXT_SIZE_PERCENT};
use std::io;

#[test]
fn initialization_and_snapshots_preserve_the_existing_json_envelopes() {
    let init = SessionCommand::Initialize(Box::new(SessionInitialization {
        revision: 11,
        display_share_active: true,
        ..Default::default()
    }));
    let wire = serde_json::to_value(init).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({
            "initialize": {
                "revision": 11,
                "display_share_active": true,
                "transcription_only": false,
                "cloud_speech": null,
                "context": { "notes": "", "pinned_facts": "" }
            }
        })
    );
    let snapshot = SessionSnapshot {
        status: SessionStatus::Running,
        ..Default::default()
    };
    let session = SessionEvent::Snapshot(Box::new(snapshot.clone()));
    assert_eq!(
        serde_json::to_value(session).unwrap(),
        serde_json::json!({ "snapshot": snapshot })
    );
    let panel = PanelCommand::Session {
        running: true,
        snapshot: Box::new(snapshot.clone()),
    };
    assert_eq!(
        serde_json::to_value(panel).unwrap(),
        serde_json::json!({
            "session": { "running": true, "snapshot": snapshot }
        })
    );
}

#[test]
fn legacy_snapshots_have_no_denial_and_current_refusals_round_trip() {
    let mut snapshot = SessionSnapshot::default();
    let old = serde_json::to_value(&snapshot).unwrap();
    assert!(old.get("answer_access_denied").is_none());
    assert!(old.get("rejected_speech_route").is_none());
    assert!(old.get("refusal_revision").is_none());
    assert_eq!(
        serde_json::from_value::<SessionSnapshot>(old).unwrap(),
        snapshot
    );
    snapshot.answer_access_denied = true;
    snapshot.rejected_speech_route = Some([7; 32]);
    snapshot.refusal_revision = 3;
    let new = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(new["answer_access_denied"], true);
    assert_eq!(new["refusal_revision"], 3);
    assert_eq!(
        serde_json::from_value::<SessionSnapshot>(new).unwrap(),
        snapshot
    );
}

#[test]
fn source_actions_follow_capture_state_and_refuse_stale_approvals() {
    use MeetingAudioSource::{Microphone, SystemAudio};
    let mut session = SessionSnapshot {
        status: SessionStatus::Running,
        diagnostics_session_id: Some("meeting".into()),
        microphone_activity: AudioSourceActivity::Waiting,
        system_audio_activity: AudioSourceActivity::Paused,
        ..Default::default()
    };
    let pause = session.source_action(Microphone).unwrap();
    let resume = session.source_action(SystemAudio).unwrap();
    assert_eq!(pause, MeetingAudioAction::PauseSource(Microphone));
    assert_eq!(resume, MeetingAudioAction::ResumeSource(SystemAudio));
    session.microphone_activity = AudioSourceActivity::High;
    assert_eq!(pause.session_id(&session), Some("meeting"));
    session.microphone_activity = AudioSourceActivity::Paused;
    session.status = SessionStatus::Paused;
    assert!(pause.session_id(&session).is_none());
    assert_eq!(resume.session_id(&session), Some("meeting"));
    session.system_paused = true;
    assert!(resume.session_id(&session).is_none());
    assert!(session.source_action(Microphone).is_none());
    session.system_paused = false;
    session.cloud_speech_revoked = true;
    assert!(MeetingAudioAction::Resume.session_id(&session).is_none());
    assert!(resume.session_id(&session).is_none());
    assert!(session.source_action(Microphone).is_none());
    session.cloud_speech_revoked = false;
    session.status = SessionStatus::Recovering;
    for activity in [
        AudioSourceActivity::Starting,
        AudioSourceActivity::Unavailable,
        AudioSourceActivity::Off,
    ] {
        session.system_audio_activity = activity;
        assert!(session.source_action(SystemAudio).is_none());
        assert!(resume.session_id(&session).is_none());
    }
    session.status = SessionStatus::Stopping;
    assert!(session.source_action(Microphone).is_none());
}

#[test]
fn malformed_message_does_not_report_received_text() {
    let marker = "synthetic private transcript";
    let frame = serde_json::json!({ "shown": { "revision": marker } });
    let mut bytes = Vec::new();
    write_message(&mut bytes, &frame).unwrap();

    let error = read_message::<PanelEvent>(&mut bytes.as_slice()).unwrap_err();
    assert!(!error.to_string().contains(marker));
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "invalid IPC message");
}

#[test]
fn export_defaults_to_transcript_and_fences_replaced_summaries() {
    let export: TranscriptExport = serde_json::from_value(serde_json::json!({
        "session_id": "fixture-session",
        "format": "text",
        "language": "english",
        "destination": "/tmp/meeting.txt"
    }))
    .unwrap();
    assert_eq!(export.document, ExportDocument::Transcript);

    let snapshot = SessionSnapshot {
        transcript_export_id: Some(export.session_id.clone()),
        summary_export: Some(SummaryExport {
            session_id: export.session_id,
            answer_id: "current-summary".into(),
            period_label: "00:00–01:15".into(),
        }),
        ..Default::default()
    };
    assert_eq!(
        snapshot.export_session_id(&ExportDocument::Transcript),
        Some("fixture-session")
    );
    for (answer_id, session) in [
        ("current-summary", Some("fixture-session")),
        ("previous-summary", None),
    ] {
        let answer_id = answer_id.to_string();
        for document in [
            ExportDocument::Summary {
                answer_id: answer_id.clone(),
            },
            ExportDocument::TranscriptWithSummary { answer_id },
        ] {
            assert_eq!(snapshot.export_session_id(&document), session);
        }
    }
}

#[test]
fn preview_show_does_not_enter_desktop_preparation() {
    let mut wire = serde_json::to_vec(&serde_json::json!({
        "show": {
            "revision": 3,
            "snapshot": PanelSnapshot::default(),
            "session": SessionSnapshot::default(),
            "session_running": false,
            "focus_question": false,
            "probe_passive": false
        }
    }))
    .unwrap();
    wire.push(b'\n');
    assert!(matches!(
        read_message::<PanelCommand>(&mut wire.as_slice()).unwrap(),
        Some(PanelCommand::Show(launch)) if matches!(*launch, PanelLaunch {
            preparation: None,
            api_answer: None,
            panel_opacity: None,
            text_size_percent: DEFAULT_TEXT_SIZE_PERCENT,
            ..
        })
    ));
}

#[test]
fn preparation_preserves_the_explicit_source() {
    let selection = MeetingPreparation {
        onboarding_completed: false,
        interface_language: MeetingLanguage::Russian,
        speech_language: Some("en".into()),
        microphone: MeetingMicrophone::SystemDefault,
        system_audio: MeetingSystemAudio::Application {
            bundle_id: "org.example.Meeting".into(),
        },
    };
    let start = MeetingStart {
        request_id: [1; 16],
        preparation: selection,
        transcription_only: true,
        reviewed_answer: None,
        context: MeetingStartContext {
            notes: "Личные заметки\nдля встречи".into(),
            pinned_facts: "Meeting-local marker".into(),
        },
    };
    let event = PanelEvent::StartPrepared(start.clone());
    assert!(!format!("{event:?}").contains("Личные заметки"));
    assert!(!format!("{event:?}").contains("Meeting-local marker"));
    let mut wire = Vec::new();
    write_message(&mut wire, &event).unwrap();
    assert!(matches!(
        read_message::<PanelEvent>(&mut wire.as_slice()).unwrap(),
        Some(PanelEvent::StartPrepared(choices)) if choices == start
    ));

    let selected = freely_storage::ApiAnswerSettings::new(
        freely_storage::ApiAnswerProvider::OpenAi,
        "reviewed-fixture-model".into(),
    );
    let credential_id = selected.credential_id.to_string();
    let with_answers = MeetingStart {
        transcription_only: false,
        reviewed_answer: Some(Box::new(AnswerRouteSelection {
            api_answer: Some(selected),
            ..Default::default()
        })),
        ..start.clone()
    };
    let event = PanelEvent::StartPrepared(with_answers.clone());
    assert!(!format!("{event:?}").contains(&credential_id));
    assert!(!format!("{event:?}").contains("reviewed-fixture-model"));
    wire.clear();
    write_message(&mut wire, &event).unwrap();
    assert!(matches!(
        read_message::<PanelEvent>(&mut wire.as_slice()).unwrap(),
        Some(PanelEvent::StartPrepared(received)) if received == with_answers
    ));

    wire.clear();
    write_message(
        &mut wire,
        &SessionCommand::Initialize(Box::new(SessionInitialization {
            revision: 7,
            display_share_active: false,
            capture_privacy: true,
            settings_revision: Some([8; 32]),
            transcription_only: start.transcription_only,
            cloud_speech: None,
            context: start.context.clone(),
            plan: None,
        })),
    )
    .unwrap();
    assert!(matches!(
        read_message::<SessionCommand>(&mut wire.as_slice()).unwrap(),
        Some(SessionCommand::Initialize(init))
            if init.capture_privacy
                && init.context == start.context
                && init.settings_revision == Some([8; 32])
                && init.transcription_only
                && init.plan.is_none()
    ));
}

#[test]
fn session_initialization_round_trips_the_plan_scope() {
    let scope = crate::plan_owner::Scope {
        lease: [1; 16],
        revision: [2; 32],
        selected: freely_storage::ChatGptPlanAnswerSettings {
            account_id: "56fc9e8c-1cd1-4a18-b820-5e569df1dc92".parse().unwrap(),
            model_slug: "fixture-model".into(),
        },
    };
    let mut wire = Vec::new();
    write_message(
        &mut wire,
        &SessionCommand::Initialize(Box::new(SessionInitialization {
            revision: 7,
            display_share_active: false,
            capture_privacy: false,
            settings_revision: Some(scope.revision),
            transcription_only: false,
            cloud_speech: None,
            context: MeetingStartContext::default(),
            plan: Some(scope.clone()),
        })),
    )
    .unwrap();
    assert!(matches!(
        read_message::<SessionCommand>(&mut wire.as_slice()).unwrap(),
        Some(SessionCommand::Initialize(init)) if init.plan.as_ref() == Some(&scope)
    ));
}

#[test]
fn meeting_context_limit_counts_utf8_bytes_per_field() {
    let mut context = MeetingStartContext {
        notes: "я".repeat(450),
        pinned_facts: "x".repeat(900),
    };
    assert!(context.is_valid());
    context.notes.push('я');
    assert!(!context.is_valid());
}

#[test]
fn api_selection_ipc_round_trips_only_connection_metadata() {
    let selection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    let mut wire = Vec::new();
    write_message(
        &mut wire,
        &PanelEvent::SetApiAnswerSettings(Some(selection.clone())),
    )
    .unwrap();
    let document: serde_json::Value = serde_json::from_slice(&wire).unwrap();
    let selection_fields = document["set_api_answer_settings"].as_object().unwrap();
    assert_eq!(selection_fields.len(), 3);
    assert!(selection_fields.contains_key("provider"));
    assert!(selection_fields.contains_key("credentialId"));
    assert!(selection_fields.contains_key("model"));
    assert!(matches!(
        read_message::<PanelEvent>(&mut wire.as_slice()).unwrap(),
        Some(PanelEvent::SetApiAnswerSettings(Some(decoded))) if decoded == selection
    ));
}

#[test]
fn meeting_audio_requests_match_only_the_visible_action_phase_and_active_cloud_grant() {
    let mut snapshot = SessionSnapshot {
        status: SessionStatus::Preparing,
        diagnostics_session_id: Some("owned-session".into()),
        cloud_speech_active: true,
        ..SessionSnapshot::default()
    };
    for status in [
        SessionStatus::Preparing,
        SessionStatus::Running,
        SessionStatus::Recovering,
    ] {
        snapshot.status = status;
        assert_eq!(
            MeetingAudioAction::Pause.session_id(&snapshot),
            Some("owned-session")
        );
        assert!(MeetingAudioAction::Resume.session_id(&snapshot).is_none());
        assert_eq!(
            MeetingAudioAction::RevokeCloudSpeech.session_id(&snapshot),
            Some("owned-session")
        );
    }
    snapshot.status = SessionStatus::Paused;
    assert!(MeetingAudioAction::Pause.session_id(&snapshot).is_none());
    assert_eq!(
        MeetingAudioAction::Resume.session_id(&snapshot),
        Some("owned-session")
    );
    snapshot.cloud_speech_active = false;
    assert!(MeetingAudioAction::RevokeCloudSpeech
        .session_id(&snapshot)
        .is_none());
    snapshot.status = SessionStatus::Stopping;
    snapshot.cloud_speech_active = true;
    for action in [
        MeetingAudioAction::Pause,
        MeetingAudioAction::Resume,
        MeetingAudioAction::RevokeCloudSpeech,
    ] {
        assert!(action.session_id(&snapshot).is_none());
    }
}

#[test]
fn answer_language_changes_require_the_active_meeting_identity() {
    let mut snapshot = SessionSnapshot {
        status: SessionStatus::Preparing,
        diagnostics_session_id: Some("owned-session".into()),
        ..SessionSnapshot::default()
    };
    assert!(snapshot.active_session_id().is_none());
    for status in [
        SessionStatus::Running,
        SessionStatus::Paused,
        SessionStatus::Recovering,
    ] {
        snapshot.status = status;
        assert_eq!(snapshot.active_session_id(), Some("owned-session"));
    }
    snapshot.status = SessionStatus::Stopping;
    assert!(snapshot.active_session_id().is_none());
}

#[test]
fn session_status_round_trips_the_existing_strings_without_granting_unknown_actions() {
    use SessionStatus::*;
    for (wire, expected) in [
        ("", Unspecified),
        ("Idle", Idle),
        ("Preparing", Preparing),
        ("Running", Running),
        ("Recovering", Recovering),
        ("Paused", Paused),
        ("Stopping", Stopping),
        ("Stopped", Stopped),
        ("Failed", Failed),
        ("future_phase", Unknown("future_phase".into())),
    ] {
        let encoded = serde_json::json!(wire);
        let status: SessionStatus = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(status, expected);
        assert_eq!(serde_json::to_value(status).unwrap(), encoded);
    }
    assert!(serde_json::from_str::<SessionStatus>(r#"{"Running":null}"#).is_err());
    let session = SessionSnapshot {
        status: Unknown("future_phase".into()),
        cloud_speech_active: true,
        diagnostics_session_id: Some("owned".into()),
        microphone_activity: AudioSourceActivity::Medium,
        ..Default::default()
    };
    assert!(!session.status.accepts_questions());
    assert!(session.active_session_id().is_none());
    assert!(session
        .source_action(MeetingAudioSource::Microphone)
        .is_none());
    for action in [
        MeetingAudioAction::Pause,
        MeetingAudioAction::Resume,
        MeetingAudioAction::RevokeCloudSpeech,
    ] {
        assert!(action.session_id(&session).is_none());
    }
}
