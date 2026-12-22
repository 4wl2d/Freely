//! GPUI editor for local, API, and custom answer providers. Keep network
//! probes separate from the locked route and credential commit in `publication`.
use super::accessibility::AnswerStep;
use super::text_field::TextField;
use super::{Desktop, SetupWindow};
use finder::Finder;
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
use gpui::{App, AppContext, Context, Entity, ScrollHandle, Subscription, Window};
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;
use unused_key::UnusedKey;

mod custom;
pub(super) mod editor;
pub(super) mod finder;
mod publication;
pub(super) mod unused_key;
pub(super) mod words;

pub(super) const PROFILES: [(LocalAnswerProfile, &str); 3] = [
    (LocalAnswerProfile::Ollama, "Ollama"),
    (LocalAnswerProfile::LmStudio, "LM Studio"),
    (LocalAnswerProfile::LlamaServer, "llama-server"),
];
/// The catalog came back empty, which only the provider or the app settles.
pub(super) const NO_MODELS: &str = "The connection lists no available models.";
/// The address of a custom server is no address Freely may use.
pub(super) const NO_ADDRESS: &str = "The server address is not valid.";

/// A way to connect an AI, in the order every list of them keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    ChatGpt,
    Api,
    GrokBuild,
    Local,
    Custom,
}

impl Way {
    pub(super) const ALL: [Self; 5] = [
        Self::ChatGpt,
        Self::Api,
        Self::GrokBuild,
        Self::Local,
        Self::Custom,
    ];

    /// The way in use, by the saved settings.
    pub(super) fn saved(settings: &DesktopSettings) -> Option<Self> {
        if settings.chatgpt_answer.is_some() {
            Some(Self::ChatGpt)
        } else if settings.grok_build_answer.is_some() {
            Some(Self::GrokBuild)
        } else if settings.custom_answer.is_some() {
            Some(Self::Custom)
        } else if settings.api_answer.is_some() {
            Some(Self::Api)
        } else {
            settings.local_answer.is_some().then_some(Self::Local)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AnswerSource {
    Local(LocalAnswerProfile),
    Api(ApiAnswerProvider),
    Custom,
}

impl AnswerSource {
    /// The source of the saved connection, if this editor is about it.
    fn saved(settings: &DesktopSettings) -> Option<Self> {
        Some(match Way::saved(settings)? {
            Way::Custom => Self::Custom,
            Way::Api => Self::Api(settings.api_answer.as_ref()?.provider),
            Way::Local => Self::Local(settings.local_answer.as_ref()?.profile),
            Way::ChatGpt | Way::GrokBuild => return None,
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Local(profile) => PROFILES
                .iter()
                .find_map(|(known, name)| (*known == profile).then_some(*name))
                .unwrap_or_default(),
            Self::Api(provider) => provider.label(),
            Self::Custom => "",
        }
    }
}

/// A page of the editor a person went to, as opposed to one that a result
/// opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// Every way to connect.
    Ways,
    Providers,
    Apps,
    /// The key, the address or the way to sign in.
    Details,
    /// The saved connection.
    Connection,
}

/// The page on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Ways,
    Providers,
    Apps,
    Details,
    Connection,
    Models,
    /// Who receives the test of a custom server, before it is sent.
    Review,
    Disconnect,
}

/// The page that what is open and what came back make together: a question
/// first, then the last result, then where the person went.
fn page(trail: &[Place], question: bool, review: bool, models: bool, error: bool) -> Page {
    if question {
        return Page::Disconnect;
    }
    if review {
        return Page::Review;
    }
    if models {
        return Page::Models;
    }
    match trail.last() {
        // An error is always about a connection, so its page shows it.
        Some(Place::Ways) if error => Page::Details,
        Some(Place::Ways) | None => Page::Ways,
        Some(Place::Providers) => Page::Providers,
        Some(Place::Apps) => Page::Apps,
        Some(Place::Details) => Page::Details,
        Some(Place::Connection) => Page::Connection,
    }
}

/// The model to begin with. The saved one stays, and the only one needs no
/// choice. A test of a model on this PC costs nothing, so there the first
/// that can answer is suggested, except those that only turn text into
/// numbers for search.
fn first_choice(models: &[String], saved: Option<&str>, free: bool) -> Option<usize> {
    models
        .iter()
        .position(|model| Some(model.as_str()) == saved)
        .or((models.len() == 1).then_some(0))
        .or_else(|| {
            models
                .iter()
                .position(|model| free && !model.to_ascii_lowercase().contains("embed"))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// The other ways to connect an AI, under the one in use.
#[derive(Default)]
pub(super) struct MoreConnections {
    pub(super) open: bool,
    /// Where Prepare's page about answers is scrolled to.
    pub(super) scroll: ScrollHandle,
    /// The page that has yet to show them, as they have just opened.
    pub(super) reveal: Rc<Cell<Option<ScrollHandle>>>,
}

pub(super) struct AnswerSetup {
    pub(super) address: Entity<TextField>,
    pub(super) key: Entity<TextField>,
    pub(super) source: AnswerSource,
    pub(super) models: Option<Vec<String>>,
    /// The chosen row of the catalog, or the one of `typed_model` after it.
    pub(super) chosen: Option<usize>,
    pub(super) finder: Finder,
    /// A model that was typed and is not in the service's list.
    pub(super) typed_model: Option<String>,
    pub(super) error: Option<String>,
    /// The change is saved, but a key that nothing uses any more stayed.
    pub(super) cleanup_error: bool,
    pub(super) unused_key: Option<UnusedKey>,
    /// The change is saved, so the editor has nothing left to ask.
    pub(super) confirmed: bool,
    pub(super) allow_saved_key: bool,
    pub(super) custom_auth: Option<CustomAuthChoice>,
    pub(super) custom_model: Option<String>,
    /// Disconnect waits for a second, explicit confirmation.
    pub(super) confirm_disconnect: bool,
    /// The image test of the saved model failed. Its row says so.
    pub(super) image_failed: bool,
    /// The pages that Back returns through, the one on screen last.
    trail: Vec<Place>,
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
    /// A known failure, and the error's own words.
    Connection(Issue, String),
    Other(String),
}

impl From<LlmError> for ProbeError {
    fn from(error: LlmError) -> Self {
        let words = error.to_string();
        match Issue::from_error(&error) {
            Some(issue) => Self::Connection(issue, words),
            None => Self::Other(words),
        }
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

    pub(super) fn accessibility_revision(&self) -> u64 {
        self.revision
    }

    /// The page on screen.
    pub(super) fn shown(&self) -> Page {
        page(
            &self.trail,
            self.confirm_disconnect,
            self.custom_model.is_some(),
            self.models.is_some(),
            self.error.is_some(),
        )
    }

    fn go_to(&mut self, place: Place) {
        self.trail.push(place);
        self.error = None;
        self.image_failed = false;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Gives the keyboard to the field this page cannot go on without.
    fn focus_missing(&self, settings: &DesktopSettings, cx: &mut Context<SetupWindow>) {
        if self.shown() != Page::Details || self.probing().is_some() {
            return;
        }
        let field = match self.source {
            // The address of an app on this PC is already there.
            AnswerSource::Local(_) => return,
            AnswerSource::Api(_) if self.has_pending_key() => return,
            AnswerSource::Api(_) => &self.key,
            AnswerSource::Custom => {
                let addressed = !self.address.read(cx).value().trim().is_empty()
                    && self.error.as_deref() != Some(NO_ADDRESS);
                let keyless = self.custom_auth == Some(CustomAuthChoice::ApiKey)
                    && !self.key.read(cx).has_secret()
                    && !self.has_staged_custom_key()
                    && !self.can_reuse_custom_key(settings, cx);
                if addressed && keyless {
                    &self.key
                } else {
                    &self.address
                }
            }
        };
        field.update(cx, |field, cx| field.request_focus(cx));
    }

    /// Shows the saved connection's own source, address and way to sign in.
    fn show_saved(&mut self, settings: &DesktopSettings, cx: &mut Context<SetupWindow>) {
        if let Some(source) = AnswerSource::saved(settings) {
            self.begin(source, settings, cx);
        }
    }

    /// Starts anew with `source`. What was typed for another one is gone.
    fn begin(
        &mut self,
        source: AnswerSource,
        settings: &DesktopSettings,
        cx: &mut Context<SetupWindow>,
    ) {
        self.clear();
        self.source = source;
        self.allow_saved_key = true;
        self.key
            .update(cx, |input, cx| input.set(String::new(), cx));
        let address = match source {
            AnswerSource::Local(profile) => settings
                .local_answer
                .as_ref()
                .filter(|saved| saved.profile == profile)
                .map_or_else(
                    || profile.default_endpoint().to_owned(),
                    |saved| saved.endpoint.clone(),
                ),
            AnswerSource::Custom => {
                let saved = settings.custom_answer.as_ref();
                // Most servers want a key, and the page says what to do
                // without one.
                self.custom_auth = Some(saved.map_or(CustomAuthChoice::ApiKey, |saved| {
                    CustomAuthChoice::from_saved(&saved.endpoint.auth)
                }));
                saved.map_or_else(String::new, |saved| saved.endpoint.base_url.clone())
            }
            AnswerSource::Api(_) => return,
        };
        self.observed_address.clone_from(&address);
        self.address.update(cx, |input, cx| input.set(address, cx));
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
        self.chosen = None;
        self.typed_model = None;
        self.finder.open_at(None);
        self.error = None;
        self.left_behind(None);
        self.confirmed = false;
        self.image_failed = false;
        self.api_credentials = None;
        self.custom_scope = None;
        self.custom_model = None;
        self.confirm_disconnect = false;
    }

    fn left_behind(&mut self, key: Option<UnusedKey>) {
        self.cleanup_error = key.is_some();
        self.unused_key = key;
    }

    /// Keeps a failure for the page it happened on.
    fn fail(&mut self, error: impl std::fmt::Display, settings: &DesktopSettings) {
        let russian = settings.interface_language == InterfaceLanguage::Russian;
        self.error = Some(words::unexpected(self.source, error.to_string(), russian));
    }

    /// Shows a loaded catalog with the model to begin with.
    fn show_models(&mut self, models: Vec<String>, settings: Option<&DesktopSettings>) {
        if models.is_empty() {
            self.error = Some(NO_MODELS.into());
            return;
        }
        let saved = settings.and_then(|settings| match self.source {
            AnswerSource::Local(profile) => settings
                .local_answer
                .as_ref()
                .filter(|saved| saved.profile == profile && saved.endpoint == self.observed_address)
                .map(|saved| saved.model.as_str()),
            AnswerSource::Api(provider) => settings
                .api_answer
                .as_ref()
                .filter(|saved| saved.provider == provider)
                .map(|saved| saved.model.as_str()),
            AnswerSource::Custom => settings
                .custom_answer
                .as_ref()
                .map(|saved| saved.model.as_str()),
        });
        let free = matches!(self.source, AnswerSource::Local(_));
        self.chosen = first_choice(&models, saved, free);
        self.finder.open_at(self.chosen);
        self.typed_model = None;
        self.models = Some(models);
    }

    /// Forgets the list on screen, before another one or on the way back.
    fn drop_models(&mut self, cx: &mut Context<SetupWindow>) {
        self.models = None;
        self.chosen = None;
        self.typed_model = None;
        self.finder.clear(cx);
    }

    /// Narrows the list down to what was typed. A model that is no longer in
    /// sight is no longer chosen, and an exact name chooses its model.
    fn find_model(&mut self, typed: &str) {
        if self.probing().is_some() {
            return;
        }
        let Some(models) = &self.models else {
            return;
        };
        self.typed_model = None;
        let shelf = &mut self.finder.shelf;
        shelf.find(typed);
        self.chosen = models
            .iter()
            .position(|model| model == shelf.typed())
            .or(self.chosen)
            .filter(|index| shelf.shows(*index, models));
        self.error = None;
        // A row drawn before this may stand for another model now.
        self.revision = self.revision.wrapping_add(1);
    }

    /// The list is long enough for the field that narrows it down.
    pub(super) fn searches(&self) -> bool {
        let listed = self.models.as_ref().map_or(0, Vec::len);
        self.finder.shelf.needs_search(listed)
    }

    /// A typed name that could be a model the service does not list. Only a
    /// service with an account may have models made for that account.
    pub(super) fn unlisted_name(&self) -> Option<&str> {
        let models = self.models.as_ref()?;
        Some(self.finder.shelf.typed()).filter(|name| {
            matches!(self.source, AnswerSource::Api(_))
                && self.searches()
                && self.typed_model.is_none()
                && freely_storage::valid_model_id(name)
                && models.iter().all(|model| model != name)
        })
    }

    /// The model of a row that is on the page.
    fn model_in_sight(&self, index: usize) -> Option<&str> {
        let models = self.models.as_ref()?;
        self.finder
            .model(index, models, self.typed_model.as_deref())
    }

    fn use_typed_name(&mut self) {
        let Some(name) = self.unlisted_name().map(str::to_owned) else {
            return;
        };
        self.chosen = self.models.as_ref().map(Vec::len);
        self.typed_model = Some(name);
        self.error = None;
        self.revision = self.revision.wrapping_add(1);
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
        self.left_behind(None);
        self.confirmed = false;
        self.image_failed = false;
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
                // The page changes with the result, so a control drawn before
                // it is stale.
                editor.revision = editor.revision.wrapping_add(1);
                match result {
                    Ok(ResultValue::Models(models)) => {
                        let settings = this.desktop.as_ref().map(|desktop| &desktop.settings);
                        editor.show_models(models, settings);
                    }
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
                    Err(ProbeError::Connection(issue, words)) => {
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
                        editor.error = Some(match editor.source {
                            // The page names the app and what it lacks.
                            AnswerSource::Local(_) => words,
                            source => words::issue(source, issue, russian),
                        });
                    }
                    // The model was asked and could not see the picture.
                    Err(ProbeError::Other(_)) if matches!(mode, Probe::Image) => {
                        editor.image_failed = true;
                    }
                    Err(ProbeError::Other(error)) => {
                        if let Some(desktop) = &this.desktop {
                            editor.fail(error, &desktop.settings);
                        }
                    }
                }
                if editor.error.is_some() {
                    if let Some(desktop) = &this.desktop {
                        editor.focus_missing(&desktop.settings, cx);
                    }
                }
                this.finish_answers(cx);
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
        let settings = desktop.settings.clone();
        let source = AnswerSource::saved(&settings)
            .unwrap_or(AnswerSource::Local(LocalAnswerProfile::Ollama));
        let address_input = cx.new(|cx| TextField::endpoint(String::new(), cx));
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
        let mut editor = AnswerSetup {
            address: address_input,
            key,
            source,
            models: None,
            chosen: None,
            finder: Finder::new(cx, |this, field, cx| {
                if let Some(editor) = this.answer_setup.as_mut() {
                    if let Some(typed) = editor.finder.typed(field, cx) {
                        editor.find_model(&typed);
                        cx.notify();
                    }
                }
            }),
            typed_model: None,
            error: None,
            cleanup_error: false,
            unused_key: None,
            confirmed: false,
            allow_saved_key: true,
            custom_auth: None,
            custom_model: None,
            custom_scope: None,
            api_credentials: None,
            revision: 0,
            job: None,
            observed_address: String::new(),
            _watch_address: watch_address,
            _watch_key: watch_key,
            confirm_disconnect: false,
            image_failed: false,
            trail: vec![Place::Ways],
        };
        editor.begin(source, &settings, cx);
        self.answer_setup = Some(editor);
        cx.notify();
    }

    pub(super) fn toggle_more_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let settings = self
            .settings_for_window(window)
            .map(|settings| settings.scroll.clone());
        if let Some(desktop) = self.desktop.as_mut() {
            let more = &mut desktop.more_connections;
            more.open = !more.open;
            // In large text they would open under the edge, and the press
            // would seem to do nothing.
            let page = settings.unwrap_or_else(|| more.scroll.clone());
            more.reveal.set(more.open.then_some(page));
            cx.notify();
        }
    }

    /// Opens a way to connect from a page that lists them. Back returns to
    /// that page.
    pub(super) fn connect_answers(&mut self, way: Way, cx: &mut Context<Self>) {
        match way {
            Way::ChatGpt => return self.open_chatgpt_settings(cx),
            Way::GrokBuild => return self.open_grok_build_settings(cx),
            Way::Api | Way::Local | Way::Custom => {}
        }
        if self.answer_setup.is_some() {
            return;
        }
        self.open_answers(cx);
        if let Some(editor) = self.answer_setup.as_mut() {
            editor.trail.clear();
            self.show_answer_way(way, cx);
        }
    }

    /// Opens a way from the editor's own list.
    fn show_answer_way(&mut self, way: Way, cx: &mut Context<Self>) {
        let place = match way {
            Way::ChatGpt => return self.open_chatgpt_settings(cx),
            Way::GrokBuild => return self.open_grok_build_settings(cx),
            Way::Api => Place::Providers,
            Way::Local => Place::Apps,
            Way::Custom => Place::Details,
        };
        let Some((desktop, editor)) = self.desktop.as_ref().zip(self.answer_setup.as_mut()) else {
            return;
        };
        if Way::saved(&desktop.settings) == Some(way) {
            editor.show_saved(&desktop.settings, cx);
            editor.go_to(Place::Connection);
        } else {
            if way == Way::Custom {
                editor.begin(AnswerSource::Custom, &desktop.settings, cx);
            }
            editor.go_to(place);
            editor.focus_missing(&desktop.settings, cx);
        }
        cx.notify();
    }

    /// Closes the editor once its change is saved and nothing is left to
    /// say. What could not be cleaned up stays on the page it is about.
    fn finish_answers(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.answer_setup.as_mut().filter(|editor| editor.confirmed) else {
            return;
        };
        if !editor.cleanup_error {
            return self.close_answers(cx);
        }
        editor.confirmed = false;
        editor.trail.retain(|place| *place == Place::Ways);
        let connected = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| AnswerSource::saved(&desktop.settings).is_some());
        if connected {
            editor.go_to(Place::Connection);
        } else if editor.trail.is_empty() {
            editor.go_to(Place::Ways);
        }
    }

    /// Presses a control of the editor. The caller checked that it was drawn
    /// for the page on screen.
    pub(super) fn answer_step(&mut self, step: AnswerStep, cx: &mut Context<Self>) {
        match step {
            AnswerStep::Back => return self.leave_answer_page(cx),
            AnswerStep::Disconnect => return self.ask_to_disconnect_answers(true, cx),
            AnswerStep::ConfirmDisconnect => return self.disconnect_answers(cx),
            AnswerStep::KeepConnected => return self.ask_to_disconnect_answers(false, cx),
            AnswerStep::Source(source) => return self.choose_answer_source(source, cx),
            AnswerStep::OpenChatGpt => return self.open_chatgpt_settings(cx),
            AnswerStep::OpenGrokBuild => return self.open_grok_build_settings(cx),
            AnswerStep::Way(way) => return self.show_answer_way(way, cx),
            AnswerStep::CustomAuth(auth) => return self.choose_custom_answer_auth(auth, cx),
            AnswerStep::LoadModels => return self.load_answer_models(cx),
            AnswerStep::PreviousModels => return self.answer_model_page(false, cx),
            AnswerStep::NextModels => return self.answer_model_page(true, cx),
            AnswerStep::ConfirmTest => return self.confirm_custom_answer_test(cx),
            AnswerStep::RemoveUnusedKey => return self.remove_unused_answer_key(cx),
            AnswerStep::ChangeSource
            | AnswerStep::ChangeDetails
            | AnswerStep::Model(_)
            | AnswerStep::TypedModel
            | AnswerStep::UseModel(_) => {}
        }
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing().is_none())
        else {
            return;
        };
        match step {
            AnswerStep::ChangeSource => editor.go_to(match editor.source {
                AnswerSource::Local(_) => Place::Apps,
                AnswerSource::Api(_) => Place::Providers,
                AnswerSource::Custom => Place::Details,
            }),
            AnswerStep::ChangeDetails => {
                if matches!(editor.source, AnswerSource::Api(_)) {
                    self.change_answer_key(cx);
                }
                if let Some(editor) = self
                    .answer_setup
                    .as_mut()
                    .filter(|editor| editor.trail.last() != Some(&Place::Details))
                {
                    editor.go_to(Place::Details);
                }
                if let Some((desktop, editor)) =
                    self.desktop.as_ref().zip(self.answer_setup.as_ref())
                {
                    editor.focus_missing(&desktop.settings, cx);
                }
            }
            AnswerStep::Model(index) => {
                if editor.model_in_sight(index).is_some() {
                    editor.chosen = Some(index);
                    editor.error = None;
                }
            }
            AnswerStep::TypedModel => editor.use_typed_name(),
            AnswerStep::UseModel(index) => {
                let model = editor
                    .model_in_sight(index)
                    .filter(|_| editor.chosen == Some(index))
                    .map(str::to_owned);
                if let Some(model) = model {
                    self.verify_answer_model(&model, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// One step back: a question or a check first, then the page a result
    /// opened, then the page the person came from.
    pub(super) fn leave_answer_page(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.answer_setup.as_mut() else {
            return;
        };
        editor.revision = editor.revision.wrapping_add(1);
        if editor.confirm_disconnect {
            editor.confirm_disconnect = false;
        } else if editor.job.take().is_some() {
            // The page that started the check stays.
            editor.error = None;
        } else if editor.custom_model.take().is_some() {
            editor.error = None;
        } else if editor.models.is_some() {
            editor.drop_models(cx);
            editor.error = None;
        } else {
            editor.trail.pop();
            editor.error = None;
            editor.left_behind(None);
            match editor.trail.last() {
                None => return self.close_answers(cx),
                Some(Place::Connection) => {
                    if let Some(desktop) = &self.desktop {
                        editor.show_saved(&desktop.settings, cx);
                    }
                }
                Some(_) => {
                    // A typed key is forgotten once its page is gone.
                    editor.clear();
                    editor
                        .key
                        .update(cx, |input, cx| input.set(String::new(), cx));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn close_answers(&mut self, cx: &mut Context<Self>) {
        self.answer_setup = None;
        cx.notify();
    }

    /// Goes on with a provider, an app or a custom server. The one in use
    /// opens its saved connection.
    pub(super) fn choose_answer_source(&mut self, source: AnswerSource, cx: &mut Context<Self>) {
        let Some((desktop, editor)) = self.desktop.as_ref().zip(self.answer_setup.as_mut()) else {
            return;
        };
        let place = if AnswerSource::saved(&desktop.settings) == Some(source) {
            Place::Connection
        } else {
            Place::Details
        };
        if editor.source == source && editor.trail.last() == Some(&place) {
            return;
        }
        editor.begin(source, &desktop.settings, cx);
        // The connection is one page, however a person comes back to it.
        if let Some(at) = editor
            .trail
            .iter()
            .position(|shown| *shown == Place::Connection && place == Place::Connection)
        {
            editor.trail.truncate(at);
        }
        editor.go_to(place);
        editor.focus_missing(&desktop.settings, cx);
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

    fn remove_unused_answer_key(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        if let Some(key) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing().is_none())
            .and_then(|editor| editor.unused_key.as_mut())
        {
            key.remove(&desktop.settings_store);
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
                editor.fail(error, &desktop.settings);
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
        editor.confirm_disconnect = false;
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
        self.finish_answers(cx);
        cx.notify();
    }

    /// The first step of Disconnect: show what it changes and ask again.
    pub(super) fn ask_to_disconnect_answers(&mut self, ask: bool, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing().is_none())
        {
            editor.confirm_disconnect = ask;
            editor.revision = editor.revision.wrapping_add(1);
            cx.notify();
        }
    }

    pub(super) fn answer_model_page(&mut self, next: bool, cx: &mut Context<Self>) {
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing().is_none())
        else {
            return;
        };
        let models = editor.models.as_deref().unwrap_or_default();
        let shelf = &mut editor.finder.shelf;
        let page = shelf.shown(models).page;
        let page = match next {
            true => page + 1,
            false => page.saturating_sub(1),
        };
        if shelf.turn(page, models) {
            // A model that is out of sight is not the one to use.
            editor.chosen = None;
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
            editor.typed_model.as_ref() != Some(model)
                && !editor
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
                        editor.fail(error, &desktop.settings);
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
            editor.drop_models(cx);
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
    // The page that offers the image test also says how it went.
    let finished = !matches!(&selection, AnswerSelection::VerifiedImage(_));
    let applied = publication::publish_answer_selection(
        &desktop.settings_store,
        &mut desktop.settings,
        selection,
        expected_routes,
        desktop_api_credential_store,
    );
    match applied {
        Ok(unused) => {
            desktop.confirm_answers();
            editor.clear();
            editor.allow_saved_key = true;
            editor.confirmed = finished;
            editor.left_behind(unused);
        }
        Err(error) => editor.fail(error, &desktop.settings),
    }
}

fn same_api_model(left: &ApiAnswerSettings, right: &ApiAnswerSettings) -> bool {
    left.same_credential(right) && left.model == right.model
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_and_a_result_come_before_the_page_a_person_went_to() {
        let trail = [Place::Ways, Place::Providers, Place::Details];
        assert_eq!(page(&trail, false, false, false, false), Page::Details);
        assert_eq!(page(&trail, false, false, true, false), Page::Models);
        assert_eq!(page(&trail, false, true, true, false), Page::Review);
        assert_eq!(page(&trail, true, true, true, false), Page::Disconnect);
        assert_eq!(page(&trail[..1], false, false, false, false), Page::Ways);
        // An error never belongs to the list of ways.
        assert_eq!(page(&trail[..1], false, false, false, true), Page::Details);
        assert_eq!(
            page(&trail[..2], false, false, false, true),
            Page::Providers
        );
    }

    #[test]
    fn a_model_is_suggested_only_where_its_test_is_free() {
        let models = ["nomic-embed-text", "llama3.2", "gemma3"].map(String::from);
        assert_eq!(first_choice(&models, None, true), Some(1));
        assert_eq!(first_choice(&models, None, false), None);
        assert_eq!(first_choice(&models, Some("gemma3"), false), Some(2));
        // A saved model the server no longer has is not chosen for anyone.
        assert_eq!(first_choice(&models, Some("gone"), false), None);
        assert_eq!(first_choice(&models[..1], None, false), Some(0));
        assert_eq!(first_choice(&[], None, true), None);
    }

    #[test]
    fn the_way_in_use_follows_the_saved_connection() {
        let mut settings = DesktopSettings::default();
        assert_eq!(Way::saved(&settings), None);
        assert_eq!(AnswerSource::saved(&settings), None);
        settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::Mistral,
            "model".into(),
        ));
        assert_eq!(Way::saved(&settings), Some(Way::Api));
        assert_eq!(
            AnswerSource::saved(&settings),
            Some(AnswerSource::Api(ApiAnswerProvider::Mistral))
        );
    }
}
