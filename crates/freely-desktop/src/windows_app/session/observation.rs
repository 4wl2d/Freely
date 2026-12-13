use super::automatic_wire::AutomaticDemand;
use super::diagnostics::Recording;
use super::grok::GrokStartFailure;
use freely_app::{
    AnswerControls, AnswerRetry, AnswerSlice, AppStateSlices, AudioInputLevel, SessionStatusSlice,
    TranscriptSlice,
};
use freely_core::{
    AnswerLifecycle, AppError, AppErrorCategory, AppErrorDomain, AudioDiscontinuity, AudioSource,
    GenerationId, GenerationIdentity, MeetingPeriod, QuestionId, QuestionState, QuestionTrigger,
    SessionEpoch, SessionPhase, SourceStatus, TokenUsage, TranscriptFinality, TranscriptLimits,
    TranscriptSegment, VisualSnapshotId,
};
use freely_stt::CloudSpeechError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const MAX_STATUS_TEXT_BYTES: usize = 4_096;
const MAX_ANSWER_TEXT_BYTES: usize = 128 * 1_024;

// A private feed for one authenticated session. Never include these messages in diagnostics.
#[derive(Serialize, Deserialize)]
pub(super) enum Observation {
    Prepared,
    PreparationFailed(PreparationFailure),
    Status(StatusObservation),
    Transcript(TranscriptObservation),
    Answer(AnswerObservation),
    VisualQuestion {
        id: VisualSnapshotId,
        accepted: bool,
    },
    AutomaticApproved {
        grant: VisualSnapshotId,
        accepted: bool,
    },
    AutomaticCaptureRequested(AutomaticDemand),
    Diagnostics {
        request_id: Uuid,
        recording: Box<Recording>,
    },
    Ended {
        status: StatusObservation,
        diagnostics: Option<Box<Recording>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub(super) enum PreparationFailure {
    #[error("Could not confirm the saved meeting settings. Review them and start again.")]
    SettingsChanged,
    #[error("{0}")]
    CloudSpeech(CloudSpeechError),
    #[error("Could not open the saved answer connection. Verify it and start again.")]
    AnswerConnection,
    #[error("{0}")]
    GrokBuild(#[from] GrokStartFailure),
}

#[derive(Serialize, Deserialize)]
pub(super) struct StatusObservation {
    session_id: Option<Uuid>,
    phase: SessionPhase,
    capture_started: bool,
    cloud_speech_revoked: bool,
    system_paused: bool,
    interruption_revision: u64,
    preparation_stage: Option<String>,
    sources: HashMap<AudioSource, WireSource>,
    input_levels: HashMap<AudioSource, WireLevel>,
    error: Option<String>,
    elapsed_seconds: f64,
    teardown_seconds: Option<f64>,
}

#[derive(Serialize, Deserialize)]
struct WireSource(#[serde(with = "WireSourceStatus")] SourceStatus);

#[derive(Serialize, Deserialize)]
#[serde(remote = "SourceStatus")]
enum WireSourceStatus {
    Stopped,
    Preparing,
    Running,
    Paused,
    Failed(#[serde(with = "WireAppError")] AppError),
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AppError")]
struct WireAppError {
    domain: AppErrorDomain,
    category: AppErrorCategory,
    recoverable: bool,
    user_action: String,
    diagnostic_code: String,
}

#[derive(Serialize, Deserialize)]
struct WireLevel(#[serde(with = "WireAudioLevel")] AudioInputLevel);

#[derive(Serialize, Deserialize)]
#[serde(remote = "AudioInputLevel")]
enum WireAudioLevel {
    Waiting,
    NoAudio,
    Quiet,
    Low,
    Medium,
    High,
}

impl From<&SessionStatusSlice> for StatusObservation {
    fn from(status: &SessionStatusSlice) -> Self {
        Self {
            session_id: status.session_id,
            phase: status.phase,
            capture_started: status.capture_started,
            cloud_speech_revoked: status.cloud_speech_revoked,
            system_paused: status.system_paused,
            interruption_revision: status.interruption_revision,
            preparation_stage: status.preparation_stage.clone(),
            sources: status
                .sources
                .iter()
                .map(|(&source, value)| (source, WireSource(value.clone())))
                .collect(),
            input_levels: status
                .input_levels
                .iter()
                .map(|(&source, &value)| (source, WireLevel(value)))
                .collect(),
            error: status.error.clone(),
            elapsed_seconds: status.elapsed_seconds,
            teardown_seconds: status.teardown_seconds,
        }
    }
}

impl StatusObservation {
    pub(super) fn session_id(&self) -> Option<Uuid> {
        self.session_id
    }

    pub(super) fn cloud_speech_revoked(&self) -> bool {
        self.cloud_speech_revoked
    }

    pub(super) fn is_ended(&self) -> bool {
        self.phase == SessionPhase::Idle
            && self.session_id.is_none()
            && self.teardown_seconds.is_some_and(valid_duration)
    }

    pub(super) fn apply(self, slices: &AppStateSlices) -> io::Result<()> {
        if !valid_duration(self.elapsed_seconds)
            || !self.teardown_seconds.is_none_or(valid_duration)
            || [&self.preparation_stage, &self.error]
                .into_iter()
                .flatten()
                .any(|text| text.len() > MAX_STATUS_TEXT_BYTES)
            || self.sources.values().any(|source| {
                matches!(
                    &source.0,
                    SourceStatus::Failed(error)
                        if error.user_action.len() > MAX_STATUS_TEXT_BYTES
                            || error.diagnostic_code.len() > MAX_STATUS_TEXT_BYTES
                )
            })
        {
            return Err(invalid_observation());
        }
        slices.session_status.send_replace(SessionStatusSlice {
            session_id: self.session_id,
            phase: self.phase,
            capture_started: self.capture_started,
            cloud_speech_revoked: self.cloud_speech_revoked,
            system_paused: self.system_paused,
            interruption_revision: self.interruption_revision,
            preparation_stage: self.preparation_stage,
            sources: self
                .sources
                .into_iter()
                .map(|(source, value)| (source, value.0))
                .collect(),
            input_levels: self
                .input_levels
                .into_iter()
                .map(|(source, value)| (source, value.0))
                .collect(),
            error: self.error,
            elapsed_seconds: self.elapsed_seconds,
            teardown_seconds: self.teardown_seconds,
        });
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct TranscriptObservation {
    #[serde(
        serialize_with = "serialize_segments",
        deserialize_with = "deserialize_segments"
    )]
    segments: Arc<Vec<TranscriptSegment>>,
    context_limited: bool,
    gaps: Vec<AudioDiscontinuity>,
}

impl From<&TranscriptSlice> for TranscriptObservation {
    fn from(transcript: &TranscriptSlice) -> Self {
        Self {
            segments: Arc::clone(&transcript.segments),
            context_limited: transcript.context_limited,
            gaps: transcript.gaps.clone(),
        }
    }
}

impl TranscriptObservation {
    pub(super) fn apply(self, slices: &AppStateSlices) -> io::Result<()> {
        let limits = TranscriptLimits::default();
        if self.segments.len() > limits.maximum_segments || self.gaps.len() > limits.maximum_gaps {
            return Err(invalid_observation());
        }
        let mut seen = HashSet::with_capacity(self.segments.len());
        let mut text_bytes = 0_usize;
        for segment in self.segments.iter() {
            text_bytes = text_bytes.saturating_add(segment.text.len());
            if text_bytes > limits.maximum_text_bytes
                || !valid_interval(segment.start_time, segment.end_time)
                || !segment
                    .confidence
                    .is_none_or(|confidence| (0.0..=1.0).contains(&confidence))
                || !seen.insert(segment.id)
            {
                return Err(invalid_observation());
            }
        }
        if self.gaps.iter().any(|gap| {
            !valid_interval(gap.start_time, gap.end_time)
                || !gap.lost_duration.is_none_or(|duration| {
                    valid_duration(duration) && duration <= gap.end_time - gap.start_time + 0.001
                })
        }) {
            return Err(invalid_observation());
        }
        slices.transcript.send_replace(TranscriptSlice {
            segments: self.segments,
            context_limited: self.context_limited,
            gaps: self.gaps,
            ..TranscriptSlice::default()
        });
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct AnswerObservation {
    displayed: Option<DisplayedAnswer>,
    #[serde(default)]
    frozen: bool,
    #[serde(default)]
    new_answer_available: bool,
    #[serde(default)]
    replacement_stop: Option<StopIdentity>,
    #[serde(default)]
    can_detail: bool,
    stop: Option<GenerationId>,
    retry: Option<AnswerRetryObservation>,
    summary_period: Option<(Duration, Duration)>,
}

#[derive(Serialize, Deserialize)]
struct StopIdentity(#[serde(with = "WireGenerationIdentity")] GenerationIdentity);

#[derive(Serialize, Deserialize)]
struct AnswerRetryObservation(#[serde(with = "WireAnswerRetry")] AnswerRetry);

#[derive(Serialize, Deserialize)]
#[serde(remote = "AnswerRetry", rename_all = "snake_case")]
enum WireAnswerRetry {
    Text(GenerationId),
    Screen(GenerationId),
}

#[derive(Serialize, Deserialize)]
struct DisplayedAnswer {
    #[serde(with = "WireGenerationIdentity")]
    identity: GenerationIdentity,
    lifecycle: AnswerLifecycle,
    text: String,
    error: Option<AnswerError>,
    usage: Option<TokenUsage>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "GenerationIdentity")]
struct WireGenerationIdentity {
    session_epoch: SessionEpoch,
    generation_id: GenerationId,
    question_id: QuestionId,
    question_revision: u64,
}

#[derive(Serialize, Deserialize)]
struct AnswerError(#[serde(with = "WireAppError")] AppError);

impl From<&AnswerSlice> for AnswerObservation {
    fn from(slice: &AnswerSlice) -> Self {
        let displayed = slice
            .presentation
            .displayed()
            .map(|answer| DisplayedAnswer {
                identity: answer.identity,
                lifecycle: answer.lifecycle,
                text: answer.text.clone(),
                error: answer.error.clone().map(AnswerError),
                usage: answer.usage,
            });
        Self {
            displayed,
            frozen: slice.presentation.is_pinned(),
            new_answer_available: slice.controls.new_answer_available,
            // Stop may target a different generation behind a frozen answer.
            // The panel needs its identity for review revocation, never its text.
            replacement_stop: slice
                .presentation
                .latest_replacement()
                .filter(|next| {
                    slice.controls.stop == Some(next.id())
                        && slice
                            .presentation
                            .displayed()
                            .is_some_and(|old| old.id() != next.id())
                })
                .map(|next| StopIdentity(next.identity)),
            can_detail: slice.can_detail(),
            stop: slice.controls.stop,
            retry: slice
                .controls
                .retry
                .filter(|_| !slice.presentation.is_pinned())
                .map(AnswerRetryObservation),
            summary_period: slice.completed_summary().map(|(period, _)| period.bounds()),
        }
    }
}

impl AnswerObservation {
    pub(super) fn apply(self, slices: &AppStateSlices) -> io::Result<()> {
        let retry = self.retry.map(|retry| retry.0);
        if self.new_answer_available && !self.frozen {
            return Err(invalid_observation());
        }
        if let Some(StopIdentity(replacement)) = &self.replacement_stop {
            if !self.frozen
                || self.stop != Some(replacement.generation_id)
                || self.displayed.as_ref().is_none_or(|old| {
                    old.identity.generation_id == replacement.generation_id
                        || old.identity.session_epoch != replacement.session_epoch
                })
            {
                return Err(invalid_observation());
            }
        } else if self.stop.is_some_and(|id| {
            !self.displayed.as_ref().is_some_and(|answer| {
                answer.identity.generation_id == id
                    && matches!(
                        answer.lifecycle,
                        AnswerLifecycle::Waiting | AnswerLifecycle::Streaming
                    )
            })
        }) {
            return Err(invalid_observation());
        }
        if retry.is_some_and(|retry| {
            let generation = match retry {
                AnswerRetry::Text(id) | AnswerRetry::Screen(id) => id,
            };
            self.frozen
                || !self.displayed.as_ref().is_some_and(|answer| {
                    answer.identity.generation_id == generation
                        && matches!(
                            answer.lifecycle,
                            AnswerLifecycle::Interrupted
                                | AnswerLifecycle::Failed
                                | AnswerLifecycle::Cancelled
                        )
                })
        }) {
            return Err(invalid_observation());
        }

        let mut slice = AnswerSlice::default();
        if let Some(answer) = self.displayed {
            if answer.text.len() > MAX_ANSWER_TEXT_BYTES
                || answer.error.as_ref().is_some_and(|error| {
                    error.0.user_action.len() > MAX_STATUS_TEXT_BYTES
                        || error.0.diagnostic_code.len() > MAX_STATUS_TEXT_BYTES
                })
            {
                return Err(invalid_observation());
            }
            let identity = answer.identity;
            // The panel needs the displayed identity, without the service's question context.
            slice
                .presentation
                .begin(identity, redacted_question(identity));
            if !slice.presentation.append(&answer.text, identity) {
                return Err(invalid_observation());
            }
            match answer.lifecycle {
                AnswerLifecycle::Waiting if !answer.text.is_empty() => {
                    return Err(invalid_observation());
                }
                AnswerLifecycle::Streaming if answer.text.is_empty() => {
                    return Err(invalid_observation());
                }
                AnswerLifecycle::Waiting | AnswerLifecycle::Streaming => {
                    if answer.error.is_some() || answer.usage.is_some() {
                        return Err(invalid_observation());
                    }
                }
                terminal => {
                    if !slice.presentation.finish(
                        identity,
                        terminal,
                        answer.usage,
                        answer.error.map(|error| error.0),
                    ) {
                        return Err(invalid_observation());
                    }
                }
            }
        }
        if let Some((start, end)) = self.summary_period {
            let lookback = end.checked_sub(start).ok_or_else(invalid_observation)?;
            slice = slice
                .with_completed_summary_period(MeetingPeriod::trailing(end, lookback))
                .ok_or_else(invalid_observation)?;
        }
        if self.frozen {
            if slice.presentation.displayed().is_none() {
                return Err(invalid_observation());
            }
            slice.presentation.pin();
            if let Some(StopIdentity(identity)) = self.replacement_stop {
                slice
                    .presentation
                    .begin(identity, redacted_question(identity));
            }
        }
        slice.controls = AnswerControls {
            stop: self.stop,
            retry,
            can_detail: self.can_detail,
            new_answer_available: self.new_answer_available,
        };
        if self.can_detail && (!slice.can_detail() || self.summary_period.is_some()) {
            return Err(invalid_observation());
        }
        slices.answer.send_replace(slice);
        Ok(())
    }
}

fn redacted_question(identity: GenerationIdentity) -> QuestionState {
    QuestionState {
        id: identity.question_id,
        revision: identity.question_revision,
        supporting_turn_ids: Vec::new(),
        text: String::new(),
        trigger_reason: QuestionTrigger::Manual,
        related_prior_question: None,
        antecedent: None,
        source: None,
    }
}

pub(super) fn mark_disconnected(slices: &AppStateSlices) {
    let error = AppError::new(
        AppErrorDomain::Session,
        AppErrorCategory::Interrupted,
        "The session process stopped. End this meeting before starting again.",
        "session_child_disconnected",
    );
    slices.transcript.send_if_modified(|transcript| {
        if transcript
            .segments
            .iter()
            .all(|segment| segment.finality == TranscriptFinality::Final)
        {
            return false;
        }
        Arc::make_mut(&mut transcript.segments)
            .retain(|segment| segment.finality == TranscriptFinality::Final);
        true
    });
    slices.answer.send_modify(|answer| {
        answer.controls = AnswerControls::default();
        answer.presentation.invalidate();
    });
    slices.session_status.send_modify(|status| {
        status.phase = SessionPhase::Idle;
        status.preparation_stage = None;
        status.input_levels.clear();
        status.teardown_seconds = None;
        for source in status.sources.values_mut() {
            if matches!(
                source,
                SourceStatus::Preparing | SourceStatus::Running | SourceStatus::Paused
            ) {
                *source = SourceStatus::Failed(error.clone());
            }
        }
        status.error = Some(error.user_action);
    });
}

fn serialize_segments<S: Serializer>(
    segments: &[TranscriptSegment],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    segments.serialize(serializer)
}

fn deserialize_segments<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Arc<Vec<TranscriptSegment>>, D::Error> {
    Vec::deserialize(deserializer).map(Arc::new)
}

fn valid_duration(seconds: f64) -> bool {
    seconds.is_finite() && seconds >= 0.0
}

fn valid_interval(start: f64, end: f64) -> bool {
    valid_duration(start) && end.is_finite() && end >= start
}

fn invalid_observation() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid Freely session observation",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{SegmentId, SourceEpoch};

    fn segment(finality: TranscriptFinality) -> TranscriptSegment {
        TranscriptSegment {
            id: SegmentId::new(),
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(1),
            sequence: 0,
            start_time: 0.0,
            end_time: 1.0,
            text: "Synthetic utterance".to_string(),
            confidence: None,
            finality,
            revision: 1,
        }
    }

    #[test]
    fn status_round_trip_preserves_source_activity_and_checked_end() {
        let status = SessionStatusSlice {
            session_id: Some(Uuid::new_v4()),
            phase: SessionPhase::Running,
            capture_started: true,
            sources: HashMap::from([
                (AudioSource::LocalUser, SourceStatus::Running),
                (
                    AudioSource::SystemAudio,
                    SourceStatus::Failed(AppError::new(
                        AppErrorDomain::Audio,
                        AppErrorCategory::Unavailable,
                        "Synthetic source error",
                        "unavailable",
                    )),
                ),
            ]),
            input_levels: HashMap::from([(AudioSource::LocalUser, AudioInputLevel::Medium)]),
            elapsed_seconds: 1.25,
            ..SessionStatusSlice::default()
        };
        let encoded =
            serde_json::to_vec(&Observation::Status(StatusObservation::from(&status))).unwrap();
        let Observation::Status(decoded) = serde_json::from_slice(&encoded).unwrap() else {
            panic!("expected a status observation");
        };
        assert!(!decoded.is_ended());
        let slices = AppStateSlices::new();
        decoded.apply(&slices).unwrap();
        {
            let mirrored = slices.session_status.borrow();
            assert_eq!(mirrored.session_id, status.session_id);
            assert_eq!(mirrored.sources, status.sources);
            assert_eq!(mirrored.input_levels, status.input_levels);
            assert!(mirrored.capture_started);
        }
        assert!(!StatusObservation::from(&SessionStatusSlice::default()).is_ended());
        assert!(StatusObservation::from(&SessionStatusSlice {
            teardown_seconds: Some(0.1),
            ..SessionStatusSlice::default()
        })
        .is_ended());

        let suspended = SessionStatusSlice {
            phase: SessionPhase::Paused,
            system_paused: true,
            interruption_revision: 2,
            ..SessionStatusSlice::default()
        };
        let encoded = serde_json::to_vec(&StatusObservation::from(&suspended)).unwrap();
        serde_json::from_slice::<StatusObservation>(&encoded)
            .unwrap()
            .apply(&slices)
            .unwrap();
        assert!(slices.session_status.borrow().system_paused);
        assert_eq!(slices.session_status.borrow().interruption_revision, 2);
    }

    #[test]
    fn transcript_rejects_duplicate_ids_without_publishing() {
        let repeated = segment(TranscriptFinality::Partial);
        let slices = AppStateSlices::new();
        let observation = TranscriptObservation::from(&TranscriptSlice {
            segments: Arc::new(vec![repeated.clone(), repeated]),
            ..TranscriptSlice::default()
        });
        assert_eq!(
            observation.apply(&slices).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(slices.transcript.borrow().segments.is_empty());
    }

    #[test]
    fn answer_round_trip_preserves_exact_generation_and_redacts_internal_context() {
        let mut answer = AnswerSlice::default();
        let question = QuestionState::manual("Synthetic private prompt");
        let identity =
            GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
        answer.presentation.begin(identity, question);
        assert!(answer.presentation.append("Panel answer", identity));
        answer.controls.stop = Some(identity.generation_id);
        answer.diagnostics.status = "Synthetic private diagnostic".to_string();
        let slices = AppStateSlices::new();
        let encode = |answer: &AnswerSlice| {
            serde_json::to_string(&Observation::Answer(AnswerObservation::from(answer))).unwrap()
        };
        let restore = |json: &str| {
            let Observation::Answer(observation) = serde_json::from_str(json).unwrap() else {
                panic!("expected an answer observation");
            };
            observation.apply(&slices)
        };
        let frame = encode(&answer);
        assert!(!frame.contains("Synthetic private"));
        restore(&frame).unwrap();
        {
            let mirrored = slices.answer.borrow();
            assert_eq!(mirrored.controls.stop, Some(identity.generation_id));
            let displayed = mirrored.presentation.displayed().unwrap();
            assert_eq!(displayed.identity, identity);
            assert_eq!(displayed.lifecycle, AnswerLifecycle::Streaming);
            assert_eq!(displayed.text, "Panel answer");
        }
        answer.controls = AnswerControls {
            stop: None,
            retry: Some(AnswerRetry::Screen(identity.generation_id)),
            ..Default::default()
        };
        assert_eq!(
            restore(&encode(&answer)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(answer
            .presentation
            .finish(identity, AnswerLifecycle::Interrupted, None, None));
        answer.controls = AnswerControls {
            stop: None,
            retry: Some(AnswerRetry::Text(identity.generation_id)),
            ..Default::default()
        };
        restore(&encode(&answer)).unwrap();
        assert_eq!(
            slices.answer.borrow().controls.retry,
            Some(AnswerRetry::Text(identity.generation_id))
        );
        answer.controls.retry = Some(AnswerRetry::Text(GenerationId::new()));
        assert_eq!(
            restore(&encode(&answer)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        answer.controls.retry = Some(AnswerRetry::Screen(identity.generation_id));
        restore(&encode(&answer)).unwrap();
        assert_eq!(
            slices.answer.borrow().controls.retry,
            Some(AnswerRetry::Screen(identity.generation_id))
        );
        answer.controls.retry = Some(AnswerRetry::Screen(GenerationId::new()));
        assert_eq!(
            restore(&encode(&answer)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        answer.controls.retry = Some(AnswerRetry::Text(identity.generation_id));
        restore(&encode(&answer)).unwrap();
        mark_disconnected(&slices);
        assert_eq!(slices.answer.borrow().controls, AnswerControls::default());
    }

    #[test]
    fn frozen_answer_and_detail_authority_survive_without_exposing_the_question_or_replacement() {
        let mut answer = AnswerSlice::default();
        let question = QuestionState::manual("Private question");
        let identity =
            GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
        answer.presentation.begin(identity, question);
        assert!(answer.presentation.append("Visible", identity));
        assert!(answer
            .presentation
            .finish(identity, AnswerLifecycle::Completed, None, None));
        answer.controls.can_detail = true;
        let slices = AppStateSlices::new();
        AnswerObservation::from(&answer).apply(&slices).unwrap();
        assert!(slices.answer.borrow().can_detail());

        answer.presentation.pin();
        let next = QuestionState::manual("New private question");
        let id = GenerationIdentity::new(SessionEpoch::new(3), next.id, next.revision);
        answer.presentation.begin(id, next);
        assert!(answer.presentation.append("Hidden", id));
        answer.controls.stop = Some(id.generation_id);
        answer.controls.new_answer_available = answer.presentation.new_answer_available();
        let encoded = serde_json::to_string(&AnswerObservation::from(&answer)).unwrap();
        assert!(!encoded.contains("Private question"));
        assert!(!encoded.contains("Hidden"));
        let observation: AnswerObservation = serde_json::from_str(&encoded).unwrap();
        observation.apply(&slices).unwrap();
        assert!(slices.answer.borrow().presentation.is_pinned());
        assert!(slices.answer.borrow().controls.new_answer_available);
        assert!(!slices.answer.borrow().can_detail());
        assert_eq!(slices.answer.borrow().controls.stop, Some(id.generation_id));
        assert_eq!(
            slices.answer.borrow().presentation.active_identity(),
            Some(id)
        );
        let mut wrong_session = AnswerObservation::from(&answer);
        wrong_session
            .replacement_stop
            .as_mut()
            .unwrap()
            .0
            .session_epoch = SessionEpoch::new(4);
        assert!(wrong_session.apply(&slices).is_err());
        let mut invalid = AnswerObservation::from(&answer);
        invalid.can_detail = true;
        assert!(invalid.apply(&slices).is_err());
        assert_eq!(
            slices
                .answer
                .borrow()
                .presentation
                .displayed()
                .unwrap()
                .id(),
            identity.generation_id
        );
    }

    #[test]
    fn completed_summary_period_round_trips_exactly() {
        let mut answer = AnswerSlice::default();
        let question = QuestionState::manual("Synthetic summary request");
        let identity =
            GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
        answer.presentation.begin(identity, question);
        assert!(answer.presentation.append("Summary", identity));
        assert!(answer
            .presentation
            .finish(identity, AnswerLifecycle::Completed, None, None));
        let period = MeetingPeriod::trailing(Duration::new(480, 103), Duration::new(300, 1));
        let frame = Observation::Answer(AnswerObservation::from(
            &answer.with_completed_summary_period(period).unwrap(),
        ));
        let Observation::Answer(decoded) =
            serde_json::from_slice(&serde_json::to_vec(&frame).unwrap()).unwrap()
        else {
            panic!("expected an answer observation");
        };
        let slices = AppStateSlices::new();
        decoded.apply(&slices).unwrap();
        assert_eq!(
            slices.answer.borrow().completed_summary(),
            Some((period, "Summary"))
        );
    }

    #[test]
    fn answer_text_limit_counts_utf8_bytes_and_keeps_the_last_good_frame() {
        let mut answer = AnswerSlice::default();
        let question = QuestionState::manual("Synthetic question");
        let identity =
            GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
        answer.presentation.begin(identity, question);
        assert!(answer
            .presentation
            .append(&"я".repeat(MAX_ANSWER_TEXT_BYTES / "я".len()), identity));
        let slices = AppStateSlices::new();
        AnswerObservation::from(&answer).apply(&slices).unwrap();
        let mut overlong = AnswerObservation::from(&answer);
        overlong.displayed.as_mut().unwrap().text.push('x');
        assert_eq!(
            overlong.apply(&slices).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            slices
                .answer
                .borrow()
                .presentation
                .displayed()
                .unwrap()
                .text
                .len(),
            MAX_ANSWER_TEXT_BYTES
        );
    }

    #[test]
    fn disconnect_keeps_exportable_finals_and_never_marks_a_clean_end() {
        let slices = AppStateSlices::new();
        let session_id = Uuid::new_v4();
        slices.session_status.send_replace(SessionStatusSlice {
            session_id: Some(session_id),
            phase: SessionPhase::Running,
            capture_started: true,
            sources: HashMap::from([(AudioSource::SystemAudio, SourceStatus::Running)]),
            input_levels: HashMap::from([(AudioSource::SystemAudio, AudioInputLevel::Low)]),
            ..SessionStatusSlice::default()
        });
        let final_segment = segment(TranscriptFinality::Final);
        let observation = Observation::Transcript(TranscriptObservation::from(&TranscriptSlice {
            segments: Arc::new(vec![
                final_segment.clone(),
                segment(TranscriptFinality::Partial),
            ]),
            ..TranscriptSlice::default()
        }));
        let Observation::Transcript(mirrored) =
            serde_json::from_slice(&serde_json::to_vec(&observation).unwrap()).unwrap()
        else {
            panic!("expected a transcript observation");
        };
        mirrored.apply(&slices).unwrap();
        mark_disconnected(&slices);
        let status = slices.session_status.borrow();
        assert_eq!(status.session_id, Some(session_id));
        assert!(status.capture_started);
        assert!(status.input_levels.is_empty());
        assert!(matches!(
            status.sources.get(&AudioSource::SystemAudio),
            Some(SourceStatus::Failed(_))
        ));
        assert!(!StatusObservation::from(&*status).is_ended());
        assert_eq!(
            slices.transcript.borrow().segments.as_slice(),
            &[final_segment]
        );
    }
}
