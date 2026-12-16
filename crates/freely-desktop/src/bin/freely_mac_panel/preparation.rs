//! Meeting preparation state shared by the primary panel and Settings.
//! A selected source is checked against the inventory revision that was
//! displayed. Cloud speech additionally requires a one-use consent decision.
mod controls;
mod guide;
mod setup;
mod speech;
#[cfg(test)]
pub(super) mod tests;

use crate::model::{ModelControlOrigin, ModelPreparation, ModelState};
use crate::view::{
    cloud_speech_ui, text, welcome::SetupPage, whisper_language::NextWhisperLanguage, PanelView,
};
use crate::Message;
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
use freely_mac_host::protocol::{
    AnswerRouteSelection, ApiAnswerSettingsFailure, MeetingLanguage, MeetingMicrophone,
    MeetingPreparation, MeetingStart, MeetingSystemAudio, PanelEvent,
};
use freely_platform_mac::audio_capture::{
    default_input_device_id, list_audio_applications, list_microphones, AudioApplication,
    MicrophoneDevice,
};
use freely_storage::DesktopLocalSpeechModel;
use gpui::FocusHandle;
pub(crate) use guide::render as render_guide;
pub(crate) use setup::render;
pub(crate) use speech::sound_and_speech_options;
use std::collections::HashMap;

fn reconnect_guidance(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Freely couldn’t access your saved AI model. Reconnect it or choose transcription only.",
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
    Model(DesktopLocalSpeechModel),
    ShowAllModels(bool),
    Language(MeetingLanguage),
    TranscriptionOnly(bool),
    Refresh,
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
        if matches!(choices.system_audio, MeetingSystemAudio::AllSystemAudio) {
            choices.system_audio = MeetingSystemAudio::Off;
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
        }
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
                false
            }
            _ => {
                self.local_speech_status = LocalSpeechStatus::Reload;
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
            self.choices.onboarding_completed = true;
            self.change_page(SetupPage::Preparation);
            self.transcription_only = false;
        }
    }

    pub fn session_ended(&mut self) {
        self.pending_start = None;
        if matches!(
            self.choices.system_audio,
            MeetingSystemAudio::AllSystemAudio
        ) {
            self.choices.system_audio = MeetingSystemAudio::Off;
        }
        self.refresh_sources();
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

    pub(super) fn source_labels(&self) -> [String; 2] {
        let language = self.choices.interface_language;
        let off = text(language, "Off", "Выкл.");
        let microphone = match &self.choices.microphone {
            MeetingMicrophone::Off => off,
            MeetingMicrophone::SystemDefault => {
                text(language, "System default", "Системный по умолчанию")
            }
            MeetingMicrophone::Device { uid } => self
                .inventory
                .microphones
                .iter()
                .find(|microphone| microphone.id == *uid && !microphone.name.is_empty())
                .map_or(uid.as_str(), |microphone| microphone.name.as_str()),
        };
        let system_audio = match &self.choices.system_audio {
            MeetingSystemAudio::Off => off.to_owned(),
            MeetingSystemAudio::AllSystemAudio => {
                text(language, "All system audio", "Весь системный звук").to_owned()
            }
            MeetingSystemAudio::Application { bundle_id } => self
                .inventory
                .applications
                .iter()
                .find(|app| app.bundle_id == *bundle_id)
                .map_or_else(
                    || bundle_id.clone(),
                    |app| format!("{} ({bundle_id})", app.name),
                ),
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

    pub(super) fn is_preparing(&self) -> bool {
        self.page == SetupPage::Preparation
    }

    pub(super) fn change_page(&mut self, page: SetupPage) {
        if page != SetupPage::Ready {
            self.reviewed_answer = None;
        }
        self.page = page;
        self.choice_revision = self.choice_revision.wrapping_add(1);
        if let Some(model) = self.model.as_mut() {
            model.renew_controls();
        }
    }

    pub(super) fn set_transcription_only(&mut self, selected: bool) {
        self.transcription_only = selected;
        self.pending_start = None;
    }

    /// Do not silently drop a selected source just because another is available.
    pub(super) fn selected_audio_available(&self) -> bool {
        let mic = &self.choices.microphone;
        let audio = &self.choices.system_audio;
        (*mic != MeetingMicrophone::Off || *audio != MeetingSystemAudio::Off)
            && (*mic == MeetingMicrophone::Off || self.inventory.has_microphone(mic))
            && (*audio == MeetingSystemAudio::Off || self.inventory.has_system_audio(audio))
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
    microphones: Vec<MicrophoneDevice>,
    applications: Vec<AudioApplication>,
}

impl SourceInventory {
    fn read() -> Self {
        let mut microphones = list_microphones();
        microphones
            .sort_by(|first, second| first.name.cmp(&second.name).then(first.id.cmp(&second.id)));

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
        Self {
            default_microphone: default_input_device_id().is_some(),
            microphones,
            applications,
        }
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
        let prep = self.preparation.as_mut()?;
        if prep.choice_revision != choice.revision {
            return None;
        }
        if choice.origin == ModelControlOrigin::Preparation {
            let visible = match prep.page {
                SetupPage::Preparation => true,
                SetupPage::Audio => matches!(
                    choice.value,
                    Choice::Microphone(_) | Choice::SystemAudio(_) | Choice::Refresh
                ),
                SetupPage::Models => {
                    matches!(choice.value, Choice::Model(_) | Choice::ShowAllModels(_))
                }
                _ => false,
            };
            if !visible {
                return None;
            }
        }
        match choice.value {
            Choice::Microphone(mic) => {
                if mic == MeetingMicrophone::Off || prep.inventory.has_microphone(&mic) {
                    prep.choices.microphone = mic;
                }
            }
            Choice::SystemAudio(audio) => {
                if audio == MeetingSystemAudio::Off || prep.inventory.has_system_audio(&audio) {
                    prep.choices.system_audio = audio;
                }
            }
            Choice::Language(language) if language != prep.choices.interface_language => {
                prep.choices.interface_language = language;
                let _ = self.send.send(Message::IdleMenuLanguageChanged(language));
            }
            Choice::Language(_) => {}
            Choice::TranscriptionOnly(value) => {
                if choice.origin == ModelControlOrigin::Preparation {
                    prep.set_transcription_only(value);
                }
            }
            Choice::Refresh => prep.refresh_sources(),
            Choice::ShowAllModels(show) => prep.all_whisper_variants = show,
            Choice::Model(model) => {
                if self.cloud_speech.saved.is_none()
                    && !self.cloud_speech.blocks_start()
                    && prep.choose_local_speech(model.clone())
                {
                    return Some(model);
                }
            }
        }
        None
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
