//! First-run navigation. The same guarded actions serve GPUI, the keyboard
//! and retained VoiceOver buttons. Only the final review offers Start.
//!
//! Review can send the user back to one step to fix it. Confirming that
//! step, or going back from it, returns to Review with the earlier AI
//! decision, which Start checks against the current connection again.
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
    ReviewAnswers,
    /// Opens the meeting notes from Review.
    ReviewNotes,
    /// Opens the speech editor at the local option after a saved cloud
    /// route was refused. The editor asks for the switch explicitly.
    UseLocalSpeech,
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
        let detour = prep.review_detour.is_some();
        let next = match (page, action) {
            (Welcome, Action::SetLanguage(language))
                if language != prep.choices.interface_language =>
            {
                self.preparation.as_mut()?.set_interface_language(language);
                return Some(Message::IdleMenuLanguageChanged(language));
            }
            (Welcome, Action::SetUpAudio) | (Ready, Action::ReviewAudio) => Audio,
            (Audio, Action::ConfirmAudio) if prep.selected_audio_available() => {
                if detour {
                    Ready
                } else {
                    Speech
                }
            }
            (Speech, Action::ChooseModel) if self.cloud_speech.saved.is_none() => Models,
            (Speech, Action::CloudSpeech) if !prep.local_speech_busy() => {
                return Some(Message::CloudSpeech(cloud_speech_ui::Action::Open));
            }
            (Speech, Action::UseLocalSpeech)
                if self.cloud_speech.saved.is_some() && !prep.local_speech_busy() =>
            {
                // Both requests are queued in order. The editor keeps its
                // own guards and asks before replacing the saved route.
                let _ = self
                    .send
                    .send(Message::CloudSpeech(cloud_speech_ui::Action::Open));
                return Some(Message::CloudSpeech(cloud_speech_ui::Action::Select(None)));
            }
            (Speech, Action::ConfirmSpeech) if self.speech_step_done(prep) => {
                if detour {
                    Ready
                } else {
                    Answers
                }
            }
            (Ready, Action::ReviewSpeech) => Speech,
            (Ready, Action::ReviewAnswers) => Answers,
            (Ready, Action::ReviewNotes) => {
                return Some(Message::MeetingContext(
                    super::meeting_context::Action::OpenNotes,
                ));
            }
            (Answers, Action::ConnectAi) => AnswerConnections,
            (AnswerConnections, Action::Provider(editor)) => {
                // Closing or cancelling the editor returns to this picker.
                // A saved connection then appears above the providers.
                self.preparation.as_mut()?.change_page(AnswerConnections);
                return Some(editor.open());
            }
            (Answers | AnswerConnections, Action::UseAi) if self.has_answer_connection() => Ready,
            (Answers | AnswerConnections, Action::TranscriptionOnly) => Ready,
            // A step that Review opened leads back to it.
            (Audio | Speech | Answers, Action::Back(from)) if from == page && detour => Ready,
            (_, Action::Back(from)) if from == page => page.back()?,
            _ => return None,
        };
        let reviewed = (action == Action::UseAi).then(|| Box::new(self.answer_route_selection()));
        let prep = self.preparation.as_mut()?;
        // Only the answers step decides about AI, and not on the way back.
        let decides = matches!(action, Action::UseAi | Action::TranscriptionOnly);
        if next == Ready {
            let detour = prep.review_detour.take();
            if decides {
                prep.set_transcription_only(action == Action::TranscriptionOnly);
                prep.reviewed_answer = reviewed;
            } else if let Some(saved) = detour {
                prep.set_transcription_only(saved.transcription_only);
                prep.reviewed_answer = saved.reviewed_answer;
            }
        } else if matches!(
            action,
            Action::ReviewAudio | Action::ReviewSpeech | Action::ReviewAnswers
        ) {
            prep.review_detour = Some(ReviewDetour {
                transcription_only: prep.transcription_only,
                reviewed_answer: prep.reviewed_answer.clone(),
            });
        }
        prep.change_page(next);
        None
    }
}

/// The AI decision made before Review sent the user back to one step. Start
/// still compares it with the current connection.
#[derive(Clone)]
pub(crate) struct ReviewDetour {
    pub(crate) transcription_only: bool,
    pub(crate) reviewed_answer: Option<Box<freely_mac_host::protocol::AnswerRouteSelection>>,
}
