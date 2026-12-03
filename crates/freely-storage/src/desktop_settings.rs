use crate::chatgpt_plan::{ChatGptPlanAnswerSettings, ChatGptPlanMetadata};
use crate::cloud_speech::CloudSpeechSettings;
use crate::custom_answer::CustomAnswerSettings;
use crate::local_answer::{local_answer_origin, valid_local_model_id, LocalAnswerSettings};
use crate::preferences::{
    AiPreferences, AppPreferences, AudioPreferences, ConnectionMethod, OverlayPreferences,
    PanelPreferences, PreferencesError, UserProfile, CURRENT_SCHEMA_VERSION,
};
use crate::shortcuts::ShortcutBinding;
use crate::store::{
    create_private_dir, read_configuration, replace_private_file, MAXIMUM_CONFIG_BYTES,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

pub const DESKTOP_SETTINGS_FORMAT: &str = "freely-desktop";
pub const DESKTOP_SETTINGS_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_TEXT_SIZE_PERCENT: u8 = 100;
pub const TEXT_SIZE_PERCENT_CHOICES: [u8; 5] = [DEFAULT_TEXT_SIZE_PERCENT, 125, 150, 175, 200];

const SETTINGS_FILE: &str = "settings.json";
const SETTINGS_STAGING_FILE: &str = ".settings.json.tmp";
const SETTINGS_LOCK_FILE: &str = ".settings.lock";
pub(crate) const WINDOWS_PANEL_POSITION_FILE: &str = "windows-panel-position-v1.json";
pub(crate) const WINDOWS_PANEL_POSITION_STAGING: &str = ".windows-panel-position-v1.tmp";

/// Compact-panel origin in the Windows virtual desktop coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsPanelPosition {
    pub x: i32,
    pub y: i32,
}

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
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum DesktopLocalSpeechModel {
    #[default]
    Parakeet,
    Whisper {
        #[serde(rename = "modelId")]
        model_id: String,
    },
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApiAnswerProvider {
    OpenAi,
    Anthropic,
    Gemini,
    Xai,
    DeepSeek,
    Mistral,
    Groq,
    OpenRouter,
}

impl ApiAnswerProvider {
    pub const ALL: [Self; 8] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::Gemini,
        Self::Xai,
        Self::DeepSeek,
        Self::Mistral,
        Self::Groq,
        Self::OpenRouter,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Google Gemini",
            Self::Xai => "xAI Grok",
            Self::DeepSeek => "DeepSeek",
            Self::Mistral => "Mistral",
            Self::Groq => "Groq",
            Self::OpenRouter => "OpenRouter",
        }
    }
}

/// Selected API-billed answer connection. The credential lives only in the OS vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApiAnswerSettings {
    pub provider: ApiAnswerProvider,
    pub credential_id: Uuid,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_verification: Option<ApiImageVerification>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApiImageVerification {
    credential_id: Uuid,
    model: String,
}

impl ApiAnswerSettings {
    pub fn new(provider: ApiAnswerProvider, model: String) -> Self {
        Self {
            provider,
            credential_id: Uuid::new_v4(),
            model,
            image_verification: None,
        }
    }

    pub fn set_model(&mut self, model: String) {
        if model != self.model {
            self.image_verification = None;
        }
        self.model = model;
    }

    /// Records the result of the synthetic image probe on the direct OpenAI route.
    /// A meeting still has to acquire consent separately for each screen use.
    pub fn record_image_input_verification(&mut self) -> bool {
        if self.provider != ApiAnswerProvider::OpenAi {
            return false;
        }
        self.image_verification = Some(ApiImageVerification {
            credential_id: self.credential_id,
            model: self.model.clone(),
        });
        true
    }

    pub fn image_input_verified(&self) -> bool {
        self.provider == ApiAnswerProvider::OpenAi
            && self.image_verification.as_ref().is_some_and(|record| {
                record.credential_id == self.credential_id && record.model == self.model
            })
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopSettings {
    format: String,
    schema_version: u32,
    pub interface_language: InterfaceLanguage,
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
    #[serde(with = "DesktopPreferencesV1")]
    pub preferences: AppPreferences,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        let mut preferences = AppPreferences::default();
        preferences.audio.system_audio_enabled = false;
        preferences.ai.automatic_answers = false;
        preferences.overlay.width = 520.0;
        preferences.overlay.height = 360.0;
        Self {
            format: DESKTOP_SETTINGS_FORMAT.to_owned(),
            schema_version: DESKTOP_SETTINGS_SCHEMA_VERSION,
            interface_language: InterfaceLanguage::default(),
            local_answer: None,
            api_answer: None,
            custom_answer: None,
            chatgpt: None,
            chatgpt_answer: None,
            local_speech: DesktopLocalSpeechModel::Parakeet,
            grok_build_answer: None,
            cloud_speech: None,
            appearance: DesktopAppearanceSettings::default(),
            preferences,
        }
    }
}

impl DesktopSettings {
    /// Explicitly selects an account's ChatGPT plan route after verification.
    /// A missing or stale registration leaves the previously selected route intact.
    pub fn select_chatgpt_answer(
        &mut self,
        choice: Option<ChatGptPlanAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if let Some(answer) = choice.as_ref() {
            self.validate_chatgpt_choice(answer)?;
            self.local_answer = None;
            self.api_answer = None;
            self.grok_build_answer = None;
            self.custom_answer = None;
        }
        self.chatgpt_answer = choice;
        Ok(())
    }

    /// Explicitly selects or clears Freely's Grok Build connection. The
    /// installed CLI remains the owner of its login.
    pub fn select_grok_build_answer(
        &mut self,
        choice: Option<GrokBuildAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if let Some(answer) = &choice {
            if !GrokBuildAnswerSettings::supports_model(&answer.model) {
                return Err(PreferencesError::InvalidConfiguration);
            }
            self.local_answer = None;
            self.api_answer = None;
            self.chatgpt_answer = None;
            self.custom_answer = None;
        }
        self.grok_build_answer = choice;
        Ok(())
    }

    pub fn select_custom_answer(
        &mut self,
        choice: Option<CustomAnswerSettings>,
    ) -> Result<(), PreferencesError> {
        if let Some(answer) = &choice {
            if !answer.valid() {
                return Err(PreferencesError::InvalidConfiguration);
            }
            self.local_answer = None;
            self.api_answer = None;
            self.chatgpt_answer = None;
            self.grok_build_answer = None;
        }
        self.custom_answer = choice;
        Ok(())
    }

    pub fn same_answer_routes(&self, other: &Self) -> bool {
        self.local_answer == other.local_answer
            && self.api_answer == other.api_answer
            && self.custom_answer == other.custom_answer
            && self.chatgpt_answer == other.chatgpt_answer
            && self.grok_build_answer == other.grok_build_answer
    }

    fn validate_chatgpt_choice(
        &self,
        answer: &ChatGptPlanAnswerSettings,
    ) -> Result<(), PreferencesError> {
        let registrations = self
            .chatgpt
            .as_ref()
            .ok_or(PreferencesError::InvalidConfiguration)?;
        registrations.validate()?;
        if !answer.valid_for(registrations) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(())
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
        if self.local_answer.as_ref().is_some_and(|connection| {
            !valid_local_model_id(&connection.model)
                || connection.endpoint.len() > 1_024
                || connection.endpoint.chars().any(char::is_control)
                || local_answer_origin(&connection.endpoint).is_none()
        }) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let selected_routes = [
            self.local_answer.is_some(),
            self.api_answer.is_some(),
            self.custom_answer.is_some(),
            self.chatgpt_answer.is_some(),
            self.grok_build_answer.is_some(),
        ];
        if selected_routes
            .into_iter()
            .filter(|selected| *selected)
            .count()
            > 1
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        if self.api_answer.as_ref().is_some_and(|connection| {
            connection.credential_id.is_nil()
                || connection.model.trim().is_empty()
                || connection.model.len() > 256
                || connection.model.chars().any(char::is_control)
        }) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        if self
            .custom_answer
            .as_ref()
            .is_some_and(|answer| !answer.valid())
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        if let Some(answer) = self.chatgpt_answer.as_ref() {
            self.validate_chatgpt_choice(answer)?;
        } else if let Some(registrations) = self.chatgpt.as_ref() {
            registrations.validate()?;
        }
        if self
            .grok_build_answer
            .as_ref()
            .is_some_and(|answer| !GrokBuildAnswerSettings::supports_model(&answer.model))
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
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

pub struct DesktopSettingsStore {
    directory: PathBuf,
    file_path: PathBuf,
}

impl DesktopSettingsStore {
    pub fn default_directory() -> Result<PathBuf, PreferencesError> {
        dirs::data_local_dir()
            .map(|directory| directory.join("Freely").join("Desktop"))
            .ok_or(PreferencesError::StorageUnavailable)
    }

    /// Opens the Desktop settings path in the supplied data directory.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        let file_path = directory.join(SETTINGS_FILE);
        Self {
            directory,
            file_path,
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn read_windows_panel_position(
        &self,
    ) -> Result<Option<WindowsPanelPosition>, PreferencesError> {
        read_configuration(&self.directory.join(WINDOWS_PANEL_POSITION_FILE))?
            .map(|bytes| {
                serde_json::from_slice(&bytes).map_err(|_| PreferencesError::CorruptConfiguration)
            })
            .transpose()
    }

    /// The Windows display owner serializes these writes. The separate file
    /// keeps panel movement independent of the meeting's settings revision.
    pub fn save_windows_panel_position(
        &self,
        position: WindowsPanelPosition,
    ) -> Result<(), PreferencesError> {
        create_private_dir(&self.directory)?;
        let staging = self.directory.join(WINDOWS_PANEL_POSITION_STAGING);
        remove_file_if_present(&staging)?;
        let data =
            serde_json::to_vec(&position).map_err(|_| PreferencesError::InvalidConfiguration)?;
        replace_private_file(
            &self.directory.join(WINDOWS_PANEL_POSITION_FILE),
            &staging,
            &data,
        )
    }

    /// Readers may inspect the last committed document while the host writes.
    pub fn read_existing(&self) -> Result<DesktopSettings, PreferencesError> {
        let Some(data) = read_configuration(&self.file_path)? else {
            return Ok(DesktopSettings::default());
        };
        Self::parse_document(&data)
    }

    /// Bind a decoded snapshot to the exact committed bytes from the same read.
    pub fn read_with_revision(
        &self,
    ) -> Result<(DesktopSettings, Option<[u8; 32]>), PreferencesError> {
        let Some(data) = read_configuration(&self.file_path)? else {
            return Ok((DesktopSettings::default(), None));
        };
        let settings = Self::parse_document(&data)?;
        Ok((settings, Some(Sha256::digest(&data).into())))
    }

    fn parse_document(data: &[u8]) -> Result<DesktopSettings, PreferencesError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Header {
            format: String,
            schema_version: u32,
        }
        let header: Header =
            serde_json::from_slice(data).map_err(|_| PreferencesError::CorruptConfiguration)?;
        validate_header(&header.format, header.schema_version)?;
        let settings: DesktopSettings =
            serde_json::from_slice(data).map_err(|_| PreferencesError::CorruptConfiguration)?;
        settings.validate()?;
        Ok(settings)
    }

    /// Acquire the settings writer for the lifetime of its owning host.
    pub fn open_writer(&self) -> Result<DesktopSettingsWriter<'_>, PreferencesError> {
        create_private_dir(&self.directory)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        options.mode(0o600);
        let lock = options
            .open(self.directory.join(SETTINGS_LOCK_FILE))
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(PreferencesError::SettingsInUse),
            Err(TryLockError::Error(_)) => return Err(PreferencesError::StorageUnavailable),
        }

        let writer = DesktopSettingsWriter {
            store: self,
            staging: self.directory.join(SETTINGS_STAGING_FILE),
            lock,
        };
        // Any staged bytes remaining after the previous writer exited were
        // never published. Keep the complete committed file and discard them.
        remove_file_if_present(&writer.staging)?;
        Ok(writer)
    }
}

pub struct DesktopSettingsWriter<'a> {
    store: &'a DesktopSettingsStore,
    staging: PathBuf,
    lock: File,
}

impl Drop for DesktopSettingsWriter<'_> {
    fn drop(&mut self) {
        // An inherited descriptor can retain the same open-file lock on Unix.
        let _ = self.lock.unlock();
    }
}

impl DesktopSettingsWriter<'_> {
    pub fn save(&mut self, settings: &DesktopSettings) -> Result<(), PreferencesError> {
        settings.validate()?;
        // Check the current document before replacing it so a future version
        // or a damaged configuration stays recoverable.
        self.store.read_existing()?;
        let data = serde_json::to_vec_pretty(settings)
            .map_err(|_| PreferencesError::InvalidConfiguration)?;
        if data.len() > MAXIMUM_CONFIG_BYTES {
            return Err(PreferencesError::ProfileTooLarge);
        }
        replace_private_file(&self.store.file_path, &self.staging, &data)?;
        self.sync_directory()
    }

    /// Clear the Desktop settings only after explicit user confirmation.
    pub fn clear_configuration(&mut self) -> Result<(), PreferencesError> {
        remove_file_if_present(&self.store.file_path)?;
        self.sync_directory()
    }

    fn sync_directory(&self) -> Result<(), PreferencesError> {
        #[cfg(unix)]
        File::open(&self.store.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| PreferencesError::StorageUnavailable)?;
        Ok(())
    }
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

fn remove_file_if_present(path: &Path) -> Result<(), PreferencesError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(PreferencesError::StorageUnavailable),
    }
}
