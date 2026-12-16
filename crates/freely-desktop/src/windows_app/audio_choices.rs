//! Source discovery and selection for the preparation and Settings windows.
//! Discovery errors belong to this list: a late refresh must not clear a
//! model, credential, or meeting error reported by another user action.
use super::{
    capture::{self, WinAudioApplication},
    settings_window::Section,
    SetupWindow, SourceChooser,
};
use freely_audio::AudioCaptureError;
use freely_desktop::onboarding::Step;
use freely_platform_win::wasapi_capture::WinAudioDevice;
use freely_storage::{DesktopLocalSpeechModel, SystemAudioScope};
use gpui::{Context, Window};
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Default)]
pub(super) struct Sources {
    pub(super) microphones: Vec<WinAudioDevice>,
    pub(super) applications: Vec<WinAudioApplication>,
    duplicate_app_ids: HashSet<String>,
    pub(super) busy: bool,
    pub(super) error: Option<String>,
}

impl Sources {
    fn discovered(
        microphones: Result<Vec<WinAudioDevice>, AudioCaptureError>,
        applications: Result<Vec<WinAudioApplication>, AudioCaptureError>,
    ) -> Self {
        let error = microphones
            .as_ref()
            .err()
            .or_else(|| applications.as_ref().err())
            .map(ToString::to_string);
        let applications = applications.unwrap_or_default();
        // Only disambiguate applications with identical display names. Build
        // this index once per refresh, outside GPUI's per-frame render path.
        let mut names = HashMap::new();
        let mut duplicate_app_ids = HashSet::new();
        for app in &applications {
            if let Some(previous) = names.insert(app.name.to_ascii_lowercase(), &app.id) {
                duplicate_app_ids.insert(previous.clone());
                duplicate_app_ids.insert(app.id.clone());
            }
        }
        Self {
            microphones: microphones.unwrap_or_default(),
            applications,
            duplicate_app_ids,
            busy: false,
            error,
        }
    }

    pub(super) fn application_label<'a>(&self, app: &'a WinAudioApplication) -> &'a str {
        if self.duplicate_app_ids.contains(&app.id) {
            &app.id
        } else {
            &app.name
        }
    }

    pub(super) fn application_name(&self, id: &str) -> Option<&str> {
        self.applications
            .iter()
            .find(|app| app.id == id)
            .map(|app| app.name.as_str())
    }

    pub(super) fn microphone_name(&self, id: &str) -> Option<&str> {
        self.microphones
            .iter()
            .find(|device| device.id == id)
            .map(|device| device.name.as_str())
    }
}

impl SetupWindow {
    pub(super) fn reload_sources(&mut self, cx: &mut Context<Self>) {
        self.refresh_sources(cx, |_, _, _| {});
    }

    pub(super) fn refresh_sources(
        &mut self,
        cx: &mut Context<Self>,
        completed: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
    ) {
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| desktop.is_idle() && !desktop.sources.busy)
        else {
            return;
        };
        desktop.sources.busy = true;
        let task = desktop.runtime.spawn(async {
            let (microphones, applications) =
                tokio::join!(capture::list_microphones(), capture::list_applications());
            Sources::discovered(microphones, applications)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(desktop) = this.desktop.as_mut() else {
                    return;
                };
                let refreshed = result.is_ok();
                match result {
                    Ok(sources) => desktop.sources = sources,
                    Err(error) => {
                        desktop.sources.busy = false;
                        desktop.sources.error = Some(error.to_string());
                    }
                }
                completed(this, refreshed, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn toggle_chooser(&mut self, chooser: SourceChooser, cx: &mut Context<Self>) {
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.chooser = (desktop.chooser != Some(chooser)).then_some(chooser);
            cx.notify();
        }
    }

    fn choose_microphone(&mut self, enabled: bool, id: Option<String>, cx: &mut Context<Self>) {
        self.edit_settings(cx, |settings| {
            settings.preferences.audio.microphone_enabled = enabled;
            settings.preferences.audio.microphone_device_uid = id;
        });
    }

    fn choose_system(&mut self, app: Option<String>, all_audio: bool, cx: &mut Context<Self>) {
        self.edit_settings(cx, |settings| {
            let audio = &mut settings.preferences.audio;
            audio.system_audio_enabled = all_audio || app.is_some();
            audio.system_scope = if all_audio {
                SystemAudioScope::AllSystemAudio
            } else {
                SystemAudioScope::Application
            };
            audio.application_bundle_id = app;
        });
    }
}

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
    WhisperVariant(String),
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Device identifiers and selected executable paths are private.
        f.write_str("AudioChoice")
    }
}

impl Action {
    pub(super) fn available_on(&self, step: Step) -> bool {
        match self {
            Self::SpeechSettings | Self::WhisperVariant(_) => step == Step::Speech,
            _ => step == Step::Audio,
        }
    }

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
            Self::SpeechSettings | Self::WhisperVariant(_) => true,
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
            desktop.is_idle()
                && desktop
                    .guide()
                    .is_none_or(|guide| self.available_on(guide.step))
                && self.matches_chooser(desktop.chooser)
        }) else {
            return;
        };
        match self {
            Self::Toggle(chooser, _) => view.toggle_chooser(*chooser, cx),
            Self::MicrophoneOff => view.choose_microphone(false, None, cx),
            Self::DefaultMicrophone => view.choose_microphone(true, None, cx),
            Self::Device(id) if desktop.sources.microphone_name(id).is_some() => {
                view.choose_microphone(true, Some(id.clone()), cx)
            }
            Self::ComputerAudioOff => view.choose_system(None, false, cx),
            Self::AllComputerAudio => view.choose_system(None, true, cx),
            Self::Application(id) if desktop.sources.application_name(id).is_some() => {
                view.choose_system(Some(id.clone()), false, cx)
            }
            Self::Device(_) | Self::Application(_) => {}
            Self::Refresh(_) => view.reload_sources(cx),
            Self::SpeechSettings => view.open_speech_setup(cx),
            Self::WhisperVariant(model_id) if view.local_model_options_open => {
                // choose_local_model revalidates the bundled manifest before saving.
                view.choose_local_model(
                    DesktopLocalSpeechModel::Whisper {
                        model_id: model_id.clone(),
                    },
                    cx,
                )
            }
            Self::WhisperVariant(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_limits_audio_choices_to_the_page_that_painted_them() {
        let model = Action::WhisperVariant("whisper-small-q5_1".into());
        for step in [
            Step::Welcome,
            Step::Audio,
            Step::Speech,
            Step::Answers,
            Step::Ready,
        ] {
            assert_eq!(model.available_on(step), step == Step::Speech);
            assert_eq!(
                Action::SpeechSettings.available_on(step),
                step == Step::Speech
            );
            assert_eq!(
                Action::DefaultMicrophone.available_on(step),
                step == Step::Audio
            );
        }
    }

    #[test]
    fn one_failed_discovery_keeps_the_other_list_and_disambiguates_duplicate_names() {
        let app = |id: &str, name: &str| WinAudioApplication {
            id: id.into(),
            name: name.into(),
        };
        let sources = Sources::discovered(
            Err(AudioCaptureError::NoDevice),
            Ok(vec![
                app("one", "Call"),
                app("two", "News"),
                app("three", "CALL"),
                app("four", "Call"),
            ]),
        );
        assert!(sources.microphones.is_empty());
        assert_eq!(sources.application_name("three"), Some("CALL"));
        assert_eq!(sources.error, Some(AudioCaptureError::NoDevice.to_string()));
        let names = sources
            .applications
            .iter()
            .map(|app| sources.application_label(app))
            .collect::<Vec<_>>();
        assert_eq!(names, ["one", "News", "three", "four"]);
    }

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
