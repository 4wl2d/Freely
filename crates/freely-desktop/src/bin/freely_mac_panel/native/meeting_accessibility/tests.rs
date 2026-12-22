use super::*;
use gpui::{point, px, size};

#[test]
fn speech_consent_retires_when_a_new_meeting_replaces_the_prompt() {
    use crate::view::cloud_speech_ui::ConsentDecision;
    let allow = |id| Some(Press::SpeechConsent(ConsentDecision::Allow(id)));
    assert!(!replace_action_view(allow([1; 16]), allow([1; 16])));
    assert!(replace_action_view(allow([1; 16]), allow([2; 16])));
}

#[test]
fn old_accessibility_actions_cannot_edit_a_replacement_answer_or_profile() {
    let clear = |generation| {
        Some(Press::Answer(AnswerControl::Displayed(
            AnswerAction::Clear,
            generation,
        )))
    };
    assert!(!replace_action_view(clear([1; 16]), clear([1; 16])));
    assert!(replace_action_view(clear([1; 16]), clear([2; 16])));
    let window = WindowId::from(1);
    let remove = |id| {
        Choice::SettingsContext(
            window,
            ContextAction::Profile(id, freely_desktop::profiles::Action::Delete),
        )
    };
    // A choice keeps its element only while it means the same thing.
    let first = Uuid::new_v4();
    assert!(remove(first) == remove(first));
    assert!(remove(first) != remove(Uuid::new_v4()));
    let edit = |id| {
        Some(Press::Settings(SettingsControl::EditAnswerOption(
            window,
            id,
            freely_desktop::answer_preferences::Action::EnableAutomatic,
        )))
    };
    assert!(!replace_action_view(edit(first), edit(first)));
    assert!(replace_action_view(edit(first), edit(Uuid::new_v4())));
}

#[test]
fn accessibility_frames_are_flipped_in_content_points() {
    let bounds = Bounds::new(point(px(24.0), px(60.0)), size(px(83.0), px(28.0)));
    let frame = cocoa_frame(bounds, 520.0);
    assert_eq!(frame.origin, NSPoint::new(24.0, 432.0));
    assert_eq!(frame.size, NSSize::new(83.0, 28.0));
}

#[test]
fn image_test_retires_the_old_accessibility_button_on_route_change() {
    let press = |revision| Some(Press::ApiImageTest(revision));
    assert!(!replace_action_view(press(1), press(1)));
    assert!(replace_action_view(press(1), press(2)));
    assert!(replace_action_view(None, press(1)));
}

#[test]
fn meeting_audio_retires_retained_ax_actions_when_their_owner_changes() {
    let control = MeetingAudioControl {
        session: Uuid::new_v4(),
        action: MeetingAudioAction::RevokeCloudSpeech,
        revision: 1,
        power_revision: 0,
        compact: true,
    };
    let press = |control| Some(Press::MeetingPanel(MeetingPanelControl::Audio(control)));
    assert!(!replace_action_view(press(control), press(control)));
    for current in [
        MeetingAudioControl {
            compact: false,
            ..control
        },
        MeetingAudioControl {
            revision: 2,
            ..control
        },
        MeetingAudioControl {
            power_revision: 1,
            ..control
        },
        MeetingAudioControl {
            session: Uuid::new_v4(),
            ..control
        },
    ] {
        assert!(replace_action_view(press(control), press(current)));
    }
    assert!(replace_action_view(None, press(control)));
}

#[test]
fn retry_audio_retires_retained_ax_action_when_replaced() {
    let control = MeetingAudioRetryControl {
        session: Uuid::new_v4(),
        source: MeetingAudioSource::Microphone,
        revision: 1,
    };
    let press = |control| {
        Some(Press::MeetingPanel(MeetingPanelControl::RetryAudio(
            control,
        )))
    };
    assert!(!replace_action_view(press(control), press(control)));
    assert!(replace_action_view(
        press(control),
        press(MeetingAudioRetryControl {
            revision: 2,
            ..control
        }),
    ));
    assert!(replace_action_view(None, press(control)));
}

#[test]
fn next_whisper_language_retires_retained_actions_after_a_save_attempt() {
    use crate::view::whisper_language::NextWhisperLanguage;
    use freely_mac_host::protocol::{LanguageSaveError, WhisperLanguage};
    use gpui::WindowId;

    let mut state = NextWhisperLanguage::default();
    let window = WindowId::from(0x100000001u64);
    let mut draft = Some("en".into());
    let selected = WhisperLanguage::Russian;
    let initial = state.control(window, "en", selected).unwrap();
    let request = state.begin(initial, "en").unwrap();
    assert!(state.finish(request, Err(LanguageSaveError::Busy), &mut draft));
    let current = state.control(window, "en", selected).unwrap();
    let action = |control| {
        Some(Press::Settings(SettingsControl::ChooseNextWhisperLanguage(
            control,
        )))
    };
    assert!(replace_action_view(action(initial), action(current)));
    assert!(!replace_action_view(action(current), action(current)));
}

#[test]
fn a_button_painted_without_an_action_reports_that_it_cannot_act() {
    let painted = |target, action, value: Option<&str>| {
        ControlState::BUTTON.painted(target, action, value).enabled
    };
    // Settings, meeting and answer controls give their reason as the value
    // and carry no action while disabled.
    assert!(!painted(Target::SettingsAbout, None, None));
    assert!(!painted(
        Target::MeetingPause,
        None,
        Some("Resume the meeting first")
    ));
    assert!(!painted(Target::CopyAnswer, None, Some("No answer yet")));
    assert!(painted(
        Target::DiagnosticsSave,
        Some(&Press::Diagnostics(DiagnosticsOrigin::Primary)),
        None
    ));
    // Quick actions carry their own action, so the reason alone marks them
    // as disabled.
    assert!(painted(Target::Say, None, None));
    assert!(!painted(
        Target::Say,
        None,
        Some("Available while the meeting is listening")
    ));
    assert!(!painted(
        Target::Hint,
        None,
        Some("Resume the meeting first")
    ));
}

#[test]
fn a_caller_cannot_enable_a_control_painted_without_an_action() {
    let keep = Press::EndChoice(
        Uuid::new_v4(),
        EndChoice::Keep(crate::view::EndKeep::Summary),
    );
    let disabled = ControlState::radio(false).enabled(false);
    let painted = disabled.painted(Target::EndKeepSummary, Some(&keep), Some("No summary yet"));
    assert_eq!(painted, disabled);
    let selected = ControlState::radio(true);
    assert_eq!(
        selected.painted(Target::EndKeepTranscript, Some(&keep), None),
        selected
    );
    assert_eq!(
        selected.painted(Target::EndKeepTranscript, None, None),
        selected.enabled(false)
    );
}

#[test]
fn choice_marks_read_as_radio_buttons_and_check_boxes() {
    use freely_desktop::kit::Mark;
    let cases = [
        (
            ControlState::mark(Mark::Radio, true),
            "AXRadioButton",
            Some(true),
        ),
        (
            ControlState::mark(Mark::Radio, false),
            "AXRadioButton",
            Some(false),
        ),
        (
            ControlState::mark(Mark::Check, true),
            "AXCheckBox",
            Some(true),
        ),
        (
            ControlState::mark(Mark::Check, false),
            "AXCheckBox",
            Some(false),
        ),
        (ControlState::mark(Mark::Disclosure, true), "AXButton", None),
        (ControlState::BUTTON, "AXButton", None),
    ];
    for (state, role, on) in cases {
        assert!(state.enabled);
        assert_eq!(state.checked.map(Checked::on), on);
        let native = NativeRole::of(false, state.checked);
        assert_eq!(native.appkit().to_string(), role);
        // Disabling a choice keeps its mark readable.
        assert_eq!(state.enabled(false).checked, state.checked);
    }
    // Static text never turns into a control.
    assert_eq!(
        NativeRole::of(true, Some(Checked::Radio(true))),
        NativeRole::StaticText
    );
    assert_eq!(NativeRole::StaticText.appkit().to_string(), "AXStaticText");
}

#[test]
fn choices_follow_the_paint_order_after_a_filter_and_unfilter() {
    // Children: fixed node 0, then choices appended as they first appeared.
    // A search showed rows 2 and 3; clearing it brings back 1 and 4, which
    // were appended at the end.
    let children = [0, 2, 3, 1, 4];
    let painted = [1, 2, 3, 4];
    let moves = placements(&children, 0, &painted);
    let mut order = children.to_vec();
    for (item, after) in &moves {
        let at = order.iter().position(|child| child == item).unwrap();
        order.remove(at);
        let after = order.iter().position(|child| child == after).unwrap();
        order.insert(after + 1, *item);
    }
    assert_eq!(order, [0, 1, 2, 3, 4]);
    // Rows already in order are never moved, so focus stays on them.
    assert_eq!(moves, [(1, 0)]);
    assert!(placements(&[0, 1, 2], 0, &[1, 2]).is_empty());
}

#[test]
fn the_current_tab_or_segment_reads_as_selected_and_not_dimmed() {
    use crate::settings_window::{SettingsControl, SettingsSection};
    let window = gpui::WindowId::from(1u64);
    let select = Press::Settings(SettingsControl::Select(window, SettingsSection::About));
    // The selected tab carries no action, yet VoiceOver must not call it
    // dimmed while the tabs can be pressed.
    let current = ControlState::option(true, true).painted(Target::SettingsInterface, None, None);
    assert!(current.enabled);
    assert_eq!(current.checked, Some(Checked::Radio(true)));
    assert!(current.published(None));
    // Another option with an action reads as an unselected, enabled radio.
    let other =
        ControlState::option(false, true).painted(Target::SettingsAbout, Some(&select), None);
    assert!(other.enabled && other.published(Some(&select)));
    assert_eq!(other.checked, Some(Checked::Radio(false)));
    // An unselected option without an action cannot act.
    let refused = ControlState::option(false, true).painted(Target::SettingsAbout, None, None);
    assert!(!refused.enabled && !refused.published(None));
    // While the group cannot change, even the selected option is dimmed.
    for selected in [true, false] {
        let held = ControlState::option(selected, false).painted(Target::TextSize100, None, None);
        assert!(!held.enabled && !held.published(None));
        assert_eq!(held.checked, Some(Checked::Radio(selected)));
    }
    // A caller that disables a current option takes its current state away.
    assert!(!ControlState::option(true, true)
        .enabled(false)
        .published(None));
}

#[test]
fn a_settings_switch_reads_as_a_check_box_with_its_state() {
    for on in [true, false] {
        let state = ControlState::check(on);
        assert_eq!(state.checked, Some(Checked::Check(on)));
        assert_eq!(
            NativeRole::of(false, state.checked).appkit().to_string(),
            "AXCheckBox"
        );
    }
    // A plain button never reads a mark.
    assert_eq!(ControlState::button().checked, None);
}

#[test]
fn a_disclosure_reads_as_a_button_and_keeps_its_expanded_state_when_dimmed() {
    for expanded in [false, true] {
        let state = ControlState::disclosure(expanded);
        // Change and Done stay one button; only AXExpanded tells them apart.
        assert_eq!(state.checked, None);
        assert_eq!(
            NativeRole::of(false, state.checked).appkit().to_string(),
            "AXButton"
        );
        assert_eq!(state.expanded, Some(expanded));
        // A busy Prepare dims the button but keeps what it would show.
        let dimmed = state.enabled(false);
        assert!(!dimmed.enabled);
        assert_eq!(dimmed.expanded, Some(expanded));
    }
    // Other controls never read as expanded or collapsed.
    assert_eq!(ControlState::button().expanded, None);
    assert_eq!(ControlState::radio(true).expanded, None);
}

#[test]
fn settings_done_is_a_button_choice_under_its_stable_identifier() {
    use super::frame::settings_done;
    let window = WindowId::from(7u64);
    for enabled in [true, false] {
        let (id, choice, state) = settings_done(window, enabled);
        // QA presses this identifier; the fixed row stays hidden, so the
        // identifier is published once.
        assert_eq!(id, "freely-close-appearance");
        assert!(choice == Choice::Settings(SettingsControl::Done(window)));
        assert_eq!(state.enabled, enabled);
        assert_eq!(state.checked, None);
        assert_eq!(
            NativeRole::of(false, state.checked).appkit().to_string(),
            "AXButton"
        );
    }
    // Only its availability changes in place, so the node and VoiceOver
    // focus stay; another window's Done is another node.
    assert!(settings_done(window, true).1 == settings_done(window, false).1);
    assert!(settings_done(window, true).1 != settings_done(WindowId::from(8u64), true).1);
}

#[test]
fn done_moves_after_choices_that_appear_when_the_section_changes() {
    // Children: the last fixed node, then Done, created on a page without
    // choices. Another section paints two radios above the footer; they
    // are appended after Done, and Done moves back to the end.
    let (anchor, done, microphone, meeting_audio) = (0, 1, 2, 3);
    let children = [anchor, done, microphone, meeting_audio];
    let painted = [microphone, meeting_audio, done];
    assert_eq!(
        placements(&children, anchor, &painted),
        [(done, meeting_audio)]
    );
}

#[test]
fn done_reads_last_after_a_switch_between_any_two_settings_sections() {
    use crate::settings_window::SettingsSection;
    let (anchor, done) = (0, 1);
    // Each section with as many choices as it might paint: none on About,
    // several on Sound and transcription. Two sections never share a node.
    let choices = |section: SettingsSection, count: usize| -> Vec<usize> {
        (0..count)
            .map(|row| 100 * (section.index() + 1) + row)
            .collect()
    };
    for from in SettingsSection::ALL {
        for to in SettingsSection::ALL.into_iter().filter(|to| *to != from) {
            for (before, after) in [(0, 3), (3, 0), (2, 5), (5, 2), (0, 0)] {
                // The page left behind, in order, then the new page's
                // choices as they are first added.
                let left = choices(from, before);
                let opened = choices(to, after);
                let mut order = vec![anchor];
                order.extend(&left);
                order.push(done);
                order.extend(&opened);
                let mut painted = opened.clone();
                painted.push(done);
                for (item, place) in placements(&order, anchor, &painted) {
                    order.retain(|child| *child != item);
                    let at = order.iter().position(|child| *child == place).unwrap();
                    order.insert(at + 1, item);
                }
                order.retain(|child| !left.contains(child));
                let mut expected = vec![anchor];
                expected.extend(&painted);
                assert_eq!(order, expected, "{from:?} to {to:?}");
            }
        }
    }
}

#[test]
fn a_choice_offered_twice_keeps_each_node_in_its_place() {
    use crate::view::ChromeAction;
    let refresh = Choice::Chrome(ChromeAction::ReloadSettings);
    let other = Choice::Chrome(ChromeAction::DismissReload);
    let previous = [
        (refresh.clone(), "header"),
        (other.clone(), "hide"),
        (refresh.clone(), "row"),
    ];
    let at = |choice, place: &'static str| kept(&previous, choice, |node| *node == place);
    assert_eq!(at(&refresh, "row"), Some(2));
    assert_eq!(at(&refresh, "header"), Some(0));
    // A device or an app keeps its node when its row moves.
    assert_eq!(at(&other, "elsewhere"), Some(1));
    assert_eq!(kept::<()>(&[], &other, |_| true), None);
}
