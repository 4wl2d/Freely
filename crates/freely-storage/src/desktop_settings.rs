//! Desktop v1 settings are independent of the older preferences.json schema.
//! Provider selection lives in routes. Store owns the file lock and publication.

mod api;
mod routes;
mod store;
pub use api::{ApiAnswerProvider, ApiAnswerSettings};
pub use store::{DesktopSettingsStore, DesktopSettingsWriter, WindowsPanelPosition};
pub(crate) use store::{
    SETTINGS_FILE, SETTINGS_STAGING_FILE, WINDOWS_EXPANDED_POSITION_FILE,
    WINDOWS_EXPANDED_POSITION_STAGING, WINDOWS_PANEL_POSITION_FILE, WINDOWS_PANEL_POSITION_STAGING,
};

use crate::chatgpt_plan::{ChatGptPlanAnswerSettings, ChatGptPlanMetadata};
use crate::cloud_speech::CloudSpeechSettings;
use crate::custom_answer::CustomAnswerSettings;
use crate::local_answer::LocalAnswerSettings;
use crate::preferences::{
    AiPreferences, AppPreferences, AudioPreferences, ConnectionMethod, OverlayPreferences,
    PanelPreferences, PreferencesError, UserProfile, CURRENT_SCHEMA_VERSION,
};
use crate::shortcuts::ShortcutBinding;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DESKTOP_SETTINGS_FORMAT: &str = "freely-desktop";
pub const DESKTOP_SETTINGS_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_TEXT_SIZE_PERCENT: u8 = 100;
pub const TEXT_SIZE_PERCENT_CHOICES: [u8; 5] = [DEFAULT_TEXT_SIZE_PERCENT, 125, 150, 175, 200];
pub const PANEL_OPACITY_PERCENT_CHOICES: [u8; 3] = [76, 85, 100];
pub const DEFAULT_PANEL_OPACITY: f64 = PANEL_OPACITY_PERCENT_CHOICES[0] as f64 / 100.;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InterfaceLanguage {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "ru")]
    Russian,
}

/// The local speech profile is separate from the selected cloud connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    from = "StoredLocalSpeechModel"
)]
pub enum DesktopLocalSpeechModel {
    #[default]
    Parakeet,
    Whisper {
        #[serde(rename = "modelId")]
        model_id: String,
    },
}

// Serde ignores extra fields on an internally tagged unit variant. Decode
// an empty struct instead so unsupported settings survive until explicit reset.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum StoredLocalSpeechModel {
    Parakeet {},
    Whisper {
        #[serde(rename = "modelId")]
        model_id: String,
    },
}

impl From<StoredLocalSpeechModel> for DesktopLocalSpeechModel {
    fn from(value: StoredLocalSpeechModel) -> Self {
        match value {
            StoredLocalSpeechModel::Parakeet {} => Self::Parakeet,
            StoredLocalSpeechModel::Whisper { model_id } => Self::Whisper { model_id },
        }
    }
}

impl DesktopLocalSpeechModel {
    fn is_parakeet(&self) -> bool {
        matches!(self, Self::Parakeet)
    }

    fn valid(&self) -> bool {
        match self {
            Self::Parakeet => true,
            Self::Whisper { model_id } => {
                model_id.strip_prefix("whisper-").is_some_and(|variant| {
                    !variant.is_empty()
                        && variant.len() <= 64
                        && variant.bytes().all(|byte| {
                            byte.is_ascii_lowercase()
                                || byte.is_ascii_digit()
                                || matches!(byte, b'-' | b'_')
                        })
                })
            }
        }
    }
}

/// The exact first-party model selected for the official Grok Build account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GrokBuildAnswerSettings {
    pub model: String,
}

impl GrokBuildAnswerSettings {
    /// The vendor documents these models as first-party. Auto can route to other
    /// billing pools, and third-party models can draw on separate prepaid credit.
    pub const FIRST_PARTY_MODELS: [&'static str; 4] =
        ["grok-4.7", "grok-4.6", "grok-4.5", "composer-2.5"];

    pub fn supports_model(model: &str) -> bool {
        Self::FIRST_PARTY_MODELS.contains(&model)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct DesktopAppearanceSettings {
    pub text_size_percent: u8,
}

impl Default for DesktopAppearanceSettings {
    fn default() -> Self {
        Self {
            text_size_percent: DEFAULT_TEXT_SIZE_PERCENT,
        }
    }
}

impl DesktopAppearanceSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A checkpoint exists only between the Windows welcome and final review.
/// Older configured Windows profiles can have `onboardingCompleted: false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowsSetup {
    Audio,
    Speech,
    Answers,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopSettings {
    format: String,
    schema_version: u32,
    pub interface_language: InterfaceLanguage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_setup: Option<WindowsSetup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_answer: Option<LocalAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_answer: Option<ApiAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_answer: Option<CustomAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatgpt: Option<ChatGptPlanMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatgpt_answer: Option<ChatGptPlanAnswerSettings>,
    #[serde(default, skip_serializing_if = "DesktopLocalSpeechModel::is_parakeet")]
    pub local_speech: DesktopLocalSpeechModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grok_build_answer: Option<GrokBuildAnswerSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_speech: Option<CloudSpeechSettings>,
    #[serde(default, skip_serializing_if = "DesktopAppearanceSettings::is_default")]
    pub appearance: DesktopAppearanceSettings,
    /// Scope the automatic-answer opt-in to the approved model, recipient,
    /// credential/account and microphone trigger permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    automatic_answer_approval: Option<[u8; 32]>,
    #[serde(with = "DesktopPreferencesV1")]
    pub preferences: AppPreferences,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        let mut preferences = AppPreferences::default();
        #[cfg(target_os = "macos")]
        ShortcutBinding::migrate_macos_toggle(&mut preferences.shortcuts);
        preferences.audio.system_audio_enabled = false;
        preferences.ai.automatic_answers = false;
        preferences.overlay.opacity = DEFAULT_PANEL_OPACITY;
        preferences.overlay.width = 520.0;
        preferences.overlay.height = 360.0;
        // New Desktop panels can be dragged before customizing the layout.
        preferences.panel.position_locked = false;
        Self {
            format: DESKTOP_SETTINGS_FORMAT.to_owned(),
            schema_version: DESKTOP_SETTINGS_SCHEMA_VERSION,
            interface_language: InterfaceLanguage::default(),
            windows_setup: None,
            local_answer: None,
            api_answer: None,
            custom_answer: None,
            chatgpt: None,
            chatgpt_answer: None,
            local_speech: DesktopLocalSpeechModel::Parakeet,
            grok_build_answer: None,
            cloud_speech: None,
            appearance: DesktopAppearanceSettings::default(),
            automatic_answer_approval: None,
            preferences,
        }
    }
}

impl DesktopSettings {
    /// Desktop 1.0–1.1 saved 94% even when the user never opened Settings.
    /// Render that retired preset as the new default without rewriting the file.
    pub fn panel_opacity(&self) -> f64 {
        match self.preferences.overlay.opacity {
            0.94 => DEFAULT_PANEL_OPACITY,
            saved => saved,
        }
    }

    /// Apply the meeting's opt-out to a disposable snapshot before any provider
    /// is opened. Never write this projection back to the user's settings.
    #[must_use]
    pub fn for_meeting(mut self, transcription_only: bool) -> Self {
        if transcription_only {
            self.clear_answer_routes();
            self.preferences.profiles.clear();
            self.preferences.selected_profile_id = None;
        }
        self
    }

    fn parse_document(data: &[u8]) -> Result<Self, PreferencesError> {
        let mut settings: Self = match serde_json::from_slice(data) {
            Ok(settings) => settings,
            Err(_) => {
                // A future schema can change the body. Only retry a header-only
                // decode on failure, keeping the normal path to one pass.
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Header {
                    format: String,
                    schema_version: u32,
                }
                let header: Header = serde_json::from_slice(data)
                    .map_err(|_| PreferencesError::CorruptConfiguration)?;
                validate_header(&header.format, header.schema_version)?;
                return Err(PreferencesError::CorruptConfiguration);
            }
        };
        settings.validate()?;
        settings.reset_unapproved_automation();
        Ok(settings)
    }

    fn validate(&self) -> Result<(), PreferencesError> {
        validate_header(&self.format, self.schema_version)?;
        self.preferences.validate_fields()?;
        if !TEXT_SIZE_PERCENT_CHOICES.contains(&self.appearance.text_size_percent) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        if !self.local_speech.valid() {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let speech_language = &self.preferences.audio.speech_language;
        if speech_language.trim().is_empty()
            || speech_language.len() > 64
            || speech_language.chars().any(char::is_control)
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.validate_answer_routes()?;
        if self
            .cloud_speech
            .as_ref()
            .is_some_and(|speech| !speech.valid())
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(())
    }
}

// This is the explicit v1 disk shape for the runtime preferences. The legacy
// store's schema version and migration rules do not enter this format.
#[derive(Serialize, Deserialize)]
#[serde(
    remote = "AppPreferences",
    rename_all = "camelCase",
    deny_unknown_fields
)]
struct DesktopPreferencesV1 {
    #[serde(skip, default = "runtime_schema_version")]
    schema_version: u32,
    ai: AiPreferences,
    audio: AudioPreferences,
    overlay: OverlayPreferences,
    panel: PanelPreferences,
    shortcuts: Vec<ShortcutBinding>,
    profiles: Vec<UserProfile>,
    #[serde(rename = "selectedProfileID", skip_serializing_if = "Option::is_none")]
    selected_profile_id: Option<Uuid>,
    onboarding_completed: bool,
    connection_method: ConnectionMethod,
    #[serde(rename = "subscriptionClientID")]
    subscription_client_id: String,
    grok_build_connected: bool,
}

fn runtime_schema_version() -> u32 {
    CURRENT_SCHEMA_VERSION
}

fn validate_header(format: &str, schema_version: u32) -> Result<(), PreferencesError> {
    if format != DESKTOP_SETTINGS_FORMAT {
        return Err(PreferencesError::CorruptConfiguration);
    }
    if schema_version != DESKTOP_SETTINGS_SCHEMA_VERSION {
        return Err(PreferencesError::UnsupportedVersion(schema_version));
    }
    Ok(())
}
