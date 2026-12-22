//! Bind reviewed pixels or a revocable automatic scope to the coordinator's
//! current consent revision. The child never opens the native screen picker.

use super::Meeting;
use crate::windows_screen_context::automatic::OwnedAutomaticCapture;
use crate::windows_screen_context::{
    ScreenContextError, ScreenContextRecipient, ScreenCrop, ScreenPreview, WindowsScreenSource,
};
use freely_app::{ScreenIntentToken, ScreenSelection};
use freely_core::{
    GenerationId, ScreenContextMode, SessionEpoch, SessionId, SessionPhase, VisualSnapshotId,
};
use freely_llm::ImageAdmission;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;

#[derive(Clone, Copy)]
pub enum ScreenApproval<'a> {
    Question(&'a str),
    Retry(GenerationId),
    Automatic,
}

impl Meeting {
    pub fn select_screen(
        &self,
        source: WindowsScreenSource,
        crop: Option<ScreenCrop>,
        runtime: &Handle,
    ) -> Result<(), ScreenContextError> {
        if !self.power.ready() {
            return Err(ScreenContextError::Stale);
        }
        let _runtime = runtime.enter();
        self.review_screen(runtime);
        let scope = self.screen.select_source(source, crop)?;
        let intent = self.coordinator.prepare_screen_review(Some(scope));
        if !self.coordinator.commit_screen_intent(intent) {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        Ok(())
    }

    pub fn confirm_screen(
        &self,
        preview: &ScreenPreview,
        approval: ScreenApproval<'_>,
        runtime: &Handle,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if !self.screen_request_ready() {
            return Err(ScreenContextError::Stale);
        }
        if matches!(approval, ScreenApproval::Retry(generation) if !self.can_retry_screen(generation))
        {
            return Err(ScreenContextError::Stale);
        }
        let mode = match approval {
            ScreenApproval::Question(_) | ScreenApproval::Retry(_) => {
                self.screen
                    .confirm_one_frame(preview.id, &preview.recipient)?;
                ScreenContextMode::Manual
            }
            ScreenApproval::Automatic => {
                self.screen
                    .confirm_automatic(preview.id, &preview.recipient)?;
                ScreenContextMode::Automatic
            }
        };
        let intent = self.coordinator.prepare_screen_consent(mode);
        if !self.coordinator.commit_screen_intent(intent) {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        match approval {
            ScreenApproval::Question(question) => {
                self.coordinator.answer_now(question, true, false)
            }
            ScreenApproval::Retry(generation) => {
                if !self.coordinator.retry_answer(generation, Some(intent)) {
                    self.revoke_screen(runtime);
                    return Err(ScreenContextError::Stale);
                }
            }
            ScreenApproval::Automatic => {}
        }
        Ok(())
    }

    /// Apply one reviewed panel frame to the frozen child route and ask with it.
    pub fn submit_owned_screen_question(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
        question: &str,
        runtime: &Handle,
    ) -> Result<(), ScreenContextError> {
        self.submit_owned_screen_review(
            preview,
            remaining,
            available,
            upload,
            runtime,
            |reviewed, _| {
                self.coordinator
                    .answer_reviewed_screen_question(question, reviewed)
            },
        )
    }

    /// Apply a new reviewed frame to the exact interrupted visual generation.
    pub fn submit_owned_screen_retry(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
        generation: GenerationId,
        runtime: &Handle,
    ) -> Result<(), ScreenContextError> {
        if !self.can_retry_screen(generation) {
            return Err(ScreenContextError::Stale);
        }
        self.submit_owned_screen_review(
            preview,
            remaining,
            available,
            upload,
            runtime,
            |reviewed, consent| {
                self.coordinator
                    .retry_reviewed_screen_answer(generation, consent, reviewed)
            },
        )
    }

    fn submit_owned_screen_review(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
        runtime: &Handle,
        submit: impl FnOnce(VisualSnapshotId, ScreenIntentToken) -> bool,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if !self.screen_request_ready() || !upload() {
            return Err(ScreenContextError::Stale);
        }
        let reviewed = preview.id;
        let scope = self.screen.stage_owned_frame(
            preview,
            remaining,
            Arc::clone(&available),
            Arc::clone(&upload),
        )?;
        let selection = self.coordinator.prepare_screen_review(Some(scope));
        if !self.coordinator.commit_screen_intent(selection) {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        let consent = self
            .coordinator
            .prepare_screen_consent(ScreenContextMode::Manual);
        if !self.coordinator.commit_screen_intent(consent)
            || !self.screen_request_ready()
            || !available()
            || !upload()
            || !submit(reviewed, consent)
        {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        Ok(())
    }

    pub fn owned_automatic_epoch(&self, session: SessionId) -> Option<SessionEpoch> {
        if !self.power.ready() {
            return None;
        }
        self.coordinator.screen_session_epoch(session)
    }

    pub fn enable_owned_automatic(
        &self,
        session: SessionId,
        epoch: SessionEpoch,
        recipient: &ScreenContextRecipient,
        approved: ScreenSelection,
        broker: &Arc<OwnedAutomaticCapture>,
        runtime: &Handle,
    ) -> Result<(), ScreenContextError> {
        let _runtime = runtime.enter();
        if self.owned_automatic_epoch(session) != Some(epoch) {
            return Err(ScreenContextError::Stale);
        }
        let scope = self
            .screen
            .stage_owned_automatic(recipient, approved, Arc::clone(broker))?;
        if !self
            .coordinator
            .commit_owned_automatic_screen(session, epoch, scope)
            || self.owned_automatic_epoch(session) != Some(epoch)
            || !broker.is_available()
        {
            self.revoke_screen(runtime);
            return Err(ScreenContextError::Stale);
        }
        Ok(())
    }

    fn screen_request_ready(&self) -> bool {
        self.power.ready()
            && matches!(
                self.coordinator.phase(),
                SessionPhase::Running | SessionPhase::Recovering
            )
    }

    /// Give up the picture under review and an answer still being written
    /// from one. Finished answers from approved pictures stay. Turning
    /// automatic pictures off takes back everything they showed.
    pub fn review_screen(&self, runtime: &Handle) {
        let _runtime = runtime.enter();
        let intent = self.coordinator.prepare_screen_review(None);
        self.coordinator.commit_screen_intent(intent);
    }

    /// Withdraw screen context together with everything pictures showed.
    pub fn revoke_screen(&self, runtime: &Handle) {
        let _runtime = runtime.enter();
        self.coordinator.set_screen_mode(ScreenContextMode::Off);
        self.coordinator.select_screen(None);
    }

    pub fn can_retry_screen(&self, generation: GenerationId) -> bool {
        self.power.ready()
            && self.screen.recipient().is_some()
            && self.coordinator.can_retry_answer_with_screen(generation)
    }
}
