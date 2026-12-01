use super::{AnswerSetup, AnswerSource, CustomAuthChoice, Probe, ResultValue};
use crate::windows_app::{Desktop, SetupWindow};
use anyhow::Context as _;
use freely_desktop::custom_answer::{
    commit_verified_custom_answer, disconnect_custom_answer as disconnect_saved_custom_answer,
    verify_custom_answer, CustomAnswerCommit, DesktopCustomAnswerError, VerifiedCustomAnswer,
};
use freely_llm::{
    desktop_api_credential_store, desktop_custom_answer_credential_store, CredentialStoreError,
    CredentialStoring, CustomAnswerConnection, InMemoryCredentialStore,
};
use freely_storage::{
    CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings, DesktopSettings,
    DesktopSettingsStore,
};
use gpui::{App, Context};
use std::sync::Arc;
use zeroize::Zeroizing;

#[derive(Clone)]
pub(super) struct CustomProbeScope {
    endpoint: CustomAnswerEndpoint,
    fresh_key: Option<Arc<InMemoryCredentialStore>>,
    expected: Arc<DesktopSettings>,
}

impl CustomProbeScope {
    fn fresh_key(&self) -> Result<Option<String>, CredentialStoreError> {
        self.fresh_key
            .as_ref()
            .map(|vault| vault.load()?.ok_or(CredentialStoreError::InvalidCredential))
            .transpose()
    }

    fn connection(&self) -> Result<CustomAnswerConnection, String> {
        let key = self
            .fresh_key()
            .map_err(|error| error.to_string())?
            .map(Zeroizing::new);
        let connection = if let Some(key) = key.as_ref() {
            CustomAnswerConnection::with_api_key(&self.endpoint, key)
        } else {
            CustomAnswerConnection::new(
                &self.endpoint,
                desktop_custom_answer_credential_store(&self.endpoint),
            )
        };
        connection.map_err(|error| error.to_string())
    }
}

impl AnswerSetup {
    pub(in crate::windows_app) fn canonical_custom_base(&self, cx: &App) -> Option<String> {
        CustomAnswerEndpoint::new(self.address.read(cx).value(), CustomAnswerAuth::None)
            .ok()
            .map(|endpoint| endpoint.base_url)
    }

    pub(in crate::windows_app) fn custom_test_destination(&self) -> Option<String> {
        self.custom_scope
            .as_ref()?
            .endpoint
            .parsed_base()?
            .join("chat/completions")
            .ok()
            .map(|url| url.to_string())
    }

    pub(in crate::windows_app) fn has_staged_custom_key(&self) -> bool {
        self.custom_scope
            .as_ref()
            .is_some_and(|scope| scope.fresh_key.is_some())
    }

    pub(in crate::windows_app) fn can_reuse_custom_key(
        &self,
        settings: &DesktopSettings,
        cx: &App,
    ) -> bool {
        self.custom_auth == Some(CustomAuthChoice::ApiKey)
            && saved_key_scope(settings, self.address.read(cx).value()).is_some()
    }

    fn custom_probe_scope(
        &mut self,
        expected: DesktopSettings,
        address: &str,
        cx: &mut Context<SetupWindow>,
    ) -> anyhow::Result<CustomProbeScope> {
        let authentication = self
            .custom_auth
            .context("Choose authentication for the custom server.")?;
        let canonical = CustomAnswerEndpoint::new(address, CustomAnswerAuth::None)?;
        let key = self
            .key
            .update(cx, |key, cx| key.take_secret(cx))
            .map(Zeroizing::new);
        let (endpoint, fresh_key) = match (authentication, key) {
            (CustomAuthChoice::NoAuth, None) => (canonical, None),
            (CustomAuthChoice::ApiKey, Some(key)) => {
                let endpoint = CustomAnswerEndpoint::new(
                    &canonical.base_url,
                    CustomAnswerAuth::new_api_key(),
                )?;
                let key = freely_llm::validate_credential(&key)?.to_owned();
                (
                    endpoint,
                    Some(Arc::new(InMemoryCredentialStore::new(Some(key)))),
                )
            }
            (CustomAuthChoice::ApiKey, None) => {
                if let Some(scope) = self
                    .custom_scope
                    .as_ref()
                    .filter(|scope| scope.fresh_key.is_some())
                {
                    anyhow::ensure!(
                        scope.endpoint.base_url == canonical.base_url
                            && scope.endpoint.auth.credential_id().is_some()
                            && scope.expected.same_answer_routes(&expected),
                        "The custom connection changed. Re-enter its API key."
                    );
                    (scope.endpoint.clone(), scope.fresh_key.clone())
                } else {
                    let saved = saved_key_scope(&expected, address)
                        .context("Enter the API key for this exact custom server.")?;
                    (saved, None)
                }
            }
            (CustomAuthChoice::NoAuth, Some(_)) => {
                anyhow::bail!("Clear the API key for a connection without authentication.")
            }
        };
        Ok(CustomProbeScope {
            endpoint,
            fresh_key,
            expected: Arc::new(expected),
        })
    }
}

fn saved_key_scope(settings: &DesktopSettings, address: &str) -> Option<CustomAnswerEndpoint> {
    let saved = &settings.custom_answer.as_ref()?.endpoint;
    saved.auth.credential_id()?;
    let current = CustomAnswerEndpoint::new(address, saved.auth.clone()).ok()?;
    (current == *saved).then_some(current)
}

impl SetupWindow {
    pub(in crate::windows_app) fn choose_custom_answer_auth(
        &mut self,
        auth: CustomAuthChoice,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(editor) = self.answer_setup.as_mut().filter(|editor| {
            editor.source == AnswerSource::Custom && editor.custom_auth != Some(auth)
        }) {
            editor.clear();
            editor.custom_auth = Some(auth);
            editor.key.update(cx, |key, cx| key.set(String::new(), cx));
            cx.notify();
        }
    }

    pub(super) fn load_custom_answer_models(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self
            .desktop
            .as_ref()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.source == AnswerSource::Custom && editor.probing.is_none())
        else {
            return;
        };
        let address = editor.address.read(cx).value().to_owned();
        if editor.observed_address != address {
            editor.observed_address = address;
            editor.clear();
            editor.key.update(cx, |key, cx| key.set(String::new(), cx));
            editor.error =
                Some("The server changed. Review the address and authentication.".into());
            cx.notify();
            return;
        }
        let scope = match desktop
            .settings_store
            .read_existing()
            .map_err(anyhow::Error::from)
            .and_then(|expected| {
                anyhow::ensure!(
                    expected.same_answer_routes(&desktop.settings),
                    "The saved answer connection changed. Reopen these settings and try again."
                );
                editor.custom_probe_scope(expected, &address, cx)
            }) {
            Ok(scope) => scope,
            Err(error) => {
                editor.clear();
                editor.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        editor.custom_scope = Some(scope.clone());
        editor.custom_model = None;
        editor.models = None;
        editor.page = 0;
        editor.start_probe(
            &desktop.runtime,
            Probe::Catalog,
            Some(address),
            None,
            async move {
                let connection = scope.connection()?;
                let models = connection
                    .models()
                    .await
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>(ResultValue::Models(models))
            },
            cx,
        );
    }

    pub(super) fn review_custom_answer_model(&mut self, model: &str, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(editor) = self.answer_setup.as_mut().filter(|editor| {
            editor.source == AnswerSource::Custom
                && editor.probing.is_none()
                && editor.custom_scope.is_some()
                && editor
                    .models
                    .as_ref()
                    .is_some_and(|models| models.iter().any(|item| item == model))
        }) {
            editor.custom_model = Some(model.to_owned());
            editor.error = None;
            cx.notify();
        }
    }

    pub(in crate::windows_app) fn cancel_custom_answer_test(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing.is_none())
        {
            editor.custom_model = None;
            cx.notify();
        }
    }

    pub(in crate::windows_app) fn confirm_custom_answer_test(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self
            .desktop
            .as_ref()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.source == AnswerSource::Custom && editor.probing.is_none())
        else {
            return;
        };
        let Some((model, scope)) = editor.custom_model.clone().zip(editor.custom_scope.clone())
        else {
            return;
        };
        let address = editor.address.read(cx).value().to_owned();
        if address != editor.observed_address
            || CustomAnswerEndpoint::new(&address, scope.endpoint.auth.clone())
                .as_ref()
                .ok()
                != Some(&scope.endpoint)
            || editor.custom_auth != Some(CustomAuthChoice::from_saved(&scope.endpoint.auth))
            || editor.key.read(cx).has_secret()
        {
            editor.clear();
            editor.key.update(cx, |key, cx| key.set(String::new(), cx));
            editor.error = Some("The custom connection changed. Reload its model catalog.".into());
            cx.notify();
            return;
        }
        let Some(directory) = desktop
            .settings_store
            .file_path()
            .parent()
            .map(ToOwned::to_owned)
        else {
            return;
        };
        editor.start_probe(
            &desktop.runtime,
            Probe::Model,
            Some(address),
            None,
            async move {
                let store = DesktopSettingsStore::new(directory);
                let key = scope.fresh_key().map_err(|error| error.to_string())?;
                let proof =
                    verify_custom_answer(&store, &scope.expected, &scope.endpoint, &model, key)
                        .await
                        .map_err(|error| error.to_string())?;
                Ok::<_, String>(ResultValue::CustomVerified(Box::new(proof)))
            },
            cx,
        );
    }
}

pub(super) fn apply_custom_answer(
    desktop: &mut Desktop,
    editor: &mut AnswerSetup,
    proof: VerifiedCustomAnswer,
) {
    let result = commit_verified_custom_answer(&desktop.settings_store, proof);
    finish_custom_change(desktop, editor, result);
}

pub(super) fn disconnect_custom_answer(
    desktop: &mut Desktop,
    editor: &mut AnswerSetup,
    expected: &CustomAnswerSettings,
) {
    let result = disconnect_saved_custom_answer(&desktop.settings_store, expected);
    finish_custom_change(desktop, editor, result);
}

fn finish_custom_change(
    desktop: &mut Desktop,
    editor: &mut AnswerSetup,
    result: Result<CustomAnswerCommit, DesktopCustomAnswerError>,
) {
    match result {
        Ok(change) => {
            desktop.settings = change.settings;
            editor.clear();
            editor.cleanup_error = retire_displaced_credentials(
                &desktop.settings_store,
                change.retired_api,
                change.retired_custom,
            )
            .is_err();
        }
        Err(error) => {
            editor.error = Some(error.to_string());
            if let Ok(settings) = desktop.settings_store.read_existing() {
                desktop.settings = settings;
            }
        }
    }
}

pub(in crate::windows_app) fn retire_displaced_credentials(
    store: &DesktopSettingsStore,
    retired_api: Option<freely_storage::ApiAnswerSettings>,
    retired_custom: Option<CustomAnswerSettings>,
) -> anyhow::Result<()> {
    if retired_api.is_none() && retired_custom.is_none() {
        return Ok(());
    }
    let _writer = store.open_writer()?;
    let committed = store.read_existing()?;
    let retired_api = retired_api.filter(|prior| {
        committed
            .api_answer
            .as_ref()
            .is_none_or(|current| !super::same_api_scope(current, prior))
    });
    let api_result = retired_api.map_or(Ok(()), |retired| {
        desktop_api_credential_store(&retired).delete()
    });
    let custom_result = retired_custom.as_ref().map_or(Ok(()), |retired| {
        retire_unreferenced_custom(&committed, retired)
    });
    api_result.and(custom_result)?;
    Ok(())
}

pub(super) fn retire_unreferenced_custom(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_key_follows_only_the_same_canonical_api_base() {
        let endpoint = CustomAnswerEndpoint::new(
            "http://localhost:8080/Team/v1",
            CustomAnswerAuth::new_api_key(),
        )
        .unwrap();
        let mut settings = DesktopSettings::default();
        settings
            .select_custom_answer(Some(
                CustomAnswerSettings::new(endpoint.clone(), "Exact-Model".into()).unwrap(),
            ))
            .unwrap();
        assert_eq!(
            saved_key_scope(&settings, "http://127.0.0.1:8080/Team/v1/"),
            Some(endpoint)
        );
        assert!(saved_key_scope(&settings, "http://127.0.0.1:8080/Other/v1/").is_none());
        assert!(saved_key_scope(&settings, "http://127.0.0.1:8081/Team/v1/").is_none());
    }
}
