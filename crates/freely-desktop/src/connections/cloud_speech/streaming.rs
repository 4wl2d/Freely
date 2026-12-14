//! Configure a streaming recognizer once. A settings probe uses the same
//! adapter as the live route and never supplies a meeting audio source.

use super::{
    credentials::AwsIamCredentialDocument, google_recognizer_resource, recognition_language,
};
use freely_app::{CloudSpeechRecipient, CloudSpeechRoute};
use freely_cloud_stt::{
    assemblyai, aws_transcribe, deepgram, elevenlabs, google_speech, openai_realtime, voxtral,
    yandex_speechkit,
};
use freely_storage::{
    CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings, AWS_TRANSCRIBE_STANDARD_MODEL,
};
use freely_stt::CloudSpeechError;
use std::sync::Arc;

pub(super) enum Recognizer {
    Deepgram(deepgram::DeepgramRecognizer),
    OpenAi(openai_realtime::OpenAiRealtimeRecognizer),
    AssemblyAi(assemblyai::AssemblyAiRecognizer),
    ElevenLabs(elevenlabs::ElevenLabsRecognizer),
    Voxtral(voxtral::VoxtralRecognizer),
    AwsTranscribe(aws_transcribe::AwsTranscribeRecognizer),
    GoogleCloudSpeech(google_speech::GoogleSpeechRecognizer),
    YandexSpeechKit(yandex_speechkit::YandexSpeechKitRecognizer),
}

pub(super) fn open_route(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    key: &str,
) -> Result<CloudSpeechRoute, CloudSpeechError> {
    let recognizer = configure(settings, speech_language, key)?;
    let recipient = |endpoint: &str| CloudSpeechRecipient {
        provider: settings.provider.label().into(),
        region: settings.region.label().into(),
        endpoint: endpoint.into(),
        model_id: settings.model.clone(),
    };
    Ok(match recognizer {
        Recognizer::Deepgram(recognizer) => CloudSpeechRoute::new(
            recipient(recognizer.region().endpoint()),
            Arc::new(recognizer),
        ),
        Recognizer::OpenAi(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::AssemblyAi(recognizer) => CloudSpeechRoute::new(
            recipient(recognizer.region().endpoint()),
            Arc::new(recognizer),
        ),
        Recognizer::ElevenLabs(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::Voxtral(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::AwsTranscribe(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
        Recognizer::GoogleCloudSpeech(recognizer) => {
            // The gRPC host is shared by projects. The recognizer resource pins
            // the disclosed destination to the exact quota and billing project.
            let resource =
                google_recognizer_resource(recognizer.project(), recognizer.region().as_str());
            let endpoint = format!("{}/v2/{resource}", recognizer.endpoint());
            CloudSpeechRoute::new(recipient(&endpoint), Arc::new(recognizer))
        }
        Recognizer::YandexSpeechKit(recognizer) => {
            CloudSpeechRoute::new(recipient(recognizer.endpoint()), Arc::new(recognizer))
        }
    })
}

pub(super) async fn verify(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    credential: &str,
) -> Result<(), CloudSpeechError> {
    match configure(settings, speech_language, credential)? {
        Recognizer::Deepgram(recognizer) => recognizer.verify_connection().await,
        Recognizer::OpenAi(recognizer) => recognizer.verify_connection().await,
        Recognizer::AssemblyAi(recognizer) => recognizer.verify_connection().await,
        Recognizer::ElevenLabs(recognizer) => recognizer.verify_connection().await,
        Recognizer::Voxtral(recognizer) => recognizer.verify_connection().await,
        Recognizer::AwsTranscribe(recognizer) => recognizer.verify_connection().await,
        Recognizer::GoogleCloudSpeech(recognizer) => recognizer.verify_connection().await,
        Recognizer::YandexSpeechKit(recognizer) => recognizer.verify_connection().await,
    }
}

pub(super) fn configure(
    settings: &CloudSpeechSettings,
    speech_language: &str,
    key: &str,
) -> Result<Recognizer, CloudSpeechError> {
    let language = recognition_language(settings, speech_language);
    match settings.provider {
        CloudSpeechProvider::Deepgram => {
            let region = match settings.region {
                CloudSpeechRegion::Global => deepgram::DeepgramRegion::Global,
                CloudSpeechRegion::EuropeanUnion => deepgram::DeepgramRegion::EuropeanUnion,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let recognizer = deepgram::DeepgramRecognizer::new(
                region,
                settings.model.clone(),
                language.ok_or(CloudSpeechError::Configuration)?,
                key,
            )?;
            Ok(Recognizer::Deepgram(recognizer))
        }
        CloudSpeechProvider::OpenAiRealtime => {
            let recognizer = openai_realtime::OpenAiRealtimeRecognizer::new(
                settings.model.clone(),
                language,
                key,
            )?;
            Ok(Recognizer::OpenAi(recognizer))
        }
        CloudSpeechProvider::AssemblyAi => {
            let region = match settings.region {
                CloudSpeechRegion::Global => assemblyai::AssemblyAiRegion::Global,
                CloudSpeechRegion::UnitedStates => assemblyai::AssemblyAiRegion::UnitedStates,
                CloudSpeechRegion::EuropeanUnion => assemblyai::AssemblyAiRegion::EuropeanUnion,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let recognizer = assemblyai::AssemblyAiRecognizer::new(
                region,
                settings.model.clone(),
                language.into_iter().collect(),
                key,
            )?;
            Ok(Recognizer::AssemblyAi(recognizer))
        }
        CloudSpeechProvider::ElevenLabs => {
            let region = match settings.region {
                CloudSpeechRegion::Global => elevenlabs::ElevenLabsRegion::Global,
                CloudSpeechRegion::UnitedStates => elevenlabs::ElevenLabsRegion::UnitedStates,
                CloudSpeechRegion::EuropeanUnion => elevenlabs::ElevenLabsRegion::EuropeanUnion,
                CloudSpeechRegion::India => elevenlabs::ElevenLabsRegion::India,
                CloudSpeechRegion::Singapore => elevenlabs::ElevenLabsRegion::Singapore,
                _ => return Err(CloudSpeechError::Configuration),
            };
            let recognizer = elevenlabs::ElevenLabsRecognizer::new(
                region,
                settings.model.clone(),
                language,
                key,
            )?;
            Ok(Recognizer::ElevenLabs(recognizer))
        }
        CloudSpeechProvider::MistralVoxtral => Ok(Recognizer::Voxtral(
            voxtral::VoxtralRecognizer::new(settings.model.clone(), language, key)?,
        )),
        CloudSpeechProvider::AwsTranscribe => {
            let CloudSpeechRegion::AwsTranscribe(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let language = language.as_deref().ok_or(CloudSpeechError::Configuration)?;
            let model = (settings.model != AWS_TRANSCRIBE_STANDARD_MODEL)
                .then_some(settings.model.as_str());
            let credentials = AwsIamCredentialDocument::parse(key)?.credentials()?;
            Ok(Recognizer::AwsTranscribe(
                aws_transcribe::AwsTranscribeRecognizer::new(
                    region.code(),
                    language,
                    model,
                    credentials,
                )?,
            ))
        }
        CloudSpeechProvider::GoogleCloudSpeech => {
            let CloudSpeechRegion::GoogleCloudSpeech(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let project = settings
                .google_project
                .as_deref()
                .ok_or(CloudSpeechError::Configuration)?;
            let locale = language.as_deref().ok_or(CloudSpeechError::Configuration)?;
            Ok(Recognizer::GoogleCloudSpeech(
                google_speech::GoogleSpeechRecognizer::new(
                    region.code().parse()?,
                    project,
                    &settings.model,
                    locale,
                    key,
                )?,
            ))
        }
        CloudSpeechProvider::YandexSpeechKit => {
            let CloudSpeechRegion::YandexSpeechKit(region) = settings.region else {
                return Err(CloudSpeechError::Configuration);
            };
            let region = yandex_speechkit::YandexSpeechKitRegion::from_id(region.code())
                .ok_or(CloudSpeechError::Configuration)?;
            let locale = language.as_deref().ok_or(CloudSpeechError::Configuration)?;
            Ok(Recognizer::YandexSpeechKit(
                yandex_speechkit::YandexSpeechKitRecognizer::new(
                    region,
                    &settings.model,
                    locale,
                    key,
                )?,
            ))
        }
        CloudSpeechProvider::AzureFast
        | CloudSpeechProvider::GroqWhisper
        | CloudSpeechProvider::OpenAiCompatibleTranscription => {
            Err(CloudSpeechError::Configuration)
        }
    }
}
