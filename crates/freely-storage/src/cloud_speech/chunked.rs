use serde::{Deserialize, Serialize};
use url::{Host, Url};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompatibleSpeechAuthentication {
    ApiKey,
    NoAuth,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatibleSpeechEndpoint {
    url: String,
    pub authentication: CompatibleSpeechAuthentication,
}

impl CompatibleSpeechEndpoint {
    /// Applies the same endpoint contract as the file transcription transport.
    /// Accepts a complete URL, including the transcription path.
    pub fn new(endpoint: &str, authentication: CompatibleSpeechAuthentication) -> Option<Self> {
        let url = parse_endpoint(endpoint)?.to_string();
        (url.len() <= 2048).then_some(Self {
            url,
            authentication,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn valid(&self) -> bool {
        parse_endpoint(&self.url).is_some_and(|url| url.as_str() == self.url)
    }
}

fn parse_endpoint(endpoint: &str) -> Option<Url> {
    if endpoint.len() > 2048
        || endpoint.trim() != endpoint
        || endpoint.contains(['@', '\\'])
        || endpoint.chars().any(char::is_control)
    {
        return None;
    }
    let mut url = Url::parse(endpoint).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with("/audio/transcriptions")
    {
        return None;
    }
    match (url.scheme(), url.host()?) {
        ("https", _) => {}
        ("http", Host::Ipv4(ip)) if ip.is_loopback() => {}
        ("http", Host::Ipv6(ip)) if ip.is_loopback() => {}
        ("http", Host::Domain("localhost")) => url.set_host(Some("127.0.0.1")).ok()?,
        _ => return None,
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
    use serde_json::json;

    #[test]
    fn compatible_route_keeps_the_exact_model_and_only_canonical_connection_metadata() {
        let endpoint = CompatibleSpeechEndpoint::new(
            "http://localhost:8181/Project/audio/transcriptions",
            CompatibleSpeechAuthentication::NoAuth,
        )
        .unwrap();
        let mut settings =
            CloudSpeechSettings::new_openai_compatible(endpoint, "Vendor/fine-tuned:Model".into());
        let value = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            value,
            json!({
                "provider": "openAiCompatibleTranscription",
                "region": "customEndpoint",
                "credentialId": settings.credential_id,
                "model": "Vendor/fine-tuned:Model",
                "compatibleEndpoint": {
                    "url": "http://127.0.0.1:8181/Project/audio/transcriptions",
                    "authentication": "noAuth",
                }
            }),
        );
        let restored: CloudSpeechSettings = serde_json::from_value(value).unwrap();
        assert_eq!(settings, restored);
        assert!(restored.valid());
        assert!(!restored.requires_credential());

        settings.model.push(' ');
        assert!(!settings.valid());
        settings.model.pop();
        settings.region = CloudSpeechRegion::Global;
        assert!(!settings.valid());
        settings.provider = CloudSpeechProvider::GroqWhisper;
        assert!(settings.requires_credential());
        assert!(!settings.valid());
        settings.compatible_endpoint = None;
        assert!(settings.valid());
    }

    #[test]
    fn rejects_urls_with_inline_secrets_unsafe_cleartext_or_a_different_operation() {
        for address in [
            "https://user:password@example.invalid/v1/audio/transcriptions",
            "https://example.invalid/v1/audio/transcriptions?token=fixture",
            "https://example.invalid/v1/audio/transcriptions#fragment",
            "http://192.0.2.10:8181/v1/audio/transcriptions",
            "https://example.invalid/v1/models",
        ] {
            assert!(
                CompatibleSpeechEndpoint::new(address, CompatibleSpeechAuthentication::ApiKey)
                    .is_none()
            );
        }
    }
}
