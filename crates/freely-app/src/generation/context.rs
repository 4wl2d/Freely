//! Build and retain a snapshot only for the current text request. Corrections
//! invalidate it before a retry or a late stream event can publish stale data.

use super::controls::DETAILED_INSTRUCTION;
use super::failure::RunError;
use super::{GenerationCoordinator, GenerationState, PendingIntent, TextContext};
use crate::GenerationDiagnostics;
use freely_core::{
    AnswerLifecycle, AnswerStyle, AudioSource, ContextSnapshot, ConversationEngine,
    GenerationIdentity, QuestionState, QuestionTrigger,
};
use freely_diag::{DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticValue};
use freely_storage::UserProfile;
use std::sync::Arc;
use uuid::Uuid;

/// Whether the meeting still asks a detected question in these words.
fn still_asked(conversation: &ConversationEngine, question: &QuestionState) -> bool {
    conversation
        .recent_questions()
        .iter()
        .any(|asked| asked.id == question.id && asked.revision == question.revision)
}

impl GenerationCoordinator {
    pub fn configure_context(
        &self,
        profile: Option<UserProfile>,
        notes: String,
        pinned_facts: String,
        answer_style: AnswerStyle,
        answer_language: String,
    ) {
        let mut st = self.state.lock();
        if !st.active {
            return;
        }
        let changed = st.profile != profile
            || st.context_config.session_notes != notes
            || st.context_config.pinned_facts != pinned_facts
            || st.context_config.answer_style != answer_style
            || st.context_config.answer_language != answer_language;
        if !changed {
            return;
        }
        let had_answer = st.foreground().is_some()
            || st.pending.is_some()
            || st.presentation.displayed().is_some()
            || st.speculation.is_pending();
        self.invalidate_foreground(&mut st, true);
        st.retry = None;
        st.presentation.clear();
        st.visual_answers.clear();
        // Purge at the same boundary as the profile change, including when no later
        // foreground request is made before a background summary.
        self.conversation
            .lock()
            .discard_suggestions(self.session_epoch);
        if had_answer {
            st.diagnostics = GenerationDiagnostics {
                status: "Context changed · request an updated answer".to_string(),
                ..Default::default()
            };
        }
        st.profile = profile;
        st.context_config.session_notes = notes;
        st.context_config.pinned_facts = pinned_facts;
        st.context_config.answer_style = answer_style;
        st.context_config.answer_language = answer_language;
        self.publish_answer(&st);
    }

    pub fn context_invalidated(&self, id: Uuid) {
        let mut st = self.state.lock();
        if st.speculation.context_id() == Some(id) {
            self.invalidate_speculation(&mut st);
            self.publish_answer(&st);
            return;
        }
        let selected = |intent: &PendingIntent| {
            intent
                .text_context
                .as_ref()
                .is_some_and(|saved| saved.id == id)
        };
        if let Some(intent) = st.pending.as_mut().filter(|intent| selected(intent)) {
            // A repeated request still waiting for the provider takes the
            // corrected conversation when its turn comes.
            intent.text_context = None;
            self.conversation
                .lock()
                .discard_suggestions(self.session_epoch);
            return;
        }
        if st.answer_context_id != Some(id)
            && !st
                .retry
                .as_ref()
                .is_some_and(|retry| selected(&retry.intent))
        {
            return;
        }
        if let Some(identity) = st.foreground().map(|answer| answer.identity) {
            self.trace(
                DiagnosticName::ContextInvalidated,
                identity,
                DiagnosticLevel::Warning,
                &[(DiagnosticField::ContextId, DiagnosticValue::id(id))],
                None,
            );
        }
        self.conversation
            .lock()
            .discard_suggestions(self.session_epoch);
        if Self::awaits_deliberate_answer(&st) {
            self.renew_or_explain(&mut st);
            return;
        }
        if Self::failed_without_text(&st) {
            // Nothing on screen came from the old words. The reason and the
            // offer to ask again stand, now about the corrected conversation.
            st.answer_context_id = None;
            if let Some(retry) = st.retry.as_mut() {
                retry.intent.text_context = None;
            }
            return;
        }
        self.invalidate_foreground(&mut st, false);
        st.retry = None;
        st.diagnostics.status =
            "Selected conversation was corrected · request an updated answer".to_string();
        self.publish_answer(&st);
    }

    pub(super) fn prepare_context(
        &self,
        intent: &mut PendingIntent,
        identity: GenerationIdentity,
    ) -> Result<(ContextSnapshot, Uuid), RunError> {
        // Profile selection can be expensive. Work on a copy outside either lock,
        // then check the fence again before recording the selected segments.
        let (mut config, profile) = {
            let st = self.state.lock();
            if !Self::accepts_locked(&st, self.session_epoch, identity) {
                return Err(RunError::Cancelled);
            }
            // Reserve image space before selecting transcript or profile text.
            // Consent is checked again during capture and transport admission.
            intent.visual.check(&st.screen)?;
            let input_limit = if intent.visual.is_requested() {
                self.provider.visual_input_token_limit(intent.detailed)
            } else {
                self.provider.input_token_limit(intent.detailed)
            };
            let mut config = st.context_config.clone();
            config.task = intent.task;
            config.live_speech = intent.live_speech();
            config.maximum_input_tokens = config.maximum_input_tokens.min(input_limit);
            if intent.expanded {
                config.maximum_input_tokens = config
                    .maximum_input_tokens
                    .saturating_sub(DETAILED_INSTRUCTION.len());
            }
            if intent.detailed {
                config.output_reserve = st.options.detailed_output_tokens;
            }
            let profile = st
                .profile
                .as_ref()
                .filter(|_| intent.text_context.is_none())
                .cloned();
            (config, profile)
        };
        let mut profile_limited = false;
        if let Some(profile) = profile {
            let selection = profile.selected_context(&intent.question.text, 2_000);
            profile_limited = selection.is_limited();
            config.selected_profile = selection.text;
        }

        let (snapshot, context_id) = {
            let mut st = self.state.lock();
            if !Self::accepts_locked(&st, self.session_epoch, identity) {
                return Err(RunError::Cancelled);
            }
            let mut conversation = self.conversation.lock();
            if intent.text_context.is_none()
                && intent.about_detected_question()
                && !still_asked(&conversation, &intent.question)
            {
                // The conversation took a correction that is still on its way
                // to `question_invalidated`. A context built around the old
                // wording would look current and answer it.
                intent.ask_about_conversation();
                if let Some(attempt) = st
                    .retry
                    .as_mut()
                    .filter(|attempt| attempt.generation == identity.generation_id)
                {
                    attempt.intent.question = intent.question.clone();
                }
                Self::begin_presentation(&mut st, identity, intent.question.clone());
            }
            let (snapshot, context_id, limited) = if let Some(saved) = &intent.text_context {
                (saved.snapshot.clone(), saved.id, saved.limited)
            } else {
                let (mut snapshot, id) = if intent.speculative {
                    conversation.context_for_speculation(intent.question.clone(), &config)
                } else {
                    conversation.context_for_generation(intent.question.clone(), &config)
                }
                .map_err(|error| match intent.renews {
                    // There was a conversation when the answer was asked for.
                    Some(_) if error == freely_core::insufficient_conversation_context() => {
                        RunError::ConversationChanged
                    }
                    _ => RunError::Core(error),
                })?;
                if intent.lost_its_subject(&snapshot) {
                    return Err(RunError::ConversationChanged);
                }
                if intent.expanded {
                    snapshot.trusted_instructions.push_str(DETAILED_INSTRUCTION);
                    snapshot.estimated_tokens += DETAILED_INSTRUCTION.len();
                }
                let limited = !snapshot.limitations.is_empty() || profile_limited;
                if !intent.visual.is_requested() {
                    let saved = Arc::new(TextContext {
                        id,
                        snapshot: snapshot.clone(),
                        limited,
                    });
                    if intent.speculative {
                        st.speculation.save_context(saved);
                    } else if let Some(attempt) = st
                        .retry
                        .as_mut()
                        .filter(|attempt| attempt.generation == identity.generation_id)
                    {
                        attempt.intent.text_context = Some(saved);
                    }
                }
                (snapshot, id, limited)
            };
            if !intent.speculative {
                st.answer_context_id = Some(context_id);
            }
            st.active_question_end =
                if !intent.manual && intent.question.source == Some(AudioSource::SystemAudio) {
                    conversation
                        .current_update()
                        .turns
                        .iter()
                        .filter(|t| intent.question.supporting_turn_ids.contains(&t.id))
                        .map(|t| t.end_time)
                        .reduce(f64::max)
                } else {
                    None
                };
            st.diagnostics.input_estimate = snapshot.estimated_tokens;
            st.diagnostics.context_limited = limited;
            (snapshot, context_id)
        };

        self.trace(
            DiagnosticName::ContextPrepared,
            identity,
            DiagnosticLevel::Info,
            &[
                (DiagnosticField::ContextId, DiagnosticValue::id(context_id)),
                (
                    DiagnosticField::Revision,
                    DiagnosticValue::int(snapshot.revision),
                ),
                (
                    DiagnosticField::InputTokens,
                    DiagnosticValue::int(snapshot.estimated_tokens),
                ),
            ],
            None,
        );
        Ok((snapshot, context_id))
    }

    pub(super) fn record_suggestion(
        &self,
        st: &GenerationState,
        identity: GenerationIdentity,
        conversation: &mut ConversationEngine,
    ) {
        let answer = st
            .presentation
            .latest_replacement()
            .or_else(|| st.presentation.displayed());
        // Help with a question outlives its first wording. A later question
        // under the same name must not take that answer for its own.
        if let Some(answer) = answer.filter(|answer| {
            answer.identity == identity
                && answer.lifecycle == AnswerLifecycle::Completed
                && (answer.question.trigger_reason == QuestionTrigger::Manual
                    || still_asked(conversation, &answer.question))
        }) {
            conversation.record_suggestion(
                answer.question.clone(),
                &answer.text,
                self.session_epoch,
            );
        }
    }
}
