//! Shared in-memory preferences. The older Swift document uses this type's
//! versioned decoder. Desktop v1 supplies its own schema and speech policy.

mod panel;
mod profile;
pub use panel::{OverlayPreferences, PanelGeometry, PanelPreferences};
pub use profile::{MeetingContextPreset, ProfileContextSelection, UserProfile};

use crate::shortcuts::{HotkeyAction, ShortcutBinding};
use freely_core::AnswerStyle;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use thiserror::Error;
use uuid::Uuid;

pub const CURRENT_SCHEMA_VERSION: u32 = 3;
pub const MAXIMUM_CUSTOM_PROFILES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectionMethod {
    #[serde(rename = "Grok subscription")]
    Subscription,
    #[serde(rename = "API key")]
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum XaiReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
}

impl XaiReasoningEffort {
    pub const fn raw_value(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPreferences {
    pub schema_version: u32,
    pub ai: AiPreferences,
    pub audio: AudioPreferences,
    pub overlay: OverlayPreferences,
    pub panel: PanelPreferences,
    pub shortcuts: Vec<ShortcutBinding>,
    pub profiles: Vec<UserProfile>,
    #[serde(rename = "selectedProfileID", skip_serializing_if = "Option::is_none")]
    pub selected_profile_id: Option<Uuid>,
    pub onboarding_completed: bool,
    pub connection_method: ConnectionMethod,
    #[serde(rename = "subscriptionClientID")]
    pub subscription_client_id: String,
    pub grok_build_connected: bool,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            ai: AiPreferences::default(),
            audio: AudioPreferences::default(),
            overlay: OverlayPreferences::default(),
            panel: PanelPreferences::default(),
            shortcuts: ShortcutBinding::defaults(),
            profiles: Vec::new(),
            selected_profile_id: None,
            onboarding_completed: false,
            connection_method: ConnectionMethod::Subscription,
            subscription_client_id: String::new(),
            grok_build_connected: false,
        }
    }
}

impl<'de> Deserialize<'de> for AppPreferences {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            schema_version: u32,
            ai: AiPreferences,
            audio: AudioPreferences,
            overlay: OverlayPreferences,
            panel: Option<PanelPreferences>,
            shortcuts: Vec<ShortcutBinding>,
            profiles: Vec<UserProfile>,
            #[serde(default, rename = "selectedProfileID")]
            selected_profile_id: Option<Uuid>,
            onboarding_completed: bool,
            connection_method: Option<ConnectionMethod>,
            #[serde(rename = "subscriptionClientID")]
            subscription_client_id: Option<String>,
            grok_build_connected: Option<bool>,
        }

        let mut raw = Raw::deserialize(deserializer)?;
        if !(1..=CURRENT_SCHEMA_VERSION).contains(&raw.schema_version) {
            return Err(serde::de::Error::custom(format!(
                "unsupported schemaVersion {}",
                raw.schema_version
            )));
        }
        if raw.schema_version < 3 {
            for binding in ShortcutBinding::defaults() {
                if !raw.shortcuts.iter().any(|b| b.action == binding.action) {
                    raw.shortcuts.push(binding);
                }
            }
        }
        Ok(Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            ai: raw.ai,
            audio: raw.audio,
            overlay: raw.overlay,
            panel: raw.panel.unwrap_or_default(),
            shortcuts: raw.shortcuts,
            profiles: raw.profiles,
            selected_profile_id: raw.selected_profile_id,
            onboarding_completed: raw.onboarding_completed,
            connection_method: raw
                .connection_method
                .unwrap_or(ConnectionMethod::Subscription),
            subscription_client_id: raw.subscription_client_id.unwrap_or_default(),
            grok_build_connected: raw.grok_build_connected.unwrap_or_default(),
        })
    }
}

impl AppPreferences {
    /// Validate a legacy preferences.json document, including its English-only
    /// speech contract. Desktop settings use validate_fields and their own locale.
    pub fn validated(self) -> Result<Self, PreferencesError> {
        self.validate_legacy()?;
        Ok(self)
    }

    pub(crate) fn validate_legacy(&self) -> Result<(), PreferencesError> {
        self.validate_fields()?;
        if self.audio.speech_language != "en" {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(())
    }

    pub(crate) fn validate_fields(&self) -> Result<(), PreferencesError> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(PreferencesError::UnsupportedVersion(self.schema_version));
        }
        if self.subscription_client_id.len() > 256
            || !self
                .subscription_client_id
                .chars()
                .all(|c| c.is_ascii() && (c.is_ascii_alphanumeric() || "-._".contains(c)))
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        if !self.ai.is_valid()
            || !self.overlay.is_valid()
            || !self.audio.valid_devices()
            || !self.valid_profile_ids()
            || !self.panel.is_valid()
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let mut required: HashSet<_> = HotkeyAction::ALL.into_iter().collect();
        if self.shortcuts.len() != required.len()
            || !self
                .shortcuts
                .iter()
                .all(|binding| required.remove(&binding.action))
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        // Retain duplicate chords so they can be corrected in Settings. Each
        // action must still be present once, with a valid or disabled chord.
        if !self
            .shortcuts
            .iter()
            .all(|b| b.chord.is_none_or(|c| c.is_valid()))
        {
            return Err(PreferencesError::InvalidShortcut);
        }

        for profile in &self.profiles {
            profile.validate()?;
        }

        if self.selected_profile_id.is_some() && self.selected_profile().is_none() {
            return Err(PreferencesError::MissingSelectedProfile);
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiPreferences {
    pub model: String,
    pub reasoning_effort: XaiReasoningEffort,
    pub answer_language: String,
    pub answer_style: AnswerStyle,
    pub normal_output_tokens: usize,
    pub detailed_output_tokens: usize,
    pub model_context_limit: usize,
    pub requests_per_minute: usize,
    pub automatic_answers: bool,
    pub local_speech_triggers_answers: bool,
    pub experimental_speculation: bool,
}

impl AiPreferences {
    fn is_valid(&self) -> bool {
        !self.model.trim().is_empty()
            && self.model.len() <= 128
            && !self.answer_language.trim().is_empty()
            && self.answer_language.len() <= 64
            && (1..=120).contains(&self.requests_per_minute)
            && (1..=32_768).contains(&self.normal_output_tokens)
            && (1..=self.max_output_tokens()).contains(&self.detailed_output_tokens)
            && self.model_context_limit <= 2_000_000
    }

    /// Leave room for input in the configured context. Older documents may
    /// have a larger normal output setting, so apply this cap on use too.
    pub fn max_output_tokens(&self) -> usize {
        self.model_context_limit.saturating_sub(1_024).min(32_768)
    }

    /// Legacy normal limits could exceed the context budget. Preserve the
    /// stored choice, but use the validated detailed allowance for that case.
    pub fn effective_normal_output_tokens(&self) -> usize {
        let maximum = self.max_output_tokens();
        if self.normal_output_tokens > maximum {
            self.detailed_output_tokens.min(maximum)
        } else {
            self.normal_output_tokens
        }
    }
}

impl Default for AiPreferences {
    fn default() -> Self {
        Self {
            model: "grok-4.6".to_string(),
            reasoning_effort: XaiReasoningEffort::Low,
            answer_language: "English".to_string(),
            answer_style: AnswerStyle::Concise,
            normal_output_tokens: 4_096,
            detailed_output_tokens: 8_192,
            model_context_limit: 500_000,
            requests_per_minute: 12,
            automatic_answers: true,
            local_speech_triggers_answers: false,
            experimental_speculation: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SystemAudioScope {
    Application,
    AllSystemAudio,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPreferences {
    pub microphone_enabled: bool,
    #[serde(
        default,
        rename = "microphoneDeviceUID",
        skip_serializing_if = "Option::is_none"
    )]
    pub microphone_device_uid: Option<String>,
    pub system_audio_enabled: bool,
    pub system_scope: SystemAudioScope,
    #[serde(
        default,
        rename = "applicationBundleID",
        skip_serializing_if = "Option::is_none"
    )]
    pub application_bundle_id: Option<String>,
    pub speech_language: String,
}

impl Default for AudioPreferences {
    fn default() -> Self {
        Self {
            microphone_enabled: true,
            microphone_device_uid: None,
            system_audio_enabled: true,
            system_scope: SystemAudioScope::Application,
            application_bundle_id: None,
            speech_language: "en".to_string(),
        }
    }
}

impl AudioPreferences {
    fn valid_devices(&self) -> bool {
        self.microphone_device_uid
            .as_ref()
            .is_none_or(|uid| uid.len() <= 512)
            && self
                .application_bundle_id
                .as_ref()
                .is_none_or(|id| id.len() <= 512)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PreferencesError {
    #[error("Settings use unsupported format version {0}. Use a compatible application version or explicitly clear local settings.")]
    UnsupportedVersion(u32),
    #[error(
        "Settings contain an unsupported value. Review AI, audio and overlay limits before saving."
    )]
    InvalidConfiguration,
    #[error("Confirm audio sharing for the current speech connection and selected sources.")]
    CloudSpeechConsentRequired,
    #[error("The AI connection changed. Hide and reopen Freely to review it or choose transcription only.")]
    AnswerSelectionChanged,
    #[error("Use a valid key with Command or Control for each enabled shortcut.")]
    InvalidShortcut,
    #[error(
        "The selected profile is unavailable. Explicitly select another profile or select None."
    )]
    MissingSelectedProfile,
    #[error("The profile exceeds a field limit. Shorten it or import a text file no larger than 128 KiB.")]
    ProfileTooLarge,
    #[error("The settings file is unreadable or corrupted. It has been preserved. Clear local settings explicitly to restore defaults.")]
    CorruptConfiguration,
    #[error(
        "Local settings could not be read or saved. Check storage access and available disk space."
    )]
    StorageUnavailable,
    #[error("Freely Desktop settings already have an active writer.")]
    SettingsInUse,
    #[error("Import a text or Markdown file no larger than 128 KiB.")]
    ImportTooLarge,
    #[error("Choose a local .txt, .md or .markdown file. PDF and scanned document import are not supported.")]
    UnsupportedImport,
    #[error("The selected file is not valid UTF-8 text. Export it as UTF-8 and try again.")]
    InvalidTextEncoding,
    #[error("The selected file has no readable text.")]
    EmptyImport,
}
