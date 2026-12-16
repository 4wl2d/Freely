//! Regional model discovery runs only for the explicit connection probe.

use super::{GoogleSpeechRecognizer, OPEN_TIMEOUT};
use crate::http;
use freely_stt::CloudSpeechError;
use serde::Deserialize;
use std::collections::HashMap;

const MAX_LOCATION_BYTES: usize = 1024 * 1024;

impl GoogleSpeechRecognizer {
    /// Verifies regional catalogue access and the exact language/model pair
    /// without sending audio. Streaming permissions and quota are checked by
    /// Google when the user opens an audio session.
    pub async fn verify_connection(&self) -> Result<(), CloudSpeechError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(OPEN_TIMEOUT)
            .build()
            .map_err(|_| CloudSpeechError::Configuration)?;
        let endpoint = self.endpoint();
        #[cfg(test)]
        let endpoint = self
            .endpoint_override
            .map_or_else(|| endpoint.to_owned(), crate::test_support::rpc::url);
        let response = client
            .get(format!("{endpoint}/v2/{}", self.location()))
            .bearer_auth(self.access_token.as_str())
            .header("x-goog-user-project", &self.project)
            .send()
            .await
            .map_err(classify_http_error)?;
        if !response.status().is_success() {
            return Err(http::status_error(response.status().as_u16()));
        }
        let metadata =
            http::bounded_response(response, MAX_LOCATION_BYTES, classify_http_error).await?;
        self.verify_location(&metadata)
    }

    pub(super) fn verify_location(&self, metadata: &[u8]) -> Result<(), CloudSpeechError> {
        let location: Location =
            serde_json::from_slice(metadata).map_err(|_| CloudSpeechError::Protocol)?;
        if location.location_id != self.region.as_str() {
            return Err(CloudSpeechError::Protocol);
        }
        let metadata = location.metadata.ok_or(CloudSpeechError::Protocol)?;
        if metadata.access_metadata.is_some_and(|access| {
            access.constraint_type == "RESOURCE_LOCATIONS_ORG_POLICY_CREATE_CONSTRAINT"
        }) {
            return Err(CloudSpeechError::Rejected);
        }
        let has_model = metadata.languages.is_some_and(|catalogue| {
            catalogue
                .models
                .get(self.language())
                .is_some_and(|language| language.model_features.contains_key(self.model()))
        });
        if !has_model {
            return Err(CloudSpeechError::Rejected);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    location_id: String,
    metadata: Option<LocationMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocationMetadata {
    access_metadata: Option<AccessMetadata>,
    languages: Option<LanguageCatalogue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessMetadata {
    #[serde(default)]
    constraint_type: String,
}

#[derive(Deserialize)]
struct LanguageCatalogue {
    #[serde(default)]
    models: HashMap<String, LanguageMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanguageMetadata {
    #[serde(default)]
    model_features: HashMap<String, serde::de::IgnoredAny>,
}

fn classify_http_error(error: reqwest::Error) -> CloudSpeechError {
    if error.is_timeout() {
        CloudSpeechError::TimedOut
    } else {
        CloudSpeechError::Unavailable
    }
}
