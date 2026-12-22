//! A side of the call that stopped: what happened in the panel's own words,
//! and the one way back for every side that needs it.
use super::audio::source_failure;
use super::session::{session_problem, SessionProblem};
use super::PanelView;
use crate::native::meeting_accessibility::MeetingPanelControl;
use crate::view::text;
use freely_mac_host::protocol::{MeetingAudioSource, MeetingLanguage};

/// Why capture stopped, as far as the person can do something about it. The
/// host explains it in English for the log, and some of its advice, such as
/// choosing another device, is not possible in a running meeting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// macOS does not let Freely record.
    Access,
    /// The chosen microphone is not there, or the meeting app is not open.
    Missing,
    /// It was there and went away.
    Gone,
    /// The Mac moved on to another microphone.
    Switched,
    /// It goes on with other settings than it started with.
    Changed,
    /// Its sound cannot be read at all.
    Unreadable,
    Unknown,
}

impl Cause {
    fn of(reason: &str) -> Self {
        let says = |words: &str| reason.contains(words);
        if says("ermission denied") {
            Self::Access
        } else if says("exited") || says("disconnected") {
            Self::Gone
        } else if says("is unavailable. Choose") || says("is unavailable. Select") {
            Self::Missing
        } else if says("default microphone changed") {
            Self::Switched
        } else if says("changed") || says("does not match the session timeline") {
            Self::Changed
        } else if says("format could not be converted") {
            Self::Unreadable
        } else {
            Self::Unknown
        }
    }

    /// What happened and what to do, for one side.
    fn words(self, source: MeetingAudioSource) -> (&'static str, &'static str) {
        use MeetingAudioSource::{Microphone, SystemAudio};
        match (source, self) {
            (Microphone, Self::Access) => (
                "macOS doesn't let Freely use the microphone. Allow it, then try again.",
                "macOS не даёт Freely доступ к микрофону. Разрешите его и повторите.",
            ),
            (Microphone, Self::Missing) => (
                "The microphone isn't connected. Connect it and try again, or start a new meeting with another one.",
                "Микрофон не подключён. Подключите его и повторите или начните новую встречу с другим.",
            ),
            (Microphone, Self::Gone) => (
                "The microphone was disconnected. Check it, then try again.",
                "Микрофон отключился. Проверьте его и повторите.",
            ),
            (Microphone, Self::Switched) => (
                "The Mac switched to another microphone. Try again to use it.",
                "Mac переключился на другой микрофон. Повторите, чтобы перейти на него.",
            ),
            (Microphone, Self::Changed) => (
                "The microphone's settings changed. Try again to go on.",
                "Настройки микрофона изменились. Повторите, чтобы продолжить.",
            ),
            (Microphone, Self::Unreadable) => (
                "Freely can't use this microphone. Try again, or start a new meeting with another one.",
                "Freely не может работать с этим микрофоном. Повторите или начните новую встречу с другим.",
            ),
            (Microphone, Self::Unknown) => (
                "Freely can't hear you. Check the microphone, then try again.",
                "Freely вас не слышит. Проверьте микрофон и повторите.",
            ),
            (SystemAudio, Self::Access) => (
                "macOS doesn't let Freely record system audio. Allow it, then try again.",
                "macOS не даёт Freely записывать системный звук. Разрешите это и повторите.",
            ),
            (SystemAudio, Self::Missing) => (
                "The meeting app isn't open. Open it, then try again.",
                "Приложение встречи не запущено. Откройте его и повторите.",
            ),
            (SystemAudio, Self::Gone) => (
                "The meeting app was closed. Open it, then try again.",
                "Приложение встречи закрылось. Откройте его и повторите.",
            ),
            (SystemAudio, Self::Switched | Self::Changed) => (
                "The sound of this Mac changed. Try again to go on.",
                "Звук этого Mac изменился. Повторите, чтобы продолжить.",
            ),
            (SystemAudio, Self::Unreadable | Self::Unknown) => (
                "Freely can't hear the others. Check the meeting app, then try again.",
                "Freely не слышит собеседников. Проверьте приложение встречи и повторите.",
            ),
        }
    }
}

/// What the panel says about every side that stopped, in one message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stopped {
    /// The same words as the header.
    pub(super) title: &'static str,
    /// What happened and what to do, in one or two short sentences.
    pub(super) line: &'static str,
    /// The page of System Settings that may help.
    pub(super) settings: Option<MeetingAudioSource>,
}

/// `failed` sides, and the one `reported` with its reason: the session names
/// one failure at a time.
fn stopped(
    failed: &[MeetingAudioSource],
    reported: Option<(MeetingAudioSource, &str)>,
    language: MeetingLanguage,
) -> Option<Stopped> {
    let tr = |(en, ru): (&'static str, &'static str)| text(language, en, ru);
    let first = *failed.first()?;
    // A side without a reason of its own stopped with the other one.
    let transcription = reported.and_then(|(_, reason)| source_failure(reason, language));
    let cause = reported
        .filter(|(source, _)| failed.contains(source))
        .map_or(Cause::Unknown, |(_, reason)| Cause::of(reason));
    let both = failed.len() > 1;
    let line = transcription.unwrap_or_else(|| {
        tr(match cause {
            Cause::Access if both => (
                "macOS doesn't let Freely record sound. Allow it, then try again.",
                "macOS не даёт Freely записывать звук. Разрешите это и повторите.",
            ),
            _ if both => (
                "Freely can't hear anyone. Check your devices, then try again.",
                "Freely никого не слышит. Проверьте устройства и повторите.",
            ),
            cause => cause.words(first),
        })
    });
    // The sound still arrives when only its transcription failed, and a
    // device that went away has nothing to do with access.
    let access = transcription.is_none() && matches!(cause, Cause::Access | Cause::Unknown);
    Some(Stopped {
        title: tr(stopped_title(failed)),
        line,
        settings: access.then_some(reported.map_or(first, |(source, _)| source)),
    })
}

/// What stopped, for the header, the strip and the message itself.
pub(super) fn stopped_title(failed: &[MeetingAudioSource]) -> (&'static str, &'static str) {
    match failed {
        [MeetingAudioSource::Microphone] => ("Microphone stopped", "Микрофон остановлен"),
        [MeetingAudioSource::SystemAudio] => ("Meeting audio stopped", "Звук встречи остановлен"),
        _ => ("Audio stopped", "Звук остановлен"),
    }
}

impl PanelView {
    /// The message about every side of the call that stopped.
    pub(super) fn stopped_audio(&self, language: MeetingLanguage) -> Option<Stopped> {
        let reported = match session_problem(&self.session) {
            Some(SessionProblem::Source(source, reason)) => Some((source, reason)),
            _ => None,
        };
        stopped(&self.failed_sources(), reported, language)
    }

    /// One press that connects every stopped side again.
    pub(super) fn retry_stopped_audio(&self) -> Option<MeetingPanelControl> {
        let mut retries = self
            .failed_sources()
            .into_iter()
            .filter_map(|source| self.meeting_audio_retry_control(source));
        let first = retries.next()?;
        Some(match retries.next() {
            Some(second) => MeetingPanelControl::RetryAllAudio([first, second]),
            None => MeetingPanelControl::RetryAudio(first),
        })
    }

    /// Whether the person went on without the sides that are stopped now.
    /// Another side that stops, or the same one stopping again, is news.
    pub(super) fn stopped_audio_put_aside(&self) -> bool {
        !self.meeting_ui.went_on_without.is_empty()
            && self.meeting_ui.went_on_without == self.failed_sources()
    }

    /// Goes on without the sides that stopped. The footer and the strip keep
    /// their marks, which connect them again.
    pub(crate) fn put_stopped_audio_aside(&mut self, revision: u64) {
        if revision == self.audio_retry_revision {
            self.meeting_ui.went_on_without = self.failed_sources();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::active_panel;
    use freely_audio::AudioCaptureError;
    use freely_mac_host::protocol::{AudioSourceRetry, SessionSnapshot, SessionStatus};
    use MeetingAudioSource::{Microphone, SystemAudio};

    const LANGUAGES: [MeetingLanguage; 2] = [MeetingLanguage::English, MeetingLanguage::Russian];

    #[test]
    fn a_stopped_side_says_what_a_running_meeting_can_do() {
        for (reason, cause) in [
            (AudioCaptureError::Denied.to_string(), Cause::Access),
            (AudioCaptureError::NoDevice.to_string(), Cause::Missing),
            (AudioCaptureError::NoApplication.to_string(), Cause::Missing),
            (
                AudioCaptureError::InvalidFormat.to_string(),
                Cause::Unreadable,
            ),
            (
                "The selected audio device disconnected. Select it again to resume.".into(),
                Cause::Gone,
            ),
            (
                "The selected meeting application exited. Select it again to resume.".into(),
                Cause::Gone,
            ),
            (
                "The default microphone changed. Resume the source to use the new input.".into(),
                Cause::Switched,
            ),
            (
                "System audio format changed. Resume the selected source.".into(),
                Cause::Changed,
            ),
            (
                "The source clock does not match the session timeline. Resume the source.".into(),
                Cause::Changed,
            ),
            ("Core Audio start (-50).".into(), Cause::Unknown),
        ] {
            assert_eq!(Cause::of(&reason), cause, "{reason}");
            for source in [Microphone, SystemAudio] {
                for language in LANGUAGES {
                    let told = stopped(&[source], Some((source, &reason)), language).unwrap();
                    // Nothing of the host's own English shows, and nothing
                    // asks for a choice that this meeting cannot offer.
                    for word in ["Resume", "resume", "Select", "Choose", "Core Audio"] {
                        assert!(!told.line.contains(word), "{}", told.line);
                    }
                    assert_eq!(
                        told.settings.is_some(),
                        matches!(cause, Cause::Access | Cause::Unknown),
                        "{reason}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_failed_transcription_is_never_blamed_on_the_device() {
        for error in freely_stt::CloudSpeechError::ALL {
            let reason = error.to_string();
            for language in LANGUAGES {
                for failed in [&[Microphone][..], &[Microphone, SystemAudio]] {
                    let told = stopped(failed, Some((Microphone, &reason)), language).unwrap();
                    assert_eq!(Some(told.line), source_failure(&reason, language));
                    assert_eq!(told.settings, None);
                }
            }
        }
    }

    #[test]
    fn two_stopped_sides_are_one_message_with_one_way_back() {
        let id = uuid::Uuid::new_v4().to_string();
        let retry = |source| AudioSourceRetry {
            source,
            session_id: id.clone(),
        };
        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            diagnostics_session_id: Some(id.clone()),
            audio_source_retries: vec![retry(Microphone)],
            ..Default::default()
        });
        assert!(matches!(
            view.retry_stopped_audio(),
            Some(MeetingPanelControl::RetryAudio(control)) if control.source == Microphone
        ));
        // The person goes on without the microphone.
        view.put_stopped_audio_aside(view.audio_retry_revision.wrapping_add(1));
        assert!(!view.stopped_audio_put_aside(), "a button from before");
        view.put_stopped_audio_aside(view.audio_retry_revision);
        assert!(view.stopped_audio_put_aside());
        // The other side stops as well: that is a new message.
        let mut both = view.session.clone();
        both.audio_source_retries.push(retry(SystemAudio));
        view.update_session(true, both.clone());
        assert!(!view.stopped_audio_put_aside());
        assert_eq!(
            view.stopped_audio(MeetingLanguage::English).unwrap().title,
            "Audio stopped"
        );
        assert!(matches!(
            view.retry_stopped_audio(),
            Some(MeetingPanelControl::RetryAllAudio(controls))
                if controls.map(|control| control.source) == [Microphone, SystemAudio]
        ));
        // A side that connects and stops again is news as well.
        view.put_stopped_audio_aside(view.audio_retry_revision);
        both.audio_source_retries.clear();
        view.update_session(true, both.clone());
        both.audio_source_retries = vec![retry(Microphone), retry(SystemAudio)];
        view.update_session(true, both);
        assert!(!view.stopped_audio_put_aside());
    }
}
