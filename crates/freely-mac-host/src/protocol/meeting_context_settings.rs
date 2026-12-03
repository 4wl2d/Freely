use freely_storage::{AppPreferences, MeetingContextPreset};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeetingContextSettings {
    pub selected: Option<MeetingContextPreset>,
    pub instructions: [String; 4],
}

impl MeetingContextSettings {
    pub fn from_preferences(preferences: &AppPreferences) -> Self {
        Self {
            selected: preferences.selected_meeting_preset(),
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
