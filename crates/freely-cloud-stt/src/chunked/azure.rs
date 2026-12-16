use super::{
    provider_bounds, request_error, status_error, ChunkedSpeechProfile, ChunkedSpeechRecognizer,
    SegmentTime, MAX_TRANSCRIPT_BYTES,
};
use freely_stt::CloudSpeechError;
use reqwest::{
    header::{HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE},
    multipart::{Form, Part},
};
use serde::Deserialize;
use url::Url;

const API_VERSION: &str = "2025-10-15";
const TRANSCRIPTION_PATH: &str = "/speechtotext/transcriptions:transcribe";
const TOKEN_PATH: &str = "/sts/v1.0/issueToken";
pub(super) const RESOURCE_KEY_HEADER: HeaderName =
    HeaderName::from_static("ocp-apim-subscription-key");

/// Freely's profile ID for the Azure-managed base model on this API version.
/// The Fast Transcription API doesn't accept or return the underlying model ID.
pub const AZURE_FAST_TRANSCRIPTION_PROFILE_ID: &str = "azure-fast-transcription-2025-10-15";

/// Public Azure regions that offer Fast Transcription, checked 2026-12-01.
/// <https://learn.microsoft.com/azure/ai-services/speech-service/regions#speech-to-text>
pub const AZURE_FAST_TRANSCRIPTION_REGIONS: &[&str] = &[
    "australiaeast",
    "brazilsouth",
    "canadacentral",
    "centralindia",
    "eastus",
    "eastus2",
    "francecentral",
    "germanywestcentral",
    "italynorth",
    "japaneast",
    "japanwest",
    "koreacentral",
    "northcentralus",
    "northeurope",
    "southcentralus",
    "southeastasia",
    "swedencentral",
    "uksouth",
    "westeurope",
    "westus",
    "westus2",
    "westus3",
];

/// The exact HTTPS audio recipient for a supported public Azure region.
pub fn azure_fast_endpoint(region: &str) -> Result<Url, CloudSpeechError> {
    if !AZURE_FAST_TRANSCRIPTION_REGIONS.contains(&region) {
        return Err(CloudSpeechError::Configuration);
    }
    let mut endpoint = Url::parse(&format!(
        "https://{region}.api.cognitive.microsoft.com{TRANSCRIPTION_PATH}"
    ))
    .map_err(|_| CloudSpeechError::Configuration)?;
    endpoint
        .query_pairs_mut()
        .append_pair("api-version", API_VERSION);
    Ok(endpoint)
}

impl ChunkedSpeechRecognizer {
    /// Uses the exact selected public Azure region and one explicit speech
    /// locale. Sends completed audio windows and receives final results.
    pub fn azure_fast(
        region: &str,
        locale: String,
        api_key: &str,
    ) -> Result<Self, CloudSpeechError> {
        Self::new(
            ChunkedSpeechProfile::AzureFast,
            azure_fast_endpoint(region)?,
            AZURE_FAST_TRANSCRIPTION_PROFILE_ID.to_owned(),
            Some(locale),
            Some(api_key),
        )
    }

    /// Checks the key against Azure's regional token endpoint without sending
    /// audio. A successful check confirms the key/region pair. Transcription
    /// capability and the chosen locale remain subject to a separate test.
    pub async fn verify_azure_fast_credentials(&self) -> Result<(), CloudSpeechError> {
        if self.profile != ChunkedSpeechProfile::AzureFast {
            return Err(CloudSpeechError::Configuration);
        }
        let mut endpoint = self.request_endpoint().clone();
        endpoint.set_path(TOKEN_PATH);
        endpoint.set_query(None);
        let request = self
            .client
            .post(endpoint)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(CONTENT_LENGTH, "0");
        let response = self
            .authenticate(request)
            .send()
            .await
            .map_err(request_error)?;
        if response.status().as_u16() != 200 {
            return Err(status_error(response.status().as_u16()));
        }
        // Reject empty responses, JSON errors and HTML sign-in pages.
        // Do not retain or log the disposable credential from this probe.
        let token = zeroize::Zeroizing::new(
            crate::http::bounded_response(response, 16 * 1024, request_error).await?,
        );
        if !crate::http::valid_bearer_token(token.trim_ascii()) {
            return Err(CloudSpeechError::Protocol);
        }
        Ok(())
    }
}

pub(super) fn resource_key(key: &str) -> Result<HeaderValue, CloudSpeechError> {
    if key.len() > 256 {
        return Err(CloudSpeechError::Authentication);
    }
    crate::http::api_key_header("", key)
}

pub(super) fn valid_locale(locale: &str) -> bool {
    let Some((language, qualifiers)) = locale.split_once('-') else {
        return false;
    };
    (2..=3).contains(&language.len())
        && language.bytes().all(|byte| byte.is_ascii_lowercase())
        && locale.len() <= 32
        && qualifiers.split('-').all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

pub(super) fn multipart(audio: Part, locale: &str) -> Form {
    let definition = serde_json::json!({"locales": [locale], "profanityFilterMode": "None"});
    Form::new()
        .part("audio", audio)
        .text("definition", definition.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transcription {
    combined_phrases: Vec<CombinedPhrase>,
    phrases: Vec<PhraseTime>,
}

#[derive(Deserialize)]
struct CombinedPhrase {
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PhraseTime {
    offset_milliseconds: u64,
    duration_milliseconds: u64,
}

pub(super) fn decode(
    body: &[u8],
    duration: f64,
) -> Result<Option<(String, f64, f64)>, CloudSpeechError> {
    let result: Transcription =
        serde_json::from_slice(body).map_err(|_| CloudSpeechError::Protocol)?;
    // Mono uploads yield a single combined transcript.
    let text = match &result.combined_phrases[..] {
        [phrase] => phrase.text.trim(),
        [] => "",
        _ => return Err(CloudSpeechError::Protocol),
    };
    if text.is_empty() && result.phrases.is_empty() {
        return Ok(None);
    }
    if text.is_empty() || text.len() > MAX_TRANSCRIPT_BYTES {
        return Err(CloudSpeechError::Protocol);
    }
    let times = result.phrases.into_iter().map(|phrase| {
        let start = phrase.offset_milliseconds as f64 / 1000.0;
        SegmentTime {
            start,
            end: start + phrase.duration_milliseconds as f64 / 1000.0,
        }
    });
    let (start, end) = provider_bounds(times, duration)?;
    Ok(Some((text.to_owned(), start, end)))
}
