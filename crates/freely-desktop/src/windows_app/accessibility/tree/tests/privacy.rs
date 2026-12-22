use super::*;
use crate::windows_app::capture_privacy::Status;
use freely_core::SessionPhase;

fn button(choice: Choice) -> Vec<(Option<Choice>, Sample)> {
    vec![(
        Some(choice),
        Sample {
            bounds: Rect::new(1., 1., 100., 30.),
            label: "Control".into(),
            value: None,
            state: State::default(),
        },
    )]
}

#[test]
fn a_privacy_toggle_never_retargets_a_replaced_window_or_request() {
    for scope in [
        Scope::PrivacyOnly,
        Scope::Setup(Box::new(setup::Scope::fixture(None, true))),
        Scope::Meeting(expanded_meeting()),
        Scope::Meeting(MeetingScope {
            compact: true,
            ..expanded_meeting()
        }),
    ] {
        let mut published = Published::default();
        let off = Choice::Privacy(Status::default());
        let failed = Status {
            enabled: true,
            failed: true,
        };
        published.update(Some(scope.clone()), empty_samples());
        published.update_choices(button(off.clone()));
        let enable = published.tree().nodes[0].0;
        assert_eq!(
            published.invoke(enable, &scope),
            Some(Invocation::Choice(off))
        );
        assert_eq!(
            published.invoke(enable, &Scope::Meeting(expanded_meeting())),
            None
        );
        assert_eq!(published.invoke(enable, &Scope::Actions), None);
        published.update_choices(button(Choice::Privacy(failed)));
        assert_eq!(published.invoke(enable, &scope), None);
        let disable = published.tree().nodes[0].0;
        let retry = Choice::RetryPrivacy(failed);
        published.update_choices(button(retry.clone()));
        assert_eq!(published.invoke(disable, &scope), None);
        assert_eq!(
            published.invoke(published.tree().nodes[0].0, &scope),
            Some(Invocation::Choice(retry))
        );
    }
}

#[test]
fn private_setup_editors_expose_only_the_global_switch_and_its_status() {
    let mut published = Published::default();
    let toggle = Choice::Privacy(Status::default());
    let mut samples = empty_samples();
    let sample = || button(toggle.clone()).pop().unwrap().1;
    samples[Target::StartMeeting as usize] = Some(sample());
    samples[Target::PrivacyStatus as usize] = Some(sample());
    published.update(Some(Scope::PrivacyOnly), samples);
    let mut choices = button(Choice::Menu(Uuid::new_v4(), 0));
    choices.extend(button(toggle.clone()));
    published.update_choices(choices);
    let tree = published.tree();
    assert_eq!(tree.nodes.len(), 3); // status, toggle, root
    let id = tree.nodes[1].0;
    assert_eq!(
        published.invoke(id, &Scope::PrivacyOnly),
        Some(Invocation::Choice(toggle))
    );
    assert_eq!(published.invoke(id, &Scope::Actions), None);
    assert_eq!(
        published.invoke(
            id,
            &Scope::Setup(Box::new(setup::Scope::fixture(None, true)))
        ),
        None
    );
}

#[test]
fn menu_nodes_expire_on_filtering_and_dismissal() {
    let mut published = Published::default();
    published.update(Some(Scope::Actions), empty_samples());
    let id = Uuid::new_v4();
    let first = Choice::Menu(id, 1);
    published.update_choices(button(first.clone()));
    let node = published.tree().nodes[0].0;
    assert_eq!(
        published.invoke(node, &Scope::Actions),
        Some(Invocation::Choice(first))
    );
    assert_eq!(
        published.invoke(node, &Scope::Meeting(expanded_meeting())),
        None
    );
    published.update_choices(button(Choice::Menu(id, 2)));
    assert_eq!(published.invoke(node, &Scope::Actions), None);
    let second = published.tree().nodes[0].0;
    published.update_choices(button(Choice::Menu(Uuid::new_v4(), 2)));
    assert_eq!(published.invoke(second, &Scope::Actions), None);
}

#[test]
fn compact_pause_and_expanded_preferences_are_state_bound() {
    let meeting = MeetingScope {
        compact: true,
        pause_phase: Some(SessionPhase::Running),
        interruption_revision: 7,
        ..expanded_meeting()
    };
    assert!(matches!(
        meeting.invocation(Target::PauseMeeting),
        Some(Invocation::MeetingAudio {
            expected: SessionPhase::Running,
            interruption_revision: 7,
            ..
        })
    ));
    assert!(meeting.invocation(Target::ResumeMeeting).is_none());
    assert!(meeting.invocation(Target::OpenActions).is_some());
    assert!(meeting.invocation(Target::OpenMeetingPreferences).is_none());
    let expanded = MeetingScope {
        compact: false,
        ..meeting
    };
    assert!(expanded
        .invocation(Target::OpenMeetingPreferences)
        .is_some());
    assert!(expanded.invocation(Target::OpenMeetingContext).is_none());
    let open = MeetingScope {
        preferences_open: true,
        ..expanded
    };
    assert!(open.invocation(Target::OpenMeetingPreferences).is_none());
    assert!(open.invocation(Target::OpenMeetingContext).is_some());
    assert!(open.invocation(Target::CloseMeetingPreferences).is_some());
}
