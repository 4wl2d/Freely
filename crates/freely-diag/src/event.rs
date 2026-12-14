use crate::{ClassifiedFailure, DiagnosticName};
use chrono::{DateTime, Utc};
use freely_core::{AudioSource, DiscontinuityCause};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticLevel {
    Debug,
    Info,
    Warning,
    Error,
}

impl DiagnosticLevel {
    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Debug => 0,
            Self::Info => 1,
            Self::Warning => 2,
            Self::Error => 3,
        }
    }
}

/// No arbitrary string constructor. Pass a static state name, typed value
/// or classified failure instead of app content and user-facing error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticValue(String);

impl DiagnosticValue {
    pub fn state(value: &'static str) -> Self {
        Self(value.to_string())
    }

    pub fn int(value: impl TryInto<i128>) -> Self {
        match value.try_into() {
            Ok(value) => Self(value.to_string()),
            Err(_) => Self("unavailable".to_string()),
        }
    }

    pub fn number(value: f64) -> Self {
        if value.is_finite() {
            Self(value.to_string())
        } else {
            Self("unavailable".to_string())
        }
    }

    pub fn flag(value: bool) -> Self {
        Self(value.to_string())
    }

    pub fn id(value: Uuid) -> Self {
        Self(format!("{value:X}"))
    }

    pub fn gap_cause(value: DiscontinuityCause) -> Self {
        Self(value.raw_value().to_string())
    }

    pub fn source(value: AudioSource) -> Self {
        Self(value.raw_value().to_string())
    }

    pub fn failure(value: ClassifiedFailure) -> Self {
        Self(value.code_string())
    }

    pub(crate) fn into_string(self) -> String {
        self.0
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticScope {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<AudioSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticEvent {
    pub id: u64,
    pub date: DateTime<Utc>,
    pub uptime: f64,
    pub level: DiagnosticLevel,
    pub name: DiagnosticName,
    pub scope: DiagnosticScope,
    pub fields: BTreeMap<String, String>,
}

impl DiagnosticEvent {
    pub fn details(&self) -> String {
        self.fields
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("  ")
    }

    pub fn searchable_text(&self) -> String {
        format!(
            "{} {} {} {} {}",
            self.name.raw_value(),
            self.details(),
            self.scope
                .session
                .map(|u| u.to_string())
                .unwrap_or_default(),
            self.scope
                .request
                .map(|u| u.to_string())
                .unwrap_or_default(),
            self.scope.source.map(|s| s.raw_value()).unwrap_or_default(),
        )
    }

    pub fn matches(&self, search: &str, minimum_level: DiagnosticLevel, category: &str) -> bool {
        self.level.rank() >= minimum_level.rank()
            && (category.is_empty() || self.name.category() == category)
            && (search.is_empty()
                || self
                    .searchable_text()
                    .to_lowercase()
                    .contains(&search.to_lowercase()))
    }
}
