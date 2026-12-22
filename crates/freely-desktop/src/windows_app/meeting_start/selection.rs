//! Revalidate the exact route the user saw before either starting capture
//! or accepting the result of an asynchronous plan check.
use super::localized;
use crate::windows_app::speech_setup::SpeechConsent;
use anyhow::{ensure, Result};
use freely_storage::DesktopSettings;

pub(super) const SPEECH_CHANGED: (&str, &str) = (
    "Transcription settings changed. Review them and start the meeting again.",
    "Настройки расшифровки изменились. Проверьте их и начните встречу снова.",
);

pub(super) fn validate(
    expected: &DesktopSettings,
    selected: &DesktopSettings,
    consent: Option<&SpeechConsent>,
    transcription_only: bool,
) -> Result<()> {
    let language = selected.interface_language;
    if !transcription_only {
        ensure!(
            same_chatgpt_selection(expected, selected),
            "{}",
            localized(
                language,
                "The ChatGPT account or model changed. Review AI answers and start the meeting again.",
                "Аккаунт или модель ChatGPT изменились. Проверьте ответы ИИ и начните встречу снова.",
            )
        );
        ensure!(
            same_grok_build_selection(expected, selected),
            "{}",
            localized(
                language,
                "The Grok Build model changed. Review AI answers and start the meeting again.",
                "Модель Grok Build изменилась. Проверьте ответы ИИ и начните встречу снова.",
            )
        );
        ensure!(
            expected.custom_answer == selected.custom_answer,
            "{}",
            localized(
                language,
                "Your custom server changed. Check AI answers, then start the meeting again.",
                "Настройки вашего сервера изменились. Проверьте ответы ИИ и начните встречу снова.",
            )
        );
        ensure!(
            same_answer_start_selection(expected, selected),
            "{}",
            localized(
                language,
                "The answer settings changed. Review them and start again.",
                "Настройки ответов изменились. Проверьте их и начните встречу снова.",
            )
        );
    }
    ensure!(
        same_speech_selection(expected, selected)
            && consent.is_none_or(|approved| approved.matches(selected)),
        "{}",
        localized(language, SPEECH_CHANGED.0, SPEECH_CHANGED.1)
    );
    Ok(())
}

fn same_chatgpt_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    let Some(selection) = expected.chatgpt_answer.as_ref() else {
        return committed.chatgpt_answer.is_none();
    };
    if committed.chatgpt_answer.as_ref() != Some(selection) {
        return false;
    }
    expected
        .chatgpt
        .as_ref()
        .zip(committed.chatgpt.as_ref())
        .is_some_and(|(expected, committed)| {
            expected.host_id() == committed.host_id()
                && expected
                    .account(selection.account_id)
                    .is_some_and(|account| committed.account(selection.account_id) == Some(account))
        })
}

fn same_speech_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    expected.preferences.audio == committed.preferences.audio
        && expected.cloud_speech == committed.cloud_speech
        && (committed.cloud_speech.is_some() || expected.local_speech == committed.local_speech)
}

fn same_answer_start_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    expected.same_answer_routes(committed)
        && expected.preferences.ai == committed.preferences.ai
        && expected.preferences.selected_profile() == committed.preferences.selected_profile()
}

fn same_grok_build_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    expected.grok_build_answer == committed.grok_build_answer
        && (committed.grok_build_answer.is_none()
            || expected.preferences.ai == committed.preferences.ai)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::DesktopLocalSpeechModel;
    use freely_storage::{
        ChatGptPendingRegistration, ChatGptPlanAnswerSettings, ChatGptPlanMetadata,
    };
    use uuid::Uuid;

    #[test]
    fn a_meeting_rejects_an_answer_route_policy_or_selected_preset_change() {
        use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, UserProfile};

        let mut expected = DesktopSettings::default();
        expected.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "reviewed-model".into(),
        ));
        let profile = UserProfile::new("Meeting profile");
        expected.preferences.selected_profile_id = Some(profile.id);
        expected.preferences.profiles.push(profile);
        assert!(same_answer_start_selection(&expected, &expected.clone()));

        let mut destination = expected.clone();
        destination.api_answer.as_mut().unwrap().model = "another-model".into();
        assert!(!same_answer_start_selection(&expected, &destination));

        let mut automatic = expected.clone();
        automatic.preferences.ai.automatic_answers = !expected.preferences.ai.automatic_answers;
        assert!(!same_answer_start_selection(&expected, &automatic));

        let mut instructions = expected.clone();
        instructions.preferences.profiles[0].custom_instructions = "Use another scope.".into();
        assert!(!same_answer_start_selection(&expected, &instructions));
    }

    fn plan_settings(host: Uuid, account_id: Uuid, subject: &str) -> DesktopSettings {
        let registration = ChatGptPendingRegistration {
            account_id,
            issued_client_id: "fixture-client".into(),
        };
        let mut metadata = ChatGptPlanMetadata::new(host).unwrap();
        metadata
            .set_pending_registration(registration.clone())
            .unwrap();
        metadata
            .finish_pending_registration(&registration, subject.into())
            .unwrap();
        let mut settings = DesktopSettings::default();
        settings.chatgpt = Some(metadata);
        settings
            .select_chatgpt_answer(Some(ChatGptPlanAnswerSettings {
                account_id,
                model_slug: "exact-plan-model".into(),
            }))
            .unwrap();
        settings
    }

    #[test]
    fn plan_start_rejects_model_identity_and_billing_route_changes() {
        let host = Uuid::new_v4();
        let account = Uuid::new_v4();
        let expected = plan_settings(host, account, "fixture-subject");
        assert!(same_chatgpt_selection(&expected, &expected.clone()));

        let mut changed_model = expected.clone();
        changed_model.chatgpt_answer.as_mut().unwrap().model_slug = "different".into();
        let changed_subject = plan_settings(host, account, "different-subject");
        let changed_installation = plan_settings(Uuid::new_v4(), account, "fixture-subject");
        let changed_account = plan_settings(host, Uuid::new_v4(), "fixture-subject");
        let mut api_route = expected.clone();
        api_route.select_chatgpt_answer(None).unwrap();
        api_route.api_answer = Some(freely_storage::ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::OpenAi,
            "fallback-api-model".into(),
        ));

        for stale in [
            changed_model,
            changed_subject,
            changed_installation,
            changed_account,
            api_route,
        ] {
            assert!(!same_chatgpt_selection(&expected, &stale));
        }
    }

    #[test]
    fn plan_start_pins_the_exact_local_model_for_local_speech_only() {
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

        let parakeet = DesktopSettings::default();
        let mut original = parakeet.clone();
        original.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-large-v3-turbo".into(),
        };
        let mut quantized = original.clone();
        quantized.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-large-v3-turbo-q5_0".into(),
        };

        assert!(same_speech_selection(&original, &original.clone()));
        assert!(!same_speech_selection(&parakeet, &original));
        assert!(!same_speech_selection(&original, &quantized));

        original.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        assert!(!same_speech_selection(&original, &quantized));
        quantized.cloud_speech = original.cloud_speech.clone();
        assert!(same_speech_selection(&original, &quantized));
    }

    #[test]
    fn grok_start_requires_the_exact_saved_model_and_ai_preferences() {
        use freely_storage::GrokBuildAnswerSettings;

        let disconnected = DesktopSettings::default();
        let mut expected = disconnected.clone();
        expected
            .select_grok_build_answer(Some(GrokBuildAnswerSettings {
                model: "grok-4.7".into(),
            }))
            .unwrap();
        assert!(same_grok_build_selection(&expected, &expected.clone()));
        assert!(!same_grok_build_selection(&expected, &disconnected));

        let mut changed = expected.clone();
        changed.grok_build_answer.as_mut().unwrap().model = "grok-4.6".into();
        assert!(!same_grok_build_selection(&expected, &changed));

        let mut changed = expected.clone();
        changed.preferences.ai.normal_output_tokens += 1;
        assert!(!same_grok_build_selection(&expected, &changed));
    }

    #[test]
    fn transcription_only_ignores_answer_changes_but_never_reuses_speech_consent() {
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
        let expected = plan_settings(Uuid::new_v4(), Uuid::new_v4(), "old-account");
        let mut changed = expected.clone();
        changed.clear_answer_routes();
        assert!(validate(&expected, &changed, None, false).is_err());
        assert!(validate(&expected, &changed, None, true).is_ok());

        changed.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        assert!(validate(&expected, &changed, None, true).is_err());
        let consent = SpeechConsent {
            settings: changed.cloud_speech.clone().unwrap(),
            audio: changed.preferences.audio.clone(),
        };
        assert!(validate(&changed, &changed, Some(&consent), true).is_ok());
        let mut other = changed;
        other.preferences.audio.microphone_enabled = !other.preferences.audio.microphone_enabled;
        assert!(validate(&other, &other, Some(&consent), true).is_err());
    }
}
