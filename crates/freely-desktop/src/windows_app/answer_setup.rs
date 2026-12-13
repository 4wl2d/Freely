use super::text_field::TextField;
use super::{Desktop, SetupWindow};
use freely_desktop::custom_answer::VerifiedCustomAnswer;
use freely_llm::{
    desktop_api_credential_store, CredentialStoreError, CredentialStoring,
    DesktopApiAnswerConnection, InMemoryCredentialStore, LlmError, LocalAnswerConfiguration,
    LocalAnswerConnection,
};
use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, DesktopSettings, DesktopSettingsStore,
    LocalAnswerProfile, LocalAnswerSettings,
};
use gpui::{App, AppContext, Context, Entity, Subscription};
use std::future::Future;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

mod custom;
pub(super) use freely_desktop::custom_answer::retire_displaced_credentials;

pub(super) const PROFILES: [(LocalAnswerProfile, &str); 3] = [
    (LocalAnswerProfile::Ollama, "Ollama"),
    (LocalAnswerProfile::LmStudio, "LM Studio"),
    (LocalAnswerProfile::LlamaServer, "llama-server"),
];
pub(super) const PAGE_SIZE: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnswerSource {
    Local(LocalAnswerProfile),
    Api(ApiAnswerProvider),
    Custom,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CustomAuthChoice {
    ApiKey,
    NoAuth,
}

impl CustomAuthChoice {
    fn from_saved(auth: &CustomAnswerAuth) -> Self {
        if auth.credential_id().is_some() {
            Self::ApiKey
        } else {
            Self::NoAuth
        }
    }
}

pub(super) struct AnswerSetup {
    pub(super) address: Entity<TextField>,
    pub(super) key: Entity<TextField>,
    pub(super) source: AnswerSource,
    pub(super) models: Option<Vec<String>>,
    pub(super) page: usize,
    pub(super) error: Option<String>,
    pub(super) cleanup_error: bool,
    pub(super) probing: Option<Probe>,
    pub(super) custom_auth: Option<CustomAuthChoice>,
    pub(super) custom_model: Option<String>,
    custom_scope: Option<custom::CustomProbeScope>,
    api_credentials: Option<ApiCredentials>,
    observed_address: String,
    revision: u64,
    job: Option<AbortHandle>,
    _watch_address: Subscription,
    _watch_key: Subscription,
}

#[derive(Clone, Copy)]
pub(super) enum Probe {
    Catalog,
    Model,
    Image,
}

enum ResultValue {
    Models(Vec<String>),
    Verified(AnswerSelection),
    CustomVerified(Box<VerifiedCustomAnswer>),
}

enum ProbeConnection {
    Local(LocalAnswerProfile, String),
    Api(ApiAnswerProvider, ApiCredentials),
}

#[derive(Clone)]
enum ApiCredentials {
    Fresh(Arc<InMemoryCredentialStore>),
    Saved(ApiAnswerSettings),
}

enum AnswerSelection {
    Disconnected,
    Local(LocalAnswerSettings),
    Api(ApiAnswerSettings, Arc<InMemoryCredentialStore>),
    SavedApiModel {
        scope: ApiAnswerSettings,
        model: String,
    },
    VerifiedImage(ApiAnswerSettings),
}

impl AnswerSetup {
    pub(super) fn accessibility_revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn has_pending_key(&self) -> bool {
        self.api_credentials.is_some()
    }

    pub(super) fn can_verify_saved_image(&self, saved: &ApiAnswerSettings, cx: &App) -> bool {
        self.source == AnswerSource::Api(saved.provider)
            && saved.provider.supports_image_probe()
            && !saved.image_input_verified()
            && self.probing.is_none()
            && !matches!(&self.api_credentials, Some(ApiCredentials::Fresh(_)))
            && !self.key.read(cx).has_secret()
    }

    fn api_credentials(
        &self,
        provider: ApiAnswerProvider,
        store: &DesktopSettingsStore,
        cx: &mut Context<SetupWindow>,
    ) -> anyhow::Result<ApiCredentials> {
        if let Some(key) = self.key.update(cx, |key, cx| key.take_secret(cx)) {
            return Ok(ApiCredentials::Fresh(Arc::new(
                InMemoryCredentialStore::new(Some(key)),
            )));
        }
        if let Some(ApiCredentials::Fresh(credentials)) = &self.api_credentials {
            return Ok(ApiCredentials::Fresh(credentials.clone()));
        }
        let committed = store.read_existing()?.api_answer;
        if let Some(ApiCredentials::Saved(scope)) = &self.api_credentials {
            if !committed
                .as_ref()
                .is_some_and(|selected| same_api_scope(selected, scope))
            {
                anyhow::bail!("The saved connection changed. Reload its model catalogue.");
            }
        }
        let saved = committed
            .filter(|saved| saved.provider == provider)
            .ok_or_else(|| anyhow::anyhow!("Enter an API key for this provider."))?;
        Ok(ApiCredentials::Saved(saved))
    }

    fn clear(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
        self.revision = self.revision.wrapping_add(1);
        self.probing = None;
        self.models = None;
        self.page = 0;
        self.error = None;
        self.cleanup_error = false;
        self.api_credentials = None;
        self.custom_scope = None;
        self.custom_model = None;
    }

    fn start_probe<E: std::fmt::Display + Send + 'static>(
        &mut self,
        runtime: &Handle,
        mode: Probe,
        expected_address: Option<String>,
        expected_routes: Option<DesktopSettings>,
        request: impl Future<Output = Result<ResultValue, E>> + Send + 'static,
        cx: &mut Context<SetupWindow>,
    ) {
        let input = self.address.entity_id();
        self.probing = Some(mode);
        self.error = None;
        self.cleanup_error = false;
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let job = runtime.spawn(request);
        self.job = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .map_err(|_| "The connection test stopped unexpectedly.".to_owned())
                .and_then(|result| result.map_err(|error| error.to_string()));
            let _ = this.update(cx, |this, cx| {
                if this.display_ui_hidden() {
                    this.close_answers(cx);
                    return;
                }
                let Some(editor) = this.answer_setup.as_mut().filter(|editor| {
                    editor.address.entity_id() == input
                        && editor.revision == revision
                        && expected_address
                            .as_ref()
                            .is_none_or(|address| editor.address.read(cx).value() == address)
                }) else {
                    return;
                };
                if editor.source == AnswerSource::Custom && editor.key.read(cx).has_secret() {
                    editor.clear();
                    cx.notify();
                    return;
                }
                editor.job = None;
                editor.probing = None;
                match result {
                    Ok(ResultValue::Models(models)) => editor.models = Some(models),
                    Ok(ResultValue::Verified(selection)) => {
                        if let Some(desktop) = this.desktop.as_mut() {
                            apply_answer_selection(
                                desktop,
                                editor,
                                selection,
                                expected_routes.as_ref(),
                            );
                        }
                    }
                    Ok(ResultValue::CustomVerified(proof)) => {
                        if let Some(desktop) = this
                            .desktop
                            .as_mut()
                            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
                        {
                            custom::apply_custom_answer(desktop, editor, *proof);
                        }
                    }
                    Err(error) => editor.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Drop for AnswerSetup {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
    }
}

impl SetupWindow {
    pub(super) fn open_answers(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.pending_plan_start.is_some()
        {
            return;
        }
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
        if self.answer_setup.is_some() {
            return;
        }
        match desktop.settings_store.read_existing() {
            Ok(settings) => desktop.settings = settings,
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        }
        let saved = desktop.settings.local_answer.as_ref();
        let profile = saved.map_or(LocalAnswerProfile::Ollama, |settings| settings.profile);
        let custom = desktop.settings.custom_answer.as_ref();
        let source = if custom.is_some() {
            AnswerSource::Custom
        } else {
            desktop
                .settings
                .api_answer
                .as_ref()
                .map_or(AnswerSource::Local(profile), |settings| {
                    AnswerSource::Api(settings.provider)
                })
        };
        let address = if let Some(saved) = custom {
            saved.endpoint.base_url.clone()
        } else {
            saved.map_or_else(
                || profile.default_endpoint().to_owned(),
                |settings| settings.endpoint.clone(),
            )
        };
        let custom_auth = custom.map(|saved| CustomAuthChoice::from_saved(&saved.endpoint.auth));
        let address_input = cx.new(|cx| TextField::endpoint(address.clone(), cx));
        let key = cx.new(TextField::secret);
        let watch_address = cx.observe(&address_input, |this, input, cx| {
            if let Some(editor) = this
                .answer_setup
                .as_mut()
                .filter(|editor| editor.address.entity_id() == input.entity_id())
            {
                let address = input.read(cx).value();
                if address != editor.observed_address {
                    editor.observed_address = address.to_owned();
                    if matches!(editor.source, AnswerSource::Local(_) | AnswerSource::Custom) {
                        editor.clear();
                        if editor.source == AnswerSource::Custom {
                            editor
                                .key
                                .update(cx, |input, cx| input.set(String::new(), cx));
                        }
                        cx.notify();
                    }
                }
            }
        });
        let watch_key = cx.observe(&key, |this, key, cx| {
            if let Some(editor) = this
                .answer_setup
                .as_mut()
                .filter(|editor| editor.key.entity_id() == key.entity_id())
            {
                if key.read(cx).has_secret()
                    && (editor.has_pending_key()
                        || editor.custom_scope.is_some()
                        || matches!(editor.probing, Some(Probe::Image)))
                {
                    editor.clear();
                }
                cx.notify();
            }
        });
        self.answer_setup = Some(AnswerSetup {
            address: address_input,
            key,
            source,
            models: None,
            page: 0,
            error: None,
            cleanup_error: false,
            probing: None,
            custom_auth,
            custom_model: None,
            custom_scope: None,
            api_credentials: None,
            revision: 0,
            job: None,
            observed_address: address,
            _watch_address: watch_address,
            _watch_key: watch_key,
        });
        cx.notify();
    }

    pub(super) fn close_answers(&mut self, cx: &mut Context<Self>) {
        self.answer_setup = None;
        cx.notify();
    }

    pub(super) fn choose_answer_source(&mut self, source: AnswerSource, cx: &mut Context<Self>) {
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.source != source)
        else {
            return;
        };
        editor.clear();
        editor.source = source;
        editor
            .key
            .update(cx, |input, cx| input.set(String::new(), cx));
        if let AnswerSource::Local(profile) = source {
            let saved = self
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.settings.local_answer.as_ref())
                .filter(|settings| settings.profile == profile);
            let address = saved.map_or_else(
                || profile.default_endpoint().to_owned(),
                |settings| settings.endpoint.clone(),
            );
            editor
                .address
                .update(cx, |input, cx| input.set(address, cx));
        } else if source == AnswerSource::Custom {
            let saved = self
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.settings.custom_answer.as_ref());
            let base_url = saved
                .map(|settings| settings.endpoint.base_url.clone())
                .unwrap_or_default();
            editor.custom_auth =
                saved.map(|settings| CustomAuthChoice::from_saved(&settings.endpoint.auth));
            editor.observed_address = base_url.clone();
            editor
                .address
                .update(cx, |input, cx| input.set(base_url, cx));
        }
        cx.notify();
    }

    pub(super) fn change_answer_key(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.answer_setup.as_mut() {
            editor.clear();
            editor
                .key
                .update(cx, |input, cx| input.set(String::new(), cx));
            cx.notify();
        }
    }

    pub(super) fn load_answer_models(&mut self, cx: &mut Context<Self>) {
        if self
            .answer_setup
            .as_ref()
            .is_some_and(|editor| editor.source == AnswerSource::Custom)
        {
            self.load_custom_answer_models(cx);
        } else {
            self.probe_answer(None, cx);
        }
    }

    pub(super) fn verify_answer_model(&mut self, model: &str, cx: &mut Context<Self>) {
        if self
            .answer_setup
            .as_ref()
            .is_some_and(|editor| editor.source == AnswerSource::Custom)
        {
            self.review_custom_answer_model(model, cx);
        } else {
            self.probe_answer(Some(model.to_owned()), cx);
        }
    }

    pub(super) fn verify_saved_answer_image(
        &mut self,
        shown: &ApiAnswerSettings,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(editor) = self.answer_setup.as_mut() else {
            return;
        };
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
        let Some(expected) = desktop.settings.api_answer.as_ref().filter(|saved| {
            same_api_model(saved, shown) && editor.can_verify_saved_image(saved, cx)
        }) else {
            return;
        };
        let committed = match desktop.settings_store.read_existing() {
            Ok(committed) => committed,
            Err(error) => {
                editor.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let Some(saved) = committed
            .api_answer
            .as_ref()
            .filter(|saved| same_api_model(saved, expected) && !saved.image_input_verified())
        else {
            desktop.settings = committed;
            editor.clear();
            editor.error = Some("Review the current connection before testing images.".into());
            cx.notify();
            return;
        };
        let saved = saved.clone();
        editor.start_probe(
            &desktop.runtime,
            Probe::Image,
            None,
            Some(committed),
            async move {
                let store = desktop_api_credential_store(&saved);
                DesktopApiAnswerConnection::new(saved.provider, store)
                    .verify_image_input(&saved.model)
                    .await?;
                Ok::<_, LlmError>(ResultValue::Verified(AnswerSelection::VerifiedImage(saved)))
            },
            cx,
        );
    }

    pub(super) fn disconnect_answers(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing.is_none())
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if let Some(saved) = desktop.settings.custom_answer.clone() {
            custom::disconnect_custom_answer(desktop, editor, &saved);
        } else {
            let expected = desktop.settings.clone();
            apply_answer_selection(
                desktop,
                editor,
                AnswerSelection::Disconnected,
                Some(&expected),
            );
        }
        editor
            .key
            .update(cx, |input, cx| input.set(String::new(), cx));
        cx.notify();
    }

    pub(super) fn answer_model_page(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.answer_setup.as_mut() {
            let pages = editor
                .models
                .as_ref()
                .map_or(0, |models| models.len().div_ceil(PAGE_SIZE));
            editor.page = if next {
                (editor.page + 1).min(pages.saturating_sub(1))
            } else {
                editor.page.saturating_sub(1)
            };
            cx.notify();
        }
    }

    fn probe_answer(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing.is_none())
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_ref() else {
            return;
        };
        if model.as_ref().is_some_and(|model| {
            !editor
                .models
                .as_ref()
                .is_some_and(|models| models.contains(model))
        }) {
            return;
        }
        let (connection, expected_address) = match editor.source {
            AnswerSource::Local(profile) => {
                let address = editor.address.read(cx).value().to_owned();
                if model.is_some() && address != editor.observed_address {
                    return;
                }
                (
                    ProbeConnection::Local(profile, address.clone()),
                    Some(address),
                )
            }
            AnswerSource::Api(provider) => {
                let credentials =
                    match editor.api_credentials(provider, &desktop.settings_store, cx) {
                        Ok(credentials) => credentials,
                        Err(error) => {
                            editor.clear();
                            editor.error = Some(error.to_string());
                            cx.notify();
                            return;
                        }
                    };
                editor.api_credentials = Some(credentials.clone());
                (ProbeConnection::Api(provider, credentials), None)
            }
            AnswerSource::Custom => return,
        };
        let mode = if model.is_some() {
            Probe::Model
        } else {
            editor.models = None;
            editor.page = 0;
            Probe::Catalog
        };
        editor.start_probe(
            &desktop.runtime,
            mode,
            expected_address,
            Some(desktop.settings.clone()),
            probe(connection, model),
            cx,
        );
    }
}

async fn probe(
    connection: ProbeConnection,
    model: Option<String>,
) -> Result<ResultValue, LlmError> {
    match connection {
        ProbeConnection::Local(profile, endpoint) => {
            let connection = LocalAnswerConnection::new(profile, &endpoint, None)?;
            if let Some(model) = model {
                let provider =
                    connection.provider(LocalAnswerConfiguration::new(&model), Arc::default());
                provider.verify().await?;
                Ok(ResultValue::Verified(AnswerSelection::Local(
                    LocalAnswerSettings {
                        profile,
                        endpoint,
                        model,
                    },
                )))
            } else {
                Ok(ResultValue::Models(connection.models().await?))
            }
        }
        ProbeConnection::Api(provider, credentials) => {
            let store: Arc<dyn CredentialStoring> = match &credentials {
                ApiCredentials::Fresh(credentials) => credentials.clone(),
                ApiCredentials::Saved(scope) => desktop_api_credential_store(scope),
            };
            let connection = DesktopApiAnswerConnection::new(provider, store);
            if let Some(model) = model {
                connection.verify(&model).await?;
                let selection = match credentials {
                    ApiCredentials::Fresh(credentials) => {
                        AnswerSelection::Api(ApiAnswerSettings::new(provider, model), credentials)
                    }
                    ApiCredentials::Saved(scope) => AnswerSelection::SavedApiModel { scope, model },
                };
                Ok(ResultValue::Verified(selection))
            } else {
                Ok(ResultValue::Models(connection.models().await?))
            }
        }
    }
}

fn apply_answer_selection(
    desktop: &mut Desktop,
    editor: &mut AnswerSetup,
    selection: AnswerSelection,
    expected_routes: Option<&DesktopSettings>,
) {
    let applied = publish_answer_selection(
        &desktop.settings_store,
        &mut desktop.settings,
        selection,
        expected_routes,
        desktop_api_credential_store,
    );
    match applied {
        Ok(cleanup_error) => {
            editor.clear();
            editor.cleanup_error = cleanup_error.is_some();
        }
        Err(error) => editor.error = Some(error.to_string()),
    }
}

fn publish_answer_selection(
    store: &DesktopSettingsStore,
    current: &mut DesktopSettings,
    selection: AnswerSelection,
    expected_routes: Option<&DesktopSettings>,
    vault: impl Fn(&ApiAnswerSettings) -> Arc<dyn CredentialStoring>,
) -> anyhow::Result<Option<CredentialStoreError>> {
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
            if next.grok_build_answer.is_some() {
                *current = next;
                anyhow::bail!("Open Grok Build settings to disconnect the selected account.");
            }
            next.api_answer = None;
            next.local_answer = None;
            next.chatgpt_answer = None;
            None
        }
        AnswerSelection::Local(settings) => {
            next.select_custom_answer(None)?;
            next.api_answer = None;
            next.local_answer = Some(settings);
            next.chatgpt_answer = None;
            next.grok_build_answer = None;
            None
        }
        AnswerSelection::Api(settings, pending) => {
            next.select_custom_answer(None)?;
            let stored = vault(&settings);
            let key = pending
                .load()?
                .ok_or(CredentialStoreError::InvalidCredential)?;
            if let Err(error) = stored.save(&key) {
                let _ = stored.delete();
                return Err(error.into());
            }
            next.api_answer = Some(settings);
            next.local_answer = None;
            next.chatgpt_answer = None;
            next.grok_build_answer = None;
            Some(stored)
        }
        AnswerSelection::SavedApiModel { scope, model } => {
            let Some(selected) = next
                .api_answer
                .as_mut()
                .filter(|selected| same_api_scope(selected, &scope))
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
                .is_some_and(|(candidate, selected)| same_api_scope(candidate, selected));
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

    let cleanup_error = previous_api
        .filter(|previous| {
            !next
                .api_answer
                .as_ref()
                .is_some_and(|selected| same_api_scope(selected, previous))
        })
        .and_then(|previous| vault(&previous).delete().err());
    let custom_cleanup = previous_custom.as_ref().and_then(|previous| {
        freely_desktop::custom_answer::retire_unreferenced_custom(current, previous).err()
    });
    Ok(cleanup_error.or(custom_cleanup))
}

fn same_api_scope(left: &ApiAnswerSettings, right: &ApiAnswerSettings) -> bool {
    left.provider == right.provider && left.credential_id == right.credential_id
}

fn same_api_model(left: &ApiAnswerSettings, right: &ApiAnswerSettings) -> bool {
    same_api_scope(left, right) && left.model == right.model
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    const PREVIOUS_FIXTURE: &str = "test-previous-value";
    const CANDIDATE_FIXTURE: &str = "test-candidate-value";

    struct TestSettings {
        directory: PathBuf,
        store: DesktopSettingsStore,
    }

    impl TestSettings {
        fn with_api(api: &ApiAnswerSettings) -> Self {
            let directory =
                std::env::temp_dir().join(format!("freely-win-answer-setup-{}", api.credential_id));
            std::fs::create_dir(&directory).unwrap();
            let store = DesktopSettingsStore::new(directory.clone());
            let mut settings = DesktopSettings::default();
            settings.api_answer = Some(api.clone());
            store.open_writer().unwrap().save(&settings).unwrap();
            Self { directory, store }
        }
    }

    impl Drop for TestSettings {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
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
    fn invalid_selection_preserves_the_previous_route_and_removes_the_candidate_key() {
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
            |settings| vault.scope(settings),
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
