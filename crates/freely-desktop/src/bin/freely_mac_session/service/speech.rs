//! Resolve the exact speech route admitted for this meeting. A local meeting
//! shares one verified worker across both inputs. A cloud meeting has no
//! fallback local engine and cannot outlive its audio grant.

use super::ui::SessionUi;
use anyhow::{Context, Result};
use freely_app::{CloudSpeechGrant, TranscriberFactory};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_desktop::cloud_speech::{cloud_speech_keychain, open_route};
use freely_desktop::local_speech::ResolvedLocalSpeech;
use freely_mac_host::protocol::CloudSpeechStart;
use freely_platform_mac::CoreMlProcessEngine;
use freely_storage::DesktopSettings;
use freely_stt::{ModelInstaller, SingleModelWorker, SpeechEngine, SttError};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::OnceCell;

pub(super) enum Speech {
    Local(Arc<LocalSpeech>),
    Cloud(Box<CloudSpeechGrant>),
}

impl Speech {
    pub(super) fn desktop(
        settings: &DesktopSettings,
        approved: Option<CloudSpeechStart>,
        executable: &Path,
        ui: &SessionUi,
    ) -> Result<Self> {
        anyhow::ensure!(
            settings.cloud_speech.as_ref() == approved.as_ref().map(|grant| &grant.connection),
            "Confirm audio sharing for the current speech connection"
        );
        if let Some(grant) = approved {
            anyhow::ensure!(
                grant.audio == settings.preferences.audio,
                "Confirm audio sharing for the current audio sources"
            );
            let keychain = cloud_speech_keychain(&grant.connection)
                .with_interaction(ui.keychain_interaction.clone());
            let route = open_route(&grant.connection, &grant.audio.speech_language, &keychain)?;
            let grant = route
                .require_audio_admission(ui.audio_authorization.cloud_speech_admission())
                .confirm(grant.audio);
            return Ok(Self::Cloud(Box::new(grant)));
        }

        let (_, model) = ResolvedLocalSpeech::resolve_macos(&settings.local_speech, executable)?;
        let speech = LocalSpeech::resolve(
            model,
            executable,
            &settings.preferences.audio.speech_language,
        )?;
        Ok(Self::Local(Arc::new(speech)))
    }

    pub(super) fn factory(&self) -> TranscriberFactory {
        match self {
            Self::Local(speech) => speech.factory(),
            Self::Cloud(_) => Arc::new(|_, _, _| {
                Box::pin(async { Err("Local speech is unavailable in this cloud meeting.".into()) })
            }),
        }
    }
}

pub(super) struct LocalSpeech {
    parakeet_installer: Option<ModelInstaller>,
    worker: Arc<SingleModelWorker>,
    warmed: OnceCell<()>,
    cancelled: AtomicBool,
}

impl LocalSpeech {
    pub(super) fn parakeet(installer: ModelInstaller, executable: &Path) -> Result<Self> {
        let engine = Arc::new(CoreMlProcessEngine::new(
            installer.installation_path(),
            executable,
        ));
        Self::new(engine, Some(installer))
    }

    fn resolve(model: ResolvedLocalSpeech, executable: &Path, language: &str) -> Result<Self> {
        match model {
            ResolvedLocalSpeech::Parakeet(installer) => Self::parakeet(installer, executable),
            #[cfg(feature = "whisper-local")]
            whisper @ ResolvedLocalSpeech::Whisper { .. } => {
                let engine = Arc::new(whisper.new_whisper_process(executable, Some(language))?);
                Self::new(engine, None)
            }
            #[cfg(not(feature = "whisper-local"))]
            ResolvedLocalSpeech::Whisper { model, .. } => {
                let _ = language;
                anyhow::bail!(
                    "Whisper model {} needs a Freely build with Whisper support. Use that build or select Parakeet in the transcription settings.",
                    model.manifest().id
                )
            }
        }
    }

    fn new(
        engine: Arc<dyn SpeechEngine>,
        parakeet_installer: Option<ModelInstaller>,
    ) -> Result<Self> {
        let worker = SingleModelWorker::try_new(engine)
            .context("Freely could not start the local speech worker")?;
        Ok(Self {
            parakeet_installer,
            worker: Arc::new(worker),
            warmed: OnceCell::new(),
            cancelled: AtomicBool::new(false),
        })
    }

    fn load(&self) -> Result<()> {
        let engine = self.worker.engine();
        if let Some(installer) = &self.parakeet_installer {
            installer.verified_installation(&self.cancelled)?;
            engine.ensure_loaded_with_cancel(&self.cancelled)?;
        } else {
            // Whisper verifies its own manifest while loading. Avoid hashing
            // the same weights again before admitting the first audio source.
            engine.ensure_loaded_with_cancel(&self.cancelled).map_err(|error| match error {
                SttError::Cancelled => anyhow::Error::from(error),
                _ => anyhow::anyhow!(
                    "Could not load the selected Whisper model. Check or reinstall it in the transcription settings."
                ),
            })?;
        }
        Ok(())
    }

    async fn warm(self: &Arc<Self>) -> Result<(), String> {
        self.warmed
            .get_or_try_init(|| async {
                let speech = self.clone();
                tokio::task::spawn_blocking(move || speech.load())
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())
            })
            .await
            .copied()
    }

    fn factory(self: &Arc<Self>) -> TranscriberFactory {
        let speech = self.clone();
        Arc::new(move |source, _, epoch| {
            let speech = speech.clone();
            Box::pin(async move {
                speech.warm().await?;
                Ok(Arc::new(WorkerTranscriberAdapter::new(
                    speech.worker.clone(),
                    source,
                    epoch.raw_value(),
                )) as Arc<dyn SpeechTranscribing>)
            })
        })
    }

    pub(super) fn cancel_loading(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub(super) fn shutdown(&self) {
        self.worker.shutdown();
    }
}

#[cfg(all(test, not(feature = "whisper-local")))]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_whisper_selection_requires_a_whisper_build() {
        let root = tempfile::tempdir().unwrap();
        let id = "whisper-base-q5_1";
        let selection = ResolvedLocalSpeech::resolve_whisper(id, root.path()).unwrap();
        let error = LocalSpeech::resolve(selection, Path::new("FreelySession"), "ru")
            .err()
            .unwrap();
        assert!(error.to_string().contains(&format!(
            "Whisper model {id} needs a Freely build with Whisper support"
        )));
    }
}
