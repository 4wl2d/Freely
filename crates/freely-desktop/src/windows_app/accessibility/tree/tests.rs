use super::*;
use crate::windows_app::accessibility::{setup, MeetingIdentity, MeetingScope};
use crate::windows_app::{
    AnswerLanguageOwner, MeetingFile, SourceAction, WhisperLanguageSelection,
};
use freely_app::{AnswerControls, QuickAction};
use std::sync::Arc;
use uuid::Uuid;

mod audio;
mod meeting;
mod privacy;
mod reading;
mod settings;
mod state;

fn expanded_meeting() -> MeetingScope {
    MeetingScope {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        compact: false,
        can_invoke: true,
        can_control_panel: true,
        interruption_revision: 0,
        pause_phase: None,
        cloud_revoke_phase: None,
        confirm_stop_cloud: false,
        can_send: false,
        notice: None,
        saved_file: false,
        prepare_display_privacy: false,
        preferences_open: false,
        microphone: None,
        computer_audio: None,
        answer_controls: AnswerControls::default(),
        answer_actions: Vec::new(),
        next_answer_language: None,
        next_whisper_language: None,
    }
}

fn one_sample(target: Target, label: &str, bounds: Rect) -> [Option<Sample>; NODE_COUNT] {
    let mut samples = empty_samples();
    samples[target as usize] = Some(Sample {
        bounds,
        label: label.to_owned(),
        value: None,
        state: State::default(),
    });
    samples
}

#[test]
fn quick_actions_expire_on_layout_changes_interruptions_and_disabled_controls() {
    let meeting = expanded_meeting();
    let active = Scope::Meeting(meeting.clone());
    let mut published = Published::default();
    let samples = || one_sample(Target::Hint, "Hint", Rect::new(0., 0., 48., 16.));
    published.update(Some(active.clone()), samples());
    let hint = Target::Hint.id(published.generation);
    assert!(published.invoke(hint, &active).is_some());
    for stale in [
        MeetingScope {
            compact: true,
            ..meeting.clone()
        },
        MeetingScope {
            interruption_revision: 1,
            ..meeting.clone()
        },
        MeetingScope {
            can_control_panel: false,
            ..meeting.clone()
        },
    ] {
        assert_eq!(published.invoke(hint, &Scope::Meeting(stale)), None);
    }
    let disabled = Scope::Meeting(MeetingScope {
        can_invoke: false,
        ..meeting
    });
    published.update(Some(disabled.clone()), samples());
    assert!(!published.tree().nodes[0].1.supports_action(Action::Click));
    assert_eq!(published.invoke(hint, &disabled), None);
    published.update(Some(active.clone()), samples());
    assert_eq!(published.invoke(hint, &active), None);
}

#[test]
fn unknown_root_and_out_of_range_nodes_are_ignored() {
    let scope = Scope::Meeting(expanded_meeting());
    let mut published = Published::default();
    published.update(Some(scope.clone()), empty_samples());
    for invalid in [
        ROOT,
        node_id(published.generation, NODE_COUNT),
        NodeId(u64::MAX),
    ] {
        assert_eq!(published.invoke(invalid, &scope), None);
    }
}

#[test]
fn identical_uia_labels_cannot_retarget_a_screen_or_presentation_approval() {
    use crate::windows_app::presentation::Action as Present;
    use crate::windows_app::screen_context::{Action as Screen, ReviewAction};
    let scope = Scope::Meeting(expanded_meeting());
    let mut published = Published::default();
    published.update(Some(scope.clone()), empty_samples());
    let frames = || {
        Choice::Screen(Screen::Approve(
            freely_core::VisualSnapshotId::new(),
            ReviewAction::Automatic,
        ))
    };
    let windows = || Choice::Presentation(Present::Start(Uuid::new_v4(), 0));
    let close_picker = || Choice::Presentation(Present::Close(Uuid::new_v4()));
    let refresh_picker = || Choice::Presentation(Present::Refresh(Uuid::new_v4()));
    for (first, replacement) in [
        (frames(), frames()),
        (windows(), windows()),
        (close_picker(), close_picker()),
        (refresh_picker(), refresh_picker()),
    ] {
        let row = |choice| {
            vec![(
                Some(choice),
                Sample {
                    bounds: Rect::new(20., 40., 120., 80.),
                    label: "Approve".to_owned(),
                    value: None,
                    state: State::default(),
                },
            )]
        };
        published.update_choices(row(first.clone()));
        let control = published.tree().nodes[0].0;
        assert_eq!(
            published.invoke(control, &scope),
            Some(Invocation::Choice(first))
        );
        assert_eq!(
            published.invoke(control, &Scope::Meeting(expanded_meeting())),
            None
        );
        published.update_choices(row(replacement.clone()));
        assert_eq!(published.invoke(control, &scope), None);
        let current = published.tree().nodes[0].0;
        assert_eq!(
            published.invoke(current, &scope),
            Some(Invocation::Choice(replacement))
        );
        published.update_choices(Vec::new());
        assert_eq!(published.invoke(current, &scope), None);
    }
}

#[test]
fn remembered_uia_action_cannot_invoke_after_hide_or_session_change() {
    let meeting = expanded_meeting();
    let scope = Scope::Meeting(meeting.clone());
    let invoke_hint = Some(Invocation::Meeting {
        compact: false,
        action: QuickAction::Hint,
    });
    let hint = || {
        let mut samples = empty_samples();
        samples[Target::Hint as usize] = Some(Sample {
            bounds: Rect::new(1., 2., 8., 9.),
            label: "Hint".to_owned(),
            value: None,
            state: State::default(),
        });
        samples
    };
    let mut published = Published::default();
    assert!(published.update(Some(scope.clone()), hint()));
    let action = Target::Hint.id(published.generation);
    assert_eq!(published.invoke(action, &scope), invoke_hint);
    let new_scope = Scope::Meeting(MeetingScope {
        identity: MeetingIdentity::Session(Uuid::new_v4()),
        ..meeting
    });
    assert_eq!(published.invoke(action, &new_scope), None);
    assert!(published.update(None, empty_samples()));
    assert_eq!(published.tree().nodes.len(), 1);
    assert_eq!(published.invoke(action, &scope), None);
    assert!(published.update(Some(scope.clone()), hint()));
    assert_eq!(published.invoke(action, &scope), None);
    assert_eq!(
        published.invoke(Target::Hint.id(published.generation), &scope),
        invoke_hint,
    );
}
