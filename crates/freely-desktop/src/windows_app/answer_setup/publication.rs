//! Commit only the verified answer route. Hold the writer across readback so
//! cleanup never deletes the credential still referenced by the saved route.
use super::unused_key::{Retired, UnusedKey};
use super::{same_api_model, AnswerSelection};
use freely_llm::{CredentialStoreError, CredentialStoring};
use freely_storage::{ApiAnswerSettings, DesktopSettings, DesktopSettingsStore};
use std::sync::Arc;

pub(super) fn publish_answer_selection(
    store: &DesktopSettingsStore,
    current: &mut DesktopSettings,
    selection: AnswerSelection,
    expected_routes: Option<&DesktopSettings>,
    vault: impl Fn(&ApiAnswerSettings) -> Arc<dyn CredentialStoring>,
) -> anyhow::Result<Option<UnusedKey>> {
    let mut writer = store.open_writer()?;
    let mut next = store.read_existing()?;
    if expected_routes.is_some_and(|expected| !next.same_answer_routes(expected)) {
        *current = next;
        anyhow::bail!("The saved answer connection changed. Verify the current route.");
    }
    let previous_api = next.api_answer.clone();
    let previous_custom = next.custom_answer.clone();
    let candidate_vault = match selection {
        AnswerSelection::Disconnected => {
            anyhow::ensure!(
                next.custom_answer.is_none(),
                "Review the selected custom connection before disconnecting."
            );
            if next.chatgpt_answer.is_some() || next.grok_build_answer.is_some() {
                *current = next;
                anyhow::bail!("Open the selected plan's settings to disconnect the account.");
            }
            next.clear_answer_routes();
            None
        }
        AnswerSelection::Local(settings) => {
            next.select_local_answer(Some(settings))?;
            None
        }
        AnswerSelection::Api(settings, pending) => {
            next.select_api_answer(Some(settings.clone()))?;
            let stored = vault(&settings);
            let key = pending
                .load()?
                .map(zeroize::Zeroizing::new)
                .ok_or(CredentialStoreError::InvalidCredential)?;
            if let Err(error) = stored.save(&key) {
                let _ = stored.delete();
                return Err(error.into());
            }
            Some(stored)
        }
        AnswerSelection::SavedApiModel { scope, model } => {
            let Some(selected) = next
                .api_answer
                .as_mut()
                .filter(|selected| selected.same_credential(&scope))
            else {
                *current = next;
                anyhow::bail!("The saved connection changed. Reload its model catalogue.");
            };
            selected.set_model(model);
            None
        }
        AnswerSelection::VerifiedImage(scope) => {
            if !next.api_answer.as_mut().is_some_and(|selected| {
                same_api_model(selected, &scope) && selected.record_image_input_verification()
            }) {
                *current = next;
                anyhow::bail!("Review the saved connection before testing images.");
            }
            None
        }
    };

    let published = writer.save(&next);
    let committed = store.read_existing()?;
    let matches = committed.same_answer_routes(&next);
    // Only delete a candidate when locked readback proves no route references it.
    if !matches {
        if let Some(candidate) = candidate_vault {
            let still_referenced = next
                .api_answer
                .as_ref()
                .zip(committed.api_answer.as_ref())
                .is_some_and(|(candidate, selected)| candidate.same_credential(selected));
            if !still_referenced {
                let _ = candidate.delete();
            }
        }
    }
    *current = committed;
    published?;
    anyhow::ensure!(
        matches,
        "The saved answer connection could not be confirmed."
    );

    let api = previous_api
        .filter(|previous| {
            !next
                .api_answer
                .as_ref()
                .is_some_and(|selected| selected.same_credential(previous))
        })
        .filter(|previous| vault(previous).delete().is_err());
    let custom = previous_custom.filter(|previous| {
        freely_desktop::custom_answer::retire_unreferenced_custom(current, previous).is_err()
    });
    let left = api.map(Retired::Api).into_iter();
    Ok(UnusedKey::of(left.chain(custom.map(Retired::Custom))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::InMemoryCredentialStore;
    use freely_storage::ApiAnswerProvider;
    use std::sync::Mutex;

    const PREVIOUS_FIXTURE: &str = "test-previous-value";
    const CANDIDATE_FIXTURE: &str = "test-candidate-value";

    struct TestSettings {
        _directory: tempfile::TempDir,
        store: DesktopSettingsStore,
    }
    impl TestSettings {
        fn with_api(api: &ApiAnswerSettings) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let store = DesktopSettingsStore::new(directory.path());
            let mut settings = DesktopSettings::default();
            settings.select_api_answer(Some(api.clone())).unwrap();
            store.open_writer().unwrap().save(&settings).unwrap();
            Self {
                _directory: directory,
                store,
            }
        }
    }

    #[derive(Default)]
    struct TestVault(Mutex<std::collections::HashMap<String, Arc<InMemoryCredentialStore>>>);

    impl TestVault {
        fn scope(&self, settings: &ApiAnswerSettings) -> Arc<dyn CredentialStoring> {
            self.0
                .lock()
                .unwrap()
                .entry(settings.credential_id.to_string())
                .or_default()
                .clone()
        }
    }

    fn pending() -> Arc<InMemoryCredentialStore> {
        Arc::new(InMemoryCredentialStore::new(Some(
            CANDIDATE_FIXTURE.to_owned(),
        )))
    }

    #[test]
    fn invalid_selection_is_rejected_before_opening_the_candidate_vault() {
        let previous = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "existing".into());
        let candidate = ApiAnswerSettings::new(ApiAnswerProvider::Anthropic, String::new());
        let test = TestSettings::with_api(&previous);
        let vault = TestVault::default();
        vault.scope(&previous).save(PREVIOUS_FIXTURE).unwrap();
        let mut current = test.store.read_existing().unwrap();

        assert!(publish_answer_selection(
            &test.store,
            &mut current,
            AnswerSelection::Api(candidate.clone(), pending()),
            None,
            |_| panic!("an invalid selection must not access the vault"),
        )
        .is_err());

        assert_eq!(current.api_answer, Some(previous.clone()));
        assert_eq!(
            test.store.read_existing().unwrap().api_answer,
            Some(previous.clone())
        );
        assert_eq!(
            vault.scope(&previous).load().unwrap().as_deref(),
            Some(PREVIOUS_FIXTURE)
        );
        assert!(vault.scope(&candidate).load().unwrap().is_none());
    }

    #[test]
    fn a_named_api_result_cannot_replace_a_new_custom_route() {
        use freely_storage::{CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings};

        let previous = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "older".into());
        let test = TestSettings::with_api(&previous);
        let expected = test.store.read_existing().unwrap();
        let mut current = expected.clone();
        let mut changed = expected.clone();
        let endpoint =
            CustomAnswerEndpoint::new("https://speech.invalid/Team/v1/", CustomAnswerAuth::None)
                .unwrap();
        changed
            .select_custom_answer(Some(
                CustomAnswerSettings::new(endpoint, "Exact-Model".into()).unwrap(),
            ))
            .unwrap();
        test.store.open_writer().unwrap().save(&changed).unwrap();

        let candidate = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "stale".into());
        assert!(publish_answer_selection(
            &test.store,
            &mut current,
            AnswerSelection::Api(candidate, pending()),
            Some(&expected),
            |_| panic!("obsolete probe must not access any vault"),
        )
        .is_err());
        assert_eq!(current, changed);
        assert_eq!(test.store.read_existing().unwrap(), changed);
    }

    #[test]
    fn a_generic_disconnect_cannot_bypass_plan_account_retirement() {
        for chatgpt in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let store = DesktopSettingsStore::new(directory.path());
            let mut saved = DesktopSettings::default();
            if chatgpt {
                let mut metadata =
                    freely_storage::ChatGptPlanMetadata::new(uuid::Uuid::new_v4()).unwrap();
                let pending = freely_storage::ChatGptPendingRegistration {
                    account_id: uuid::Uuid::new_v4(),
                    issued_client_id: "fixture-client".into(),
                };
                metadata.set_pending_registration(pending.clone()).unwrap();
                metadata
                    .finish_pending_registration(&pending, "fixture-subject".into())
                    .unwrap();
                saved.chatgpt = Some(metadata);
                saved
                    .select_chatgpt_answer(Some(freely_storage::ChatGptPlanAnswerSettings {
                        account_id: pending.account_id,
                        model_slug: "fixture".into(),
                    }))
                    .unwrap();
            } else {
                saved
                    .select_grok_build_answer(Some(freely_storage::GrokBuildAnswerSettings {
                        model: "grok-4.7".into(),
                    }))
                    .unwrap();
            }
            store.open_writer().unwrap().save(&saved).unwrap();
            let mut observed = saved.clone();
            assert!(publish_answer_selection(
                &store,
                &mut observed,
                AnswerSelection::Disconnected,
                Some(&saved),
                |_| panic!("plan retirement does not own any API key")
            )
            .is_err());
            assert_eq!(store.read_existing().unwrap(), saved);
        }
    }

    #[test]
    fn replacement_and_disconnect_retire_old_vault_scopes_after_publication() {
        let previous = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "existing".into());
        let candidate = ApiAnswerSettings::new(ApiAnswerProvider::Gemini, "models/selected".into());
        let test = TestSettings::with_api(&previous);
        let vault = TestVault::default();
        vault.scope(&previous).save(PREVIOUS_FIXTURE).unwrap();
        let mut current = test.store.read_existing().unwrap();

        let cleanup = publish_answer_selection(
            &test.store,
            &mut current,
            AnswerSelection::Api(candidate.clone(), pending()),
            None,
            |settings| vault.scope(settings),
        )
        .unwrap();
        assert!(cleanup.is_none());
        assert_eq!(current.api_answer, Some(candidate.clone()));
        assert_eq!(
            test.store.read_existing().unwrap().api_answer,
            Some(candidate.clone())
        );
        assert!(vault.scope(&previous).load().unwrap().is_none());
        assert_eq!(
            vault.scope(&candidate).load().unwrap().as_deref(),
            Some(CANDIDATE_FIXTURE)
        );
        let settings_json = std::fs::read_to_string(test.store.file_path()).unwrap();
        assert!(!settings_json.contains(CANDIDATE_FIXTURE));
        assert!(!settings_json.contains(PREVIOUS_FIXTURE));

        publish_answer_selection(
            &test.store,
            &mut current,
            AnswerSelection::Disconnected,
            None,
            |settings| vault.scope(settings),
        )
        .unwrap();
        let committed = test.store.read_existing().unwrap();
        assert!(committed.local_answer.is_none() && committed.api_answer.is_none());
        assert!(vault.scope(&candidate).load().unwrap().is_none());
    }

    #[test]
    fn updating_the_selected_api_model_keeps_its_existing_vault_scope() {
        let previous = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "existing".into());
        let test = TestSettings::with_api(&previous);
        let mut current = test.store.read_existing().unwrap();
        let mut expected = previous.clone();
        expected.set_model("exact/new-model".into());

        let cleanup = publish_answer_selection(
            &test.store,
            &mut current,
            AnswerSelection::SavedApiModel {
                scope: previous,
                model: expected.model.clone(),
            },
            None,
            |_| panic!("a model-only update must leave the vault alone"),
        )
        .unwrap();

        assert!(cleanup.is_none());
        assert_eq!(current.api_answer, Some(expected.clone()));
        assert_eq!(
            test.store.read_existing().unwrap().api_answer,
            Some(expected)
        );
    }

    #[test]
    fn a_model_only_update_rejects_stale_provider_or_credential_id() {
        let committed = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "committed".into());
        let test = TestSettings::with_api(&committed);
        let mut wrong_provider = committed.clone();
        wrong_provider.provider = ApiAnswerProvider::Anthropic;
        for stale in [
            wrong_provider,
            ApiAnswerSettings::new(committed.provider, "older".into()),
        ] {
            let mut current = test.store.read_existing().unwrap();
            current.api_answer = Some(stale.clone());

            assert!(publish_answer_selection(
                &test.store,
                &mut current,
                AnswerSelection::SavedApiModel {
                    scope: stale,
                    model: "unexpected".into()
                },
                None,
                |_| panic!("an obsolete update must leave the vault alone"),
            )
            .is_err());
            assert_eq!(current.api_answer, Some(committed.clone()));
            assert_eq!(
                test.store.read_existing().unwrap().api_answer,
                Some(committed.clone())
            );
        }
    }

    #[test]
    fn image_proof_updates_only_the_exact_saved_responses_model() {
        for provider in [ApiAnswerProvider::OpenAi, ApiAnswerProvider::Xai] {
            check_image_proof_update(provider);
        }
    }

    fn check_image_proof_update(provider: ApiAnswerProvider) {
        let saved = ApiAnswerSettings::new(provider, "Exact/Model".into());
        let test = TestSettings::with_api(&saved);
        let mut current = test.store.read_existing().unwrap();

        let mut wrong_case = saved.clone();
        wrong_case.set_model("exact/model".into());
        let mut wrong_provider = saved.clone();
        wrong_provider.provider = if provider == ApiAnswerProvider::OpenAi {
            ApiAnswerProvider::Xai
        } else {
            ApiAnswerProvider::OpenAi
        };
        let replaced_key = ApiAnswerSettings::new(saved.provider, saved.model.clone());
        for stale in [wrong_case, wrong_provider, replaced_key] {
            assert!(publish_answer_selection(
                &test.store,
                &mut current,
                AnswerSelection::VerifiedImage(stale),
                None,
                |_| panic!("image verification must leave the vault alone"),
            )
            .is_err());
            assert_eq!(current.api_answer.as_ref(), Some(&saved));
            assert_eq!(
                test.store.read_existing().unwrap().api_answer,
                Some(saved.clone())
            );
        }

        let cleanup = publish_answer_selection(
            &test.store,
            &mut current,
            AnswerSelection::VerifiedImage(saved.clone()),
            None,
            |_| panic!("image verification must leave the vault alone"),
        )
        .unwrap();
        assert!(cleanup.is_none());
        let persisted = test.store.read_existing().unwrap();
        assert_eq!(persisted, current);
        let verified = persisted.api_answer.as_ref().unwrap();
        assert!(same_api_model(verified, &saved));
        assert!(verified.image_input_verified());
    }
}
