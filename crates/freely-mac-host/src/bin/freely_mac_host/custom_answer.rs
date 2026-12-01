use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSettingsFailure, CustomAnswerSettingsRequest,
    CustomAnswerSettingsUpdate,
};
use freely_storage::{DesktopSettingsStore, PreferencesError};

pub(super) fn reject_while_closing(
    result: &mut Option<Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>>,
) {
    // The panel can only have one publication in flight. Preserve its receipt
    // if it has already reached the writer.
    let _ = result.get_or_insert_with(|| {
        Err(ApiAnswerSettingsFailure::Rejected(
            "The settings panel is closing.".into(),
        ))
    });
}

pub(super) fn save(
    store: &DesktopSettingsStore,
    CustomAnswerSettingsRequest { expected, proposed }: CustomAnswerSettingsRequest,
) -> Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    if AnswerRouteSelection::from_settings(&settings) != expected
        || (proposed.is_none() && expected.custom_answer.is_none())
    {
        return Err(ApiAnswerSettingsFailure::SelectionChanged);
    }
    if expected.custom_answer == proposed {
        return Ok(CustomAnswerSettingsUpdate {
            saved: proposed,
            retired_api_answer: None,
            retired_custom_answer: None,
            durability_warning: false,
        });
    }
    settings
        .select_custom_answer(proposed.clone())
        .map_err(rejected)?;

    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => match store.read_existing() {
            Ok(current) if current.same_answer_routes(&settings) => true,
            Ok(current) if AnswerRouteSelection::from_settings(&current) == expected => {
                return Err(rejected(error));
            }
            _ => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ));
            }
        },
    };
    let retired_custom_answer = expected.custom_answer.filter(|previous| {
        !durability_warning
            && previous.endpoint.auth.credential_id().is_some()
            && proposed
                .as_ref()
                .is_none_or(|next| previous.endpoint != next.endpoint)
    });
    Ok(CustomAnswerSettingsUpdate {
        saved: proposed,
        retired_api_answer: expected.api_answer.filter(|_| !durability_warning),
        retired_custom_answer,
        durability_warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings};

    #[test]
    fn closing_rejects_a_late_save_and_preserves_existing_receipts() {
        let mut late = None;
        reject_while_closing(&mut late);
        assert!(matches!(
            late,
            Some(Err(ApiAnswerSettingsFailure::Rejected(_)))
        ));

        let saved = CustomAnswerSettings::new(
            CustomAnswerEndpoint::new(
                "https://answers.example.test/v1",
                CustomAnswerAuth::new_api_key(),
            )
            .unwrap(),
            "exact-model".into(),
        )
        .unwrap();
        for receipt in [
            Ok(CustomAnswerSettingsUpdate {
                saved: Some(saved),
                retired_api_answer: None,
                retired_custom_answer: None,
                durability_warning: false,
            }),
            Err(ApiAnswerSettingsFailure::PublicationUnknown(
                "unconfirmed fixture".into(),
            )),
        ] {
            let mut pending = Some(receipt.clone());
            reject_while_closing(&mut pending);
            assert_eq!(pending, Some(receipt));
        }
    }
}
