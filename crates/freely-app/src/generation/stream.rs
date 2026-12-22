//! Provider admission and event processing share the same freshness checks.
//! Cancellation drops the operation. The owner in the parent module joins the
//! provider's outstanding work before allowing another request to start.

use super::failure::RunError;
use super::{GenerationCoordinator, GenerationState, PendingIntent};
use crate::slices::WrittenSummary;
use freely_audio::monotonic_uptime_seconds;
use freely_core::{AnswerLifecycle, ContextTask, ConversationEngine, GenerationIdentity};
use freely_diag::{DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticValue};
use freely_llm::{
    LlmEvent, LlmEventStream, LlmImage, LlmImageFormat, LlmIncompleteReason, LlmRequest, LlmUsage,
};
use parking_lot::MutexGuard;
use std::future::poll_fn;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const FLUSH_INTERVAL: Duration = Duration::from_millis(40);

struct Attempt<'a> {
    identity: GenerationIdentity,
    intent: &'a PendingIntent,
    context_id: Uuid,
    selection_revision: Option<u64>,
}

impl GenerationCoordinator {
    pub(super) async fn run_attempt(
        &self,
        mut intent: PendingIntent,
        identity: GenerationIdentity,
    ) {
        if let Err(error) = self.generate(&mut intent, identity).await {
            self.finish_error(identity, error);
        }
    }

    async fn generate(
        &self,
        intent: &mut PendingIntent,
        identity: GenerationIdentity,
    ) -> Result<(), RunError> {
        let (snapshot, context_id) = self.prepare_context(intent, identity)?;
        let intent = &*intent;
        let capture = self
            .capture_screen(identity, intent.visual, intent.manual)
            .await?;
        let (selection_revision, image) = if let Some(capture) = capture {
            let mut image = LlmImage::new(capture.frame.png, LlmImageFormat::Png);
            if let Some(admission) = capture.upload_admission {
                image = image.with_admission(admission);
            }
            (Some(capture.frame.selection_revision), Some(image))
        } else {
            (None, None)
        };
        let attempt = Attempt {
            identity,
            intent,
            context_id,
            selection_revision,
        };
        let request = LlmRequest {
            trusted_instructions: snapshot.trusted_instructions,
            selected_context: snapshot.user_context,
            estimated_input_tokens: snapshot.estimated_tokens,
            session_cache_key: self.session_id.raw_value().to_string(),
            image,
            detailed: intent.detailed,
            diagnostic_session_id: Some(self.session_id.raw_value()),
            diagnostic_request_id: identity.generation_id.raw_value(),
        };
        let stream = self.open_stream(&attempt, request).await?;
        self.consume_stream(&attempt, stream).await
    }

    /// Keep both guards through admission or publication. A correction or a
    /// screen change cannot slip between this check and the guarded operation.
    fn current_attempt(
        &self,
        attempt: &Attempt<'_>,
    ) -> Result<
        (
            MutexGuard<'_, GenerationState>,
            MutexGuard<'_, ConversationEngine>,
        ),
        RunError,
    > {
        let mut st = self.state.lock();
        if !Self::accepts_locked(&st, self.session_epoch, attempt.identity) {
            return Err(RunError::Cancelled);
        }
        attempt.intent.visual.check(&st.screen)?;
        let conversation = self.conversation.lock();
        if !conversation.generation_context_is_current(attempt.context_id) {
            drop(conversation);
            drop(st);
            self.context_invalidated(attempt.context_id);
            return Err(RunError::Cancelled);
        }
        if attempt
            .selection_revision
            .is_some_and(|revision| !self.screen.is_current(revision))
        {
            drop(conversation);
            return Err(self.revoke_lost_screen_locked(&mut st));
        }
        Ok((st, conversation))
    }

    async fn open_stream(
        &self,
        attempt: &Attempt<'_>,
        request: LlmRequest,
    ) -> Result<LlmEventStream, RunError> {
        let identity = attempt.identity;
        let mut request = Some(request);
        let mut opening = None;
        poll_fn(|cx| {
            let (mut st, _conversation) = self.current_attempt(attempt)?;
            if let Some(request) = request.take() {
                st.diagnostics.uses_visual = request.image.is_some();
                if st.diagnostics.uses_visual {
                    st.visual_answers.push(identity);
                }
                if attempt.intent.renews.is_none() {
                    st.diagnostics.status = "Waiting for response".to_string();
                }
                let now = monotonic_uptime_seconds();
                st.diagnostics.submitted_at = Some(now);
                self.trace(
                    DiagnosticName::GenerationProviderRequestAdmitted,
                    identity,
                    DiagnosticLevel::Info,
                    &[(
                        DiagnosticField::CaptureClockSeconds,
                        DiagnosticValue::number(now),
                    )],
                    None,
                );
                self.publish_answer(&st);
                opening = Some(self.provider.stream(request));
            }
            // Admission and the final freshness checks share the same lock boundary.
            opening
                .as_mut()
                .expect("opened on first poll")
                .as_mut()
                .poll(cx)
                .map_err(RunError::Llm)
        })
        .await
    }

    async fn consume_stream(
        &self,
        attempt: &Attempt<'_>,
        mut stream: LlmEventStream,
    ) -> Result<(), RunError> {
        let identity = attempt.identity;
        let mut seen_text = false;
        let mut flush_tick = tokio::time::interval(FLUSH_INTERVAL);
        loop {
            let event = tokio::select! {
                _ = flush_tick.tick() => None,
                item = stream.recv() => Some(item),
            };
            let (mut st, mut conversation) = self.current_attempt(attempt)?;
            let Some(event) = event else {
                if self.flush_pending_output_locked(&mut st, identity)? {
                    self.publish_answer(&st);
                }
                continue;
            };
            let event = event.ok_or(RunError::StreamClosed)?;
            match event.map_err(RunError::Llm)? {
                LlmEvent::TextDelta(text) => {
                    if !seen_text && !text.trim().is_empty() {
                        seen_text = true;
                        self.trace(
                            DiagnosticName::GenerationProviderFirstText,
                            identity,
                            DiagnosticLevel::Info,
                            &[(
                                DiagnosticField::CaptureClockSeconds,
                                DiagnosticValue::number(monotonic_uptime_seconds()),
                            )],
                            None,
                        );
                    }
                    self.append_delta(&mut st, identity, &text)?;
                }
                LlmEvent::Usage(usage) => st.diagnostics.usage = Some(usage),
                LlmEvent::Completed | LlmEvent::Incomplete(_) if !seen_text => {
                    return Err(RunError::EmptyAnswer);
                }
                LlmEvent::Completed => {
                    return self.finish_success(&mut st, &mut conversation, attempt);
                }
                LlmEvent::Incomplete(reason) => {
                    return self.finish_incomplete(&mut st, identity, reason);
                }
                LlmEvent::RetryScheduled {
                    attempt,
                    delay_seconds,
                } => {
                    st.diagnostics.status =
                        format!("Retry {attempt} in {}s", delay_seconds.ceil() as i64);
                    self.publish_answer(&st);
                }
                LlmEvent::ProviderPrivacy { .. } => {}
            }
        }
    }

    fn append_delta(
        &self,
        st: &mut GenerationState,
        identity: GenerationIdentity,
        text: &str,
    ) -> Result<(), RunError> {
        let speculative = st.speculation.is_pending();
        let buffer = st.speculation.buffer().unwrap_or(&mut st.output_pending);
        if buffer.len() + text.len() > st.presentation.maximum_answer_bytes {
            return Err(RunError::BufferOverflow);
        }
        buffer.push_str(text);
        if !speculative
            && monotonic_uptime_seconds() - st.last_ui_update >= FLUSH_INTERVAL.as_secs_f64()
            && self.flush_pending_output_locked(st, identity)?
        {
            self.publish_answer(st);
        }
        Ok(())
    }

    pub(super) fn flush_pending_output_locked(
        &self,
        st: &mut GenerationState,
        identity: GenerationIdentity,
    ) -> Result<bool, RunError> {
        if st.output_pending.is_empty() {
            return Ok(false);
        }
        let chunk = std::mem::take(&mut st.output_pending);
        if !st.presentation.append(&chunk, identity) {
            return Err(RunError::BufferOverflow);
        }
        if !chunk.trim().is_empty() {
            self.mark_first_publication_locked(st, identity);
        }
        st.diagnostics.status = "Streaming".to_string();
        st.last_ui_update = monotonic_uptime_seconds();
        Ok(true)
    }

    fn finish_success(
        &self,
        st: &mut GenerationState,
        conversation: &mut ConversationEngine,
        attempt: &Attempt<'_>,
    ) -> Result<(), RunError> {
        let identity = attempt.identity;
        let usage = st.diagnostics.usage;
        self.trace_completion(identity, usage, st.diagnostics.submitted_at);
        if attempt.intent.speculative {
            if let Some((input, output)) = usage.and_then(|u| u.input_tokens.zip(u.output_tokens)) {
                let diagnostics = &mut st.speculation.diagnostics;
                diagnostics.reported_input_tokens += input;
                diagnostics.reported_output_tokens += output;
                diagnostics.usage_samples += 1;
            }
        }
        if st.speculation.complete() {
            st.diagnostics.status = "Speculative answer buffered".into();
        } else {
            self.flush_pending_output_locked(st, identity)?;
            st.presentation.finish(
                identity,
                AnswerLifecycle::Completed,
                usage.and_then(Self::core_usage),
                None,
            );
            if let ContextTask::Summary(period) = attempt.intent.task {
                st.written_summary = st
                    .presentation
                    .latest_replacement()
                    .or_else(|| st.presentation.displayed())
                    .filter(|answer| answer.identity == identity)
                    .map(|answer| {
                        Arc::new(WrittenSummary {
                            generation: answer.id(),
                            period,
                            text: answer.text.clone(),
                        })
                    });
            }
            st.diagnostics.status = "Completed".into();
            if !attempt.intent.visual.is_requested() {
                self.record_suggestion(st, identity, conversation);
            }
        }
        self.publish_answer(st);
        Ok(())
    }

    fn finish_incomplete(
        &self,
        st: &mut GenerationState,
        identity: GenerationIdentity,
        reason: LlmIncompleteReason,
    ) -> Result<(), RunError> {
        self.trace(
            DiagnosticName::GenerationIncomplete,
            identity,
            DiagnosticLevel::Warning,
            &[],
            None,
        );
        if st.speculation.is_pending() {
            return Err(RunError::StreamClosed);
        }
        self.flush_pending_output_locked(st, identity)?;
        st.presentation.finish(
            identity,
            AnswerLifecycle::Interrupted,
            st.diagnostics.usage.and_then(Self::core_usage),
            None,
        );
        Self::allow_retry(st, identity.generation_id);
        st.diagnostics.status = if reason == LlmIncompleteReason::OutputLimit {
            "Output limit reached · partial answer".into()
        } else {
            "Interrupted · partial answer".into()
        };
        self.publish_answer(st);
        Ok(())
    }

    fn trace_completion(
        &self,
        identity: GenerationIdentity,
        usage: Option<LlmUsage>,
        submitted_at: Option<f64>,
    ) {
        let mut fields = Vec::new();
        if let Some(input) = usage.and_then(|u| u.input_tokens) {
            fields.push((DiagnosticField::InputTokens, DiagnosticValue::int(input)));
        }
        if let Some(output) = usage.and_then(|u| u.output_tokens) {
            fields.push((DiagnosticField::OutputTokens, DiagnosticValue::int(output)));
        }
        self.trace(
            DiagnosticName::GenerationCompleted,
            identity,
            DiagnosticLevel::Info,
            &fields,
            submitted_at.map(|s| (monotonic_uptime_seconds() - s).max(0.0)),
        );
    }
}
