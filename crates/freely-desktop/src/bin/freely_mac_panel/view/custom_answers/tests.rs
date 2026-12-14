use super::*;
use freely_storage::DesktopSettings;

#[test]
fn test_confirmation_is_single_use_and_pins_the_exact_model_and_endpoint() {
    let endpoint =
        CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::None).unwrap();
    let settings = CustomAnswerSettings::new(endpoint.clone(), "Vendor/Exact-ID".into()).unwrap();
    let mut panel = CustomAnswers::new(None);
    panel.revision = 10;
    panel.status = Status::Reviewing(Box::new(Review {
        route: PreparedRoute {
            endpoint,
            key: None,
        },
        settings: settings.clone(),
    }));
    assert!(panel.take_review(9).is_none());
    let review = panel.take_review(10).unwrap();
    assert_eq!(review.settings, settings);
    assert_eq!(review.route.endpoint, settings.endpoint);
    assert!(panel.take_review(10).is_none());
}

#[test]
fn hide_waits_for_a_save_receipt_only_after_submission() {
    let endpoint =
        CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::new_api_key())
            .unwrap();
    let settings = CustomAnswerSettings::new(endpoint.clone(), "exact-model".into()).unwrap();
    for staged in [None, Some(endpoint)] {
        let mut panel = CustomAnswers::new(None);
        panel.expected = Some(AnswerRouteSelection::from_settings(
            &DesktopSettings::default(),
        ));
        panel.status = Status::Verifying;
        assert!(!panel.awaiting_save_receipt());
        assert!(panel.begin_save(Some(settings.clone()), staged).is_some());
        assert!(panel.awaiting_save_receipt());
    }
}

#[test]
fn a_closing_save_deletes_its_staged_key_only_on_definite_rejection() {
    let endpoint =
        CustomAnswerEndpoint::new("https://answer.example/v1", CustomAnswerAuth::new_api_key())
            .unwrap();
    let staged = Some(&endpoint);
    let committed = CustomAnswerSettings::new(endpoint.clone(), "exact-model".into()).unwrap();
    for result in [
        Err(ApiAnswerSettingsFailure::Rejected(
            "Panel is closing".into(),
        )),
        Err(ApiAnswerSettingsFailure::SelectionChanged),
    ] {
        assert_eq!(rejected_staged_key(staged, &result), staged);
        assert!(rejected_staged_key(None, &result).is_none());
    }
    for result in [
        Ok(CustomAnswerSettingsUpdate {
            saved: Some(committed.clone()),
            retired_api_answer: None,
            retired_custom_answer: None,
            durability_warning: false,
        }),
        Ok(CustomAnswerSettingsUpdate {
            saved: Some(committed),
            retired_api_answer: None,
            retired_custom_answer: None,
            durability_warning: true,
        }),
        Err(ApiAnswerSettingsFailure::PublicationUnknown(
            "fixture".into(),
        )),
    ] {
        assert!(rejected_staged_key(staged, &result).is_none());
    }
}
