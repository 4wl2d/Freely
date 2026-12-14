//! Persisted profiles, meeting presets and the deterministic selection of
//! paragraphs from the explicitly selected profile for one question.

use super::{AppPreferences, PreferencesError, MAXIMUM_CUSTOM_PROFILES};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::HashSet;
use uuid::Uuid;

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

    pub(super) fn valid_profile_ids(&self) -> bool {
        let mut ids = HashSet::new();
        let mut custom = 0;
        self.profiles.iter().all(|profile| {
            if MeetingContextPreset::from_id(profile.id).is_none() {
                custom += 1;
            }
            custom <= MAXIMUM_CUSTOM_PROFILES && ids.insert(profile.id)
        })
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

    fn context_fields(&self) -> [ContextField<'_>; 8] {
        let field = |label, text, priority| ContextField {
            label,
            text,
            priority,
            keep_together: false,
        };
        [
            field("Role", &self.role, 80),
            field("Professional background", &self.professional_background, 20),
            field("Technology stack", &self.technology_stack, 50),
            field("Project context", &self.project_context, 40),
            field("Answer preferences", &self.answer_preferences, 80),
            field("Vocabulary", &self.vocabulary, 10),
            ContextField {
                keep_together: MeetingContextPreset::from_id(self.id).is_some(),
                ..field("User custom instructions", &self.custom_instructions, 100)
            },
            field("Imported context (untrusted)", &self.imported_context, 0),
        ]
    }

    pub fn context_text(&self) -> String {
        self.context_fields()
            .into_iter()
            .filter(|field| !field.text.trim().is_empty())
            .map(|field| format!("{}:\n{}", field.label, field.text))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Choose whole paragraphs by query overlap and field priority, then
    /// restore source order. The byte budget includes labels and separators.
    pub fn selected_context(
        &self,
        question: &str,
        maximum_bytes: usize,
    ) -> ProfileContextSelection {
        let question = question.to_lowercase();
        let query = terms(&question);
        let mut total = 0;
        let mut candidates = Vec::new();
        for field in self.context_fields() {
            for line in field.text.split(|c| c == '\n' && !field.keep_together) {
                let text = line.trim();
                if text.is_empty() {
                    continue;
                }
                total += 1;
                let bytes = field.label.len() + ":\n".len() + text.len();
                if bytes > maximum_bytes {
                    continue;
                }
                let overlap = if query.is_empty() {
                    0
                } else {
                    query.intersection(&terms(&text.to_lowercase())).count()
                };
                candidates.push(Paragraph {
                    order: total,
                    score: field.priority + overlap * 100,
                    label: field.label,
                    text,
                    bytes,
                });
            }
        }
        candidates.sort_unstable_by_key(|entry| (Reverse(entry.score), entry.order));
        let mut used = 0;
        candidates.retain(|entry| {
            let cost = entry.bytes + if used == 0 { 0 } else { "\n\n".len() };
            if used + cost > maximum_bytes {
                return false;
            }
            used += cost;
            true
        });
        candidates.sort_unstable_by_key(|entry| entry.order);
        let mut text = String::with_capacity(used);
        for paragraph in &candidates {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(paragraph.label);
            text.push_str(":\n");
            text.push_str(paragraph.text);
        }
        ProfileContextSelection {
            text,
            omitted_paragraph_count: total - candidates.len(),
        }
    }
}

struct ContextField<'a> {
    label: &'static str,
    text: &'a str,
    priority: usize,
    keep_together: bool,
}

// A large import can contain thousands of short lines. Borrow their contents
// while scoring and only format the paragraphs selected for this question.
struct Paragraph<'a> {
    order: usize,
    score: usize,
    label: &'static str,
    text: &'a str,
    bytes: usize,
}

fn terms(lowercase: &str) -> HashSet<&str> {
    const STOPWORDS: [&str; 12] = [
        "the", "and", "for", "this", "that", "what", "how", "would", "could", "about", "with",
        "your",
    ];
    lowercase
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().nth(2).is_some() && !STOPWORDS.contains(word))
        .collect()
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
