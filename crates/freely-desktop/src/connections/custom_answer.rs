use freely_llm::{
    desktop_api_credential_store, desktop_custom_answer_credential_store, validate_credential,
    CredentialStoreError, CredentialStoring, CustomAnswerConnection, LlmError,
};
use freely_storage::{
    ApiAnswerSettings, CustomAnswerEndpoint, CustomAnswerSettings, DesktopSettings,
    DesktopSettingsStore, DesktopSettingsWriter, PreferencesError,
};
use std::path::PathBuf;
use thiserror::Error;
use zeroize::Zeroizing;

#[derive(Debug, Error)]
pub enum DesktopCustomAnswerError {
    #[error(transparent)]
    Settings(#[from] PreferencesError),
    #[error(transparent)]
    Connection(#[from] LlmError),
    #[error(transparent)]
    Credential(#[from] CredentialStoreError),
    #[error("The answer connection changed. Reload settings and verify the current choice.")]
    SelectionChanged,
    #[error("Reload answer settings to confirm the saved custom endpoint.")]
    ReloadRequired,
    #[error("The selection could not be saved and its newly staged key could not be removed.")]
    CredentialCleanupFailed,
}

/// A successful sample tied to the settings path, baseline and verified key.
/// The proof remains in the setup process until the user admits publication.
pub struct VerifiedCustomAnswer {
    settings_path: PathBuf,
    baseline: DesktopSettings,
    selection: CustomAnswerSettings,
    new_key: Option<Zeroizing<String>>,
}

pub struct CustomAnswerCommit {
    pub settings: DesktopSettings,
    pub retired_api: Option<ApiAnswerSettings>,
    pub retired_custom: Option<CustomAnswerSettings>,
}

/// Retire only the credential scopes displaced by a confirmed selection. Recheck
/// under the writer lock in case another settings window has selected one again.
pub fn retire_displaced_credentials(
    store: &DesktopSettingsStore,
    retired_api: Option<ApiAnswerSettings>,
    retired_custom: Option<CustomAnswerSettings>,
) -> anyhow::Result<()> {
    retire_with(store, retired_api, retired_custom, |prior| {
        desktop_api_credential_store(prior).delete()
    })
}

fn retire_with(
    store: &DesktopSettingsStore,
    retired_api: Option<ApiAnswerSettings>,
    retired_custom: Option<CustomAnswerSettings>,
    delete_api: impl FnOnce(&ApiAnswerSettings) -> Result<(), CredentialStoreError>,
) -> anyhow::Result<()> {
    if retired_api.is_none() && retired_custom.is_none() {
        return Ok(());
    }
    let _writer = store.open_writer()?;
    let committed = store.read_existing()?;
    let api_result = retired_api
        .filter(|prior| {
            committed
                .api_answer
                .as_ref()
                .is_none_or(|current| !current.same_credential(prior))
        })
        .as_ref()
        .map_or(Ok(()), delete_api);
    let custom_result = retired_custom.as_ref().map_or(Ok(()), |prior| {
        retire_unreferenced_custom(&committed, prior)
    });
    api_result.and(custom_result)?;
    Ok(())
}

pub fn retire_unreferenced_custom(
    committed: &DesktopSettings,
    retired: &CustomAnswerSettings,
) -> Result<(), CredentialStoreError> {
    if committed
        .custom_answer
        .as_ref()
        .is_some_and(|active| active.endpoint == retired.endpoint)
    {
        return Ok(());
    }
    if let Some(vault) = desktop_custom_answer_credential_store(&retired.endpoint) {
        vault.delete()?;
    }
    Ok(())
}

/// Run only after the caller confirms the exact destination and possible charges.
pub async fn verify_custom_answer(
    store: &DesktopSettingsStore,
    expected: &DesktopSettings,
    endpoint: &CustomAnswerEndpoint,
    model: &str,
    new_key: Option<String>,
) -> Result<VerifiedCustomAnswer, DesktopCustomAnswerError> {
    // A cancelled probe or a stale settings snapshot must release the entered
    // key even if the candidate never reaches the native credential store.
    let new_key = new_key.map(Zeroizing::new);
    let baseline = store.read_existing()?;
    if !expected.same_answer_routes(&baseline) {
        return Err(DesktopCustomAnswerError::SelectionChanged);
    }
    let reuses_endpoint = baseline
        .custom_answer
        .as_ref()
        .is_some_and(|answer| &answer.endpoint == endpoint);
    let new_key = new_key
        .map(|key| {
            let trimmed = validate_credential(&key)?;
            Ok::<_, CredentialStoreError>(if trimmed.len() == key.len() {
                key
            } else {
                Zeroizing::new(trimmed.to_owned())
            })
        })
        .transpose()?;
    let connection = match new_key.as_deref() {
        Some(key) if !reuses_endpoint => CustomAnswerConnection::with_api_key(endpoint, key)?,
        None if endpoint.auth.credential_id().is_none() || reuses_endpoint => {
            CustomAnswerConnection::new(endpoint, desktop_custom_answer_credential_store(endpoint))?
        }
        _ => return Err(DesktopCustomAnswerError::SelectionChanged),
    };
    let selection = connection.verify(model).await?;
    Ok(VerifiedCustomAnswer {
        settings_path: store.file_path().to_path_buf(),
        baseline,
        selection,
        new_key,
    })
}

pub fn commit_verified_custom_answer(
    store: &DesktopSettingsStore,
    proof: VerifiedCustomAnswer,
) -> Result<CustomAnswerCommit, DesktopCustomAnswerError> {
    if proof.settings_path != store.file_path() {
        return Err(DesktopCustomAnswerError::SelectionChanged);
    }
    let mut writer = store.open_writer()?;
    let current = store.read_existing()?;
    if !proof.baseline.same_answer_routes(&current) {
        return Err(DesktopCustomAnswerError::SelectionChanged);
    }

    let mut intended = current.clone();
    intended.select_custom_answer(Some(proof.selection.clone()))?;
    let created_key = if let Some(key) = proof.new_key {
        let vault = desktop_custom_answer_credential_store(&proof.selection.endpoint)
            .ok_or(CredentialStoreError::InvalidCredential)?;
        match vault.load()?.map(Zeroizing::new) {
            Some(previous) if previous != key => {
                return Err(DesktopCustomAnswerError::SelectionChanged)
            }
            Some(_) => None,
            None => {
                vault.save(&key)?;
                Some(vault)
            }
        }
    } else {
        None
    };
    let result = publish(&mut writer, store, &current, &intended);
    if matches!(&result, Err(DesktopCustomAnswerError::Settings(_))) {
        if let Some(vault) = created_key {
            vault
                .delete()
                .map_err(|_| DesktopCustomAnswerError::CredentialCleanupFailed)?;
        }
    }
    let settings = result?;
    let retired_custom = current.custom_answer.filter(|answer| {
        answer.endpoint != proof.selection.endpoint
            && answer.endpoint.auth.credential_id().is_some()
    });
    Ok(CustomAnswerCommit {
        settings,
        retired_api: current.api_answer,
        retired_custom,
    })
}

pub fn disconnect_custom_answer(
    store: &DesktopSettingsStore,
    expected: &CustomAnswerSettings,
) -> Result<CustomAnswerCommit, DesktopCustomAnswerError> {
    let mut writer = store.open_writer()?;
    let current = store.read_existing()?;
    if current.custom_answer.as_ref() != Some(expected) {
        return Err(DesktopCustomAnswerError::SelectionChanged);
    }
    let mut intended = current.clone();
    intended.select_custom_answer(None)?;
    let settings = publish(&mut writer, store, &current, &intended)?;
    Ok(CustomAnswerCommit {
        settings,
        retired_api: None,
        retired_custom: current
            .custom_answer
            .filter(|answer| answer.endpoint.auth.credential_id().is_some()),
    })
}

fn publish(
    writer: &mut DesktopSettingsWriter<'_>,
    store: &DesktopSettingsStore,
    previous: &DesktopSettings,
    intended: &DesktopSettings,
) -> Result<DesktopSettings, DesktopCustomAnswerError> {
    let save = writer.save(intended);
    let current = store
        .read_existing()
        .map_err(|_| DesktopCustomAnswerError::ReloadRequired)?;
    match save {
        Ok(()) if intended.same_answer_routes(&current) => Ok(current),
        Err(error) if previous.same_answer_routes(&current) => Err(error.into()),
        _ => Err(DesktopCustomAnswerError::ReloadRequired),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{ApiAnswerProvider, CustomAnswerAuth};

    #[test]
    fn delayed_cleanup_preserves_a_reselected_key_even_after_a_model_change() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let retired = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "old-model".into());
        let mut new_model = retired.clone();
        new_model.set_model("next-model".into());
        let mut settings = DesktopSettings::default();
        settings.api_answer = Some(new_model);
        store.open_writer().unwrap().save(&settings).unwrap();

        let key = freely_llm::InMemoryCredentialStore::new(Some("synthetic".into()));
        let remove = |scope: &ApiAnswerSettings| {
            assert_eq!(scope, &retired);
            key.delete()
        };
        retire_with(&store, Some(retired.clone()), None, remove).unwrap();
        assert!(key.load().unwrap().is_some());

        settings.api_answer = None;
        store.open_writer().unwrap().save(&settings).unwrap();
        retire_with(&store, Some(retired.clone()), None, remove).unwrap();
        assert!(key.load().unwrap().is_none());
    }

    #[test]
    fn a_verified_custom_route_can_only_publish_against_its_reviewed_selection() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut baseline = DesktopSettings::default();
        let previous = CustomAnswerSettings::new(
            CustomAnswerEndpoint::new(
                "https://fixture.invalid/previous/v1",
                CustomAnswerAuth::new_api_key(),
            )
            .unwrap(),
            "previous-model".into(),
        )
        .unwrap();
        baseline
            .select_custom_answer(Some(previous.clone()))
            .unwrap();
        store.open_writer().unwrap().save(&baseline).unwrap();
        let next = CustomAnswerSettings::new(
            CustomAnswerEndpoint::new("https://fixture.invalid/current/v1", CustomAnswerAuth::None)
                .unwrap(),
            "exact-fixture".into(),
        )
        .unwrap();
        let proof = || VerifiedCustomAnswer {
            settings_path: store.file_path().to_path_buf(),
            baseline: baseline.clone(),
            selection: next.clone(),
            new_key: None,
        };
        let mut newer = DesktopSettings::default();
        newer.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::Xai,
            "other".into(),
        ));
        store.open_writer().unwrap().save(&newer).unwrap();
        assert!(matches!(
            commit_verified_custom_answer(&store, proof()),
            Err(DesktopCustomAnswerError::SelectionChanged)
        ));
        assert_eq!(store.read_existing().unwrap(), newer);

        store.open_writer().unwrap().save(&baseline).unwrap();
        let committed = commit_verified_custom_answer(&store, proof()).unwrap();
        assert_eq!(committed.settings.custom_answer, Some(next.clone()));
        assert_eq!(committed.retired_custom, Some(previous.clone()));
        assert_eq!(
            store.read_existing().unwrap().custom_answer,
            Some(next.clone())
        );
        assert!(matches!(
            disconnect_custom_answer(&store, &previous),
            Err(DesktopCustomAnswerError::SelectionChanged)
        ));
        assert!(disconnect_custom_answer(&store, &next)
            .unwrap()
            .settings
            .custom_answer
            .is_none());
    }
}
