//! Meeting preparation state shared by the primary panel and Settings.
//! A selected source is checked against the inventory revision that was
//! displayed. Cloud speech additionally requires a one-use consent decision.
mod setup;
mod speech;
#[cfg(test)]
mod tests;

use crate::model::{ModelControlOrigin, ModelPreparation, ModelState};
use crate::view::{
    cloud_speech_ui, text, welcome::SetupPage, whisper_language::NextWhisperLanguage, PanelView,
};
use crate::Message;
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, MeetingLanguage, MeetingMicrophone, MeetingPreparation, MeetingStart,
    MeetingSystemAudio, PanelEvent,
};
use freely_platform_mac::audio_capture::{
    default_input_device_id, list_audio_applications, list_microphones, AudioApplication,
    MicrophoneDevice,
};
use freely_storage::DesktopLocalSpeechModel;
use gpui::FocusHandle;
pub(crate) use setup::render;
pub(crate) use speech::sound_and_speech_options;
use std::collections::HashMap;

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
    pending_transcription: Option<freely_mac_host::protocol::MeetingStartId>,
    pub(super) page: SetupPage,
    pub(super) welcome_focus: Option<FocusHandle>,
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
            welcome_focus: None,
            choice_revision: 0,
            transcription_only: false,
            pending_transcription: None,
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

    pub fn local_speech_busy(&self) -> bool {
        self.next_whisper_language.blocks_start()
            || matches!(
                self.local_speech_status,
                LocalSpeechStatus::Saving(_) | LocalSpeechStatus::Reload
            )
    }

    pub fn session_started(&mut self) {
        self.choices.onboarding_completed = true;
        self.page = SetupPage::Preparation;
        self.submitting = false;
    }

    pub(super) fn capture_ready(&mut self, request: freely_mac_host::protocol::MeetingStartId) {
        // A cancelled consent or failed launch did not consume this opt-out.
        if self.pending_transcription == Some(request) {
            self.pending_transcription = None;
            self.transcription_only = false;
        }
    }

    pub fn session_ended(&mut self) {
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

    fn can_start(&self, cloud_speech: bool) -> bool {
        self.is_preparing()
            && !self.submitting
            && !self.local_speech_busy()
            && (cloud_speech
                || self
                    .model
                    .as_ref()
                    .is_some_and(|model| matches!(model.state, ModelState::Ready)))
            && (self.inventory.has_microphone(&self.choices.microphone)
                || self.inventory.has_system_audio(&self.choices.system_audio))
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
        if !self.setup_choices_active(choice.origin) {
            return None;
        }
        let prep = self.preparation.as_mut()?;
        if prep.choice_revision != choice.revision {
            return None;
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
                    prep.transcription_only = value;
                    prep.pending_transcription = None;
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
                .api_answers
                .as_ref()
                .is_some_and(|api| api.requires_reload())
    }

    /// The Start button and its delayed accessibility action must agree, even
    /// when an editor or a consent prompt opened after the button was drawn.
    pub(crate) fn can_request_start(&self) -> bool {
        self.setup_choices_active(ModelControlOrigin::Preparation)
            && !self.cloud_speech.blocks_start()
            && !self.meeting_context.blocks_start()
            && self.preparation.as_ref().is_some_and(|prep| {
                prep.can_start(self.cloud_speech.saved.is_some())
                    && (prep.transcription_only || !self.answer_settings_require_reload())
            })
    }

    pub(crate) fn start_prepared(&mut self) -> Option<PanelEvent> {
        if !self.can_request_start() {
            return None;
        }
        let prep = self.preparation.as_mut()?;
        let request_id = *uuid::Uuid::new_v4().as_bytes();
        let start = MeetingStart {
            request_id,
            preparation: prep.choices.clone(),
            transcription_only: prep.transcription_only,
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
            prep.pending_transcription = prep.transcription_only.then_some(request_id);
        }
        if event.is_some() {
            self.meeting_context.notes_submitted(request_id);
        }
        event
    }
}
