//! First-run decisions are independent of GPUI, Windows audio and the vault.
//! A checkpoint remembers a page, never consent or a successful device check.
use crate::onboarding::Step;
use freely_storage::{AudioPreferences, DesktopSettings, SystemAudioScope, WindowsSetup};

pub fn initial(settings: &DesktopSettings, fresh: bool) -> Option<Step> {
    if fresh {
        return Some(Step::Welcome);
    }
    if settings.preferences.onboarding_completed {
        return None;
    }
    // Some earlier builds persisted choices without marking setup complete.
    Some(match settings.windows_setup? {
        WindowsSetup::Audio => Step::Audio,
        WindowsSetup::Speech => Step::Speech,
        WindowsSetup::Answers => Step::Answers,
    })
}

pub fn checkpoint(settings: &mut DesktopSettings, next: Step) {
    settings.windows_setup = match next {
        Step::Welcome => return,
        Step::Audio => Some(WindowsSetup::Audio),
        Step::Speech => Some(WindowsSetup::Speech),
        Step::Answers => Some(WindowsSetup::Answers),
        Step::Ready => None,
    };
    settings.preferences.onboarding_completed = next == Step::Ready;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audio {
    Checking,
    Disabled,
    MissingMicrophone,
    MissingApplication,
    Selected,
}

impl Audio {
    pub fn inspect(
        audio: &AudioPreferences,
        checking: bool,
        microphone_available: bool,
        application_available: bool,
    ) -> Self {
        if checking {
            Self::Checking
        } else if !audio.microphone_enabled && !audio.system_audio_enabled {
            Self::Disabled
        } else if audio.microphone_enabled && !microphone_available {
            Self::MissingMicrophone
        } else if audio.system_audio_enabled
            && audio.system_scope == SystemAudioScope::Application
            && !application_available
        {
            Self::MissingApplication
        } else {
            Self::Selected
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Begin,
    ConfirmAudio,
    ConfirmSpeech,
    TranscriptionOnly,
    UseAnswers,
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guide {
    pub step: Step,
    pub audio: Audio,
    speech_ready: bool,
    has_answers: bool,
}

impl Guide {
    pub fn new(requested: Step, audio: Audio, speech_ready: bool, has_answers: bool) -> Self {
        // Recheck earlier dependencies on resume, model change or source loss.
        let step = match requested {
            Step::Welcome => Step::Welcome,
            _ if audio != Audio::Selected => Step::Audio,
            Step::Answers | Step::Ready if !speech_ready => Step::Speech,
            step => step,
        };
        Self {
            step,
            audio,
            speech_ready,
            has_answers,
        }
    }

    /// Mouse, keyboard and UIA all enforce the same prerequisites.
    pub fn next(self, action: Action) -> Option<Step> {
        use Action::*;
        Some(match (self.step, action) {
            (Step::Welcome, Begin) => Step::Audio,
            (Step::Audio, ConfirmAudio) if self.audio == Audio::Selected => Step::Speech,
            (Step::Speech, ConfirmSpeech) if self.speech_ready => Step::Answers,
            (Step::Answers, TranscriptionOnly) => Step::Ready,
            (Step::Answers, UseAnswers) if self.has_answers => Step::Ready,
            (Step::Audio, Back) => Step::Welcome,
            (Step::Speech, Back) => Step::Audio,
            (Step::Answers, Back) => Step::Speech,
            (Step::Ready, Back) => Step::Answers,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_meeting_advances_only_after_verified_choices() {
        let mut settings = DesktopSettings::default();
        let mut step = initial(&settings, true).unwrap();
        for (action, destination) in [
            (Action::Begin, Step::Audio),
            (Action::ConfirmAudio, Step::Speech),
            (Action::ConfirmSpeech, Step::Answers),
            (Action::TranscriptionOnly, Step::Ready),
        ] {
            let page = Guide::new(step, Audio::Selected, true, false);
            assert_eq!(page.next(Action::UseAnswers), None);
            assert_eq!(page.next(action), Some(destination));
            assert_eq!(
                Guide::new(destination, Audio::Selected, true, false).next(Action::Back),
                Some(step)
            );
            checkpoint(&mut settings, destination);
            step = destination;
            assert_eq!(
                initial(&settings, false),
                (step != Step::Ready).then_some(step)
            );
        }
        assert!(settings.preferences.onboarding_completed);
        assert!(settings.windows_setup.is_none());
    }

    #[test]
    fn resuming_the_hosted_fixture_changes_only_the_setup_checkpoint() {
        use freely_storage::{
            CloudSpeechSettings, CompatibleSpeechAuthentication, CompatibleSpeechEndpoint,
            DesktopSettingsStore,
        };
        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let mut settings = DesktopSettings::default();
        checkpoint(&mut settings, Step::Audio);
        settings.preferences.audio.microphone_enabled = false;
        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        let endpoint = CompatibleSpeechEndpoint::new(
            "http://127.0.0.1:9/v1/audio/transcriptions",
            CompatibleSpeechAuthentication::NoAuth,
        )
        .unwrap();
        settings.cloud_speech = Some(CloudSpeechSettings::new_openai_compatible(
            endpoint,
            "freely-hosted-no-source".into(),
        ));
        store.open_writer().unwrap().save(&settings).unwrap();
        let mut expected = serde_json::to_value(&settings).unwrap();
        assert_eq!(expected["windowsSetup"], "audio");
        expected.as_object_mut().unwrap().remove("windowsSetup");
        expected["preferences"]["onboardingCompleted"] = true.into();
        for action in [
            Action::ConfirmAudio,
            Action::ConfirmSpeech,
            Action::TranscriptionOnly,
        ] {
            let mut saved = store.read_existing().unwrap();
            let audio = Audio::inspect(&saved.preferences.audio, false, false, false);
            let page = Guide::new(
                initial(&saved, false).unwrap(),
                audio,
                saved.cloud_speech.is_some(),
                false,
            );
            checkpoint(&mut saved, page.next(action).unwrap());
            store.open_writer().unwrap().save(&saved).unwrap();
        }
        assert_eq!(
            serde_json::to_value(store.read_existing().unwrap()).unwrap(),
            expected
        );
    }

    #[test]
    fn resumes_with_live_readiness_and_never_assumes_provider_approval() {
        assert_eq!(initial(&DesktopSettings::default(), false), None);
        for unavailable in [
            Audio::Checking,
            Audio::Disabled,
            Audio::MissingApplication,
            Audio::MissingMicrophone,
        ] {
            let page = Guide::new(Step::Ready, unavailable, true, true);
            assert_eq!(page.step, Step::Audio);
            assert_eq!(page.next(Action::ConfirmAudio), None);
            assert_eq!(page.next(Action::UseAnswers), None);
        }
        let missing_model = Guide::new(Step::Answers, Audio::Selected, false, true);
        assert_eq!(missing_model.step, Step::Speech);
        assert_eq!(missing_model.next(Action::ConfirmSpeech), None);
        let selected = Guide::new(Step::Answers, Audio::Selected, true, true);
        assert_eq!(selected.next(Action::UseAnswers), Some(Step::Ready));
        assert_eq!(selected.next(Action::TranscriptionOnly), Some(Step::Ready));
        assert_eq!(selected.next(Action::ConfirmSpeech), None);
    }

    #[test]
    fn a_single_source_is_enough_but_an_unavailable_selection_is_not() {
        let mut audio = DesktopSettings::default().preferences.audio;
        assert_eq!(Audio::inspect(&audio, true, true, true), Audio::Checking);
        assert_eq!(
            Audio::inspect(&audio, false, false, true),
            Audio::MissingMicrophone
        );
        assert_eq!(Audio::inspect(&audio, false, true, false), Audio::Selected);
        audio.microphone_enabled = false;
        assert_eq!(Audio::inspect(&audio, false, true, true), Audio::Disabled);
        audio.system_audio_enabled = true;
        assert_eq!(
            Audio::inspect(&audio, false, false, false),
            Audio::MissingApplication
        );
        assert_eq!(Audio::inspect(&audio, false, false, true), Audio::Selected);
        audio.system_scope = SystemAudioScope::AllSystemAudio;
        assert_eq!(Audio::inspect(&audio, false, false, false), Audio::Selected);
    }
}
