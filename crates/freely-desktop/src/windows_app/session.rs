pub(super) use freely_desktop::windows_session::{Meeting, MeetingAnswers, ScreenApproval};

use super::ModelState;
use anyhow::{Context as _, Result};
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_platform_win::OrtProcessEngine;
#[cfg(feature = "whisper-local")]
use freely_platform_win::WhisperProcessEngine;
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::{ModelInstallError, SpeechEngine};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(super) async fn prepare_models(
    installation: Arc<ResolvedLocalSpeech>,
    cancel: Arc<AtomicBool>,
    download: bool,
) -> Result<(), ModelInstallError> {
    if download {
        return installation.install(cancel).await;
    }

    tokio::task::spawn_blocking(move || installation.verify_installed(&cancel))
        .await
        .map_err(|_| ModelInstallError::StorageUnavailable)?
}

pub(super) fn model_bytes(installation: &ResolvedLocalSpeech) -> (u64, u64) {
    installation
        .installers()
        .fold((0_u64, 0_u64), |(current, total), installer| {
            let progress = installer.progress();
            (
                current.saturating_add(progress.completed_bytes.min(progress.total_bytes)),
                total.saturating_add(progress.total_bytes),
            )
        })
}

pub(super) struct LocalModelPreparation {
    pub(super) selection: DesktopLocalSpeechModel,
    pub(super) installation: Option<Arc<ResolvedLocalSpeech>>,
    pub(super) state: ModelState,
    pub(super) cancel: Option<Arc<AtomicBool>>,
}

impl LocalModelPreparation {
    pub(super) fn new(selection: DesktopLocalSpeechModel, models_root: &Path) -> Self {
        let (installation, state) = if matches!(&selection, DesktopLocalSpeechModel::Whisper { .. })
            && !WHISPER_ENGINE_LINKED
        {
            (None, ModelState::WhisperUnlinked)
        } else {
            match ResolvedLocalSpeech::resolve_windows(&selection, models_root) {
                Ok(installation) => (Some(Arc::new(installation)), ModelState::Checking),
                Err(error) => (None, ModelState::Failed(error.to_string())),
            }
        };
        Self {
            selection,
            installation,
            state,
            cancel: None,
        }
    }

    pub(super) fn is_ready_for(&self, selection: &DesktopLocalSpeechModel) -> bool {
        &self.selection == selection
            && self.installation.is_some()
            && matches!(self.state, ModelState::Ready)
    }

    pub(super) fn owns_check(&self, cancel: &Arc<AtomicBool>) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, cancel))
    }

    pub(super) fn speech_engine(
        &self,
        selection: &DesktopLocalSpeechModel,
        models_root: &Path,
        executable: &Path,
        _speech_language: &str,
    ) -> Result<Arc<dyn SpeechEngine>> {
        anyhow::ensure!(
            self.is_ready_for(selection),
            "Verify the selected local speech model."
        );
        match self
            .installation
            .as_deref()
            .context("The selected speech model is unavailable.")?
        {
            ResolvedLocalSpeech::Parakeet(_) => {
                Ok(Arc::new(OrtProcessEngine::new(models_root, executable)))
            }
            #[cfg(feature = "whisper-local")]
            ResolvedLocalSpeech::Whisper { model, .. } => Ok(Arc::new(WhisperProcessEngine::new(
                models_root,
                executable,
                &model.manifest().id,
                Some(_speech_language),
            )?)),
            #[cfg(not(feature = "whisper-local"))]
            ResolvedLocalSpeech::Whisper { .. } => {
                anyhow::bail!("Whisper is unavailable in this build. Choose a supported model.")
            }
        }
    }
}

impl Drop for LocalModelPreparation {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reselecting_a_model_cannot_publish_its_previous_check() {
        let selection = DesktopLocalSpeechModel::Parakeet;
        let root = std::env::temp_dir().join("freely-speech-check-fixture");
        let mut first = LocalModelPreparation::new(selection.clone(), &root);
        let cancelled = Arc::<AtomicBool>::default();
        first.cancel = Some(cancelled.clone());
        assert!(first.owns_check(&cancelled));
        drop(first);

        let mut reselected = LocalModelPreparation::new(selection, &root);
        let active = Arc::<AtomicBool>::default();
        reselected.cancel = Some(active.clone());

        assert!(cancelled.load(Ordering::Acquire));
        assert!(!reselected.owns_check(&cancelled));
        assert!(reselected.owns_check(&active));
    }
}
