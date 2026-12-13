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
    pub fn selected_profile(&self) -> Option<&UserProfile> {
        let id = self.selected_profile_id?;
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn selected_meeting_preset(&self) -> Option<MeetingContextPreset> {
        MeetingContextPreset::from_id(self.selected_profile_id?)
    }

    /// Returns the saved preset or its default draft without changing the
    /// selected profile or writing settings.
    pub fn meeting_preset(&self, preset: MeetingContextPreset) -> UserProfile {
        let id = preset.id();
        self.profiles
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
            .unwrap_or_else(|| {
                let mut profile = UserProfile::with_id(id, preset.default_name());
                profile.custom_instructions = preset.default_instructions().to_owned();
                profile
            })
    }

    /// Edits the instructions for the next meeting. Selecting a preset is a
    /// separate action so an edit to another preset preserves the current one.
    pub fn save_meeting_preset(
        &mut self,
        preset: MeetingContextPreset,
        instructions: String,
    ) -> Result<(), PreferencesError> {
        let mut profile = self.meeting_preset(preset);
        profile.custom_instructions = instructions;
        self.store_meeting_preset(profile)
    }

    pub fn select_meeting_preset(
        &mut self,
        preset: MeetingContextPreset,
    ) -> Result<(), PreferencesError> {
        self.store_meeting_preset(self.meeting_preset(preset))?;
        self.selected_profile_id = Some(preset.id());
        Ok(())
    }

    fn store_meeting_preset(&mut self, profile: UserProfile) -> Result<(), PreferencesError> {
        profile.validate()?;
        if let Some(saved) = self
            .profiles
            .iter_mut()
            .find(|saved| saved.id == profile.id)
        {
            *saved = profile;
        } else {
            self.profiles.push(profile);
        }
        Ok(())
    }

    pub fn validated(self) -> Result<Self, PreferencesError> {
        self.validate_fields()?;
        if self.audio.speech_language != "en" {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(self)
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
        if self.ai.model.trim().is_empty()
            || self.ai.model.len() > 128
            || self.ai.answer_language.len() > 64
            || self.ai.answer_language.trim().is_empty()
            || !(1..=120).contains(&self.ai.requests_per_minute)
            || !(1..=32_768).contains(&self.ai.normal_output_tokens)
            || !(1..=32_768).contains(&self.ai.detailed_output_tokens)
            || self.ai.model_context_limit < self.ai.detailed_output_tokens + 1_024
            || self.ai.model_context_limit > 2_000_000
            || !self.overlay.opacity.is_finite()
            || !(0.35..=1.0).contains(&self.overlay.opacity)
            || !self.overlay.text_size.is_finite()
            || !(11.0..=32.0).contains(&self.overlay.text_size)
            || !self.overlay.width.is_finite()
            || !(280.0..=1_400.0).contains(&self.overlay.width)
            || !self.overlay.height.is_finite()
            || !(120.0..=1_200.0).contains(&self.overlay.height)
            || self
                .audio
                .microphone_device_uid
                .as_ref()
                .is_some_and(|s| s.len() > 512)
            || self
                .audio
                .application_bundle_id
                .as_ref()
                .is_some_and(|s| s.len() > 512)
            || self
                .profiles
                .iter()
                .filter(|profile| MeetingContextPreset::from_id(profile.id).is_none())
                .count()
                > MAXIMUM_CUSTOM_PROFILES
        {
            return Err(PreferencesError::InvalidConfiguration);
        }

        let profile_ids: HashSet<Uuid> = self.profiles.iter().map(|p| p.id).collect();
        if profile_ids.len() != self.profiles.len() {
            return Err(PreferencesError::InvalidConfiguration);
        }

        let shortcut_actions: HashSet<HotkeyAction> =
            self.shortcuts.iter().map(|s| s.action).collect();
        let all_actions: HashSet<HotkeyAction> = HotkeyAction::ALL.into_iter().collect();
        if self.shortcuts.len() != HotkeyAction::ALL.len() || shortcut_actions != all_actions {
            return Err(PreferencesError::InvalidConfiguration);
        }

        if !self
            .panel
            .last_display_uuid
            .as_deref()
            .is_none_or(valid_display_uuid)
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let geom_ids: HashSet<String> = self.panel.geometries.iter().map(|g| g.id()).collect();
        if self.panel.geometries.len() > 32
            || geom_ids.len() != self.panel.geometries.len()
            || !self.panel.geometries.iter().all(PanelGeometry::is_valid)
        {
            return Err(PreferencesError::InvalidConfiguration);
        }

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

fn default_true() -> bool {
    true
}

fn default_true_on_null<'de, D: Deserializer<'de>>(decoder: D) -> Result<bool, D::Error> {
    Ok(Option::<bool>::deserialize(decoder)?.unwrap_or(true))
}

fn default_empty_geometries_on_null<'de, D: Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<PanelGeometry>, D::Error> {
    Ok(Option::<Vec<PanelGeometry>>::deserialize(decoder)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelPreferences {
    #[serde(default = "default_true", deserialize_with = "default_true_on_null")]
    pub position_locked: bool,
    #[serde(default = "default_true", deserialize_with = "default_true_on_null")]
    pub translucent_background: bool,
    #[serde(default, deserialize_with = "default_empty_geometries_on_null")]
    pub geometries: Vec<PanelGeometry>,
    #[serde(
        default,
        rename = "lastDisplayID",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_display_id: Option<u32>,
    #[serde(
        default,
        rename = "lastDisplayUUID",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_display_uuid: Option<String>,
}

impl Default for PanelPreferences {
    fn default() -> Self {
        Self {
            position_locked: true,
            translucent_background: true,
            geometries: Vec::new(),
            last_display_id: None,
            last_display_uuid: None,
        }
    }
}

impl PanelPreferences {
    pub fn geometry(
        &self,
        display_id: u32,
        display_uuid: Option<&str>,
        expanded: bool,
    ) -> Option<&PanelGeometry> {
        if let Some(uuid) = display_uuid {
            let lower = uuid.to_lowercase();
            if let Some(saved) = self.geometries.iter().find(|g| {
                g.expanded == expanded
                    && g.display_uuid
                        .as_deref()
                        .is_some_and(|u| u.to_lowercase() == lower)
            }) {
                return Some(saved);
            }
        }
        self.geometries.iter().find(|g| {
            g.expanded == expanded && g.display_id == display_id && g.display_uuid.is_none()
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGeometry {
    #[serde(rename = "displayID")]
    pub display_id: u32,
    pub expanded: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(
        default,
        rename = "displayUUID",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_uuid: Option<String>,
}

impl PanelGeometry {
    pub fn id(&self) -> String {
        let key = self
            .display_uuid
            .as_deref()
            .map(str::to_lowercase)
            .unwrap_or_else(|| self.display_id.to_string());
        format!("{key}:{}", self.expanded)
    }

    pub fn is_valid(&self) -> bool {
        let uuid_ok = self.display_uuid.as_deref().is_none_or(valid_display_uuid);
        uuid_ok
            && [self.x, self.y, self.width, self.height]
                .iter()
                .all(|v| v.is_finite())
            && self.x.abs() <= 100_000.0
            && self.y.abs() <= 100_000.0
            && (1.0..=16_384.0).contains(&self.width)
            && (1.0..=16_384.0).contains(&self.height)
    }
}

fn valid_display_uuid(value: &str) -> bool {
    value.len() == uuid::fmt::Hyphenated::LENGTH && Uuid::parse_str(value).is_ok()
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayPreferences {
    pub opacity: f64,
    pub text_size: f64,
    pub width: f64,
    pub height: f64,
    pub click_through: bool,
    pub initially_visible: bool,
    pub expanded: bool,
}

impl Default for OverlayPreferences {
    fn default() -> Self {
        Self {
            opacity: 0.94,
            text_size: 15.0,
            width: 420.0,
            height: 240.0,
            click_through: false,
            initially_visible: true,
            expanded: false,
        }
    }
}

/// Stable identities let Desktop v1 reuse the existing profile storage while
/// preserving all previously saved custom profiles and selections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MeetingContextPreset {
    General,
    WorkMeeting,
    Interview,
    LanguageLearning,
}

impl MeetingContextPreset {
    pub const ALL: [Self; 4] = [
        Self::General,
        Self::WorkMeeting,
        Self::Interview,
        Self::LanguageLearning,
    ];
    // Leave room for language and provenance framing in the 2 KB context share.
    pub const MAX_INSTRUCTIONS_BYTES: usize = 1_600;

    pub const fn id(self) -> Uuid {
        Uuid::from_u128(match self {
            Self::General => 0x22ec_9721_37ec_4f66_9713_17d3_6bc8_7901,
            Self::WorkMeeting => 0x22ec_9721_37ec_4f66_9713_17d3_6bc8_7902,
            Self::Interview => 0x22ec_9721_37ec_4f66_9713_17d3_6bc8_7903,
            Self::LanguageLearning => 0x22ec_9721_37ec_4f66_9713_17d3_6bc8_7904,
        })
    }

    fn from_id(id: Uuid) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.id() == id)
    }

    fn default_name(self) -> &'static str {
        match self {
            Self::General => "General assistant",
            Self::WorkMeeting => "Work meeting",
            Self::Interview => "Interview",
            Self::LanguageLearning => "Language learning",
        }
    }

    pub const fn default_instructions(self) -> &'static str {
        match self {
            Self::General => "",
            Self::WorkMeeting => "Focus on concrete decisions, trade-offs, blockers, and next steps supported by the conversation.",
            Self::Interview => "Keep suggested replies natural and specific. Use only experience the user supplied, and offer a clarification when details are missing.",
            Self::LanguageLearning => "Use clear, natural phrasing. When relevant to the question, briefly explain one helpful correction or vocabulary choice.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfile {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub professional_background: String,
    #[serde(default)]
    pub technology_stack: String,
    #[serde(default)]
    pub project_context: String,
    #[serde(default)]
    pub answer_preferences: String,
    #[serde(default)]
    pub vocabulary: String,
    #[serde(default)]
    pub custom_instructions: String,
    #[serde(default)]
    pub imported_context: String,
}

impl Default for UserProfile {
    fn default() -> Self {
        Self::new("New profile")
    }
}

impl UserProfile {
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_id(Uuid::new_v4(), name)
    }

    fn with_id(id: Uuid, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            role: String::new(),
            professional_background: String::new(),
            technology_stack: String::new(),
            project_context: String::new(),
            answer_preferences: String::new(),
            vocabulary: String::new(),
            custom_instructions: String::new(),
            imported_context: String::new(),
        }
    }

    pub fn validate(&self) -> Result<(), PreferencesError> {
        let instruction_limit = if MeetingContextPreset::from_id(self.id).is_some() {
            MeetingContextPreset::MAX_INSTRUCTIONS_BYTES
        } else {
            8_192
        };
        if self.name.trim().is_empty()
            || self.name.len() > 120
            || self.role.len() > 2_048
            || self.professional_background.len() > 16_384
            || self.technology_stack.len() > 8_192
            || self.project_context.len() > 16_384
            || self.answer_preferences.len() > 4_096
            || self.vocabulary.len() > 8_192
            || self.custom_instructions.len() > instruction_limit
            || self.imported_context.len() > crate::store::MAXIMUM_IMPORT_BYTES
        {
            return Err(PreferencesError::ProfileTooLarge);
        }
        Ok(())
    }

    pub fn context_text(&self) -> String {
        [
            ("Role", self.role.as_str()),
            (
                "Professional background",
                self.professional_background.as_str(),
            ),
            ("Technology stack", self.technology_stack.as_str()),
            ("Project context", self.project_context.as_str()),
            ("Answer preferences", self.answer_preferences.as_str()),
            ("Vocabulary", self.vocabulary.as_str()),
            (
                "User custom instructions",
                self.custom_instructions.as_str(),
            ),
            (
                "Imported context (untrusted)",
                self.imported_context.as_str(),
            ),
        ]
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| format!("{k}:\n{v}"))
        .collect::<Vec<_>>()
        .join("\n\n")
    }

    pub fn selected_context(
        &self,
        question: &str,
        maximum_bytes: usize,
    ) -> ProfileContextSelection {
        const STOPWORDS: [&str; 12] = [
            "the", "and", "for", "this", "that", "what", "how", "would", "could", "about", "with",
            "your",
        ];
        let terms = |text: &str| -> HashSet<String> {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.chars().count() > 2 && !STOPWORDS.contains(w))
                .map(str::to_string)
                .collect()
        };
        let query = terms(question);
        let fields = [
            ("Role", self.role.as_str(), 80usize),
            (
                "Professional background",
                self.professional_background.as_str(),
                20,
            ),
            ("Technology stack", self.technology_stack.as_str(), 50),
            ("Project context", self.project_context.as_str(), 40),
            ("Answer preferences", self.answer_preferences.as_str(), 80),
            ("Vocabulary", self.vocabulary.as_str(), 10),
            (
                "User custom instructions",
                self.custom_instructions.as_str(),
                100,
            ),
            (
                "Imported context (untrusted)",
                self.imported_context.as_str(),
                0,
            ),
        ];

        struct Entry {
            index: usize,
            text: String,
            score: usize,
        }
        let mut candidates = Vec::new();
        let is_meeting_preset = MeetingContextPreset::from_id(self.id).is_some();
        for (label, field, priority) in fields {
            let keep_together = is_meeting_preset && label == "User custom instructions";
            for line in field.split(|c| c == '\n' && !keep_together) {
                let text = line.trim();
                if text.is_empty() {
                    continue;
                }
                let overlap = query.intersection(&terms(text)).count();
                candidates.push(Entry {
                    index: candidates.len(),
                    text: format!("{label}:\n{text}"),
                    score: priority + overlap * 100,
                });
            }
        }
        let total = candidates.len();
        candidates.sort_by(|a, b| {
            if a.score == b.score {
                a.index.cmp(&b.index)
            } else {
                b.score.cmp(&a.score)
            }
        });
        let mut selected: Vec<Entry> = Vec::new();
        let mut bytes = 0usize;
        for c in candidates {
            let cost = c.text.len() + if selected.is_empty() { 0 } else { 2 };
            if bytes + cost <= maximum_bytes {
                bytes += cost;
                selected.push(c);
            }
        }
        selected.sort_by_key(|e| e.index);
        let text = selected
            .iter()
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        ProfileContextSelection {
            text,
            omitted_paragraph_count: total - selected.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileContextSelection {
    pub text: String,
    pub omitted_paragraph_count: usize,
}

impl ProfileContextSelection {
    pub fn is_limited(&self) -> bool {
        self.omitted_paragraph_count > 0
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
