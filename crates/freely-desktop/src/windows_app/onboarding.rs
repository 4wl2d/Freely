//! The guided setup edits the same profile and opens the same provider
//! editors as ordinary meeting preparation. No source is captured here.
use super::preparation::Part;
use super::{Desktop, InterfaceLanguage, SetupWindow, Step};
use anyhow::{bail, Result};
use freely_desktop::windows_onboarding::{checkpoint, Action, Audio, Guide};
use gpui::Context;

impl Desktop {
    pub(super) fn guide(&self) -> Option<Guide> {
        let step = self.onboarding.filter(|_| self.is_idle())?;
        let audio = &self.settings.preferences.audio;
        let microphone = audio.microphone_device_uid.as_deref().map_or_else(
            || !self.sources.microphones.is_empty(),
            |id| self.sources.microphone_name(id).is_some(),
        );
        let application = audio
            .application_bundle_id
            .as_deref()
            .is_some_and(|id| self.sources.application_name(id).is_some());
        Some(Guide::new(
            step,
            Audio::inspect(audio, self.sources.busy, microphone, application),
            self.speech_settled(),
            self.settings.has_answer_provider() && !self.answers_rejected(),
        ))
    }

    pub(super) fn guide_allows_start(&self) -> bool {
        self.guide().is_none_or(|guide| guide.step == Step::Ready)
    }

    /// Approval is bound to the choices shown before discovery. A long model
    /// download or sign-in can outlive a microphone or the selected call app.
    fn ready_after_refresh(
        &mut self,
        from: Step,
        reviewed: &freely_storage::DesktopSettings,
        refreshed: bool,
    ) -> bool {
        if !self.is_idle() || self.onboarding != Some(from) || &self.settings != reviewed {
            return false;
        }
        if !refreshed {
            // A failed task leaves the old inventory in place for ordinary
            // source pickers. The guide must never use that cache for approval.
            self.sources.microphones.clear();
            self.sources.applications.clear();
        }
        // Every other step gives way to Audio as soon as a source is missing.
        // Audio itself is on screen either way, so it has to be settled.
        let heard = self.guide().is_some_and(|page| match from {
            Step::Audio => page.next(Action::ConfirmAudio).is_some(),
            _ => page.step != Step::Audio,
        });
        if !refreshed || !heard {
            self.onboarding = Some(Step::Audio);
            return false;
        }
        true
    }

    fn save_progress(&mut self, from: Step, next: Step) -> Result<()> {
        if next == Step::Welcome {
            return Ok(());
        }
        let mut writer = self.settings_store.open_writer()?;
        let (mut saved, revision) = self.settings_store.read_with_revision()?;
        if from == Step::Welcome || revision.is_none() {
            // Switching language previews the translation without creating a profile.
            saved.interface_language = self.settings.interface_language;
        }
        if saved != self.settings || (revision.is_none() && from != Step::Welcome) {
            self.settings = saved;
            if revision.is_none() {
                self.onboarding = Some(Step::Welcome);
            }
            bail!(
                "{}",
                match self.settings.interface_language {
                    InterfaceLanguage::English =>
                        "Settings changed. Review your choices and try again.",
                    InterfaceLanguage::Russian =>
                        "Настройки изменились. Проверьте выбор и повторите попытку.",
                }
            );
        }
        checkpoint(&mut saved, next);
        writer.save(&saved)?;
        self.settings = saved;
        Ok(())
    }
}

impl SetupWindow {
    pub(super) fn active_guide(&self) -> Option<Guide> {
        if self.display_ui_hidden()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || !self.settings_chrome_visible()
            || self.settings_window.is_some()
            || self.actions.is_some()
            || self.speech_consent.is_some()
            || self.pending_plan_start.is_some()
        {
            return None;
        }
        self.desktop.as_ref()?.guide()
    }

    pub(super) fn preview_language(&mut self, cx: &mut Context<Self>) {
        if !self
            .active_guide()
            .is_some_and(|guide| guide.step == Step::Welcome)
        {
            return;
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.settings.interface_language = match desktop.settings.interface_language {
                InterfaceLanguage::English => InterfaceLanguage::Russian,
                InterfaceLanguage::Russian => InterfaceLanguage::English,
            };
            cx.notify();
        }
    }

    pub(super) fn meeting_options(&mut self, cx: &mut Context<Self>) {
        if self
            .active_guide()
            .is_some_and(|guide| guide.step == Step::Ready)
        {
            if let Some(desktop) = &mut self.desktop {
                desktop.onboarding = None;
                self.reviewing = false;
                self.prepare_part = None;
                cx.notify();
            }
        }
    }

    /// The notes of Review are those of Prepare, so its row leads there.
    pub(super) fn review_notes(&mut self, cx: &mut Context<Self>) {
        self.meeting_options(cx);
        self.open_part(Part::Notes, cx);
    }

    /// Goes back from Review to the step that settles a row. The step then
    /// leads back to Review, and what was decided about AI stays.
    pub(super) fn review_step(&mut self, step: Step, cx: &mut Context<Self>) {
        if !self
            .active_guide()
            .is_some_and(|guide| guide.step == Step::Ready)
        {
            return;
        }
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        if let Err(error) = desktop.save_progress(Step::Ready, step) {
            desktop.error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.reviewing = true;
        self.show_step(step, cx);
    }

    /// Where an action leads. A step that Review opened leads back to it.
    fn guide_step_after(&self, action: Action) -> Option<Step> {
        let guide = self.active_guide()?;
        match self.reviewing {
            true => guide.next_in_review(action),
            false => guide.next(action),
        }
    }

    /// The way on of the step on screen leads back to Review, which opened
    /// it. The look at the sources before that does not change the words.
    pub(super) fn returns_to_review(&self) -> bool {
        self.reviewing
            && self.active_guide().is_some_and(|guide| {
                guide.step != Step::Answers
                    && (guide.audio == Audio::Checking
                        || guide.next_in_review(Action::Back) == Some(Step::Ready))
            })
    }

    pub(super) fn guide_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.guide_step_after(action) == Some(Step::Ready) {
            let (Some(guide), Some(desktop)) = (self.active_guide(), &self.desktop) else {
                return;
            };
            let reviewed = desktop.settings.clone();
            self.refresh_sources(cx, move |view, refreshed, cx| {
                if view.desktop.as_mut().is_some_and(|desktop| {
                    desktop.ready_after_refresh(guide.step, &reviewed, refreshed)
                }) {
                    view.apply_guide_action(action, cx);
                }
            });
            return;
        }
        self.apply_guide_action(action, cx);
    }

    fn apply_guide_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(guide) = self.active_guide() else {
            return;
        };
        let Some(next) = self.guide_step_after(action) else {
            return;
        };
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        if let Err(error) = desktop.save_progress(guide.step, next) {
            desktop.error = Some(error.to_string());
            if desktop.onboarding != Some(Step::Welcome) {
                self.prepare_model(false, cx);
                self.reload_sources(cx);
            }
            cx.notify();
            return;
        }
        if guide.step == Step::Answers && action != Action::Back {
            // Per-meeting opt-out, independent of the saved answer connection.
            self.transcription_only = action == Action::TranscriptionOnly;
        }
        self.reviewing = false;
        self.show_step(next, cx);
        if action == Action::Begin {
            self.prepare_model(false, cx);
            self.refresh_sources(cx, |view, _, cx| {
                let first = view
                    .active_guide()
                    .is_some_and(|guide| guide.step == Step::Audio);
                if first {
                    view.suggest_call_app(cx);
                }
            });
        }
    }

    /// Lists that were open on the step it leaves do not stay open.
    fn show_step(&mut self, step: Step, cx: &mut Context<Self>) {
        if let Some(desktop) = &mut self.desktop {
            desktop.onboarding = Some(step);
            desktop.chooser = None;
            desktop.local_model.waiting = None;
            desktop.error = None;
        }
        self.local_model_options_open = false;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, CloudSpeechProvider, CloudSpeechRegion,
        CloudSpeechSettings, SystemAudioScope, WindowsSetup,
    };

    #[tokio::test]
    async fn language_preview_is_ephemeral_and_stale_setup_cannot_override_a_new_choice() {
        let root = tempfile::tempdir().unwrap();
        let load = || {
            Desktop::load(
                root.path().to_owned(),
                tokio::runtime::Handle::current(),
                Default::default(),
            )
            .unwrap()
        };
        let mut desktop = load();
        assert_eq!(desktop.onboarding, Some(Step::Welcome));
        desktop.settings.interface_language = InterfaceLanguage::Russian;
        assert!(!desktop.settings_store.file_path().exists());
        desktop.save_progress(Step::Welcome, Step::Audio).unwrap();
        let mut reopened = load();
        assert_eq!(reopened.onboarding, Some(Step::Audio));
        assert_eq!(
            reopened.settings.interface_language,
            InterfaceLanguage::Russian
        );
        assert!(!reopened.settings.preferences.onboarding_completed);
        desktop
            .edit_settings(|s| s.preferences.audio.microphone_enabled = false)
            .unwrap();
        assert!(reopened.save_progress(Step::Audio, Step::Speech).is_err());
        assert!(!reopened.settings.preferences.audio.microphone_enabled);
        assert_eq!(load().settings.windows_setup, Some(WindowsSetup::Audio));
        reopened
            .settings_store
            .open_writer()
            .unwrap()
            .clear_configuration()
            .unwrap();
        assert!(reopened.save_progress(Step::Audio, Step::Speech).is_err());
        assert_eq!(reopened.onboarding, Some(Step::Welcome));
        assert_eq!(
            reopened.settings.interface_language,
            InterfaceLanguage::Russian
        );
        assert!(!reopened.settings_store.file_path().exists());
    }

    #[tokio::test]
    async fn review_rechecks_both_sources_and_cannot_publish_a_stale_decision() {
        use freely_platform_win::wasapi_capture::{WinAudioApplication, WinAudioDevice};
        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::load(
            root.path().to_owned(),
            tokio::runtime::Handle::current(),
            Default::default(),
        )
        .unwrap();
        desktop.onboarding = Some(Step::Answers);
        let audio = &mut desktop.settings.preferences.audio;
        audio.microphone_device_uid = Some("headset".into());
        audio.system_audio_enabled = true;
        audio.application_bundle_id = Some("meeting-app".into());
        desktop.settings.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        let reviewed = desktop.settings.clone();
        let mic = WinAudioDevice {
            id: "headset".into(),
            name: "Mic".into(),
        };
        let app = WinAudioApplication {
            id: "meeting-app".into(),
            name: "Call".into(),
        };
        desktop.sources.microphones.push(mic.clone());
        desktop.sources.applications.push(app.clone());
        assert!(!desktop.ready_after_refresh(Step::Audio, &reviewed, true));
        assert!(desktop.ready_after_refresh(Step::Answers, &reviewed, true));
        desktop.sources.applications.clear();
        assert!(!desktop.ready_after_refresh(Step::Answers, &reviewed, true));
        assert_eq!(desktop.guide().unwrap().audio, Audio::MissingApplication);
        desktop.sources.applications.push(app);
        desktop.onboarding = Some(Step::Answers);
        desktop.sources.microphones.clear();
        assert!(!desktop.ready_after_refresh(Step::Answers, &reviewed, true));
        assert_eq!(desktop.guide().unwrap().audio, Audio::MissingMicrophone);
        desktop.sources.microphones.push(mic);
        desktop.onboarding = Some(Step::Answers);
        desktop.settings.preferences.audio.system_audio_enabled = false;
        assert!(!desktop.ready_after_refresh(Step::Answers, &reviewed, true));
        desktop.settings = reviewed.clone();
        assert!(!desktop.ready_after_refresh(Step::Answers, &reviewed, false));
        assert_eq!(desktop.guide().unwrap().step, Step::Audio);
        assert!(!desktop.can_start(true));
        assert!(!desktop.settings.preferences.onboarding_completed);
    }

    #[tokio::test]
    async fn audio_opened_from_review_leads_back_only_while_its_sources_are_there() {
        use freely_platform_win::wasapi_capture::{WinAudioApplication, WinAudioDevice};
        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::load(
            root.path().to_owned(),
            tokio::runtime::Handle::current(),
            Default::default(),
        )
        .unwrap();
        let audio = &mut desktop.settings.preferences.audio;
        audio.microphone_device_uid = Some("headset".into());
        audio.system_audio_enabled = true;
        audio.application_bundle_id = Some("meeting-app".into());
        desktop.settings.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        let writer = desktop.settings_store.open_writer();
        writer.unwrap().save(&desktop.settings).unwrap();
        desktop.sources.microphones.push(WinAudioDevice {
            id: "headset".into(),
            name: "Mic".into(),
        });
        desktop.sources.applications.push(WinAudioApplication {
            id: "meeting-app".into(),
            name: "Call".into(),
        });
        desktop.save_progress(Step::Answers, Step::Ready).unwrap();
        for action in [Action::ConfirmAudio, Action::Back] {
            desktop.save_progress(Step::Ready, Step::Audio).unwrap();
            desktop.onboarding = Some(Step::Audio);
            let reviewed = desktop.settings.clone();
            assert!(desktop.ready_after_refresh(Step::Audio, &reviewed, true));
            let next = desktop.guide().unwrap().next_in_review(action);
            assert_eq!(next, Some(Step::Ready));
            desktop.save_progress(Step::Audio, Step::Ready).unwrap();
            desktop.onboarding = next;
            assert!(desktop.can_start(true));
        }
        // The call app was closed in the meantime.
        desktop.onboarding = Some(Step::Audio);
        let reviewed = desktop.settings.clone();
        desktop.sources.applications.clear();
        assert!(!desktop.ready_after_refresh(Step::Audio, &reviewed, true));
        assert_eq!(desktop.guide().unwrap().audio, Audio::MissingApplication);
        assert!(!desktop.ready_after_refresh(Step::Audio, &reviewed, false));
        assert!(desktop.sources.microphones.is_empty());
        // Prepare holds Start back for the same reason.
        desktop.onboarding = None;
        assert!(!desktop.can_start(true));
    }

    #[tokio::test]
    async fn rejection_gates_both_start_paths_but_transcription_only_skips_answer_auth() {
        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::load(
            root.path().to_owned(),
            tokio::runtime::Handle::current(),
            Default::default(),
        )
        .unwrap();
        let speech = || {
            CloudSpeechSettings::new(
                CloudSpeechProvider::Deepgram,
                CloudSpeechRegion::EuropeanUnion,
                "nova-3".into(),
            )
        };
        desktop.settings.preferences.audio.microphone_enabled = false;
        desktop.settings.preferences.audio.system_audio_enabled = true;
        desktop.settings.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        desktop.settings.cloud_speech = Some(speech());
        desktop.settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "test".into(),
        ));
        desktop.onboarding = Some(Step::Ready);
        assert!(desktop.can_start(false));
        desktop.reject_answers();
        assert_eq!(desktop.guide().unwrap().step, Step::Answers);
        assert_eq!(desktop.guide().unwrap().next(Action::UseAnswers), None);
        assert!(!desktop.can_start(false));
        assert!(!desktop.guide_allows_start());
        desktop.onboarding = desktop.guide().unwrap().next(Action::TranscriptionOnly);
        assert!(desktop.can_start(true));
        assert!(!desktop.can_start(false));
        assert!(!desktop.can_change_answer_mode(true));
        desktop.onboarding = Some(Step::Answers);
        desktop.confirm_answers();
        assert_eq!(
            desktop.guide().unwrap().next(Action::UseAnswers),
            Some(Step::Ready)
        );
        desktop.onboarding = Some(Step::Ready);
        desktop.note_start_failure(&freely_stt::CloudSpeechError::Authentication.into());
        assert_eq!(desktop.guide().unwrap().step, Step::Speech);
        assert!(!desktop.guide_allows_start());
        assert!(!desktop.can_start(true));
        assert!(!desktop.can_start(false));
        desktop.onboarding = None;
        assert!(!desktop.can_start(true));
        desktop.settings.cloud_speech = Some(speech());
        assert!(desktop.guide_allows_start());
        assert!(desktop.can_start(false));
        desktop.reject_answers();
        assert!(!desktop.can_start(false));
        assert!(desktop.can_start(true));
        desktop.settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "replacement".into(),
        ));
        assert!(desktop.can_start(false));
    }
}
