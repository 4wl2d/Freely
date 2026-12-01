use super::text_field::TextField;
use super::{Desktop, SetupWindow};
use freely_desktop::cloud_speech::{cloud_speech_credential_store, verify_connection};
use freely_llm::{CredentialStoreError, CredentialStoring, InMemoryCredentialStore};
use freely_storage::{
    AudioPreferences, CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, DesktopSettings,
    DesktopSettingsStore,
};
use gpui::{AppContext, Context, Entity, Subscription};
use std::sync::Arc;
use tokio::task::AbortHandle;

pub(super) struct SpeechSetup {
    pub(super) provider: CloudSpeechProvider,
    pub(super) region: CloudSpeechRegion,
    pub(super) model: Entity<TextField>,
    pub(super) key: Entity<TextField>,
    pub(super) verifying: bool,
    pub(super) error: Option<String>,
    job: Option<AbortHandle>,
    _model_changes: Subscription,
    _key_changes: Subscription,
}

impl Drop for SpeechSetup {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
    }
}

pub(super) struct SpeechConsent {
    pub(super) settings: CloudSpeechSettings,
    pub(super) audio: AudioPreferences,
}

impl SpeechConsent {
    pub(super) fn matches(&self, selected: &DesktopSettings) -> bool {
        selected.cloud_speech.as_ref() == Some(&self.settings)
            && selected.preferences.audio == self.audio
    }
}

fn default_model(provider: CloudSpeechProvider) -> &'static str {
    match provider {
        CloudSpeechProvider::Deepgram => "nova-3",
        CloudSpeechProvider::OpenAiRealtime => "gpt-live-transcribe",
    }
}

fn idle(desktop: &Desktop) -> bool {
    desktop.meeting.is_none() && !desktop.stopping
}

impl SetupWindow {
    pub(super) fn open_speech_setup(&mut self, cx: &mut Context<Self>) {
        if self.answer_setup.is_some()
            || self.speech_consent.is_some()
            || self.speech_setup.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| idle(desktop)) else {
            return;
        };
        let saved = desktop.settings.cloud_speech.as_ref();
        let provider = saved.map_or(CloudSpeechProvider::Deepgram, |saved| saved.provider);
        let region = saved.map_or(CloudSpeechRegion::Global, |saved| saved.region);
        let model = saved
            .map(|saved| saved.model.clone())
            .unwrap_or_else(|| default_model(provider).to_owned());
        let model = cx.new(|cx| TextField::endpoint(model, cx));
        let key = cx.new(TextField::secret);
        let model_changes = cx.observe(&model, |_, _, cx| cx.notify());
        let key_changes = cx.observe(&key, |_, _, cx| cx.notify());
        self.speech_setup = Some(SpeechSetup {
            provider,
            region,
            model,
            key,
            verifying: false,
            error: None,
            job: None,
            _model_changes: model_changes,
            _key_changes: key_changes,
        });
        cx.notify();
    }

    pub(super) fn close_speech_setup(&mut self, cx: &mut Context<Self>) {
        self.speech_setup = None;
        cx.notify();
    }

    pub(super) fn choose_speech_provider(
        &mut self,
        provider: CloudSpeechProvider,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| !editor.verifying && editor.provider != provider)
        else {
            return;
        };
        editor.provider = provider;
        editor.region = CloudSpeechRegion::Global;
        editor.error = None;
        editor.model.update(cx, |field, cx| {
            field.set(default_model(provider).into(), cx)
        });
        editor
            .key
            .update(cx, |field, cx| field.set(String::new(), cx));
        cx.notify();
    }

    pub(super) fn choose_speech_region(
        &mut self,
        region: CloudSpeechRegion,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| !editor.verifying && editor.provider == CloudSpeechProvider::Deepgram)
        else {
            return;
        };
        editor.region = region;
        editor.error = None;
        cx.notify();
    }

    pub(super) fn verify_speech_setup(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| idle(desktop)) else {
            return;
        };
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| !editor.verifying)
        else {
            return;
        };
        let model = editor.model.read(cx).value();
        if model.is_empty()
            || model.len() > 256
            || model.trim() != model
            || model.chars().any(char::is_control)
        {
            editor.error = Some("Enter an exact transcription model ID.".into());
            cx.notify();
            return;
        }
        let settings = CloudSpeechSettings::new(editor.provider, editor.region, model.to_owned());
        let Some(key) = editor.key.update(cx, |field, cx| field.take_secret(cx)) else {
            editor.error = Some("Enter the speech API key.".into());
            cx.notify();
            return;
        };
        let pending = Arc::new(InMemoryCredentialStore::default());
        if let Err(error) = pending.save(&key) {
            editor.error = Some(error.to_string());
            cx.notify();
            return;
        }
        editor.verifying = true;
        editor.error = None;
        let model_field = editor.model.clone();
        let previous = desktop.settings.cloud_speech.clone();
        let speech_language = desktop.settings.preferences.audio.speech_language.clone();
        let verified_language = speech_language.clone();
        let expected = settings.clone();
        let job = desktop.runtime.spawn(async move {
            verify_connection(&settings, &speech_language, pending.as_ref()).await?;
            Ok::<_, freely_stt::CloudSpeechError>((settings, pending))
        });
        editor.job = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let Some(editor) = this
                    .speech_setup
                    .as_mut()
                    .filter(|editor| editor.verifying && editor.model == model_field)
                else {
                    return;
                };
                editor.verifying = false;
                editor.job = None;
                if editor.provider != expected.provider
                    || editor.region != expected.region
                    || editor.model.read(cx).value() != expected.model
                    || editor.key.read(cx).has_secret()
                {
                    editor.error = Some("The speech connection changed. Verify the current fields.".into());
                    cx.notify();
                    return;
                }
                let Some(desktop) = this.desktop.as_mut().filter(|desktop| idle(desktop)) else {
                    return;
                };
                let candidate = match result {
                    Ok(Ok(candidate)) => candidate,
                    Ok(Err(error)) => {
                        editor.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                    Err(_) => {
                        editor.error = Some("Speech connection verification was interrupted.".into());
                        cx.notify();
                        return;
                    }
                };
                match publish_speech_selection(
                    &desktop.settings_store,
                    &mut desktop.settings,
                    previous.as_ref(),
                    Some(&verified_language),
                    Some(candidate),
                    |settings| Arc::new(cloud_speech_credential_store(settings)),
                ) {
                    Ok(cleanup_error) => {
                        desktop.error = cleanup_error.map(|_| {
                            "The saved speech connection changed. The previous key could not be removed.".into()
                        });
                        this.speech_setup = None;
                    }
                    Err(error) => editor.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn use_local_speech(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| idle(desktop)) else {
            return;
        };
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| !editor.verifying)
        else {
            return;
        };
        let previous = desktop.settings.cloud_speech.clone();
        match publish_speech_selection(
            &desktop.settings_store,
            &mut desktop.settings,
            previous.as_ref(),
            None,
            None,
            |settings| Arc::new(cloud_speech_credential_store(settings)),
        ) {
            Ok(cleanup_error) => {
                desktop.error = cleanup_error.map(|_| {
                    "Local speech is selected. The previous speech API key could not be removed.".into()
                });
                self.speech_setup = None;
                self.prepare_model(false, cx);
            }
            Err(error) => editor.error = Some(error.to_string()),
        }
        cx.notify();
    }
}

fn same_scope(left: &CloudSpeechSettings, right: &CloudSpeechSettings) -> bool {
    left.provider == right.provider && left.credential_id == right.credential_id
}

fn publish_speech_selection(
    store: &DesktopSettingsStore,
    current: &mut DesktopSettings,
    previous: Option<&CloudSpeechSettings>,
    verified_language: Option<&str>,
    candidate: Option<(CloudSpeechSettings, Arc<InMemoryCredentialStore>)>,
    vault: impl Fn(&CloudSpeechSettings) -> Arc<dyn CredentialStoring>,
) -> anyhow::Result<Option<CredentialStoreError>> {
    let mut writer = store.open_writer()?;
    let mut next = store.read_existing()?;
    if next.cloud_speech.as_ref() != previous
        || verified_language
            .is_some_and(|expected| expected != next.preferences.audio.speech_language)
    {
        *current = next;
        anyhow::bail!("The saved speech settings changed. Verify the selected connection again.");
    }
    let previous = next.cloud_speech.take();
    let candidate_vault = if let Some((settings, pending)) = candidate {
        let stored = vault(&settings);
        let key = pending
            .load()?
            .ok_or(CredentialStoreError::InvalidCredential)?;
        if let Err(error) = stored.save(&key) {
            let _ = stored.delete();
            return Err(error.into());
        }
        next.cloud_speech = Some(settings);
        Some(stored)
    } else {
        None
    };

    let published = writer.save(&next);
    let committed = store.read_existing()?;
    let matches_selection = committed.cloud_speech == next.cloud_speech;
    if !matches_selection {
        if let Some(candidate) = candidate_vault {
            let still_referenced = committed
                .cloud_speech
                .as_ref()
                .zip(next.cloud_speech.as_ref())
                .is_some_and(|(current, next)| same_scope(current, next));
            if !still_referenced {
                let _ = candidate.delete();
            }
        }
    }
    *current = committed;
    published?;
    anyhow::ensure!(
        matches_selection,
        "The speech selection could not be confirmed on disk."
    );
    Ok(previous
        .filter(|previous| {
            !current
                .cloud_speech
                .as_ref()
                .is_some_and(|selected| same_scope(selected, previous))
        })
        .and_then(|previous| vault(&previous).delete().err()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, path::PathBuf};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(scope: &CloudSpeechSettings) -> Self {
            let directory =
                std::env::temp_dir().join(format!("freely-cloud-speech-{}", scope.credential_id));
            std::fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn store(&self) -> DesktopSettingsStore {
            DesktopSettingsStore::new(&self.0)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn deepgram() -> CloudSpeechSettings {
        CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        )
    }

    #[test]
    fn consent_reserves_the_selected_vault_scope_and_exact_audio_preferences() {
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(deepgram());
        let consent = SpeechConsent {
            settings: selected.cloud_speech.clone().unwrap(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        selected.preferences.audio.microphone_device_uid = Some("aDifferentMic".into());
        assert!(!consent.matches(&selected));
        selected.preferences.audio = consent.audio.clone();
        selected.cloud_speech = Some(deepgram());
        assert!(!consent.matches(&selected));
        selected.cloud_speech = Some(consent.settings.clone());
        selected.cloud_speech.as_mut().unwrap().region = CloudSpeechRegion::Global;
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn verified_cloud_replacement_retires_the_old_key_after_disk_readback() {
        let previous = deepgram();
        let next = deepgram();
        let directory = TestDirectory::new(&previous);
        let store = directory.store();
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(previous.clone());
        current.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&current).unwrap();

        let old_vault = Arc::new(InMemoryCredentialStore::default());
        old_vault.save("fixture-previous-key").unwrap();
        let new_vault = Arc::new(InMemoryCredentialStore::default());
        let pending = Arc::new(InMemoryCredentialStore::default());
        pending.save("fixture-verified-key").unwrap();
        let read_before_retirement = Cell::new(false);
        let retired = publish_speech_selection(
            &store,
            &mut current,
            Some(&previous),
            Some("ru"),
            Some((next.clone(), pending)),
            |scope| {
                if scope == &previous {
                    assert_eq!(
                        store.read_existing().unwrap().cloud_speech,
                        Some(next.clone())
                    );
                    read_before_retirement.set(true);
                    old_vault.clone()
                } else {
                    assert_eq!(scope, &next);
                    new_vault.clone()
                }
            },
        )
        .unwrap();
        assert!(retired.is_none());
        assert!(read_before_retirement.get());
        assert_eq!(current.cloud_speech, Some(next));
        assert!(old_vault.load().unwrap().is_none());
        assert_eq!(
            new_vault.load().unwrap().as_deref(),
            Some("fixture-verified-key")
        );
    }

    #[test]
    fn a_verified_probe_cannot_publish_after_the_saved_language_changes() {
        let previous = deepgram();
        let directory = TestDirectory::new(&previous);
        let store = directory.store();
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(previous.clone());
        current.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&current).unwrap();

        let pending = Arc::new(InMemoryCredentialStore::default());
        pending.save("fixture-candidate-key").unwrap();
        assert!(publish_speech_selection(
            &store,
            &mut current,
            Some(&previous),
            Some("en"),
            Some((deepgram(), pending)),
            |_| panic!("stale verification must not write a key"),
        )
        .is_err());
        assert_eq!(store.read_existing().unwrap().cloud_speech, Some(previous));
    }
}
