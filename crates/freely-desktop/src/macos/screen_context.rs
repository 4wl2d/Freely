//! Keeps a preview and its approval in the capture process. The panel gets
//! pixels to display and an opaque token to confirm. It cannot replace pixels.

use freely_app::{CapturedVisualFrame, ScreenCapturing, ScreenSelection};
use freely_core::{ScreenContextMode, VisualSnapshotId};
use freely_platform_mac::screen_capture::{
    capture_still, capture_still_bounded, verify_screen_selection, ScreenCaptureError,
    ScreenCaptureSelection, ScreenFrame, ScreenGeometry,
};
use parking_lot::Mutex;
use std::{future::Future, pin::Pin, sync::Arc, time::Instant};
use tokio::sync::watch;

use crate::screen_context::{Review, PREVIEW_LIFETIME};
pub use crate::screen_context::{ScreenContextError, ScreenContextRecipient};

#[derive(Clone)]
pub struct ScreenPreview {
    pub id: VisualSnapshotId,
    pub recipient: ScreenContextRecipient,
    pub selection: ScreenSelection,
    pub width: usize,
    pub height: usize,
    pub png: Arc<[u8]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenSourceLoss {
    pub selection: ScreenSelection,
    pub error: ScreenCaptureError,
    revision: u64,
}

struct StagedPreview {
    frame: ScreenPreview,
    geometry: ScreenGeometry,
    expires_at: Instant,
}

enum Approval {
    OneFrame(StagedPreview),
    Automatic(ScreenGeometry),
}

impl Approval {
    fn mode(&self) -> ScreenContextMode {
        match self {
            Self::OneFrame(_) => ScreenContextMode::Manual,
            Self::Automatic(_) => ScreenContextMode::Automatic,
        }
    }
}

#[derive(Default)]
struct State {
    mode: ScreenContextMode,
    selection: Option<ScreenSelection>,
    revision: u64,
    review: Review<StagedPreview, Approval>,
}

impl State {
    fn reviewed_selection(&self) -> Result<ScreenCaptureSelection, ScreenContextError> {
        let mut native = native_selection(self.selection()?)?;
        native.reviewed_geometry = match self.review.approval() {
            Some(Approval::OneFrame(preview)) => Some(preview.geometry),
            Some(Approval::Automatic(geometry)) => Some(*geometry),
            None => self.review.ready().map(|preview| preview.geometry),
        };
        Ok(native)
    }

    fn selection(&self) -> Result<&ScreenSelection, ScreenContextError> {
        self.selection
            .as_ref()
            .ok_or(ScreenContextError::SelectionRequired)
    }
}

pub struct MacScreenContext {
    recipient: Option<ScreenContextRecipient>,
    state: Mutex<State>,
    revisions: watch::Sender<u64>,
    losses: watch::Sender<Option<ScreenSourceLoss>>,
}

impl MacScreenContext {
    pub fn new(recipient: Option<ScreenContextRecipient>) -> Self {
        Self {
            recipient: recipient.filter(|route| {
                !route.connection_id.is_empty()
                    && !route.provider_label.is_empty()
                    && !route.model_id.is_empty()
            }),
            state: Mutex::default(),
            revisions: watch::channel(0).0,
            losses: watch::channel(None).0,
        }
    }

    pub fn recipient(&self) -> Option<&ScreenContextRecipient> {
        self.recipient.as_ref()
    }

    /// Call after revoking any prior mode and committing the chosen selection.
    /// The returned pixels remain local until a matching approval is consumed.
    pub async fn preview(&self) -> Result<ScreenPreview, ScreenContextError> {
        self.preview_with(capture_still).await
    }

    pub async fn preview_bounded(
        &self,
        max_png_bytes: usize,
    ) -> Result<ScreenPreview, ScreenContextError> {
        self.preview_with(|selection| capture_still_bounded(selection, max_png_bytes))
            .await
    }

    pub fn expire_preview(&self) -> bool {
        let mut state = self.state.lock();
        if state
            .review
            .ready()
            .is_some_and(|preview| Instant::now() >= preview.expires_at)
        {
            self.advance_revision_locked(&mut state);
            true
        } else {
            false
        }
    }

    async fn preview_with<F>(
        &self,
        load: impl FnOnce(ScreenCaptureSelection) -> F,
    ) -> Result<ScreenPreview, ScreenContextError>
    where
        F: Future<Output = Result<ScreenFrame, ScreenCaptureError>>,
    {
        let recipient = self
            .recipient
            .clone()
            .ok_or(ScreenContextError::RecipientUnavailable)?;
        let id = VisualSnapshotId::new();
        let (selection, native, revision) = {
            let mut state = self.state.lock();
            if state.mode != ScreenContextMode::Off {
                return Err(ScreenContextError::ContextStillEnabled);
            }
            if matches!(state.review, Review::Preparing(_)) {
                return Err(ScreenContextError::PreviewInProgress);
            }
            let selection = state.selection()?.clone();
            let native = native_selection(&selection)?;
            state.review = Review::Preparing(id);
            (selection, native, state.revision)
        };
        let lease = PreviewLease { context: self, id };
        let frame = self.await_current(revision, load(native)).await?;
        let preview = ScreenPreview {
            id,
            recipient,
            selection,
            width: frame.width,
            height: frame.height,
            png: frame.png.into(),
        };
        {
            let mut state = self.state.lock();
            if state.revision != revision
                || !matches!(state.review, Review::Preparing(active) if active == id)
            {
                return Err(ScreenContextError::Stale);
            }
            state.review = Review::Ready(StagedPreview {
                frame: preview.clone(),
                geometry: frame.source_geometry,
                expires_at: Instant::now() + PREVIEW_LIFETIME,
            });
        }
        drop(lease);
        Ok(preview)
    }

    /// Clears an unfinished, displayed, or approved preview while the mode is off.
    pub fn discard_preview(&self) {
        let mut state = self.state.lock();
        if state.mode == ScreenContextMode::Off {
            state.review = Review::Idle;
            self.advance_revision_locked(&mut state);
        }
    }

    /// Serialize this with committing Manual and submitting the confirmed question.
    pub fn confirm_one_frame(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        self.confirm_preview(id, recipient, Approval::OneFrame)
    }

    /// Call only for an explicit automatic-mode action. The preview is discarded
    /// and a later automatic request will take a fresh frame of this selection.
    pub fn confirm_automatic(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        self.confirm_preview(id, recipient, |preview| {
            Approval::Automatic(preview.geometry)
        })
    }

    fn confirm_preview(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
        approve: impl FnOnce(StagedPreview) -> Approval,
    ) -> Result<(), ScreenContextError> {
        ScreenContextRecipient::require(self.recipient(), recipient)?;
        let mut state = self.state.lock();
        if state.mode != ScreenContextMode::Off {
            return Err(ScreenContextError::ContextStillEnabled);
        }
        let Some(preview) = state
            .review
            .ready()
            .filter(|preview| preview.frame.id == id)
        else {
            return Err(ScreenContextError::ConfirmationRequired);
        };
        if Instant::now() >= preview.expires_at {
            state.review = Review::Idle;
            return Err(ScreenContextError::ConfirmationRequired);
        }
        let preview = state.review.take_ready()?;
        state.review = Review::Approved(approve(preview));
        Ok(())
    }

    pub fn source_losses(&self) -> watch::Receiver<Option<ScreenSourceLoss>> {
        self.losses.subscribe()
    }

    /// Check before clearing the coordinator selection in the serialized service.
    /// Clone the watch value before calling this method.
    pub fn is_current_loss(&self, loss: &ScreenSourceLoss) -> bool {
        let state = self.state.lock();
        state.revision == loss.revision && state.selection.is_none()
    }

    /// Opt-in source monitor for an open preview or active consent. This never
    /// fetches pixels and does no native work while screen context is unused.
    pub async fn refresh_source_availability(&self) -> Result<(), ScreenContextError> {
        let (native, revision) = {
            let state = self.state.lock();
            if state.mode == ScreenContextMode::Off
                && state.review.ready().is_none()
                && state.review.approval().is_none()
            {
                return Ok(());
            }
            (state.reviewed_selection()?, state.revision)
        };
        self.await_current(revision, verify_screen_selection(native))
            .await
    }

    async fn capture_with<Capture, Verify>(
        &self,
        manual: bool,
        capture: impl FnOnce(ScreenCaptureSelection) -> Capture,
        verify: impl FnOnce(ScreenCaptureSelection) -> Verify,
    ) -> Result<CapturedVisualFrame, ScreenContextError>
    where
        Capture: Future<Output = Result<ScreenFrame, ScreenCaptureError>>,
        Verify: Future<Output = Result<(), ScreenCaptureError>>,
    {
        let (native, revision, preview) = {
            let mut state = self.state.lock();
            if state.mode == ScreenContextMode::Off {
                return Err(ScreenContextError::ContextOff);
            }
            let native = state.reviewed_selection()?;
            let preview = match state.mode {
                ScreenContextMode::Manual if manual => match std::mem::take(&mut state.review) {
                    Review::Approved(Approval::OneFrame(preview))
                        if Instant::now() < preview.expires_at =>
                    {
                        Some(preview)
                    }
                    _ => return Err(ScreenContextError::ConfirmationRequired),
                },
                ScreenContextMode::Automatic
                    if matches!(state.review, Review::Approved(Approval::Automatic(_))) =>
                {
                    None
                }
                _ => return Err(ScreenContextError::ConfirmationRequired),
            };
            (native, state.revision, preview)
        };
        let frame = if let Some(preview) = preview {
            self.await_current(revision, verify(native)).await?;
            if Instant::now() >= preview.expires_at {
                return Err(ScreenContextError::ConfirmationRequired);
            }
            ScreenFrame {
                source_geometry: preview.geometry,
                png: preview.frame.png.to_vec(),
                width: preview.frame.width,
                height: preview.frame.height,
            }
        } else {
            self.await_current(revision, capture(native)).await?
        };
        Ok(CapturedVisualFrame {
            png: frame.png,
            width: frame.width,
            height: frame.height,
            selection_revision: revision,
        })
    }

    async fn await_current<T>(
        &self,
        revision: u64,
        operation: impl Future<Output = Result<T, ScreenCaptureError>>,
    ) -> Result<T, ScreenContextError> {
        let mut revisions = self.revisions.subscribe();
        let result = tokio::select! {
            biased;
            _ = revisions.wait_for(|current| *current != revision) => {
                return Err(ScreenContextError::Stale);
            }
            result = operation => result,
        };
        if self.state.lock().revision != revision {
            return Err(ScreenContextError::Stale);
        }
        if let Err(
            error @ (ScreenCaptureError::SourceUnavailable
            | ScreenCaptureError::PermissionRequired
            | ScreenCaptureError::InvalidRegion),
        ) = result
        {
            self.report_source_loss(revision, error);
        }
        result.map_err(Into::into)
    }

    fn report_source_loss(&self, revision: u64, error: ScreenCaptureError) {
        let event = {
            let mut state = self.state.lock();
            if state.revision != revision {
                return;
            }
            let Some(selection) = state.selection.take() else {
                return;
            };
            state.mode = ScreenContextMode::Off;
            state.review = Review::Idle;
            self.advance_revision_locked(&mut state);
            ScreenSourceLoss {
                selection,
                error,
                revision: state.revision,
            }
        };
        self.losses.send_if_modified(|previous| {
            if previous
                .as_ref()
                .is_some_and(|last| last.revision >= event.revision)
            {
                return false;
            }
            *previous = Some(event);
            true
        });
    }

    fn advance_revision_locked(&self, state: &mut State) {
        state.review.discard_pending();
        state.revision = state.revision.wrapping_add(1);
        self.revisions.send_replace(state.revision);
    }
}

impl ScreenCapturing for MacScreenContext {
    fn configure(&self, mode: ScreenContextMode, selection: Option<ScreenSelection>) {
        let mut state = self.state.lock();
        if state.selection != selection {
            state.selection = selection;
            state.mode = ScreenContextMode::Off;
            state.review = Review::Idle;
        } else if state.mode != mode {
            state.mode = mode;
            if state
                .review
                .approval()
                .is_some_and(|approval| approval.mode() != mode)
            {
                state.review = Review::Idle;
            }
        } else {
            return;
        }
        self.advance_revision_locked(&mut state);
    }

    fn capture(
        &self,
        manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>> {
        Box::pin(async move {
            self.capture_with(manual, capture_still, verify_screen_selection)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn is_current(&self, selection_revision: u64) -> bool {
        let state = self.state.lock();
        state.mode != ScreenContextMode::Off && state.revision == selection_revision
    }

    fn image_admission(&self, frame: &CapturedVisualFrame) -> Option<freely_llm::ImageAdmission> {
        Some(crate::screen_context::admit_revision(
            &self.revisions,
            frame.selection_revision,
        ))
    }

    fn clear(&self) {
        let mut state = self.state.lock();
        state.mode = ScreenContextMode::Off;
        state.selection = None;
        state.review = Review::Idle;
        self.advance_revision_locked(&mut state);
    }
}

struct PreviewLease<'a> {
    context: &'a MacScreenContext,
    id: VisualSnapshotId,
}

impl Drop for PreviewLease<'_> {
    fn drop(&mut self) {
        let mut state = self.context.state.lock();
        state.review.cancel_if_preparing(self.id);
    }
}

fn native_selection(
    selection: &ScreenSelection,
) -> Result<ScreenCaptureSelection, ScreenCaptureError> {
    Ok(ScreenCaptureSelection {
        id: selection.source_id.parse()?,
        display_crop: selection.display_crop,
        reviewed_geometry: None,
    })
}

#[cfg(test)]
mod tests;
