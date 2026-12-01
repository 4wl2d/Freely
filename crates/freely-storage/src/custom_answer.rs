use crate::{valid_local_model_id, PreferencesError};
use serde::{Deserialize, Serialize};
use url::{Host, Url};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    from = "StoredCustomAnswerAuth"
)]
pub enum CustomAnswerAuth {
    None,
    ApiKey {
        #[serde(rename = "credentialId")]
        credential_id: Uuid,
    },
}

// An empty struct variant makes Serde validate every field even for no-auth.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum StoredCustomAnswerAuth {
    None {},
    ApiKey {
        #[serde(rename = "credentialId")]
        credential_id: Uuid,
    },
}

impl From<StoredCustomAnswerAuth> for CustomAnswerAuth {
    fn from(value: StoredCustomAnswerAuth) -> Self {
        match value {
            StoredCustomAnswerAuth::None {} => Self::None,
            StoredCustomAnswerAuth::ApiKey { credential_id } => Self::ApiKey { credential_id },
        }
    }
}

impl CustomAnswerAuth {
    pub fn new_api_key() -> Self {
        Self::ApiKey {
            credential_id: Uuid::new_v4(),
        }
    }

    pub fn credential_id(&self) -> Option<Uuid> {
        match self {
            Self::None => None,
            Self::ApiKey { credential_id } => Some(*credential_id),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomAnswerEndpoint {
    pub base_url: String,
    pub auth: CustomAnswerAuth,
}

impl CustomAnswerEndpoint {
    pub fn new(base_url: &str, auth: CustomAnswerAuth) -> Result<Self, PreferencesError> {
        if auth.credential_id().is_some_and(|id| id.is_nil()) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let url = compatible_answer_base(base_url).ok_or(PreferencesError::InvalidConfiguration)?;
        Ok(Self {
            base_url: url.into(),
            auth,
        })
    }

    /// Recheck the exact canonical representation at each trust boundary.
    pub fn parsed_base(&self) -> Option<Url> {
        if self.auth.credential_id().is_some_and(|id| id.is_nil()) {
            return None;
        }
        compatible_answer_base(&self.base_url).filter(|base| base.as_str() == self.base_url)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomAnswerSettings {
    pub endpoint: CustomAnswerEndpoint,
    pub model: String,
}

impl CustomAnswerSettings {
    pub fn new(endpoint: CustomAnswerEndpoint, model: String) -> Result<Self, PreferencesError> {
        let settings = Self { endpoint, model };
        if settings.valid() {
            Ok(settings)
        } else {
            Err(PreferencesError::InvalidConfiguration)
        }
    }

    pub fn valid(&self) -> bool {
        self.endpoint.parsed_base().is_some()
            && !self.model.trim().is_empty()
            && valid_local_model_id(&self.model)
    }
}

fn compatible_answer_base(value: &str) -> Option<Url> {
    let (_, rest) = value.split_once("://")?;
    let authority = rest.split('/').next()?;
    if value.len() > 1_024
        || authority.is_empty()
        || authority.contains('@')
        || value.contains(['\\', '?', '#'])
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let mut base = Url::parse(value).ok()?;
    match (base.scheme(), base.host()?) {
        ("https", _) => {}
        ("http", Host::Ipv4(ip)) if ip.is_loopback() => {}
        ("http", Host::Ipv6(ip)) if ip.is_loopback() => {}
        ("http", Host::Domain("localhost")) => base.set_host(Some("127.0.0.1")).ok()?,
        _ => return None,
    }
    if !base.username().is_empty() || base.password().is_some() {
        return None;
    }
    if !base.path().ends_with('/') {
        base = Url::parse(&format!("{base}/")).ok()?;
    }
    (base.as_str().len() <= 1_024).then_some(base)
}
