//! Publish a verified speech connection or switch back to local processing.
//! Only retire a vault entry after reading back the exact committed route.
use super::SETTINGS_CHANGED;
use crate::windows_app::answer_setup::unused_key::{Retired, UnusedKey};
use freely_desktop::cloud_speech::{cloud_speech_credential_store, same_credential};
use freely_llm::CredentialStoring;
use freely_storage::{
    CloudSpeechProvider, CloudSpeechSettings, DesktopSettings, DesktopSettingsStore,
};
use std::sync::Arc;
use zeroize::Zeroizing;

pub(super) fn publish_speech_selection(
    store: &DesktopSettingsStore,
    current: &mut DesktopSettings,
    previous: Option<&CloudSpeechSettings>,
    verified_language: Option<&str>,
    candidate: Option<(CloudSpeechSettings, Option<Zeroizing<String>>)>,
    vault: impl Fn(&CloudSpeechSettings) -> Arc<dyn CredentialStoring>,
) -> anyhow::Result<Option<UnusedKey>> {
    let mut writer = store.open_writer()?;
    let mut next = store.read_existing()?;
    if next.cloud_speech.as_ref() != previous
        || verified_language
            .is_some_and(|expected| expected != next.preferences.audio.speech_language)
    {
        *current = next;
        anyhow::bail!(SETTINGS_CHANGED);
    }
    let previous = next.cloud_speech.take();
    let candidate_vault = if let Some((settings, key)) = candidate {
        anyhow::ensure!(
            settings.valid() && settings.requires_credential() == key.is_some(),
            "Verify the exact speech connection and its authentication before saving."
        );
        anyhow::ensure!(
            !previous
                .as_ref()
                .is_some_and(|saved| same_credential(saved, &settings)),
            "A replacement speech connection needs a new credential scope."
        );
        let stored = if let Some(key) = key {
            let stored = vault(&settings);
            if let Err(error) = stored.save(&key) {
                // The AWS vault rolls back its own staging and preserves a committed record.
                if settings.provider != CloudSpeechProvider::AwsTranscribe {
                    let _ = stored.delete();
                }
                return Err(error.into());
            }
            Some(stored)
        } else {
            None
        };
        next.cloud_speech = Some(settings);
        stored
    } else {
        None
    };

    let published = writer.save(&next);
    let committed = store.read_existing()?;
    let matches_selection = committed.cloud_speech == next.cloud_speech;
    if !matches_selection {
        if let Some(candidate) = candidate_vault {
            let still_referenced = committed
                .cloud_speech
                .as_ref()
                .zip(next.cloud_speech.as_ref())
                .is_some_and(|(current, next)| same_credential(current, next));
            if !still_referenced {
                let _ = candidate.delete();
            }
        }
    }
    *current = committed;
    published?;
    anyhow::ensure!(
        matches_selection,
        "The speech selection could not be confirmed on disk."
    );
    let left =
        previous.filter(|previous| unused(previous, current) && vault(previous).delete().is_err());
    Ok(UnusedKey::of(left.map(Retired::Speech)))
}

/// Nothing saved needs the key of `previous`, which had one.
fn unused(previous: &CloudSpeechSettings, saved: &DesktopSettings) -> bool {
    previous.requires_credential()
        && !saved
            .cloud_speech
            .as_ref()
            .is_some_and(|selected| same_credential(selected, previous))
}

/// Deletes the key of a service that was left. Recheck under the writer lock
/// in case another settings window has selected it again.
pub(in crate::windows_app) fn retire_speech_key(
    store: &DesktopSettingsStore,
    previous: &CloudSpeechSettings,
) -> anyhow::Result<()> {
    retire_with(store, previous, cloud_speech_credential_store)
}

fn retire_with(
    store: &DesktopSettingsStore,
    previous: &CloudSpeechSettings,
    vault: impl Fn(&CloudSpeechSettings) -> Arc<dyn CredentialStoring>,
) -> anyhow::Result<()> {
    let _writer = store.open_writer()?;
    if unused(previous, &store.read_existing()?) {
        vault(previous).delete()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::speech_setup::SpeechConsent;
    use freely_llm::InMemoryCredentialStore;
    use freely_storage::{
        CloudSpeechRegion, CompatibleSpeechAuthentication, CompatibleSpeechEndpoint,
    };
    use std::cell::Cell;

    fn deepgram() -> CloudSpeechSettings {
        CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        )
    }

    fn compatible(
        endpoint: &str,
        authentication: CompatibleSpeechAuthentication,
    ) -> CloudSpeechSettings {
        CloudSpeechSettings::new_openai_compatible(
            CompatibleSpeechEndpoint::new(endpoint, authentication).unwrap(),
            "Exact-Model".into(),
        )
    }

    #[test]
    fn chunked_consent_expires_for_a_different_full_endpoint_or_authentication() {
        let settings = compatible(
            "https://speech.invalid/Team/audio/transcriptions",
            CompatibleSpeechAuthentication::ApiKey,
        );
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(settings.clone());
        let consent = SpeechConsent {
            settings: settings.clone(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));
        let changed = selected.cloud_speech.as_mut().unwrap();
        changed.compatible_endpoint = Some(
            CompatibleSpeechEndpoint::new(
                "https://speech.invalid/OtherTeam/audio/transcriptions",
                CompatibleSpeechAuthentication::ApiKey,
            )
            .unwrap(),
        );
        assert!(!same_credential(changed, &settings));
        assert!(!consent.matches(&selected));

        let mut changed = settings;
        changed.compatible_endpoint.as_mut().unwrap().authentication =
            CompatibleSpeechAuthentication::NoAuth;
        selected.cloud_speech = Some(changed);
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn no_auth_route_saves_and_disconnects_without_accessing_the_vault() {
        let settings = compatible(
            "https://speech.invalid/Team/audio/transcriptions",
            CompatibleSpeechAuthentication::NoAuth,
        );
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut current = DesktopSettings::default();
        let unreachable_vault = |_: &CloudSpeechSettings| -> Arc<dyn CredentialStoring> {
            panic!("An unauthenticated route must not access the credential vault")
        };
        assert!(publish_speech_selection(
            &store,
            &mut current,
            None,
            None,
            Some((settings.clone(), None)),
            unreachable_vault,
        )
        .unwrap()
        .is_none());
        assert_eq!(
            store.read_existing().unwrap().cloud_speech,
            Some(settings.clone())
        );
        assert!(publish_speech_selection(
            &store,
            &mut current,
            Some(&settings),
            None,
            None,
            unreachable_vault,
        )
        .unwrap()
        .is_none());
        assert!(store.read_existing().unwrap().cloud_speech.is_none());
    }

    #[test]
    fn consent_reserves_the_selected_vault_scope_and_exact_audio_preferences() {
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(deepgram());
        let consent = SpeechConsent {
            settings: selected.cloud_speech.clone().unwrap(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        selected.preferences.audio.microphone_device_uid = Some("aDifferentMic".into());
        assert!(!consent.matches(&selected));
        selected.preferences.audio = consent.audio.clone();
        selected.cloud_speech = Some(deepgram());
        assert!(!consent.matches(&selected));
        selected.cloud_speech = Some(consent.settings.clone());
        selected.cloud_speech.as_mut().unwrap().region = CloudSpeechRegion::Global;
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn aws_consent_expires_if_exact_locale_or_region_changes() {
        use freely_storage::{AwsTranscribeRegion, AWS_TRANSCRIBE_STANDARD_MODEL};
        let mut selected = DesktopSettings::default();
        let settings = CloudSpeechSettings::new_aws(
            AwsTranscribeRegion::EuropeCentral1,
            "de-DE".into(),
            AWS_TRANSCRIBE_STANDARD_MODEL.into(),
        );
        selected.cloud_speech = Some(settings.clone());
        let consent = SpeechConsent {
            settings,
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        let settings = selected.cloud_speech.as_mut().unwrap();
        settings.aws_language_code = Some("en-US".into());
        assert!(!consent.matches(&selected));

        let settings = selected.cloud_speech.as_mut().unwrap();
        settings.aws_language_code = Some("de-DE".into());
        settings.region = CloudSpeechRegion::AwsTranscribe(AwsTranscribeRegion::EuropeWest1);
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn changing_the_google_project_invalidates_consent_and_the_vault_scope() {
        use freely_storage::GoogleCloudSpeechRegion;

        let settings = CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            "original-project".into(),
            "en-US".into(),
            "long".into(),
        );
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(settings.clone());
        let consent = SpeechConsent {
            settings: settings.clone(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        selected.cloud_speech.as_mut().unwrap().locale = Some("fr-FR".into());
        assert!(!consent.matches(&selected));
        assert!(same_credential(
            &settings,
            selected.cloud_speech.as_ref().unwrap()
        ));

        selected.cloud_speech.as_mut().unwrap().google_project = Some("another-project".into());
        assert!(!consent.matches(&selected));
        assert!(!same_credential(
            &settings,
            selected.cloud_speech.as_ref().unwrap()
        ));
    }

    #[test]
    fn verified_cloud_replacement_retires_the_old_key_after_disk_readback() {
        let previous = deepgram();
        let next = deepgram();
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(previous.clone());
        current.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&current).unwrap();

        let old_vault = Arc::new(InMemoryCredentialStore::default());
        old_vault.save("fixture-previous-key").unwrap();
        let new_vault = Arc::new(InMemoryCredentialStore::default());
        let pending = Zeroizing::new("fixture-verified-key".into());
        let read_before_retirement = Cell::new(false);
        let retired = publish_speech_selection(
            &store,
            &mut current,
            Some(&previous),
            Some("ru"),
            Some((next.clone(), Some(pending))),
            |scope| {
                if scope == &previous {
                    assert_eq!(
                        store.read_existing().unwrap().cloud_speech,
                        Some(next.clone())
                    );
                    read_before_retirement.set(true);
                    old_vault.clone()
                } else {
                    assert_eq!(scope, &next);
                    new_vault.clone()
                }
            },
        )
        .unwrap();
        assert!(retired.is_none());
        assert!(read_before_retirement.get());
        assert_eq!(current.cloud_speech, Some(next));
        assert!(old_vault.load().unwrap().is_none());
        assert_eq!(
            new_vault.load().unwrap().as_deref(),
            Some("fixture-verified-key")
        );
    }

    #[test]
    fn a_kept_key_is_deleted_later_unless_its_service_is_in_use_again() {
        let kept = compatible(
            "https://speech.invalid/Team/audio/transcriptions",
            CompatibleSpeechAuthentication::ApiKey,
        );
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut saved = DesktopSettings::default();
        saved.cloud_speech = Some(kept.clone());
        store.open_writer().unwrap().save(&saved).unwrap();
        let vault = Arc::new(InMemoryCredentialStore::new(Some(
            "fixture-kept-key".into(),
        )));

        retire_with(&store, &kept, |_| panic!("the key is in use")).unwrap();
        saved.cloud_speech = Some(deepgram());
        store.open_writer().unwrap().save(&saved).unwrap();
        retire_with(&store, &kept, |_| vault.clone()).unwrap();
        assert!(vault.load().unwrap().is_none());
    }

    #[test]
    fn a_verified_probe_cannot_publish_after_the_saved_language_changes() {
        let previous = deepgram();
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(previous.clone());
        current.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&current).unwrap();

        let pending = Zeroizing::new("fixture-candidate-key".into());
        assert!(publish_speech_selection(
            &store,
            &mut current,
            Some(&previous),
            Some("en"),
            Some((deepgram(), Some(pending))),
            |_| panic!("stale verification must not write a key"),
        )
        .is_err());
        assert_eq!(store.read_existing().unwrap().cloud_speech, Some(previous));
    }
}
