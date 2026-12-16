//! Both desktops introduce the same decisions in the same order. Native
//! panels supply the source inventory, permission guidance and action guards.

use crate::local_speech::{whisper_models, WhisperProfile};

/// Display a familiar family name in the guide. Detailed pickers and worker
/// requests continue to use the exact bundled model ID and precision.
pub fn whisper_name(model_id: &str) -> &str {
    let variant = whisper_models()
        .ok()
        .and_then(|models| models.iter().find(|model| model.manifest().id == model_id));
    match variant.map(|model| model.profile) {
        Some(WhisperProfile::Base) => "Whisper Base",
        Some(WhisperProfile::Small) => "Whisper Small",
        Some(WhisperProfile::Medium) => "Whisper Medium",
        Some(WhisperProfile::LargeV3Turbo) => "Whisper Large v3 Turbo",
        None => model_id,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Welcome,
    Audio,
    Speech,
    Answers,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepCopy {
    pub title: &'static str,
    pub description: &'static str,
    pub next: &'static str,
}

impl Step {
    pub const COUNT: usize = 5;

    pub const fn number(self) -> usize {
        match self {
            Self::Welcome => 1,
            Self::Audio => 2,
            Self::Speech => 3,
            Self::Answers => 4,
            Self::Ready => 5,
        }
    }

    pub fn copy(self, russian: bool) -> StepCopy {
        let (title, description, next) = match (self, russian) {
            (Self::Welcome, false) => (
                "Welcome to Freely",
                "Follow both sides of a call in a live transcript. Set up your audio and speech model first. AI answers are optional.",
                "Set up audio",
            ),
            (Self::Welcome, true) => (
                "Добро пожаловать в Freely",
                "Читайте расшифровку разговора прямо во время встречи. Сначала настроим звук и распознавание речи. Ответы ИИ можно подключить по желанию.",
                "Настроить звук",
            ),
            (Self::Audio, false) => (
                "Choose your audio",
                "Select a microphone for your voice, a meeting app for everyone else, or both.",
                "Set up speech",
            ),
            (Self::Audio, true) => (
                "Выберите источники звука",
                "Для своего голоса выберите микрофон, для голосов собеседников — приложение встречи. Можно включить оба источника.",
                "Настроить речь",
            ),
            (Self::Speech, false) => (
                "Set up transcription",
                "A local model turns speech into text on this device. After the download, it works offline.",
                "Continue",
            ),
            (Self::Speech, true) => (
                "Настройте расшифровку",
                "Локальная модель превращает речь в текст на этом устройстве. После загрузки она работает без интернета.",
                "Далее",
            ),
            (Self::Answers, false) => (
                "Add AI answers?",
                "Freely can draft replies and summarize the conversation. You can also start with a transcript and connect AI later in Settings.",
                "Transcription only",
            ),
            (Self::Answers, true) => (
                "Подключить ответы ИИ?",
                "Freely может предложить ответ и подвести итоги разговора. Можно начать с расшифровки и подключить ИИ позже в настройках.",
                "Только расшифровка",
            ),
            (Self::Ready, false) => (
                "Ready for your first meeting",
                "Review your choices. Audio capture begins when you start the meeting.",
                "Start meeting",
            ),
            (Self::Ready, true) => (
                "Всё готово к первой встрече",
                "Проверьте настройки. Захват звука начнётся при запуске встречи.",
                "Начать встречу",
            ),
        };
        StepCopy {
            title,
            description,
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_uses_the_bundled_profile_without_guessing_unknown_models() {
        assert_eq!(whisper_name("whisper-base-q5_1"), "Whisper Base");
        assert_eq!(
            whisper_name("whisper-large-v3-turbo"),
            "Whisper Large v3 Turbo"
        );
        assert_eq!(whisper_name("whisper-base-unknown"), "whisper-base-unknown");
    }

    #[test]
    fn every_step_has_a_localized_primary_action_and_progress_position() {
        let steps = [
            Step::Welcome,
            Step::Audio,
            Step::Speech,
            Step::Answers,
            Step::Ready,
        ];
        assert_eq!(steps.len(), Step::COUNT);
        for (index, step) in steps.into_iter().enumerate() {
            assert_eq!(step.number(), index + 1);
            let (en, ru) = (step.copy(false), step.copy(true));
            for (english, russian) in [
                (en.title, ru.title),
                (en.description, ru.description),
                (en.next, ru.next),
            ] {
                assert!(!english.is_empty() && !russian.is_empty());
                assert_ne!(english, russian);
            }
        }
    }
}
