//! Settings changes and credential retirement are separate. A failed directory
//! sync can leave the requested selection readable but not durable. In that
//! case report what will be used and retain every potentially referenced key.

use freely_mac_host::protocol::{AnswerRouteSelection, ApiAnswerSelection};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate, CloudSpeechSettingsUpdate,
    LocalAnswerSettingsUpdate,
};
use freely_storage::{
    ApiAnswerSettings, DesktopLocalSpeechModel, DesktopSettingsStore, LocalAnswerSettings,
    PreferencesError,
};

pub(super) fn save_local_speech_model(
    store: &DesktopSettingsStore,
    model: DesktopLocalSpeechModel,
) -> Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    settings.local_speech = model.clone();
    if let Err(error) = writer.save(&settings) {
        match store.read_existing() {
            Ok(saved) if saved.local_speech == model => {}
            Ok(_) => return Err(rejected(error)),
            Err(_) => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ))
            }
        }
    }
    Ok(model)
}

pub(super) fn save_cloud_speech(
    store: &DesktopSettingsStore,
    request: freely_mac_host::protocol::CloudSpeechSettingsRequest,
) -> Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    if !request.matches(&settings) {
        return Err(ApiAnswerSettingsFailure::SelectionChanged);
    }
    let connection = request.proposed;
    if settings
        .cloud_speech
        .as_ref()
        .zip(connection.as_ref())
        .is_some_and(|(saved, next)| saved.credential_id == next.credential_id && saved != next)
    {
        return Err(ApiAnswerSettingsFailure::SelectionChanged);
    }
    let previous = std::mem::replace(&mut settings.cloud_speech, connection.clone());
    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => match store.read_existing() {
            Ok(current) if current.cloud_speech == connection => true,
            Ok(current)
                if !current
                    .cloud_speech
                    .as_ref()
                    .zip(connection.as_ref())
                    .is_some_and(|(current, pending)| {
                        current.credential_id == pending.credential_id
                    }) =>
            {
                return Err(rejected(error));
            }
            _ => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ))
            }
        },
    };
    Ok(CloudSpeechSettingsUpdate {
        retired: previous.filter(|saved| !durability_warning && Some(saved) != connection.as_ref()),
        saved: connection,
        durability_warning,
    })
}

pub(super) fn publish_local_answer(
    store: &DesktopSettingsStore,
    expected: &AnswerRouteSelection,
    connection: Option<LocalAnswerSettings>,
) -> Result<LocalAnswerSettingsUpdate, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    if AnswerRouteSelection::from_settings(&settings) != *expected {
        return Err(ApiAnswerSettingsFailure::SelectionChanged);
    }
    let (retired_api_answer, retired_custom_answer) = if connection.is_some() {
        (settings.api_answer.clone(), settings.custom_answer.clone())
    } else {
        (None, None)
    };
    settings
        .select_local_answer(connection.clone())
        .map_err(rejected)?;
    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => {
            // Directory sync can fail after publication. Report whichever
            // value the next session will actually read.
            if !store
                .read_existing()
                .is_ok_and(|current| current.same_answer_routes(&settings))
            {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ));
            }
            true
        }
    };
    Ok(LocalAnswerSettingsUpdate {
        saved: connection,
        durability_warning,
        retired_api_answer: retired_api_answer.filter(|_| !durability_warning),
        retired_custom_answer: retired_custom_answer.filter(|_| !durability_warning),
    })
}

pub(super) fn publish_api_answer(
    store: &DesktopSettingsStore,
    expected: &AnswerRouteSelection,
    selection: ApiAnswerSelection,
) -> Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    if AnswerRouteSelection::from_settings(&settings) != *expected {
        return Err(ApiAnswerSettingsFailure::SelectionChanged);
    }
    let current_scope = |next: &ApiAnswerSettings| {
        settings
            .api_answer
            .as_ref()
            .filter(|previous| previous.same_credential(next))
    };
    let connection = match selection {
        ApiAnswerSelection::Reuse(connection) => {
            let mut current = current_scope(&connection)
                .cloned()
                .ok_or(ApiAnswerSettingsFailure::SelectionChanged)?;
            current.set_model(connection.model);
            Some(current)
        }
        ApiAnswerSelection::ConfirmImage(connection) => {
            let mut current = current_scope(&connection)
                .filter(|selected| selected.model == connection.model)
                .cloned()
                .ok_or(ApiAnswerSettingsFailure::SelectionChanged)?;
            if !current.record_image_input_verification() {
                return Err(ApiAnswerSettingsFailure::SelectionChanged);
            }
            Some(current)
        }
        ApiAnswerSelection::Replace(connection)
            if connection.as_ref().and_then(current_scope).is_none()
                && !connection
                    .as_ref()
                    .is_some_and(ApiAnswerSettings::image_input_verified) =>
        {
            connection
        }
        _ => return Err(ApiAnswerSettingsFailure::SelectionChanged),
    };
    let reuses_key = settings
        .api_answer
        .as_ref()
        .zip(connection.as_ref())
        .is_some_and(|(previous, next)| previous.same_credential(next));
    // Never tell the panel that a key is safe to discard while still selected.
    let retired_api_answer = settings.api_answer.clone().filter(|_| !reuses_key);
    let retired_custom_answer = settings
        .custom_answer
        .clone()
        .filter(|_| connection.is_some());
    settings
        .select_api_answer(connection.clone())
        .map_err(|error| {
            if reuses_key {
                ApiAnswerSettingsFailure::PublicationUnknown(error.to_string())
            } else {
                rejected(error)
            }
        })?;
    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => match store.read_existing() {
            Ok(current) if current.same_answer_routes(&settings) => true,
            Ok(current)
                if !current
                    .api_answer
                    .as_ref()
                    .zip(connection.as_ref())
                    .is_some_and(|(current, staged)| current.same_credential(staged)) =>
            {
                return Err(rejected(error));
            }
            _ => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ))
            }
        },
    };
    Ok(ApiAnswerSettingsUpdate {
        saved: connection,
        durability_warning,
        // Failed directory sync can still leave the previous selection after recovery.
        retired_api_answer: retired_api_answer.filter(|_| !durability_warning),
        retired_custom_answer: retired_custom_answer.filter(|_| !durability_warning),
    })
}
