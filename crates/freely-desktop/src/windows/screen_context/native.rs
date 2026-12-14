//! Staging and confirming a picker selection on Windows.

mod capture;
mod png;
mod source;

use crate::screen_context::Review;
pub use source::ReviewedAutomaticScope;

use self::capture::CaptureWorkers;
use self::source::{
    crop_coordinates, OwnedAutomaticSource, ReviewedSource, ScreenSource, Selection,
};
use super::{automatic::OwnedAutomaticCapture, limits::PREVIEW_LIFETIME};
use freely_app::ScreenSelection;
use freely_core::{QuestionId, ScreenContextMode, VisualSnapshotId};
use freely_llm::ImageAdmission;
use freely_platform_win::screen_capture::ScreenCaptureError;
pub use freely_platform_win::screen_capture::{
    pick_screen_source, ScreenCrop, ScreenSize, WindowsScreenSource,
};
use freely_storage::ApiAnswerSettings;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub use crate::screen_context::{ScreenContextError, ScreenContextRecipient};

#[derive(Clone)]
pub struct ScreenPreview {
    pub id: VisualSnapshotId,
    pub recipient: ScreenContextRecipient,
    pub selection: ScreenSelection,
    /// Original full-source extent in physical pixels, including for a crop.
    pub source_size: ScreenSize,
    pub width: usize,
    pub height: usize,
    pub png: Arc<[u8]>,
}

impl ScreenContextError {
    /// The picker scope must be replaced for these failures. Other failures can
    /// be transient, such as cancellation of a single generation.
    pub fn invalidates_source(&self) -> bool {
        matches!(
            self,
            Self::Native(
                ScreenCaptureError::SourceUnavailable
                    | ScreenCaptureError::SourceResized
                    | ScreenCaptureError::InvalidCrop
                    | ScreenCaptureError::AccessDenied
            )
        )
    }
}

struct OwnedAutomaticApproval(Arc<OwnedAutomaticCapture>);

impl Drop for OwnedAutomaticApproval {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct StagedPreview {
    frame: ScreenPreview,
    expires_at: Instant,
    owned_question: Option<QuestionId>,
}

enum Approval {
    OneFrame(Box<StagedPreview>),
    Automatic,
    OwnedAutomatic(OwnedAutomaticApproval),
}

impl Approval {
    fn mode(&self) -> ScreenContextMode {
        match self {
            Self::OneFrame(_) => ScreenContextMode::Manual,
            Self::Automatic | Self::OwnedAutomatic(_) => ScreenContextMode::Automatic,
        }
    }
}

#[derive(Default)]
struct State {
    mode: ScreenContextMode,
    selected: Option<Selection>,
    committed: bool,
    source_lost: bool,
    revision: u64,
    review: Review<StagedPreview, Approval>,
}

impl State {
    fn selection(&self) -> Result<&Selection, ScreenContextError> {
        self.selected
            .as_ref()
            .filter(|_| self.committed)
            .ok_or(ScreenContextError::SelectionRequired)
    }
}

pub struct WindowsScreenContext {
    recipient: Option<ScreenContextRecipient>,
    state: Mutex<State>,
    revisions: watch::Sender<u64>,
    capture_workers: watch::Sender<CaptureWorkers>,
}

impl WindowsScreenContext {
    /// Build with the same frozen settings used by the meeting's answer provider.
    pub fn new(settings: Option<&ApiAnswerSettings>) -> Self {
        let recipient = settings.and_then(ScreenContextRecipient::verified);
        Self {
            recipient,
            state: Mutex::default(),
            revisions: watch::channel(0).0,
            capture_workers: watch::channel(CaptureWorkers::Running(0)).0,
        }
    }

    pub fn recipient(&self) -> Option<&ScreenContextRecipient> {
        self.recipient.as_ref()
    }

    /// Stages a picker-granted source and revokes any earlier scope. Commit the
    /// returned scope through the meeting coordinator before requesting a preview.
    pub fn select_source(
        &self,
        source: WindowsScreenSource,
        crop: Option<ScreenCrop>,
    ) -> Result<ScreenSelection, ScreenContextError> {
        self.stage_source(Arc::new(source), crop)
    }

    fn stage_source(
        &self,
        source: Arc<dyn ScreenSource>,
        crop: Option<ScreenCrop>,
    ) -> Result<ScreenSelection, ScreenContextError> {
        let mut state = self.state.lock();
        self.reset(&mut state);
        self.recipient()
            .ok_or(ScreenContextError::RecipientUnavailable)?;
        if !source.is_available() {
            return Err(ScreenCaptureError::SourceUnavailable.into());
        }
        let scope = ScreenSelection {
            source_id: VisualSnapshotId::new().raw_value().to_string(),
            display_crop: crop.map(crop_coordinates).transpose()?,
        };
        state.selected = Some(Selection {
            source,
            scope: scope.clone(),
            crop,
        });
        Ok(scope)
    }

    pub async fn preview(&self) -> Result<ScreenPreview, ScreenContextError> {
        let recipient = self
            .recipient()
            .cloned()
            .ok_or(ScreenContextError::RecipientUnavailable)?;
        let id = VisualSnapshotId::new();
        let (selection, revision) = {
            let mut state = self.state.lock();
            if state.mode != ScreenContextMode::Off {
                return Err(ScreenContextError::ContextStillEnabled);
            }
            if matches!(state.review, Review::Preparing(_)) {
                return Err(ScreenContextError::PreviewInProgress);
            }
            let selection = self.current_selection(&mut state)?.clone();
            state.review = Review::Preparing(id);
            (selection, state.revision)
        };
        let _lease = PreviewLease { context: self, id };
        let (source_size, encoded) = self
            .await_current(
                revision,
                selection.capture(self.reserve_still_capture(revision)?),
            )
            .await?;
        let frame = ScreenPreview {
            id,
            recipient,
            selection: selection.scope,
            source_size,
            width: encoded.width,
            height: encoded.height,
            png: encoded.png.into(),
        };
        let mut state = self.state.lock();
        if state.revision != revision
            || !matches!(state.review, Review::Preparing(active) if active == id)
        {
            return Err(ScreenContextError::Stale);
        }
        self.current_selection(&mut state)?;
        state.review = Review::Ready(StagedPreview {
            frame: frame.clone(),
            expires_at: Instant::now() + PREVIEW_LIFETIME,
            owned_question: None,
        });
        Ok(frame)
    }

    pub fn is_preview_current(&self, id: VisualSnapshotId) -> bool {
        let state = self.state.lock();
        state.mode == ScreenContextMode::Off
            && state
                .selection()
                .is_ok_and(|source| source.source.is_available())
            && state.review.ready().is_some_and(|preview| {
                preview.frame.id == id && Instant::now() < preview.expires_at
            })
    }

    pub fn expire_preview(&self) -> bool {
        let mut state = self.state.lock();
        if state
            .review
            .ready()
            .is_some_and(|preview| Instant::now() >= preview.expires_at)
        {
            self.advance_revision(&mut state);
            true
        } else {
            false
        }
    }

    pub fn discard_preview(&self) {
        let mut state = self.state.lock();
        if state.mode == ScreenContextMode::Off {
            state.review = Review::Idle;
            self.advance_revision(&mut state);
        }
    }

    /// Serialize confirmation, committing Manual, and submitting the question.
    pub fn confirm_one_frame(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        self.confirm(id, recipient, |preview| {
            Approval::OneFrame(Box::new(preview))
        })
    }

    /// Explicitly approve fresh automatic captures of this exact scope and route.
    pub fn confirm_automatic(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        self.confirm(id, recipient, |_| Approval::Automatic)
    }

    /// Move the exact reviewed frame to the authenticated meeting owner.
    /// No local capture authorization is created.
    pub fn take_reviewed_frame(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<(ScreenPreview, Duration), ScreenContextError> {
        let preview = self.take_reviewed_preview(&mut self.state.lock(), id, recipient)?;
        let remaining = preview
            .expires_at
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(ScreenContextError::ConfirmationRequired)?;
        Ok((preview.frame, remaining))
    }

    /// Consume an explicit automatic review for the exact current picker item.
    /// Unlike a one-frame transfer this retains only the approved scope.
    pub fn take_reviewed_automatic_scope(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<ReviewedAutomaticScope, ScreenContextError> {
        let mut state = self.state.lock();
        let reviewed = self.take_reviewed_preview(&mut state, id, recipient)?;
        let selection = self.current_selection(&mut state)?.clone();
        ReviewedAutomaticScope::new(
            reviewed,
            selection,
            state.revision,
            self.capture_admission(state.revision),
        )
    }

    pub(crate) fn stage_owned_frame(
        &self,
        preview: ScreenPreview,
        remaining: Duration,
        available: ImageAdmission,
        upload: ImageAdmission,
    ) -> Result<ScreenSelection, ScreenContextError> {
        self.require_recipient(&preview.recipient)?;
        if remaining.is_zero() || remaining > PREVIEW_LIFETIME {
            return Err(ScreenContextError::ConfirmationRequired);
        }
        let expires_at = Instant::now() + remaining;
        let source = Arc::new(ReviewedSource { available, upload });
        let mut state = self.state.lock();
        if !source.is_available() {
            return Err(ScreenContextError::Stale);
        }
        self.reset(&mut state);
        // Each transfer retires the previous coordinator selection, even if
        // the panel sends a fresh review of the same native source.
        let scope = ScreenSelection {
            source_id: VisualSnapshotId::new().raw_value().to_string(),
            display_crop: preview.selection.display_crop,
        };
        state.selected = Some(Selection {
            source,
            scope: scope.clone(),
            crop: None,
        });
        state.review = Review::Approved(Approval::OneFrame(Box::new(StagedPreview {
            owned_question: Some(QuestionId::from_uuid(preview.id.raw_value())),
            frame: preview,
            expires_at,
        })));
        Ok(scope)
    }

    /// Stage consent received from the owner of the exact picker scope.
    /// The coordinator must commit the selection and then Automatic mode.
    pub fn stage_owned_automatic(
        &self,
        recipient: &ScreenContextRecipient,
        approved: ScreenSelection,
        broker: Arc<OwnedAutomaticCapture>,
    ) -> Result<ScreenSelection, ScreenContextError> {
        self.require_recipient(recipient)?;
        let source_id = approved
            .source_id
            .parse::<uuid::Uuid>()
            .map_err(|_| ScreenContextError::ConfirmationRequired)?;
        if source_id.is_nil() || broker.grant().raw_value().is_nil() {
            return Err(ScreenContextError::ConfirmationRequired);
        }
        if approved.display_crop.is_some_and(|[x, y, width, height]| {
            x < 0
                || y < 0
                || width < 8
                || height < 8
                || x.checked_add(width).is_none()
                || y.checked_add(height).is_none()
        }) {
            return Err(ScreenCaptureError::InvalidCrop.into());
        }

        let mut state = self.state.lock();
        if !broker.is_available()
            || matches!(state.review.approval(), Some(Approval::OwnedAutomatic(current))
                if current.0.grant() == broker.grant())
        {
            return Err(ScreenContextError::Stale);
        }
        self.reset(&mut state);
        // The authenticated grant identifies the panel's approved source and
        // crop. Use its fresh identity for the child coordinator selection.
        let scope = ScreenSelection {
            source_id: broker.grant().raw_value().to_string(),
            display_crop: approved.display_crop,
        };
        state.selected = Some(Selection {
            source: Arc::new(OwnedAutomaticSource(Arc::clone(&broker))),
            scope: scope.clone(),
            crop: None,
        });
        state.review = Review::Approved(Approval::OwnedAutomatic(OwnedAutomaticApproval(broker)));
        Ok(scope)
    }

    fn confirm(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
        approve: impl FnOnce(StagedPreview) -> Approval,
    ) -> Result<(), ScreenContextError> {
        let mut state = self.state.lock();
        let preview = self.take_reviewed_preview(&mut state, id, recipient)?;
        state.review = Review::Approved(approve(preview));
        Ok(())
    }

    fn require_recipient(
        &self,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        ScreenContextRecipient::require(self.recipient(), recipient)
    }

    fn take_reviewed_preview(
        &self,
        state: &mut State,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<StagedPreview, ScreenContextError> {
        self.require_recipient(recipient)?;
        if state.mode != ScreenContextMode::Off {
            return Err(ScreenContextError::ContextStillEnabled);
        }
        self.current_selection(state)?;
        let preview = state
            .review
            .ready()
            .filter(|preview| preview.frame.id == id)
            .ok_or(ScreenContextError::ConfirmationRequired)?;
        if Instant::now() >= preview.expires_at {
            self.advance_revision(state);
            return Err(ScreenContextError::ConfirmationRequired);
        }
        state.review.take_ready()
    }

    /// Check the native closure flag without grabbing pixels. If this reports
    /// source loss, clear the corresponding coordinator selection.
    pub fn refresh_source_availability(&self) -> Result<(), ScreenContextError> {
        let mut state = self.state.lock();
        self.check_source(&mut state)
    }

    fn check_source(&self, state: &mut State) -> Result<(), ScreenContextError> {
        if state
            .selected
            .as_ref()
            .is_some_and(|selected| !selected.source.is_available())
        {
            self.lose_source(state);
        }
        if state.source_lost {
            return Err(ScreenCaptureError::SourceUnavailable.into());
        }
        Ok(())
    }

    fn current_selection<'a>(
        &self,
        state: &'a mut State,
    ) -> Result<&'a Selection, ScreenContextError> {
        self.check_source(state)?;
        state.selection()
    }

    fn reset(&self, state: &mut State) {
        state.mode = ScreenContextMode::Off;
        state.selected = None;
        state.committed = false;
        state.source_lost = false;
        state.review = Review::Idle;
        self.advance_revision(state);
    }

    fn lose_source(&self, state: &mut State) {
        self.reset(state);
        state.source_lost = true;
    }

    fn advance_revision(&self, state: &mut State) {
        state.review.discard_pending();
        state.revision = state.revision.wrapping_add(1);
        self.revisions.send_replace(state.revision);
    }
}

struct PreviewLease<'a> {
    context: &'a WindowsScreenContext,
    id: VisualSnapshotId,
}

impl Drop for PreviewLease<'_> {
    fn drop(&mut self) {
        let mut state = self.context.state.lock();
        state.review.cancel_if_preparing(self.id);
    }
}

#[cfg(test)]
mod tests;
