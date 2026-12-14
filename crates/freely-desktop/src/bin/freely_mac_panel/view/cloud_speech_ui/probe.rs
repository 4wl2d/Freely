//! Network probes and Keychain work. Probes return candidate data. They
//! cannot commit settings after an editor has been cancelled or replaced.
use super::{
    credential_failure, read_desktop_settings, Failure, PendingChunkedProbe, ProbeCompletion,
    ProbeCredential, ProbeMode,
};
use crate::provider_store;
use freely_desktop::cloud_speech::{
    chunked_speech_details, cloud_speech_keychain, same_credential,
    verify_azure_fast_credentials_with_key, verify_chunked_connection_with_synthetic_audio,
    verify_connection_with_credential,
};
use freely_llm::macos_keychain::KeychainCredentialStore;
use freely_llm::CredentialStoring;
use freely_storage::{CloudSpeechProvider as Provider, CloudSpeechSettings};
use zeroize::Zeroizing;

pub(super) fn speech_vault(
    settings: &CloudSpeechSettings,
) -> Result<KeychainCredentialStore, Failure> {
    let interaction = provider_store::silent_keychain().ok_or(Failure::Vault)?;
    Ok(cloud_speech_keychain(settings).with_interaction(interaction))
}

/// An old route can be selected again after a save but before the panel
/// sees its receipt. In that case the selected credential stays in use.
pub(super) fn retire_credential(retired: &CloudSpeechSettings) -> bool {
    !retired.requires_credential()
        || provider_store::with_current_routes(|current| {
            current
                .cloud_speech
                .as_ref()
                .is_some_and(|active| same_credential(active, retired))
                || delete_credential(retired)
        })
}

pub(super) fn delete_credential(settings: &CloudSpeechSettings) -> bool {
    !settings.requires_credential()
        || speech_vault(settings).is_ok_and(|vault| vault.delete().is_ok())
}

pub(super) async fn probe(
    settings: CloudSpeechSettings,
    credential: ProbeCredential,
    mode: ProbeMode,
) -> Result<ProbeCompletion, Failure> {
    let credential = match credential {
        ProbeCredential::Entered(key) => Some(key),
        ProbeCredential::Saved(saved) => Some(
            speech_vault(&saved)?
                .load()
                .map_err(|_| Failure::Vault)?
                .map(Zeroizing::new)
                .ok_or_else(|| credential_failure(saved.provider))?,
        ),
        ProbeCredential::NoAuth => None,
    };
    if matches!(mode, ProbeMode::AzureCredentials) {
        let credential = credential.ok_or(Failure::RegionalCredential(Provider::AzureFast))?;
        verify_azure_fast_credentials_with_key(&settings, &credential)
            .await
            .map_err(Failure::Connection)?;
        let details = chunked_speech_details(&settings).map_err(Failure::Connection)?;
        return Ok(ProbeCompletion::AzureCredentials(Box::new(
            PendingChunkedProbe {
                settings,
                credential: ProbeCredential::Entered(credential),
                details,
            },
        )));
    }
    let language = if settings.provider == Provider::AwsTranscribe {
        settings
            .aws_language_code
            .clone()
            .ok_or(Failure::AwsLanguage)?
    } else if let Some(locale) = &settings.locale {
        locale.clone()
    } else {
        read_desktop_settings()?.preferences.audio.speech_language
    };
    let raw = credential.as_deref().map(String::as_str);
    let result = if settings.provider.is_chunked() {
        verify_chunked_connection_with_synthetic_audio(&settings, &language, raw).await
    } else {
        verify_connection_with_credential(&settings, &language, raw.ok_or(Failure::Key)?).await
    };
    result.map_err(Failure::Connection)?;
    Ok(ProbeCompletion::Verified {
        settings,
        credential,
    })
}
