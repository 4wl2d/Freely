//! Resolve a meeting's disclosure without opening a vault, socket or audio input.
//! Both clients keep these facts alongside the settings that the user reviews.

use super::{
    chunked_speech_details, google_recognizer_resource, recognition_language, validate_settings,
    ChunkedSpeechDetails,
};
use freely_cloud_stt::{google_speech, yandex_speechkit};
use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
use freely_stt::CloudSpeechError;

pub struct SpeechDisclosure {
    /// None means that the provider chooses the language.
    pub language: Option<String>,
    delivery: Delivery,
}

enum Delivery {
    Stream { regional_endpoint: Option<String> },
    Chunks(Box<ChunkedSpeechDetails>),
}

impl SpeechDisclosure {
    pub fn for_meeting(
        settings: &CloudSpeechSettings,
        speech_language: &str,
    ) -> Result<Self, CloudSpeechError> {
        let delivery = if settings.provider.is_chunked() {
            Delivery::Chunks(Box::new(chunked_speech_details(settings)?))
        } else {
            validate_settings(settings)?;
            let regional_endpoint =
                if CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&settings.provider) {
                    Some(
                        streaming_regional_endpoint(
                            settings.region,
                            settings.google_project.as_deref(),
                        )
                        .ok_or(CloudSpeechError::Configuration)?,
                    )
                } else {
                    None
                };
            Delivery::Stream { regional_endpoint }
        };
        Ok(Self {
            language: recognition_language(settings, speech_language),
            delivery,
        })
    }

    /// File uploads and regional gRPC routes display the full destination.
    /// Other streaming services are identified by their provider and region.
    pub fn endpoint(&self) -> Option<&str> {
        match &self.delivery {
            Delivery::Stream { regional_endpoint } => regional_endpoint.as_deref(),
            Delivery::Chunks(details) => Some(&details.recipient.endpoint),
        }
    }

    pub fn chunks(&self) -> Option<&ChunkedSpeechDetails> {
        match &self.delivery {
            Delivery::Stream { .. } => None,
            Delivery::Chunks(details) => Some(details),
        }
    }
}

/// Settings and the final consent dialog must disclose the same project and
/// region the recognizer will actually use. Incomplete drafts have no address.
pub fn streaming_regional_endpoint(
    region: CloudSpeechRegion,
    project: Option<&str>,
) -> Option<String> {
    match region {
        CloudSpeechRegion::GoogleCloudSpeech(location) => {
            let project = project.filter(|value| google_speech::valid_project(value))?;
            let region = location
                .code()
                .parse::<google_speech::GoogleSpeechRegion>()
                .ok()?;
            let resource = google_recognizer_resource(project, region.as_str());
            Some(format!("{}/v2/{resource}", region.endpoint()))
        }
        CloudSpeechRegion::YandexSpeechKit(region) => {
            let region = yandex_speechkit::YandexSpeechKitRegion::from_id(region.code())?;
            Some(region.endpoint().into())
        }
        _ => None,
    }
}
