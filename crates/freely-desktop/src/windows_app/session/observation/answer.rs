//! Mirror one displayed answer and only the control identities required by
//! the panel. The original question and any hidden replacement text stay in
//! the child process.

use super::{invalid_observation, valid_error};
use crate::windows_app::session::wire_types::{
    WireAnswerRetry, WireAppError, WireGenerationIdentity,
};
use freely_app::{AnswerControls, AnswerRetry, AnswerSlice, AppStateSlices};
use freely_core::{
    AnswerLifecycle, AppError, GenerationId, GenerationIdentity, MeetingPeriod, QuestionState,
    QuestionTrigger, TokenUsage,
};
use serde::{Deserialize, Serialize};
use std::io;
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
    stop: Option<GenerationId>,
    retry: Option<AnswerRetryObservation>,
    summary_period: Option<(Duration, Duration)>,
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
    pub(in crate::windows_app::session) fn apply(self, slices: &AppStateSlices) -> io::Result<()> {
        let controls = self.validated_controls()?;
        let mut slice = AnswerSlice::default();
        if let Some(answer) = self.displayed {
            answer.restore(&mut slice)?;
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
        slice.controls = controls;
        if self.can_detail && (!slice.can_detail() || self.summary_period.is_some()) {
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
