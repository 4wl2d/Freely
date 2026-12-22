//! Build one immutable meeting from the host's reviewed settings revision.
//!
//! Preparation may wait for a credential prompt or a provider catalog. It
//! cannot start audio. The service checks for interruptions again before
//! consuming the prepared meeting and starting the coordinator.

use super::fixture::{self, FixtureCapture};
use super::native_capture::NativeCapture;
use super::plan_relay::PlanEndpoint;
use super::providers::{AnswerConnections, SessionGrokRetirement};
use super::speech::{LocalSpeech, Speech};
use super::ui::SessionUi;
use anyhow::{Context, Result};
use freely_app::{AppStateSlices, AudioCaptureBackend, ProviderFactory, SessionCoordinator};
use freely_desktop::macos_model::bundled_speech_model;
use freely_desktop::macos_screen_context::{MacScreenContext, ScreenContextRecipient};
use freely_desktop::scene_trace;
use freely_llm::{LlmProviding, SharedRequestBudget};
use freely_mac_host::local::{
    application_directory, read_application_preferences, DESKTOP_RELEASE,
};
use freely_mac_host::protocol::{MeetingStartContext, SessionInitialization};
use freely_storage::{AppPreferences, DesktopSettings, DesktopSettingsStore, SystemAudioScope};
use std::path::Path;
use std::sync::Arc;

pub(super) struct PreparedSession {
    preferences: AppPreferences,
    context: MeetingStartContext,
    capture: Arc<dyn AudioCaptureBackend>,
    speech: Speech,
    provider: ProviderFactory,
    request_budget: Arc<SharedRequestBudget>,
    screen_recipient: Option<ScreenContextRecipient>,
    use_grok_build: bool,
    transcription_only: bool,
}

pub(super) struct StartedSession {
    pub(super) coordinator: Arc<SessionCoordinator>,
    pub(super) screen_capture: Arc<MacScreenContext>,
    pub(super) transcription_only: bool,
    pub(super) local_speech: Option<Arc<LocalSpeech>>,
}

fn committed_meeting_settings(
    store: &DesktopSettingsStore,
    expected: Option<[u8; 32]>,
    transcription_only: bool,
) -> Result<DesktopSettings> {
    let (settings, revision) = store
        .read_with_revision()
        .context("Could not load Freely settings")?;
    anyhow::ensure!(
        expected.is_some() && revision == expected,
        "Meeting settings changed. Review the sources and start again."
    );
    Ok(settings.for_meeting(transcription_only))
}

impl PreparedSession {
    pub(super) async fn open(
        request: SessionInitialization,
        ui: &SessionUi,
        retirement: &SessionGrokRetirement,
        plan_endpoint: Option<PlanEndpoint>,
    ) -> Result<Self> {
        let plan = match (plan_endpoint, request.plan) {
            (None, None) => None,
            (Some(endpoint), Some(scope)) if DESKTOP_RELEASE && !request.transcription_only => {
                Some((endpoint, scope))
            }
            _ => anyhow::bail!("The meeting is missing a matching ChatGPT Plan relay"),
        };
        let executable = std::env::current_exe()?;
        let directory = application_directory()?;
        let connections = AnswerConnections {
            executable: &executable,
            directory: &directory,
            keychain: ui.keychain_interaction.clone(),
            retirement,
        };
        if !DESKTOP_RELEASE {
            anyhow::ensure!(
                request.cloud_speech.is_none(),
                "Cloud transcription requires Freely Desktop"
            );
            return Self::preview(connections, ui, request.context);
        }

        let store = DesktopSettingsStore::new(&directory);
        let revision = request.settings_revision;
        let settings = committed_meeting_settings(&store, revision, request.transcription_only)?;
        ui.set_menu_language(settings.interface_language);
        let plan = match plan {
            Some((endpoint, scope)) => {
                Some(endpoint.connect(scope, &store, &settings, revision).await?)
            }
            None => {
                anyhow::ensure!(
                    settings.chatgpt_answer.is_none(),
                    "The selected ChatGPT Plan requires an authenticated meeting relay"
                );
                None
            }
        };
        let speech = Speech::desktop(&settings, request.cloud_speech, &executable, ui)?;
        let request_budget = Arc::new(SharedRequestBudget::default());
        let provider = connections
            .desktop(&settings, plan, request_budget.clone())
            .await?;
        // Account binding or a Keychain prompt may outlive the approved settings.
        committed_meeting_settings(&store, revision, false)?;

        let screen_recipient = settings
            .api_answer
            .as_ref()
            .and_then(ScreenContextRecipient::verified);
        let transcription_only = !settings.has_answer_provider();
        Ok(Self {
            preferences: settings.preferences,
            context: request.context,
            capture: Arc::new(NativeCapture::new(ui.audio_authorization.clone())),
            speech,
            provider,
            request_budget,
            screen_recipient,
            use_grok_build: false,
            transcription_only,
        })
    }

    fn preview(
        connections: AnswerConnections<'_>,
        ui: &SessionUi,
        context: MeetingStartContext,
    ) -> Result<Self> {
        let (bundle, installer) = bundled_speech_model(connections.executable)?;
        let speech = Speech::Local(Arc::new(LocalSpeech::parakeet(
            installer,
            connections.executable,
        )?));
        let capture: Arc<dyn AudioCaptureBackend>;
        let provider: ProviderFactory;
        let preferences;
        let use_grok_build;
        if let Some(path) = std::env::var_os("FREELY_PREVIEW_FIXTURE") {
            let mut fixture_preferences = AppPreferences::default();
            fixture_preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
            fixture_preferences.ai.automatic_answers = false;
            fixture_preferences.ai.experimental_speculation = false;
            preferences = fixture_preferences;
            capture = Arc::new(FixtureCapture::open(Path::new(&path))?);
            provider = Arc::new(fixture_provider);
            use_grok_build = false;
        } else {
            preferences = read_application_preferences(connections.directory)
                .context("Could not load Freely preferences")?;
            (provider, use_grok_build) = connections.preview(&preferences, &bundle)?;
            capture = Arc::new(NativeCapture::new(ui.audio_authorization.clone()));
        }
        Ok(Self {
            preferences,
            context,
            capture,
            speech,
            provider,
            request_budget: Arc::default(),
            screen_recipient: None,
            use_grok_build,
            transcription_only: false,
        })
    }

    pub(super) fn start(self) -> StartedSession {
        scene_trace::enable_session_diagnostics();
        let screen_capture = Arc::new(MacScreenContext::new(self.screen_recipient));
        let coordinator = SessionCoordinator::new(
            Arc::new(AppStateSlices::new()),
            self.capture,
            screen_capture.clone(),
            self.request_budget,
            self.speech.factory(),
            self.provider,
        );
        let context = if self.transcription_only {
            MeetingStartContext::default()
        } else {
            self.context
        };
        let local_speech = match self.speech {
            Speech::Local(speech) => {
                coordinator.start(
                    self.preferences,
                    context.notes,
                    context.pinned_facts,
                    self.transcription_only,
                    self.use_grok_build,
                );
                Some(speech)
            }
            Speech::Cloud(grant) => {
                coordinator.start_with_cloud_speech(
                    self.preferences,
                    context.notes,
                    context.pinned_facts,
                    self.transcription_only,
                    self.use_grok_build,
                    *grant,
                );
                None
            }
        };
        StartedSession {
            coordinator,
            screen_capture,
            transcription_only: self.transcription_only,
            local_speech,
        }
    }
}

fn fixture_provider(
    _: &freely_storage::AiPreferences,
    _: Arc<SharedRequestBudget>,
    _: bool,
) -> Arc<dyn LlmProviding> {
    Arc::new(fixture::FixtureProvider::new(fixture::evidence_marker(
        "network-error",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_start_rejects_missing_or_replaced_settings_even_without_a_plan() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        assert!(committed_meeting_settings(&store, None, false).is_err());
        let mut selected = freely_storage::DesktopSettings::default();
        store.open_writer().unwrap().save(&selected).unwrap();
        let revision = store.read_with_revision().unwrap().1;
        assert_eq!(
            committed_meeting_settings(&store, revision, false).unwrap(),
            selected
        );
        assert!(committed_meeting_settings(&store, None, false).is_err());
        selected.preferences.audio.system_audio_enabled = true;
        selected.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        store.open_writer().unwrap().save(&selected).unwrap();
        assert!(committed_meeting_settings(&store, revision, false).is_err());
        let next = store.read_with_revision().unwrap().1;
        assert_eq!(
            committed_meeting_settings(&store, next, false).unwrap(),
            selected
        );
        selected.api_answer = Some(freely_storage::ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::OpenAi,
            "fixture".into(),
        ));
        store.open_writer().unwrap().save(&selected).unwrap();
        assert!(committed_meeting_settings(&store, next, false).is_err());
    }

    #[test]
    fn one_meeting_can_skip_answers_without_disconnecting_or_changing_speech() {
        use freely_storage::{
            ApiAnswerProvider, ApiAnswerSettings, CloudSpeechProvider, CloudSpeechRegion,
            CloudSpeechSettings, DesktopSettings,
        };
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut saved = DesktopSettings::default();
        saved.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "fixture".into(),
        ));
        saved.approve_automatic_answers(true).unwrap();
        saved.set_speculative_answers(true).unwrap();
        saved.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "exact-model".into(),
        ));
        store.open_writer().unwrap().save(&saved).unwrap();
        let revision = store.read_with_revision().unwrap().1;
        let one = committed_meeting_settings(&store, revision, true).unwrap();
        assert!(one.same_answer_routes(&DesktopSettings::default()));
        assert!(!one.preferences.ai.automatic_answers);
        assert!(!one.preferences.ai.local_speech_triggers_answers);
        assert!(!one.preferences.ai.experimental_speculation);
        assert_eq!(one.preferences.audio, saved.preferences.audio);
        assert_eq!(one.cloud_speech, saved.cloud_speech);
        assert_eq!(
            committed_meeting_settings(&store, revision, false).unwrap(),
            saved
        );
    }
}
