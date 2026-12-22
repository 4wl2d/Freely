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

    /// Every step in order. Both guides number all five, Welcome included.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Welcome,
        Self::Audio,
        Self::Speech,
        Self::Answers,
        Self::Ready,
    ];

    /// The short name shown in the step indicator.
    pub const fn label(self, russian: bool) -> &'static str {
        match (self, russian) {
            (Self::Welcome, false) => "Welcome",
            (Self::Welcome, true) => "Начало",
            (Self::Audio, false) => "Audio",
            (Self::Audio, true) => "Звук",
            (Self::Speech, false) => "Transcription",
            (Self::Speech, true) => "Расшифровка",
            (Self::Answers, false) => "AI answers",
            (Self::Answers, true) => "Ответы ИИ",
            (Self::Ready, false) => "Review",
            (Self::Ready, true) => "Проверка",
        }
    }

    /// The position in all five steps, as both guides number them:
    /// "Step 2 / 5", with Welcome as step 1.
    pub fn position(self, russian: bool) -> String {
        format!(
            "{} {} / {}",
            if russian { "Шаг" } else { "Step" },
            self.number(),
            Self::COUNT
        )
    }

    /// Spoken and shown position, such as "Audio · Step 2 / 5".
    pub fn progress(self, russian: bool) -> String {
        format!("{} · {}", self.label(russian), self.position(russian))
    }

    /// What the way forward from this step says.
    pub const fn next(self, russian: bool) -> &'static str {
        match (self, russian) {
            (Self::Welcome, false) => "Set up audio",
            (Self::Welcome, true) => "Настроить звук",
            (Self::Audio, false) => "Set up transcription",
            (Self::Audio, true) => "Настроить расшифровку",
            (Self::Speech, false) => "Continue",
            (Self::Speech, true) => "Далее",
            (Self::Answers, false) => "Transcription only",
            (Self::Answers, true) => "Только расшифровка",
            (Self::Ready, false) => "Start meeting",
            (Self::Ready, true) => "Начать встречу",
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
    fn both_guides_number_all_five_steps_from_welcome() {
        for (index, step) in Step::ALL.into_iter().enumerate() {
            assert_eq!(step.number(), index + 1);
            assert_ne!(step.label(false), step.label(true));
        }
        // The same numbers as the Windows guide, where Welcome is step 1.
        assert_eq!(Step::Welcome.position(false), "Step 1 / 5");
        assert_eq!(Step::Welcome.position(true), "Шаг 1 / 5");
        assert_eq!(Step::Welcome.progress(false), "Welcome · Step 1 / 5");
        assert_eq!(Step::Speech.progress(false), "Transcription · Step 3 / 5");
        assert_eq!(Step::Ready.progress(true), "Проверка · Шаг 5 / 5");
    }

    #[test]
    fn the_audio_step_leads_to_transcription_in_both_languages() {
        // The English label is pinned by the Windows hosted welcome probe.
        assert_eq!(Step::Audio.next(false), "Set up transcription");
        assert_eq!(Step::Audio.next(true), "Настроить расшифровку");
    }

    #[test]
    fn every_step_leads_on_in_both_languages() {
        for step in Step::ALL {
            assert!(!step.next(false).is_empty() && !step.next(true).is_empty());
            assert_ne!(step.next(false), step.next(true));
        }
    }
}
