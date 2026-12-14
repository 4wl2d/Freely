use freely_storage::{AppPreferences, MeetingContextPreset};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeetingContextSettings {
    pub selected: Option<MeetingContextPreset>,
    // Fence a preset save against changes to the selected custom profile
    // without copying private profile text into the host protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_profile_id: Option<[u8; 16]>,
    pub instructions: [String; 4],
}

impl MeetingContextSettings {
    pub fn from_preferences(preferences: &AppPreferences) -> Self {
        let selected = preferences.selected_meeting_preset();
        Self {
            selected,
            custom_profile_id: preferences
                .selected_profile_id
                .filter(|_| selected.is_none())
                .map(|id| id.into_bytes()),
            instructions: MeetingContextPreset::ALL
                .map(|preset| preferences.meeting_preset(preset).custom_instructions),
        }
    }

    pub fn instructions(&self, preset: MeetingContextPreset) -> &str {
        &self.instructions[preset_index(preset)]
    }

    pub fn replace_instructions(&mut self, preset: MeetingContextPreset, instructions: String) {
        self.instructions[preset_index(preset)] = instructions;
    }
}

fn preset_index(preset: MeetingContextPreset) -> usize {
    MeetingContextPreset::ALL
        .iter()
        .position(|candidate| *candidate == preset)
        .expect("every meeting preset is in its fixed enumeration")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeetingContextSave {
    pub expected: MeetingContextSettings,
    pub proposed: MeetingContextSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingContextSaveFailure {
    Unavailable,
    InvalidInstructions,
    SelectionChanged,
    PublicationUnknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::UserProfile;

    #[test]
    fn changing_custom_profiles_invalidates_preset_edits_without_exposing_their_content() {
        let mut preferences = AppPreferences::default();
        let mut profile = UserProfile::new("Private profile");
        profile.imported_context = "Private text".repeat(9000);
        preferences.selected_profile_id = Some(profile.id);
        preferences.profiles.push(profile);
        let first = MeetingContextSettings::from_preferences(&preferences);
        let frame = serde_json::to_string(&first).unwrap();
        assert!(!frame.contains("Private"));
        assert_eq!(
            serde_json::from_str::<MeetingContextSettings>(&frame).unwrap(),
            first
        );
        let second = UserProfile::new("Another");
        preferences.selected_profile_id = Some(second.id);
        preferences.profiles.push(second);
        assert_ne!(
            first,
            MeetingContextSettings::from_preferences(&preferences)
        );
    }
}
