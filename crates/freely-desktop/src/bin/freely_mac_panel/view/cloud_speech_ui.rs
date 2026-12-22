//! Cloud speech setup keeps credential checks, publication and meeting
//! consent distinct. A verified connection never authorizes a microphone.
mod controls;
mod places;
mod probe;
#[cfg(test)]
mod tests;

use super::api_answers::editor;
use crate::native::provider_fields::Field;
use crate::native::NativePanel;
use crate::view::text;
use crate::{provider_store, Message};
pub(crate) use controls::{render, render_consent, summary};
use freely_desktop::cloud_speech::{
    can_reuse_credential, chunked_speech_details, normalize_aws_transcribe_credential,
    suggested_model, ChunkedSpeechDetails, SpeechDisclosure,
};
use freely_llm::{validate_credential, CredentialStoring};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, CloudSpeechSettingsRequest, CloudSpeechSettingsUpdate,
    MeetingLanguage, MeetingPreparation, MeetingStart, MeetingStartContext, MeetingStartId,
    PanelEvent, WhisperLanguage,
};
use freely_storage::{
    valid_aws_transcribe_language, CloudSpeechProvider as Provider, CloudSpeechRegion as Region,
    CloudSpeechSettings, CompatibleSpeechAuthentication as Authentication,
    CompatibleSpeechEndpoint, DesktopSettings,
};
use freely_stt::CloudSpeechError;
use probe::{probe, retire_credential, speech_vault};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Open,
    Close,
    Select(Option<Provider>),
    Region(Region),
    ChooseRegion,
    FocusModel,
    FocusKey,
    FocusRouteDetail,
    FocusProject,
    SetAuthentication(Authentication),
    /// Takes the key of the last attempt away, for the field to come back.
    UseAnotherKey,
    /// Back from a replacement to the key that is saved.
    UseSavedKey,
    Verify,
    ConfirmChunkedProbe(u64),
    CancelChunkedProbe(u64),
    UseLocal,
    Consent(ConsentDecision),
    /// The language the service listens for, on the consent page of a start.
    ConsentLanguage(MeetingStartId, WhisperLanguage),
    ChooseProvider,
    AskUseLocal,
    CancelUseLocal,
    RemoveUnusedKey(u64),
}

/// Consent belongs to a single start attempt, even when the next attempt
/// uses the same sources, provider, and meeting preferences.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsentDecision {
    Allow(MeetingStartId),
    Cancel(MeetingStartId),
}

enum Status {
    Idle,
    ConfirmingChunked(Box<PendingChunkedProbe>),
    Verifying,
    Saving(Option<CloudSpeechSettings>),
    /// The choice is in use, so the editor has nothing left to say.
    Saved,
    Reload,
    /// A key that nothing uses could not be deleted.
    UnusedKey {
        key: Box<CloudSpeechSettings>,
        again: bool,
    },
    KeyRemoved,
    Error(Failure),
}

impl Status {
    fn unused_key(key: CloudSpeechSettings) -> Self {
        Self::UnusedKey {
            key: Box::new(key),
            again: false,
        }
    }
}

#[derive(Clone, Copy)]
enum Failure {
    Model,
    Key,
    Endpoint,
    AwsCredential,
    AwsLanguage,
    RegionalFields(Provider),
    RegionalCredential(Provider),
    InvalidSavedRoute,
    MissingSavedCredential,
    SavedAuthentication,
    ReenterReplacement,
    SelectionChanged,
    AuthenticationRequired,
    Connection(CloudSpeechError),
    Vault,
    Settings,
    Worker,
    Publication,
}

/// The part of the page a problem is about, so it is said there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Key,
    /// The address of a server, or the language a service listens for.
    Route,
    Model,
    /// Not something one field can settle.
    Connection,
}

impl Failure {
    fn part(self) -> Part {
        match self {
            Self::Key
            | Self::AwsCredential
            | Self::RegionalCredential(_)
            | Self::MissingSavedCredential
            | Self::SavedAuthentication
            | Self::ReenterReplacement
            | Self::AuthenticationRequired
            | Self::Connection(CloudSpeechError::Authentication) => Part::Key,
            Self::Endpoint | Self::AwsLanguage | Self::RegionalFields(_) => Part::Route,
            Self::Model
            | Self::Connection(CloudSpeechError::Configuration | CloudSpeechError::Rejected) => {
                Part::Model
            }
            Self::InvalidSavedRoute
            | Self::SelectionChanged
            | Self::Connection(_)
            | Self::Vault
            | Self::Settings
            | Self::Worker
            | Self::Publication => Part::Connection,
        }
    }
}

/// The page of the editor. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// This Mac or one of the services.
    Service,
    Region,
    /// The key and what else the service needs.
    Details,
    /// The test file, before and while it is sent.
    Test,
    UseLocal,
}

enum ProbeCredential {
    Entered(Zeroizing<String>),
    Saved(CloudSpeechSettings),
    NoAuth,
}

/// What the test sends and to whom, as its page tells it.
#[derive(Clone)]
struct TestFile {
    settings: CloudSpeechSettings,
    details: ChunkedSpeechDetails,
    verified_language: String,
}

struct PendingChunkedProbe {
    test: TestFile,
    credential: ProbeCredential,
}

#[derive(Clone, Copy)]
enum ProbeMode {
    VerifyAndSave,
    AzureCredentials,
}

enum ProbeCompletion {
    Verified {
        request: Box<CloudSpeechSettingsRequest>,
        credential: Option<Zeroizing<String>>,
    },
    AzureCredentials(Box<PendingChunkedProbe>),
}

pub struct Finished(Result<ProbeCompletion, Failure>);

struct StartConsent {
    start: MeetingStart,
    connection: CloudSpeechSettings,
    fallback_language: String,
    disclosure: SpeechDisclosure,
    source_labels: [String; 2],
}

pub(crate) struct CloudSpeechPanel {
    pub(crate) open: bool,
    pub(crate) saved: Option<CloudSpeechSettings>,
    provider: Option<Provider>,
    region: Region,
    authentication: Authentication,
    status: Status,
    checking_saved: Option<uuid::Uuid>,
    rejected_saved: Option<uuid::Uuid>,
    allow_saved_key: bool,
    /// The key the last attempt took out of its field, for as long as the
    /// page that says so is open. A service that refuses it ends that.
    entered_key: Option<Zeroizing<String>>,
    revision: u64,
    cancel: Option<oneshot::Sender<()>>,
    consent: Option<StartConsent>,
    pub(crate) origin: editor::Origin,
    /// The provider list replaces the fields while someone chooses.
    picking: bool,
    /// The region list replaces the fields.
    picking_region: bool,
    /// The allowed test, whose page stays while it runs.
    sent: Option<Box<TestFile>>,
    /// The question before replacing the saved cloud route with local speech.
    confirming_local: bool,
    /// The editor opened with that question, so its answer also leaves.
    opened_to_ask: bool,
}

impl CloudSpeechPanel {
    pub(crate) fn new(saved: Option<CloudSpeechSettings>) -> Self {
        Self {
            open: false,
            provider: saved.as_ref().map(|saved| saved.provider),
            region: saved.as_ref().map_or(Region::Global, |saved| saved.region),
            authentication: saved_authentication(saved.as_ref()),
            saved,
            status: Status::Idle,
            checking_saved: None,
            rejected_saved: None,
            allow_saved_key: true,
            entered_key: None,
            revision: 0,
            cancel: None,
            consent: None,
            origin: editor::Origin::default(),
            picking: false,
            picking_region: false,
            sent: None,
            confirming_local: false,
            opened_to_ask: false,
        }
    }

    fn busy(&self) -> bool {
        matches!(self.status, Status::Verifying | Status::Saving(_))
    }

    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        matches!(self.status, Status::Saving(_))
    }

    pub(crate) fn blocks_start(&self) -> bool {
        matches!(self.status, Status::Saving(_) | Status::Reload) || self.invalid_saved_route()
    }

    pub(crate) fn invalid_saved_route(&self) -> bool {
        matches!(self.status, Status::Error(Failure::InvalidSavedRoute))
            || self.saved_was_rejected()
    }

    /// The service refused the saved key.
    fn saved_was_rejected(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|saved| self.rejected_saved == Some(saved.credential_id))
    }

    pub(super) fn reject_start(&mut self, route: [u8; 32]) {
        let Some(saved) = self.saved.as_ref().filter(|selected| {
            freely_desktop::cloud_speech::speech_route_id(selected) == Some(route)
        }) else {
            return;
        };
        self.rejected_saved = Some(saved.credential_id);
        if !self.busy() && !self.needs_reload() {
            self.status = Status::Error(Failure::SavedAuthentication);
        }
    }

    fn probe_failed(&mut self, failure: Failure) {
        if matches!(
            failure,
            Failure::Connection(CloudSpeechError::Authentication)
                | Failure::AuthenticationRequired
                | Failure::MissingSavedCredential
        ) {
            if let Some(id) = self.checking_saved {
                self.rejected_saved = Some(id);
            }
        }
        // A key that was refused is not worth another try.
        if failure.part() == Part::Key {
            self.entered_key = None;
        }
        self.status = match failure {
            Failure::SelectionChanged => Status::Reload,
            _ => Status::Error(failure),
        };
    }

    pub(crate) fn needs_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn reload(&self, saved: Option<CloudSpeechSettings>) -> Self {
        let mut next = Self::new(saved);
        next.revision = self.revision.wrapping_add(1);
        next.origin = self.origin;
        next.rejected_saved = self.rejected_saved.filter(|id| {
            next.saved
                .as_ref()
                .is_some_and(|route| route.credential_id == *id)
        });
        next
    }

    pub(crate) fn awaiting_consent(&self) -> bool {
        self.consent.is_some()
    }

    pub(crate) fn consent_id(&self) -> Option<MeetingStartId> {
        self.consent
            .as_ref()
            .map(|consent| consent.start.request_id)
    }

    pub(crate) fn persisted_cloud_fallback(&self) -> Option<String> {
        let expected = self.saved.as_ref()?;
        let settings = read_desktop_settings().ok()?;
        (settings.cloud_speech.as_ref() == Some(expected))
            .then_some(settings.preferences.audio.speech_language)
    }

    pub(crate) fn confirm_start(
        &mut self,
        preparation: &MeetingPreparation,
        context: &MeetingStartContext,
        transcription_only: bool,
    ) -> Option<PanelEvent> {
        let consent = self.consent.take()?;
        if self.blocks_start()
            || self.saved.as_ref() != Some(&consent.connection)
            || &consent.start.preparation != preparation
            || &consent.start.context != context
            || consent.start.transcription_only != transcription_only
        {
            return None;
        }
        let mut start = consent.start;
        // For a cloud start this slot binds the unchanged saved fallback.
        // The preparation view keeps the user's separate Whisper draft.
        start.preparation.speech_language = Some(consent.fallback_language);
        Some(PanelEvent::StartWithCloudSpeech {
            start,
            connection: consent.connection,
        })
    }

    pub(crate) fn prepare_start(
        &mut self,
        start: MeetingStart,
        source_labels: [String; 2],
        persisted_fallback: Option<String>,
    ) -> Option<PanelEvent> {
        if self.blocks_start() || self.open || self.awaiting_consent() {
            return None;
        }
        if let Some(connection) = self.saved.clone() {
            let Some(fallback_language) = persisted_fallback else {
                self.status = Status::Reload;
                return None;
            };
            let Ok(disclosure) = SpeechDisclosure::for_meeting(&connection, &fallback_language)
            else {
                self.status = Status::Error(Failure::InvalidSavedRoute);
                return None;
            };
            self.consent = Some(StartConsent {
                start,
                disclosure,
                connection,
                fallback_language,
                source_labels,
            });
            None
        } else {
            Some(PanelEvent::StartPrepared(start))
        }
    }

    /// Asks about the same start again after its speech language changed.
    pub(crate) fn ask_again(
        &mut self,
        request_id: MeetingStartId,
        preparation: MeetingPreparation,
        persisted_fallback: Option<String>,
    ) {
        let Some(consent) = self.consent.take() else {
            return;
        };
        let start = MeetingStart {
            request_id,
            preparation,
            ..consent.start
        };
        self.prepare_start(start, consent.source_labels, persisted_fallback);
    }

    pub(crate) fn cancel_start(&mut self) {
        self.consent = None;
    }

    fn saved_for_selection(&self) -> Option<&CloudSpeechSettings> {
        self.saved
            .as_ref()
            .filter(|saved| Some(saved.provider) == self.provider && saved.region == self.region)
    }

    fn reset_fields(&mut self, panel: &NativePanel, language: MeetingLanguage) {
        self.forget_key(panel);
        let saved = self
            .saved
            .as_ref()
            .filter(|saved| Some(saved.provider) == self.provider);
        let model = saved.map_or_else(
            || self.provider.map_or("", suggested_model),
            |saved| saved.model.as_str(),
        );
        let aws = self.provider == Some(Provider::AwsTranscribe);
        panel.set_speech_model(model, language, aws);
        set_route_field(panel, self.provider, saved, language);
    }

    fn refresh_fields(&mut self, panel: &NativePanel, language: MeetingLanguage) {
        // A key is forgotten as soon as its page is out of sight. The
        // question before a test still belongs to it.
        if !matches!(self.step(), Step::Details | Step::Test) && self.holds_key() {
            self.forget_key(panel);
        }
        let shows = |field| self.fields().any(|shown| shown == field);
        let label = self
            .provider
            .map_or("", |provider| credential_label(provider, language));
        panel.set_speech_key_label(label, "");
        let editable = self.open && !self.busy() && !self.needs_reload();
        let visible = self.open && self.step() == Step::Details;
        let show_key = shows(Field::Key) && !self.holds_key();
        panel.show_speech_fields(
            visible && shows(Field::Model),
            visible && show_key,
            editable,
        );
        panel.show_speech_route_detail(visible && shows(Field::Route), editable);
        panel.show_speech_project(visible && shows(Field::Project), editable);
    }

    pub(crate) fn close(&mut self, panel: &NativePanel) {
        self.open = false;
        self.picking = false;
        self.picking_region = false;
        self.confirming_local = false;
        self.opened_to_ask = false;
        self.entered_key = None;
        self.cancel_start();
        self.cancel_check();
        self.forget_result();
        // An in-flight publication remains owned by the host until its durable outcome.
        panel.show_speech_fields(false, false, false);
        panel.show_speech_route_detail(false, false);
        panel.show_speech_project(false, false);
        panel.forget_speech_text();
    }

    /// A key belongs to the service, the place and the account it was entered
    /// for. The saved one does not come back in its place by itself.
    fn forget_key(&mut self, panel: &NativePanel) {
        if self.entered_key.take().is_some() || panel.has_speech_key_input() {
            self.allow_saved_key = false;
        }
        panel.clear_speech_key();
    }

    /// The key of the last attempt is still here and will be tried again.
    fn holds_key(&self) -> bool {
        self.entered_key.is_some()
    }

    fn asks_for_key(&self) -> bool {
        self.provider != Some(Provider::OpenAiCompatibleTranscription)
            || self.authentication == Authentication::ApiKey
    }

    /// The fields of the details, from the top of the page.
    fn fields(&self) -> impl Iterator<Item = Field> {
        let provider = self.provider;
        let own_server = provider == Some(Provider::OpenAiCompatibleTranscription);
        let locale = provider.is_some_and(uses_locale);
        [
            own_server.then_some(Field::Route),
            self.asks_for_key().then_some(Field::Key),
            locale.then_some(Field::Route),
            (provider == Some(Provider::GoogleCloudSpeech)).then_some(Field::Project),
            (provider != Some(Provider::AzureFast)).then_some(Field::Model),
        ]
        .into_iter()
        .flatten()
    }

    /// The first field that still waits for its text.
    fn missing(&self, text: impl Fn(Field) -> String, typed_key: bool) -> Option<Field> {
        self.fields().find(|field| match field {
            Field::Key => {
                !typed_key
                    && !self.holds_key()
                    && !(self.allow_saved_key && self.saved_key_fits(&text))
            }
            _ => text(*field).trim().is_empty(),
        })
    }

    /// The saved key still belongs to where the page would send it.
    fn saved_key_fits(&self, text: &impl Fn(Field) -> String) -> bool {
        self.saved_for_selection().is_some_and(|saved| {
            saved.requires_credential()
                && match &saved.compatible_endpoint {
                    Some(endpoint) => {
                        CompatibleSpeechEndpoint::new(&text(Field::Route), self.authentication)
                            .as_ref()
                            == Some(endpoint)
                    }
                    None => saved
                        .google_project
                        .as_deref()
                        .is_none_or(|project| project == text(Field::Project)),
                }
        })
    }

    /// A field that changed is no longer what its problem was about. A key
    /// belongs to the project or the address it was entered for.
    pub(super) fn typed_in(
        &mut self,
        field: Field,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) {
        if !self.open || self.busy() || self.step() != Step::Details {
            return;
        }
        if self.settles(field) {
            self.status = Status::Idle;
        }
        if self.moves_key(field) && self.holds_key() {
            self.forget_key(panel);
            self.refresh_fields(panel, language);
        }
    }

    /// Whether the key was entered for what this field says.
    fn moves_key(&self, field: Field) -> bool {
        field == Field::Project
            || (field == Field::Route
                && self.provider == Some(Provider::OpenAiCompatibleTranscription))
    }

    /// Whether the last problem was about this field.
    fn settles(&self, field: Field) -> bool {
        let Status::Error(error) = &self.status else {
            return false;
        };
        match (error, error.part()) {
            // One sentence for all three.
            (Failure::RegionalFields(_), _) => {
                matches!(field, Field::Route | Field::Project | Field::Model)
            }
            // A server that wants a key may be the wrong server.
            (Failure::AuthenticationRequired, _) => matches!(field, Field::Route | Field::Key),
            (_, Part::Key) => field == Field::Key,
            (_, Part::Route) => field == Field::Route,
            (_, Part::Model) => field == Field::Model,
            (_, Part::Connection) => false,
        }
    }

    /// Stops a check, or the question before one. A save stays with the host.
    fn cancel_check(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.sent = None;
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if matches!(
            self.status,
            Status::ConfirmingChunked(_) | Status::Verifying
        ) {
            self.status = Status::Idle;
        }
    }

    /// A result that was read here is no news at the next visit. What still
    /// holds stays: a save with the host, settings to read again, a saved
    /// service that cannot be used and a key left in Keychain.
    fn forget_result(&mut self) {
        if matches!(
            self.status,
            Status::Saved | Status::KeyRemoved | Status::Verifying | Status::ConfirmingChunked(_)
        ) || matches!(self.status, Status::Error(error) if !matches!(
            error,
            Failure::InvalidSavedRoute | Failure::SavedAuthentication
        )) {
            self.status = if self.saved_was_rejected() {
                Status::Error(Failure::SavedAuthentication)
            } else {
                Status::Idle
            };
        }
    }

    fn step(&self) -> Step {
        if self.saved.is_some()
            && (self.confirming_local || matches!(self.status, Status::Saving(None)))
        {
            Step::UseLocal
        } else if self.test().is_some() {
            Step::Test
        } else if self.choosing() {
            Step::Service
        } else if self.picking_region || !self.region_chosen() {
            Step::Region
        } else {
            Step::Details
        }
    }

    /// The test file the page asks about, or is sending.
    fn test(&self) -> Option<&TestFile> {
        match &self.status {
            Status::ConfirmingChunked(probe) => Some(&probe.test),
            _ => self.sent.as_deref(),
        }
    }

    fn region_chosen(&self) -> bool {
        self.provider
            .is_none_or(|provider| allowed(provider, self.region))
    }

    /// Nothing is left to do or to read here.
    pub(crate) fn settled(&self) -> bool {
        self.open && matches!(self.status, Status::Saved)
    }

    /// The saved service opened with its details, so there Back leaves.
    fn shows_saved(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|saved| Some(saved.provider) == self.provider)
    }

    /// Undoes one step. False at the first one, where Back leaves.
    fn step_back(&mut self) -> bool {
        if self.needs_reload() || self.awaiting_save_receipt() {
            return false;
        }
        match self.step() {
            Step::UseLocal => return !self.opened_to_ask,
            Step::Test => {}
            Step::Service if self.saved.is_none() => return false,
            Step::Service => {
                // A replacement key that was typed stays the intent.
                let allow_saved_key = self.allow_saved_key;
                self.open_selection();
                self.allow_saved_key = allow_saved_key;
            }
            Step::Region if self.region_chosen() => self.picking_region = false,
            Step::Region => self.picking = true,
            Step::Details if self.shows_saved() => return false,
            Step::Details => self.picking = true,
        }
        self.cancel_check();
        self.status = Status::Idle;
        true
    }

    fn open_selection(&mut self) {
        self.open = true;
        // The host can finish a save after the editor closed.
        if matches!(self.status, Status::Saved) {
            self.status = Status::Idle;
        }
        self.allow_saved_key = true;
        self.provider = self.saved.as_ref().map(|saved| saved.provider);
        self.region = self
            .saved
            .as_ref()
            .map_or(Region::Global, |saved| saved.region);
        self.authentication = saved_authentication(self.saved.as_ref());
        // Local speech has no fields, so the editor opens on the list.
        self.picking = self.provider.is_none();
        self.picking_region = false;
        self.sent = None;
        self.confirming_local = false;
        self.opened_to_ask = false;
    }

    /// Asks before the saved cloud route gives way to local speech.
    fn ask_to_use_local(&mut self) {
        self.confirming_local = self.saved.is_some();
    }

    /// True once, after the question was asked about a saved cloud route.
    fn confirms_use_local(&mut self) -> bool {
        std::mem::take(&mut self.confirming_local) && self.saved.is_some()
    }

    /// True while the provider list shows instead of the fields.
    pub(super) fn choosing(&self) -> bool {
        self.picking || self.provider.is_none()
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> Option<PanelEvent> {
        // Leaving the key's page, or switching a service, region or way to
        // sign in, clears the native field. The intent to replace the saved
        // key stays, even if validation stops early.
        if self.open
            && matches!(
                action,
                Action::Select(_)
                    | Action::Region(_)
                    | Action::ChooseRegion
                    | Action::ChooseProvider
                    | Action::AskUseLocal
                    | Action::Close
                    | Action::SetAuthentication(_)
                    | Action::Verify
            )
            && panel.has_speech_key_input()
        {
            self.allow_saved_key = false;
        }
        if matches!(action, Action::Close) {
            let step = self.step();
            if !self.step_back() {
                self.close(panel);
                return None;
            }
            self.confirming_local = false;
            if step == Step::Service {
                self.reset_fields(panel, language);
            }
            self.refresh_fields(panel, language);
            return None;
        }
        // Any other step withdraws an open question about local speech.
        if !matches!(action, Action::AskUseLocal | Action::UseLocal) {
            self.confirming_local = false;
        }
        let chosen = matches!(action, Action::Select(_));
        match action {
            Action::Open if !self.open && !self.awaiting_consent() => {
                self.open_selection();
                self.reset_fields(panel, language);
            }
            // The way back from the test also stops one that is running.
            Action::CancelChunkedProbe(revision)
                if matches!(self.status, Status::Verifying) && revision == self.revision =>
            {
                self.cancel_check();
            }
            _ if !self.open || self.busy() || self.needs_reload() => return None,
            Action::ConfirmChunkedProbe(revision) => {
                if let Some(probe) = self.take_chunked_probe(revision) {
                    set_candidate_fields(panel, &probe.test.settings, language);
                    self.sent = Some(Box::new(probe.test.clone()));
                    self.start_probe(
                        probe.test.settings,
                        probe.credential,
                        probe.test.verified_language,
                        ProbeMode::VerifyAndSave,
                        send,
                    );
                }
            }
            Action::CancelChunkedProbe(revision) => {
                if let Some(probe) = self.take_chunked_probe(revision) {
                    set_candidate_fields(panel, &probe.test.settings, language);
                }
            }
            _ if matches!(self.status, Status::ConfirmingChunked(_)) => return None,
            Action::ChooseProvider => self.picking = true,
            // This Mac: asked about while a service is in use, and otherwise
            // nothing to change.
            Action::Select(None) => {
                if self.saved.is_none() {
                    self.close(panel);
                    return None;
                }
                self.ask_to_use_local();
                self.opened_to_ask = true;
            }
            Action::Select(provider) if provider == self.provider => self.picking = false,
            Action::Select(provider) => {
                panel.provider_fields.reset();
                self.picking = false;
                self.picking_region = false;
                self.provider = provider;
                let saved = self
                    .saved
                    .as_ref()
                    .filter(|saved| Some(saved.provider) == provider);
                // A service with one region needs no choice. One without a
                // global region asks for it before the key it belongs to.
                let default_region = provider
                    .and_then(|provider| match provider.regions() {
                        [region] => Some(*region),
                        _ => None,
                    })
                    .unwrap_or(Region::Global);
                self.region = saved.map_or(default_region, |saved| saved.region);
                self.authentication = saved_authentication(saved);
                self.status = Status::Idle;
                self.reset_fields(panel, language);
            }
            Action::Region(region)
                if self
                    .provider
                    .is_some_and(|provider| allowed(provider, region)) =>
            {
                self.picking_region = false;
                if self.region != region {
                    self.region = region;
                    self.forget_key(panel);
                    self.status = Status::Idle;
                }
            }
            Action::SetAuthentication(authentication)
                if self.provider == Some(Provider::OpenAiCompatibleTranscription) =>
            {
                if self.authentication != authentication {
                    self.authentication = authentication;
                    self.forget_key(panel);
                    self.status = Status::Idle;
                }
                if authentication == Authentication::ApiKey {
                    self.refresh_fields(panel, language);
                    panel.focus_speech_key();
                }
            }
            Action::UseAnotherKey => {
                self.forget_key(panel);
                self.status = Status::Idle;
                self.refresh_fields(panel, language);
                panel.focus_speech_key();
            }
            // The key is only offered again. Its check, and any test audio,
            // still wait for a step of their own.
            Action::UseSavedKey => {
                self.entered_key = None;
                panel.clear_speech_key();
                self.allow_saved_key = true;
                self.status = Status::Idle;
            }
            Action::ChooseRegion => self.picking_region = true,
            Action::Verify => {
                self.verify(panel, language, send);
                self.refresh_fields(panel, language);
                // What the page still needs gets the keyboard, and with it a
                // place in sight.
                if let Status::Error(error) = &self.status {
                    show_problem(panel, error.part());
                    match error.part() {
                        Part::Key => panel.focus_speech_key(),
                        Part::Route => panel.focus_speech_route_detail(),
                        Part::Model => panel.focus_speech_model(),
                        Part::Connection => {}
                    }
                }
                return None;
            }
            Action::FocusModel => panel.focus_speech_model(),
            Action::FocusKey => panel.focus_speech_key(),
            Action::FocusRouteDetail => panel.focus_speech_route_detail(),
            Action::FocusProject => panel.focus_speech_project(),
            Action::AskUseLocal => self.ask_to_use_local(),
            Action::RemoveUnusedKey(revision) => {
                self.remove_unused_key(revision, retire_credential);
            }
            Action::CancelUseLocal => {
                if self.opened_to_ask {
                    self.close(panel);
                    return None;
                }
            }
            Action::UseLocal if self.confirms_use_local() => {
                self.status = Status::Saving(None);
                self.refresh_fields(panel, language);
                return Some(PanelEvent::PublishCloudSpeech(Box::new(
                    CloudSpeechSettingsRequest {
                        expected: self.saved.clone(),
                        proposed: None,
                        verified_language: None,
                    },
                )));
            }
            _ => {}
        }
        self.refresh_fields(panel, language);
        // A new server starts with its address. A key's page opens at rest:
        // the menu macOS puts under a focused key covers what it says.
        if chosen
            && self.provider == Some(Provider::OpenAiCompatibleTranscription)
            && self.step() == Step::Details
            && !self.shows_saved()
        {
            panel.focus_speech_route_detail();
        }
        None
    }

    /// `retire` deletes the key, unless the saved service uses it again.
    fn remove_unused_key(
        &mut self,
        revision: u64,
        retire: impl FnOnce(&CloudSpeechSettings) -> bool,
    ) {
        if let Status::UnusedKey { key, again } = &mut self.status {
            if revision == self.revision {
                *again = true;
                if retire(key) {
                    self.status = Status::KeyRemoved;
                }
            }
        }
    }

    fn credential_for_probe(
        &mut self,
        settings: &CloudSpeechSettings,
        entered: &str,
    ) -> Result<ProbeCredential, Failure> {
        let key_error = credential_failure(settings.provider);
        if !settings.requires_credential() {
            return Ok(ProbeCredential::NoAuth);
        }
        if entered.is_empty() {
            let saved = self
                .saved_for_selection()
                .filter(|saved| can_reuse_credential(saved, settings))
                .ok_or(key_error)?;
            if !self.allow_saved_key {
                return Err(Failure::ReenterReplacement);
            }
            return Ok(ProbeCredential::Saved(saved.clone()));
        }
        // The native field is cleared after every attempt. A blank retry
        // must never send the previous key after a failed or cancelled edit.
        self.allow_saved_key = false;
        let key = if settings.provider == Provider::AwsTranscribe {
            normalize_aws_transcribe_credential(entered).map_err(|_| key_error)?
        } else {
            let validated = validate_credential(entered).map_err(|_| key_error)?;
            Zeroizing::new(validated.to_owned())
        };
        Ok(ProbeCredential::Entered(key))
    }

    /// The key for a check: what is typed, or else what was tried last. It
    /// stays here until it is saved, refused or no longer in its place.
    fn take_key(
        &mut self,
        settings: &CloudSpeechSettings,
        typed: Zeroizing<String>,
    ) -> Result<ProbeCredential, Failure> {
        let held = self.entered_key.take();
        let entered = match typed.is_empty() {
            true => held.unwrap_or_default(),
            false => typed,
        };
        let credential = self.credential_for_probe(settings, &entered)?;
        if let ProbeCredential::Entered(key) = &credential {
            self.entered_key = Some(key.clone());
        }
        Ok(credential)
    }

    fn verify(
        &mut self,
        panel: &NativePanel,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) {
        let Some(provider) = self
            .provider
            .filter(|provider| allowed(*provider, self.region))
        else {
            return;
        };
        // The first gap from the top of the page is the one to fill.
        let endpoint = (self.region == Region::CustomEndpoint).then(|| {
            CompatibleSpeechEndpoint::new(&panel.speech_route_detail(), self.authentication)
        });
        if matches!(endpoint, Some(None)) {
            self.status = Status::Error(Failure::Endpoint);
            return;
        }
        let model = if provider == Provider::AzureFast {
            suggested_model(provider).to_owned()
        } else {
            panel.speech_model()
        };
        if model.trim().is_empty()
            || model.len() > 256
            || model.chars().any(char::is_control)
            || (provider.is_chunked() && model.trim() != model)
        {
            self.status = Status::Error(Failure::Model);
            return;
        }
        let settings = match self.region {
            Region::AwsTranscribe(region) => {
                let code = panel.speech_route_detail();
                if !valid_aws_transcribe_language(&code) {
                    self.status = Status::Error(Failure::AwsLanguage);
                    return;
                }
                CloudSpeechSettings::new_aws(region, code, model)
            }
            Region::CustomEndpoint => {
                let Some(endpoint) = endpoint.flatten() else {
                    return;
                };
                CloudSpeechSettings::new_openai_compatible(endpoint, model)
            }
            Region::GoogleCloudSpeech(region) => CloudSpeechSettings::new_google(
                region,
                panel.speech_project(),
                panel.speech_route_detail(),
                model,
            ),
            Region::AzureSpeech(region) => {
                CloudSpeechSettings::new_azure_fast(region, panel.speech_route_detail())
            }
            Region::YandexSpeechKit(region) => {
                CloudSpeechSettings::new_yandex(region, panel.speech_route_detail(), model)
            }
            region => CloudSpeechSettings::new(provider, region, model),
        };
        if Provider::REGIONAL_PROVIDERS.contains(&provider) && !settings.valid() {
            self.status = Status::Error(Failure::RegionalFields(provider));
            return;
        }
        let typed = Zeroizing::new(panel.read_and_clear_speech_key());
        let credential = match self.take_key(&settings, typed) {
            Ok(credential) => credential,
            Err(error) => {
                self.status = Status::Error(error);
                return;
            }
        };
        self.checking_saved = self
            .saved
            .as_ref()
            .filter(|saved| {
                freely_desktop::cloud_speech::rechecks_saved_route(
                    saved,
                    &settings,
                    matches!(credential, ProbeCredential::Entered(_)),
                )
            })
            .map(|saved| saved.credential_id);
        let verified_language = if let Some(language) = settings
            .locale
            .as_ref()
            .or(settings.aws_language_code.as_ref())
        {
            language.clone()
        } else {
            let Ok(current) = read_desktop_settings() else {
                self.status = Status::Error(Failure::Settings);
                return;
            };
            current.preferences.audio.speech_language
        };
        if provider == Provider::AzureFast {
            set_candidate_fields(panel, &settings, language);
            self.start_probe(
                settings,
                credential,
                verified_language,
                ProbeMode::AzureCredentials,
                send,
            );
        } else if provider.is_chunked() {
            match chunked_speech_details(&settings) {
                Ok(details) => {
                    self.revision = self.revision.wrapping_add(1);
                    self.status = Status::ConfirmingChunked(Box::new(PendingChunkedProbe {
                        test: TestFile {
                            settings,
                            details,
                            verified_language,
                        },
                        credential,
                    }));
                }
                Err(error) => self.status = Status::Error(Failure::Connection(error)),
            }
        } else {
            set_candidate_fields(panel, &settings, language);
            self.start_probe(
                settings,
                credential,
                verified_language,
                ProbeMode::VerifyAndSave,
                send,
            );
        }
    }

    fn take_chunked_probe(&mut self, revision: u64) -> Option<PendingChunkedProbe> {
        if revision != self.revision || !matches!(self.status, Status::ConfirmingChunked(_)) {
            return None;
        }
        let Status::ConfirmingChunked(probe) = std::mem::replace(&mut self.status, Status::Idle)
        else {
            unreachable!();
        };
        Some(*probe)
    }

    fn start_probe(
        &mut self,
        settings: CloudSpeechSettings,
        credential: ProbeCredential,
        verified_language: String,
        mode: ProbeMode,
        send: UnboundedSender<Message>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        let revision = self.revision;
        let request = Box::new(CloudSpeechSettingsRequest {
            expected: self.saved.clone(),
            proposed: Some(settings),
            verified_language: Some(verified_language),
        });
        let worker = crate::worker::spawn(
            "freely-cloud-speech-verify",
            send,
            move || probe(request, credential, mode),
            Err(Failure::Worker),
            move |outcome| Message::CloudSpeechFinished(revision, Finished(outcome)),
        );
        if let Ok(cancel) = worker {
            self.cancel = Some(cancel);
            self.status = Status::Verifying;
        } else {
            self.status = Status::Error(Failure::Worker);
        }
    }

    pub(crate) fn finished(
        &mut self,
        revision: u64,
        outcome: Finished,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) -> Option<PanelEvent> {
        if !self.open || revision != self.revision || !matches!(self.status, Status::Verifying) {
            return None;
        }
        self.cancel = None;
        if !matches!(outcome.0, Ok(ProbeCompletion::Verified { .. })) {
            // What went wrong is said beside what can be changed.
            self.sent = None;
        }
        let event = match outcome.0 {
            Ok(ProbeCompletion::AzureCredentials(probe)) => {
                self.revision = self.revision.wrapping_add(1);
                self.status = Status::ConfirmingChunked(probe);
                None
            }
            Ok(ProbeCompletion::Verified {
                request,
                credential,
            }) => {
                let staged = request
                    .proposed
                    .as_ref()
                    .is_some_and(|settings| match credential {
                        Some(key) => {
                            speech_vault(settings).is_ok_and(|vault| vault.save(&key).is_ok())
                        }
                        None => !settings.requires_credential(),
                    });
                if staged {
                    self.status = Status::Saving(request.proposed.clone());
                    Some(PanelEvent::PublishCloudSpeech(request))
                } else {
                    if let Some(settings) = &request.proposed {
                        let _ = retire_credential(settings);
                    }
                    self.sent = None;
                    self.status = Status::Error(Failure::Vault);
                    None
                }
            }
            Err(error) => {
                self.probe_failed(error);
                None
            }
        };
        self.refresh_fields(panel, language);
        // The answer comes on its own, so the keyboard stays where it is.
        if let Status::Error(error) = &self.status {
            show_problem(panel, error.part());
        }
        event
    }

    pub(crate) fn saved(
        &mut self,
        result: Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) {
        let Status::Saving(staged) = &mut self.status else {
            return;
        };
        self.sent = None;
        self.status = match result {
            Ok(update) if update.saved == *staged => {
                self.saved = update.saved;
                self.rejected_saved = None;
                self.allow_saved_key = true;
                self.entered_key = None;
                if update.durability_warning {
                    Status::Reload
                } else {
                    update
                        .retired
                        .filter(|retired| !retire_credential(retired))
                        .map_or(Status::Saved, Status::unused_key)
                }
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => staged
                .take()
                .filter(|staged| !retire_credential(staged))
                .map_or(Status::Error(Failure::Publication), Status::unused_key),
            Err(ApiAnswerSettingsFailure::SelectionChanged) => {
                if let Some(staged) = staged.take() {
                    let _ = retire_credential(&staged);
                }
                Status::Reload
            }
            Ok(_) | Err(ApiAnswerSettingsFailure::PublicationUnknown(_)) => Status::Reload,
        };
        if self.open {
            self.refresh_fields(panel, language);
        }
    }
}

/// These listen for one language, which is typed beside their key.
fn uses_locale(provider: Provider) -> bool {
    provider == Provider::AwsTranscribe || Provider::REGIONAL_PROVIDERS.contains(&provider)
}

fn allowed(provider: Provider, region: Region) -> bool {
    provider.regions().contains(&region)
}

fn credential_label(provider: Provider, language: MeetingLanguage) -> &'static str {
    match provider {
        Provider::AwsTranscribe => text(language, "Access key JSON", "JSON с ключом"),
        Provider::GoogleCloudSpeech => text(language, "Access token", "Токен доступа"),
        Provider::AzureFast => text(language, "Resource key", "Ключ ресурса"),
        _ => text(language, "API key", "Ключ API"),
    }
}

fn credential_failure(provider: Provider) -> Failure {
    match provider {
        Provider::AwsTranscribe => Failure::AwsCredential,
        Provider::GoogleCloudSpeech | Provider::AzureFast | Provider::YandexSpeechKit => {
            Failure::RegionalCredential(provider)
        }
        _ => Failure::Key,
    }
}

fn saved_authentication(settings: Option<&CloudSpeechSettings>) -> Authentication {
    settings
        .and_then(|settings| settings.compatible_endpoint.as_ref())
        .map_or(Authentication::ApiKey, |endpoint| endpoint.authentication)
}

fn set_candidate_fields(
    panel: &NativePanel,
    settings: &CloudSpeechSettings,
    language: MeetingLanguage,
) {
    panel.set_speech_model(
        &settings.model,
        language,
        settings.provider == Provider::AwsTranscribe,
    );
    set_route_field(panel, Some(settings.provider), Some(settings), language);
}

fn set_route_field(
    panel: &NativePanel,
    provider: Option<Provider>,
    saved: Option<&CloudSpeechSettings>,
    language: MeetingLanguage,
) {
    match provider {
        Some(Provider::AwsTranscribe) => panel.set_speech_route_detail(
            saved
                .and_then(|saved| saved.aws_language_code.as_deref())
                .unwrap_or(""),
            text(language, "Speech language", "Язык речи"),
            text(language, "For example, en-US", "Например, ru-RU"),
        ),
        Some(Provider::OpenAiCompatibleTranscription) => panel.set_speech_route_detail(
            saved
                .and_then(|saved| saved.compatible_endpoint.as_ref())
                .map_or("", CompatibleSpeechEndpoint::url),
            text(language, "Server address", "Адрес сервера"),
            "https://server.example/v1/audio/transcriptions",
        ),
        Some(provider) if Provider::REGIONAL_PROVIDERS.contains(&provider) => {
            let placeholder = if provider == Provider::YandexSpeechKit {
                text(
                    language,
                    "For example, ru-RU, or auto",
                    "Например, ru-RU или auto",
                )
            } else {
                text(language, "For example, en-US", "Например, ru-RU")
            };
            panel.set_speech_route_detail(
                saved
                    .and_then(|saved| saved.locale.as_deref())
                    .unwrap_or(""),
                text(language, "Speech language", "Язык речи"),
                placeholder,
            );
            if provider == Provider::GoogleCloudSpeech {
                panel.set_speech_project(
                    saved
                        .and_then(|saved| saved.google_project.as_deref())
                        .unwrap_or(""),
                    text(language, "Project", "Проект"),
                    text(language, "Project ID or number", "ID или номер проекта"),
                );
            }
        }
        _ => {}
    }
}

/// Brings a problem into sight, for a panel too small to show all fields.
fn show_problem(panel: &NativePanel, part: Part) {
    let fields = &panel.provider_fields;
    match part {
        Part::Key => fields.show(Field::Key),
        Part::Route => fields.show(Field::Route),
        Part::Model => fields.show(Field::Model),
        Part::Connection => fields.to_top(),
    }
}

fn read_desktop_settings() -> Result<DesktopSettings, Failure> {
    provider_store::read().map_err(|_| Failure::Settings)
}
