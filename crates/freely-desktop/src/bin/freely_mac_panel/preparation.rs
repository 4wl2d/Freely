//! Meeting preparation state shared by the primary panel and Settings.
//! A selected source is checked against the inventory revision that was
//! displayed. Cloud speech additionally requires a one-use consent decision.
mod controls;
mod guide;
mod setup;
mod speech;
#[cfg(test)]
pub(super) mod tests;

use crate::model::{LocalModelScan, ModelControlOrigin, ModelPreparation, ModelState};
use crate::settings_window::{AnswerSettingsEditor, SettingsSection};
use crate::view::meeting_context::Action as MeetingContextAction;
use crate::view::{
    cloud_speech_ui, text,
    welcome::{Action as WelcomeAction, ReviewDetour, SetupPage},
    whisper_language::NextWhisperLanguage,
    PanelView,
};
use crate::Message;
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
pub(crate) use freely_desktop::page;
use freely_desktop::theme::Tone;
use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSettingsFailure, HintShortcutAvailability, MeetingLanguage,
    MeetingMicrophone, MeetingPreparation, MeetingStart, MeetingSystemAudio, PanelEvent,
    ToggleShortcutState, WhisperLanguage,
};
use freely_platform_mac::audio_capture::{
    application_name, default_microphone, list_audio_applications, list_microphones,
    AudioApplication, MicrophoneDevice,
};
use freely_storage::DesktopLocalSpeechModel;
use gpui::FocusHandle;
pub(crate) use guide::render as render_guide;
use objc2_foundation::NSString;
pub(crate) use setup::{
    done, providers, render, saved_connection, saved_editor, sharing, sharing_by_key,
    start_promise, start_status,
};
pub(crate) use speech::sound_and_speech_options;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

pub(crate) fn reconnect_guidance(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Freely couldn't access your saved AI model. Reconnect it or choose transcription only.",
        "Нет доступа к сохранённой модели ИИ. Подключите её заново или выберите только расшифровку.",
    )
}

#[derive(Clone, PartialEq)]
pub(crate) struct SetupChoice {
    pub origin: ModelControlOrigin,
    revision: u64,
    value: Choice,
}

#[derive(Clone, PartialEq)]
enum Choice {
    Microphone(MeetingMicrophone),
    SystemAudio(MeetingSystemAudio),
    /// Turns All system audio back on for the next meeting after Freely
    /// turned it off at the end of the last one or at launch.
    RestoreAllSystemAudio,
    Model(DesktopLocalSpeechModel),
    /// Switching models while a download runs stops it, so it is confirmed.
    ConfirmModel(DesktopLocalSpeechModel),
    KeepModel,
    /// Shows or hides the Whisper variants that are not recommended. The
    /// value never changes, so its VoiceOver node survives the press.
    ToggleAllModels,
    /// Shows or hides the apps beyond the first few.
    ToggleMoreApps,
    /// Shows or hides the ways to connect another AI, on Prepare.
    ToggleConnections,
    /// The speech language for the next meeting. It is saved at once where
    /// possible, and always with the next Start.
    SpeechLanguage(WhisperLanguage),
    TranscriptionOnly(bool),
    Refresh,
    /// Opens the choices behind one row of Prepare, or returns to the rows.
    /// The value never changes, so its VoiceOver node survives the press.
    ToggleSection(Section),
    OpenNotes,
    /// Opens one connection's editor from Prepare.
    Connect(AnswerSettingsEditor),
    /// Goes from Review to the apps Freely can hear.
    ChooseCallApp,
    /// Opens the speech service editor from Prepare.
    CloudSpeech,
    /// Opens it at the local option, which it confirms before it replaces
    /// the saved service.
    LocalSpeech,
    /// A recovery from a failed start. Its own values keep its VoiceOver
    /// nodes apart from the page's controls.
    Recover(controls::Recovery),
    /// Puts the failed start away until the next one.
    DismissStartError,
}

/// What the show-or-hide shortcut does now, so Welcome and Settings never
/// promise keys that another app took, that were rebound, or that are off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToggleHint {
    /// These keys show or hide Freely from any app.
    Works(String),
    /// These keys are already taken.
    InUse(String),
    /// macOS did not accept these keys.
    Unavailable(String),
    /// No keys show Freely; the menu bar does.
    Off,
}

impl ToggleHint {
    pub(crate) fn of(state: Option<ToggleShortcutState>) -> Self {
        let Some((chord, availability)) =
            state.and_then(|state| state.chord.map(|chord| (chord.label(), state.availability)))
        else {
            return Self::Off;
        };
        match availability {
            HintShortcutAvailability::Available => Self::Works(chord),
            HintShortcutAvailability::Conflict => Self::InUse(chord),
            HintShortcutAvailability::Unavailable => Self::Unavailable(chord),
            HintShortcutAvailability::Disabled => Self::Off,
        }
    }

    /// The keys to show beside the hint, if any.
    pub(crate) fn keys(&self) -> Option<&str> {
        match self {
            Self::Works(keys) | Self::InUse(keys) | Self::Unavailable(keys) => Some(keys),
            Self::Off => None,
        }
    }

    /// The words after the keys on Welcome, as in "⌘\ shows or hides it".
    pub(crate) fn welcome_tail(&self, language: MeetingLanguage) -> Option<&'static str> {
        let tr = |english, russian| text(language, english, russian);
        match self {
            Self::Works(_) => Some(tr("shows or hides it", "показывает и скрывает его")),
            Self::InUse(_) => Some(tr("is already in use", "уже занято")),
            Self::Unavailable(_) => Some(tr("isn't available now", "сейчас недоступно")),
            Self::Off => None,
        }
    }

    /// The Settings row: its tone and what it says about the keys.
    pub(crate) fn status(&self, language: MeetingLanguage) -> (Tone, &'static str) {
        let tr = |english, russian| text(language, english, russian);
        match self {
            Self::Works(_) => (
                Tone::Neutral,
                tr(
                    "Works in any app. No Accessibility access needed.",
                    "Работает в любом приложении. Универсальный доступ не нужен.",
                ),
            ),
            Self::InUse(_) => (
                Tone::Warning,
                tr(
                    "These keys are already in use. Open Freely from the menu bar instead.",
                    "Это сочетание уже занято. Открывайте Freely из строки меню.",
                ),
            ),
            Self::Unavailable(_) => (
                Tone::Warning,
                tr(
                    "macOS didn't accept these keys. Open Freely from the menu bar instead.",
                    "macOS не приняла это сочетание. Открывайте Freely из строки меню.",
                ),
            ),
            // Shortcuts turned off and no keys set read the same: the
            // shortcut does nothing now.
            Self::Off => (
                Tone::Neutral,
                tr(
                    "The shortcut is off. Open Freely from the menu bar.",
                    "Сочетание выключено. Открывайте Freely из строки меню.",
                ),
            ),
        }
    }

    /// Welcome's line as written: the menu bar, then any keys and what
    /// they do now.
    pub(crate) fn welcome_words(&self, language: MeetingLanguage) -> String {
        let place = text(
            language,
            "Freely lives in the menu bar",
            "Freely живёт в строке меню",
        );
        match (self.keys(), self.welcome_tail(language)) {
            (Some(keys), Some(tail)) => format!("{place} · {keys} {tail}"),
            _ => place.to_owned(),
        }
    }

    /// What VoiceOver reads as the Settings row's value: the keys or Off,
    /// as the row shows them, then the row's status.
    pub(crate) fn spoken(&self, language: MeetingLanguage) -> String {
        let keys = self
            .keys()
            .unwrap_or_else(|| text(language, "Off", "Выключено"));
        format!("{keys}. {}", self.status(language).1)
    }
}

/// Whether the interface language chosen before a meeting is saved yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LanguageSave {
    /// Nothing was chosen since launch.
    #[default]
    Unchanged,
    /// Saved at once, so it survives quitting Freely.
    Saved,
    /// Freely could not save it now. Start saves it with the meeting.
    WithNextStart,
}

/// The rows of Prepare that open their choices in place of the rows. Meeting
/// notes open their own editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Audio,
    Speech,
    Answers,
}

pub(super) struct Preparation {
    pub choices: MeetingPreparation,
    pub(super) transcription_only: bool,
    pub(super) pending_start: Option<freely_mac_host::protocol::MeetingStartId>,
    pub(super) reviewed_answer: Option<Box<AnswerRouteSelection>>,
    pub(super) page: SetupPage,
    pub(super) setup_focus: Option<FocusHandle>,
    inventory: SourceInventory,
    choice_revision: u64,
    pub submitting: bool,
    pub model: Option<ModelPreparation>,
    pub local_speech: DesktopLocalSpeechModel,
    pub(super) next_whisper_language: NextWhisperLanguage,
    local_speech_status: LocalSpeechStatus,
    all_whisper_variants: bool,
    more_apps: bool,
    more_connections: bool,
    /// The connections have just opened, and the page has not shown them yet.
    show_connections: Rc<Cell<bool>>,
    /// The same for the question or the problem that a press on a model
    /// brought up.
    show_model_note: Rc<Cell<bool>>,
    /// Set when Review sends the user back to fix one step.
    pub(super) review_detour: Option<ReviewDetour>,
    /// A model choice waiting for confirmation because it stops a
    /// download, with the Cancel control of that download. A later
    /// download has another control, so the question never comes back.
    pending_model: Option<(DesktopLocalSpeechModel, crate::model::ModelControl)>,
    /// The row of Prepare whose choices are open.
    pub(super) expanded: Option<Section>,
    /// Local models found on disk when speech was last checked. Only a
    /// hint for the picker: Start verifies the selected model again.
    pub(super) local_models: LocalModelScan,
    /// Freely turned All system audio off after a meeting or at launch,
    /// and the user has not chosen meeting audio since.
    pub(super) broad_audio_cleared: bool,
    /// The call app was chosen for the user once. What they choose instead
    /// stays.
    call_app_suggested: bool,
    /// Whether the interface language chosen since launch is saved.
    pub(super) language_save: LanguageSave,
    /// A meeting ran since the last Start, so a leftover session error
    /// belongs to that meeting, not to a start.
    pub(super) meeting_ran: bool,
    /// Whether the meeting that just ended left a file, noted when Prepare
    /// first draws after it. The receipt itself can be dismissed.
    kept: OnceCell<bool>,
    /// The start error the user dismissed or acted on. It stays hidden
    /// until the error changes.
    pub(super) dismissed_error: Option<String>,
}

enum LocalSpeechStatus {
    Idle,
    Saving(DesktopLocalSpeechModel),
    Rejected,
    Reload,
}

impl Preparation {
    pub fn new(
        mut choices: MeetingPreparation,
        local_speech: DesktopLocalSpeechModel,
        page: SetupPage,
        model: Option<ModelPreparation>,
    ) -> Self {
        // A broad source is an explicit choice for the next meeting.
        let broad_audio_cleared =
            matches!(choices.system_audio, MeetingSystemAudio::AllSystemAudio);
        if broad_audio_cleared {
            choices.system_audio = MeetingSystemAudio::Off;
        }
        // A new profile says English although nobody chose it, and a call may
        // be in any language.
        if !choices.onboarding_completed
            && matches!(choices.speech_language.as_deref(), None | Some("en"))
        {
            choices.speech_language = Some(WhisperLanguage::Auto.preference().to_owned());
        }
        Self {
            page,
            setup_focus: None,
            choice_revision: 0,
            transcription_only: false,
            pending_start: None,
            reviewed_answer: None,
            choices,
            inventory: if page == SetupPage::Preparation {
                SourceInventory::read()
            } else {
                SourceInventory::default()
            },
            submitting: false,
            model,
            local_speech,
            next_whisper_language: NextWhisperLanguage::default(),
            local_speech_status: LocalSpeechStatus::Idle,
            all_whisper_variants: false,
            more_apps: false,
            more_connections: false,
            show_connections: Rc::default(),
            show_model_note: Rc::default(),
            review_detour: None,
            pending_model: None,
            expanded: None,
            local_models: LocalModelScan::default(),
            broad_audio_cleared,
            call_app_suggested: false,
            language_save: LanguageSave::Unchanged,
            meeting_ran: false,
            kept: OnceCell::new(),
            dismissed_error: None,
        }
    }

    /// The host turned a saved All system audio choice off at launch, as
    /// it does after each meeting. Prepare says so and offers it again.
    pub(crate) fn with_system_audio_reset(mut self, reset: bool) -> Self {
        if reset && self.choices.system_audio == MeetingSystemAudio::Off {
            self.broad_audio_cleared = true;
        }
        self
    }

    /// Changes the interface language and saves it at once where Freely
    /// can, so quitting before the next meeting keeps it. Returns whether
    /// the language changed.
    pub(crate) fn set_interface_language(&mut self, language: MeetingLanguage) -> bool {
        if language == self.choices.interface_language {
            return false;
        }
        self.choices.interface_language = language;
        self.language_save =
            if crate::view::answer_models_settings::save_interface_language(language) {
                LanguageSave::Saved
            } else {
                LanguageSave::WithNextStart
            };
        true
    }

    pub fn choose_local_speech(&mut self, selection: DesktopLocalSpeechModel) -> bool {
        if self.submitting || self.local_speech_busy() || selection == self.local_speech {
            return false;
        }
        if let DesktopLocalSpeechModel::Whisper { model_id } = &selection {
            if !WHISPER_ENGINE_LINKED
                || !whisper_models().is_ok_and(|variants| {
                    variants
                        .iter()
                        .any(|variant| variant.manifest().id == *model_id)
                })
            {
                return false;
            }
        }
        self.local_speech_status = LocalSpeechStatus::Saving(selection);
        true
    }

    pub fn local_speech_saved(
        &mut self,
        result: Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>,
    ) -> bool {
        let LocalSpeechStatus::Saving(expected) = &self.local_speech_status else {
            return false;
        };
        match result {
            Ok(model) if model == *expected => {
                self.local_speech = model;
                self.local_speech_status = LocalSpeechStatus::Idle;
                true
            }
            Err(ApiAnswerSettingsFailure::Rejected(_)) => {
                self.local_speech_status = LocalSpeechStatus::Rejected;
                self.show_model_note.set(true);
                false
            }
            _ => {
                self.local_speech_status = LocalSpeechStatus::Reload;
                self.show_model_note.set(true);
                false
            }
        }
    }

    pub(super) fn recover_speech(
        &mut self,
        saved: &DesktopLocalSpeechModel,
        language: Option<&str>,
        idle: bool,
    ) -> bool {
        self.next_whisper_language
            .recover(&mut self.choices.speech_language, language);
        if matches!(self.local_speech_status, LocalSpeechStatus::Reload)
            || (idle && !self.local_speech_busy() && self.local_speech != *saved)
        {
            self.local_speech = saved.clone();
            self.local_speech_status = LocalSpeechStatus::Idle;
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn lose_speech_save(&mut self) {
        self.local_speech_status = LocalSpeechStatus::Reload;
    }

    /// The speech model or Whisper language save needs a fresh read of
    /// the saved settings.
    pub(crate) fn speech_needs_reload(&self) -> bool {
        matches!(self.local_speech_status, LocalSpeechStatus::Reload)
            || self.next_whisper_language.needs_reload()
    }

    /// Which saved choices the page on screen shows with their own Reload
    /// settings: speech, AI answers and meeting notes.
    pub(crate) fn rows_with_reload(&self) -> [bool; 3] {
        match (self.page, self.expanded) {
            (SetupPage::Preparation, None) | (SetupPage::Ready, _) => {
                [true, !self.transcription_only, true]
            }
            (SetupPage::Speech, _) | (_, Some(Section::Speech)) => [true, false, false],
            (_, Some(Section::Answers)) => [false, !self.transcription_only, false],
            (SetupPage::Answers | SetupPage::AnswerConnections, _) => [false, true, false],
            _ => [false; 3],
        }
    }

    /// The person has closed the explanation of `error`.
    pub(crate) fn has_put_away(&self, error: &str) -> bool {
        self.dismissed_error.as_deref() == Some(error)
    }

    /// A model download is running, so switching models would stop it.
    pub(super) fn model_downloading(&self) -> bool {
        self.model.as_ref().is_some_and(|model| {
            matches!(
                model.state,
                ModelState::Downloading | ModelState::Progress(_)
            )
        })
    }

    /// A local speech choice whose save could not be confirmed. Only a
    /// reload of the saved settings clears it.
    pub(super) fn local_speech_needs_reload(&self) -> bool {
        matches!(self.local_speech_status, LocalSpeechStatus::Reload)
            || self.next_whisper_language.needs_reload()
    }

    pub fn local_speech_busy(&self) -> bool {
        self.next_whisper_language.blocks_start()
            || matches!(
                self.local_speech_status,
                LocalSpeechStatus::Saving(_) | LocalSpeechStatus::Reload
            )
    }

    pub fn session_started(&mut self) {
        // Starting the helper alone doesn't mean it could capture audio.
        self.submitting = false;
    }

    pub(super) fn capture_ready(&mut self, request: freely_mac_host::protocol::MeetingStartId) {
        // A cancelled consent or failed launch did not consume this opt-out.
        if self.pending_start == Some(request) {
            self.pending_start = None;
            // The start saved every choice, the interface language too.
            self.language_save = LanguageSave::Unchanged;
            self.choices.onboarding_completed = true;
            self.change_page(SetupPage::Preparation);
            self.transcription_only = false;
        }
    }

    pub fn session_ended(&mut self) {
        // A start still waiting for capture failed; one that reached
        // capture ran, so its later errors belong to that meeting.
        self.meeting_ran = self.pending_start.is_none();
        self.kept = OnceCell::new();
        self.pending_start = None;
        self.expanded = None;
        // All system audio also captures notifications and every other
        // app, so each meeting asks for it again. Prepare says so.
        if matches!(
            self.choices.system_audio,
            MeetingSystemAudio::AllSystemAudio
        ) {
            self.choices.system_audio = MeetingSystemAudio::Off;
            self.broad_audio_cleared = true;
        }
        self.refresh_sources();
    }

    /// Drafts the speech language for the next meeting and saves it at once
    /// where Freely can. Start saves the draft as well.
    pub(crate) fn set_speech_language(&mut self, language: WhisperLanguage) {
        let value = Some(language.preference().to_owned());
        if self.choices.speech_language != value {
            self.choices.speech_language = value;
            self.save_speech_language();
        }
    }

    fn save_speech_language(&self) {
        if let Some(language) = crate::view::whisper_language::draft_choice(self) {
            let _ = crate::view::answer_models_settings::save_speech_language(language);
        }
    }

    /// The model switch that waits for confirmation while the download it
    /// would stop is still running.
    pub(super) fn pending_switch(&self) -> Option<&DesktopLocalSpeechModel> {
        let (model, download) = self.pending_model.as_ref()?;
        (*model != self.local_speech && self.running_download() == Some(*download)).then_some(model)
    }

    fn running_download(&self) -> Option<crate::model::ModelControl> {
        self.model
            .as_ref()
            .and_then(|model| model.control(ModelControlOrigin::Preparation, true))
    }

    /// Whether Prepare should say that All system audio was turned off
    /// and offer to turn it back on.
    pub(super) fn offers_all_system_audio(&self) -> bool {
        self.broad_audio_cleared
            && !self.submitting
            && self.choices.system_audio == MeetingSystemAudio::Off
    }

    pub(super) fn refresh_sources(&mut self) {
        self.inventory = SourceInventory::read();
        self.choice_revision = self.choice_revision.wrapping_add(1);
    }

    pub(super) fn check_initial_microphone(&mut self) {
        // On a Mac without an input, the fresh-profile default is not a
        // usable choice. Leave both sources off until the user picks one.
        if self.choices.microphone == MeetingMicrophone::SystemDefault
            && self.choices.system_audio == MeetingSystemAudio::Off
            && !self.inventory.default_microphone
        {
            self.choices.microphone = MeetingMicrophone::Off;
        }
    }

    /// A first call is worth both sides of it, so the one call app that is
    /// open is chosen until the user chooses otherwise. With several open
    /// Freely cannot know which one the call is in.
    pub(super) fn suggest_call_app(&mut self) {
        if self.call_app_suggested || self.choices.system_audio != MeetingSystemAudio::Off {
            return;
        }
        let mut open = self.inventory.call_apps();
        if let (Some(app), None) = (open.next(), open.next()) {
            self.choices.system_audio = MeetingSystemAudio::Application {
                bundle_id: app.bundle_id.clone(),
            };
            self.call_app_suggested = true;
        }
    }

    /// Freely hears the user and nobody else, and nothing took the others
    /// away: the setup never found the app of the call.
    pub(super) fn hears_only_you(&self) -> bool {
        self.choices.microphone != MeetingMicrophone::Off
            && self.choices.system_audio == MeetingSystemAudio::Off
            && !self.offers_all_system_audio()
    }

    pub(super) fn source_labels(&self) -> [String; 2] {
        let language = self.choices.interface_language;
        let off = text(language, "Off", "Выкл.");
        let microphone = match &self.choices.microphone {
            MeetingMicrophone::Off => off.to_owned(),
            MeetingMicrophone::SystemDefault => {
                text(language, "System default", "Системный по умолчанию").to_owned()
            }
            MeetingMicrophone::Device { uid } => self.inventory.microphone_name(uid),
        };
        let system_audio = match &self.choices.system_audio {
            MeetingSystemAudio::Off => off.to_owned(),
            MeetingSystemAudio::AllSystemAudio => {
                text(language, "All system audio", "Весь системный звук").to_owned()
            }
            MeetingSystemAudio::Application { bundle_id } => self.inventory.app_name(bundle_id),
        };
        [
            format!(
                "{} · {microphone}",
                text(language, "Microphone", "Микрофон")
            ),
            format!(
                "{} · {system_audio}",
                text(language, "Meeting audio", "Звук встречи")
            ),
        ]
    }

    /// The row of Prepare whose choices are open.
    pub(crate) fn open_section(&self) -> Option<Section> {
        self.expanded
    }

    pub(super) fn is_preparing(&self) -> bool {
        self.page == SetupPage::Preparation
    }

    pub(super) fn change_page(&mut self, page: SetupPage) {
        if page != SetupPage::Ready {
            self.reviewed_answer = None;
        }
        self.page = page;
        self.expanded = None;
        self.pending_model = None;
        self.choice_revision = self.choice_revision.wrapping_add(1);
        if let Some(model) = self.model.as_mut() {
            model.renew_controls();
        }
    }

    pub(super) fn set_transcription_only(&mut self, selected: bool) {
        self.transcription_only = selected;
        self.pending_start = None;
    }

    /// The chosen microphone is not connected.
    pub(super) fn microphone_missing(&self) -> bool {
        self.choices.microphone != MeetingMicrophone::Off
            && !self.inventory.has_microphone(&self.choices.microphone)
    }

    /// The chosen meeting app is not open.
    pub(super) fn meeting_app_missing(&self) -> bool {
        self.choices.system_audio != MeetingSystemAudio::Off
            && !self.inventory.has_system_audio(&self.choices.system_audio)
    }

    /// Nothing is chosen to listen to.
    pub(super) fn no_source_chosen(&self) -> bool {
        self.choices.microphone == MeetingMicrophone::Off
            && self.choices.system_audio == MeetingSystemAudio::Off
    }

    /// Do not silently drop a selected source just because another is available.
    pub(super) fn selected_audio_available(&self) -> bool {
        !self.no_source_chosen() && !self.microphone_missing() && !self.meeting_app_missing()
    }

    pub(super) fn speech_ready(&self, cloud_speech: bool) -> bool {
        !self.local_speech_busy()
            && (cloud_speech
                || self
                    .model
                    .as_ref()
                    .is_some_and(|model| matches!(model.state, ModelState::Ready)))
    }

    fn can_start(&self, cloud_speech: bool) -> bool {
        !self.submitting
            && self.speech_ready(cloud_speech)
            && matches!(self.page, SetupPage::Ready | SetupPage::Preparation)
            && self.selected_audio_available()
    }
}

#[derive(Default)]
struct SourceInventory {
    default_microphone: bool,
    /// What macOS calls the default microphone now.
    default_name: Option<String>,
    microphones: Vec<MicrophoneDevice>,
    applications: Vec<AudioApplication>,
    /// Names of chosen apps that are not running, looked up once.
    closed: RefCell<HashMap<String, String>>,
}

impl SourceInventory {
    fn read() -> Self {
        let mut microphones = list_microphones();
        microphones.sort_by(|first, second| {
            by_name(&first.name, &second.name).then(first.id.cmp(&second.id))
        });

        let mut applications = list_audio_applications();
        let mut matches = HashMap::<String, usize>::new();
        for app in &applications {
            *matches.entry(app.bundle_id.clone()).or_default() += 1;
        }
        // The capture backend can only resolve a single running process
        // for a bundle. Expose choices that the backend can identify.
        applications.retain(|app| {
            matches[&app.bundle_id] == 1 && !app.bundle_id.starts_with("local.freely.")
        });
        sort_applications(&mut applications);
        let default = default_microphone();
        Self {
            default_microphone: default.is_some(),
            default_name: default
                .map(|microphone| microphone.name)
                .filter(|name| !name.is_empty()),
            microphones,
            applications,
            closed: RefCell::default(),
        }
    }

    /// The app's name, with its bundle ID only when two apps share a name.
    pub(super) fn app_label(&self, app: &AudioApplication) -> String {
        let name = plain_name(&app.name);
        let shared = self
            .applications
            .iter()
            .filter(|other| plain_name(&other.name) == name)
            .count()
            > 1;
        if name.is_empty() {
            app.bundle_id.clone()
        } else if shared {
            format!("{name} ({})", app.bundle_id)
        } else {
            name.to_owned()
        }
    }

    /// The name of an app by its bundle ID, which stays readable while the
    /// app is closed.
    fn app_name(&self, bundle_id: &str) -> String {
        if let Some(app) = self
            .applications
            .iter()
            .find(|app| app.bundle_id == bundle_id)
        {
            return self.app_label(app);
        }
        self.closed
            .borrow_mut()
            .entry(bundle_id.to_owned())
            .or_insert_with(|| {
                application_name(bundle_id)
                    .map_or_else(|| bundle_id.to_owned(), |name| plain_name(&name).to_owned())
            })
            .clone()
    }

    /// The name of a microphone, or its ID when macOS gives none.
    fn microphone_name(&self, uid: &str) -> String {
        self.microphones
            .iter()
            .find(|microphone| microphone.id == uid && !microphone.name.is_empty())
            .map_or_else(|| uid.to_owned(), |microphone| microphone.name.clone())
    }

    /// The open apps people hold calls in. A browser may hold one too, but
    /// it is usually open for something else.
    fn call_apps(&self) -> impl Iterator<Item = &AudioApplication> {
        self.applications.iter().filter(|app| {
            known_app(&app.bundle_id, &app.name).is_some_and(|(_, kind)| kind == AppKind::Meeting)
        })
    }

    /// This Mac has nothing to hear the user with.
    pub(super) fn no_microphone(&self) -> bool {
        !self.default_microphone && self.microphones.is_empty()
    }

    fn has_microphone(&self, selection: &MeetingMicrophone) -> bool {
        match selection {
            MeetingMicrophone::Off => false,
            MeetingMicrophone::SystemDefault => self.default_microphone,
            MeetingMicrophone::Device { uid } => self.microphones.iter().any(|mic| mic.id == *uid),
        }
    }

    fn has_system_audio(&self, selection: &MeetingSystemAudio) -> bool {
        match selection {
            MeetingSystemAudio::Off => false,
            MeetingSystemAudio::AllSystemAudio => true,
            MeetingSystemAudio::Application { bundle_id } => self
                .applications
                .iter()
                .any(|app| app.bundle_id == *bundle_id),
        }
    }
}

/// What the host's answer to Enable extra shortcuts means, in the user's
/// language, or None for any other error.
pub(crate) fn shortcut_error_message(error: &str, language: MeetingLanguage) -> Option<String> {
    controls::shortcut_failure(error, language)
        .map(|failure| format!("{} {}", failure.title, failure.body))
}

/// Whether the page on screen opens with the meeting that broke off, and so
/// says what is left of it.
pub(crate) fn tells_what_is_left(prep: &Preparation, view: &PanelView) -> bool {
    matches!(
        (prep.page, prep.expanded),
        (SetupPage::Preparation, None) | (SetupPage::Ready, _)
    ) && controls::page_failure(prep, view).is_some_and(|failure| failure.broke_off)
}

/// Whether the page on screen explains `error` with its own way out, or the
/// person already put that explanation away. The panel then leaves out its
/// general diagnostics banner.
pub(crate) fn failure_is_told(prep: &Preparation, error: &str) -> bool {
    prep.has_put_away(error)
        || !prep.submitting
            && matches!(prep.page, SetupPage::Preparation | SetupPage::Ready)
            && controls::shown_failure(error, prep.choices.interface_language, prep.meeting_ran)
                .is_some()
}

/// What people call an app whose own name reads otherwise, such as zoom.us.
fn plain_name(name: &str) -> &str {
    KNOWN_APPS
        .iter()
        .find(|(_, names, _)| names.iter().any(|known| known.eq_ignore_ascii_case(name)))
        .map_or(name, |(_, names, _)| names[0])
}

/// Meeting apps people choose most often, then browsers for web meetings.
/// The position is the display order; unknown apps follow alphabetically.
/// The first name is the one people use.
const KNOWN_APPS: [(&[&str], &[&str], AppKind); 14] = [
    (
        &["us.zoom.xos"],
        &["Zoom", "zoom.us", "Zoom Workplace"],
        AppKind::Meeting,
    ),
    (
        &["com.microsoft.teams2", "com.microsoft.teams"],
        &["Microsoft Teams", "Microsoft Teams (work or school)"],
        AppKind::Meeting,
    ),
    (&[], &["Google Meet"], AppKind::Meeting),
    (&["com.tinyspeck.slackmacgap"], &["Slack"], AppKind::Meeting),
    (&["com.apple.FaceTime"], &["FaceTime"], AppKind::Meeting),
    (
        &[
            "Cisco-Systems.Spark",
            "com.webex.meetingmanager",
            "com.cisco.webexmeetingsapp",
        ],
        &["Webex", "Cisco Webex Meetings"],
        AppKind::Meeting,
    ),
    (&["com.hnc.Discord"], &["Discord"], AppKind::Meeting),
    (
        &[
            "ru.keepcoder.Telegram",
            "org.telegram.desktop",
            "com.tdesktop.Telegram",
        ],
        &["Telegram", "Telegram Desktop"],
        AppKind::Meeting,
    ),
    (&["com.apple.Safari"], &["Safari"], AppKind::Browser),
    (&["com.google.Chrome"], &["Google Chrome"], AppKind::Browser),
    (&["company.thebrowser.Browser"], &["Arc"], AppKind::Browser),
    (&["org.mozilla.firefox"], &["Firefox"], AppKind::Browser),
    (
        &["com.microsoft.edgemac"],
        &["Microsoft Edge"],
        AppKind::Browser,
    ),
    (&["com.vivaldi.Vivaldi"], &["Vivaldi"], AppKind::Browser),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppKind {
    Meeting,
    Browser,
}

/// Position among the known apps, and whether the app is a browser.
pub(super) fn known_app(bundle_id: &str, name: &str) -> Option<(usize, AppKind)> {
    // A Google Meet web app installed from a Chromium browser has its own
    // bundle under the browser's identifier, so its name is the signal.
    KNOWN_APPS
        .iter()
        .position(|(bundles, names, _)| {
            bundles.contains(&bundle_id)
                || names.iter().any(|known| known.eq_ignore_ascii_case(name))
        })
        .map(|index| (index, KNOWN_APPS[index].2))
}

/// The order in which Finder lists names: capitals do not matter, and "2"
/// comes before "10".
fn by_name(first: &str, second: &str) -> std::cmp::Ordering {
    NSString::from_str(first)
        .localizedStandardCompare(&NSString::from_str(second))
        .into()
}

fn sort_applications(applications: &mut [AudioApplication]) {
    applications.sort_by(|first, second| {
        let rank = |app: &AudioApplication| {
            known_app(&app.bundle_id, &app.name).map_or(usize::MAX, |(index, _)| index)
        };
        rank(first)
            .cmp(&rank(second))
            .then_with(|| by_name(&first.name, &second.name))
            .then_with(|| first.bundle_id.cmp(&second.bundle_id))
    });
}

impl PanelView {
    pub(super) fn apply_setup_choice(
        &mut self,
        choice: SetupChoice,
    ) -> Option<DesktopLocalSpeechModel> {
        if !self.setup_choices_active(choice.origin)
            || (matches!(choice.value, Choice::TranscriptionOnly(false))
                && !self.has_answer_connection())
        {
            return None;
        }
        let language_applies = self
            .preparation
            .as_ref()
            .is_some_and(|prep| self.asks_speech_language(prep));
        let prep = self.preparation.as_mut()?;
        if prep.choice_revision != choice.revision {
            return None;
        }
        if choice.origin == ModelControlOrigin::Preparation {
            let visible = match prep.page {
                SetupPage::Preparation => true,
                SetupPage::Audio => matches!(
                    choice.value,
                    Choice::Microphone(_)
                        | Choice::SystemAudio(_)
                        | Choice::RestoreAllSystemAudio
                        | Choice::ToggleMoreApps
                        | Choice::Refresh
                ),
                SetupPage::Models => matches!(
                    choice.value,
                    Choice::Model(_)
                        | Choice::ConfirmModel(_)
                        | Choice::KeepModel
                        | Choice::ToggleAllModels
                        | Choice::SpeechLanguage(_)
                ),
                SetupPage::Speech => matches!(choice.value, Choice::SpeechLanguage(_)),
                SetupPage::Ready => matches!(
                    choice.value,
                    Choice::SpeechLanguage(_)
                        | Choice::RestoreAllSystemAudio
                        | Choice::ChooseCallApp
                        | Choice::Refresh
                        | Choice::CloudSpeech
                        | Choice::TranscriptionOnly(true)
                        | Choice::OpenNotes
                        | Choice::Recover(_)
                        | Choice::DismissStartError
                ),
                _ => false,
            };
            if !visible {
                return None;
            }
        }
        let downloading = prep.model_downloading();
        let confirming = matches!(choice.value, Choice::ConfirmModel(_));
        match choice.value {
            Choice::Microphone(mic) => {
                if mic == MeetingMicrophone::Off || prep.inventory.has_microphone(&mic) {
                    prep.choices.microphone = mic;
                }
            }
            Choice::SystemAudio(audio) => {
                if audio == MeetingSystemAudio::Off || prep.inventory.has_system_audio(&audio) {
                    prep.choices.system_audio = audio;
                    prep.broad_audio_cleared = false;
                }
            }
            Choice::RestoreAllSystemAudio => {
                if prep.offers_all_system_audio() {
                    prep.choices.system_audio = MeetingSystemAudio::AllSystemAudio;
                    prep.broad_audio_cleared = false;
                }
            }
            Choice::SpeechLanguage(language) => {
                // Settings saves its own language through SettingsControl.
                if choice.origin == ModelControlOrigin::Preparation
                    && language_applies
                    && !prep.local_speech_busy()
                {
                    prep.set_speech_language(language);
                }
            }
            Choice::TranscriptionOnly(value) => {
                if choice.origin == ModelControlOrigin::Preparation {
                    prep.set_transcription_only(value);
                }
            }
            Choice::Refresh => prep.refresh_sources(),
            Choice::ToggleAllModels => prep.all_whisper_variants = !prep.all_whisper_variants,
            Choice::ToggleMoreApps => prep.more_apps = !prep.more_apps,
            Choice::ToggleConnections => {
                prep.more_connections = !prep.more_connections;
                prep.show_connections.set(prep.more_connections);
            }
            Choice::ToggleSection(section) => {
                prep.expanded = (prep.expanded != Some(section)).then_some(section);
            }
            Choice::KeepModel => prep.pending_model = None,
            Choice::Model(model) if downloading && model != prep.local_speech => {
                if self.cloud_speech.saved.is_none() && !prep.local_speech_busy() {
                    prep.pending_model = prep.running_download().map(|download| (model, download));
                    prep.show_model_note.set(prep.pending_model.is_some());
                }
            }
            Choice::Model(model) | Choice::ConfirmModel(model) => {
                // A direct choice settles any switch that waited for
                // confirmation, so it cannot come back on a later download.
                let pending = prep.pending_switch().cloned();
                prep.pending_model = None;
                let confirmed = !confirming || pending == Some(model.clone());
                if confirmed
                    && self.cloud_speech.saved.is_none()
                    && !self.cloud_speech.blocks_start()
                    && prep.choose_local_speech(model.clone())
                {
                    return Some(model);
                }
            }
            Choice::OpenNotes => {
                let _ = self
                    .send
                    .send(Message::MeetingContext(MeetingContextAction::OpenNotes));
            }
            Choice::Connect(editor) => {
                let _ = self.send.send(editor.open());
            }
            Choice::ChooseCallApp => {
                let _ = self.send.send(Message::Welcome(WelcomeAction::ReviewAudio));
            }
            Choice::CloudSpeech => {
                let _ = self
                    .send
                    .send(Message::CloudSpeech(cloud_speech_ui::Action::Open));
            }
            Choice::LocalSpeech => {
                if self.cloud_speech.saved.is_some() && !prep.local_speech_busy() {
                    use cloud_speech_ui::Action;
                    let _ = self.send.send(Message::CloudSpeech(Action::Open));
                    let _ = self.send.send(Message::CloudSpeech(Action::Select(None)));
                }
            }
            Choice::Recover(recovery) => {
                use controls::Recovery;
                match recovery {
                    Recovery::TranscriptionOnly => {
                        prep.set_transcription_only(true);
                        prep.dismissed_error = self.session.error.clone();
                    }
                    Recovery::OpenNotes if !prep.transcription_only => {
                        prep.dismissed_error = self.session.error.clone();
                        let _ = self
                            .send
                            .send(Message::MeetingContext(MeetingContextAction::OpenNotes));
                    }
                    Recovery::AnswerSettings => {
                        let _ = self
                            .send
                            .send(Message::OpenSettingsSection(SettingsSection::AnswerModels));
                    }
                    Recovery::Diagnostics => {
                        let _ = self
                            .send
                            .send(Message::OpenSettingsSection(SettingsSection::Diagnostics));
                    }
                    // Start meeting tries again, and the panel's own Reload
                    // settings rereads them.
                    Recovery::OpenNotes | Recovery::Retry | Recovery::ReloadSettings => {}
                }
            }
            Choice::DismissStartError => prep.dismissed_error = self.session.error.clone(),
        }
        None
    }

    /// Whether what turns speech into text has to be told the language: a
    /// Whisper model, or a service that takes the one chosen in Freely.
    /// Parakeet hears it by itself, and other services keep their own.
    pub(crate) fn asks_speech_language(&self, prep: &Preparation) -> bool {
        match &self.cloud_speech.saved {
            Some(saved) => freely_desktop::cloud_speech::uses_speech_language(saved.provider),
            None => matches!(prep.local_speech, DesktopLocalSpeechModel::Whisper { .. }),
        }
    }

    /// Changes the language on the consent page. The page shows what the
    /// service will get, so the choice is saved first and the question is
    /// asked again under a new start: a delayed press cannot agree to words
    /// that changed.
    pub(crate) fn change_consent_language(
        &mut self,
        request: freely_mac_host::protocol::MeetingStartId,
        language: WhisperLanguage,
    ) {
        if self.cloud_speech.consent_id() != Some(request) {
            return;
        }
        let Some(prep) = self.preparation.as_mut() else {
            return;
        };
        prep.set_speech_language(language);
        let saved = self.cloud_speech.persisted_cloud_fallback();
        self.ask_consent_again(saved);
    }

    fn ask_consent_again(&mut self, saved_language: Option<String>) {
        let Some(prep) = self.preparation.as_mut() else {
            return;
        };
        let request = *uuid::Uuid::new_v4().as_bytes();
        self.cloud_speech
            .ask_again(request, prep.choices.clone(), saved_language);
        prep.pending_start = self.cloud_speech.consent_id();
        prep.submitting = prep.pending_start.is_some();
    }

    pub(crate) fn finish_consent(
        &mut self,
        choice: cloud_speech_ui::ConsentDecision,
    ) -> Option<PanelEvent> {
        use cloud_speech_ui::ConsentDecision;
        let pending = self.cloud_speech.consent_id()?;
        let prep = self.preparation.as_mut()?;
        match choice {
            ConsentDecision::Allow(id) if id == pending => {}
            ConsentDecision::Cancel(id) if id == pending => {
                self.cloud_speech.cancel_start();
                prep.submitting = false;
                prep.pending_start = None;
                return None;
            }
            _ => return None,
        }
        let empty = Default::default();
        let context = if prep.transcription_only {
            &empty
        } else {
            self.meeting_context.start_context()
        };
        let event =
            self.cloud_speech
                .confirm_start(&prep.choices, context, prep.transcription_only);
        prep.submitting = event.is_some();
        if let Some(PanelEvent::StartWithCloudSpeech { start, .. }) = &event {
            self.meeting_context.notes_submitted(start.request_id);
        }
        event
    }

    pub(super) fn answer_settings_require_reload(&self) -> bool {
        self.grok_build_settings.needs_reload()
            || self.custom_answers.needs_reload()
            || self.custom_answers.busy()
            || self
                .local_answers
                .as_ref()
                .is_some_and(|local| local.requires_reload())
            || self
                .api_answers
                .as_ref()
                .is_some_and(|api| api.requires_reload())
    }

    fn answers_ready_for_start(&self, prep: &Preparation) -> bool {
        if prep.transcription_only {
            return true;
        }
        if self.answer_settings_require_reload() || self.answer_access_denied() {
            return false;
        }
        // The guide asks the user to opt into an exact recipient. Reopening
        // after a settings change must send them back through that decision.
        prep.page != SetupPage::Ready
            || prep
                .reviewed_answer
                .as_deref()
                .is_some_and(|reviewed| *reviewed == self.answer_route_selection())
    }

    pub(super) fn speech_ready_for_start(&self, prep: &Preparation) -> bool {
        !self.cloud_speech.blocks_start() && prep.speech_ready(self.cloud_speech.saved.is_some())
    }

    /// Nothing is left to do on the Transcription step: speech can be used,
    /// or its model is on its way. Only Start waits for the download.
    pub(super) fn speech_step_done(&self, prep: &Preparation) -> bool {
        self.speech_ready_for_start(prep)
            || (self.cloud_speech.saved.is_none()
                && !self.cloud_speech.blocks_start()
                && !prep.local_speech_busy()
                && prep.model_downloading())
    }

    /// Puts the keyboard at the start of the setup page.
    pub(crate) fn focus_setup(&self, window: &mut gpui::Window) {
        if let Some(focus) = self
            .preparation
            .as_ref()
            .and_then(|prep| prep.setup_focus.as_ref())
        {
            window.focus(focus);
        }
    }

    /// Leaves the choices behind a row of Prepare for the rows, as Escape
    /// does before it hides the panel. Returns whether any were open.
    pub(crate) fn close_setup_section(&mut self) -> bool {
        if !self.setup_choices_active(ModelControlOrigin::Preparation) {
            return false;
        }
        self.preparation
            .as_mut()
            .is_some_and(|prep| prep.is_preparing() && prep.expanded.take().is_some())
    }

    /// The Start button and its delayed accessibility action must agree, even
    /// when an editor or a consent prompt opened after the button was drawn.
    pub(crate) fn can_request_start(&self) -> bool {
        self.setup_choices_active(ModelControlOrigin::Preparation)
            && !self.cloud_speech.blocks_start()
            && !self.meeting_context.blocks_start()
            && self.preparation.as_ref().is_some_and(|prep| {
                prep.can_start(self.cloud_speech.saved.is_some())
                    && self.answers_ready_for_start(prep)
            })
    }

    /// Whether nothing on the page keeps the meeting from starting, or it is
    /// starting already.
    pub(crate) fn all_set(&self) -> bool {
        self.preparation.as_ref().is_some_and(|prep| {
            prep.submitting
                || prep.can_start(self.cloud_speech.saved.is_some())
                    && self.answers_ready_for_start(prep)
        })
    }

    pub(crate) fn start_prepared(&mut self) -> Option<PanelEvent> {
        if !self.can_request_start() {
            return None;
        }
        let reviewed_answer = self
            .preparation
            .as_ref()
            .filter(|prep| !prep.transcription_only)
            .map(|_| self.answer_route_selection())
            .filter(AnswerRouteSelection::has_answer_provider)
            .map(Box::new);
        let prep = self.preparation.as_mut()?;
        prep.meeting_ran = false;
        prep.dismissed_error = None;
        prep.expanded = None;
        let request_id = *uuid::Uuid::new_v4().as_bytes();
        let start = MeetingStart {
            request_id,
            preparation: prep.choices.clone(),
            transcription_only: prep.transcription_only,
            reviewed_answer,
            context: if prep.transcription_only {
                Default::default()
            } else {
                self.meeting_context.start_context().clone()
            },
        };
        if self.cloud_speech.saved.is_some() {
            // A service listens for the saved language, so a draft that could
            // not be saved when it was chosen is saved now.
            prep.save_speech_language();
        }
        let fallback = self.cloud_speech.persisted_cloud_fallback();
        let event = self
            .cloud_speech
            .prepare_start(start, prep.source_labels(), fallback);
        prep.submitting = event.is_some() || self.cloud_speech.awaiting_consent();
        if prep.submitting {
            self.session.error = None;
            prep.pending_start = Some(request_id);
        }
        if event.is_some() {
            self.meeting_context.notes_submitted(request_id);
        }
        event
    }
}
