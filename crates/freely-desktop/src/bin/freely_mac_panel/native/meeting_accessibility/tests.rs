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
        Some(Press::Context(
            window,
            ContextAction::Profile(id, freely_desktop::profiles::Action::Delete),
        ))
    };
    let first = Uuid::new_v4();
    assert!(!replace_action_view(remove(first), remove(first)));
    assert!(replace_action_view(remove(first), remove(Uuid::new_v4())));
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
