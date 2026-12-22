//! Audio and timing labels shared by both meeting layouts.
use super::session::{session_problem, SessionProblem};
use super::PanelView;
use crate::view::text;
use freely_mac_host::protocol::{
    AudioSourceActivity, MeetingAudioSource, MeetingLanguage, SessionSnapshot, SessionStatus,
};

pub(super) fn has_system_signal(session: &SessionSnapshot) -> bool {
    matches!(
        session.system_audio_activity,
        AudioSourceActivity::Low | AudioSourceActivity::Medium | AudioSourceActivity::High
    ) || heard(session, MeetingAudioSource::SystemAudio)
}

impl PanelView {
    /// A Core Audio tap can start and deliver zeroes after a permission
    /// denial. Silence alone cannot tell us whether the user refused access.
    pub(super) fn waiting_for_call(&self) -> bool {
        !self.system_audio_seen
            && self.session.status == SessionStatus::Running
            && !self.session.cloud_speech_revoked
            && self.session.capture_ready
            && self.session.elapsed_seconds >= 4
            && matches!(
                self.session.system_audio_activity,
                AudioSourceActivity::Quiet | AudioSourceActivity::NoAudio
            )
    }

    /// Nobody is heard yet. The state says Listening once the person's own
    /// words arrive, and the page goes on saying that the call is missing.
    pub(super) fn waiting_for_anyone(&self) -> bool {
        self.waiting_for_call() && !heard(&self.session, MeetingAudioSource::Microphone)
    }

    /// The microphone runs and delivers nothing at all, not even the noise
    /// of a quiet room: a muted, a wrong or a lost device.
    pub(super) fn silent_microphone(&self) -> bool {
        let session = &self.session;
        session.status == SessionStatus::Running
            && !session.cloud_speech_revoked
            && session.capture_ready
            && session.elapsed_seconds >= 4
            && session.microphone_activity == AudioSourceActivity::NoAudio
            && (!heard(session, MeetingAudioSource::Microphone)
                || self.no_sound.lasts(session, MeetingAudioSource::Microphone))
    }

    /// The call was heard, and for a good while nothing of it arrives.
    pub(super) fn call_went_silent(&self) -> bool {
        self.system_audio_seen
            && !self.session.cloud_speech_revoked
            && self
                .no_sound
                .lasts(&self.session, MeetingAudioSource::SystemAudio)
    }

    /// Why the meeting transport cannot be used right now.
    pub(super) fn transport_blocker(&self) -> (&'static str, &'static str) {
        if self.screen_picker.is_open() {
            (
                "Finish with the picture of the screen first",
                "Сначала закончите с кадром экрана",
            )
        } else if self.presentation_picker.is_open() {
            (
                "Close Presentation settings first",
                "Сначала закройте настройки презентации",
            )
        } else if self.diagnostics_in_progress() {
            (
                "Wait until diagnostics are saved",
                "Дождитесь сохранения диагностики",
            )
        } else if self.session.cloud_speech_revoked {
            ("Cloud audio stopped", "Отправка звука остановлена")
        } else {
            ("Not available right now", "Сейчас недоступно")
        }
    }

    /// Why a source cannot be paused or resumed right now.
    pub(super) fn source_blocker(
        &self,
        source: MeetingAudioSource,
    ) -> (&'static str, &'static str) {
        if self.session.system_paused {
            (
                "Paused for sleep or screen lock",
                "Пауза из-за сна или блокировки экрана",
            )
        } else if self.session.cloud_speech_revoked {
            ("Cloud audio stopped", "Отправка звука остановлена")
        } else if self.failed_sources().contains(&source) {
            match source {
                MeetingAudioSource::Microphone => ("The microphone stopped", "Микрофон остановлен"),
                MeetingAudioSource::SystemAudio => {
                    ("Meeting audio stopped", "Звук встречи остановлен")
                }
            }
        } else if self.session.status == SessionStatus::Paused {
            ("Resume the meeting first", "Сначала продолжите встречу")
        } else {
            match source_activity(&self.session, source) {
                AudioSourceActivity::Off => ("Off for this meeting", "Выключен для этой встречи"),
                AudioSourceActivity::Starting => ("Starting…", "Подключается…"),
                AudioSourceActivity::Unavailable => ("Unavailable", "Недоступен"),
                _ => self.transport_blocker(),
            }
        }
    }
}

pub(super) fn source_name(source: MeetingAudioSource, language: MeetingLanguage) -> &'static str {
    match source {
        MeetingAudioSource::Microphone => text(language, "Microphone", "Микрофон"),
        MeetingAudioSource::SystemAudio => text(language, "Meeting audio", "Звук встречи"),
    }
}

pub(super) fn source_activity(
    session: &SessionSnapshot,
    source: MeetingAudioSource,
) -> AudioSourceActivity {
    match source {
        MeetingAudioSource::Microphone => session.microphone_activity,
        MeetingAudioSource::SystemAudio => session.system_audio_activity,
    }
}

pub(super) fn audio_activity(
    activity: AudioSourceActivity,
    language: MeetingLanguage,
) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match activity {
        AudioSourceActivity::Off => tr("Off", "Выкл."),
        AudioSourceActivity::Starting => tr("Starting…", "Подключается…"),
        AudioSourceActivity::Paused => tr("Paused", "Пауза"),
        AudioSourceActivity::Unavailable => tr("Unavailable", "Недоступен"),
        AudioSourceActivity::Waiting => tr("Waiting for audio", "Ждём звук"),
        AudioSourceActivity::NoAudio => tr("No audio arriving", "Звук не поступает"),
        AudioSourceActivity::Quiet => tr("Quiet", "Тихо"),
        AudioSourceActivity::Low => tr("Low level", "Низкий уровень"),
        AudioSourceActivity::Medium => tr("Medium level", "Средний уровень"),
        AudioSourceActivity::High => tr("High level", "Высокий уровень"),
    }
}

/// The meter shows four bars. Silence and every state without input are 0.
pub(super) fn meter_level(activity: AudioSourceActivity) -> u8 {
    match activity {
        AudioSourceActivity::Off
        | AudioSourceActivity::Starting
        | AudioSourceActivity::Paused
        | AudioSourceActivity::Unavailable
        | AudioSourceActivity::Waiting
        | AudioSourceActivity::NoAudio => 0,
        AudioSourceActivity::Quiet => 1,
        AudioSourceActivity::Low => 2,
        AudioSourceActivity::Medium => 3,
        AudioSourceActivity::High => 4,
    }
}

/// What the user can do about a quiet or failed source. The English copy
/// names Privacy & Security, which the recovery acceptance check reads.
pub(super) fn source_help(view: &PanelView, language: MeetingLanguage) -> Option<&'static str> {
    audio_recovery(&view.session, language).or_else(|| {
        view.waiting_for_call().then(|| {
            text(
                language,
                "If you hear the call, check system audio access in Privacy & Security.",
                "Слышите собеседника? Проверьте доступ Freely к системному звуку.",
            )
        })
    })
}

/// Why a source stopped, in the panel's language, when its transcription
/// failed. The sound still arrives then, so the device and macOS access
/// have nothing to do with it.
pub(super) fn source_failure(reason: &str, language: MeetingLanguage) -> Option<&'static str> {
    freely_desktop::cloud_speech::reported_failure(reason)
        .or_else(|| freely_desktop::cloud_speech::local_failure(reason))
        .map(|(en, ru)| text(language, en, ru))
}

/// Whether the failure the session reports is one of cloud transcription.
fn cloud_failure_reported(session: &SessionSnapshot) -> bool {
    matches!(
        session_problem(session),
        Some(SessionProblem::Source(_, reason))
            if freely_desktop::cloud_speech::reported_failure(reason).is_some()
    )
}

/// Since when, on the meeting clock, a running side delivers no sound at
/// all, not even the noise of a quiet room: the microphone first, then the
/// call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct NoSound([Option<u64>; 2]);

impl NoSound {
    /// A moment without sound is a hiccup of the device.
    const MICROPHONE: u64 = 10;
    /// An app that plays nothing delivers nothing, and everybody in a call
    /// may be reading for a while.
    const CALL: u64 = 60;

    fn place(source: MeetingAudioSource) -> usize {
        usize::from(source == MeetingAudioSource::SystemAudio)
    }

    pub(super) fn follow(&mut self, session: &SessionSnapshot) {
        let listening = session.status == SessionStatus::Running && session.capture_ready;
        for source in [
            MeetingAudioSource::Microphone,
            MeetingAudioSource::SystemAudio,
        ] {
            let silent =
                listening && source_activity(session, source) == AudioSourceActivity::NoAudio;
            let since = &mut self.0[Self::place(source)];
            *since = silent.then(|| since.unwrap_or(session.elapsed_seconds));
        }
    }

    /// Whether a side that was heard before went silent for good.
    fn lasts(&self, session: &SessionSnapshot, source: MeetingAudioSource) -> bool {
        let patience = match source {
            MeetingAudioSource::Microphone => Self::MICROPHONE,
            MeetingAudioSource::SystemAudio => Self::CALL,
        };
        self.0[Self::place(source)].is_some_and(|since| session.elapsed_seconds >= since + patience)
    }
}

/// How one side of the call stands, as the footer shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceSide {
    /// Heard, or about to be.
    On,
    /// Not listened to: turned off, left out of this meeting, or paused
    /// with the whole meeting.
    Off,
    /// No sound can come until someone does something, with a word for it.
    Trouble((&'static str, &'static str)),
}

pub(super) fn source_side(view: &PanelView, source: MeetingAudioSource) -> SourceSide {
    let session = &view.session;
    let activity = source_activity(session, source);
    if view.failed_sources().contains(&source) || activity == AudioSourceActivity::Unavailable {
        return SourceSide::Trouble(("stopped", "нет связи"));
    }
    let unheard = match source {
        MeetingAudioSource::Microphone => view.silent_microphone(),
        // Silence may only mean that nobody has spoken yet.
        MeetingAudioSource::SystemAudio => {
            (activity == AudioSourceActivity::NoAudio && view.waiting_for_call())
                || view.call_went_silent()
        }
    };
    if unheard {
        return SourceSide::Trouble(("no sound", "нет звука"));
    }
    match activity {
        AudioSourceActivity::Off | AudioSourceActivity::Paused => SourceSide::Off,
        _ => SourceSide::On,
    }
}

/// Whether the transcript has words from `source`.
fn heard(session: &SessionSnapshot, source: MeetingAudioSource) -> bool {
    session.transcript.iter().any(|line| {
        line.timing.is_some_and(|timing| {
            timing.source == source
                && !matches!(
                    timing.detail,
                    freely_mac_host::protocol::TranscriptDetail::Gap { .. }
                )
        })
    })
}

/// What to try when a working source has not delivered any sound yet.
pub(super) fn quiet_hint(
    view: &PanelView,
    source: MeetingAudioSource,
    language: MeetingLanguage,
) -> Option<&'static str> {
    let session = &view.session;
    let activity = source_activity(session, source);
    match source {
        MeetingAudioSource::Microphone => (!heard(session, source)
            && matches!(
                activity,
                AudioSourceActivity::NoAudio | AudioSourceActivity::Quiet
            ))
        .then(|| {
            text(
                language,
                "Speak into the selected microphone and check its input level.",
                "Скажите что-нибудь в выбранный микрофон и проверьте уровень входа.",
            )
        }),
        MeetingAudioSource::SystemAudio => (activity == AudioSourceActivity::NoAudio
            && source_help(view, language).is_none())
        .then(|| {
            text(
                language,
                "Play audio in the selected source and check its volume.",
                "Запустите звук в выбранном источнике и проверьте громкость.",
            )
        }),
    }
}

/// The accessible summary of both sources and any recovery help.
pub(super) fn sources_summary(view: &PanelView, language: MeetingLanguage) -> String {
    let session = &view.session;
    let mut summary = format!(
        "{} · {}\n{} · {}",
        source_name(MeetingAudioSource::Microphone, language),
        audio_activity(session.microphone_activity, language),
        source_name(MeetingAudioSource::SystemAudio, language),
        audio_activity(session.system_audio_activity, language),
    );
    if let Some(help) = source_help(view, language) {
        summary.push('\n');
        summary.push_str(help);
    }
    for source in [
        MeetingAudioSource::Microphone,
        MeetingAudioSource::SystemAudio,
    ] {
        if let Some(hint) = quiet_hint(view, source, language) {
            summary.push('\n');
            summary.push_str(hint);
        }
    }
    summary
}

/// A source may have disconnected or been denied permission. Offer a path
/// back only while this meeting actually permits a retry.
pub(super) fn audio_recovery(
    session: &SessionSnapshot,
    language: MeetingLanguage,
) -> Option<&'static str> {
    let id = session.active_session_id()?;
    // Checking the device or macOS access does not bring back a cloud
    // transcription service. That failure has its own next step.
    if cloud_failure_reported(session) {
        return None;
    }
    let retry = |source| {
        session
            .audio_source_retries
            .iter()
            .any(|action| action.session_id == id && action.source == source)
    };
    let (en, ru) = match (retry(MeetingAudioSource::Microphone), retry(MeetingAudioSource::SystemAudio)) {
        (false, false) => return None,
        (true, false) => (
            "Check your input device and microphone access in System Settings › Privacy & Security, then try again.",
            "Проверьте устройство ввода и доступ к микрофону в Системных настройках › Конфиденциальность и безопасность. Затем подключите микрофон ещё раз.",
        ),
        (false, true) => (
            "Check the meeting app and system audio access in System Settings › Privacy & Security, then try again.",
            "Проверьте приложение встречи и доступ к системному звуку в Системных настройках › Конфиденциальность и безопасность. Затем подключите звук встречи ещё раз.",
        ),
        (true, true) => (
            "Check microphone and system audio access in System Settings › Privacy & Security, then try again.",
            "Проверьте доступ к микрофону и системному звуку в Системных настройках › Конфиденциальность и безопасность. Затем подключите каждый источник ещё раз.",
        ),
    };
    Some(text(language, en, ru))
}

/// Minutes and seconds, with hours after the first hour: 59:59, 1:00:00.
pub(super) fn meeting_timer(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

pub(super) fn meeting_status(session: &SessionSnapshot, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    match &session.status {
        SessionStatus::Unspecified | SessionStatus::Idle | SessionStatus::Stopped => {
            tr("Idle", "Ожидание")
        }
        SessionStatus::Preparing => tr("Starting audio…", "Подключаем звук…"),
        SessionStatus::Running | SessionStatus::Recovering | SessionStatus::Paused
            if session.cloud_speech_revoked =>
        {
            tr(
                "Cloud audio stopped. You can still ask about what was said.",
                "Отправка звука остановлена. Спрашивать о сказанном можно и дальше.",
            )
        }
        SessionStatus::Running if !session.capture_ready => tr("Waiting for audio", "Ждём звук"),
        SessionStatus::Running if session.transcription_only => {
            tr("Transcription only", "Только расшифровка")
        }
        SessionStatus::Running => tr("Listening", "Слушаю"),
        SessionStatus::Paused => tr("Paused", "Пауза"),
        SessionStatus::Recovering => tr("Reconnecting audio…", "Восстанавливаем звук…"),
        SessionStatus::Stopping => tr("Ending…", "Завершаем…"),
        SessionStatus::Failed => tr("Unable to start", "Не удалось запустить"),

        SessionStatus::Unknown(_) => tr("Status unavailable", "Состояние недоступно"),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_adds_hours_only_after_the_first_hour() {
        assert_eq!(meeting_timer(0), "00:00");
        assert_eq!(meeting_timer(65), "01:05");
        assert_eq!(meeting_timer(3599), "59:59");
        assert_eq!(meeting_timer(3600), "1:00:00");
        assert_eq!(meeting_timer(3600 * 12 + 61), "12:01:01");
    }

    #[test]
    fn meters_light_only_for_arriving_audio() {
        use AudioSourceActivity::*;
        for silent in [Off, Starting, Paused, Unavailable, Waiting, NoAudio] {
            assert_eq!(meter_level(silent), 0);
        }
        assert_eq!([Quiet, Low, Medium, High].map(meter_level), [1, 2, 3, 4]);
    }

    #[test]
    fn a_cloud_failure_is_explained_in_the_panel_language_without_device_advice() {
        use freely_mac_host::protocol::AudioSourceRetry;
        let id = uuid::Uuid::new_v4().to_string();
        let failed = |reason: &str| SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(id.clone()),
            capture_ready: true,
            microphone_activity: AudioSourceActivity::Unavailable,
            system_audio_activity: AudioSourceActivity::High,
            error: Some(format!("Local microphone: {reason}")),
            audio_source_retries: vec![AudioSourceRetry {
                session_id: id.clone(),
                source: MeetingAudioSource::Microphone,
            }],
            ..SessionSnapshot::default()
        };
        for error in freely_stt::CloudSpeechError::ALL {
            let reason = error.to_string();
            let english = source_failure(&reason, MeetingLanguage::English).unwrap();
            let russian = source_failure(&reason, MeetingLanguage::Russian).unwrap();
            assert_eq!(english, reason);
            assert!(russian.contains("облачной расшифровки"), "{russian}");
            // An outage stops both sources, but the session names only the
            // first one. Neither is sent to the privacy settings.
            let mut both = failed(&reason);
            both.audio_source_retries.push(AudioSourceRetry {
                session_id: id.clone(),
                source: MeetingAudioSource::SystemAudio,
            });
            assert!(cloud_failure_reported(&both));
            for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
                assert_eq!(audio_recovery(&failed(&reason), language), None);
                assert_eq!(audio_recovery(&both, language), None);
            }
        }
        // A capture failure keeps the advice about the device and access.
        let device = "The device disconnected.";
        assert_eq!(source_failure(device, MeetingLanguage::Russian), None);
        assert!(!cloud_failure_reported(&failed(device)));
        assert!(audio_recovery(&failed(device), MeetingLanguage::English)
            .is_some_and(|help| help.contains("Privacy & Security")));
    }

    #[test]
    fn a_silent_microphone_gets_guidance_until_it_is_heard() {
        use freely_mac_host::protocol::{TranscriptDetail, TranscriptLine, TranscriptTiming};
        let mut session = SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(uuid::Uuid::new_v4().to_string()),
            capture_ready: true,
            microphone_activity: AudioSourceActivity::NoAudio,
            system_audio_activity: AudioSourceActivity::High,
            ..SessionSnapshot::default()
        };
        let view = crate::view::tests::active_panel(session.clone());
        let summary = sources_summary(&view, MeetingLanguage::English);
        assert!(summary.contains("Speak into the selected microphone"));
        assert!(!summary.contains("Play audio"));
        session.transcript.push(TranscriptLine {
            source: String::new(),
            text: "Hello".into(),
            timing: Some(TranscriptTiming {
                source: MeetingAudioSource::Microphone,
                start_seconds: 1,
                detail: TranscriptDetail::Final,
            }),
            scene: None,
        });
        let view = crate::view::tests::active_panel(session);
        assert!(!sources_summary(&view, MeetingLanguage::Russian).contains("микрофон"));
    }

    #[test]
    fn a_side_that_goes_silent_in_the_middle_of_a_call_is_noticed() {
        use freely_mac_host::protocol::{TranscriptDetail, TranscriptLine, TranscriptTiming};
        use MeetingAudioSource::{Microphone, SystemAudio};
        let line = |source| TranscriptLine {
            source: String::new(),
            text: "Hello".into(),
            timing: Some(TranscriptTiming {
                source,
                start_seconds: 1,
                detail: TranscriptDetail::Final,
            }),
            scene: None,
        };
        let mut session = SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            microphone_activity: AudioSourceActivity::Low,
            system_audio_activity: AudioSourceActivity::Low,
            transcript: vec![line(Microphone), line(SystemAudio)],
            elapsed_seconds: 100,
            ..SessionSnapshot::default()
        };
        let mut view = crate::view::tests::active_panel(session.clone());
        let mut at = |second, activity| {
            session.elapsed_seconds = second;
            session.microphone_activity = activity;
            session.system_audio_activity = activity;
            view.update_session(true, session.clone());
            [Microphone, SystemAudio]
                .map(|source| matches!(source_side(&view, source), SourceSide::Trouble(_)))
        };
        assert_eq!(at(101, AudioSourceActivity::NoAudio), [false, false]);
        assert_eq!(at(110, AudioSourceActivity::NoAudio), [false, false]);
        assert_eq!(at(111, AudioSourceActivity::NoAudio), [true, false]);
        assert_eq!(at(161, AudioSourceActivity::NoAudio), [true, true]);
        // One sound starts the count over.
        assert_eq!(at(162, AudioSourceActivity::Quiet), [false, false]);
        assert_eq!(at(163, AudioSourceActivity::NoAudio), [false, false]);
    }

    #[test]
    fn reconnecting_uses_the_shared_vocabulary() {
        let session = SessionSnapshot {
            status: SessionStatus::Recovering,
            ..SessionSnapshot::default()
        };
        assert_eq!(
            meeting_status(&session, MeetingLanguage::English),
            "Reconnecting audio…"
        );
        assert_eq!(
            meeting_status(&session, MeetingLanguage::Russian),
            "Восстанавливаем звук…"
        );
    }
}
