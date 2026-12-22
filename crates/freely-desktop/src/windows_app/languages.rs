//! Language choices apply to future meetings. Pin a rendered language to
//! its meeting or settings window and compare it again under the writer lock.
use super::{settings_window, Desktop, LiveMeeting, SetupWindow};
use anyhow::Result;
use freely_core::SessionPhase;
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, InterfaceLanguage};
use gpui::{Context, Window};
use uuid::Uuid;

/// Whether the speech language of the next meeting is a choice: Parakeet
/// hears it by itself, and some services keep theirs with the connection.
pub(super) fn can_choose_whisper_language(settings: &DesktopSettings) -> bool {
    settings.cloud_speech.as_ref().map_or_else(
        || listens_with_whisper(settings),
        |saved| freely_desktop::cloud_speech::uses_speech_language(saved.provider),
    )
}

fn listens_with_whisper(settings: &DesktopSettings) -> bool {
    freely_desktop::local_speech::WHISPER_ENGINE_LINKED
        && settings.cloud_speech.is_none()
        && matches!(
            settings.local_speech,
            DesktopLocalSpeechModel::Whisper { .. }
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WhisperLanguageSelection {
    pub(super) model: DesktopLocalSpeechModel,
    pub(super) language: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AnswerLanguageOwner {
    Meeting(Uuid),
    Settings(gpui::WindowId),
    Editor {
        editor: gpui::EntityId,
        revision: u64,
    },
}

fn set_next_answer_language(
    settings: &mut DesktopSettings,
    expected: &str,
    selected: &str,
) -> Result<()> {
    anyhow::ensure!(
        settings.preferences.ai.answer_language == expected,
        "{}",
        match settings.interface_language {
            InterfaceLanguage::English => {
                "The answer language was changed in another window. Close Freely and open it again."
            }
            InterfaceLanguage::Russian => {
                "Язык ответов изменили в другом окне. Закройте Freely и откройте снова."
            }
        }
    );
    settings.preferences.ai.answer_language = selected.to_owned();
    Ok(())
}

fn set_whisper_language(
    settings: &mut DesktopSettings,
    expected: &WhisperLanguageSelection,
    language: &str,
) -> Result<()> {
    anyhow::ensure!(
        listens_with_whisper(settings)
            && settings.local_speech == expected.model
            && settings.preferences.audio.speech_language == expected.language,
        "{}",
        match settings.interface_language {
            InterfaceLanguage::English => {
                "The Whisper model or its language was changed in another window. Close Freely and open it again."
            }
            InterfaceLanguage::Russian => {
                "Модель Whisper или её язык изменили в другом окне. Закройте Freely и откройте снова."
            }
        }
    );
    settings.preferences.audio.speech_language = language.to_owned();
    Ok(())
}

/// The same for the settings pages, where the language may belong to a
/// cloud service.
fn set_speech_language(
    settings: &mut DesktopSettings,
    shown: &DesktopSettings,
    language: &str,
) -> Result<()> {
    anyhow::ensure!(
        can_choose_whisper_language(settings)
            && settings.cloud_speech == shown.cloud_speech
            && settings.local_speech == shown.local_speech
            && settings.preferences.audio.speech_language
                == shown.preferences.audio.speech_language,
        "{}",
        match settings.interface_language {
            InterfaceLanguage::English => {
                "How speech becomes text was changed in another window. Close Freely and open it again."
            }
            InterfaceLanguage::Russian => {
                "Способ расшифровки изменили в другом окне. Закройте Freely и откройте снова."
            }
        }
    );
    settings.preferences.audio.speech_language = language.to_owned();
    Ok(())
}

impl SetupWindow {
    pub(super) fn choose_whisper_language(
        &mut self,
        language: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let guide = self.primary_window(window)
            && self
                .active_guide()
                .is_some_and(|page| page.step == super::Step::Speech);
        let prepare = self.primary_window(window)
            && self.prepare_part == Some(super::preparation::Part::Transcription);
        // The page of the saved cloud service has the same choice.
        let editor = self.primary_window(window) && self.speech_setup.is_some();
        let settings = self
            .settings_for_window(window)
            .is_some_and(|settings| settings.section == settings_window::Section::Audio);
        if !self.settings_accepts_control(window)
            || !(guide || prepare || editor || settings)
            || !self.settings_chrome_visible()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if !desktop.is_idle() || !can_choose_whisper_language(&desktop.settings) {
            return;
        }
        let shown = desktop.settings.clone();
        desktop.error = desktop
            .edit_settings_checked(|settings| set_speech_language(settings, &shown, language))
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    /// Changes the speech language of a cloud service before its audio is
    /// allowed. What the person would agree to is then another request, so
    /// Freely asks again with the new words.
    pub(super) fn choose_consent_language(
        &mut self,
        request: Uuid,
        language: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.primary_window(window) {
            return;
        }
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| can_choose_whisper_language(&desktop.settings))
        else {
            return;
        };
        let asked = self
            .speech_consent
            .as_ref()
            .is_some_and(|start| start.id == request && start.consent.matches(&desktop.settings));
        if !asked || desktop.settings.preferences.audio.speech_language == language {
            return;
        }
        let shown = desktop.settings.clone();
        if let Err(error) = desktop
            .edit_settings_checked(|settings| set_speech_language(settings, &shown, language))
        {
            desktop.error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.speech_consent = None;
        self.start_meeting(window, cx);
        cx.notify();
    }

    fn meeting_for_next_preferences(&self) -> Option<(&Desktop, &LiveMeeting)> {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.settings_window.is_some()
            || self.context_settings.is_some()
            || self.hint_shortcut_editor.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
        {
            return None;
        }
        let desktop = self.desktop.as_ref().filter(|desktop| !desktop.stopping)?;
        let live = desktop.meeting.as_ref()?;
        if live.is_compact()
            || live.confirm_end
            || !matches!(
                live.status.phase,
                SessionPhase::Running | SessionPhase::Paused | SessionPhase::Recovering
            )
        {
            return None;
        }
        Some((desktop, live))
    }

    pub(super) fn next_answer_language(&self) -> Option<(Uuid, &str)> {
        let (desktop, live) = self.meeting_for_next_preferences()?;
        Some((
            live.status.session_id?,
            &desktop.settings.preferences.ai.answer_language,
        ))
    }

    pub(super) fn next_whisper_language(&self) -> Option<(Uuid, &DesktopLocalSpeechModel, &str)> {
        let (desktop, live) = self.meeting_for_next_preferences()?;
        let model = live.local_speech_model.as_ref()?;
        if self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || !desktop.pending_settings.is_idle()
            || !listens_with_whisper(&desktop.settings)
            || model != &desktop.settings.local_speech
        {
            return None;
        }
        Some((
            live.status.session_id?,
            model,
            &desktop.settings.preferences.audio.speech_language,
        ))
    }

    pub(super) fn choose_next_whisper_language(
        &mut self,
        session: Uuid,
        expected: &WhisperLanguageSelection,
        selected: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.primary_window(window)
            || !window.is_window_active()
            || self.next_whisper_language()
                != Some((session, &expected.model, expected.language.as_str()))
            || selected == expected.language
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        desktop.error = desktop
            .edit_settings_checked(|settings| set_whisper_language(settings, expected, selected))
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    pub(super) fn settings_answer_language(
        &self,
        settings: &settings_window::SettingsWindow,
    ) -> Option<&str> {
        if settings.section != settings_window::Section::Answers || !self.can_open_settings() {
            return None;
        }
        let desktop = self.desktop.as_ref()?;
        Some(desktop.settings.preferences.ai.answer_language.as_str())
    }

    pub(super) fn choose_answer_language(
        &mut self,
        owner: AnswerLanguageOwner,
        expected: &str,
        selected: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let current = match owner {
            AnswerLanguageOwner::Meeting(session) if self.primary_window(window) => self
                .next_answer_language()
                .filter(|(current, _)| *current == session)
                .map(|(_, language)| language),
            AnswerLanguageOwner::Settings(id) if window.is_window_active() => self
                .settings_for_window(window)
                .filter(|settings| settings.handle.window_id() == id)
                .and_then(|settings| self.settings_answer_language(settings)),
            AnswerLanguageOwner::Editor { .. }
                if window.is_window_active()
                    && self.settings_accepts_control(window)
                    && !self.display_ui_hidden()
                    && !self.native_dialog_open()
                    && self
                        .answer_setup
                        .as_ref()
                        .is_some_and(|editor| editor.language_owner() == owner) =>
            {
                self.desktop
                    .as_ref()
                    .filter(|desktop| desktop.is_idle())
                    .map(|desktop| desktop.settings.preferences.ai.answer_language.as_str())
            }
            _ => None,
        };
        if current != Some(expected) || selected == expected {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        desktop.error = desktop
            .edit_settings_checked(|settings| {
                set_next_answer_language(settings, expected, selected)
            })
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{
        CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, DesktopSettingsStore,
    };

    fn cloud(provider: CloudSpeechProvider) -> DesktopSettings {
        let mut settings = DesktopSettings::default();
        settings.cloud_speech = Some(CloudSpeechSettings::new(
            provider,
            CloudSpeechRegion::Global,
            "fixture".into(),
        ));
        settings
    }

    #[test]
    fn a_service_that_takes_the_speech_language_offers_it_like_whisper() {
        assert!(!can_choose_whisper_language(&DesktopSettings::default()));
        assert!(can_choose_whisper_language(&cloud(
            CloudSpeechProvider::Deepgram
        )));
        assert!(!can_choose_whisper_language(&cloud(
            CloudSpeechProvider::GoogleCloudSpeech
        )));
        // A choice never lands on another service or an older language.
        let shown = cloud(CloudSpeechProvider::Deepgram);
        let mut saved = cloud(CloudSpeechProvider::AssemblyAi);
        assert!(set_speech_language(&mut saved, &shown, "ru").is_err());
        let mut saved = shown.clone();
        set_speech_language(&mut saved, &shown, "ru").unwrap();
        assert_eq!(saved.preferences.audio.speech_language, "ru");
        assert!(set_speech_language(&mut saved, &shown, "auto").is_err());
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn whisper_language_edit_preserves_the_rest_of_the_saved_configuration() {
        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let mut writer = store.open_writer().unwrap();
        let model = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        let mut original = DesktopSettings::default();
        original.interface_language = InterfaceLanguage::Russian;
        original.local_speech = model.clone();
        original.preferences.audio.speech_language = "en-US".into();
        original.preferences.ai.answer_language = "French".into();
        original
            .preferences
            .select_meeting_preset(freely_storage::MeetingContextPreset::WorkMeeting)
            .unwrap();
        writer.save(&original).unwrap();

        let selection = WhisperLanguageSelection {
            model,
            language: original.preferences.audio.speech_language.clone(),
        };
        let mut edited = store.read_existing().unwrap();
        set_whisper_language(&mut edited, &selection, "ru").unwrap();
        writer.save(&edited).unwrap();
        let mut expected = original.clone();
        expected.preferences.audio.speech_language = "ru".into();
        assert_eq!(store.read_existing().unwrap(), expected);
        assert_ne!(original.preferences.audio, edited.preferences.audio);

        let mut changed_language = original.clone();
        changed_language.preferences.audio.speech_language = "en".into();
        let mut changed_model = original.clone();
        changed_model.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-large-v3-turbo".into(),
        };
        let mut cloud = original;
        cloud.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        for mut stale in [changed_language, changed_model, cloud] {
            let unchanged = stale.clone();
            assert!(set_whisper_language(&mut stale, &selection, "auto").is_err());
            assert_eq!(stale, unchanged);
        }
    }

    #[test]
    fn next_answer_language_save_changes_only_the_expected_value() {
        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let mut writer = store.open_writer().unwrap();
        let mut original = DesktopSettings::default();
        original.interface_language = InterfaceLanguage::Russian;
        original.preferences.ai.answer_language = "Serbian".into();
        original.preferences.audio.speech_language = "en-US".into();
        original.api_answer = Some(freely_storage::ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::OpenAi,
            "fixture-model".into(),
        ));
        writer.save(&original).unwrap();

        let mut edited = store.read_existing().unwrap();
        assert!(set_next_answer_language(&mut edited, "English", "Russian").is_err());
        assert_eq!(edited, original);
        set_next_answer_language(&mut edited, "Serbian", "Russian").unwrap();
        writer.save(&edited).unwrap();
        original.preferences.ai.answer_language = "Russian".into();
        assert_eq!(store.read_existing().unwrap(), original);
    }
}
