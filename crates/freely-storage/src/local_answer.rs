use serde::{Deserialize, Serialize};
use url::{Host, Url};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalAnswerProfile {
    Ollama,
    LmStudio,
    LlamaServer,
}

impl LocalAnswerProfile {
    pub const fn default_endpoint(self) -> &'static str {
        match self {
            Self::Ollama => "http://127.0.0.1:11434",
            Self::LmStudio => "http://127.0.0.1:1234",
            Self::LlamaServer => "http://127.0.0.1:9931",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalAnswerSettings {
    pub profile: LocalAnswerProfile,
    pub endpoint: String,
    pub model: String,
}

impl LocalAnswerSettings {
    pub(crate) fn valid(&self) -> bool {
        crate::valid_model_id(&self.model)
            && self.endpoint.len() <= 1_024
            && !self.endpoint.chars().any(char::is_control)
            && local_answer_origin(&self.endpoint).is_some()
    }
}

/// Parse a loopback HTTP endpoint without URL credentials or variable request paths.
pub fn local_answer_origin(endpoint: &str) -> Option<Url> {
    let mut origin = Url::parse(endpoint).ok()?;
    if origin.scheme() != "http"
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.query().is_some()
        || origin.fragment().is_some()
        || !matches!(origin.path(), "/" | "/v1" | "/v1/")
        || endpoint.contains(['@', '\\'])
    {
        return None;
    }
    match origin.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() => {}
        Some(Host::Ipv6(ip)) if ip.is_loopback() => {}
        Some(Host::Domain("localhost")) => origin.set_host(Some("127.0.0.1")).ok()?,
        _ => return None,
    }
    origin.set_path("/");
    Some(origin)
}
