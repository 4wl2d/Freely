use super::*;
use crate::windows_app::accessibility::readable_answer_text;
use crate::windows_app::accessibility::EndDialog;
use crate::windows_app::meeting_layout::{EndCopy, Step, Tab};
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
            state: State::default(),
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
                "Meeting audio",
                Some("Meeting app · Low level"),
            ),
        ] {
            samples[target as usize] = Some(Sample {
                bounds: Rect::new(1., 2., 120., 22.),
                label: label.into(),
                value: value.map(str::to_owned),
                state: State::default(),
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
        copy: EndCopy::Nothing,
        plain_text: false,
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
fn dismiss_on_a_meeting_notice_is_bound_to_the_notice_it_was_drawn_for() {
    let refused = "There is not enough finalized conversation for this action yet.";
    // One meeting throughout: only the message changes.
    let meeting = expanded_meeting();
    let shown = |notice: Option<(&str, u64)>| {
        Scope::Meeting(MeetingScope {
            notice: notice.map(|(error, refusals)| (error.to_owned(), refusals)),
            ..meeting.clone()
        })
    };
    let drawn = shown(Some((refused, 2)));
    let target = Target::DismissMeetingNotice;
    let samples = || one_sample(target, "Dismiss", Rect::new(1., 2., 8., 9.));
    let mut published = Published::default();
    assert!(published.update(Some(drawn.clone()), samples()));
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &drawn),
        Some(Invocation::DismissMeetingNotice((refused.to_owned(), 2)))
    );
    // A refusal that arrived just before the press, even with the same
    // words, or another message, is not hidden by a press painted for the
    // older one; with no message there is nothing to dismiss.
    for stale in [
        shown(Some((refused, 3))),
        shown(Some(("Another message", 2))),
        shown(None),
    ] {
        assert_eq!(published.invoke(id, &stale), None);
    }
    assert_eq!(shown(None).invocation(target), None);
    // Repainted for the newer refusal, Dismiss carries that one.
    let newer = shown(Some((refused, 3)));
    assert!(published.update(Some(newer.clone()), samples()));
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &newer),
        Some(Invocation::DismissMeetingNotice((refused.to_owned(), 3)))
    );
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
                state: State::default(),
            },
        );
    }
    let sample = slot.as_ref().unwrap();
    assert_eq!(sample.value.as_deref(), Some("First\nAudio gap\nInterim"));
    assert_eq!(sample.bounds, Rect::new(1., 1., 20., 13.));
}

/// The page reads where it is drawn, so the answer's tools follow the line
/// that says who asked, and every visible turn joins one transcript.
#[test]
fn the_meeting_reads_top_to_bottom_with_one_transcript() {
    let scope = Scope::Meeting(expanded_meeting());
    assert!(scope.reads_in_paint_order());
    let mut samples = empty_samples();
    let mut choices = Vec::new();
    let mut top = 0.;
    let mut fixed = |target, label: &str, value: Option<&str>| {
        top += 20.;
        let sample = Sample {
            bounds: Rect::new(0., top, 200., top + 16.),
            label: label.to_owned(),
            value: value.map(str::to_owned),
            state: State::default(),
        };
        record_fixed(&mut samples, &mut choices, true, target, sample);
    };
    fixed(Target::Hint, "Hint", None);
    fixed(Target::Transcript, "Transcript", Some("Others: Ready?"));
    fixed(Target::Transcript, "Transcript", Some("You: Yes."));
    fixed(Target::CompactElapsedTime, "04:53", None);
    let mut published = Published::default();
    published.update(Some(scope), samples);
    published.update_choices(choices);
    let read: Vec<_> = published
        .tree()
        .nodes
        .iter()
        .filter(|(id, _)| *id != ROOT)
        .filter_map(|(_, node)| Some((node.label()?.to_owned(), node.value().map(str::to_owned))))
        .collect();
    assert_eq!(read.len(), 3, "{read:?}");
    assert_eq!(read[0].0, "Hint");
    assert_eq!(read[1].1.as_deref(), Some("Others: Ready?\nYou: Yes."));
    assert!(read[2].0.contains("04:53") || read[2].1.as_deref() == Some("04:53"));
}

#[test]
fn a_step_of_the_meeting_ends_with_its_session_and_its_layout() {
    let meeting = expanded_meeting();
    let session = meeting.identity.clone();
    let drawn = Scope::Meeting(meeting.clone());
    let mut published = Published::default();
    published.update(Some(drawn.clone()), empty_samples());
    let step = Choice::Meeting(Step::ShowTab(Tab::Transcript));
    published.update_choices(vec![(
        Some(step.clone()),
        Sample {
            bounds: Rect::new(1., 1., 80., 28.),
            label: "Transcript".into(),
            value: None,
            state: State::default(),
        },
    )]);
    let id = published.tree().nodes[0].0;
    assert_eq!(
        published.invoke(id, &drawn),
        Some(Invocation::Choice(step.clone()))
    );
    for later in [
        MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..meeting.clone()
        },
        MeetingScope {
            compact: true,
            ..meeting.clone()
        },
        MeetingScope {
            can_control_panel: false,
            ..meeting.clone()
        },
    ] {
        assert_eq!(published.invoke(id, &Scope::Meeting(later)), None);
    }
    // The End page asks for the summary and keeps the privacy switch, and
    // offers nothing else of the meeting.
    let end = |saving| {
        Scope::EndDialog(EndDialog {
            identity: session.clone(),
            generation: 1,
            saving,
            transcript_available: true,
            summary: None,
            copy: EndCopy::Transcript,
            plain_text: false,
        })
    };
    let write = Choice::Meeting(Step::WriteSummary);
    let privacy = Choice::Privacy(crate::windows_app::capture_privacy::Status {
        enabled: true,
        failed: false,
    });
    for choice in [write, privacy] {
        assert!(choice.allowed(&end(false), &end(false)));
        assert!(!choice.allowed(&end(true), &end(true)));
        assert!(!choice.allowed(&end(false), &Scope::Meeting(meeting.clone())));
    }
    assert!(!step.allowed(&end(false), &end(false)));
}

/// The strip has one line. It offers what belongs to the answer or the
/// message on it, and nothing that only the panel shows.
#[test]
fn the_strip_offers_only_what_its_line_shows() {
    let session = Uuid::new_v4();
    let answer = GenerationId::new();
    let strip = MeetingScope {
        identity: MeetingIdentity::Session(session),
        compact: true,
        pause_phase: Some(SessionPhase::Running),
        notice: Some(("Too early".into(), 3)),
        answer_controls: AnswerControls {
            stop: Some(answer),
            retry: Some(AnswerRetry::Text(answer)),
            ..Default::default()
        },
        answer_actions: vec![(AnswerAction::Copy, answer), (AnswerAction::Clear, answer)],
        ..expanded_meeting()
    };
    let scope = Scope::Meeting(strip);
    for target in [
        Target::StopAnswer,
        Target::RetryAnswer,
        Target::CopyAnswer,
        Target::DismissMeetingNotice,
        Target::ExpandMeeting,
    ] {
        assert!(scope.invocation(target).is_some(), "{target:?}");
    }
    for target in [
        Target::ClearAnswer,
        Target::SendQuestion,
        Target::DismissSavedFile,
        Target::OpenMeetingPreferences,
    ] {
        assert_eq!(scope.invocation(target), None, "{target:?}");
    }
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
        copy: EndCopy::Nothing,
        plain_text: false,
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
fn end_dialog_choices_retire_the_primary_painted_for_another_choice() {
    let dialog = EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        generation: 1,
        saving: false,
        transcript_available: true,
        summary: None,
        copy: EndCopy::Nothing,
        plain_text: false,
    };
    let nothing = Scope::EndDialog(dialog.clone());
    let transcript = Scope::EndDialog(EndDialog {
        copy: EndCopy::Transcript,
        ..dialog.clone()
    });
    let plain = Scope::EndDialog(EndDialog {
        copy: EndCopy::Transcript,
        plain_text: true,
        ..dialog.clone()
    });
    for (target, invocation) in [
        (
            Target::EndKeepTranscript,
            Some(Invocation::EndCopy(EndCopy::Transcript)),
        ),
        // Summary stays visible but cannot be chosen until one exists.
        (Target::EndKeepSummary, None),
        (
            Target::EndKeepNothing,
            Some(Invocation::EndCopy(EndCopy::Nothing)),
        ),
        // Without a file there is no format to choose.
        (Target::EndFormatMarkdown, None),
        (Target::EndFormatText, None),
    ] {
        assert_eq!(nothing.invocation(target), invocation, "{target:?}");
    }
    assert_eq!(
        transcript.invocation(Target::EndFormatText),
        Some(Invocation::EndFormat { markdown: false })
    );
    // What becomes of the call is read after the name of the choice.
    let mut samples = one_sample(
        Target::EndKeepNothing,
        "Don't save",
        Rect::new(1., 2., 8., 9.),
    );
    let sample = samples[Target::EndKeepNothing as usize].as_mut().unwrap();
    sample.value = Some("Everything from this meeting is deleted".into());
    let mut published = Published::default();
    published.update(Some(nothing.clone()), samples);
    let node = &published.tree().nodes[0].1;
    assert_eq!(node.label(), Some("Don't save"));
    assert_eq!(
        node.description(),
        Some("Everything from this meeting is deleted")
    );
    // "End meeting" painted while Don't save was chosen must not end the
    // meeting without a copy once the user has chosen Transcript.
    let mut published = Published::default();
    let end = Target::EndWithoutSaving;
    published.update(
        Some(nothing.clone()),
        one_sample(end, "End meeting", Rect::new(1., 2., 8., 9.)),
    );
    let painted = end.id(published.generation);
    assert_eq!(
        published.invoke(painted, &nothing),
        Some(Invocation::EndWithoutSaving)
    );
    assert_eq!(published.invoke(painted, &transcript), None);
    // The same holds for a format change under "Save and end".
    let save = Target::EndSaveTranscriptMarkdown;
    published.update(
        Some(transcript.clone()),
        one_sample(save, "Save and end", Rect::new(1., 2., 8., 9.)),
    );
    let painted = save.id(published.generation);
    assert!(published.invoke(painted, &transcript).is_some());
    assert_eq!(published.invoke(painted, &plain), None);
}

#[test]
fn end_dialog_rejects_a_missing_or_replaced_summary() {
    let dialog = EndDialog {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        generation: 1,
        saving: false,
        transcript_available: true,
        summary: Some(GenerationId::new()),
        copy: EndCopy::Nothing,
        plain_text: false,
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
        copy: EndCopy::Nothing,
        plain_text: false,
    });
    assert!(scope.invocation(Target::EndWithoutSaving).is_none());
    assert!(scope.invocation(Target::EndSaveSummaryText).is_none());
}
