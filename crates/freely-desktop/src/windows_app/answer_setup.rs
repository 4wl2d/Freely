//! GPUI editor for local, API, and custom answer providers. Keep network
//! probes separate from the locked route and credential commit in `publication`.
use super::text_field::TextField;
use super::{Desktop, SetupWindow};
use freely_desktop::answer_check::Issue;
use freely_desktop::custom_answer::{DesktopCustomAnswerError, VerifiedCustomAnswer};
use freely_llm::{
    desktop_api_credential_store, CredentialStoring, DesktopApiAnswerConnection,
    InMemoryCredentialStore, LlmError, LocalAnswerConfiguration, LocalAnswerConnection,
};
use freely_storage::{
    ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, DesktopSettings, InterfaceLanguage,
    LocalAnswerProfile, LocalAnswerSettings,
};
use gpui::{App, AppContext, Context, Entity, Subscription};
use std::future::Future;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

mod custom;
mod publication;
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
    pub(super) confirmed: bool,
    pub(super) allow_saved_key: bool,
    pub(super) custom_auth: Option<CustomAuthChoice>,
    pub(super) custom_model: Option<String>,
    custom_scope: Option<custom::CustomProbeScope>,
    api_credentials: Option<ApiCredentials>,
    observed_address: String,
    revision: u64,
    job: Option<ProbeJob>,
    _watch_address: Subscription,
    _watch_key: Subscription,
}

#[derive(Clone, Copy)]
pub(super) enum Probe {
    Catalog,
    Model { selected: bool },
    Image,
}

enum ProbeError {
    Connection(Issue),
    Other(String),
}

impl From<LlmError> for ProbeError {
    fn from(error: LlmError) -> Self {
        Issue::from_error(&error).map_or_else(|| Self::Other(error.to_string()), Self::Connection)
    }
}

impl From<DesktopCustomAnswerError> for ProbeError {
    fn from(error: DesktopCustomAnswerError) -> Self {
        match error {
            DesktopCustomAnswerError::Connection(error) => error.into(),
            other => Self::Other(other.to_string()),
        }
    }
}

struct ProbeJob {
    mode: Probe,
    abort: AbortHandle,
}

impl Drop for ProbeJob {
    fn drop(&mut self) {
        self.abort.abort();
    }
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
    pub(super) fn probing(&self) -> Option<Probe> {
        self.job.as_ref().map(|job| job.mode)
    }

    pub(super) fn language_owner(&self) -> super::AnswerLanguageOwner {
        super::AnswerLanguageOwner::Editor {
            editor: self.address.entity_id(),
            revision: self.revision,
        }
    }

    /// A control retained by GPUI must still represent the editor and
    /// recipient for which it was painted before starting a billable test.
    pub(super) fn scoped(
        &self,
        action: impl Fn(&mut SetupWindow, &mut Context<SetupWindow>) + 'static,
    ) -> impl Fn(&mut SetupWindow, &mut Context<SetupWindow>) + 'static {
        let owner = self.language_owner();
        move |window, cx| {
            if window
                .answer_setup
                .as_ref()
                .is_some_and(|editor| editor.language_owner() == owner)
            {
                action(window, cx);
            }
        }
    }

    pub(super) fn accessibility_revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn has_pending_key(&self) -> bool {
        self.api_credentials.is_some()
    }

    pub(super) fn can_verify_saved_image(&self, saved: &ApiAnswerSettings, cx: &App) -> bool {
        self.source == AnswerSource::Api(saved.provider)
            && self.allow_saved_key
            && saved.provider.supports_image_probe()
            && !saved.image_input_verified()
            && self.probing().is_none()
            && !matches!(&self.api_credentials, Some(ApiCredentials::Fresh(_)))
            && !self.key.read(cx).has_secret()
    }

    fn api_credentials(
        &mut self,
        provider: ApiAnswerProvider,
        settings: &DesktopSettings,
        cx: &mut Context<SetupWindow>,
    ) -> anyhow::Result<ApiCredentials> {
        if let Some(key) = self.key.update(cx, |key, cx| key.take_secret(cx)) {
            self.allow_saved_key = false;
            let key = zeroize::Zeroizing::new(key);
            let credentials = Arc::new(InMemoryCredentialStore::default());
            credentials.save(&key)?;
            return Ok(ApiCredentials::Fresh(credentials));
        }
        if let Some(ApiCredentials::Fresh(credentials)) = &self.api_credentials {
            return Ok(ApiCredentials::Fresh(credentials.clone()));
        }
        anyhow::ensure!(
            self.allow_saved_key,
            "Enter a new key before loading models."
        );
        let committed = settings.api_answer.clone();
        if let Some(ApiCredentials::Saved(scope)) = &self.api_credentials {
            if !committed
                .as_ref()
                .is_some_and(|selected| selected.same_credential(scope))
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
        self.job = None;
        self.revision = self.revision.wrapping_add(1);
        self.models = None;
        self.page = 0;
        self.error = None;
        self.cleanup_error = false;
        self.confirmed = false;
        self.api_credentials = None;
        self.custom_scope = None;
        self.custom_model = None;
    }

    fn testing_saved_route(&self, settings: &DesktopSettings, mode: Probe) -> bool {
        match self.source {
            AnswerSource::Local(profile) => settings.local_answer.as_ref().is_some_and(|saved| {
                saved.profile == profile && saved.endpoint == self.observed_address
            }),
            AnswerSource::Api(provider) => settings.api_answer.as_ref().is_some_and(|saved| {
                saved.provider == provider && (matches!(mode, Probe::Image)
                    || matches!(&self.api_credentials, Some(ApiCredentials::Saved(scope)) if scope == saved))
            }),
            AnswerSource::Custom => self.testing_saved_custom(settings),
        }
    }

    fn start_probe<E: Into<ProbeError> + Send + 'static>(
        &mut self,
        runtime: &Handle,
        mode: Probe,
        expected_address: Option<String>,
        expected_routes: Option<DesktopSettings>,
        request: impl Future<Output = Result<ResultValue, E>> + Send + 'static,
        cx: &mut Context<SetupWindow>,
    ) {
        let input = self.address.entity_id();
        self.error = None;
        self.cleanup_error = false;
        self.confirmed = false;
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let job = runtime.spawn(request);
        self.job = Some(ProbeJob {
            mode,
            abort: job.abort_handle(),
        });
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .map_err(|_| ProbeError::Other("The connection test stopped unexpectedly.".into()))
                .and_then(|result| result.map_err(Into::into));
            let _ = this.update(cx, |this, cx| {
                if !this.answer_setup.as_ref().is_some_and(|editor| {
                    editor.address.entity_id() == input && editor.revision == revision
                }) {
                    return;
                }
                if this.display_ui_hidden() {
                    this.close_answers(cx);
                    return;
                }
                let Some(editor) = this.answer_setup.as_mut() else {
                    return;
                };
                if expected_address
                    .as_ref()
                    .is_some_and(|address| editor.address.read(cx).value() != address)
                {
                    editor.clear();
                    cx.notify();
                    return;
                }
                if matches!(editor.source, AnswerSource::Custom | AnswerSource::Api(_))
                    && editor.key.read(cx).has_secret()
                {
                    editor.clear();
                    cx.notify();
                    return;
                }
                editor.job = None;
                match result {
                    Ok(ResultValue::Models(models)) => editor.models = Some(models),
                    Ok(ResultValue::Verified(selection)) => {
                        if let Some(desktop) =
                            this.desktop.as_mut().filter(|desktop| desktop.is_idle())
                        {
                            apply_answer_selection(
                                desktop,
                                editor,
                                selection,
                                expected_routes.as_ref(),
                            );
                        }
                    }
                    Ok(ResultValue::CustomVerified(proof)) => {
                        if let Some(desktop) =
                            this.desktop.as_mut().filter(|desktop| desktop.is_idle())
                        {
                            custom::apply_custom_answer(desktop, editor, *proof);
                        }
                    }
                    Err(ProbeError::Connection(issue)) => {
                        let mut russian = false;
                        if let Some(desktop) = this.desktop.as_mut() {
                            russian =
                                desktop.settings.interface_language == InterfaceLanguage::Russian;
                            let denied = issue.needs_key()
                                || (issue == Issue::Permission
                                    && matches!(mode, Probe::Model { selected: true }))
                                || (issue == Issue::LocalAuthentication
                                    && !matches!(mode, Probe::Model { selected: false }));
                            if denied
                                && editor.testing_saved_route(&desktop.settings, mode)
                                && expected_routes.as_ref().is_none_or(|expected| {
                                    expected.same_answer_routes(&desktop.settings)
                                })
                            {
                                desktop.reject_answers();
                            }
                        }
                        if issue.needs_key() {
                            editor.clear();
                        }
                        editor.error =
                            Some(freely_desktop::answer_check::message(issue, russian).into());
                    }
                    Err(ProbeError::Other(error)) => editor.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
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
                        || matches!(editor.probing(), Some(Probe::Image)))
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
            confirmed: false,
            allow_saved_key: true,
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
        editor.allow_saved_key = true;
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
            editor.allow_saved_key = false;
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
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        if desktop.answers_rejected() {
            return;
        }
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
            .filter(|editor| editor.probing().is_none())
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
            editor.revision = editor.revision.wrapping_add(1);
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
            .filter(|editor| editor.probing().is_none())
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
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
        // Recheck before sending a key or a billable test. The writer verifies
        // the same reviewed selection again before publishing the result.
        if !desktop
            .settings_store
            .read_existing()
            .is_ok_and(|saved| saved.same_answer_routes(&desktop.settings))
        {
            editor.clear();
            editor.error = Some("Reopen answer settings to confirm the saved connection.".into());
            cx.notify();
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
                let credentials = match editor.api_credentials(provider, &desktop.settings, cx) {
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
        let mode = if let Some(model) = &model {
            let selected = desktop
                .settings
                .api_answer
                .as_ref()
                .is_some_and(|route| route.model == *model)
                || desktop
                    .settings
                    .local_answer
                    .as_ref()
                    .is_some_and(|route| route.model == *model);
            Probe::Model { selected }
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
    let tested_text = !matches!(
        &selection,
        AnswerSelection::Disconnected | AnswerSelection::VerifiedImage(_)
    );
    let applied = publication::publish_answer_selection(
        &desktop.settings_store,
        &mut desktop.settings,
        selection,
        expected_routes,
        desktop_api_credential_store,
    );
    match applied {
        Ok(cleanup_error) => {
            desktop.confirm_answers();
            editor.clear();
            editor.allow_saved_key = true;
            editor.confirmed = tested_text;
            editor.cleanup_error = cleanup_error.is_some();
        }
        Err(error) => editor.error = Some(error.to_string()),
    }
}

fn same_api_model(left: &ApiAnswerSettings, right: &ApiAnswerSettings) -> bool {
    left.same_credential(right) && left.model == right.model
}
