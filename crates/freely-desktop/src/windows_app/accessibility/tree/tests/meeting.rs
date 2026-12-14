use super::*;
use crate::windows_app::accessibility::readable_answer_text;
use crate::windows_app::accessibility::EndDialog;
use freely_app::AnswerRetry;
use freely_core::{
    AnswerLifecycle, AnswerPresentation, AnswerState, GenerationId, GenerationIdentity,
    QuestionState, SessionEpoch, SessionPhase,
};
use freely_desktop::answer_actions::AnswerAction;

#[test]
fn partial_answer_remains_readable_after_streaming_stops() {
    let scope = Scope::Meeting(expanded_meeting());
    let samples = |answer: &AnswerState| {
        let mut samples = empty_samples();
        samples[Target::Answer as usize] = readable_answer_text(answer).map(|text| Sample {
            bounds: Rect::new(1., 2., 120., 22.),
            label: "Answer".into(),
            value: Some(text.to_owned()),
        });
        samples
    };

    for ending in [AnswerLifecycle::Interrupted, AnswerLifecycle::Cancelled] {
        let question = QuestionState::manual("How do we know?");
        let identity = GenerationIdentity {
            session_epoch: SessionEpoch::new(1),
            generation_id: GenerationId::from_uuid(Uuid::new_v4()),
            question_id: question.id,
            question_revision: question.revision,
        };
        let mut presentation = AnswerPresentation::default();
        presentation.begin(identity, question);
        assert!(presentation.append(" ", identity));
        let mut published = Published::default();
        published.update(
            Some(scope.clone()),
            samples(presentation.displayed().unwrap()),
        );
        let answer_id = Target::Answer.id(published.generation);
        assert!(published
            .tree()
            .nodes
            .iter()
            .all(|(id, _)| *id != answer_id));

        for delta in ["Measure", " twice."] {
            assert!(presentation.append(delta, identity));
            published.update(
                Some(scope.clone()),
                samples(presentation.displayed().unwrap()),
            );
            let tree = published.tree();
            let node = &tree
                .nodes
                .iter()
                .find(|(id, _)| *id == answer_id)
                .unwrap()
                .1;
            assert_eq!(
                node.value(),
                Some(presentation.displayed().unwrap().text.as_str())
            );
            assert_eq!(node.role(), Role::Label);
            assert!(node.live().is_none());
            assert!(!node.supports_action(Action::Click));
            assert_eq!(tree.focus, ROOT);
        }

        assert!(presentation.finish(identity, ending, None, None));
        published.update(
            Some(scope.clone()),
            samples(presentation.displayed().unwrap()),
        );
        let tree = published.tree();
        let node = &tree
            .nodes
            .iter()
            .find(|(id, _)| *id == answer_id)
            .unwrap()
            .1;
        assert_eq!(node.value(), Some(" Measure twice."));
        assert!(published.update(None, empty_samples()));
        assert_eq!(published.tree().nodes.len(), 1);
    }
}

#[test]
fn compact_audio_and_elapsed_text_are_read_only_and_keep_their_node_ids() {
    let scope = Scope::Meeting(MeetingScope {
        compact: true,
        can_invoke: false,
        ..expanded_meeting()
    });
    let samples = |elapsed: &str| {
        let mut samples = empty_samples();
        for (target, label, value) in [
            (Target::CompactElapsedTime, "Elapsed time", Some(elapsed)),
            (Target::CompactMicrophone, "Microphone · No audio", None),
            (
                Target::CompactComputerAudio,
                "Computer audio",
                Some("Meeting app · Low level"),
            ),
        ] {
            samples[target as usize] = Some(Sample {
                bounds: Rect::new(1., 2., 120., 22.),
                label: label.into(),
                value: value.map(str::to_owned),
            });
        }
        samples
    };
    let mut published = Published::default();
    published.update(Some(scope.clone()), samples("12:48"));
    let generation = published.generation;
    published.update(Some(scope.clone()), samples("12:49"));
    assert_eq!(published.generation, generation);

    let tree = published.tree();
    for (target, text) in [
        (Target::CompactElapsedTime, "12:49"),
        (Target::CompactMicrophone, "Microphone · No audio"),
        (Target::CompactComputerAudio, "Meeting app · Low level"),
    ] {
        let id = target.id(generation);
        let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert_eq!(node.role(), Role::Label);
        assert_eq!(node.value(), Some(text));
        assert!(!node.supports_action(Action::Click));
        assert_eq!(published.invoke(id, &scope), None);
    }
}

#[test]
fn meeting_panel_buttons_follow_the_current_layout_and_session() {
    let meeting = MeetingScope {
        compact: true,
        can_invoke: false,
        ..expanded_meeting()
    };
    let compact = Scope::Meeting(meeting.clone());
    let expanded = Scope::Meeting(MeetingScope {
        compact: false,
        ..meeting.clone()
    });
    let suspended = Scope::Meeting(MeetingScope {
        can_control_panel: false,
        ..meeting.clone()
    });
    let other_meeting = Scope::Meeting(MeetingScope {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        ..meeting
    });
    let end_dialog = Scope::EndDialog(EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        generation: 1,
        saving: false,
        transcript_available: false,
        summary: None,
    });
    let samples = |target| one_sample(target, "Meeting control", Rect::new(1., 2., 8., 9.));
    let mut published = Published::default();
    for (target, scope, other_layout) in [
        (Target::ExpandMeeting, &compact, &expanded),
        (Target::CollapseMeeting, &expanded, &compact),
        (Target::OfferEndMeeting, &expanded, &compact),
    ] {
        assert!(published.update(Some(scope.clone()), samples(target)));
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, scope),
            Some(Invocation::MeetingPanel(target))
        );
        for stale in [other_layout, &suspended, &other_meeting, &end_dialog] {
            assert_eq!(published.invoke(id, stale), None);
        }
        published.update(Some(other_layout.clone()), empty_samples());
        published.update(Some(scope.clone()), samples(target));
        assert_eq!(published.invoke(id, scope), None);
    }
}

#[test]
fn answer_buttons_never_stop_edit_or_retry_a_different_generation() {
    let session = Uuid::new_v4();
    let current = GenerationId::new();
    let replacement = GenerationId::new();
    let scope = |id, retry: Option<AnswerRetry>| {
        Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(session),
            pause_phase: Some(SessionPhase::Running),
            answer_controls: AnswerControls {
                stop: retry.is_none().then_some(id),
                retry,
                ..Default::default()
            },
            answer_actions: vec![(AnswerAction::Copy, id), (AnswerAction::Clear, id)],
            ..expanded_meeting()
        })
    };
    for (target, action) in [
        (Target::StopAnswer, Invocation::StopAnswer(current)),
        (
            Target::CopyAnswer,
            Invocation::EditAnswer(AnswerAction::Copy, current),
        ),
        (
            Target::ClearAnswer,
            Invocation::EditAnswer(AnswerAction::Clear, current),
        ),
        (
            Target::RetryAnswer,
            Invocation::RetryAnswer(AnswerRetry::Text(current)),
        ),
    ] {
        let retry = target == Target::RetryAnswer;
        let active = scope(current, retry.then_some(AnswerRetry::Text(current)));
        let next = scope(replacement, retry.then_some(AnswerRetry::Text(replacement)));
        let sample = || one_sample(target, "Answer", Rect::new(1., 3., 8., 16.));
        let mut published = Published::default();
        published.update(Some(active.clone()), sample());
        let id = target.id(published.generation);
        assert_eq!(published.invoke(id, &active), Some(action));
        assert_eq!(published.invoke(id, &next), None);
        if retry {
            assert_eq!(
                published.invoke(id, &scope(current, Some(AnswerRetry::Screen(current)))),
                None
            );
        }
        published.update(Some(next.clone()), sample());
        assert_eq!(published.invoke(id, &next), None);
    }
}

#[test]
fn transcript_rows_announce_only_this_frames_ordered_excerpt() {
    let mut samples = empty_samples();
    let target = Target::Transcript;
    let slot = &mut samples[target as usize];
    for (y, row) in [(1., "First"), (5., "Audio gap"), (9., "Interim")] {
        record_sample(
            slot,
            target,
            Sample {
                bounds: Rect::new(1., y, 20., y + 4.),
                label: "Transcript".into(),
                value: Some(row.into()),
            },
        );
    }
    let sample = slot.as_ref().unwrap();
    assert_eq!(sample.value.as_deref(), Some("First\nAudio gap\nInterim"));
    assert_eq!(sample.bounds, Rect::new(1., 1., 20., 13.));
}

#[test]
fn next_answer_language_invoke_expires_with_the_session_or_rendered_choice() {
    let meeting = MeetingScope {
        can_invoke: false,
        next_answer_language: Some("English".into()),
        ..expanded_meeting()
    };
    let visible = Scope::Meeting(meeting.clone());
    let target = Target::NextAnswerLanguageRussian;
    let samples = || {
        one_sample(
            target,
            "Answer in Russian next meeting",
            Rect::new(1., 2., 180., 24.),
        )
    };
    let mut published = Published::default();
    published.update(Some(visible.clone()), samples());
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &visible),
        Some(Invocation::AnswerLanguage {
            owner: AnswerLanguageOwner::Meeting(meeting.identity.session().unwrap()),
            expected: "English".into(),
            selected: "Russian",
        }),
    );

    let other = Scope::Meeting(MeetingScope {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        ..meeting.clone()
    });
    let closed = Scope::Meeting(MeetingScope {
        compact: true,
        next_answer_language: None,
        ..meeting.clone()
    });
    let changed = Scope::Meeting(MeetingScope {
        next_answer_language: Some("Russian".into()),
        ..meeting
    });
    assert_eq!(published.invoke(id, &other), None);
    assert_eq!(published.invoke(id, &closed), None);
    assert_eq!(published.invoke(id, &changed), None);
    published.update(Some(changed), samples());
    assert_eq!(published.invoke(id, &visible), None);
    published.update(Some(visible.clone()), samples());
    assert_eq!(published.invoke(id, &visible), None);
}

#[test]
fn next_whisper_language_invocation_retires_hidden_or_changed_controls() {
    use freely_storage::DesktopLocalSpeechModel;

    let selection = WhisperLanguageSelection {
        model: DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        },
        language: "en-US".into(),
    };
    let meeting = MeetingScope {
        can_invoke: false,
        next_whisper_language: Some(selection.clone()),
        ..expanded_meeting()
    };
    let visible = Scope::Meeting(meeting.clone());
    let target = Target::WhisperLanguageRussian;
    let samples = || {
        one_sample(
            target,
            "Whisper language · Russian",
            Rect::new(1., 2., 180., 24.),
        )
    };
    let mut published = Published::default();
    published.update(Some(visible.clone()), samples());
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &visible),
        Some(Invocation::NextWhisperLanguage {
            session: meeting.identity.session().unwrap(),
            expected: selection.clone(),
            selected: "ru",
        }),
    );
    let changed_language = Scope::Meeting(MeetingScope {
        next_whisper_language: Some(WhisperLanguageSelection {
            language: "en".into(),
            ..selection
        }),
        ..meeting.clone()
    });
    let other = Scope::Meeting(MeetingScope {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        ..meeting.clone()
    });
    let ineligible = Scope::Meeting(MeetingScope {
        next_whisper_language: None,
        ..meeting
    });
    assert_eq!(published.invoke(id, &changed_language), None);
    assert_eq!(published.invoke(id, &other), None);
    assert_eq!(published.invoke(id, &ineligible), None);

    published.update(Some(changed_language), samples());
    published.update(Some(visible.clone()), samples());
    assert_eq!(published.invoke(id, &visible), None);

    let id = target.id(published.generation);
    published.update(Some(visible.clone()), empty_samples());
    published.update(Some(visible.clone()), samples());
    assert_eq!(published.invoke(id, &visible), None);
    assert!(published
        .invoke(target.id(published.generation), &visible)
        .is_some());
}

#[test]
fn end_dialog_controls_require_the_current_session_and_confirmation() {
    let dialog = EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        generation: 1,
        saving: false,
        transcript_available: true,
        summary: Some(GenerationId::new()),
    };
    let initial = Scope::EndDialog(dialog.clone());
    let renewed = Scope::EndDialog(EndDialog {
        generation: 2,
        ..dialog.clone()
    });
    let different = Scope::EndDialog(EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        ..dialog
    });
    for (target, invocation) in [
        (Target::EndWithoutSaving, Invocation::EndWithoutSaving),
        (Target::ContinueMeeting, Invocation::ContinueMeeting),
        (
            Target::EndSaveTranscriptText,
            Invocation::SaveMeetingFile {
                kind: MeetingFile::Transcript,
                markdown: false,
            },
        ),
        (
            Target::EndSaveTranscriptMarkdown,
            Invocation::SaveMeetingFile {
                kind: MeetingFile::Transcript,
                markdown: true,
            },
        ),
        (
            Target::EndSaveSummaryText,
            Invocation::SaveMeetingFile {
                kind: MeetingFile::Summary,
                markdown: false,
            },
        ),
        (
            Target::EndSaveSummaryMarkdown,
            Invocation::SaveMeetingFile {
                kind: MeetingFile::Summary,
                markdown: true,
            },
        ),
    ] {
        let samples = || one_sample(target, "End dialog action", Rect::new(1., 2., 8., 9.));
        let mut published = Published::default();
        assert!(published.update(Some(initial.clone()), samples()));
        let original = target.id(published.generation);
        assert_eq!(published.invoke(original, &initial), Some(invocation));
        assert_eq!(published.invoke(original, &different), None);
        assert_eq!(published.invoke(original, &renewed), None);
        assert!(published.update(Some(renewed.clone()), samples()));
        assert_eq!(published.invoke(original, &renewed), None);
    }
}

#[test]
fn end_dialog_rejects_a_missing_or_replaced_summary() {
    let dialog = EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        generation: 1,
        saving: false,
        transcript_available: true,
        summary: Some(GenerationId::new()),
    };
    let available = Scope::EndDialog(dialog.clone());
    let replaced = Scope::EndDialog(EndDialog {
        summary: Some(GenerationId::new()),
        ..dialog.clone()
    });
    let unavailable = Scope::EndDialog(EndDialog {
        summary: None,
        ..dialog
    });
    let target = Target::EndSaveSummaryText;
    let samples = || one_sample(target, "Save summary as TXT", Rect::new(1., 2., 8., 9.));
    let mut published = Published::default();
    published.update(Some(available), samples());
    let first = target.id(published.generation);
    assert_eq!(published.invoke(first, &replaced), None);
    published.update(Some(replaced.clone()), samples());
    assert_eq!(published.invoke(first, &replaced), None);
    assert!(published
        .invoke(target.id(published.generation), &replaced)
        .is_some());
    assert_eq!(
        published.invoke(target.id(published.generation), &unavailable),
        None
    );
    published.update(Some(unavailable.clone()), samples());
    assert_eq!(
        published.invoke(target.id(published.generation), &unavailable),
        None
    );
}

#[test]
fn end_dialog_cannot_invoke_actions_during_save() {
    let scope = Scope::EndDialog(EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        generation: 1,
        saving: true,
        transcript_available: true,
        summary: Some(GenerationId::new()),
    });
    assert!(scope.invocation(Target::EndWithoutSaving).is_none());
    assert!(scope.invocation(Target::EndSaveSummaryText).is_none());
}
