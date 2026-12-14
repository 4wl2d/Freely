//! The menu and meeting buttons must describe the operation they dispatch.
//! The Mac panel receives the host's audio source. Windows uses the session type.
use freely_app::SessionStatusSlice;
#[cfg(target_os = "windows")]
pub use freely_core::AudioSource as PanelSource;
use freely_core::{AudioSource, SessionPhase, SourceStatus};
#[cfg(target_os = "macos")]
pub use freely_mac_host::protocol::MeetingAudioSource as PanelSource;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceAction {
    Pause,
    Resume,
    Retry,
}

impl SourceAction {
    pub fn available(status: &SessionStatusSlice, source: AudioSource) -> Option<Self> {
        if status.system_paused || status.cloud_speech_revoked {
            return None;
        }
        match (status.phase, status.sources.get(&source)?) {
            (SessionPhase::Running | SessionPhase::Recovering, SourceStatus::Running) => {
                Some(Self::Pause)
            }
            (
                SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused,
                SourceStatus::Paused,
            ) => Some(Self::Resume),
            (SessionPhase::Running | SessionPhase::Recovering, SourceStatus::Failed(_)) => {
                Some(Self::Retry)
            }
            _ => None,
        }
    }

    pub fn name(self, source: PanelSource) -> (&'static str, &'static str) {
        if source == PanelSource::SystemAudio {
            // Use the same source name as each platform's audio picker.
            #[cfg(target_os = "macos")]
            return match self {
                Self::Pause => ("Pause meeting audio", "Приостановить звук встречи"),
                Self::Resume => ("Resume meeting audio", "Возобновить звук встречи"),
                Self::Retry => ("Retry meeting audio", "Подключить звук встречи снова"),
            };
            #[cfg(target_os = "windows")]
            return match self {
                Self::Pause => ("Pause computer audio", "Приостановить звук компьютера"),
                Self::Resume => ("Resume computer audio", "Возобновить звук компьютера"),
                Self::Retry => ("Retry computer audio", "Подключить звук компьютера снова"),
            };
        }
        match self {
            Self::Pause => ("Pause microphone", "Приостановить микрофон"),
            Self::Resume => ("Resume microphone", "Возобновить микрофон"),
            Self::Retry => ("Retry microphone", "Подключить микрофон снова"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action_menu::{Effect, Input, Menu, Row};

    #[test]
    fn source_resume_requires_a_user_pause_and_an_active_grant() {
        let source = AudioSource::LocalUser;
        let mut status = SessionStatusSlice {
            phase: SessionPhase::Paused,
            sources: [(source, SourceStatus::Paused)].into_iter().collect(),
            ..SessionStatusSlice::default()
        };
        assert_eq!(
            SourceAction::available(&status, source),
            Some(SourceAction::Resume)
        );
        status.system_paused = true;
        assert_eq!(SourceAction::available(&status, source), None);
        status.system_paused = false;
        status.cloud_speech_revoked = true;
        assert_eq!(SourceAction::available(&status, source), None);
        status.cloud_speech_revoked = false;
        status.phase = SessionPhase::Recovering;
        for inactive in [SourceStatus::Stopped, SourceStatus::Preparing] {
            status.sources.insert(source, inactive);
            assert_eq!(SourceAction::available(&status, source), None);
        }
        status.sources.insert(source, SourceStatus::Running);
        assert_eq!(
            SourceAction::available(&status, source),
            Some(SourceAction::Pause)
        );
    }

    #[test]
    fn failed_source_rows_are_searchable_as_retry_in_both_languages() {
        let source = PanelSource::SystemAudio;
        for query in ["retry", "снова"] {
            let rows = [SourceAction::Resume, SourceAction::Retry]
                .map(|action| Row::source(source, action, action));
            let mut menu = Menu::new(Vec::from(rows), query == "снова");
            menu.input(Input::Type(query.to_owned()));
            assert_eq!(
                menu.input(Input::Enter),
                Effect::Invoke(SourceAction::Retry)
            );
        }
    }
}
