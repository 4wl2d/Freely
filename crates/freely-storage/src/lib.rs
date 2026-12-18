//! Non-secret desktop settings, profiles and explicit data removal.
//!
//! Use [DesktopSettingsStore] for Desktop v1. Acquire the writer before reading
//! the settings to modify, then keep it through publication and any readback.
//! [PreferencesStore] preserves the earlier Swift document for preview users.
//! Neither store owns provider credentials, captured audio or transcripts.

mod chatgpt_plan;
mod cloud_speech;
mod custom_answer;
mod desktop_data_cleanup;
mod desktop_settings;
mod display_share;
mod local_answer;
pub mod preferences;
mod private_file;
pub mod shortcuts;
pub mod store;

pub use chatgpt_plan::{
    valid_chatgpt_host_id, valid_chatgpt_issued_client_id, valid_chatgpt_subject,
    ChatGptAccountRegistration, ChatGptPendingRegistration, ChatGptPlanAnswerSettings,
    ChatGptPlanMetadata,
};
pub use cloud_speech::{
    valid_aws_transcribe_language, AwsTranscribeRegion, AzureSpeechRegion, CloudSpeechProvider,
    CloudSpeechRegion, CloudSpeechSettings, CompatibleSpeechAuthentication,
    CompatibleSpeechEndpoint, GoogleCloudSpeechRegion, YandexSpeechKitRegion,
    AWS_TRANSCRIBE_STANDARD_MODEL, AZURE_FAST_TRANSCRIPTION_PROFILE_ID,
};
pub use custom_answer::{CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings};
pub use desktop_data_cleanup::{
    clear_desktop_files, clear_desktop_files_excluding_grok_runs, export_destination_is_managed,
    validate_desktop_cleanup_files, validate_desktop_cleanup_files_excluding_grok_runs,
    validate_desktop_cleanup_root, GROK_RUN_PROFILE_HEADER, MAC_GROK_GROUP_RECEIPTS_DIRECTORY,
    MAC_GROK_MANAGED_WORKSPACES_DIRECTORY,
};
pub use desktop_settings::{
    ApiAnswerProvider, ApiAnswerSettings, DesktopAppearanceSettings, DesktopLocalSpeechModel,
    DesktopSettings, DesktopSettingsStore, DesktopSettingsWriter, GrokBuildAnswerSettings,
    InterfaceLanguage, WindowsPanelPosition, WindowsSetup, DEFAULT_PANEL_OPACITY,
    DEFAULT_TEXT_SIZE_PERCENT, DESKTOP_SETTINGS_FORMAT, DESKTOP_SETTINGS_SCHEMA_VERSION,
    PANEL_OPACITY_PERCENT_CHOICES, TEXT_SIZE_PERCENT_CHOICES,
};
pub use display_share::{DisplayShareMode, DisplayShareState, DisplayShareStore};
pub use local_answer::{local_answer_origin, LocalAnswerProfile, LocalAnswerSettings};
pub use preferences::{
    AiPreferences, AppPreferences, AudioPreferences, ConnectionMethod, MeetingContextPreset,
    OverlayPreferences, PanelGeometry, PanelPreferences, PreferencesError, ProfileContextSelection,
    SystemAudioScope, UserProfile, XaiReasoningEffort, CURRENT_SCHEMA_VERSION,
    MAXIMUM_CUSTOM_PROFILES,
};
pub use shortcuts::{
    HotkeyAction, HotkeyRegistrationStatus, ShortcutBinding, ShortcutChord, ShortcutKey,
    ShortcutModifiers,
};
pub use store::{LegacyDataMigration, PreferencesStore, ProfileTextImporter, MAXIMUM_IMPORT_BYTES};

/// Shared boundary for persisted provider model identifiers. Reject blank or
/// malformed values and send accepted IDs byte-for-byte, including any spaces.
pub fn valid_model_id(value: &str) -> bool {
    value.len() <= 256 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

/// Original name retained for callers that validate local model catalogs.
pub use valid_model_id as valid_local_model_id;
