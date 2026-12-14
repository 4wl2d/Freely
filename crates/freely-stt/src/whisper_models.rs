use crate::{ModelInstallError, ModelInstaller, ModelManifest, ModelManifestFile};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::LazyLock;

const BUNDLED_INDEX: &[u8] = include_bytes!("../models/whisper-cpu.json");

/// The worker and the engine admit the same 30-second Whisper window.
pub const WHISPER_MAX_MODEL_SAMPLES: usize = 30 * crate::LOCAL_SAMPLE_RATE;

/// Native release targets for the same GGML model files.
pub const WHISPER_RELEASE_TARGETS: [&str; 3] = [
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub enum WhisperProfile {
    #[serde(rename = "base")]
    Base,
    #[serde(rename = "small")]
    Small,
    #[serde(rename = "medium")]
    Medium,
    #[serde(rename = "large-v3-turbo")]
    LargeV3Turbo,
}

impl WhisperProfile {
    const fn id(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Small => "small",
            Self::Medium => "medium",
            Self::LargeV3Turbo => "large-v3-turbo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub enum WhisperPrecision {
    #[serde(rename = "original")]
    Original,
    #[serde(rename = "q5_0")]
    Q5Zero,
    #[serde(rename = "q5_1")]
    Q5One,
    #[serde(rename = "q8_0")]
    Q8Zero,
}

impl WhisperPrecision {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Original => "",
            Self::Q5Zero => "-q5_0",
            Self::Q5One => "-q5_1",
            Self::Q8Zero => "-q8_0",
        }
    }
}

#[derive(Debug)]
pub struct WhisperModel {
    pub profile: WhisperProfile,
    pub precision: WhisperPrecision,
    /// Conservative CPU memory budget in MiB for model and inference workspace.
    pub memory_budget_mib: u32,
    manifest: ModelManifest,
}

impl WhisperModel {
    pub fn manifest(&self) -> &ModelManifest {
        &self.manifest
    }

    pub fn installer(&self, root: impl Into<PathBuf>) -> Result<ModelInstaller, ModelInstallError> {
        ModelInstaller::new(root, self.manifest.clone())
    }

    pub fn is_fast_recommendation(&self) -> bool {
        (self.profile, self.precision) == (WhisperProfile::Base, WhisperPrecision::Q5One)
    }

    pub fn is_quality_recommendation(&self) -> bool {
        (self.profile, self.precision) == (WhisperProfile::LargeV3Turbo, WhisperPrecision::Original)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Index {
    schema_version: u32,
    repository: String,
    revision: String,
    license: String,
    license_url: String,
    adapter_version: String,
    models: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Row {
    profile: WhisperProfile,
    precision: WhisperPrecision,
    memory_budget_mib: u32,
    bytes: u64,
    sha256: String,
}

/// Bundled multilingual profiles. The closed profile enum keeps English-only
/// checkpoints out of this catalog for Russian and automatic recognition.
pub fn whisper_models() -> Result<&'static [WhisperModel], ModelInstallError> {
    static MODELS: LazyLock<Result<Vec<WhisperModel>, ModelInstallError>> =
        LazyLock::new(|| parse_index(BUNDLED_INDEX));
    MODELS.as_deref().map_err(Clone::clone)
}

fn parse_index(bytes: &[u8]) -> Result<Vec<WhisperModel>, ModelInstallError> {
    let index: Index =
        serde_json::from_slice(bytes).map_err(|_| ModelInstallError::InvalidManifest)?;
    if index.schema_version != 1 {
        return Err(ModelInstallError::InvalidManifest);
    }
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for row in index.models {
        if !seen.insert((row.profile, row.precision)) || row.memory_budget_mib == 0 {
            return Err(ModelInstallError::InvalidManifest);
        }
        let variant = format!("{}{}", row.profile.id(), row.precision.suffix());
        let path = format!("ggml-{variant}.bin");
        let manifest = ModelManifest {
            schema_version: 1,
            id: format!("whisper-{variant}"),
            name: format!("Whisper {variant}"),
            repository: index.repository.clone(),
            revision: index.revision.clone(),
            adapter: "whisper.cpp CPU".into(),
            adapter_version: index.adapter_version.clone(),
            license: index.license.clone(),
            license_url: index.license_url.clone(),
            bytes: row.bytes,
            files: vec![ModelManifestFile {
                url: format!(
                    "https://huggingface.co/{}/resolve/{}/{path}",
                    index.repository, index.revision
                ),
                path,
                size: row.bytes,
                sha256: row.sha256,
            }],
        };
        manifest.validate()?;
        models.push(WhisperModel {
            profile: row.profile,
            precision: row.precision,
            memory_budget_mib: row.memory_budget_mib,
            manifest,
        });
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_pinned_profile_has_original_and_published_quantizations() {
        let models = whisper_models().unwrap();
        assert_eq!(models.len(), 12);
        for (profile, q5) in [
            (WhisperProfile::Base, WhisperPrecision::Q5One),
            (WhisperProfile::Small, WhisperPrecision::Q5One),
            (WhisperProfile::Medium, WhisperPrecision::Q5Zero),
            (WhisperProfile::LargeV3Turbo, WhisperPrecision::Q5Zero),
        ] {
            for precision in [WhisperPrecision::Original, q5, WhisperPrecision::Q8Zero] {
                let model = models
                    .iter()
                    .find(|model| (model.profile, model.precision) == (profile, precision))
                    .unwrap();
                let manifest = model.manifest();
                assert_eq!(manifest.license, "MIT");
                assert_eq!(manifest.files.len(), 1);
                assert!(!manifest.files[0].path.contains(".en"));
                manifest.validate().unwrap();
            }
        }
        assert_eq!(
            models
                .iter()
                .filter(|model| model.is_fast_recommendation())
                .count(),
            1
        );
        assert_eq!(
            models
                .iter()
                .filter(|model| model.is_quality_recommendation())
                .count(),
            1
        );
    }

    #[test]
    fn english_only_weights_are_not_valid_catalog_profiles() {
        let index = std::str::from_utf8(BUNDLED_INDEX).unwrap();
        let changed = index.replacen("\"profile\": \"base\"", "\"profile\": \"base.en\"", 1);
        assert!(matches!(
            parse_index(changed.as_bytes()),
            Err(ModelInstallError::InvalidManifest)
        ));
    }
}
