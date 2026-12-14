//! Child startup. Keep the settings writer while resolving the pinned credentials.
//! Grok's external account probe releases it and verifies the exact revision again.
//! Capture starts only after all required admission checks have succeeded.

use super::protocol::{await_admission, send_preparation_failure, validate_context, StartRequest};
use crate::windows_app::capture::NativeCapture;
use crate::windows_app::session::chatgpt_relay;
use crate::windows_app::session::grok::{self, GrokStartFailure};
use crate::windows_app::session::local_model::build_speech_engine;
use crate::windows_app::session::observation::PreparationFailure;
use crate::windows_app::session::revocation::RevocationEvent;
use anyhow::{anyhow, ensure, Context as _, Result};
use freely_desktop::cloud_speech::{cloud_speech_credential_store, open_route};
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_desktop::windows_session::{Meeting, MeetingAnswers};
use freely_platform_win::wasapi_loopback::ParentProcessExclusion;
use freely_storage::{
    local_answer_origin, valid_local_model_id, DesktopLocalSpeechModel, DesktopSettings,
    DesktopSettingsStore, DesktopSettingsWriter, GrokBuildAnswerSettings, SystemAudioScope,
};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Handle;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CaptureScope<'a> {
    MicrophoneOnly,
    Application(Option<&'a str>),
    AllSystemAudio,
}

pub(super) fn capture_scope(settings: &DesktopSettings) -> Option<CaptureScope<'_>> {
    let audio = &settings.preferences.audio;
    let cloud = settings.cloud_speech.is_some();
    let supported = settings.local_answer.as_ref().is_none_or(|local| {
        local_answer_origin(&local.endpoint).is_some() && valid_local_model_id(&local.model)
    }) && settings
        .grok_build_answer
        .as_ref()
        .is_none_or(|selection| GrokBuildAnswerSettings::supports_model(&selection.model))
        && (cloud
            || WHISPER_ENGINE_LINKED
            || settings.local_speech == DesktopLocalSpeechModel::Parakeet);
    if !supported {
        return None;
    }
    if !audio.system_audio_enabled {
        return audio
            .microphone_enabled
            .then_some(CaptureScope::MicrophoneOnly);
    }
    match audio.system_scope {
        SystemAudioScope::Application => Some(CaptureScope::Application(
            audio.application_bundle_id.as_deref(),
        )),
        SystemAudioScope::AllSystemAudio => Some(CaptureScope::AllSystemAudio),
    }
}

pub(super) struct PreparedMeeting {
    pub(super) meeting: Arc<Meeting>,
    pub(super) has_answers: bool,
    pub(super) revocation: Option<Arc<RevocationEvent>>,
}

pub(super) async fn start(
    request: StartRequest,
    owner: &Arc<OwnedHandle>,
    owner_pid: u32,
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
) -> Result<Option<PreparedMeeting>> {
    validate_context(&request.context)?;
    let revocation = cloud_revocation(request.uses_cloud(), request.revoke_handle)?;
    let revision = request.revision;

    // Provider setup can take several seconds. Invalidate the pending
    // Start even if the user has already unlocked by the time it returns.
    let admission = Meeting::prepare_capture()?;
    let directory = DesktopSettingsStore::default_directory()?;
    let store = DesktopSettingsStore::new(&directory);
    let (lock, settings) = match read_start_settings(&store, revision) {
        Ok(snapshot) => snapshot,
        Err(failure) => {
            send_preparation_failure(writer, failure).await?;
            return Ok(None);
        }
    };
    request.speech.validate(&settings, &revision)?;
    let mut settings = settings.for_meeting(request.transcription_only);
    ensure!(
        settings.grok_build_answer.is_some() == request.grok_workspace.is_some(),
        "The Grok Build workspace did not match the selected answer connection."
    );
    ensure!(
        settings.chatgpt_answer.is_some() == request.plan_nonce.is_some(),
        "The private plan relay did not match the selected answer connection."
    );
    let capture = capture_for_owner(&settings, owner, owner_pid)?;
    let (lock, answers) =
        match bind_answers(&mut settings, &store, lock, &directory, &request, owner_pid).await {
            Ok(result) => result,
            Err(failure) => {
                send_preparation_failure(writer, failure).await?;
                return Ok(None);
            }
        };
    let grant = if let Some(route) = settings.cloud_speech.as_ref() {
        let event = revocation
            .as_ref()
            .context("Missing cloud audio revocation event.")?;
        ensure!(!event.is_signalled(), "Cloud audio admission was revoked.");
        let credential = cloud_speech_credential_store(route);
        // Resolving this route does not open a socket. The event remains a live
        // check on every audio admission after the owner's explicit Begin.
        let route = match open_route(
            route,
            &settings.preferences.audio.speech_language,
            credential.as_ref(),
        ) {
            Ok(route) => route,
            Err(error) => {
                drop(lock);
                send_preparation_failure(writer, PreparationFailure::CloudSpeech(error)).await?;
                return Ok(None);
            }
        };
        Some(
            route
                .require_audio_admission(event.admission_while_owned(owner))
                .confirm(settings.preferences.audio.clone()),
        )
    } else {
        None
    };
    if request.needs_explicit_begin() {
        await_admission(reader, writer, revocation.as_deref()).await?;
    }
    drop(lock);

    let context = request.context;
    let has_answers = answers.has_answers();
    let handle = Handle::current();
    let meeting = if let Some(grant) = grant {
        Meeting::start_cloud_prepared(
            admission,
            capture,
            settings.preferences,
            answers,
            grant,
            context,
            &handle,
        )?
    } else {
        let models_root = directory.join("Models");
        let installation =
            ResolvedLocalSpeech::resolve_windows(&settings.local_speech, &models_root)?;
        let engine = build_speech_engine(
            &installation,
            &models_root,
            &std::env::current_exe()?,
            &settings.preferences.audio.speech_language,
        )?;
        Meeting::start_prepared(
            admission,
            capture,
            engine,
            settings.preferences,
            answers,
            context,
            &handle,
        )?
    };
    Ok(Some(PreparedMeeting {
        meeting,
        has_answers,
        revocation,
    }))
}

fn cloud_revocation(
    cloud: bool,
    revoke_handle: Option<u64>,
) -> Result<Option<Arc<RevocationEvent>>> {
    match (cloud, revoke_handle) {
        (true, Some(handle)) => {
            // The authenticated owner duplicated this unnamed event into
            // the exact process that accepted the private Start.
            let event = unsafe { RevocationEvent::from_child_handle(handle) }?;
            ensure!(!event.is_signalled(), "Cloud audio admission was revoked.");
            Ok(Some(Arc::new(event)))
        }
        (false, None) => Ok(None),
        _ => Err(anyhow!(
            "The Windows speech authorization did not match its route."
        )),
    }
}

fn capture_for_owner(
    settings: &DesktopSettings,
    owner: &OwnedHandle,
    owner_pid: u32,
) -> Result<Arc<NativeCapture>> {
    let scope = capture_scope(settings).context("The Windows meeting scope is unsupported.")?;
    Ok(Arc::new(match scope {
        CaptureScope::MicrophoneOnly => NativeCapture::microphone_only(),
        CaptureScope::Application(application) => {
            NativeCapture::selected_application_only(application.map(str::to_owned))
        }
        CaptureScope::AllSystemAudio => {
            let parent =
                ParentProcessExclusion::from_authenticated_parent(owner.try_clone()?, owner_pid)
                    .context("Could not verify the Windows system audio exclusion.")?;
            NativeCapture::all_system_excluding_parent(parent)
        }
    }))
}

async fn bind_answers<'a>(
    settings: &mut DesktopSettings,
    store: &'a DesktopSettingsStore,
    lock: DesktopSettingsWriter<'a>,
    directory: &Path,
    request: &StartRequest,
    owner_pid: u32,
) -> Result<(DesktopSettingsWriter<'a>, MeetingAnswers), PreparationFailure> {
    if let Some(workspace) = request.grok_workspace {
        drop(lock);
        let answers = grok::bind(directory, settings, workspace).await?;
        let lock = store
            .open_writer()
            .map_err(|_| GrokStartFailure::Unavailable)?;
        let (_, current_revision) = store
            .read_with_revision()
            .map_err(|_| GrokStartFailure::Unavailable)?;
        if current_revision != Some(request.revision) {
            return Err(GrokStartFailure::SettingsChanged.into());
        }
        settings.preferences.ai.automatic_answers = false;
        return Ok((lock, answers));
    }

    let answers = match request.plan_nonce.as_deref() {
        Some(nonce) => {
            let provider = chatgpt_relay::connect(nonce, owner_pid)
                .await
                .map_err(|_| PreparationFailure::AnswerConnection)?;
            MeetingAnswers::ChatGptRelay(Arc::new(provider))
        }
        None => prepare_answers(settings)?,
    };
    Ok((lock, answers))
}

fn read_start_settings(
    store: &DesktopSettingsStore,
    revision: [u8; 32],
) -> Result<(DesktopSettingsWriter<'_>, DesktopSettings), PreparationFailure> {
    let writer = store
        .open_writer()
        .map_err(|_| PreparationFailure::SettingsChanged)?;
    let (settings, actual_revision) = store
        .read_with_revision()
        .map_err(|_| PreparationFailure::SettingsChanged)?;
    if actual_revision != Some(revision) {
        return Err(PreparationFailure::SettingsChanged);
    }
    Ok((writer, settings))
}

fn prepare_answers(
    settings: &mut DesktopSettings,
) -> std::result::Result<MeetingAnswers, PreparationFailure> {
    if settings.chatgpt_answer.is_some() {
        Err(PreparationFailure::AnswerConnection)
    } else if let Some(api) = &settings.api_answer {
        Ok(MeetingAnswers::pinned_api(api))
    } else if let Some(custom) = &settings.custom_answer {
        settings.preferences.ai.automatic_answers = false;
        MeetingAnswers::custom(custom, &settings.preferences.ai)
            .map_err(|_| PreparationFailure::AnswerConnection)
    } else {
        Ok(MeetingAnswers::Desktop {
            local: settings.local_answer.take(),
            api: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::eligible;
    use super::*;
    use crate::windows_app::session::cloud_consent::SpeechStart;
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, CustomAnswerEndpoint,
        CustomAnswerSettings, LocalAnswerProfile, LocalAnswerSettings,
    };
    use uuid::Uuid;

    #[test]
    fn a_missing_or_replaced_document_cannot_satisfy_the_start_revision() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        assert!(matches!(
            read_start_settings(&store, [0; 32]),
            Err(PreparationFailure::SettingsChanged)
        ));
        assert!(!store.file_path().exists());

        let mut settings = DesktopSettings::default();
        store.open_writer().unwrap().save(&settings).unwrap();
        let revision = store.read_with_revision().unwrap().1.unwrap();
        let (lock, pinned) = read_start_settings(&store, revision).unwrap();
        assert_eq!(pinned, settings);
        drop(lock);

        settings.preferences.audio.system_audio_enabled = true;
        store.open_writer().unwrap().save(&settings).unwrap();
        assert!(matches!(
            read_start_settings(&store, revision),
            Err(PreparationFailure::SettingsChanged)
        ));
        assert_eq!(store.read_existing().unwrap(), settings);
    }

    #[test]
    fn the_child_requires_linked_local_speech_and_an_explicit_capture_scope() {
        let mut settings = DesktopSettings::default();
        assert_eq!(capture_scope(&settings), Some(CaptureScope::MicrophoneOnly));

        settings.preferences.audio.system_audio_enabled = true;
        assert_eq!(
            capture_scope(&settings),
            Some(CaptureScope::Application(None))
        );
        settings.preferences.audio.application_bundle_id = Some(r"C:\Apps\meeting.exe".into());
        assert_eq!(
            capture_scope(&settings),
            Some(CaptureScope::Application(Some(r"C:\Apps\meeting.exe")))
        );

        settings.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        assert_eq!(capture_scope(&settings), Some(CaptureScope::AllSystemAudio));
        settings.preferences.audio.system_audio_enabled = false;
        assert_eq!(capture_scope(&settings), Some(CaptureScope::MicrophoneOnly));
        settings.preferences.audio.microphone_enabled = false;
        assert!(capture_scope(&settings).is_none());
        settings.preferences.audio.microphone_enabled = true;
        settings.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert_eq!(
            capture_scope(&settings),
            WHISPER_ENGINE_LINKED.then_some(CaptureScope::MicrophoneOnly)
        );

        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.system_scope = SystemAudioScope::Application;
        assert_eq!(capture_scope(&settings).is_some(), WHISPER_ENGINE_LINKED);
    }

    #[test]
    fn the_child_admits_only_the_selected_loopback_answer_origin() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.system_audio_enabled = true;
        settings.preferences.audio.application_bundle_id = Some(r"C:\Apps\meeting.exe".into());
        let local = |endpoint: &str| LocalAnswerSettings {
            profile: LocalAnswerProfile::LlamaServer,
            endpoint: endpoint.into(),
            model: "selected-model:Q4".into(),
        };

        for endpoint in [
            "http://localhost:9931/v1",
            "http://[::1]:9931",
            "http://127.0.0.1:9931",
        ] {
            settings.local_answer = Some(local(endpoint));
            assert!(capture_scope(&settings).is_some());
        }
        for endpoint in [
            "http://192.0.2.1:9931",
            "http://model.example.com:9931",
            "http://user:password@127.0.0.1:9931",
            "http://127.0.0.1:9931/other",
        ] {
            settings.local_answer = Some(local(endpoint));
            assert!(capture_scope(&settings).is_none());
        }
    }

    #[test]
    fn the_child_admits_saved_api_and_custom_answers_without_starting_requests() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.microphone_enabled = true;
        settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "fixture-model".into(),
        ));
        assert!(eligible(&settings));

        let endpoint =
            CustomAnswerEndpoint::new("http://127.0.0.1:9/v1", CustomAnswerAuth::None).unwrap();
        settings
            .select_custom_answer(Some(
                CustomAnswerSettings::new(endpoint, "fixture-model".into()).unwrap(),
            ))
            .unwrap();
        assert!(eligible(&settings));
        settings.preferences.ai.automatic_answers = true;
        assert!(matches!(
            prepare_answers(&mut settings),
            Ok(MeetingAnswers::Custom { .. })
        ));
        assert!(!settings.preferences.ai.automatic_answers);
    }

    #[test]
    fn the_child_can_admit_only_an_exact_first_party_grok_model() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.microphone_enabled = true;
        settings.grok_build_answer = Some(GrokBuildAnswerSettings {
            model: GrokBuildAnswerSettings::FIRST_PARTY_MODELS[0].into(),
        });
        assert!(eligible(&settings));
        settings.grok_build_answer.as_mut().unwrap().model = "auto".into();
        assert!(!eligible(&settings));
    }

    #[test]
    fn a_selected_plan_cannot_open_an_answer_route_without_the_relay() {
        let mut settings = DesktopSettings::default();
        settings.preferences.audio.microphone_enabled = true;
        settings.chatgpt_answer = Some(freely_storage::ChatGptPlanAnswerSettings {
            account_id: Uuid::new_v4(),
            model_slug: "fixture-plan-model".into(),
        });
        assert!(eligible(&settings));
        assert!(matches!(
            prepare_answers(&mut settings),
            Err(PreparationFailure::AnswerConnection)
        ));
        let mut speech_only = settings.for_meeting(true);
        assert!(speech_only.chatgpt_answer.is_none());
        assert!(!prepare_answers(&mut speech_only).unwrap().has_answers());
    }

    #[test]
    fn transcription_only_drops_saved_answers_but_keeps_the_exact_speech_grant() {
        use crate::windows_app::speech_setup::SpeechConsent;
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

        let mut saved = DesktopSettings::default();
        saved.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "fixture-model".into(),
        ));
        saved.approve_automatic_answers(true).unwrap();
        let cloud = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        );
        saved.cloud_speech = Some(cloud.clone());
        let revision = [7; 32];
        let consent = SpeechConsent {
            settings: cloud,
            audio: saved.preferences.audio.clone(),
        };
        let approved = SpeechStart::approve(&consent, &revision).unwrap();
        let mut meeting = saved.clone().for_meeting(true);
        assert!(meeting.api_answer.is_none());
        assert!(!meeting.preferences.ai.automatic_answers);
        assert!(!meeting.preferences.ai.local_speech_triggers_answers);
        assert!(!prepare_answers(&mut meeting).unwrap().has_answers());
        assert!(SpeechStart::Local.validate(&meeting, &revision).is_err());
        assert!(approved.validate(&meeting, &revision).is_ok());
        assert!(approved.validate(&meeting, &[8; 32]).is_err());

        let next = saved.clone().for_meeting(false);
        assert_eq!(next, saved);
        assert!(next.preferences.ai.automatic_answers);
        assert!(next.api_answer.is_some());
    }
}
