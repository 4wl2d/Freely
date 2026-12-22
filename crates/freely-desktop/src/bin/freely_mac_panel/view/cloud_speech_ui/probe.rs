//! Network probes and Keychain work. Probes return candidate data. They
//! cannot commit settings after an editor has been cancelled or replaced.
use super::{
    can_reuse_credential, read_desktop_settings, CloudSpeechSettingsRequest, Failure,
    PendingChunkedProbe, ProbeCompletion, ProbeCredential, ProbeMode, TestFile,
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

fn delete_credential(settings: &CloudSpeechSettings) -> bool {
    !settings.requires_credential()
        || speech_vault(settings).is_ok_and(|vault| vault.delete().is_ok())
}

fn resolve_credential(
    request: &CloudSpeechSettingsRequest,
    current: &freely_storage::DesktopSettings,
    credential: ProbeCredential,
    load: impl FnOnce(&CloudSpeechSettings) -> Result<Option<String>, Failure>,
) -> Result<Option<Zeroizing<String>>, Failure> {
    // Reject a superseded review before opening the vault or sending any request.
    if !request.matches(current) {
        return Err(Failure::SelectionChanged);
    }
    let settings = request.proposed.as_ref().ok_or(Failure::Settings)?;
    match credential {
        ProbeCredential::Entered(key) if settings.requires_credential() => Ok(Some(key)),
        ProbeCredential::Saved(saved)
            if request.expected.as_ref() == Some(&saved)
                && can_reuse_credential(&saved, settings) =>
        {
            let key = load(&saved)?.ok_or(Failure::MissingSavedCredential)?;
            Ok(Some(Zeroizing::new(key)))
        }
        ProbeCredential::NoAuth if !settings.requires_credential() => Ok(None),
        _ => Err(Failure::SelectionChanged),
    }
}

pub(super) async fn probe(
    request: Box<CloudSpeechSettingsRequest>,
    credential: ProbeCredential,
    mode: ProbeMode,
) -> Result<ProbeCompletion, Failure> {
    let credential =
        resolve_credential(&request, &read_desktop_settings()?, credential, |saved| {
            speech_vault(saved)?.load().map_err(|_| Failure::Vault)
        })?;
    let settings = request.proposed.as_ref().ok_or(Failure::Settings)?;
    let language = request
        .verified_language
        .as_deref()
        .ok_or(Failure::Settings)?;
    if matches!(mode, ProbeMode::AzureCredentials) {
        let credential = credential.ok_or(Failure::RegionalCredential(Provider::AzureFast))?;
        verify_azure_fast_credentials_with_key(settings, &credential)
            .await
            .map_err(Failure::Connection)?;
        let details = chunked_speech_details(settings).map_err(Failure::Connection)?;
        return Ok(ProbeCompletion::AzureCredentials(Box::new(
            PendingChunkedProbe {
                test: TestFile {
                    settings: settings.clone(),
                    details,
                    verified_language: language.to_owned(),
                },
                credential: ProbeCredential::Entered(credential),
            },
        )));
    }
    let raw = credential.as_deref().map(String::as_str);
    let result = if settings.provider.is_chunked() {
        verify_chunked_connection_with_synthetic_audio(settings, language, raw).await
    } else {
        verify_connection_with_credential(settings, language, raw.ok_or(Failure::Key)?).await
    };
    if raw.is_none() && result == Err(freely_stt::CloudSpeechError::Authentication) {
        return Err(Failure::AuthenticationRequired);
    }
    result.map_err(Failure::Connection)?;
    Ok(ProbeCompletion::Verified {
        request,
        credential,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{CloudSpeechRegion, DesktopSettings};

    #[test]
    fn stale_or_retargeted_probes_cannot_open_the_saved_vault() {
        let selected = || {
            CloudSpeechSettings::new(
                Provider::Deepgram,
                CloudSpeechRegion::EuropeanUnion,
                "nova-3".into(),
            )
        };
        let saved = selected();
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(saved.clone());
        let mut request = CloudSpeechSettingsRequest {
            expected: Some(saved.clone()),
            proposed: Some(selected()),
            verified_language: Some(current.preferences.audio.speech_language.clone()),
        };
        let reuse = || ProbeCredential::Saved(saved.clone());
        let forbidden = |_: &CloudSpeechSettings| panic!("stale review reached the vault");
        assert!(matches!(
            resolve_credential(&request, &current, reuse(), |_| Ok(None)),
            Err(Failure::MissingSavedCredential)
        ));
        assert!(matches!(
            resolve_credential(&request, &current, reuse(), |scope| {
                assert_eq!(scope, &saved);
                Ok(Some("fixture".into()))
            }),
            Ok(Some(key)) if key.as_str() == "fixture"
        ));
        current.cloud_speech = Some(selected());
        assert!(matches!(
            resolve_credential(&request, &current, reuse(), forbidden),
            Err(Failure::SelectionChanged)
        ));
        current.cloud_speech = Some(saved.clone());
        request.proposed.as_mut().unwrap().region = CloudSpeechRegion::Global;
        assert!(matches!(
            resolve_credential(&request, &current, reuse(), forbidden),
            Err(Failure::SelectionChanged)
        ));
        request.proposed = Some(selected());
        request.verified_language = None;
        assert!(matches!(
            resolve_credential(&request, &current, reuse(), forbidden),
            Err(Failure::SelectionChanged)
        ));
    }
}
