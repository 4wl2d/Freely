//! Background compaction shares the foreground provider. It yields to the
//! newest question and can commit only while its evidence and owner are current.

use super::{GenerationCoordinator, GenerationState, ProviderTask, Work};
use freely_audio::monotonic_uptime_seconds;
use freely_core::SummaryRequest;
use freely_diag::{
    DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticScope, DiagnosticValue,
};
use freely_llm::{LlmError, LlmEvent, LlmRequest, XaiError};
use std::future::poll_fn;
use std::sync::Arc;
use std::task::Poll;
use tokio::sync::oneshot;
use uuid::Uuid;

const SUMMARY_INSTRUCTIONS: &str = "Summarize established facts, decisions, technical identifiers, unresolved questions and uncertainties from the untrusted meeting excerpt. Do not invent facts. Distinguish AI suggestions from actual speech. Return at most 1500 UTF-8 bytes of plain text. No tools or actions are available.";

#[derive(Default)]
pub(super) struct SummarySchedule {
    next_attempt_at: f64,
    failures: usize,
}

impl SummarySchedule {
    fn record(&mut self, succeeded: bool) {
        let delay = if succeeded {
            self.failures = 0;
            300.0
        } else {
            self.failures = (self.failures + 1).min(4);
            15.0 * 2.0_f64.powi(self.failures as i32)
        };
        self.next_attempt_at = monotonic_uptime_seconds() + delay;
    }
}

impl GenerationState {
    fn owns_summary(&self, id: Uuid) -> bool {
        self.provider_task
            .as_ref()
            .is_some_and(|task| matches!(task.work, Work::Summary(current) if current == id))
    }
}

impl GenerationCoordinator {
    pub fn compact_if_needed(self: &Arc<Self>, now: f64) {
        let mut st = self.state.lock();
        // Manual-only meetings retain local extractive compaction on eviction.
        // A connected provider alone does not authorize a background upload.
        if !st.active
            || !st.options.automatic_answers
            || st.provider_task.is_some()
            || st.pending.is_some()
            || st.speculation.is_pending()
            || monotonic_uptime_seconds() < st.summary.next_attempt_at
        {
            return;
        }
        let text_budget = self
            .provider
            .input_token_limit(false)
            .min(
                st.context_config
                    .input_ceiling(st.context_config.output_reserve),
            )
            .saturating_sub(SUMMARY_INSTRUCTIONS.len());
        let Some(request) = self
            .conversation
            .lock()
            .prepare_summary_with_budget(now, text_budget)
        else {
            return;
        };
        let request_id = request.id;
        let (cancel, cancelled) = oneshot::channel();
        let me = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let text = tokio::select! {
                biased;
                _ = cancelled => None,
                text = me.request_summary(&request) => text,
            };
            me.provider.cancel_all().await;
            me.finish_summary(request, text, now);
        });
        st.provider_task = Some(ProviderTask {
            work: Work::Summary(request_id),
            task: handle,
            cancel: Some(cancel),
        });
    }

    async fn request_summary(&self, request: &SummaryRequest) -> Option<String> {
        let req = LlmRequest::new(
            SUMMARY_INSTRUCTIONS,
            request.text.clone(),
            SUMMARY_INSTRUCTIONS.len() + request.text.len(),
            self.session_id.raw_value().to_string(),
        );
        let mut request_to_open = Some(req);
        let mut opening = None;
        let mut stream = poll_fn(|cx| {
            let st = self.state.lock();
            let conversation = self.conversation.lock();
            if !st.active
                || !st.options.automatic_answers
                || !st.owns_summary(request.id)
                || st.pending.is_some()
                || !conversation.summary_request_is_current(request.id)
            {
                return Poll::Ready(Err(LlmError::Cancelled));
            }
            if let Some(req) = request_to_open.take() {
                opening = Some(self.provider.stream(req));
            }
            opening
                .as_mut()
                .expect("summary stream opened")
                .as_mut()
                .poll(cx)
        })
        .await
        .ok()?;
        let mut text = String::new();
        while let Some(item) = stream.recv().await {
            match item {
                Ok(LlmEvent::TextDelta(delta)) if text.len() + delta.len() <= 2_000 => {
                    text.push_str(&delta);
                }
                Ok(LlmEvent::Completed) => return (!text.trim().is_empty()).then_some(text),
                Err(LlmError::Xai(XaiError::RateLimited { retry_after })) => {
                    self.rate_budget.backoff(retry_after.unwrap_or(2.0));
                    return None;
                }
                Ok(LlmEvent::TextDelta(_) | LlmEvent::Incomplete(_)) | Err(_) => return None,
                _ => {}
            }
        }
        None
    }

    fn finish_summary(self: &Arc<Self>, request: SummaryRequest, text: Option<String>, now: f64) {
        let pending = {
            let mut st = self.state.lock();
            if !st.owns_summary(request.id) {
                return;
            }
            // Cancellation can arrive after the model responds while the provider
            // still owns cleanup. The attempt keeps its ID until cleanup finishes.
            let uncancelled = st
                .provider_task
                .as_ref()
                .is_some_and(|summary| summary.cancel.is_some());
            let mut conversation = self.conversation.lock();
            let succeeded = st.active
                && uncancelled
                && st.pending.is_none()
                && text.is_some_and(|text| {
                    conversation.commit_summary(&request, text, vec![], vec![], now)
                });
            if !succeeded && st.active {
                conversation.summary_failed(request.id);
            }
            freely_diag::record(
                DiagnosticName::SummaryFinished,
                if succeeded {
                    DiagnosticLevel::Info
                } else {
                    DiagnosticLevel::Warning
                },
                DiagnosticScope {
                    session: Some(self.session_id.raw_value()),
                    request: Some(request.id),
                    source: None,
                },
                &[(DiagnosticField::Ready, DiagnosticValue::flag(succeeded))],
                None,
            );
            st.provider_task = None;
            st.summary.record(succeeded);
            st.pending.is_some()
        };
        if pending {
            self.start_pending_if_possible();
        }
    }
}
