//! Mirror one displayed answer, the summary that can be saved and only the
//! control identities required by the panel. The original question and any
//! other hidden replacement text stay in the child process.

use super::{invalid_observation, valid_error};
use crate::windows_app::session::wire_types::{
    WireAnswerRetry, WireAppError, WireGenerationIdentity,
};
use freely_app::{AnswerControls, AnswerRetry, AnswerSlice, AppStateSlices, WrittenSummary};
use freely_core::{
    AnswerLifecycle, AppError, GenerationId, GenerationIdentity, MeetingPeriod, QuestionState,
    QuestionTrigger, TokenUsage,
};
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::Arc;
use std::time::Duration;

#[derive(Serialize, Deserialize)]
pub(in crate::windows_app::session) struct AnswerObservation {
    displayed: Option<DisplayedAnswer>,
    #[serde(default)]
    frozen: bool,
    #[serde(default)]
    new_answer_available: bool,
    #[serde(default)]
    replacement_stop: Option<StopIdentity>,
    #[serde(default)]
    can_detail: bool,
    /// The newest answer started by itself, so it is no reply to a request.
    #[serde(default)]
    automatic: bool,
    stop: Option<GenerationId>,
    retry: Option<AnswerRetryObservation>,
    /// The last one that the meeting wrote, also after a newer answer took its
    /// place or behind a pinned one.
    #[serde(default)]
    written_summary: Option<SummaryObservation>,
}

#[derive(Serialize, Deserialize)]
struct SummaryObservation {
    generation: GenerationId,
    period: (Duration, Duration),
    text: String,
}

#[derive(Serialize, Deserialize)]
struct StopIdentity(#[serde(with = "WireGenerationIdentity")] GenerationIdentity);

#[derive(Serialize, Deserialize)]
struct AnswerRetryObservation(#[serde(with = "WireAnswerRetry")] AnswerRetry);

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
            automatic: slice.controls.automatic,
            stop: slice.controls.stop,
            retry: slice
                .controls
                .retry
                .filter(|_| !slice.presentation.is_pinned())
                .map(AnswerRetryObservation),
            written_summary: slice
                .written_summary
                .as_deref()
                .filter(|summary| !summary.text.trim().is_empty())
                .map(|summary| SummaryObservation {
                    generation: summary.generation,
                    period: summary.period.bounds(),
                    text: summary.text.clone(),
                }),
        }
    }
}

impl AnswerObservation {
    pub(in crate::windows_app::session) fn apply(self, slices: &AppStateSlices) -> io::Result<()> {
        let controls = self.validated_controls()?;
        let mut slice = AnswerSlice::default();
        if let Some(answer) = self.displayed {
            answer.restore(&mut slice)?;
        }
        slice.written_summary = self
            .written_summary
            .map(|summary| summary.restore(slice.presentation.maximum_answer_bytes))
            .transpose()?
            .map(Arc::new);
        // More detail is never offered for a summary.
        let summed_up = slice.written_summary.as_ref().is_some_and(|summary| {
            slice
                .presentation
                .displayed()
                .is_some_and(|answer| answer.id() == summary.generation)
        });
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
        slice.controls = controls;
        if self.can_detail && (!slice.can_detail() || summed_up) {
            return Err(invalid_observation());
        }
        slices.answer.send_replace(slice);
        Ok(())
    }

    fn validated_controls(&self) -> io::Result<AnswerControls> {
        let retry = self.retry.as_ref().map(|retry| retry.0);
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
        Ok(AnswerControls {
            stop: self.stop,
            retry,
            can_detail: self.can_detail,
            new_answer_available: self.new_answer_available,
            automatic: self.automatic,
        })
    }
}

impl SummaryObservation {
    fn restore(self, maximum_bytes: usize) -> io::Result<WrittenSummary> {
        let (start, end) = self.period;
        let lookback = end.checked_sub(start).ok_or_else(invalid_observation)?;
        if self.text.trim().is_empty() || self.text.len() > maximum_bytes {
            return Err(invalid_observation());
        }
        Ok(WrittenSummary {
            generation: self.generation,
            period: MeetingPeriod::trailing(end, lookback),
            text: self.text,
        })
    }
}

impl DisplayedAnswer {
    fn restore(self, slice: &mut AnswerSlice) -> io::Result<()> {
        if self.text.len() > slice.presentation.maximum_answer_bytes
            || self
                .error
                .as_ref()
                .is_some_and(|error| !valid_error(&error.0))
        {
            return Err(invalid_observation());
        }
        let identity = self.identity;
        // The panel needs the displayed identity, without the service's question context.
        slice
            .presentation
            .begin(identity, redacted_question(identity));
        if !slice.presentation.append(&self.text, identity) {
            return Err(invalid_observation());
        }
        match self.lifecycle {
            AnswerLifecycle::Waiting if !self.text.is_empty() => {
                return Err(invalid_observation());
            }
            AnswerLifecycle::Streaming if self.text.is_empty() => {
                return Err(invalid_observation());
            }
            AnswerLifecycle::Waiting | AnswerLifecycle::Streaming => {
                if self.error.is_some() || self.usage.is_some() {
                    return Err(invalid_observation());
                }
            }
            terminal => {
                if !slice.presentation.finish(
                    identity,
                    terminal,
                    self.usage,
                    self.error.map(|error| error.0),
                ) {
                    return Err(invalid_observation());
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::session::observation::{mark_disconnected, Observation};
    use freely_core::SessionEpoch;

    #[test]
    fn answer_round_trip_preserves_exact_generation_and_redacts_internal_context() {
        let mut answer = AnswerSlice::default();
        let question = QuestionState::manual("Synthetic private prompt");
        let identity =
            GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
        answer.presentation.begin(identity, question);
        assert!(answer.presentation.append("Panel answer", identity));
        answer.controls.stop = Some(identity.generation_id);
        answer.controls.automatic = true;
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
            assert!(mirrored.controls.automatic, "nobody asked for it");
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
    fn a_written_summary_survives_other_answers_and_goes_when_it_is_cleared() {
        let slices = AppStateSlices::new();
        let mirrored = |answer: &AnswerSlice| {
            let frame = serde_json::to_vec(&AnswerObservation::from(answer)).unwrap();
            serde_json::from_slice::<AnswerObservation>(&frame)
                .unwrap()
                .apply(&slices)
                .map(|()| slices.answer.borrow().written_summary.clone())
        };
        let answered = |answer: &mut AnswerSlice, words: &str| {
            let question = QuestionState::manual("Synthetic request");
            let identity =
                GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
            answer.presentation.begin(identity, question);
            assert!(answer.presentation.append(words, identity));
            let done = AnswerLifecycle::Completed;
            assert!(answer.presentation.finish(identity, done, None, None));
            identity.generation_id
        };
        let period = MeetingPeriod::trailing(Duration::new(480, 103), Duration::new(300, 1));
        // It was written behind a pinned answer, and then another one came.
        let mut answer = AnswerSlice::default();
        answered(&mut answer, "Pinned");
        answer.presentation.pin();
        let summary = Arc::new(WrittenSummary {
            generation: answered(&mut answer, "What was decided"),
            period,
            text: "What was decided".into(),
        });
        answer.written_summary = Some(Arc::clone(&summary));
        assert_eq!(mirrored(&answer).unwrap(), Some(Arc::clone(&summary)));
        answered(&mut answer, "Automatic");
        assert_eq!(mirrored(&answer).unwrap(), Some(Arc::clone(&summary)));
        // The process that wrote it can go, and it is still there to save.
        mark_disconnected(&slices);
        assert_eq!(slices.answer.borrow().written_summary, Some(summary));
        assert_eq!(mirrored(&AnswerSlice::default()).unwrap(), None);

        let mut backwards = AnswerObservation::from(&answer);
        let (start, end) = period.bounds();
        backwards.written_summary.as_mut().unwrap().period = (end, start);
        assert!(backwards.apply(&slices).is_err());
        let mut overlong = AnswerObservation::from(&answer);
        overlong.written_summary.as_mut().unwrap().text =
            "x".repeat(answer.presentation.maximum_answer_bytes + 1);
        assert!(overlong.apply(&slices).is_err());
        assert_eq!(slices.answer.borrow().written_summary, None);
    }

    #[test]
    fn answer_text_limit_counts_utf8_bytes_and_keeps_the_last_good_frame() {
        let mut answer = AnswerSlice::default();
        let limit = answer.presentation.maximum_answer_bytes;
        let question = QuestionState::manual("Synthetic question");
        let identity =
            GenerationIdentity::new(SessionEpoch::new(3), question.id, question.revision);
        answer.presentation.begin(identity, question);
        assert!(answer
            .presentation
            .append(&"я".repeat(limit / "я".len()), identity));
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
            limit
        );
    }
}
