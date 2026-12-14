use anyhow::{Context, Result};
use freely_mac_host::local::application_directory;
use freely_stt::{ModelInstaller, ModelManifest};
use std::path::{Path, PathBuf};

pub fn bundled_speech_model(executable: &Path) -> Result<(PathBuf, ModelInstaller)> {
    let (bundle, manifest_path) = locate_speech_bundle(executable)?;
    let models = match freely_mac_host::local::preview_evidence_models() {
        Some(models) => models,
        None => application_directory()?.join("Models"),
    };
    let installer = parakeet_installer(&manifest_path, &models)?;
    Ok((bundle, installer))
}

pub(crate) fn locate_speech_bundle(executable: &Path) -> Result<(PathBuf, PathBuf)> {
    let (bundle, manifest_path) = executable
        .ancestors()
        .filter(|path| path.extension().is_some_and(|extension| extension == "app"))
        .map(|bundle| {
            (
                bundle,
                bundle.join("Contents/Resources/model-manifest.json"),
            )
        })
        .find(|(_, resources)| resources.is_file())
        .context("The Freely bundle is missing its Core ML model manifest")?;
    Ok((bundle.to_path_buf(), manifest_path))
}

pub(crate) fn parakeet_installer(
    manifest_path: &Path,
    models_root: &Path,
) -> Result<ModelInstaller> {
    let manifest = ModelManifest::from_json_bytes(&std::fs::read(manifest_path)?)?;
    Ok(ModelInstaller::new(models_root, manifest)?)
}
