use crate::windows_app::speech_setup::SpeechConsent;
use anyhow::{bail, ensure, Result};
use freely_storage::{AudioPreferences, CloudSpeechSettings, DesktopSettings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::windows_app) enum SpeechStart {
    Local,
    ConfirmedCloud { consent_digest: [u8; 32] },
}

impl SpeechStart {
    // The panel calls this only after explicit approval and comparing the approved
    // settings with the committed snapshot under its settings lock.
    pub(in crate::windows_app) fn approve(
        consent: &SpeechConsent,
        revision: &[u8; 32],
    ) -> Result<Self> {
        Ok(Self::ConfirmedCloud {
            consent_digest: proof(&consent.settings, &consent.audio, revision)?,
        })
    }

    pub(in crate::windows_app) fn validate(
        &self,
        settings: &DesktopSettings,
        revision: &[u8; 32],
    ) -> Result<()> {
        match (self, settings.cloud_speech.as_ref()) {
            (Self::Local, None) => Ok(()),
            (Self::ConfirmedCloud { consent_digest }, Some(cloud)) => {
                ensure!(
                    *consent_digest == proof(cloud, &settings.preferences.audio, revision)?,
                    "The confirmed Windows cloud speech scope changed before start."
                );
                Ok(())
            }
            _ => bail!("The Windows meeting requires approval for its selected speech route."),
        }
    }
}

fn proof(
    settings: &CloudSpeechSettings,
    audio: &AudioPreferences,
    revision: &[u8; 32],
) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(b"Freely: Windows session cloud speech approval v1\0");
    digest.update(revision);
    // Settings contain a credential reference. The vault secret is never read here.
    digest.update(serde_json::to_vec(&(settings, audio))?);
    Ok(digest.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, SystemAudioScope};

    const REVISION: [u8; 32] = [7; 32];

    fn fixture() -> (DesktopSettings, SpeechConsent) {
        let mut settings = DesktopSettings::default();
        let cloud = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        );
        settings.cloud_speech = Some(cloud.clone());
        settings.preferences.audio.application_bundle_id = Some(r"C:\Test\meeting.exe".into());
        let consent = SpeechConsent {
            settings: cloud,
            audio: settings.preferences.audio.clone(),
        };
        (settings, consent)
    }

    #[test]
    fn local_and_cloud_starts_cannot_substitute_for_one_another() {
        let (settings, consent) = fixture();
        let local = DesktopSettings::default();
        let approved = SpeechStart::approve(&consent, &REVISION).unwrap();
        assert!(SpeechStart::Local.validate(&local, &REVISION).is_ok());
        assert!(SpeechStart::Local.validate(&settings, &REVISION).is_err());
        assert!(approved.validate(&settings, &REVISION).is_ok());
        assert!(approved.validate(&local, &REVISION).is_err());
        assert!(serde_json::from_str::<SpeechStart>(r#"{"confirmed_cloud":{}}"#).is_err());
    }

    #[test]
    fn cloud_approval_binds_the_revision_provider_credential_and_audio_scope() {
        let (settings, consent) = fixture();
        let approved = SpeechStart::approve(&consent, &REVISION).unwrap();
        assert!(approved.validate(&settings, &[8; 32]).is_err());

        let mut changed = settings.clone();
        changed.cloud_speech.as_mut().unwrap().provider = CloudSpeechProvider::AssemblyAi;
        assert!(approved.validate(&changed, &REVISION).is_err());
        let mut changed = settings.clone();
        changed.cloud_speech.as_mut().unwrap().region = CloudSpeechRegion::Global;
        assert!(approved.validate(&changed, &REVISION).is_err());
        let mut changed = settings.clone();
        let cloud = changed.cloud_speech.as_mut().unwrap();
        cloud.credential_id = uuid::Uuid::new_v4();
        assert!(approved.validate(&changed, &REVISION).is_err());
        let mut changed = settings.clone();
        changed.cloud_speech.as_mut().unwrap().model = "nova-2".into();
        assert!(approved.validate(&changed, &REVISION).is_err());
        let mut changed = settings.clone();
        changed.preferences.audio.microphone_device_uid = Some("different-microphone".into());
        assert!(approved.validate(&changed, &REVISION).is_err());
        let mut changed = settings;
        changed.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        assert!(approved.validate(&changed, &REVISION).is_err());
    }

    #[test]
    fn the_wire_contains_only_a_digest_and_rejects_extra_fields() {
        let (settings, consent) = fixture();
        let approved = SpeechStart::approve(&consent, &REVISION).unwrap();
        let mut wire = serde_json::to_value(&approved).unwrap();
        let payload = wire
            .get_mut("confirmed_cloud")
            .unwrap()
            .as_object_mut()
            .unwrap();
        assert_eq!(payload.len(), 1);
        assert_eq!(payload["consent_digest"].as_array().unwrap().len(), 32);
        let decoded: SpeechStart = serde_json::from_value(wire.clone()).unwrap();
        assert!(decoded.validate(&settings, &REVISION).is_ok());

        wire["confirmed_cloud"]["credential"] = serde_json::json!("unexpected credential");
        assert!(serde_json::from_value::<SpeechStart>(wire).is_err());
    }
}
