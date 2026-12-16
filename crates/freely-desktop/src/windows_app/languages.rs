//! Language choices apply to future meetings. Pin a rendered language to
//! its meeting or settings window and compare it again under the writer lock.
use super::{settings_window, Desktop, LiveMeeting, SetupWindow};
use anyhow::Result;
use freely_core::SessionPhase;
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, InterfaceLanguage};
use gpui::{Context, Window};
use uuid::Uuid;

pub(super) fn can_choose_whisper_language(settings: &DesktopSettings) -> bool {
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
                "The saved answer language changed. Reopen Freely to load it."
            }
            InterfaceLanguage::Russian => {
                "Сохранённый язык ответов изменился. Откройте Freely заново."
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
        can_choose_whisper_language(settings)
            && settings.local_speech == expected.model
            && settings.preferences.audio.speech_language == expected.language,
        "{}",
        match settings.interface_language {
            InterfaceLanguage::English => {
                "The saved Whisper model or language changed. Reopen Freely to load it."
            }
            InterfaceLanguage::Russian => {
                "Сохранённая модель Whisper или язык изменились. Откройте Freely заново."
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
        let settings = self
            .settings_for_window(window)
            .is_some_and(|settings| settings.section == settings_window::Section::Audio);
        if !self.settings_accepts_control(window)
            || !(guide || settings)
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
        let expected = WhisperLanguageSelection {
            model: desktop.settings.local_speech.clone(),
            language: desktop.settings.preferences.audio.speech_language.clone(),
        };
        desktop.error = desktop
            .edit_settings_checked(|settings| set_whisper_language(settings, &expected, language))
            .err()
            .map(|error| error.to_string());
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
            || !can_choose_whisper_language(&desktop.settings)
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
    use freely_storage::DesktopSettingsStore;

    #[cfg(feature = "whisper-local")]
    #[test]
    fn whisper_language_edit_preserves_the_rest_of_the_saved_configuration() {
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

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
