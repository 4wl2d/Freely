use super::{settings_window::Section, SetupWindow, SourceChooser};
use gpui::{Context, Window};
use std::fmt;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Action {
    Toggle(SourceChooser, Option<SourceChooser>),
    MicrophoneOff,
    DefaultMicrophone,
    Device(String),
    ComputerAudioOff,
    AllComputerAudio,
    Application(String),
    Refresh(SourceChooser),
    SpeechSettings,
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Device identifiers and selected executable paths are private.
        f.write_str("AudioChoice")
    }
}

impl Action {
    fn matches_chooser(&self, chooser: Option<SourceChooser>) -> bool {
        match self {
            Self::Toggle(_, expected) => chooser == *expected,
            Self::MicrophoneOff | Self::DefaultMicrophone | Self::Device(_) => {
                chooser == Some(SourceChooser::Microphone)
            }
            Self::ComputerAudioOff | Self::AllComputerAudio | Self::Application(_) => {
                chooser == Some(SourceChooser::Application)
            }
            Self::Refresh(expected) => chooser == Some(*expected),
            Self::SpeechSettings => true,
        }
    }

    pub(super) fn invoke(
        &self,
        view: &mut SetupWindow,
        window: &mut Window,
        cx: &mut Context<SetupWindow>,
    ) {
        if !view.settings_accepts_control(window)
            || !view.settings_chrome_visible()
            || view.display_ui_hidden()
            || view
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || view.actions.is_some()
            || view.speech_consent.is_some()
            || view.pending_plan_start.is_some()
            || view
                .settings_for_window(window)
                .is_some_and(|settings| settings.section != Section::Audio)
        {
            return;
        }
        let Some(desktop) = view.desktop.as_ref().filter(|desktop| {
            desktop.meeting.is_none()
                && !desktop.stopping
                && desktop.welcome_language.is_none()
                && self.matches_chooser(desktop.chooser)
        }) else {
            return;
        };
        match self {
            Self::Toggle(chooser, _) => view.toggle_chooser(*chooser, cx),
            Self::MicrophoneOff => view.choose_microphone(false, None, cx),
            Self::DefaultMicrophone => view.choose_microphone(true, None, cx),
            Self::Device(id) if desktop.microphones.iter().any(|device| &device.id == id) => {
                view.choose_microphone(true, Some(id.clone()), cx)
            }
            Self::ComputerAudioOff => view.choose_system(None, false, cx),
            Self::AllComputerAudio => view.choose_system(None, true, cx),
            Self::Application(id) if desktop.applications.iter().any(|app| &app.id == id) => {
                view.choose_system(Some(id.clone()), false, cx)
            }
            Self::Device(_) | Self::Application(_) => {}
            Self::Refresh(_) => view.reload_sources(cx),
            Self::SpeechSettings => view.open_speech_setup(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_microphone_controls_cannot_edit_computer_audio_or_expose_identifiers() {
        let mic = Some(SourceChooser::Microphone);
        let app = Some(SourceChooser::Application);
        let device = Action::Device("private-id".into());
        assert!(device.matches_chooser(mic));
        assert!(!device.matches_chooser(app));
        assert!(!device.matches_chooser(None));
        assert!(!Action::Toggle(SourceChooser::Microphone, mic).matches_chooser(None));
        assert!(!Action::AllComputerAudio.matches_chooser(mic));
        let application = Action::Application("private-app".into());
        assert!(application.matches_chooser(app));
        assert!(!application.matches_chooser(None));
        assert!(!format!("{device:?} {application:?}").contains("private"));
    }
}
