//! What the meeting is doing, in the words of the header and the strip, and
//! how each side of the call stands.
use super::stopped::stopped_title;
use super::Page;
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::view::page;
use crate::windows_app::view::style::Style;
use crate::windows_app::{CloudAudio, LiveMeeting};
use freely_app::{AudioInputLevel, SessionStatusSlice};
use freely_core::{AudioSource, SessionPhase, SourceStatus};
use freely_desktop::theme::Tone;
use gpui::IntoElement;

impl Style {
    /// The word for one side of the call as a screen reader hears it.
    pub(super) fn source_activity(
        self,
        status: &SessionStatusSlice,
        source: AudioSource,
    ) -> &'static str {
        let state = status.sources.get(&source);
        let level = status
            .input_levels
            .get(&source)
            .filter(|_| state == Some(&SourceStatus::Running));
        match (state, level) {
            (_, Some(AudioInputLevel::Waiting)) => self.t("Waiting for audio", "Ждём звук"),
            (_, Some(AudioInputLevel::NoAudio)) => self.t("No audio", "Нет звука"),
            (_, Some(AudioInputLevel::Quiet)) => self.t("Quiet", "Тихо"),
            (_, Some(_)) => self.t("Sound arrives", "Звук идёт"),
            (Some(SourceStatus::Preparing), _) => self.t("Starting…", "Подключается…"),
            (Some(SourceStatus::Running), _) => self.t("Listening", "Слушаю"),
            (Some(SourceStatus::Paused), _) => self.t("Paused", "Пауза"),
            (Some(SourceStatus::Failed(_)), _) => self.t("Unavailable", "Недоступен"),
            _ => self.t("Off", "Выкл."),
        }
    }

    /// The phase of the session alone.
    fn meeting_phase(self, status: &SessionStatusSlice) -> &'static str {
        match status.phase {
            SessionPhase::Preparing => self.t("Starting audio…", "Подключаем звук…"),
            SessionPhase::Running
                if status.sources.values().any(|s| *s == SourceStatus::Running) =>
            {
                self.t("Listening", "Слушаю")
            }
            SessionPhase::Recovering => self.t("Reconnecting audio…", "Восстанавливаем звук…"),
            SessionPhase::Paused => self.t("Paused", "Пауза"),
            SessionPhase::Stopping => self.t("Ending…", "Завершаем…"),
            _ => self.t("Not listening", "Не слушаю"),
        }
    }
}

/// How loud a side is, for its bars on the waterline. A running source that
/// hears nothing, or too little, is flagged in the warning tone.
pub(in crate::windows_app::view) fn source_meter(
    status: &SessionStatusSlice,
    source: AudioSource,
) -> (u8, Tone) {
    if status.sources.get(&source) != Some(&SourceStatus::Running) {
        return (0, Tone::Neutral);
    }
    match status.input_levels.get(&source) {
        Some(AudioInputLevel::NoAudio) => (0, Tone::Warning),
        Some(AudioInputLevel::Quiet) => (1, Tone::Warning),
        Some(AudioInputLevel::Low) => (2, Tone::Accent),
        Some(AudioInputLevel::Medium) => (3, Tone::Accent),
        Some(AudioInputLevel::High) => (4, Tone::Accent),
        _ => (0, Tone::Accent),
    }
}

/// The state of the meeting in a few words, with fewer for a narrow row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct State {
    pub(super) words: (&'static str, &'static str),
    pub(super) short: (&'static str, &'static str),
    pub(super) tone: Tone,
}

impl State {
    const fn new(words: (&'static str, &'static str), tone: Tone) -> Self {
        Self {
            words,
            short: words,
            tone,
        }
    }

    const fn short(self, short: (&'static str, &'static str)) -> Self {
        Self { short, ..self }
    }
}

/// How one side of the call stands, as the water shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app::view) enum Side {
    /// Heard, or about to be.
    On,
    /// Not listened to: turned off, left out of this meeting, or paused with
    /// the whole meeting.
    Off,
    /// No sound can come until someone does something, with a word for it.
    Trouble((&'static str, &'static str)),
}

impl LiveMeeting {
    /// Nobody is heard: every side of this meeting stopped.
    pub(super) fn nothing_is_heard(&self) -> bool {
        let failed = self.failed_sources();
        !failed.is_empty()
            && AudioSource::ALL
                .into_iter()
                .filter(|source| {
                    !matches!(
                        self.status.sources.get(source),
                        None | Some(SourceStatus::Stopped)
                    )
                })
                .all(|source| failed.contains(&source))
    }

    pub(in crate::windows_app::view) fn cloud_revoked(&self) -> bool {
        self.cloud_audio == CloudAudio::Revoked
    }

    /// A side that stopped needs a press, so it outranks the reconnecting and
    /// listening words, until the person goes on without it.
    pub(super) fn state(&self) -> State {
        self.state_beside(false)
    }

    /// The same beside the message about a stopped side, if that is `told`.
    /// The message has the words for it, and the meeting goes on.
    fn state_beside(&self, told: bool) -> State {
        let status = &self.status;
        if self.saving {
            return State::new(("Saving…", "Сохраняем…"), Tone::Neutral);
        }
        if self.broke_off() {
            return State::new(("Stopped", "Прервана"), Tone::Danger);
        }
        let running = matches!(
            status.phase,
            SessionPhase::Running | SessionPhase::Recovering
        );
        let open = running || status.phase == SessionPhase::Paused;
        if self.cloud_revoked() && open {
            // Stopping it is the person's own choice, so it is a warning
            // rather than a failure.
            return State::new(
                ("Cloud audio stopped", "Отправка звука остановлена"),
                Tone::Warning,
            )
            .short(("No audio", "Нет звука"));
        }
        if self.cloud_audio == CloudAudio::Revoking && open {
            return State::new(
                ("Stopping cloud audio…", "Останавливаем отправку звука…"),
                Tone::Neutral,
            )
            .short(("Stopping…", "Останавливаем…"));
        }
        let failed = self.failed_sources();
        if running && self.nothing_is_heard() {
            return State::new(("Audio stopped", "Звук остановлен"), Tone::Warning)
                .short(("No audio", "Нет звука"));
        }
        if running && !failed.is_empty() && !told && !self.view.went_on_without(&failed) {
            return State::new(stopped_title(&failed), Tone::Warning).short(match failed[0] {
                AudioSource::LocalUser => ("Microphone", "Микрофон"),
                AudioSource::SystemAudio => ("Meeting audio", "Звук встречи"),
            });
        }
        let listens = status
            .sources
            .values()
            .any(|state| *state == SourceStatus::Running);
        match status.phase {
            SessionPhase::Preparing => {
                State::new(("Starting audio…", "Подключаем звук…"), Tone::Neutral)
                    .short(("Starting…", "Подключаем…"))
            }
            SessionPhase::Running if listens && self.transcription_only => {
                State::new(("Transcription only", "Только расшифровка"), Tone::Accent)
                    .short(("Transcribing", "Расшифровка"))
            }
            SessionPhase::Running if listens => State::new(("Listening", "Слушаю"), Tone::Accent),
            SessionPhase::Recovering => State::new(
                ("Reconnecting audio…", "Восстанавливаем звук…"),
                Tone::Warning,
            )
            .short(("Reconnecting…", "Соединяем…")),
            SessionPhase::Paused if status.system_paused => {
                State::new(("Auto-paused", "Автопауза"), Tone::Warning)
            }
            // A pause the person chose is not a problem.
            SessionPhase::Paused => State::new(("Paused", "Пауза"), Tone::Neutral),
            SessionPhase::Stopping => State::new(("Ending…", "Завершаем…"), Tone::Neutral),
            _ => State::new(("Not listening", "Не слушаю"), Tone::Neutral),
        }
    }

    /// What a start that takes longer than a moment waits for. The clock is
    /// running, so it also says that nothing is heard.
    pub(in crate::windows_app::view) fn slow_start(&self) -> Option<(&'static str, &'static str)> {
        /// Seconds that still are a moment.
        const MOMENT: f64 = 5.;
        (!self.status.capture_started && self.status.elapsed_seconds >= MOMENT).then_some(
            if self.cloud_audio == CloudAudio::Local {
                (
                    "The speech model is still loading. Freely does not hear anything yet.",
                    "Модель речи ещё загружается. Freely пока ничего не слышит.",
                )
            } else {
                (
                    "Still connecting to the speech service. Freely does not hear anything yet.",
                    "Сервис расшифровки ещё не подключился. Freely пока ничего не слышит.",
                )
            },
        )
    }

    /// The sound of the call that has not arrived, if no failure explains it.
    pub(in crate::windows_app::view) fn call_audio(
        &self,
    ) -> Option<crate::windows_app::meeting_layout::CallAudio> {
        let explained = self.failed_sources().contains(&AudioSource::SystemAudio)
            || self.status.phase != SessionPhase::Running
            || self.cloud_revoked();
        (!explained)
            .then(|| self.view.call.asks(&self.status))
            .flatten()
    }

    pub(in crate::windows_app::view) fn side(&self, source: AudioSource) -> Side {
        use crate::windows_app::meeting_layout::CallAudio;
        const SILENT: (&str, &str) = ("no sound", "нет звука");
        match self.status.sources.get(&source) {
            _ if self.hears_no_more() => Side::Off,
            Some(SourceStatus::Failed(_)) => Side::Trouble(("stopped", "нет связи")),
            Some(SourceStatus::Running | SourceStatus::Preparing) => {
                let silent = match source {
                    AudioSource::LocalUser => self.view.call.microphone_silent(&self.status),
                    // Silence may only mean that nobody has spoken yet.
                    AudioSource::SystemAudio => {
                        matches!(
                            self.call_audio(),
                            Some(CallAudio::Missing | CallAudio::Gone)
                        )
                    }
                };
                if silent {
                    Side::Trouble(SILENT)
                } else {
                    Side::On
                }
            }
            _ => Side::Off,
        }
    }

    /// What a screen reader says of the meeting: what it is doing, with the
    /// state of the cloud audio.
    fn spoken_state(&self, style: Style) -> String {
        let phase = style.meeting_phase(&self.status);
        let state = self.state();
        match self.cloud_audio {
            // It says nothing more about audio that goes nowhere.
            _ if self.broke_off() => style.t(state.words.0, state.words.1).to_owned(),
            CloudAudio::Revoking => style.t(state.words.0, state.words.1).to_owned(),
            CloudAudio::Revoked => format!(
                "{} · {phase}",
                style.t("Cloud audio stopped", "Отправка звука остановлена"),
            ),
            CloudAudio::Local => style.t(state.words.0, state.words.1).to_owned(),
            CloudAudio::Sharing => format!(
                "{} · {}",
                style.t("Cloud transcription", "Облачная расшифровка"),
                style.t(state.words.0, state.words.1)
            ),
        }
    }

    pub(super) fn clock(&self) -> String {
        super::reading::clock(self.status.elapsed_seconds)
    }
}

impl Page<'_> {
    pub(super) fn status_marker(self, frame: &Frame) -> impl IntoElement + use<> {
        frame.marker(
            Target::Status,
            self.style.t("Meeting status", "Статус встречи").into(),
            Some(self.live.spoken_state(self.style)),
        )
    }

    pub(super) fn clock_marker(self, frame: &Frame) -> impl IntoElement + use<> {
        frame.marker(
            Target::CompactElapsedTime,
            self.style.t("Elapsed time", "Время встречи").into(),
            Some(self.live.clock()),
        )
    }

    /// The state and the clock at the left of the header, beside the message
    /// about a stopped side, if that is `told`.
    pub(super) fn header(self, told: bool) -> page::State {
        let state = self.live.state_beside(told);
        let (en, ru) = if self.room.width < 420. {
            state.short
        } else {
            state.words
        };
        page::State {
            words: self.style.t(en, ru).into(),
            tone: state.tone,
            marker: self
                .frame
                .map(|frame| self.status_marker(frame).into_any_element()),
            clock: self.live.clock().into(),
            clock_marker: self
                .frame
                .map(|frame| self.clock_marker(frame).into_any_element()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::surface_fixture::meeting_state;
    use freely_core::{AppError, AppErrorCategory, AppErrorDomain};
    use freely_desktop::answer_actions::AnswerAction;
    use freely_storage::InterfaceLanguage;

    /// The check of an installed meeting (`script/windows`) waits for these
    /// exact words.
    #[test]
    fn a_cloud_meeting_whose_only_source_failed_says_that_the_audio_stopped() {
        let failed = SourceStatus::Failed(AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            "Audio could not start.",
            "source_unavailable",
        ));
        let mut live = meeting_state(false);
        live.cloud_audio = CloudAudio::Sharing;
        live.status.phase = SessionPhase::Recovering;
        live.status.sources = [(AudioSource::SystemAudio, failed)].into();
        let spoken = |language| live.spoken_state(Style::for_tests(language));
        assert_eq!(
            spoken(InterfaceLanguage::English),
            "Cloud transcription · Audio stopped"
        );
        assert_eq!(
            spoken(InterfaceLanguage::Russian),
            "Облачная расшифровка · Звук остановлен"
        );
    }

    #[test]
    fn a_message_about_one_stopped_side_leaves_the_state_to_the_rest_of_the_call() {
        let failed = || {
            SourceStatus::Failed(AppError::new(
                AppErrorDomain::Audio,
                AppErrorCategory::Interrupted,
                "The device is gone.",
                "test",
            ))
        };
        let mut live = meeting_state(true);
        live.status.phase = SessionPhase::Running;
        live.status.sources = [
            (AudioSource::LocalUser, failed()),
            (AudioSource::SystemAudio, SourceStatus::Running),
        ]
        .into();
        let listening = State::new(("Listening", "Слушаю"), Tone::Accent);
        assert_eq!(live.state_beside(true), listening);
        // Without the message, in the strip and for a screen reader, the
        // state names the side.
        assert_eq!(live.state().words.0, "Microphone stopped");
        assert_eq!(
            live.spoken_state(Style::for_tests(InterfaceLanguage::English)),
            "Microphone stopped"
        );
        // Nobody is heard any more, and only the message says why.
        live.status
            .sources
            .insert(AudioSource::SystemAudio, failed());
        assert_eq!(live.state_beside(true).words.0, "Audio stopped");
    }

    #[test]
    fn a_meeting_that_broke_off_has_one_state_and_nothing_to_turn_on() {
        let mut live = meeting_state(true);
        let gone = AppError::new(
            AppErrorDomain::Session,
            AppErrorCategory::Interrupted,
            crate::windows_app::session::DISCONNECTED,
            "session_child_disconnected",
        );
        live.status.phase = SessionPhase::Idle;
        live.status.error = Some(gone.user_action.clone());
        live.status.sources = AudioSource::ALL
            .map(|side| (side, SourceStatus::Failed(gone.clone())))
            .into();
        for cloud in [CloudAudio::Local, CloudAudio::Sharing, CloudAudio::Revoked] {
            live.cloud_audio = cloud;
            assert_eq!(live.state().words, ("Stopped", "Прервана"));
            assert_eq!(
                live.spoken_state(Style::for_tests(InterfaceLanguage::English)),
                "Stopped"
            );
            // The sides did not fail by themselves, and nothing leaves the PC.
            for side in AudioSource::ALL {
                assert_eq!(live.side(side), Side::Off);
                assert_eq!(live.source_action(side), None);
            }
            assert!(!live.can_revoke_cloud_speech());
        }
        // The last answer can still be copied, and only that.
        let actions = AnswerAction::ALL
            .into_iter()
            .filter(|action| live.answer_action(*action).is_some())
            .collect::<Vec<_>>();
        assert_eq!(actions, [AnswerAction::Copy]);
        assert!(!live.can_request_answer());
    }

    #[test]
    fn a_slow_start_says_that_nothing_is_heard_and_what_it_waits_for() {
        let mut live = meeting_state(false);
        live.status.capture_started = false;
        live.status.elapsed_seconds = 1.;
        assert_eq!(live.slow_start(), None);
        live.status.elapsed_seconds = 6.;
        for (cloud, waits) in [
            (CloudAudio::Local, "The speech model is still loading."),
            (
                CloudAudio::Sharing,
                "Still connecting to the speech service.",
            ),
        ] {
            live.cloud_audio = cloud;
            let (words, _) = live.slow_start().expect("the start is slow");
            assert!(words.starts_with(waits));
            assert!(words.ends_with("Freely does not hear anything yet."));
        }
        live.status.capture_started = true;
        assert_eq!(live.slow_start(), None);
    }
}
