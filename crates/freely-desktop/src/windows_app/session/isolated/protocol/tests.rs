use super::*;
use crate::windows_app::meeting_context::MAX_CONTEXT_FIELD_BYTES;
use crate::windows_app::session::automatic_wire::{AutomaticDemand, AutomaticFrame};
use crate::windows_app::session::grok::GrokStartFailure;
use freely_core::{GenerationIdentity, QuestionId, SessionEpoch, VisualSnapshotId};
use freely_desktop::session_wire::read_visual_image;
use freely_desktop::windows_screen_context::automatic::AutomaticCaptureRequest;
use freely_stt::CloudSpeechError;

#[tokio::test]
async fn automatic_frame_and_end_use_the_same_framed_pipe_without_interleaving() {
    let demand = AutomaticCaptureRequest {
        grant: VisualSnapshotId::new(),
        credit: 1,
        identity: GenerationIdentity::new(SessionEpoch::new(1), QuestionId::new(), 1),
        consent_revision: 2,
        requested_at: 5,
        deadline: 100,
    };
    let png = vec![1, 2, 3];
    let (mut writer, mut reader) = tokio::io::duplex(256);
    let send = async {
        send_automatic_result(
            &mut writer,
            AutomaticResult {
                request: AutomaticDemand(demand),
                frame: Some(AutomaticFrame {
                    captured_at: 6,
                    image_bytes: png.len(),
                    width: 1,
                    height: 1,
                }),
                next: None,
            },
            Some(png.clone()),
        )
        .await
        .unwrap();
        send_command(&mut writer, Command::End).await.unwrap();
    };
    let receive = async {
        let Some(Command::AutomaticResult(result)) =
            read_frame(&mut reader, COMMAND_BYTES).await.unwrap()
        else {
            panic!("expected correlated automatic frame metadata");
        };
        assert_eq!(result.request.0, demand);
        let frame = result.frame.unwrap();
        let image = read_visual_image(&mut reader, frame.image_bytes, MAX_IMAGE_BYTES)
            .await
            .unwrap();
        assert_eq!(image, png);
        assert!(matches!(
            read_frame(&mut reader, COMMAND_BYTES).await.unwrap(),
            Some(Command::End)
        ));
    };
    tokio::join!(send, receive);
}

#[tokio::test]
async fn owner_can_distinguish_a_failed_connection_from_a_prepared_route() {
    let (mut child, mut owner) = tokio::io::duplex(COMMAND_BYTES + 16);
    for failure in [
        PreparationFailure::SettingsChanged,
        PreparationFailure::CloudSpeech(CloudSpeechError::Authentication),
        PreparationFailure::AnswerConnection,
        PreparationFailure::GrokBuild(GrokStartFailure::ModelUnavailable),
    ] {
        send_preparation_failure(&mut child, failure).await.unwrap();
        let error = read_preparation(&mut owner).await.unwrap_err();
        assert_eq!(error.downcast_ref::<PreparationFailure>(), Some(&failure));
    }
    write_frame(&mut child, &Observation::Prepared, COMMAND_BYTES)
        .await
        .unwrap();
    read_preparation(&mut owner).await.unwrap();
}

#[tokio::test]
async fn a_prepared_route_needs_a_separate_begin_command() {
    for (cloud, command, expected) in [
        (true, Command::RevokeCloudSpeech, false),
        (true, Command::BeginPreparedSession, true),
        (false, Command::End, false),
        (false, Command::BeginPreparedSession, true),
    ] {
        let (owner, child) = tokio::io::duplex(COMMAND_BYTES + 16);
        let (mut reader, mut writer) = tokio::io::split(child);
        let (mut owner_reader, mut owner_writer) = tokio::io::split(owner);
        let prepared = tokio::spawn(async move {
            let event = cloud.then(|| RevocationEvent::new().unwrap());
            await_admission(&mut reader, &mut writer, event.as_ref())
                .await
                .is_ok()
        });
        assert!(matches!(
            read_frame(&mut owner_reader, COMMAND_BYTES).await.unwrap(),
            Some(Observation::Prepared)
        ));
        assert!(!prepared.is_finished());
        send_command(&mut owner_writer, command).await.unwrap();
        assert_eq!(prepared.await.unwrap(), expected);
    }
}

#[tokio::test]
async fn revocation_wins_over_an_already_buffered_cloud_begin() {
    use std::future::Future;

    let event = RevocationEvent::new().unwrap();
    let (owner, child) = tokio::io::duplex(COMMAND_BYTES + 16);
    let (mut reader, mut writer) = tokio::io::split(child);
    let (mut owner_reader, mut owner_writer) = tokio::io::split(owner);
    let admission = await_admission(&mut reader, &mut writer, Some(&event));
    tokio::pin!(admission);
    std::future::poll_fn(|cx| {
        assert!(admission.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert!(matches!(
        read_frame(&mut owner_reader, COMMAND_BYTES).await.unwrap(),
        Some(Observation::Prepared)
    ));
    send_command(&mut owner_writer, Command::BeginPreparedSession)
        .await
        .unwrap();
    event.signal().unwrap();
    assert!(admission.await.is_err());
}

#[tokio::test]
async fn revocation_wins_over_buffered_resume_and_source_retry_without_consuming_end() {
    let event = RevocationEvent::new().unwrap();
    let (mut owner, mut child) = tokio::io::duplex(COMMAND_BYTES + 16);
    send_command(
        &mut owner,
        Command::TogglePause {
            was_paused: true,
            requested_at: Some(10),
            interruption_revision: 1,
        },
    )
    .await
    .unwrap();
    for source in AudioSource::ALL {
        send_command(
            &mut owner,
            Command::ToggleSource {
                source,
                was_paused: true,
                requested_at: Some(11),
                interruption_revision: 1,
            },
        )
        .await
        .unwrap();
    }
    send_command(&mut owner, Command::ResumeMicrophone(1))
        .await
        .unwrap();
    send_command(&mut owner, Command::ResumeSystemAudio(1))
        .await
        .unwrap();
    send_command(&mut owner, Command::End).await.unwrap();
    event.signal().unwrap();
    for _ in 0..5 {
        assert!(matches!(
            receive_control(&mut child, Some(&event)).await.unwrap(),
            Some(Command::RevokeCloudSpeech)
        ));
    }
    assert!(matches!(
        receive_control(&mut child, Some(&event)).await.unwrap(),
        Some(Command::End)
    ));
}

#[test]
fn owned_start_requires_the_panels_explicit_answer_choice() {
    let start = Command::Start(StartRequest {
        revision: [11; 32],
        speech: SpeechStart::Local,
        transcription_only: true,
        revoke_handle: None,
        context: MeetingContext::default(),
        grok_workspace: None,
        plan_nonce: None,
    });
    let mut wire = serde_json::to_value(start).unwrap();
    assert!(matches!(
        serde_json::from_value::<Command>(wire.clone()).unwrap(),
        Command::Start(StartRequest {
            transcription_only: true,
            ..
        })
    ));
    wire["start"]
        .as_object_mut()
        .unwrap()
        .remove("transcription_only");
    assert!(serde_json::from_value::<Command>(wire).is_err());
}

#[tokio::test]
async fn start_wire_preserves_bounded_temporary_context() {
    let max_escaped = "\\\"\n".repeat(MAX_CONTEXT_FIELD_BYTES / 3);
    assert_eq!(max_escaped.len(), MAX_CONTEXT_FIELD_BYTES);
    let (mut owner, mut child) = tokio::io::duplex(COMMAND_BYTES + 8);
    let workspace = Uuid::new_v4();
    for (notes, pinned_facts) in [
        (max_escaped.clone(), max_escaped),
        ("Meeting notes\nДоговорённости".into(), "Факт 🤝".into()),
    ] {
        send_command(
            &mut owner,
            Command::Start(StartRequest {
                revision: [255; 32],
                transcription_only: false,
                speech: SpeechStart::ConfirmedCloud {
                    consent_digest: [255; 32],
                },
                revoke_handle: Some(u64::MAX),
                context: MeetingContext {
                    notes: notes.clone(),
                    pinned_facts: pinned_facts.clone(),
                },
                grok_workspace: Some(workspace),
                plan_nonce: None,
            }),
        )
        .await
        .unwrap();
        let Some(Command::Start(StartRequest {
            context,
            grok_workspace,
            ..
        })) = read_frame(&mut child, COMMAND_BYTES).await.unwrap()
        else {
            panic!("expected a Windows meeting Start");
        };
        validate_context(&context).unwrap();
        assert_eq!(context.notes, notes);
        assert_eq!(context.pinned_facts, pinned_facts);
        assert_eq!(grok_workspace, Some(workspace));
    }
}

#[test]
fn start_context_preserves_empty_fields_and_rejects_invalid_input() {
    assert!(validate_context(&MeetingContext::default()).is_ok());
    for invalid in [
        "x".repeat(MAX_CONTEXT_FIELD_BYTES + 1),
        "null\0control".into(),
        "carriage\rreturn".into(),
        "tab\tcontrol".into(),
    ] {
        assert!(validate_context(&MeetingContext {
            notes: invalid.clone(),
            pinned_facts: String::new(),
        })
        .is_err());
        assert!(validate_context(&MeetingContext {
            notes: String::new(),
            pinned_facts: invalid,
        })
        .is_err());
    }
}

#[tokio::test]
async fn the_command_wire_preserves_questions_and_generation_ids() {
    let (mut sender, mut receiver) = tokio::io::duplex(COMMAND_BYTES + 8);
    let question = "\"".repeat(QUESTION_BYTES - 2) + "\na";
    assert!(valid_question(&question));
    assert!(!valid_question(&(question.clone() + "a")));
    assert!(!valid_question("invalid\0control"));
    send_command(
        &mut sender,
        Command::Ask {
            question: question.clone(),
        },
    )
    .await
    .unwrap();
    let sent = read_frame::<Command>(&mut receiver, COMMAND_BYTES)
        .await
        .unwrap();
    assert!(matches!(sent, Some(Command::Ask { question: text }) if text == question));

    let generation = GenerationId::new();
    send_command(&mut sender, Command::StopAnswer { generation })
        .await
        .unwrap();
    let stop = read_frame::<Command>(&mut receiver, COMMAND_BYTES)
        .await
        .unwrap();
    assert!(matches!(stop, Some(Command::StopAnswer { generation: id }) if id == generation));

    send_command(&mut sender, Command::RetryAnswer { generation })
        .await
        .unwrap();
    let retry = read_frame::<Command>(&mut receiver, COMMAND_BYTES)
        .await
        .unwrap();
    assert!(matches!(retry, Some(Command::RetryAnswer { generation: id }) if id == generation));

    for edit in [
        freely_app::AnswerEdit::Freeze,
        freely_app::AnswerEdit::Unfreeze,
        freely_app::AnswerEdit::Detailed,
        freely_app::AnswerEdit::Clear,
    ] {
        send_command(&mut sender, Command::EditAnswer { generation, edit })
            .await
            .unwrap();
        assert!(matches!(
            receive_control(&mut receiver, None).await.unwrap(),
            Some(Command::EditAnswer { generation: id, edit: received })
                if id == generation && received == edit
        ));
    }

    for source in AudioSource::ALL {
        send_command(
            &mut sender,
            Command::ToggleSource {
                source,
                was_paused: true,
                requested_at: Some(14),
                interruption_revision: 3,
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            receive_control(&mut receiver, None).await.unwrap(),
            Some(Command::ToggleSource {
                source: received,
                was_paused: true,
                requested_at: Some(14),
                interruption_revision: 3,
            }) if source == received
        ));
    }
    send_command(&mut sender, Command::ResumeMicrophone(3))
        .await
        .unwrap();
    assert!(matches!(
        read_frame::<Command>(&mut receiver, COMMAND_BYTES)
            .await
            .unwrap(),
        Some(Command::ResumeMicrophone(3))
    ));
    assert_eq!(
        serde_json::to_value(Command::ResumeMicrophone(3)).unwrap(),
        serde_json::json!({"resume_microphone": 3})
    );
    send_command(&mut sender, Command::ResumeSystemAudio(4))
        .await
        .unwrap();
    assert!(matches!(
        read_frame::<Command>(&mut receiver, COMMAND_BYTES)
            .await
            .unwrap(),
        Some(Command::ResumeSystemAudio(4))
    ));
}
