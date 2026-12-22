use super::*;
use accesskit::Toggled;
use freely_desktop::kit::Mark;

fn node(published: &Published, id: NodeId) -> Node {
    published
        .tree()
        .nodes
        .into_iter()
        .find(|(node, _)| *node == id)
        .unwrap()
        .1
}

fn painted(target: Target, label: &str, state: State) -> [Option<Sample>; NODE_COUNT] {
    let mut samples = one_sample(target, label, Rect::new(1., 2., 80., 24.));
    samples[target as usize].as_mut().unwrap().state = state;
    samples
}

#[test]
fn marked_rows_read_their_mark_and_keep_their_action() {
    let scope = Scope::Setup(Box::new(
        setup::Scope::fixture(None, true).with_answer_mode(false),
    ));
    let toggle = Target::UseTranscriptionOnly;
    let mut published = Published::default();
    published.update(
        Some(scope.clone()),
        painted(
            toggle,
            "Transcription only",
            State::marked(Mark::Check, false),
        ),
    );
    let id = toggle.id(published.generation);
    let check = node(&published, id);
    assert_eq!(check.role(), Role::CheckBox);
    assert_eq!(check.toggled(), Some(Toggled::False));
    assert!(check.supports_action(Action::Click));
    assert!(!check.is_disabled());
    assert_eq!(check.label(), Some("Transcription only"));
    assert_eq!(
        published.invoke(id, &scope),
        Some(Invocation::Setup(toggle))
    );

    // A disclosure row stays a plain button.
    published.update(
        Some(scope.clone()),
        painted(
            toggle,
            "Transcription only",
            State::marked(Mark::Disclosure, true),
        ),
    );
    let link = node(&published, toggle.id(published.generation));
    assert_eq!(link.role(), Role::Button);
    assert_eq!(link.toggled(), None);

    // A radio choice reads its selection and keeps the painted choice.
    use crate::windows_app::presentation::Action as Present;
    let meeting = Scope::Meeting(expanded_meeting());
    published.update(Some(meeting.clone()), empty_samples());
    let close = Choice::Presentation(Present::Close(Uuid::new_v4()));
    let row = |selected| {
        vec![(
            Some(close.clone()),
            Sample {
                bounds: Rect::new(1., 30., 80., 54.),
                label: "Window".into(),
                value: None,
                state: State::marked(Mark::Radio, selected),
            },
        )]
    };
    published.update_choices(row(false));
    let id = published.tree().nodes[0].0;
    let radio = node(&published, id);
    assert_eq!(radio.role(), Role::RadioButton);
    assert_eq!(radio.toggled(), Some(Toggled::False));
    assert!(radio.supports_action(Action::Click));
    // Selecting the row changes only its state, not its node.
    published.update_choices(row(true));
    assert_eq!(node(&published, id).toggled(), Some(Toggled::True));
    assert_eq!(
        published.invoke(id, &meeting),
        Some(Invocation::Choice(close.clone()))
    );
}

#[test]
fn controls_painted_disabled_report_it_and_refuse_invoke() {
    let scope = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
    let start = Target::StartMeeting;
    let mut published = Published::default();
    published.update(
        Some(scope.clone()),
        painted(start, "Start meeting", State::DISABLED),
    );
    let id = start.id(published.generation);
    let button = node(&published, id);
    assert_eq!(button.role(), Role::Button);
    assert_eq!(button.label(), Some("Start meeting"));
    assert!(button.is_disabled());
    assert!(!button.supports_action(Action::Click));
    assert_eq!(published.invoke(id, &scope), None);
    // Painted with its click handler again, the same node runs the command.
    published.update(
        Some(scope.clone()),
        painted(start, "Start meeting", State::default()),
    );
    assert_eq!(start.id(published.generation), id);
    assert!(!node(&published, id).is_disabled());
    assert_eq!(published.invoke(id, &scope), Some(Invocation::Setup(start)));

    use crate::windows_app::presentation::Action as Present;
    let meeting = Scope::Meeting(expanded_meeting());
    published.update(Some(meeting.clone()), empty_samples());
    let choice = Choice::Presentation(Present::Close(Uuid::new_v4()));
    published.update_choices(vec![(
        Some(choice),
        Sample {
            bounds: Rect::new(1., 30., 80., 54.),
            label: "Close".into(),
            value: None,
            state: State::DISABLED,
        },
    )]);
    let id = published.tree().nodes[0].0;
    assert!(node(&published, id).is_disabled());
    assert_eq!(published.invoke(id, &meeting), None);
}
