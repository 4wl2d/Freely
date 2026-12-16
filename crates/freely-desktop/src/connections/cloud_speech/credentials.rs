//! The same scope identifies a saved key on read, replacement and retirement.
//! Preserve the namespace and resource format when adding a provider.

use super::google_recognizer_resource;
use freely_cloud_stt::aws_transcribe;
use freely_llm::{credential_scope_digest, CredentialStoring, AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES};
use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
use freely_stt::CloudSpeechError;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "windows")]
use std::sync::Arc;
use zeroize::Zeroizing;

/// Compare the actual vault key, including the region, project or URL where
/// applicable. A model change alone does not create a new credential slot.
pub fn same_credential(left: &CloudSpeechSettings, right: &CloudSpeechSettings) -> bool {
    left.provider == right.provider && credential_account(left) == credential_account(right)
}

/// A replacement receives a fresh vault ID. Only send a saved key for a new
/// verification to the same provider, region, project, full URL and auth mode.
pub fn can_reuse_credential(saved: &CloudSpeechSettings, candidate: &CloudSpeechSettings) -> bool {
    candidate.requires_credential()
        && saved.provider == candidate.provider
        && saved.region == candidate.region
        && saved.google_project == candidate.google_project
        && saved.compatible_endpoint == candidate.compatible_endpoint
}

/// A failed check of a different model, endpoint or freshly typed key says
/// nothing about the source that was previously selected for meetings.
pub fn rechecks_saved_route(
    saved: &CloudSpeechSettings,
    candidate: &CloudSpeechSettings,
    entered_new_key: bool,
) -> bool {
    if entered_new_key {
        return false;
    }
    let mut reviewed = candidate.clone();
    reviewed.credential_id = saved.credential_id;
    reviewed == *saved
}

pub(super) fn credential_account(settings: &CloudSpeechSettings) -> String {
    let id = settings.credential_id;
    if let Some(endpoint) = &settings.compatible_endpoint {
        let recipient = credential_scope_digest(endpoint.url());
        return format!("{id}/{recipient}");
    }
    let scope = match settings.region {
        CloudSpeechRegion::GoogleCloudSpeech(region) => google_recognizer_resource(
            settings.google_project.as_deref().unwrap_or_default(),
            region.code(),
        ),
        CloudSpeechRegion::AzureSpeech(region) => region.code().to_owned(),
        CloudSpeechRegion::YandexSpeechKit(region) => region.code().to_owned(),
        _ => return id.to_string(),
    };
    let recipient = credential_scope_digest(&scope);
    format!("{id}/{recipient}")
}

#[cfg(target_os = "macos")]
pub fn cloud_speech_keychain(
    settings: &CloudSpeechSettings,
) -> freely_llm::macos_keychain::KeychainCredentialStore {
    if settings.provider == CloudSpeechProvider::AwsTranscribe {
        return freely_llm::macos_keychain::KeychainCredentialStore::desktop_aws_transcribe(
            settings.credential_id.to_string(),
        );
    }
    freely_llm::macos_keychain::KeychainCredentialStore::new(
        format!(
            "local.freely.desktop.speech.{}",
            settings.provider.credential_namespace()
        ),
        credential_account(settings),
    )
}

#[cfg(target_os = "windows")]
pub fn cloud_speech_credential_store(settings: &CloudSpeechSettings) -> Arc<dyn CredentialStoring> {
    use freely_llm::windows_credman::{AwsTranscribeCredentialStore, WindowsCredentialStore};

    if settings.provider == CloudSpeechProvider::AwsTranscribe {
        return Arc::new(AwsTranscribeCredentialStore::new(settings.credential_id));
    }
    Arc::new(WindowsCredentialStore::new(format!(
        "Freely/Desktop/speech/{}/{}",
        settings.provider.credential_namespace(),
        credential_account(settings)
    )))
}

pub(super) fn load_credential(
    credentials: &dyn CredentialStoring,
) -> Result<Zeroizing<String>, CloudSpeechError> {
    credentials
        .load()
        .map_err(|_| CloudSpeechError::Authentication)?
        .map(Zeroizing::new)
        .ok_or(CloudSpeechError::Authentication)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AwsIamCredentialDocument {
    #[serde(alias = "AccessKeyId")]
    access_key_id: Zeroizing<String>,
    #[serde(alias = "SecretAccessKey")]
    secret_access_key: Zeroizing<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "SessionToken"
    )]
    session_token: Option<Zeroizing<String>>,
}

impl AwsIamCredentialDocument {
    pub(super) fn parse(input: &str) -> Result<Self, CloudSpeechError> {
        if input.len() > AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES {
            return Err(CloudSpeechError::Authentication);
        }
        serde_json::from_str(input).map_err(|_| CloudSpeechError::Authentication)
    }

    pub(super) fn credentials(
        &self,
    ) -> Result<aws_transcribe::AwsTranscribeCredentials, CloudSpeechError> {
        aws_transcribe::AwsTranscribeCredentials::new(
            &self.access_key_id,
            &self.secret_access_key,
            self.session_token.as_deref().map(String::as_str),
        )
    }
}

/// Accepts the user-entered IAM credential document and returns its compact
/// native vault representation. The result must be treated as a secret.
pub fn normalize_aws_transcribe_credential(
    input: &str,
) -> Result<Zeroizing<String>, CloudSpeechError> {
    let document = AwsIamCredentialDocument::parse(input)?;
    document.credentials()?;
    serde_json::to_string(&document)
        .map(Zeroizing::new)
        .map_err(|_| CloudSpeechError::Authentication)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aws_credential_normalization_preserves_large_temporary_tokens() {
        let token = "fixture".repeat(2048);
        let json = serde_json::json!({
            "AccessKeyId": "EXAMPLE",
            "SecretAccessKey": "test/secret+value",
            "SessionToken": token.as_str(),
        });
        let compact = normalize_aws_transcribe_credential(&json.to_string()).unwrap();
        assert!(compact.len() > 4096);
        let document = AwsIamCredentialDocument::parse(&compact).unwrap();
        assert!(document
            .session_token
            .as_deref()
            .is_some_and(|value| value == &token));
        assert!(document.credentials().is_ok());
        assert!(normalize_aws_transcribe_credential("{}").is_err());
    }
}
