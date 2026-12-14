//! Apply each edit only against the value the panel displayed. A failed save
//! can mean either rejection or publication with uncertain durability.

use freely_mac_host::protocol::{
    LanguageSaveError, MeetingLanguage, PanelOpacityError, TextSizeError, WhisperLanguage,
    PANEL_OPACITY_CHOICES,
};
use freely_storage::{
    DesktopLocalSpeechModel, DesktopSettings, DesktopSettingsStore, TEXT_SIZE_PERCENT_CHOICES,
};

pub(super) fn save_panel_opacity(
    store: &DesktopSettingsStore,
    expected: f64,
    selected: f64,
) -> Result<f64, PanelOpacityError> {
    if !PANEL_OPACITY_CHOICES.contains(&selected) {
        return Err(PanelOpacityError::InvalidSelection);
    }
    let mut writer = store.open_writer().map_err(|_| PanelOpacityError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| PanelOpacityError::SaveFailed)?;
    let previous = settings.preferences.overlay.opacity;
    if previous != expected {
        return Err(PanelOpacityError::ReloadRequired);
    }
    if previous == selected {
        return Ok(previous);
    }
    settings.preferences.overlay.opacity = selected;
    let saved = writer.save(&settings).is_ok();
    match store
        .read_existing()
        .map(|settings| settings.preferences.overlay.opacity)
    {
        Ok(opacity) if saved && opacity == selected => Ok(opacity),
        Ok(opacity) if !saved && opacity == previous => Err(PanelOpacityError::SaveFailed),
        _ => Err(PanelOpacityError::ReloadRequired),
    }
}

pub(super) fn save_text_size(
    store: &DesktopSettingsStore,
    expected: u8,
    selected: u8,
) -> Result<u8, TextSizeError> {
    if !TEXT_SIZE_PERCENT_CHOICES.contains(&selected) {
        return Err(TextSizeError::InvalidSelection);
    }
    let mut writer = store.open_writer().map_err(|_| TextSizeError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| TextSizeError::SaveFailed)?;
    let previous = settings.appearance.text_size_percent;
    if previous != expected {
        return Err(TextSizeError::ReloadRequired);
    }
    if previous == selected {
        return Ok(previous);
    }
    settings.appearance.text_size_percent = selected;
    let saved = writer.save(&settings).is_ok();
    match store
        .read_existing()
        .map(|settings| settings.appearance.text_size_percent)
    {
        Ok(percent) if saved && percent == selected => Ok(percent),
        Ok(percent) if !saved && percent == previous => Err(TextSizeError::SaveFailed),
        _ => Err(TextSizeError::ReloadRequired),
    }
}

pub(super) fn save_answer_language(
    store: &DesktopSettingsStore,
    expected: &str,
    selected: MeetingLanguage,
) -> Result<MeetingLanguage, LanguageSaveError> {
    let mut writer = store.open_writer().map_err(|_| LanguageSaveError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| LanguageSaveError::SaveFailed)?;
    if settings.preferences.ai.answer_language != expected {
        return Err(LanguageSaveError::ReloadRequired);
    }
    let language = selected.answer_preference();
    if expected == language {
        return Ok(selected);
    }
    settings.preferences.ai.answer_language = language.into();
    let saved = writer.save(&settings).is_ok();
    match store
        .read_existing()
        .map(|settings| settings.preferences.ai.answer_language)
    {
        Ok(current) if saved && current == language => Ok(selected),
        Ok(current) if !saved && current == expected => Err(LanguageSaveError::SaveFailed),
        _ => Err(LanguageSaveError::ReloadRequired),
    }
}

pub(super) fn save_whisper_language(
    store: &DesktopSettingsStore,
    expected_model: &str,
    expected_language: &str,
    selected: WhisperLanguage,
) -> Result<WhisperLanguage, LanguageSaveError> {
    let matches_selection = |settings: &DesktopSettings| {
        settings.cloud_speech.is_none()
            && matches!(&settings.local_speech,
                DesktopLocalSpeechModel::Whisper { model_id } if model_id == expected_model)
    };
    let mut writer = store.open_writer().map_err(|_| LanguageSaveError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| LanguageSaveError::ReloadRequired)?;
    if !matches_selection(&settings)
        || settings.preferences.audio.speech_language != expected_language
    {
        return Err(LanguageSaveError::ReloadRequired);
    }
    if expected_language == selected.preference() {
        return Ok(selected);
    }
    settings.preferences.audio.speech_language = selected.preference().into();
    let saved = writer.save(&settings).is_ok();
    match store.read_existing() {
        Ok(current)
            if matches_selection(&current)
                && saved
                && current.preferences.audio.speech_language == selected.preference() =>
        {
            Ok(selected)
        }
        Ok(current)
            if matches_selection(&current)
                && !saved
                && current.preferences.audio.speech_language == expected_language =>
        {
            Err(LanguageSaveError::SaveFailed)
        }
        _ => Err(LanguageSaveError::ReloadRequired),
    }
}
