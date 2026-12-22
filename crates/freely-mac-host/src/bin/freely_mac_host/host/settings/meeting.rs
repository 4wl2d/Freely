//! A meeting uses the exact settings revision committed by Start. Consent and
//! the one-use Plan lease are issued together while holding the writer lock.

use freely_mac_host::plan_owner::Scope as PlanScope;
use freely_mac_host::protocol::{
    AnswerRouteSelection, CloudSpeechStart, MeetingLanguage, MeetingMicrophone, MeetingPreparation,
    MeetingSystemAudio,
};
use freely_storage::{
    CloudSpeechSettings, DesktopSettings, DesktopSettingsStore, InterfaceLanguage,
    PreferencesError, SystemAudioScope,
};

pub(in crate::host) fn meeting_preparation(settings: &DesktopSettings) -> MeetingPreparation {
    let audio = &settings.preferences.audio;
    let microphone = if audio.microphone_enabled {
        match audio.microphone_device_uid.clone() {
            Some(uid) => MeetingMicrophone::Device { uid },
            None => MeetingMicrophone::SystemDefault,
        }
    } else {
        MeetingMicrophone::Off
    };
    // All-system capture requires an explicit selection for each meeting.
    let system_audio =
        if audio.system_audio_enabled && audio.system_scope == SystemAudioScope::Application {
            match audio.application_bundle_id.clone() {
                Some(bundle_id) => MeetingSystemAudio::Application { bundle_id },
                None => MeetingSystemAudio::Off,
            }
        } else {
            MeetingSystemAudio::Off
        };
    let interface_language = match settings.interface_language {
        InterfaceLanguage::English => MeetingLanguage::English,
        InterfaceLanguage::Russian => MeetingLanguage::Russian,
    };
    MeetingPreparation {
        onboarding_completed: settings.preferences.onboarding_completed,
        interface_language,
        speech_language: Some(audio.speech_language.clone()),
        microphone,
        system_audio,
    }
}

/// Whether [`meeting_preparation`] turned a saved All system audio choice
/// off, so the panel can say so instead of silently dropping it.
pub(in crate::host) fn system_audio_reset(settings: &DesktopSettings) -> bool {
    let audio = &settings.preferences.audio;
    audio.system_audio_enabled && audio.system_scope == SystemAudioScope::AllSystemAudio
}

#[derive(Debug, PartialEq)]
pub(in crate::host) struct CommittedMeetingPreparation {
    pub(in crate::host) settings_revision: [u8; 32],
    pub(in crate::host) speech: Option<CloudSpeechStart>,
    pub(in crate::host) plan: Option<PlanScope>,
}

pub(in crate::host) fn save_meeting_preparation(
    store: &DesktopSettingsStore,
    preparation: MeetingPreparation,
    confirmed_speech: Option<CloudSpeechSettings>,
    transcription_only: bool,
    reviewed_answer: Option<&AnswerRouteSelection>,
) -> Result<CommittedMeetingPreparation, PreferencesError> {
    let mut writer = store.open_writer()?;
    let mut settings = store.read_existing()?;
    if settings.cloud_speech != confirmed_speech {
        return Err(PreferencesError::CloudSpeechConsentRequired);
    }
    // A settings write can land after the panel rendered, including while a
    // cloud speech consent sheet is visible. Never substitute a new recipient.
    if !transcription_only {
        let current = AnswerRouteSelection::from_settings(&settings);
        if current.has_answer_provider().then_some(&current) != reviewed_answer {
            return Err(PreferencesError::AnswerSelectionChanged);
        }
    }
    let audio = &mut settings.preferences.audio;
    if confirmed_speech.is_some() {
        if preparation.speech_language.as_deref() != Some(audio.speech_language.as_str()) {
            return Err(PreferencesError::CloudSpeechConsentRequired);
        }
    } else if let Some(language) = preparation.speech_language {
        if language != audio.speech_language {
            if !matches!(language.as_str(), "auto" | "en" | "ru") {
                return Err(PreferencesError::InvalidConfiguration);
            }
            audio.speech_language = language;
        }
    }
    audio.microphone_enabled = preparation.microphone != MeetingMicrophone::Off;
    audio.microphone_device_uid = match preparation.microphone {
        MeetingMicrophone::Device { uid } if !uid.trim().is_empty() => Some(uid),
        MeetingMicrophone::Device { .. } => return Err(PreferencesError::InvalidConfiguration),
        MeetingMicrophone::Off | MeetingMicrophone::SystemDefault => None,
    };
    audio.system_audio_enabled = preparation.system_audio != MeetingSystemAudio::Off;
    audio.system_scope = SystemAudioScope::Application;
    audio.application_bundle_id = match preparation.system_audio {
        MeetingSystemAudio::Application { bundle_id } if !bundle_id.trim().is_empty() => {
            Some(bundle_id)
        }
        MeetingSystemAudio::Application { .. } => {
            return Err(PreferencesError::InvalidConfiguration)
        }
        MeetingSystemAudio::AllSystemAudio => {
            audio.system_scope = SystemAudioScope::AllSystemAudio;
            None
        }
        MeetingSystemAudio::Off => None,
    };
    if !audio.microphone_enabled && !audio.system_audio_enabled {
        return Err(PreferencesError::InvalidConfiguration);
    }
    settings.interface_language = match preparation.interface_language {
        MeetingLanguage::English => InterfaceLanguage::English,
        MeetingLanguage::Russian => InterfaceLanguage::Russian,
    };
    writer.save(&settings)?;
    // Pin every route and the selected profile to the document committed
    // under this writer, before another settings owner can replace it.
    let (saved, revision) = store.read_with_revision()?;
    let revision = revision.ok_or(PreferencesError::InvalidConfiguration)?;
    if saved != settings {
        return Err(PreferencesError::InvalidConfiguration);
    }
    let plan = if let Some(selected) = settings.chatgpt_answer.filter(|_| !transcription_only) {
        let mut lease = [0_u8; 16];
        unsafe { libc::arc4random_buf(lease.as_mut_ptr().cast(), lease.len()) };
        Some(PlanScope {
            lease,
            revision,
            selected,
        })
    } else {
        None
    };
    let speech = confirmed_speech.map(|connection| CloudSpeechStart {
        connection,
        audio: settings.preferences.audio,
    });
    Ok(CommittedMeetingPreparation {
        settings_revision: revision,
        speech,
        plan,
    })
}

/// Start pins a revision for the session helper. Only advance the durable
/// first-run flag after that helper has opened a capture source. Merge into
/// the latest document so any intervening placement or profile edit survives.
pub(in crate::host) fn confirm_first_capture(
    store: &DesktopSettingsStore,
) -> Result<(), PreferencesError> {
    if store.read_existing()?.preferences.onboarding_completed {
        return Ok(());
    }
    let mut writer = store.open_writer()?;
    let (mut settings, revision) = store.read_with_revision()?;
    if revision.is_some() && !settings.preferences.onboarding_completed {
        settings.preferences.onboarding_completed = true;
        writer.save(&settings)?;
    }
    Ok(())
}
