//! Audio and timing labels are shared by both meeting layouts.
use super::PanelView;
use crate::appearance::colors;
use crate::native::meeting_accessibility::{
    Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::text;
use freely_desktop::audio_actions::SourceAction;
use freely_mac_host::protocol::{
    AudioSourceActivity, MeetingAudioAction, MeetingAudioSource, MeetingLanguage, SessionSnapshot,
    SessionStatus,
};
use gpui::rgb;
use gpui::{div, prelude::*, Context, Div};

pub(super) fn has_system_signal(session: &SessionSnapshot) -> bool {
    matches!(
        session.system_audio_activity,
        AudioSourceActivity::Low | AudioSourceActivity::Medium | AudioSourceActivity::High
    ) || session.transcript.iter().any(|line| {
        line.timing.is_some_and(|timing| {
            timing.source == MeetingAudioSource::SystemAudio
                && !matches!(
                    timing.detail,
                    freely_mac_host::protocol::TranscriptDetail::Gap { .. }
                )
        })
    })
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
        AudioSourceActivity::Waiting => tr("Waiting for audio…", "Ожидание звука…"),
        AudioSourceActivity::NoAudio => tr("No audio arriving", "Звук не поступает"),
        AudioSourceActivity::Quiet => tr("Quiet", "Тихо"),
        AudioSourceActivity::Low => tr("Low level", "Низкий уровень"),
        AudioSourceActivity::Medium => tr("Medium level", "Средний уровень"),
        AudioSourceActivity::High => tr("High level", "Высокий уровень"),
    }
}

pub(super) fn audio_sources(
    view: &PanelView,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let session = &view.session;
    let tr = |english, russian| text(language, english, russian);
    let recovery = audio_recovery(session, language).or_else(|| view.waiting_for_call().then(|| tr(
        "No meeting audio yet. If you can hear the call, check Freely’s system audio access in System Settings › Privacy & Security. Then pause and resume meeting audio.",
        "Звука встречи пока нет. Если вы слышите собеседников, проверьте доступ Freely к системному звуку в Системных настройках › Конфиденциальность и безопасность. Затем поставьте звук встречи на паузу и возобновите его.",
    )));
    let needs_input = |activity| {
        matches!(
            activity,
            AudioSourceActivity::NoAudio | AudioSourceActivity::Quiet
        )
    };
    let source_row = |id: &'static str, source, name: &'static str, activity| {
        let toggle = session
            .source_action(source)
            .and_then(|action| view.meeting_audio_control(action));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(format!("{name} · {}", audio_activity(activity, language)))
            .when_some(toggle, |row, control| {
                let (id, action) = match control.action {
                    MeetingAudioAction::PauseSource(MeetingAudioSource::Microphone) => {
                        ("pause-microphone", SourceAction::Pause)
                    }
                    MeetingAudioAction::ResumeSource(MeetingAudioSource::Microphone) => {
                        ("resume-microphone", SourceAction::Resume)
                    }
                    MeetingAudioAction::PauseSource(MeetingAudioSource::SystemAudio) => {
                        ("pause-system-audio", SourceAction::Pause)
                    }
                    MeetingAudioAction::ResumeSource(MeetingAudioSource::SystemAudio) => {
                        ("resume-system-audio", SourceAction::Resume)
                    }
                    _ => return row,
                };
                let (en, ru) = action.name(source);
                let label = tr(en, ru);
                row.child(view.meeting_panel_control(
                    id,
                    label,
                    MeetingPanelControl::Audio(control),
                    accessibility,
                    cx,
                ))
            })
            .when_some(view.meeting_audio_retry_control(source), |row, retry| {
                let (en, ru) = SourceAction::Retry.name(source);
                let retry_label = tr(en, ru);
                row.child(view.meeting_panel_control(
                    id,
                    retry_label,
                    MeetingPanelControl::RetryAudio(retry),
                    accessibility,
                    cx,
                ))
            })
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .text_sm()
        .text_color(rgb(colors().muted))
        .relative()
        .when_some(accessibility, |row, frame| {
            let mut sources = format!(
                "{} · {}. {} · {}",
                tr("Microphone", "Микрофон"),
                audio_activity(session.microphone_activity, language),
                tr("Meeting audio", "Звук встречи"),
                audio_activity(session.system_audio_activity, language),
            );
            if let Some(help) = recovery {
                sources.push('\n');
                sources.push_str(help);
            }
            row.child(frame.marker(
                Target::MeetingSources,
                tr("Audio sources", "Источники звука").into(),
                Some(sources),
            ))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .child(source_row(
                    "retry-microphone",
                    MeetingAudioSource::Microphone,
                    tr("Mic", "Микрофон"),
                    session.microphone_activity,
                ))
                .child(source_row(
                    "retry-meeting-audio",
                    MeetingAudioSource::SystemAudio,
                    tr("Meeting audio", "Звук встречи"),
                    session.system_audio_activity,
                )),
        )
        .when_some(recovery, |sources, help| {
            sources.child(div().text_color(rgb(colors().foreground)).child(help))
        })
        .when(
            needs_input(session.microphone_activity)
                && !session.transcript.iter().any(|line| {
                    line.timing.is_some_and(|timing| {
                        timing.source == MeetingAudioSource::Microphone
                            && !matches!(
                                timing.detail,
                                freely_mac_host::protocol::TranscriptDetail::Gap { .. }
                            )
                    })
                }),
            |sources| {
                sources.child(tr(
                    "Speak into the selected microphone and check its input level.",
                    "Скажите что-нибудь в выбранный микрофон и проверьте уровень входа.",
                ))
            },
        )
        .when(
            session.system_audio_activity == AudioSourceActivity::NoAudio && recovery.is_none(),
            |sources| {
                sources.child(tr(
                    "Play audio in the selected source and check its volume.",
                    "Запустите звук в выбранном источнике и проверьте громкость.",
                ))
            },
        )
}

/// A source may have disconnected or been denied permission. Offer a path
/// back only while this meeting actually permits a retry.
pub(super) fn audio_recovery(
    session: &SessionSnapshot,
    language: MeetingLanguage,
) -> Option<&'static str> {
    let id = session.active_session_id()?;
    let retry = |source| {
        session
            .audio_source_retries
            .iter()
            .any(|action| action.session_id == id && action.source == source)
    };
    let (en, ru) = match (retry(MeetingAudioSource::Microphone), retry(MeetingAudioSource::SystemAudio)) {
        (false, false) => return None,
        (true, false) => (
            "Check your input device and microphone access in System Settings › Privacy & Security, then retry the microphone.",
            "Проверьте устройство ввода и доступ к микрофону в Системных настройках › Конфиденциальность и безопасность. Затем подключите микрофон ещё раз.",
        ),
        (false, true) => (
            "Check the meeting app and system audio access in System Settings › Privacy & Security, then retry meeting audio.",
            "Проверьте приложение встречи и доступ к системному звуку в Системных настройках › Конфиденциальность и безопасность. Затем подключите звук встречи ещё раз.",
        ),
        (true, true) => (
            "Check microphone and system audio access in System Settings › Privacy & Security, then retry each source.",
            "Проверьте доступ к микрофону и системному звуку в Системных настройках › Конфиденциальность и безопасность. Затем подключите каждый источник ещё раз.",
        ),
    };
    Some(text(language, en, ru))
}

pub(super) fn meeting_timer(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

pub(super) fn meeting_status(session: &SessionSnapshot, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    match &session.status {
        SessionStatus::Unspecified | SessionStatus::Idle | SessionStatus::Stopped => {
            tr("Idle", "Ожидание")
        }
        SessionStatus::Preparing => tr("Preparing…", "Подготовка…"),
        SessionStatus::Running | SessionStatus::Recovering | SessionStatus::Paused
            if session.cloud_speech_revoked =>
        {
            tr(
                "Cloud audio permission withdrawn. Start a new meeting to resume.",
                "Разрешение на отправку аудио отозвано. Чтобы продолжить, начните новую встречу.",
            )
        }
        SessionStatus::Running if !session.capture_ready => {
            tr("Waiting for audio…", "Ожидание звука…")
        }
        SessionStatus::Running if session.transcription_only => {
            tr("Transcription only", "Только расшифровка")
        }
        SessionStatus::Running => tr("Listening", "Слушаю"),
        SessionStatus::Paused => tr("Paused", "Пауза"),
        SessionStatus::Recovering => tr("Recovering…", "Восстановление…"),
        SessionStatus::Stopping => tr("Ending…", "Завершение…"),
        SessionStatus::Failed => tr("Unable to start", "Не удалось запустить"),

        SessionStatus::Unknown(_) => tr("Status unavailable", "Состояние недоступно"),
    }
    .to_string()
}
