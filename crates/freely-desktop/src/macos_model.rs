use anyhow::{Context, Result};
use freely_mac_host::local::application_directory;
use freely_stt::{ModelInstaller, ModelManifest};
use std::path::{Path, PathBuf};

pub fn bundled_speech_model(executable: &Path) -> Result<(PathBuf, ModelInstaller)> {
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
    let manifest = ModelManifest::from_json_bytes(&std::fs::read(manifest_path)?)?;
    let installer = ModelInstaller::new(application_directory()?.join("Models"), manifest)?;
    Ok((bundle.to_path_buf(), installer))
}
