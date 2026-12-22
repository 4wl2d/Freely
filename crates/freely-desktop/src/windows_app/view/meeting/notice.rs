//! Session messages in plain words. The session reports refusals and
//! failures as English sentences. Known ones get bilingual copy and a tone
//! that matches what happened: a refused request is information next to the
//! answer, a failed source or an unknown error is a failure in the banner
//! slot.
use super::super::feedback;
use super::super::Style;
use crate::windows_app::meeting_layout::{notice_key, NoticeKey};
use crate::windows_app::session::DISCONNECTED;
use crate::windows_app::LiveMeeting;
use freely_app::SessionStatusSlice;
use freely_core::{AudioSource, SessionPhase, TranscriptFinality};
use freely_desktop::theme::Tone;
use gpui::SharedString;

/// What the session's error line means.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::windows_app::view) enum Problem<'a> {
    /// Sleep or screen lock paused capture.
    SystemPause,
    /// One audio source failed, with the reason the host gave.
    Source(AudioSource, &'a str),
    /// A request arrived before the meeting could answer.
    NotReady,
    NotEnoughContext,
    NeedsQuestion,
    /// The process of the meeting is gone, so nothing is heard or answered
    /// any more.
    BrokeOff,
    Other(&'a str),
}

pub(in crate::windows_app::view) fn problem(status: &SessionStatusSlice) -> Option<Problem<'_>> {
    if status.system_paused && status.phase == SessionPhase::Paused {
        return Some(Problem::SystemPause);
    }
    let error = status.error.as_deref()?.trim();
    if error.is_empty() {
        return None;
    }
    for (prefix, source) in [
        ("Local microphone: ", AudioSource::LocalUser),
        ("Meeting audio: ", AudioSource::SystemAudio),
    ] {
        if let Some(reason) = error.strip_prefix(prefix) {
            return Some(Problem::Source(source, reason));
        }
    }
    Some(match error {
        "Wait for session preparation, or start/resume a session before asking for an answer." => {
            Problem::NotReady
        }
        "There is not enough finalized conversation for this action yet." => {
            Problem::NotEnoughContext
        }
        "Type a question or wait for conversation context." => Problem::NeedsQuestion,
        DISCONNECTED => Problem::BrokeOff,
        _ => Problem::Other(error),
    })
}

impl LiveMeeting {
    /// The message that a request came too early, while it shows.
    pub(in crate::windows_app) fn too_early(&self) -> Option<NoticeKey> {
        matches!(
            problem(&self.status),
            Some(Problem::NotReady | Problem::NotEnoughContext | Problem::NeedsQuestion)
        )
        .then(|| notice_key(&self.status))
        .flatten()
    }

    /// The meeting stopped by itself. What was said stays until the person
    /// ends it.
    pub(in crate::windows_app) fn broke_off(&self) -> bool {
        problem(&self.status) == Some(Problem::BrokeOff)
    }

    /// Nothing will be heard in this meeting again.
    pub(in crate::windows_app::view) fn hears_no_more(&self) -> bool {
        self.cloud_revoked() || self.broke_off()
    }

    /// How many lines of the transcript no longer change.
    pub(in crate::windows_app) fn finished_lines(&self) -> usize {
        self.transcript
            .segments
            .iter()
            .filter(|segment| segment.finality == TranscriptFinality::Final)
            .count()
    }
}

pub(super) struct Notice {
    pub(super) tone: Tone,
    pub(super) title: &'static str,
    pub(super) body: Option<SharedString>,
}

/// What to do about a meeting that broke off. Nothing is promised of one in
/// which nobody spoke.
pub(super) fn after_breaking_off(heard: bool) -> (&'static str, &'static str) {
    if heard {
        (
            "What was said so far is kept. End it to save the transcript.",
            "Всё сказанное на месте. Завершите встречу, чтобы сохранить транскрипт.",
        )
    } else {
        (
            "Nothing was said yet. End it, then start a new one.",
            "Пока никто ничего не сказал. Завершите её и начните новую.",
        )
    }
}

/// The same title as on the Mac.
pub(super) const BROKE_OFF: (&str, &str) =
    ("The meeting stopped unexpectedly", "Встреча прервалась");

/// Why nothing can be asked after that.
pub(super) const NO_QUESTIONS: (&str, &str) =
    ("You can't ask anything more", "Спросить больше нельзя");

/// The words for a problem. A side that stopped, a pause and a meeting that
/// broke off have words of their own.
pub(super) fn notice(problem: &Problem<'_>, style: Style) -> Option<Notice> {
    let described = |raw: &str| {
        let feedback = feedback::describe(raw, style.russian());
        SharedString::from(feedback.label())
    };
    Some(match problem {
        Problem::SystemPause | Problem::Source(..) | Problem::BrokeOff => return None,
        Problem::NotReady => Notice {
            tone: Tone::Accent,
            title: style.t("Answers are not ready yet", "Ответы пока недоступны"),
            body: Some(
                style
                    .t(
                        "Wait until Freely is listening, then ask again.",
                        "Дождитесь, когда Freely начнёт слушать, и спросите снова.",
                    )
                    .into(),
            ),
        },
        Problem::NotEnoughContext => Notice {
            tone: Tone::Accent,
            title: style.t("Not enough conversation yet", "Пока мало реплик"),
            body: Some(
                style
                    .t(
                        "Wait for a few finished lines, then try again.",
                        "Дождитесь нескольких законченных реплик и повторите.",
                    )
                    .into(),
            ),
        },
        Problem::NeedsQuestion => Notice {
            tone: Tone::Accent,
            title: style.t("Type a question first", "Сначала введите вопрос"),
            body: Some(
                style
                    .t(
                        "Or wait until there is conversation to answer.",
                        "Или дождитесь реплик, на которые можно ответить.",
                    )
                    .into(),
            ),
        },
        Problem::Other(error) => Notice {
            tone: Tone::Danger,
            title: style.t("Something went wrong", "Что-то пошло не так"),
            body: Some(described(error)),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(error: Option<&str>) -> SessionStatusSlice {
        SessionStatusSlice {
            error: error.map(str::to_owned),
            phase: SessionPhase::Running,
            ..Default::default()
        }
    }

    #[test]
    fn a_meeting_that_broke_off_promises_only_what_it_has() {
        let (heard, silent) = (after_breaking_off(true), after_breaking_off(false));
        assert!(heard.0.contains("save the transcript") && heard.1.contains("транскрипт"));
        assert!(!silent.0.contains("transcript") && !silent.1.contains("транскрипт"));
    }

    #[test]
    fn known_session_messages_map_to_plain_problems() {
        assert_eq!(problem(&status(None)), None);
        assert_eq!(problem(&status(Some("  "))), None);
        assert_eq!(
            problem(&status(Some("Local microphone: Allow access and retry."))),
            Some(Problem::Source(
                AudioSource::LocalUser,
                "Allow access and retry."
            ))
        );
        assert!(matches!(
            problem(&status(Some("Meeting audio: Reconnect the device."))),
            Some(Problem::Source(AudioSource::SystemAudio, _))
        ));
        let refused = [
            (
                "Wait for session preparation, or start/resume a session before asking for an answer.",
                Problem::NotReady,
            ),
            (
                "There is not enough finalized conversation for this action yet.",
                Problem::NotEnoughContext,
            ),
            (
                "Type a question or wait for conversation context.",
                Problem::NeedsQuestion,
            ),
        ];
        for (error, expected) in refused {
            let status = status(Some(error));
            let found = problem(&status).unwrap();
            assert_eq!(found, expected);
        }
        assert_eq!(
            problem(&status(Some(DISCONNECTED))),
            Some(Problem::BrokeOff)
        );
        assert_eq!(
            problem(&status(Some("Disk full"))),
            Some(Problem::Other("Disk full"))
        );
        let paused = SessionStatusSlice {
            system_paused: true,
            phase: SessionPhase::Paused,
            error: Some(
                "Capture paused for sleep or screen lock. Resume explicitly when ready.".into(),
            ),
            ..Default::default()
        };
        assert_eq!(problem(&paused), Some(Problem::SystemPause));
    }
}
