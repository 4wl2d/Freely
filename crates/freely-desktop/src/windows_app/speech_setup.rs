//! Cloud speech editor, one question at a time: which service, where it
//! listens, and what it needs. Only one state can own a pending review or a
//! live probe. Replacing the state cancels the job and releases temporary
//! credentials.
mod probe;
mod publication;

use super::answer_setup::unused_key::UnusedKey;
use super::settings_window::parts;
use super::{text_field::TextField, SetupWindow};
use freely_desktop::cloud_speech::{
    chunked_speech_details, cloud_speech_credential_store, suggested_model, ChunkedSpeechDetails,
};
use freely_llm::CredentialStoreError;
use freely_storage::{
    AudioPreferences, CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings,
    CompatibleSpeechAuthentication, CompatibleSpeechEndpoint, DesktopSettings, InterfaceLanguage,
};
use freely_stt::CloudSpeechError;
use gpui::{
    AppContext, Context, Entity, Focusable, ScrollAnchor, ScrollHandle, Subscription, Window,
};
use probe::SpeechProbe;
use publication::publish_speech_selection;
pub(super) use publication::retire_speech_key;
use std::sync::Arc;
use tokio::task::AbortHandle;
use uuid::Uuid;
use zeroize::Zeroizing;

/// What a check was about is no longer what is saved.
const SETTINGS_CHANGED: &str =
    "The saved transcription settings changed. Test the connection again.";

/// What the editor asks now. Back undoes one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    /// This PC, or one of the services.
    Services,
    /// Where the chosen service processes audio.
    Region,
    /// What the service needs to connect.
    Details,
    /// Whether a test file may be sent.
    Test,
    /// Whether to leave the saved service for this PC.
    UseLocal,
}

/// A text field of the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Key,
    Endpoint,
    Locale,
    Project,
    Model,
}

/// A control of the editor. Each belongs to the page it was drawn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Back(Page),
    /// The list of services, from the saved one.
    ChooseService,
    /// This PC, from the list of services.
    ThisPc,
    Service(CloudSpeechProvider),
    ChooseRegion,
    Region(CloudSpeechRegion),
    SignIn(CompatibleSpeechAuthentication),
    Focus(Field),
    /// Another key in place of the entered one.
    ReplaceKey,
    UseSavedKey,
    Verify,
    /// Sends the test file this page described.
    SendTest(Uuid),
    AskLocal,
    UseLocal,
    /// Delete the key that no service uses any more.
    RemoveUnusedKey,
    /// The speech language on the consent page of this request.
    ConsentLanguage(Uuid, &'static str),
}

impl Step {
    pub(super) fn belongs_to(self, page: Page) -> bool {
        match self {
            Self::Back(drawn) => drawn == page,
            Self::ThisPc | Self::Service(_) => page == Page::Services,
            Self::Region(_) => page == Page::Region,
            Self::SendTest(_) => page == Page::Test,
            Self::UseLocal => page == Page::UseLocal,
            Self::RemoveUnusedKey => matches!(page, Page::Services | Page::Details),
            Self::ConsentLanguage(..) => false,
            Self::ChooseService
            | Self::ChooseRegion
            | Self::SignIn(_)
            | Self::Focus(_)
            | Self::ReplaceKey
            | Self::UseSavedKey
            | Self::Verify
            | Self::AskLocal => page == Page::Details,
        }
    }

    /// The control belongs to the consent page of `request`.
    pub(super) fn answers_consent(self, request: Uuid) -> bool {
        matches!(self, Self::ConsentLanguage(shown, _) if shown == request)
    }
}

/// What went wrong, and the field that can settle it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub(super) field: Option<Field>,
    pub(super) words: String,
}

impl Problem {
    fn general(words: impl Into<String>) -> Self {
        Self {
            field: None,
            words: words.into(),
        }
    }
}

pub(super) struct SpeechSetup {
    pub(super) provider: CloudSpeechProvider,
    pub(super) region: CloudSpeechRegion,
    pub(super) model: Entity<TextField>,
    pub(super) key: Entity<TextField>,
    /// The key the last attempt took out of the field, for as long as the page
    /// that says so is open. A service that refuses it ends that.
    entered_key: Option<Zeroizing<String>>,
    pub(super) allow_saved_key: bool,
    pub(super) speech_locale: Entity<TextField>,
    pub(super) google_project: Entity<TextField>,
    pub(super) endpoint: Entity<TextField>,
    pub(super) authentication: CompatibleSpeechAuthentication,
    pub(super) problem: Option<Problem>,
    /// The change is saved, but the key of the service before it stayed.
    pub(super) unused_key: Option<UnusedKey>,
    pub(super) scroll: ScrollHandle,
    anchors: [ScrollAnchor; 5],
    picking_service: bool,
    picking_region: bool,
    asking_local: bool,
    /// The editor was opened with the question about this PC, so its other
    /// answer closes it.
    opened_to_ask: bool,
    verification: Verification,
    /// What each field held when it was last looked at.
    observed: [String; 5],
    _changes: [Subscription; 5],
}

impl SpeechSetup {
    pub(super) fn page(&self) -> Page {
        if self.asking_local {
            Page::UseLocal
        } else if self.test().is_some() {
            Page::Test
        } else if self.picking_service {
            Page::Services
        } else if self.picking_region || !self.region_chosen() {
            Page::Region
        } else {
            Page::Details
        }
    }

    /// A service without a global region needs one before its key.
    fn region_chosen(&self) -> bool {
        self.provider.regions().contains(&self.region)
    }

    /// The saved service is on screen, which is where the editor opens.
    pub(super) fn shows_saved(&self, saved: Option<&CloudSpeechSettings>) -> bool {
        saved.is_some_and(|saved| saved.provider == self.provider)
    }

    pub(super) fn editing(&self) -> bool {
        matches!(self.verification, Verification::Editing)
    }

    pub(super) fn verifying(&self) -> bool {
        matches!(self.verification, Verification::Checking(_))
    }

    /// The test file the page asks about, or is sending.
    pub(super) fn test(&self) -> Option<&TestFile> {
        match &self.verification {
            Verification::Review(review) => Some(&review.test),
            Verification::Checking(job) => job.test.as_ref(),
            Verification::Editing => None,
        }
    }

    pub(super) fn field(&self, field: Field) -> &Entity<TextField> {
        match field {
            Field::Key => &self.key,
            Field::Endpoint => &self.endpoint,
            Field::Locale => &self.speech_locale,
            Field::Project => &self.google_project,
            Field::Model => &self.model,
        }
    }

    /// Where a field stands on the page, to bring it into sight.
    pub(super) fn anchor(&self, field: Field) -> &ScrollAnchor {
        &self.anchors[field as usize]
    }

    fn focus(&self, field: Field, window: &mut Window, cx: &mut Context<SetupWindow>) {
        self.field(field).focus_handle(cx).focus(window);
        self.anchor(field).scroll_to(window, cx);
    }

    /// A key is forgotten as soon as it is out of sight. The saved one does
    /// not come back in its place by itself.
    fn forget_key(&mut self, cx: &mut Context<SetupWindow>) {
        if self.key.read(cx).has_secret() || self.holds_key() {
            self.allow_saved_key = false;
        }
        self.clear_key(cx);
    }

    /// The key of the last attempt is still here and will be tried again.
    pub(super) fn holds_key(&self) -> bool {
        self.entered_key.is_some()
    }

    /// What the service needs, in the order of the page.
    pub(super) fn fields(&self) -> impl Iterator<Item = Field> {
        let provider = self.provider;
        let own_server = provider == CloudSpeechProvider::OpenAiCompatibleTranscription;
        let keyed = !own_server || self.authentication == CompatibleSpeechAuthentication::ApiKey;
        let google = provider == CloudSpeechProvider::GoogleCloudSpeech;
        [
            (Field::Endpoint, own_server),
            (Field::Key, keyed),
            (
                Field::Locale,
                provider == CloudSpeechProvider::AwsTranscribe
                    || CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&provider),
            ),
            (Field::Project, google),
            // Azure chooses its model by itself.
            (Field::Model, provider != CloudSpeechProvider::AzureFast),
        ]
        .into_iter()
        .filter_map(|(field, asked)| asked.then_some(field))
    }

    /// The first field that has to be filled in before a check can say
    /// anything.
    pub(super) fn missing(
        &self,
        saved: Option<&CloudSpeechSettings>,
        cx: &Context<SetupWindow>,
    ) -> Option<Field> {
        self.fields().find(|field| match field {
            Field::Key => {
                !self.key.read(cx).has_secret()
                    && !self.holds_key()
                    && !(self.allow_saved_key && self.saved_key_matches_scope(saved, cx))
            }
            _ => self.field(*field).read(cx).value().trim().is_empty(),
        })
    }

    /// A field that changed is no longer what its problem was about. A key
    /// belongs to the project or the address it was entered for.
    fn text_changed(&mut self, field: Field, cx: &mut Context<SetupWindow>) {
        let input = self.field(field).read(cx);
        let value = input.value().to_owned();
        // An attempt empties the key field, which settles nothing.
        if !input.has_secret() && self.observed[field as usize] == value {
            return;
        }
        self.observed[field as usize] = value;
        if self
            .problem
            .as_ref()
            .is_some_and(|problem| problem.field == Some(field))
        {
            self.problem = None;
        }
        if matches!(field, Field::Project | Field::Endpoint) {
            self.clear_key(cx);
            self.verification = Verification::Editing;
        }
    }

    fn clear_key(&mut self, cx: &mut Context<SetupWindow>) {
        self.entered_key = None;
        self.key
            .update(cx, |field, cx| field.set(String::new(), cx));
    }

    /// Asks before audio leaves this PC, even generated audio.
    fn review_test(&mut self, probe: SpeechProbe) {
        match chunked_speech_details(&probe.settings) {
            Ok(details) => {
                self.problem = None;
                self.verification = Verification::Review(Box::new(ChunkedTestReview {
                    test: TestFile {
                        id: Uuid::new_v4(),
                        language: freely_desktop::cloud_speech::recognition_language(
                            &probe.settings,
                            &probe.speech_language,
                        ),
                        details,
                        settings: probe.settings.clone(),
                    },
                    probe,
                }));
            }
            Err(error) => self.problem = Some(Problem::general(error.to_string())),
        }
    }

    pub(super) fn saved_key_matches_scope(
        &self,
        saved: Option<&CloudSpeechSettings>,
        cx: &Context<SetupWindow>,
    ) -> bool {
        let Some(saved) = saved.filter(|saved| {
            saved.requires_credential()
                && saved.provider == self.provider
                && saved.region == self.region
        }) else {
            return false;
        };
        if let Some(endpoint) = &saved.compatible_endpoint {
            return self.authentication == endpoint.authentication
                && CompatibleSpeechEndpoint::new(
                    self.endpoint.read(cx).value(),
                    endpoint.authentication,
                )
                .as_ref()
                    == Some(endpoint);
        }
        saved
            .google_project
            .as_deref()
            .is_none_or(|project| self.google_project.read(cx).value() == project)
    }
}

#[derive(Default)]
enum Verification {
    #[default]
    Editing,
    Review(Box<ChunkedTestReview>),
    Checking(Box<SpeechJob>),
}

impl Verification {
    /// The reviewed test, once, and only the one that was on screen.
    fn take_review(&mut self, shown: Uuid) -> Option<ChunkedTestReview> {
        if !matches!(self, Self::Review(review) if review.test.id == shown) {
            return None;
        }
        let Self::Review(review) = std::mem::take(self) else {
            return None;
        };
        Some(*review)
    }

    fn owns(&self, token: &Arc<()>) -> bool {
        matches!(self, Self::Checking(job) if Arc::ptr_eq(&job.token, token))
    }
}

struct SpeechJob {
    token: Arc<()>,
    abort: AbortHandle,
    /// The test file that is on its way. A check that sends no audio has none.
    test: Option<TestFile>,
}

impl Drop for SpeechJob {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

struct ChunkedTestReview {
    test: TestFile,
    probe: SpeechProbe,
}

/// Exactly what a test sends, and where.
#[derive(Clone)]
pub(super) struct TestFile {
    pub(super) id: Uuid,
    pub(super) details: ChunkedSpeechDetails,
    pub(super) settings: CloudSpeechSettings,
    pub(super) language: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpeechCheck {
    Connection,
    AzureCredentials,
}

pub(super) fn exact_locale(settings: &CloudSpeechSettings) -> Option<&str> {
    settings
        .locale
        .as_deref()
        .or(settings.aws_language_code.as_deref())
}

pub(super) struct SpeechConsent {
    pub(super) settings: CloudSpeechSettings,
    pub(super) audio: AudioPreferences,
}

impl SpeechConsent {
    pub(super) fn matches(&self, selected: &DesktopSettings) -> bool {
        selected.cloud_speech.as_ref() == Some(&self.settings)
            && selected.preferences.audio == self.audio
    }
}

impl SetupWindow {
    pub(super) fn open_speech_setup(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.answer_setup.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || self.speech_setup.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        match desktop.settings_store.read_existing() {
            Ok(settings) => desktop.settings = settings,
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        }
        let saved = desktop.settings.cloud_speech.as_ref();
        let provider = saved.map_or(CloudSpeechProvider::Deepgram, |saved| saved.provider);
        let model = cx.new(|cx| TextField::endpoint(String::new(), cx));
        let key = new_credential_field(provider, cx);
        let speech_locale = cx.new(|cx| TextField::endpoint(String::new(), cx));
        let google_project = cx.new(|cx| TextField::endpoint(String::new(), cx));
        let endpoint = cx.new(|cx| TextField::speech_endpoint(String::new(), cx));
        // In the order of `Field`.
        let changes = [
            watch(Field::Key, &key, cx),
            watch(Field::Endpoint, &endpoint, cx),
            watch(Field::Locale, &speech_locale, cx),
            watch(Field::Project, &google_project, cx),
            watch(Field::Model, &model, cx),
        ];
        let scroll = ScrollHandle::new();
        let mut editor = SpeechSetup {
            provider,
            region: CloudSpeechRegion::Global,
            model,
            key,
            entered_key: None,
            allow_saved_key: true,
            speech_locale,
            google_project,
            endpoint,
            authentication: CompatibleSpeechAuthentication::ApiKey,
            problem: None,
            unused_key: None,
            anchors: std::array::from_fn(|_| ScrollAnchor::for_handle(scroll.clone())),
            scroll,
            picking_service: saved.is_none(),
            picking_region: false,
            asking_local: false,
            opened_to_ask: false,
            verification: Verification::Editing,
            observed: Default::default(),
            _changes: changes,
        };
        editor.show_service(provider, saved, cx);
        self.speech_setup = Some(editor);
        cx.notify();
    }

    /// Opens the editor on the question whether to leave the saved service.
    pub(super) fn ask_for_local_speech(&mut self, cx: &mut Context<Self>) {
        if self.speech_setup.is_some() {
            return;
        }
        self.open_speech_setup(cx);
        let saved = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.settings.cloud_speech.is_some());
        if let Some(editor) = self.speech_setup.as_mut().filter(|_| saved) {
            editor.asking_local = true;
            editor.opened_to_ask = true;
        }
    }

    pub(super) fn close_speech_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(mut editor) = self.speech_setup.take() {
            editor.clear_key(cx);
            cx.notify();
        }
    }

    /// Undoes one step, and leaves the editor from its first page. It also
    /// stops a check: dropping the job aborts it, and a late result no
    /// longer owns the editor, so it can neither save nor show an error.
    pub(super) fn back_in_speech_setup(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.speech_setup.as_mut() else {
            return;
        };
        let saved = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.settings.cloud_speech.as_ref());
        let page = editor.page();
        if editor.verifying() {
            editor.verification = Verification::Editing;
            cx.notify();
            return;
        }
        match page {
            Page::UseLocal if !editor.opened_to_ask => editor.asking_local = false,
            Page::Test => editor.verification = Verification::Editing,
            Page::Services if saved.is_some() => {
                // A replacement key that was typed stays the intent.
                let allow_saved_key = editor.allow_saved_key;
                let provider = saved.map_or(editor.provider, |saved| saved.provider);
                editor.show_service(provider, saved, cx);
                editor.picking_service = false;
                editor.allow_saved_key = allow_saved_key;
            }
            Page::Region if editor.region_chosen() => editor.picking_region = false,
            Page::Region => editor.picking_service = true,
            Page::Details if !editor.shows_saved(saved) => {
                editor.forget_key(cx);
                editor.picking_service = true;
            }
            Page::UseLocal | Page::Services | Page::Details => {
                self.close_speech_setup(cx);
                return;
            }
        }
        editor.problem = None;
        cx.notify();
    }

    /// Carries out a press in the editor, if it belongs to the page on
    /// screen and nothing else has the window.
    pub(super) fn cloud_speech_step(
        &mut self,
        step: &Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.actions.is_some()
            || !self.settings_accepts_control(window)
            || !self.desktop.as_ref().is_some_and(super::Desktop::is_idle)
        {
            return;
        }
        if let Step::ConsentLanguage(request, language) = *step {
            return self.choose_consent_language(request, language, window, cx);
        }
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| step.belongs_to(editor.page()))
        else {
            return;
        };
        let saved = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.settings.cloud_speech.as_ref());
        match *step {
            Step::Back(_) => return self.back_in_speech_setup(cx),
            Step::Verify => return self.verify_speech_setup(window, cx),
            Step::SendTest(shown) => return self.send_speech_test(shown, window, cx),
            Step::UseLocal => return self.use_local_speech(cx),
            Step::Focus(field) => return editor.focus(field, window, cx),
            // The fields wait for a check that is running.
            _ if !editor.editing() => return,
            Step::RemoveUnusedKey => {
                if let Some((desktop, key)) = self.desktop.as_ref().zip(editor.unused_key.as_mut())
                {
                    key.remove(&desktop.settings_store);
                }
            }
            Step::ThisPc if saved.is_none() => return self.close_speech_setup(cx),
            Step::ThisPc => {
                editor.asking_local = true;
                editor.opened_to_ask = true;
            }
            Step::Service(provider) => {
                self.choose_speech_provider(provider, cx);
                return self.focus_first_empty_field(window, cx);
            }
            Step::Region(region) => {
                self.choose_speech_region(region, cx);
                return self.focus_first_empty_field(window, cx);
            }
            Step::ChooseService => {
                editor.forget_key(cx);
                editor.picking_service = true;
                editor.problem = None;
            }
            Step::ChooseRegion => {
                editor.forget_key(cx);
                editor.picking_region = true;
                editor.problem = None;
            }
            Step::ReplaceKey => {
                editor.forget_key(cx);
                editor.problem = None;
                editor.focus(Field::Key, window, cx);
            }
            Step::SignIn(authentication) => self.choose_speech_authentication(authentication, cx),
            Step::UseSavedKey => self.use_saved_speech_key(cx),
            Step::AskLocal => {
                editor.forget_key(cx);
                editor.asking_local = true;
                editor.opened_to_ask = false;
            }
            // Answered above, without an editor.
            Step::ConsentLanguage(..) => return,
        }
        cx.notify();
    }

    /// A page that asks for a key or an address is ready to type in.
    fn focus_first_empty_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .speech_setup
            .as_ref()
            .filter(|editor| editor.page() == Page::Details)
        else {
            return;
        };
        let saved = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.settings.cloud_speech.as_ref());
        if editor.shows_saved(saved) {
            return;
        }
        editor.focus(
            if editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription {
                Field::Endpoint
            } else {
                Field::Key
            },
            window,
            cx,
        );
    }

    pub(super) fn choose_speech_provider(
        &mut self,
        provider: CloudSpeechProvider,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        editor.picking_service = false;
        if editor.provider != provider {
            let saved = self
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.settings.cloud_speech.as_ref());
            editor.show_service(provider, saved, cx);
        }
        cx.notify();
    }

    pub(super) fn choose_speech_region(
        &mut self,
        region: CloudSpeechRegion,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| editor.editing() && editor.provider.regions().contains(&region))
        else {
            return;
        };
        if editor.region != region {
            editor.clear_key(cx);
        }
        editor.region = region;
        editor.picking_region = false;
        editor.problem = None;
        cx.notify();
    }

    fn choose_speech_authentication(
        &mut self,
        authentication: CompatibleSpeechAuthentication,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| {
            editor.editing()
                && editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription
                && editor.authentication != authentication
        }) else {
            return;
        };
        editor.authentication = authentication;
        editor.problem = None;
        editor.clear_key(cx);
        cx.notify();
    }

    fn use_saved_speech_key(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        if !editor.key.read(cx).has_secret()
            && editor.saved_key_matches_scope(desktop.settings.cloud_speech.as_ref(), cx)
        {
            // Re-enable only the explicit saved-key option. A separate action
            // still owns verification and any approval to send test audio.
            editor.entered_key = None;
            editor.allow_saved_key = true;
            editor.problem = None;
            cx.notify();
        }
    }

    fn verify_speech_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        let probe = match SpeechProbe::from_editor(editor, &desktop.settings, cx) {
            Ok(probe) => probe,
            Err(problem) => {
                if let Some(field) = problem.field {
                    editor.focus(field, window, cx);
                }
                editor.problem = Some(problem);
                cx.notify();
                return;
            }
        };
        if probe.settings.provider == CloudSpeechProvider::AzureFast {
            // Azure can check the key for its region without any audio.
            self.start_speech_probe(probe, SpeechCheck::AzureCredentials, None, window, cx);
        } else if probe.settings.provider.is_chunked() {
            editor.review_test(probe);
            cx.notify();
        } else {
            self.start_speech_probe(probe, SpeechCheck::Connection, None, window, cx);
        }
    }

    fn send_speech_test(&mut self, shown: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ChunkedTestReview { test, probe }) = self
            .speech_setup
            .as_mut()
            .and_then(|editor| editor.verification.take_review(shown))
        {
            self.start_speech_probe(probe, SpeechCheck::Connection, Some(test), window, cx);
        }
    }

    fn start_speech_probe(
        &mut self,
        probe: SpeechProbe,
        check: SpeechCheck,
        test: Option<TestFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        if !SpeechProbe::fields_match(&probe.settings, editor, cx) {
            editor.problem = Some(connection_changed(desktop.settings.interface_language));
            cx.notify();
            return;
        }
        if let Err(error) = probe.check_committed_scope(&desktop.settings_store) {
            editor.problem = Some(not_saved(&error, desktop.settings.interface_language));
            cx.notify();
            return;
        }
        editor.problem = None;
        editor.unused_key = None;
        let expected = probe.settings.clone();
        let checked_saved_route = probe.checked_saved_route().cloned();
        let language = desktop.settings.interface_language;
        let job = desktop.runtime.spawn(probe.verify(check));
        let token = Arc::new(());
        editor.verification = Verification::Checking(Box::new(SpeechJob {
            token: token.clone(),
            abort: job.abort_handle(),
            test,
        }));
        let window = window.window_handle();
        cx.spawn(async move |this, cx| {
            let mut rejected = None;
            let result = match job.await {
                Ok(result) => result.map_err(|error| {
                    if error == CloudSpeechError::Authentication {
                        rejected = checked_saved_route;
                    }
                    refusal(error, &expected, language)
                }),
                Err(_) => Err(Problem::general(parts::localized(
                    "Speech connection verification was interrupted.",
                    language == InterfaceLanguage::Russian,
                ))),
            };
            let _ = this.update(cx, |this, cx| {
                this.complete_probe(&token, &expected, check, result, rejected, cx);
            });
            // What the page still needs gets the keyboard, and with it a
            // place in sight.
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let editor = this.speech_setup.as_ref()?;
                    let field = editor.problem.as_ref()?.field?;
                    editor.focus(field, window, cx);
                    Some(())
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn complete_probe(
        &mut self,
        token: &Arc<()>,
        expected: &CloudSpeechSettings,
        check: SpeechCheck,
        result: Result<SpeechProbe, Problem>,
        rejected: Option<CloudSpeechSettings>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .speech_setup
            .as_ref()
            .is_some_and(|editor| editor.verification.owns(token))
        {
            return;
        }
        if self.display_ui_hidden() {
            self.close_speech_setup(cx);
            return;
        }
        let Some(editor) = self.speech_setup.as_mut() else {
            return;
        };
        editor.verification = Verification::Editing;
        cx.notify();
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        if !SpeechProbe::fields_match(expected, editor, cx) {
            editor.problem = Some(connection_changed(desktop.settings.interface_language));
            return;
        }
        let verified = match result {
            Ok(verified) => verified,
            Err(problem) => {
                if rejected.is_some() && rejected == desktop.settings.cloud_speech {
                    desktop.rejected_speech = rejected;
                }
                // A key that was refused is not worth another try.
                if problem.field == Some(Field::Key) {
                    editor.entered_key = None;
                }
                editor.problem = Some(problem);
                return;
            }
        };
        if check == SpeechCheck::AzureCredentials {
            // A successful key check must return to review before audio can be sent.
            editor.review_test(verified);
            return;
        }
        match verified.publish(&desktop.settings_store, &mut desktop.settings) {
            Ok(unused) => {
                desktop.rejected_speech = None;
                self.finish_speech_setup(unused, cx);
            }
            Err(error) => {
                editor.problem = Some(not_saved(&error, desktop.settings.interface_language));
            }
        }
    }

    fn use_local_speech(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        let previous = desktop.settings.cloud_speech.clone();
        match publish_speech_selection(
            &desktop.settings_store,
            &mut desktop.settings,
            previous.as_ref(),
            None,
            None,
            cloud_speech_credential_store,
        ) {
            Ok(unused) => {
                desktop.rejected_speech = None;
                self.finish_speech_setup(unused, cx);
                self.prepare_model(false, cx);
            }
            Err(error) => {
                editor.problem = Some(not_saved(&error, desktop.settings.interface_language));
            }
        }
        cx.notify();
    }

    /// Closes the editor once its change is saved and nothing is left to
    /// say. A key that stayed is said on the page the change leads to.
    fn finish_speech_setup(&mut self, unused: Option<UnusedKey>, cx: &mut Context<Self>) {
        let Some((desktop, editor)) = self.desktop.as_ref().zip(self.speech_setup.as_mut()) else {
            return;
        };
        if unused.is_none() {
            return self.close_speech_setup(cx);
        }
        let saved = desktop.settings.cloud_speech.as_ref();
        let provider = saved.map_or(editor.provider, |saved| saved.provider);
        editor.show_service(provider, saved, cx);
        editor.allow_saved_key = true;
        editor.asking_local = false;
        editor.picking_service = saved.is_none();
        editor.unused_key = unused;
        cx.notify();
    }
}

impl SpeechSetup {
    /// Shows a service as it is saved, or as it starts.
    fn show_service(
        &mut self,
        provider: CloudSpeechProvider,
        saved: Option<&CloudSpeechSettings>,
        cx: &mut Context<SetupWindow>,
    ) {
        let saved = saved.filter(|saved| saved.provider == provider);
        self.provider = provider;
        // A service with one region needs no choice. One without a global
        // region asks for it before the key it belongs to.
        self.region = match (saved, provider.regions()) {
            (Some(saved), _) => saved.region,
            (None, [region]) => *region,
            (None, _) => CloudSpeechRegion::Global,
        };
        self.picking_region = false;
        self.problem = None;
        self.scroll.set_offset(Default::default());
        let text = |value: Option<&str>| value.unwrap_or_default().to_owned();
        let endpoint = saved.and_then(|saved| saved.compatible_endpoint.as_ref());
        self.authentication = endpoint.map_or(CompatibleSpeechAuthentication::ApiKey, |endpoint| {
            endpoint.authentication
        });
        let model = saved.map_or(suggested_model(provider), |saved| &saved.model);
        for (field, value) in [
            (
                Field::Endpoint,
                text(endpoint.map(CompatibleSpeechEndpoint::url)),
            ),
            (Field::Locale, text(saved.and_then(exact_locale))),
            (
                Field::Project,
                text(saved.and_then(|saved| saved.google_project.as_deref())),
            ),
            (Field::Model, model.to_owned()),
        ] {
            self.observed[field as usize] = value.clone();
            self.field(field)
                .update(cx, |field, cx| field.set(value, cx));
        }
        self.clear_key(cx);
        self.key = new_credential_field(provider, cx);
        self._changes[Field::Key as usize] = watch(Field::Key, &self.key, cx);
    }
}

/// Tells the editor when one of its fields changes.
fn watch(field: Field, input: &Entity<TextField>, cx: &mut Context<SetupWindow>) -> Subscription {
    cx.observe(input, move |this, input, cx| {
        // The field of a service that was left has nothing to say.
        if let Some(editor) = this
            .speech_setup
            .as_mut()
            .filter(|editor| editor.field(field).entity_id() == input.entity_id())
        {
            editor.text_changed(field, cx);
        }
        cx.notify();
    })
}

/// The fields are not the ones the check was about.
fn connection_changed(language: InterfaceLanguage) -> Problem {
    Problem::general(parts::localized(
        "The speech connection changed. Verify the current fields.",
        language == InterfaceLanguage::Russian,
    ))
}

/// Why nothing was tested or saved, in the words of the page.
fn not_saved(error: &anyhow::Error, language: InterfaceLanguage) -> Problem {
    let (english, russian) = if error.to_string() == SETTINGS_CHANGED {
        (
            SETTINGS_CHANGED,
            "Сохранённые настройки расшифровки изменились. Проверьте подключение ещё раз.",
        )
    } else if error.is::<CredentialStoreError>() {
        (
            "Freely couldn't keep the key in Windows Credential Manager. Try again.",
            "Freely не удалось сохранить ключ в диспетчере учётных данных Windows. Повторите попытку.",
        )
    } else {
        (
            "The transcription settings couldn't be saved.",
            "Не удалось сохранить настройки расшифровки.",
        )
    };
    Problem::general(match language {
        InterfaceLanguage::English => english,
        InterfaceLanguage::Russian => russian,
    })
}

/// Why a service did not accept the connection, beside the field that can
/// settle it.
fn refusal(
    error: CloudSpeechError,
    settings: &CloudSpeechSettings,
    language: InterfaceLanguage,
) -> Problem {
    let (field, english, russian) = match error {
        CloudSpeechError::Authentication if settings.requires_credential() => (
            Some(Field::Key),
            "The service didn't accept these details. Check the region and the account's permissions, or enter them again.",
            "Сервис не принял эти данные. Проверьте регион и права аккаунта или введите их заново.",
        ),
        CloudSpeechError::Authentication => (
            Some(Field::Endpoint),
            "The server wants a key. Check the address or choose API key.",
            "Сервер требует ключ. Проверьте адрес или выберите «Ключ API».",
        ),
        CloudSpeechError::RateLimited => (
            None,
            "The service is busy or your limit is used up. Try again later.",
            "Сервис перегружен или лимит исчерпан. Повторите позже.",
        ),
        CloudSpeechError::Configuration | CloudSpeechError::Rejected => (
            // Azure chooses its model by itself.
            Some(if settings.provider == CloudSpeechProvider::AzureFast {
                Field::Locale
            } else {
                Field::Model
            }),
            "Check the model, region, and speech language.",
            "Проверьте модель, регион и язык речи.",
        ),
        _ if settings.provider == CloudSpeechProvider::OpenAiCompatibleTranscription => (
            Some(Field::Endpoint),
            "Freely couldn't reach your server. Check that it is running and that the address is right.",
            "Не удалось связаться с вашим сервером. Проверьте, что он запущен и адрес верный.",
        ),
        _ => (
            None,
            "Freely couldn't reach the speech service. Check your internet connection and try again.",
            "Не удалось связаться с сервисом расшифровки. Проверьте интернет и повторите попытку.",
        ),
    };
    Problem {
        field,
        words: match language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        }
        .to_owned(),
    }
}

fn new_credential_field(
    provider: CloudSpeechProvider,
    cx: &mut Context<SetupWindow>,
) -> Entity<TextField> {
    if provider == CloudSpeechProvider::AwsTranscribe {
        cx.new(TextField::aws_iam_credentials)
    } else {
        cx.new(TextField::secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_connection_points_at_what_settles_it() {
        let refused = |provider, error| {
            let mut settings = CloudSpeechSettings::new(
                provider,
                provider.regions()[0],
                suggested_model(provider).into(),
            );
            settings.compatible_endpoint =
                (provider == CloudSpeechProvider::OpenAiCompatibleTranscription).then(|| {
                    CompatibleSpeechEndpoint::new(
                        "http://127.0.0.1:9/v1/audio/transcriptions",
                        CompatibleSpeechAuthentication::NoAuth,
                    )
                    .unwrap()
                });
            refusal(error, &settings, InterfaceLanguage::English)
        };
        let (deepgram, own_server) = (
            CloudSpeechProvider::Deepgram,
            CloudSpeechProvider::OpenAiCompatibleTranscription,
        );
        let key = refused(deepgram, CloudSpeechError::Authentication);
        assert_eq!(key.field, Some(Field::Key));
        // A server without a key can only be reached at another address.
        let wants_key = refused(own_server, CloudSpeechError::Authentication);
        assert_eq!(wants_key.field, Some(Field::Endpoint));
        let away = refused(own_server, CloudSpeechError::Unavailable);
        assert_eq!(away.field, Some(Field::Endpoint));
        assert!(away.words.starts_with("Freely couldn't reach your server."));
        // The internet is nobody's field.
        assert_eq!(refused(deepgram, CloudSpeechError::Unavailable).field, None);
    }

    #[test]
    fn a_change_that_was_not_saved_says_why_in_the_language_of_the_page() {
        let said = |error: anyhow::Error, language| not_saved(&error, language).words;
        let (english, russian) = (InterfaceLanguage::English, InterfaceLanguage::Russian);
        let changed = || anyhow::anyhow!(SETTINGS_CHANGED);
        assert_eq!(said(changed(), english), SETTINGS_CHANGED);
        assert!(said(changed(), russian).starts_with("Сохранённые настройки расшифровки"));
        let vault = || CredentialStoreError::Platform { status: 5 }.into();
        assert!(said(vault(), english).contains("Windows Credential Manager"));
        assert!(said(vault(), russian).contains("диспетчере учётных данных"));
        // What only a programmer could read stays out of the page.
        let other = anyhow::anyhow!("A replacement speech connection needs a new scope.");
        assert_eq!(
            said(other, english),
            "The transcription settings couldn't be saved."
        );
    }
}
