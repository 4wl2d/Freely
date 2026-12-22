//! A side of the call that stopped: what happened in the panel's own words,
//! and the one way back for every side that needs it.
use crate::windows_app::meeting_layout::Fix;
use crate::windows_app::view::style::Style;
use crate::windows_app::LiveMeeting;
use freely_audio::AudioCaptureError;
use freely_core::{AudioSource, SourceStatus};
use freely_desktop::cloud_speech::{local_failure, reported_failure};

/// Why capture stopped, as far as the person can do something about it. The
/// session explains it in English for the log, and some of its advice, such
/// as choosing another device, is not possible in a running meeting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// Windows does not let Freely record.
    Access,
    /// The chosen microphone is not there, or the meeting app is not open.
    Missing,
    /// It goes on with other settings than it started with.
    Changed,
    /// Its sound cannot be read at all.
    Unreadable,
    Unknown,
}

impl Cause {
    fn of(reason: &str) -> Self {
        let is = |error: AudioCaptureError| reason == error.to_string();
        if is(AudioCaptureError::Denied) {
            Self::Access
        } else if is(AudioCaptureError::NoDevice) || is(AudioCaptureError::NoApplication) {
            Self::Missing
        } else if is(AudioCaptureError::InvalidFormat) {
            Self::Unreadable
        } else if reason.contains("changed")
            || reason.contains("does not match the session timeline")
        {
            Self::Changed
        } else {
            Self::Unknown
        }
    }

    /// What happened and what to do, for one side.
    fn words(self, source: AudioSource) -> (&'static str, &'static str) {
        use AudioSource::{LocalUser, SystemAudio};
        match (source, self) {
            (LocalUser, Self::Access) => (
                "Windows doesn't let Freely use the microphone. Allow it, then try again.",
                "Windows не даёт Freely доступ к микрофону. Разрешите его и повторите.",
            ),
            (LocalUser, Self::Missing) => (
                "The microphone isn't connected. Connect it and try again, or start a new meeting with another one.",
                "Микрофон не подключён. Подключите его и повторите или начните новую встречу с другим.",
            ),
            (LocalUser, Self::Changed) => (
                "The microphone's settings changed. Try again to go on.",
                "Настройки микрофона изменились. Повторите, чтобы продолжить.",
            ),
            (LocalUser, Self::Unreadable) => (
                "Freely can't use this microphone. Try again, or start a new meeting with another one.",
                "Freely не может работать с этим микрофоном. Повторите или начните новую встречу с другим.",
            ),
            (LocalUser, Self::Unknown) => (
                "Freely can't hear you. Check the microphone, then try again.",
                "Freely вас не слышит. Проверьте микрофон и повторите.",
            ),
            (SystemAudio, Self::Access) => (
                "Windows doesn't let Freely record the sound of this PC. Allow it, then try again.",
                "Windows не даёт Freely записывать звук этого компьютера. Разрешите это и повторите.",
            ),
            (SystemAudio, Self::Missing) => (
                "The meeting app isn't open. Open it, then try again.",
                "Приложение встречи не запущено. Откройте его и повторите.",
            ),
            (SystemAudio, Self::Changed) => (
                "The sound of this PC changed. Try again to go on.",
                "Звук этого компьютера изменился. Повторите, чтобы продолжить.",
            ),
            (SystemAudio, Self::Unreadable | Self::Unknown) => (
                "Freely can't hear the others. Check the meeting app, then try again.",
                "Freely не слышит собеседников. Проверьте приложение встречи и повторите.",
            ),
        }
    }
}

/// What the page says about every side that stopped, in one message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stopped {
    /// The same words as the state in the strip.
    pub(super) title: &'static str,
    /// What happened and what to do, in one or two short sentences.
    pub(super) line: &'static str,
    /// The page of Windows settings that may help.
    pub(super) fix: Option<Fix>,
}

/// Every side that failed, with the reason the session gave for it.
fn stopped(failed: &[(AudioSource, &str)], style: Style) -> Option<Stopped> {
    let (first, reason) = *failed.first()?;
    let both = failed.len() > 1;
    // The sound still arrives when only its transcription failed.
    let transcription = failed
        .iter()
        .find_map(|(_, reason)| reported_failure(reason).or_else(|| local_failure(reason)));
    let causes = failed.iter().map(|(_, reason)| Cause::of(reason));
    let cause = if both && causes.clone().any(|cause| cause == Cause::Access) {
        Cause::Access
    } else {
        Cause::of(reason)
    };
    let (en, ru) = transcription.unwrap_or(match cause {
        Cause::Access if both => (
            "Windows doesn't let Freely record sound. Allow it, then try again.",
            "Windows не даёт Freely записывать звук. Разрешите это и повторите.",
        ),
        _ if both => (
            "Freely can't hear anyone. Check your devices, then try again.",
            "Freely никого не слышит. Проверьте устройства и повторите.",
        ),
        cause => cause.words(first),
    });
    // A device that is not there has nothing to do with access.
    let fix = match (transcription, cause) {
        (Some(_), _) => None,
        (None, Cause::Access) => Some(Fix::Microphone),
        (None, Cause::Unknown) => Some(Fix::Sound),
        _ => None,
    };
    let title = stopped_title(&failed.iter().map(|(source, _)| *source).collect::<Vec<_>>());
    Some(Stopped {
        title: style.t(title.0, title.1),
        line: style.t(en, ru),
        fix,
    })
}

/// What stopped, for the header, the strip and the message itself.
pub(super) fn stopped_title(failed: &[AudioSource]) -> (&'static str, &'static str) {
    match failed {
        [AudioSource::LocalUser] => ("Microphone stopped", "Микрофон остановлен"),
        [AudioSource::SystemAudio] => ("Meeting audio stopped", "Звук встречи остановлен"),
        _ => ("Audio stopped", "Звук остановлен"),
    }
}

/// How the person goes on without the sides that stopped.
pub(super) fn go_on_without(failed: &[AudioSource]) -> (&'static str, &'static str) {
    match failed {
        [AudioSource::LocalUser] => ("Go on without the microphone", "Продолжить без микрофона"),
        [AudioSource::SystemAudio] => (
            "Go on without the meeting audio",
            "Продолжить без звука встречи",
        ),
        _ => ("Dismiss", "Закрыть"),
    }
}

impl LiveMeeting {
    /// The message about every side of the call that stopped, until the
    /// person goes on without them.
    pub(super) fn stopped(&self, style: Style) -> Option<Stopped> {
        let failed: Vec<_> = self
            .failed_sources()
            .into_iter()
            .map(|source| match self.status.sources.get(&source) {
                Some(SourceStatus::Failed(error)) => (source, error.user_action.as_str()),
                _ => (source, ""),
            })
            .collect();
        stopped(&failed, style).filter(|_| !self.view.went_on_without(&self.failed_sources()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::view::style::Style;
    use freely_storage::InterfaceLanguage;
    use AudioSource::{LocalUser, SystemAudio};

    fn styles() -> [Style; 2] {
        [InterfaceLanguage::English, InterfaceLanguage::Russian].map(Style::for_tests)
    }

    #[test]
    fn a_stopped_side_says_what_a_running_meeting_can_do() {
        for (reason, cause) in [
            (AudioCaptureError::Denied, Cause::Access),
            (AudioCaptureError::NoDevice, Cause::Missing),
            (AudioCaptureError::NoApplication, Cause::Missing),
            (AudioCaptureError::InvalidFormat, Cause::Unreadable),
            (
                AudioCaptureError::Configuration(
                    "The source clock does not match the session timeline. Resume the source."
                        .into(),
                ),
                Cause::Changed,
            ),
            (
                AudioCaptureError::Configuration("WASAPI worker exited during startup".into()),
                Cause::Unknown,
            ),
        ] {
            let reason = reason.to_string();
            assert_eq!(Cause::of(&reason), cause, "{reason}");
            for style in styles() {
                for source in [LocalUser, SystemAudio] {
                    let told = stopped(&[(source, &reason)], style).unwrap();
                    // The session's own words stay in the log.
                    assert_ne!(told.line, reason);
                    assert!(!told.line.contains("0x"));
                    assert_eq!(
                        told.fix.is_some(),
                        matches!(cause, Cause::Access | Cause::Unknown)
                    );
                }
            }
        }
    }

    #[test]
    fn two_stopped_sides_are_one_message() {
        let denied = AudioCaptureError::Denied.to_string();
        let gone = AudioCaptureError::NoDevice.to_string();
        let [english, russian] = styles();
        let both = stopped(&[(LocalUser, &gone), (SystemAudio, "")], english).unwrap();
        assert_eq!(both.title, "Audio stopped");
        assert!(both.line.contains("can't hear anyone"));
        // Access is what a person can give, whichever side reports it.
        let told = stopped(&[(LocalUser, &gone), (SystemAudio, &denied)], russian).unwrap();
        assert!(told.line.starts_with("Windows не даёт"));
        assert_eq!(told.fix, Some(Fix::Microphone));
        assert_eq!(stopped(&[], english), None);
    }

    #[test]
    fn a_transcription_that_failed_has_nothing_to_open_in_windows() {
        for error in freely_stt::CloudSpeechError::ALL {
            let reason = error.to_string();
            for style in styles() {
                let told = stopped(&[(SystemAudio, &reason)], style).unwrap();
                assert_eq!(told.fix, None, "{reason}");
            }
        }
    }
}
