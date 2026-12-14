//! Pinned model identity, artifact URLs and portable filesystem names.
//! Validation runs at construction and again before every disk operation
//! because callers can replace the public manifest.

use super::ModelInstallError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::Url;

const MAX_MODEL_BYTES: u64 = 4 * 1_024 * 1_024 * 1_024; // 4 GiB

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelManifestFile {
    pub path: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub repository: String,
    pub revision: String,
    pub adapter: String,
    pub adapter_version: String,
    pub license: String,
    #[serde(rename = "licenseURL")]
    pub license_url: String,
    pub bytes: u64,
    pub files: Vec<ModelManifestFile>,
}

impl ModelManifest {
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, ModelInstallError> {
        let m: Self =
            serde_json::from_slice(bytes).map_err(|_| ModelInstallError::InvalidManifest)?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> Result<(), ModelInstallError> {
        let is_hex = |c: char| c.is_ascii_hexdigit();
        let is_safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');

        let repo_parts: Vec<&str> = self.repository.split('/').collect();
        if self.schema_version != 1
            || self.files.is_empty()
            || self.files.len() > 128
            || self.id.is_empty()
            || self.id.len() > 128
            || !self.id.chars().all(|c| is_safe(c) && c != '.')
            || repo_parts.len() != 2
            || !repo_parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(is_safe) && *p != "." && *p != "..")
            || self.revision.len() != 40
            || !self.revision.chars().all(is_hex)
            || self.bytes == 0
            || self.bytes > MAX_MODEL_BYTES
        {
            return Err(ModelInstallError::InvalidManifest);
        }

        let unique_paths: HashSet<String> = self
            .files
            .iter()
            .map(|file| file.path.to_ascii_lowercase())
            .collect();
        if unique_paths.len() != self.files.len() {
            return Err(ModelInstallError::InvalidManifest);
        }

        let mut sum: u64 = 0;
        for file in &self.files {
            if !valid_model_path(&file.path) {
                return Err(ModelInstallError::InvalidManifest);
            }
            let normalized = file.path.to_ascii_lowercase();
            for (index, _) in normalized.match_indices('/') {
                if unique_paths.contains(&normalized[..index]) {
                    return Err(ModelInstallError::InvalidManifest);
                }
            }
            let parsed = Url::parse(&file.url).map_err(|_| ModelInstallError::InvalidManifest)?;
            let expected_path = format!(
                "/{}/resolve/{}/{}",
                self.repository, self.revision, file.path
            );
            if parsed.scheme() != "https"
                || parsed.host_str() != Some("huggingface.co")
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.port().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
                || parsed.path() != expected_path
                || file.size == 0
                || file.size > self.bytes
                || file.sha256.len() != 64
                || !file.sha256.chars().all(is_hex)
            {
                return Err(ModelInstallError::InvalidManifest);
            }
            sum = sum
                .checked_add(file.size)
                .ok_or(ModelInstallError::InvalidManifest)?;
        }
        if sum != self.bytes {
            return Err(ModelInstallError::InvalidManifest);
        }
        Ok(())
    }
}

fn valid_model_path(path: &str) -> bool {
    path.len() <= 2_048
        && path.split('/').all(|component| {
            if component.is_empty()
                || component.ends_with([' ', '.'])
                || component.chars().any(|c| {
                    c.is_control()
                        || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*' | '%')
                })
            {
                return false;
            }
            let base = component.split('.').next().unwrap_or_default();
            let base = base.trim_end().to_ascii_uppercase();
            !matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !["COM", "LPT"].into_iter().any(|prefix| {
                base.strip_prefix(prefix)
                    .is_some_and(|suffix| matches!(suffix.as_bytes(), [b'1'..=b'9']))
            })
        })
}
