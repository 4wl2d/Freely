//! First-run navigation. The same guarded actions serve GPUI, the keyboard
//! and retained VoiceOver buttons. Only the final review offers Start.
use crate::settings_window::AnswerSettingsEditor;
use crate::view::{answer_models_settings, cloud_speech_ui, PanelView};
use crate::Message;
use freely_desktop::onboarding::Step;
use freely_mac_host::protocol::MeetingLanguage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupPage {
    Welcome,
    Audio,
    Speech,
    Models,
    Answers,
    AnswerConnections,
    Ready,
    /// Returning users can edit all their choices on one page.
    Preparation,
}

impl SetupPage {
    pub(crate) fn initial(onboarding_completed: bool) -> Self {
        if onboarding_completed {
            Self::Preparation
        } else {
            Self::Welcome
        }
    }

    pub(crate) fn step(self) -> Option<Step> {
        Some(match self {
            Self::Welcome => Step::Welcome,
            Self::Audio => Step::Audio,
            Self::Speech | Self::Models => Step::Speech,
            Self::Answers | Self::AnswerConnections => Step::Answers,
            Self::Ready => Step::Ready,
            Self::Preparation => return None,
        })
    }

    pub(crate) fn needs_model(self) -> bool {
        !matches!(self, Self::Welcome | Self::Audio)
    }

    fn back(self) -> Option<Self> {
        Some(match self {
            Self::Welcome | Self::Preparation => return None,
            Self::Audio => Self::Welcome,
            Self::Speech => Self::Audio,
            Self::Models | Self::Answers => Self::Speech,
            Self::AnswerConnections | Self::Ready => Self::Answers,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Action {
    SetLanguage(MeetingLanguage),
    SetUpAudio,
    ConfirmAudio,
    ChooseModel,
    CloudSpeech,
    ConfirmSpeech,
    ConnectAi,
    Provider(AnswerSettingsEditor),
    UseAi,
    TranscriptionOnly,
    ReviewAudio,
    ReviewSpeech,
    Back(SetupPage),
    CancelStart(freely_mac_host::protocol::MeetingStartId),
}

impl PanelView {
    pub(crate) fn selected_answer_details(&self) -> Option<String> {
        if self.answer_settings_require_reload() || self.answer_access_denied() {
            return None;
        }
        use AnswerSettingsEditor::*;
        let route = self.answer_route_selection();
        [Local, Api, Custom, ChatGpt, GrokBuild]
            .into_iter()
            .find_map(|editor| {
                answer_models_settings::saved_details(editor, &route, self.settings_language())
            })
    }

    pub(crate) fn activate_welcome(&mut self, action: Action) -> Option<Message> {
        if self.session_running || self.diagnostics_in_progress() || !self.can_open_setup_editor() {
            return None;
        }
        use SetupPage::*;
        let prep = self.preparation.as_ref()?;
        let page = prep.page;
        let next = match (page, action) {
            (Welcome, Action::SetLanguage(language))
                if language != prep.choices.interface_language =>
            {
                self.preparation.as_mut()?.choices.interface_language = language;
                return Some(Message::IdleMenuLanguageChanged(language));
            }
            (Welcome, Action::SetUpAudio) | (Ready, Action::ReviewAudio) => Audio,
            (Audio, Action::ConfirmAudio) if prep.selected_audio_available() => Speech,
            (Speech, Action::ChooseModel) if self.cloud_speech.saved.is_none() => Models,
            (Speech, Action::CloudSpeech) if !prep.local_speech_busy() => {
                return Some(Message::CloudSpeech(cloud_speech_ui::Action::Open));
            }
            (Speech, Action::ConfirmSpeech) if self.speech_ready_for_start(prep) => Answers,
            (Ready, Action::ReviewSpeech) => Speech,
            (Answers, Action::ConnectAi) => AnswerConnections,
            (AnswerConnections, Action::Provider(editor)) => {
                // On return show the saved choice, not the entire picker again.
                self.preparation.as_mut()?.change_page(Answers);
                return Some(editor.open());
            }
            (Answers | AnswerConnections, Action::UseAi) if self.has_answer_connection() => Ready,
            (Answers | AnswerConnections, Action::TranscriptionOnly) => Ready,
            (_, Action::Back(from)) if from == page => page.back()?,
            _ => return None,
        };
        let reviewed = (action == Action::UseAi).then(|| Box::new(self.answer_route_selection()));
        let prep = self.preparation.as_mut()?;
        if next == Ready {
            prep.set_transcription_only(action == Action::TranscriptionOnly);
            prep.reviewed_answer = reviewed;
        }
        prep.change_page(next);
        None
    }
}
