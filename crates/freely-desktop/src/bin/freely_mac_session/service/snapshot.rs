//! Project coordinator state into the host's size-bounded snapshot. Each
//! watch borrow ends before reading the next slice. Single-meeting state
//! such as power acknowledgements belongs to the meeting loop.

use super::presentation::{self, PresentationSession};
use super::transcript_export;
use freely_app::{AnswerSlice, AppStateSlices, AudioInputLevel, SessionStatusSlice};
use freely_core::{AnswerLifecycle, AudioSource, SessionEpoch, SessionPhase, SourceStatus};
use freely_desktop::audio_actions::SourceAction;
use freely_desktop::scene_trace;
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    AnswerControls, AnswerRetry, AnswerSceneIdentity, AudioSourceActivity, AudioSourceRetry,
    MeetingAudioSource, SessionSnapshot, SessionStatus,
};

pub(super) fn snapshot(
    slices: &AppStateSlices,
    presentation: Option<(&PresentationSession<'_>, SessionEpoch)>,
    allow_audio_retry: bool,
    previously_denied: bool,
) -> SessionSnapshot {
    let mut result = session_status(&slices.session_status.borrow(), allow_audio_retry);
    result.answer_access_denied = previously_denied;
    let trace_scene = scene_trace::enabled();
    project_answer(
        &mut result,
        &slices.answer.borrow(),
        presentation,
        trace_scene,
    );
    {
        let transcript = slices.transcript.borrow();
        result.transcript = transcript_export::panel_excerpt(&transcript, trace_scene);
        result.transcript_segments = transcript.segments.len();
    }
    if !result.transcript.is_empty() {
        result.transcript_export_id = result.active_session_id().map(str::to_owned);
    }
    let audio_seconds: f64 = slices
        .source_metrics
        .borrow()
        .metrics
        .values()
        .map(|metrics| metrics.analysis_seconds)
        .sum();
    result.audio_seconds = (audio_seconds * 10.0).floor() / 10.0;
    result
}

/// The host keeps the session present until the native process exits. The
/// panel can still display its last content while the command loop is gone.
/// Withdraw every action that would need another reply from this loop.
pub(super) fn stopping(mut snapshot: SessionSnapshot) -> SessionSnapshot {
    snapshot.status = SessionStatus::Stopping;
    snapshot.screen_context = None;
    snapshot.presentation = None;
    snapshot.transcript_export_id = None;
    snapshot.summary_export = None;
    snapshot.diagnostics_session_id = None;
    snapshot.answer_controls = AnswerControls::default();
    snapshot.cloud_speech_active = false;
    snapshot.audio_source_retries.clear();
    snapshot
}

fn session_status(session: &SessionStatusSlice, allow_audio_retry: bool) -> SessionSnapshot {
    let status = match session.phase {
        SessionPhase::Idle => SessionStatus::Stopped,
        SessionPhase::Preparing => SessionStatus::Preparing,
        SessionPhase::Running => SessionStatus::Running,
        SessionPhase::Paused => SessionStatus::Paused,
        SessionPhase::Recovering => SessionStatus::Recovering,
        SessionPhase::Stopping => SessionStatus::Stopping,
    };
    SessionSnapshot {
        status,
        error: session
            .error
            .as_deref()
            .map(|error| limited(error, 2048).into()),
        refusal_revision: session.refusal_revision,
        elapsed_seconds: session.elapsed_seconds as u64,
        diagnostics_session_id: session
            .session_id
            .filter(|_| {
                DESKTOP_RELEASE
                    && !matches!(session.phase, SessionPhase::Idle | SessionPhase::Stopping)
            })
            .map(|id| id.to_string()),
        capture_ready: session.capture_started,
        system_paused: session.system_paused,
        microphone_activity: audio_activity(session, AudioSource::LocalUser),
        system_audio_activity: audio_activity(session, AudioSource::SystemAudio),
        audio_source_retries: audio_source_retries(session, allow_audio_retry),
        ..SessionSnapshot::default()
    }
}

fn project_answer(
    snapshot: &mut SessionSnapshot,
    slice: &AnswerSlice,
    presentation: Option<(&PresentationSession<'_>, SessionEpoch)>,
    trace_scene: bool,
) {
    if let Some(access) = freely_desktop::answer_check::meeting_access(slice) {
        snapshot.answer_access_denied = access == freely_desktop::answer_check::Access::Denied;
    }
    let displayed = slice.presentation.displayed();
    if let Some(answer) = displayed {
        snapshot.answer = panel_answer(&answer.text);
        if snapshot.error.is_none() {
            snapshot.error = answer
                .error
                .as_ref()
                .map(|error| limited(&error.user_action, 2048).into());
        }
        if trace_scene {
            snapshot.answer_scene = Some(AnswerSceneIdentity {
                generation_id: answer.id().raw_value().to_string(),
                completed: answer.lifecycle == AnswerLifecycle::Completed,
            });
        }
    }
    snapshot.generation_status = limited(&slice.diagnostics.status, 2048).into();
    snapshot.answer_controls = AnswerControls {
        displayed: displayed.map(|answer| *answer.id().raw_value().as_bytes()),
        frozen: slice.presentation.is_pinned(),
        new_answer_available: slice.controls.new_answer_available,
        can_detail: slice.can_detail(),
        automatic: slice.controls.automatic,
        stop: slice
            .controls
            .stop
            .map(|generation| *generation.raw_value().as_bytes()),
        retry: slice.controls.retry.map(|retry| match retry {
            freely_app::AnswerRetry::Text(generation) => {
                AnswerRetry::Text(*generation.raw_value().as_bytes())
            }
            freely_app::AnswerRetry::Screen(generation) => {
                AnswerRetry::Screen(*generation.raw_value().as_bytes())
            }
        }),
    };

    if let Some(id) = snapshot.active_session_id() {
        snapshot.presentation = presentation.map(|(output, epoch)| {
            output.status(id.into(), presentation::eligible_answer(slice, epoch))
        });
    }
}

fn audio_activity(session: &SessionStatusSlice, source: AudioSource) -> AudioSourceActivity {
    match session.sources.get(&source) {
        Some(SourceStatus::Preparing) => AudioSourceActivity::Starting,
        Some(SourceStatus::Paused) => AudioSourceActivity::Paused,
        Some(SourceStatus::Failed(_)) => AudioSourceActivity::Unavailable,
        Some(SourceStatus::Running) => match session.input_levels.get(&source) {
            Some(AudioInputLevel::NoAudio) => AudioSourceActivity::NoAudio,
            Some(AudioInputLevel::Quiet) => AudioSourceActivity::Quiet,
            Some(AudioInputLevel::Low) => AudioSourceActivity::Low,
            Some(AudioInputLevel::Medium) => AudioSourceActivity::Medium,
            Some(AudioInputLevel::High) => AudioSourceActivity::High,
            None | Some(AudioInputLevel::Waiting) => AudioSourceActivity::Waiting,
        },
        None | Some(SourceStatus::Stopped) => AudioSourceActivity::Off,
    }
}

pub(super) fn audio_source_retries(
    session: &SessionStatusSlice,
    allowed: bool,
) -> Vec<AudioSourceRetry> {
    let Some(session_id) = session.session_id.filter(|_| allowed) else {
        return Vec::new();
    };
    AudioSource::ALL
        .into_iter()
        .filter(|&source| SourceAction::available(session, source) == Some(SourceAction::Retry))
        .map(|source| AudioSourceRetry {
            session_id: session_id.to_string(),
            source: match source {
                AudioSource::LocalUser => MeetingAudioSource::Microphone,
                AudioSource::SystemAudio => MeetingAudioSource::SystemAudio,
            },
        })
        .collect()
}

pub(super) fn limited(text: &str, maximum_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(maximum_bytes)]
}

fn panel_answer(text: &str) -> String {
    // Keep the original worst-case JSON budget, while letting Copy include
    // complete answers up to the coordinator's 128 KiB limit. Only control
    // bytes can cost more than two bytes per input byte when escaped.
    let guaranteed = presentation::PUBLISHED_ANSWER_BYTES;
    if text.len() <= guaranteed {
        return text.to_owned();
    }
    let mut remaining = 6 * guaranteed;
    for (offset, byte) in text.bytes().enumerate() {
        let bytes = match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
            0..=31 => 6,
            _ => 1,
        };
        if remaining < bytes {
            return format!("{}…", limited(text, offset.saturating_sub(3)));
        }
        remaining -= bytes;
    }
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AppError, AppErrorCategory, AppErrorDomain, SessionId};

    #[test]
    fn answer_access_survives_hide_and_clearing_until_a_completed_retry() {
        use freely_core::{GenerationIdentity, QuestionState};
        let slices = AppStateSlices::new();
        let access = |previously_denied| {
            snapshot(&slices, None, false, previously_denied).answer_access_denied
        };
        assert!(!access(false));
        slices.answer.send_modify(|slice| {
            let question = QuestionState::manual("fixture");
            let identity = GenerationIdentity::new(SessionEpoch(4), question.id, question.revision);
            slice.presentation.begin(identity, question);
            slice.presentation.finish(
                identity,
                AnswerLifecycle::Failed,
                None,
                Some(AppError::new(
                    AppErrorDomain::Credentials,
                    AppErrorCategory::PermissionDenied,
                    "Reconnect in Settings",
                    "answer_access_denied",
                )),
            );
        });
        assert!(access(false));
        slices
            .answer
            .send_modify(|slice| *slice = AnswerSlice::default());
        assert!(access(true));
        slices.answer.send_modify(|slice| {
            let question = QuestionState::manual("retry");
            let identity = GenerationIdentity::new(SessionEpoch(4), question.id, question.revision);
            slice.presentation.begin(identity, question);
            slice.presentation.append("recovered", identity);
            slice
                .presentation
                .finish(identity, AnswerLifecycle::Completed, None, None);
        });
        assert!(!access(true));
    }

    #[test]
    fn exports_belong_to_the_current_active_meeting_even_with_only_a_gap() {
        use freely_core::{AudioDiscontinuity, DiscontinuityCause, SourceEpoch};

        let slices = AppStateSlices::new();
        let id = SessionId::new().raw_value();
        slices.session_status.send_modify(|status| {
            status.session_id = Some(id);
            status.phase = SessionPhase::Running;
        });
        assert!(snapshot(&slices, None, false, false)
            .transcript_export_id
            .is_none());
        slices.transcript.send_modify(|transcript| {
            transcript.gaps.push(AudioDiscontinuity {
                source: AudioSource::SystemAudio,
                stream_epoch: SourceEpoch::new(1),
                start_time: 1.0,
                end_time: 2.0,
                cause: DiscontinuityCause::Overflow,
                lost_duration: None,
            });
        });
        for (phase, diagnostics, export) in [
            (SessionPhase::Preparing, true, false),
            (SessionPhase::Running, true, true),
            (SessionPhase::Recovering, true, true),
            (SessionPhase::Paused, true, true),
            (SessionPhase::Stopping, false, false),
            (SessionPhase::Idle, false, false),
        ] {
            slices
                .session_status
                .send_modify(|status| status.phase = phase);
            let current = snapshot(&slices, None, false, false);
            assert_eq!(current.transcript_segments, 0);
            assert_eq!(current.transcript.len(), 1);
            assert_eq!(
                current.diagnostics_session_id,
                (DESKTOP_RELEASE && diagnostics).then(|| id.to_string())
            );
            assert_eq!(
                current.transcript_export_id,
                (DESKTOP_RELEASE && export).then(|| id.to_string())
            );
        }
    }

    #[test]
    fn refusals_reach_the_panel_with_their_count() {
        let slices = AppStateSlices::new();
        let refused = "There is not enough finalized conversation for this action yet.";
        slices.session_status.send_modify(|status| {
            status.phase = SessionPhase::Running;
            status.error = Some(refused.into());
            status.refusal_revision = 2;
        });
        let first = snapshot(&slices, None, false, false);
        slices
            .session_status
            .send_modify(|status| status.refusal_revision = 3);
        let repeated = snapshot(&slices, None, false, false);
        assert_eq!(first.error, repeated.error);
        assert_eq!((first.refusal_revision, repeated.refusal_revision), (2, 3));
    }

    #[test]
    fn panel_keeps_long_answers_for_copy_without_growing_the_ipc_budget() {
        let normal = "Ответ\n\"quoted\" \\ ".repeat(6_000);
        assert!(normal.len() > presentation::PUBLISHED_ANSWER_BYTES);
        assert_eq!(panel_answer(&normal), normal);
        let escaped = "\u{01}".repeat(128 * 1024);
        let excerpt = panel_answer(&escaped);
        assert!(excerpt.ends_with('…'));
        assert!(
            serde_json::to_vec(&excerpt).unwrap().len()
                <= 6 * presentation::PUBLISHED_ANSWER_BYTES + 2
        );
    }

    #[test]
    fn retry_scope_offers_only_the_failed_source_in_the_current_meeting() {
        let session_id = SessionId::new().raw_value();
        let failed = SourceStatus::Failed(AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            "Selected microphone disconnected",
            "source_unavailable",
        ));
        let mut status = SessionStatusSlice {
            session_id: Some(session_id),
            phase: SessionPhase::Running,
            sources: [
                (AudioSource::LocalUser, failed.clone()),
                (AudioSource::SystemAudio, SourceStatus::Running),
            ]
            .into_iter()
            .collect(),
            ..SessionStatusSlice::default()
        };
        let microphone = AudioSourceRetry {
            session_id: session_id.to_string(),
            source: MeetingAudioSource::Microphone,
        };
        assert_eq!(
            audio_source_retries(&status, true),
            std::slice::from_ref(&microphone)
        );
        assert!(audio_source_retries(&status, false).is_empty());
        status.cloud_speech_revoked = true;
        assert!(audio_source_retries(&status, true).is_empty());
        status.cloud_speech_revoked = false;
        status.system_paused = true;
        assert!(audio_source_retries(&status, true).is_empty());
        status.system_paused = false;
        status.phase = SessionPhase::Paused;
        assert!(audio_source_retries(&status, true).is_empty());

        status.phase = SessionPhase::Recovering;
        status.session_id = Some(SessionId::new().raw_value());
        assert!(!audio_source_retries(&status, true).contains(&microphone));
        status
            .sources
            .insert(AudioSource::LocalUser, SourceStatus::Paused);
        status.sources.insert(AudioSource::SystemAudio, failed);
        assert_eq!(
            audio_source_retries(&status, true),
            [AudioSourceRetry {
                session_id: status.session_id.unwrap().to_string(),
                source: MeetingAudioSource::SystemAudio,
            }]
        );
    }
}
