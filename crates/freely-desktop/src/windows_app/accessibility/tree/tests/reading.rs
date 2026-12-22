use super::*;

fn node(published: &Published, index: usize) -> Node {
    published.tree().nodes[index].1.clone()
}

#[test]
fn an_unavailable_action_reads_its_reason_and_stays_disabled() {
    let mut published = Published::default();
    published.update(Some(Scope::Actions), empty_samples());
    let unavailable = Choice::Menu(Uuid::new_v4(), 3);
    published.update_choices(vec![(
        Some(unavailable),
        Sample {
            bounds: Rect::new(1., 1., 200., 30.),
            label: "Copy answer · No answer available".into(),
            value: None,
            state: State::DISABLED,
        },
    )]);
    let row = node(&published, 0);
    assert_eq!(row.role(), Role::Button);
    assert!(row.is_disabled());
    assert!(!row.supports_action(Action::Click));
    assert_eq!(row.label(), Some("Copy answer · No answer available"));
    let id = published.tree().nodes[0].0;
    assert_eq!(published.invoke(id, &Scope::Actions), None);
}

/// One drawn control, in paint order: a fixed target or a painted choice.
enum Drawn {
    Fixed(Target, &'static str),
    Choice(Option<Choice>, &'static str),
}

/// Records controls in the order a frame draws them, as the bridge does.
fn draw(scope: &Scope, drawn: &[Drawn]) -> Published {
    let mut samples = empty_samples();
    let mut choices = Vec::new();
    for (row, control) in drawn.iter().enumerate() {
        let top = 24. * row as f64;
        let sample = |label: &str| Sample {
            bounds: Rect::new(0., top, 200., top + 20.),
            label: label.to_owned(),
            value: None,
            state: State::default(),
        };
        match control {
            Drawn::Fixed(target, label) => record_fixed(
                &mut samples,
                &mut choices,
                scope.reads_in_paint_order(),
                *target,
                sample(label),
            ),
            Drawn::Choice(choice, label) => choices.push((choice.clone(), sample(label))),
        }
    }
    let mut published = Published::default();
    published.update(Some(scope.clone()), samples);
    published.update_choices(choices);
    published
}

fn names(published: &Published) -> Vec<String> {
    published
        .tree()
        .nodes
        .iter()
        .filter(|(id, _)| *id != ROOT)
        .map(|(_, node)| node.label().unwrap_or_default().to_owned())
        .collect()
}

fn find(published: &Published, name: &str) -> (NodeId, Node) {
    published
        .tree()
        .nodes
        .into_iter()
        .find(|(_, node)| node.label() == Some(name))
        .unwrap_or_else(|| panic!("{name} is published"))
}

#[test]
fn prepare_reads_header_then_each_row_then_the_reason_and_start() {
    use crate::windows_app::capture_privacy::Status;
    use crate::windows_app::preparation::Part;
    let scope = Scope::Setup(Box::new(
        setup::Scope::fixture(None, true).with_answer_mode(false),
    ));
    assert!(scope.reads_in_paint_order());
    let drawn = [
        Drawn::Choice(None, "Ready when you are"),
        Drawn::Choice(Some(Choice::Privacy(Status::default())), "Privacy off"),
        Drawn::Fixed(Target::OpenSettings, "Settings"),
        Drawn::Fixed(Target::OpenActions, "Actions · Ctrl+K"),
        Drawn::Fixed(Target::ChangeAudio, "Audio: Microphone · Zoom"),
        Drawn::Fixed(Target::ChangeTranscription, "Transcription: On this PC"),
        Drawn::Fixed(Target::ChangeAnswers, "AI answers: OpenAI"),
        Drawn::Fixed(Target::ChangeNotes, "Meeting notes: None"),
        Drawn::Fixed(Target::StartRequirements, "Download the speech model first"),
        Drawn::Fixed(Target::StartMeeting, "Start meeting"),
    ];
    let published = draw(&scope, &drawn);
    let expected = drawn
        .iter()
        .map(|control| match control {
            Drawn::Fixed(_, label) | Drawn::Choice(_, label) => (*label).to_owned(),
        })
        .collect::<Vec<_>>();
    assert_eq!(names(&published), expected);

    // Drawn in place, each control keeps its fixed role and authorization.
    let (_, status) = find(&published, "Download the speech model first");
    assert_eq!(status.role(), Role::Status);
    let (_, headline) = find(&published, "Ready when you are");
    assert_eq!(headline.role(), Role::Label);
    let (start, button) = find(&published, "Start meeting");
    assert_eq!(button.role(), Role::Button);
    assert!(button.supports_action(Action::Click));
    assert_eq!(
        published.invoke(start, &scope),
        Some(Invocation::Setup(Target::StartMeeting))
    );
    let blocked = Scope::Setup(Box::new(
        setup::Scope::fixture(None, false).with_answer_mode(false),
    ));
    assert_eq!(published.invoke(start, &blocked), None);
    let (answers, _) = find(&published, "AI answers: OpenAI");
    assert_eq!(
        published.invoke(answers, &scope),
        Some(Invocation::Setup(Target::ChangeAnswers))
    );
    // A page that changed since the frame refuses the old control.
    let open = Scope::Setup(Box::new(
        setup::Scope::fixture(None, true)
            .with_answer_mode(false)
            .with_part(Part::Answers),
    ));
    assert_eq!(published.invoke(answers, &open), None);
}

#[test]
fn the_answers_page_of_prepare_reads_its_mode_before_done_and_start() {
    use crate::windows_app::preparation::Part;
    let page = |only| {
        Scope::Setup(Box::new(
            setup::Scope::fixture(None, true)
                .with_part(Part::Answers)
                .with_answer_mode(only),
        ))
    };
    let scope = page(false);
    let status = "Answers are enabled for this meeting.";
    let mode = "Transcription only for this meeting";
    let published = draw(
        &scope,
        &[
            Drawn::Choice(None, "Want AI answers?"),
            Drawn::Fixed(Target::AnswerModeStatus, status),
            Drawn::Fixed(Target::UseTranscriptionOnly, mode),
            Drawn::Fixed(Target::ConnectAnswers, "Change AI"),
            Drawn::Fixed(Target::ClosePart, "Done"),
            Drawn::Fixed(Target::StartMeeting, "Start meeting"),
        ],
    );
    assert_eq!(
        names(&published),
        [
            "Want AI answers?",
            status,
            mode,
            "Change AI",
            "Done",
            "Start meeting"
        ]
    );
    let (_, words) = find(&published, status);
    assert_eq!(words.role(), Role::Status);
    assert_eq!(words.live(), Some(Live::Polite));
    let (only, _) = find(&published, mode);
    assert_eq!(
        published.invoke(only, &scope),
        Some(Invocation::Setup(Target::UseTranscriptionOnly))
    );
    assert_eq!(published.invoke(only, &page(true)), None);
    let (done, _) = find(&published, "Done");
    assert_eq!(
        published.invoke(done, &scope),
        Some(Invocation::Setup(Target::ClosePart))
    );
}

#[test]
fn the_audio_step_reads_its_sources_and_status_before_back_and_continue() {
    use crate::windows_app::audio_choices::Action as AudioChoice;
    use crate::windows_app::SourceChooser;
    use freely_desktop::onboarding::Step;
    use freely_desktop::windows_onboarding::{Audio, Guide};
    let scope = Scope::Setup(Box::new(setup::Scope::guide_fixture(Guide::new(
        Step::Audio,
        Audio::Selected,
        false,
        false,
    ))));
    assert!(scope.reads_in_paint_order());
    let drawn = [
        Drawn::Fixed(Target::WelcomeIntro, "Choose what Freely hears"),
        Drawn::Choice(
            Some(Choice::Audio(AudioChoice::Toggle(
                SourceChooser::Microphone,
                None,
            ))),
            "Microphone · Default",
        ),
        Drawn::Choice(
            Some(Choice::Audio(AudioChoice::Toggle(
                SourceChooser::Application,
                None,
            ))),
            "Meeting audio · All",
        ),
        Drawn::Choice(None, "Both sources are ready."),
        Drawn::Fixed(Target::GuideRefresh, "Refresh"),
        Drawn::Choice(None, "Windows may ask for microphone access."),
        Drawn::Fixed(Target::GuidePrivacy, "Microphone privacy settings"),
        Drawn::Fixed(Target::GuideBack, "Back"),
        Drawn::Fixed(Target::GuideConfirmAudio, "Continue"),
    ];
    let published = draw(&scope, &drawn);
    assert_eq!(
        names(&published),
        [
            "Choose what Freely hears",
            "Microphone · Default",
            "Meeting audio · All",
            "Both sources are ready.",
            "Refresh",
            "Windows may ask for microphone access.",
            "Microphone privacy settings",
            "Back",
            "Continue",
        ]
    );
    let (back, _) = find(&published, "Back");
    assert_eq!(
        published.invoke(back, &scope),
        Some(Invocation::Setup(Target::GuideBack))
    );
    let (heading, node) = find(&published, "Choose what Freely hears");
    assert_eq!(node.role(), Role::Label);
    assert_eq!(published.invoke(heading, &scope), None);
}

#[test]
fn other_pages_keep_fixed_controls_in_their_slots() {
    use freely_desktop::onboarding::Step;
    use freely_desktop::windows_onboarding::{Audio, Guide};
    let guide = |step| {
        Scope::Setup(Box::new(setup::Scope::guide_fixture(Guide::new(
            step,
            Audio::Selected,
            true,
            true,
        ))))
    };
    assert!(!guide(Step::Welcome).reads_in_paint_order());
    // The other steps of setup mix rows with fixed controls.
    for step in [Step::Audio, Step::Speech, Step::Answers, Step::Ready] {
        assert!(guide(step).reads_in_paint_order(), "{step:?}");
    }
    let settings = Scope::Setup(Box::new(setup::Scope::settings_fixture(
        gpui::WindowId::from(3),
        crate::windows_app::settings_window::Section::Audio,
        true,
        None,
    )));
    assert!(!settings.reads_in_paint_order());
    let published = draw(
        &settings,
        &[
            Drawn::Choice(None, "Microphone · Default"),
            Drawn::Fixed(Target::CloseSettings, "Close"),
        ],
    );
    // Fixed controls come first, in the order of the target table.
    assert_eq!(names(&published), ["Close", "Microphone · Default"]);
}

#[test]
fn a_control_drawn_in_place_is_published_once_and_retires_when_its_words_change() {
    let scope = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
    let published = draw(
        &scope,
        &[
            Drawn::Fixed(Target::StartRequirements, "Checking the speech model…"),
            Drawn::Fixed(
                Target::StartRequirements,
                "Choose a microphone or meeting audio",
            ),
        ],
    );
    assert_eq!(names(&published), ["Choose a microphone or meeting audio"]);

    // A button drawn without a disclosure state that changes its words is a
    // new control. The views draw the model list's button as a disclosure,
    // which keeps its node; see
    // the_model_list_reads_expanded_and_keeps_its_node_across_the_press.
    let mut published = draw(
        &scope,
        &[Drawn::Fixed(
            Target::GuideModelChoices,
            "Choose another model",
        )],
    );
    let (change, _) = find(&published, "Choose another model");
    assert_eq!(
        published.invoke(change, &scope),
        Some(Invocation::Setup(Target::GuideModelChoices))
    );
    let mut renamed = Vec::new();
    record_fixed(
        &mut empty_samples(),
        &mut renamed,
        true,
        Target::GuideModelChoices,
        Sample {
            bounds: Rect::new(0., 0., 200., 20.),
            label: "Close model choices".into(),
            value: None,
            state: State::default(),
        },
    );
    assert!(published.update_choices(renamed));
    assert_eq!(published.invoke(change, &scope), None);
    let (done, _) = find(&published, "Close model choices");
    assert_ne!(done, change);
    assert_eq!(
        published.invoke(done, &scope),
        Some(Invocation::Setup(Target::GuideModelChoices))
    );
}

#[test]
fn the_compact_expander_runs_expand_where_it_is_drawn() {
    let compact = Scope::Meeting(MeetingScope {
        compact: true,
        ..expanded_meeting()
    });
    let mut published = Published::default();
    published.update(Some(compact.clone()), empty_samples());
    published.update_choices(vec![(
        Some(Choice::InPlace(Target::ExpandMeeting)),
        Sample {
            bounds: Rect::new(1., 1., 40., 20.),
            label: "+2 · Show all notices".into(),
            value: None,
            state: State::default(),
        },
    )]);
    let (id, node) = published.tree().nodes[0].clone();
    assert_eq!(node.role(), Role::Button);
    assert!(node.supports_action(Action::Click));
    assert_eq!(
        published.invoke(id, &compact),
        Some(Invocation::MeetingPanel(Target::ExpandMeeting))
    );
    assert_eq!(
        published.invoke(id, &Scope::Meeting(expanded_meeting())),
        None
    );
}

/// Publishes the Transcription page of Prepare: the button of the model list,
/// the row the list adds when it is open, and Start.
fn models_frame(scope: &Scope, open: bool) -> Published {
    let sample = |row: usize, label: &str, state: State| Sample {
        bounds: Rect::new(0., 24. * row as f64, 200., 24. * row as f64 + 20.),
        label: label.to_owned(),
        value: None,
        state,
    };
    let mut samples = empty_samples();
    let mut choices = Vec::new();
    let mut fixed = |target, sample| {
        record_fixed(&mut samples, &mut choices, true, target, sample);
    };
    let button = if open {
        "Close model choices"
    } else {
        "Choose another model"
    };
    fixed(
        Target::GuideModelChoices,
        sample(0, button, State::disclosure(Disclosure::Models, open)),
    );
    if open {
        fixed(
            Target::ChooseLocalParakeet,
            sample(1, "Parakeet TDT v3", State::marked(Mark::Radio, true)),
        );
    }
    fixed(
        Target::StartMeeting,
        sample(2, "Start meeting", State::default()),
    );
    let mut published = Published::default();
    published.update(Some(scope.clone()), samples);
    published.update_choices(choices);
    published
}

fn models_scope(open: bool) -> Scope {
    use crate::windows_app::preparation::Part;
    Scope::Setup(Box::new(
        setup::Scope::fixture(None, true)
            .with_part(Part::Transcription)
            .with_open_lists(open, None),
    ))
}

#[test]
fn the_model_list_reads_expanded_and_keeps_its_node_across_the_press() {
    let closed = models_scope(false);
    let mut published = models_frame(&closed, false);
    let (models, node) = find(&published, "Choose another model");
    assert_eq!(node.role(), Role::Button);
    assert_eq!(node.is_expanded(), Some(false));
    assert!(node.supports_action(Action::Expand));
    assert!(!node.supports_action(Action::Collapse));
    // Expand runs the press; Collapse does nothing on a closed list.
    assert_eq!(
        published.invoke_action(models, Action::Expand, &closed),
        Some(Invocation::Setup(Target::GuideModelChoices))
    );
    assert_eq!(
        published.invoke_action(models, Action::Collapse, &closed),
        None
    );

    // The press opens the list: the page changes around the button, which
    // keeps its node, now with other words and expanded.
    let open = models_scope(true);
    let next = models_frame(&open, true);
    published.update(Some(open.clone()), empty_samples());
    published.update_choices(next.choices);
    let (same, node) = find(&published, "Close model choices");
    assert_eq!(same, models);
    assert_eq!(node.is_expanded(), Some(true));
    assert!(node.supports_action(Action::Collapse));
    assert_eq!(
        published.invoke_action(models, Action::Collapse, &open),
        Some(Invocation::Setup(Target::GuideModelChoices))
    );
    assert_eq!(published.invoke_action(models, Action::Expand, &open), None);
    // The row the list added is a new node after it, in paint order.
    assert_eq!(
        names(&published),
        ["Close model choices", "Parakeet TDT v3", "Start meeting"]
    );

    // A request painted for the earlier page is refused: the list it was
    // drawn for has changed.
    let stale = models_frame(&closed, false);
    assert_eq!(stale.invoke_action(models, Action::Expand, &open), None);
}

#[test]
fn only_one_node_takes_a_disclosure_id_and_other_actions_need_click() {
    let scope = models_scope(false);
    let mut published = models_frame(&scope, false);
    // A second paint with the same disclosure keeps an ordinary id, so ids
    // stay unique.
    let mut choices = std::mem::take(&mut published.choices);
    let again = Sample {
        bounds: Rect::new(0., 200., 200., 220.),
        label: "Choose another model again".into(),
        value: None,
        state: choices[0].1.state,
    };
    choices.push((choices[0].0.clone(), again));
    published.update_choices(choices);
    let ids: Vec<NodeId> = published.tree().nodes.iter().map(|(id, _)| *id).collect();
    let mut unique = ids.clone();
    unique.sort_by_key(|id| id.0);
    unique.dedup();
    assert_eq!(unique.len(), ids.len());
    // A plain button refuses Expand and Collapse; Invoke still runs it.
    let (start, _) = find(&published, "Start meeting");
    assert_eq!(published.invoke_action(start, Action::Expand, &scope), None);
    assert_eq!(
        published.invoke_action(start, Action::Collapse, &scope),
        None
    );
    assert_eq!(
        published.invoke(start, &scope),
        Some(Invocation::Setup(Target::StartMeeting))
    );
}
