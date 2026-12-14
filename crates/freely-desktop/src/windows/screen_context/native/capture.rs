//! Track native worker lifetime independently from the caller waiting for
//! a preview. A generation may use only a frame from the current revision.

use super::{Approval, ScreenContextError, WindowsScreenContext};
use crate::screen_context::Review;
use crate::windows_screen_context::automatic::OwnedAutomaticCapture;
use freely_app::{
    CapturedVisualFrame, ScreenCapture, ScreenCaptureRequest, ScreenCapturing, ScreenSelection,
};
use freely_core::ScreenContextMode;
use freely_llm::ImageAdmission;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;
use tokio::time::Instant as TokioInstant;

pub(super) enum CaptureWorkers {
    Running(usize),
    Ending(usize),
    Retired(TokioInstant),
}

struct CaptureWorkerLease(watch::Sender<CaptureWorkers>);

impl CaptureWorkerLease {
    fn is_open(&self) -> bool {
        matches!(*self.0.borrow(), CaptureWorkers::Running(_))
    }
}

impl Drop for CaptureWorkerLease {
    fn drop(&mut self) {
        self.0.send_modify(|workers| match workers {
            CaptureWorkers::Ending(1) => *workers = CaptureWorkers::Retired(TokioInstant::now()),
            CaptureWorkers::Running(active) | CaptureWorkers::Ending(active) => *active -= 1,
            CaptureWorkers::Retired(_) => unreachable!("a retired capture still has a worker"),
        });
    }
}

impl WindowsScreenContext {
    /// Permanently retire still-capture admission for this meeting.
    pub fn close_capture_workers(&self) {
        self.capture_workers.send_if_modified(|workers| {
            let CaptureWorkers::Running(active) = *workers else {
                return false;
            };
            *workers = if active == 0 {
                CaptureWorkers::Retired(TokioInstant::now())
            } else {
                CaptureWorkers::Ending(active)
            };
            true
        });
    }

    /// After closing admission, wait for native retirement and report whether
    /// it completed by the shared End deadline.
    pub async fn drain_capture_workers(&self, deadline: TokioInstant) -> bool {
        let mut workers = self.capture_workers.subscribe();
        let retired = workers
            .wait_for(|workers| matches!(workers, CaptureWorkers::Retired(_)))
            .await;
        matches!(retired.as_deref(), Ok(CaptureWorkers::Retired(at)) if *at <= deadline)
    }

    pub(super) async fn capture_approved(
        &self,
        manual: bool,
    ) -> Result<CapturedVisualFrame, ScreenContextError> {
        self.capture_approved_for(manual, None).await
    }

    async fn capture_approved_for(
        &self,
        manual: bool,
        request: Option<ScreenCaptureRequest>,
    ) -> Result<CapturedVisualFrame, ScreenContextError> {
        let (selection, revision, preview) = {
            let mut state = self.state.lock();
            if state.mode == ScreenContextMode::Off {
                return Err(ScreenContextError::ContextOff);
            }
            if request.is_some_and(|request| request.mode != state.mode) {
                return Err(ScreenContextError::Stale);
            }
            let selection = self.current_selection(&mut state)?.clone();
            let preview = match state.mode {
                ScreenContextMode::Manual if manual => {
                    if matches!(
                        state.review.approval(),
                        Some(Approval::OneFrame(preview))
                            if preview.owned_question.is_some_and(|question| {
                                request.map(|request| request.identity.question_id) != Some(question)
                            })
                    ) {
                        return Err(ScreenContextError::ConfirmationRequired);
                    }
                    match std::mem::take(&mut state.review) {
                        Review::Approved(Approval::OneFrame(preview))
                            if Instant::now() < preview.expires_at =>
                        {
                            Some(preview)
                        }
                        _ => return Err(ScreenContextError::ConfirmationRequired),
                    }
                }
                ScreenContextMode::Automatic
                    if matches!(state.review, Review::Approved(Approval::Automatic)) =>
                {
                    None
                }
                _ => return Err(ScreenContextError::ConfirmationRequired),
            };
            (selection, state.revision, preview)
        };
        let (png, width, height) = if let Some(preview) = preview {
            let frame = preview.frame;
            (frame.png.to_vec(), frame.width, frame.height)
        } else {
            let (_, encoded) = self
                .await_current(
                    revision,
                    selection.capture(self.reserve_still_capture(revision)?),
                )
                .await?;
            (encoded.png, encoded.width, encoded.height)
        };
        let captured = CapturedVisualFrame {
            png,
            width,
            height,
            selection_revision: revision,
        };
        if !self.is_current(captured.selection_revision) {
            return Err(ScreenContextError::Stale);
        }
        Ok(captured)
    }

    pub(super) fn capture_admission(&self, revision: u64) -> ImageAdmission {
        crate::screen_context::admit_revision(&self.revisions, revision)
    }

    pub(super) fn reserve_still_capture(
        &self,
        revision: u64,
    ) -> Result<ImageAdmission, ScreenContextError> {
        if !self.capture_workers.send_if_modified(|workers| {
            let CaptureWorkers::Running(active) = workers else {
                return false;
            };
            *active += 1;
            true
        }) {
            return Err(ScreenContextError::Stale);
        }
        let lease = CaptureWorkerLease(self.capture_workers.clone());
        let current = self.capture_admission(revision);
        // Native WGC retains this closure through its resource teardown even
        // when the preview future has already stopped waiting.
        Ok(Arc::new(move || lease.is_open() && current()))
    }

    fn owned_automatic_scope(
        &self,
        request: ScreenCaptureRequest,
    ) -> Result<Option<(Arc<OwnedAutomaticCapture>, u64)>, ScreenContextError> {
        let mut state = self.state.lock();
        let Some(Approval::OwnedAutomatic(approval)) = state.review.approval() else {
            return Ok(None);
        };
        if request.mode != ScreenContextMode::Automatic
            || state.mode != ScreenContextMode::Automatic
        {
            return Err(ScreenContextError::Stale);
        }
        let broker = Arc::clone(&approval.0);
        self.current_selection(&mut state)?;
        Ok(Some((broker, state.revision)))
    }

    async fn capture_owned_automatic(
        &self,
        request: ScreenCaptureRequest,
        broker: Arc<OwnedAutomaticCapture>,
        revision: u64,
    ) -> Result<ScreenCapture, String> {
        let mut revisions = self.revisions.subscribe();
        let mut capture = tokio::select! {
            biased;
            _ = revisions.wait_for(|current| *current != revision) => {
                return Err(ScreenContextError::Stale.to_string());
            }
            capture = broker.capture(request) => capture?,
        };
        capture.frame.selection_revision = revision;
        if !self.is_current(capture.frame.selection_revision) {
            return Err(ScreenContextError::Stale.to_string());
        }
        let upload_admission = capture
            .upload_admission
            .take()
            .ok_or_else(|| ScreenContextError::ConfirmationRequired.to_string())?;
        if !upload_admission() {
            return Err(ScreenContextError::Stale.to_string());
        }
        let scope_admitted = self.capture_admission(revision);
        capture.upload_admission = Some(Arc::new(move || {
            scope_admitted() && broker.is_available() && upload_admission()
        }));
        Ok(capture)
    }

    pub(super) async fn await_current<T>(
        &self,
        revision: u64,
        operation: impl Future<Output = Result<T, ScreenContextError>>,
    ) -> Result<T, ScreenContextError> {
        let mut revisions = self.revisions.subscribe();
        let result = tokio::select! {
            biased;
            _ = revisions.wait_for(|current| *current != revision) => {
                return Err(ScreenContextError::Stale);
            }
            result = operation => result,
        };
        let mut state = self.state.lock();
        if state.revision != revision {
            return Err(ScreenContextError::Stale);
        }
        if result
            .as_ref()
            .is_err_and(ScreenContextError::invalidates_source)
        {
            self.lose_source(&mut state);
        } else {
            self.current_selection(&mut state)?;
        }
        result
    }
}

impl ScreenCapturing for WindowsScreenContext {
    fn configure(&self, mode: ScreenContextMode, selection: Option<ScreenSelection>) {
        let mut state = self.state.lock();
        match state.selected.as_ref() {
            Some(selected) if selection.as_ref() == Some(&selected.scope) => {}
            Some(_) => {
                self.reset(&mut state);
                return;
            }
            None => {
                if selection.is_none() && state.source_lost {
                    self.reset(&mut state);
                }
                return;
            }
        }
        if self.check_source(&mut state).is_err() {
            return;
        }
        if !state.committed {
            state.committed = true;
            self.advance_revision(&mut state);
        } else if state.mode != mode {
            state.mode = mode;
            if state
                .review
                .approval()
                .is_some_and(|approval| approval.mode() != mode)
            {
                state.review = Review::Idle;
            }
            self.advance_revision(&mut state);
        }
    }

    fn capture(
        &self,
        manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>> {
        Box::pin(async move {
            self.capture_approved(manual)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn capture_for_generation(
        &self,
        request: ScreenCaptureRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ScreenCapture, String>> + Send + '_>> {
        Box::pin(async move {
            if let Some((broker, revision)) = self
                .owned_automatic_scope(request)
                .map_err(|error| error.to_string())?
            {
                return self
                    .capture_owned_automatic(request, broker, revision)
                    .await;
            }
            let frame = self
                .capture_approved_for(request.manual, Some(request))
                .await
                .map_err(|error| error.to_string())?;
            let upload_admission = self.image_admission(&frame);
            Ok(ScreenCapture {
                frame,
                upload_admission,
            })
        })
    }

    fn is_current(&self, selection_revision: u64) -> bool {
        let state = self.state.lock();
        state.mode != ScreenContextMode::Off
            && state.revision == selection_revision
            && state
                .selection()
                .is_ok_and(|selection| selection.source.is_available())
    }

    fn image_admission(&self, frame: &CapturedVisualFrame) -> Option<ImageAdmission> {
        let state = self.state.lock();
        let revision = frame.selection_revision;
        let Ok(selection) = state.selection() else {
            return Some(Arc::new(|| false));
        };
        if state.revision != revision || state.mode == ScreenContextMode::Off {
            return Some(Arc::new(|| false));
        }
        let source = Arc::downgrade(&selection.source);
        let permit = selection.source.image_admission();
        let current = self.capture_admission(revision);
        Some(Arc::new(move || {
            current()
                && match &permit {
                    Some(check) => check(),
                    None => source.upgrade().is_some_and(|source| source.is_available()),
                }
        }))
    }

    fn clear(&self) {
        self.reset(&mut self.state.lock());
    }
}
