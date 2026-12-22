//! Failures detected by the coordinator are independent of the chosen model.
//! Preserve the original provider or context error when it is available.

use super::{GenerationCoordinator, GenerationState};
use freely_core::{
    AnswerLifecycle, AppError, AppErrorCategory, AppErrorDomain, GenerationIdentity,
};
use freely_diag::{
    ClassifiedFailure, DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticValue,
};
use freely_llm::{AnswerConnectionIssue, AnswerFailure, LlmError, XaiError};

/// Shown when a deliberate request ends because its evidence was corrected.
/// Clients localize these words.
pub const CONVERSATION_CHANGED: &str =
    "The transcript changed while this answer was being written. Try again.";

/// Follows the reason why a service refused access.
pub const RECONNECT_LATER: &str = "Reconnect in Settings after the meeting.";
pub const LOCAL_SERVER_STOPPED: &str = "Start the selected local model server and try again.";

pub(super) enum RunError {
    Cancelled,
    ConversationChanged,
    EmptyAnswer,
    StreamClosed,
    BufferOverflow,
    Core(AppError),
    Llm(LlmError),
    Screen(String),
}

impl RunError {
    fn classification(&self) -> ClassifiedFailure {
        match self {
            Self::Cancelled => ClassifiedFailure::Cancelled,
            Self::EmptyAnswer => ClassifiedFailure::AnswerVerificationFailed,
            Self::StreamClosed => ClassifiedFailure::AnswerStreamClosed,
            Self::BufferOverflow => ClassifiedFailure::AnswerBufferOverflow,
            Self::ConversationChanged | Self::Core(_) => ClassifiedFailure::AnswerContextRejected,
            Self::Llm(error) => error.classified_failure(),
            Self::Screen(_) => ClassifiedFailure::ScreenStale,
        }
    }

    fn into_app_error(self) -> Option<AppError> {
        use AppErrorCategory::{Capacity, Interrupted, InvalidData};
        use AppErrorDomain::{Generation, Network, Visual};
        match self {
            Self::Cancelled | Self::Llm(LlmError::Cancelled) => None,
            Self::Core(error) => Some(error),
            Self::ConversationChanged => Some(AppError::new(
                AppErrorDomain::Context,
                AppErrorCategory::StaleResult,
                CONVERSATION_CHANGED,
                "answer_context_changed",
            )),
            Self::EmptyAnswer => Some(AppError::new(
                Generation,
                InvalidData,
                AnswerFailure::NoWords.words().0,
                "answer_empty",
            )),
            Self::StreamClosed => Some(AppError::new(
                Network,
                Interrupted,
                AnswerFailure::BrokeOff.words().0,
                "answer_stream_closed",
            )),
            Self::BufferOverflow => Some(AppError::new(
                Generation,
                Capacity,
                AnswerFailure::TooFast.words().0,
                "answer_buffer_overflow",
            )),
            Self::Llm(error) => Some(match AnswerConnectionIssue::from_error(&error) {
                Some(issue) if issue.access_denied() => AppError::new(
                    AppErrorDomain::Credentials,
                    AppErrorCategory::PermissionDenied,
                    format!("{error} {RECONNECT_LATER}"),
                    "answer_access_denied",
                ),
                Some(AnswerConnectionIssue::LocalUnavailable) => AppError::new(
                    Network,
                    AppErrorCategory::Unavailable,
                    LOCAL_SERVER_STOPPED,
                    "local_answer_unavailable",
                ),
                _ => {
                    let words = AnswerFailure::from_error(&error)
                        .map_or_else(|| error.to_string(), |failure| failure.words().0.into());
                    AppError::new(Network, Interrupted, words, "answer_interrupted")
                }
            }),
            Self::Screen(message) => Some(AppError::new(
                Visual,
                Interrupted,
                message,
                "answer_interrupted",
            )),
        }
    }
}

impl GenerationCoordinator {
    pub(super) fn finish_error(&self, identity: GenerationIdentity, error: RunError) {
        self.trace_error(identity, &error);
        let mut st = self.state.lock();
        if !Self::accepts_locked(&st, self.session_epoch, identity) {
            return;
        }
        if st.speculation.is_pending() {
            // The provider can cancel independently, e.g. after authorization
            // expires. A later final turn must not promote a defunct stream.
            self.invalidate_speculation(&mut st);
            self.publish_answer(&st);
            return;
        }
        self.fail_locked(&mut st, identity, error);
    }

    /// End the accepted attempt with its error and allow the user to repeat it.
    pub(super) fn fail_locked(
        &self,
        st: &mut GenerationState,
        identity: GenerationIdentity,
        error: RunError,
    ) {
        if let Some(error) = error.into_app_error() {
            // Text buffered from a withdrawn image or conversation must not appear now.
            if matches!(
                error.domain,
                AppErrorDomain::Visual | AppErrorDomain::Context
            ) {
                st.output_pending.clear();
            } else {
                let _ = self.flush_pending_output_locked(st, identity);
            }
            let has_partial = st
                .presentation
                .latest_replacement()
                .or_else(|| st.presentation.displayed())
                .is_some_and(|answer| {
                    answer.identity == identity && !answer.text.trim().is_empty()
                });
            let lifecycle = if has_partial {
                AnswerLifecycle::Interrupted
            } else {
                AnswerLifecycle::Failed
            };
            let usage = st.diagnostics.usage.and_then(Self::core_usage);
            st.diagnostics.status = error.user_action.clone();
            st.presentation
                .finish(identity, lifecycle, usage, Some(error));
        } else {
            st.output_pending.clear();
            st.presentation
                .finish(identity, AnswerLifecycle::Cancelled, None, None);
            st.diagnostics.status = "Cancelled".into();
        }
        Self::allow_retry(st, identity.generation_id);
        self.publish_answer(st);
    }

    fn trace_error(&self, identity: GenerationIdentity, error: &RunError) {
        let failure_code = error.classification();
        if failure_code == ClassifiedFailure::Cancelled {
            self.trace(
                DiagnosticName::GenerationCancelled,
                identity,
                DiagnosticLevel::Info,
                &[],
                None,
            );
        } else {
            if let RunError::Llm(LlmError::Xai(XaiError::RateLimited { retry_after })) = error {
                self.rate_budget.backoff(retry_after.unwrap_or(2.0));
            }
            self.trace(
                DiagnosticName::GenerationFailed,
                identity,
                DiagnosticLevel::Error,
                &[(
                    DiagnosticField::Failure,
                    DiagnosticValue::failure(failure_code),
                )],
                None,
            );
        }
    }
}
