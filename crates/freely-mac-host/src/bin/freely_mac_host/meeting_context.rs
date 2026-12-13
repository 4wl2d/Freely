use freely_mac_host::protocol::{
    MeetingContextSave, MeetingContextSaveFailure, MeetingContextSettings,
};
use freely_storage::{DesktopSettingsStore, MeetingContextPreset};

pub(super) fn save(
    store: &DesktopSettingsStore,
    MeetingContextSave { expected, proposed }: MeetingContextSave,
) -> Result<MeetingContextSettings, MeetingContextSaveFailure> {
    use MeetingContextSaveFailure::{
        InvalidInstructions, PublicationUnknown, SelectionChanged, Unavailable,
    };

    let selected = proposed.selected.ok_or(InvalidInstructions)?;
    if proposed.custom_profile_id.is_some()
        || proposed
            .instructions
            .iter()
            .any(|instructions| instructions.len() > MeetingContextPreset::MAX_INSTRUCTIONS_BYTES)
    {
        return Err(InvalidInstructions);
    }
    let mut writer = store.open_writer().map_err(|_| Unavailable)?;
    let mut settings = store.read_existing().map_err(|_| Unavailable)?;
    if MeetingContextSettings::from_preferences(&settings.preferences) != expected {
        return Err(SelectionChanged);
    }
    if expected == proposed {
        return Ok(proposed);
    }

    for preset in MeetingContextPreset::ALL {
        let instructions = proposed.instructions(preset);
        if instructions != expected.instructions(preset) {
            settings
                .preferences
                .save_meeting_preset(preset, instructions.to_owned())
                .map_err(|_| InvalidInstructions)?;
        }
    }
    settings
        .preferences
        .select_meeting_preset(selected)
        .map_err(|_| InvalidInstructions)?;

    if writer.save(&settings).is_err() {
        let saved = store.read_existing().map_err(|_| PublicationUnknown)?;
        let current = MeetingContextSettings::from_preferences(&saved.preferences);
        if current != proposed {
            return if current == expected {
                Err(Unavailable)
            } else {
                Err(SelectionChanged)
            };
        }
    }
    Ok(proposed)
}
