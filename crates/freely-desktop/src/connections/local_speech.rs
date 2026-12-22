//! Resolves local speech assets for the Desktop application and its workers.
//! Resolution never downloads weights or starts inference.

use anyhow::{Context, Result};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::{ModelInstallError, ModelInstaller};
use std::{
    path::Path,
    sync::{atomic::AtomicBool, Arc},
};

pub use freely_stt::whisper_models::{
    whisper_models, WhisperModel, WhisperPrecision, WhisperProfile,
};

pub const WHISPER_ENGINE_LINKED: bool = cfg!(feature = "whisper-local");

pub enum ResolvedLocalSpeech {
    #[cfg(target_os = "macos")]
    Parakeet(ModelInstaller),
    #[cfg(target_os = "windows")]
    Parakeet(freely_platform_win::OrtModelInstallation),
    Whisper {
        model: &'static WhisperModel,
        installer: ModelInstaller,
    },
}

impl ResolvedLocalSpeech {
    #[cfg(target_os = "macos")]
    pub fn resolve_macos(
        selection: &DesktopLocalSpeechModel,
        executable: &Path,
    ) -> Result<(std::path::PathBuf, Self)> {
        let (bundle, manifest_path) = crate::macos_model::locate_speech_bundle(executable)?;
        let models_root = freely_mac_host::local::application_directory()?.join("Models");
        let resolved = match selection {
            DesktopLocalSpeechModel::Parakeet => Self::Parakeet(
                crate::macos_model::parakeet_installer(&manifest_path, &models_root)?,
            ),
            DesktopLocalSpeechModel::Whisper { model_id } => {
                Self::resolve_whisper(model_id, &models_root)?
            }
        };
        Ok((bundle, resolved))
    }

    #[cfg(target_os = "windows")]
    pub fn resolve_windows(
        selection: &DesktopLocalSpeechModel,
        models_root: &Path,
    ) -> Result<Self> {
        match selection {
            DesktopLocalSpeechModel::Parakeet => Ok(Self::Parakeet(
                freely_platform_win::OrtModelInstallation::new(models_root)?,
            )),
            DesktopLocalSpeechModel::Whisper { model_id } => {
                Self::resolve_whisper(model_id, models_root)
            }
        }
    }

    /// Resolves a bundled model by its exact manifest ID. This is also usable
    /// in the worker without reading the full Desktop settings document.
    pub fn resolve_whisper(model_id: &str, models_root: &Path) -> Result<Self> {
        let model = whisper_models()?
            .iter()
            .find(|model| model.manifest().id == model_id)
            .context("Choose a Whisper model from the bundled catalog.")?;
        Ok(Self::Whisper {
            model,
            installer: model.installer(models_root)?,
        })
    }

    /// The existing preprocessor-before-transducer order is significant on Windows.
    pub fn installers(&self) -> impl Iterator<Item = &ModelInstaller> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Parakeet(installer) => [Some(installer), None],
            #[cfg(target_os = "windows")]
            Self::Parakeet(installation) => [
                Some(installation.preprocessor.as_ref()),
                Some(&installation.transducer),
            ],
            Self::Whisper { installer, .. } => [Some(installer), None],
        }
        .into_iter()
        .flatten()
    }

    /// Verifies every required package. Use a blocking worker for the file reads.
    pub fn verify_installed(&self, cancel: &AtomicBool) -> Result<(), ModelInstallError> {
        for installer in self.installers() {
            installer.verified_installation(cancel)?;
        }
        Ok(())
    }

    /// Install only after an explicit download request. Packages sharing a root
    /// run sequentially under the existing installer lock and verification rules.
    pub async fn install(&self, cancel: Arc<AtomicBool>) -> Result<(), ModelInstallError> {
        for installer in self.installers() {
            installer.install(cancel.clone()).await?;
        }
        Ok(())
    }

    /// Constructs the parent side of the owned speech worker. The child
    /// verifies the manifest and loads the weights before capture starts.
    #[cfg(all(target_os = "macos", feature = "whisper-local"))]
    pub fn new_whisper_process(
        &self,
        executable: &Path,
        speech_language: Option<&str>,
    ) -> Result<freely_platform_mac::MacSpeechProcessEngine> {
        let Self::Whisper { model, installer } = self else {
            anyhow::bail!("The selected local speech engine is Parakeet.");
        };
        let directory = installer.installation_path();
        anyhow::ensure!(
            model.manifest().files.iter().all(|file| directory.join(&file.path).is_file()),
            "Install the selected Whisper model {} in the transcription settings before starting a local session.",
            model.manifest().id
        );
        freely_platform_mac::MacSpeechProcessEngine::new_whisper(
            model,
            &directory,
            executable,
            speech_language,
        )
        .context(
            "Choose a supported language or automatic detection for Whisper in the transcription settings.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_resolution_keeps_the_bundled_precision_and_revision() {
        let root = std::env::temp_dir().join("freely-model-catalog-fixture");
        let id = "whisper-base-q5_1";
        let resolved = ResolvedLocalSpeech::resolve_whisper(id, &root).unwrap();
        let ResolvedLocalSpeech::Whisper { model, installer } = &resolved else {
            panic!("Whisper must not fall back to Parakeet");
        };
        assert_eq!(model.manifest().id, id);
        assert_eq!(model.profile, WhisperProfile::Base);
        assert_eq!(model.precision, WhisperPrecision::Q5One);
        assert_eq!(
            installer.installation_path(),
            root.join(format!("{id}-{}", model.manifest().revision))
        );
        assert_eq!(resolved.installers().count(), 1);
        assert!(ResolvedLocalSpeech::resolve_whisper("whisper-base.en", &root).is_err());
        assert!(ResolvedLocalSpeech::resolve_whisper("whisper-base-q5_2", &root).is_err());
    }

    #[cfg(all(target_os = "macos", feature = "whisper-local"))]
    #[test]
    fn missing_whisper_weights_require_installing_the_selected_variant() {
        let root = tempfile::tempdir().unwrap();
        let id = "whisper-base-q5_1";
        let resolved = ResolvedLocalSpeech::resolve_whisper(id, root.path()).unwrap();
        let error = resolved
            .new_whisper_process(&std::env::current_exe().unwrap(), Some("ru"))
            .err()
            .unwrap();
        assert!(error
            .to_string()
            .contains(&format!("Install the selected Whisper model {id}")));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn default_windows_route_requires_both_pinned_parakeet_packages() {
        let root = std::env::temp_dir().join("freely-model-catalog-fixture");
        let resolved =
            ResolvedLocalSpeech::resolve_windows(&DesktopLocalSpeechModel::default(), &root)
                .unwrap();
        let names: Vec<_> = resolved
            .installers()
            .map(|installer| {
                installer
                    .installation_path()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names[0].contains("nemo128"));
        assert!(names[1].starts_with("parakeet-"));
    }
}
