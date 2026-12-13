//! Owns picker-granted pixels and revocable screen consent for one meeting.

pub mod automatic;
mod png;

use self::automatic::OwnedAutomaticCapture;
use crate::scene_trace::clock_ns;
use freely_app::{
    CapturedVisualFrame, ScreenCapture, ScreenCaptureRequest, ScreenCapturing, ScreenSelection,
};
use freely_core::{QuestionId, ScreenContextMode, VisualSnapshotId};
use freely_llm::ImageAdmission;
pub use freely_platform_win::screen_capture::{
    pick_screen_source, ScreenCrop, ScreenSize, WindowsScreenSource,
};
use freely_platform_win::screen_capture::{
    ScreenCaptureError, ScreenFrame, ScreenSourceClosedSubscription,
};
use freely_storage::ApiAnswerSettings;
use parking_lot::Mutex;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::time::Instant as TokioInstant;

const PREVIEW_LIFETIME: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenContextRecipient {
    connection_id: String,
    pub provider_label: String,
    pub model_id: String,
}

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

/// An explicitly reviewed picker selection retained in the panel process.
/// The initial preview pixels are consumed separately and are never used
/// as an automatic frame.
pub struct ReviewedAutomaticScope {
    id: VisualSnapshotId,
    recipient: ScreenContextRecipient,
    selection: Selection,
    source: WindowsScreenSource,
    extent: ScreenSize,
    revision: u64,
    review_expires_at: Instant,
    admitted: ImageAdmission,
}

impl ReviewedAutomaticScope {
    pub fn id(&self) -> VisualSnapshotId {
        self.id
    }

    pub fn recipient(&self) -> &ScreenContextRecipient {
        &self.recipient
    }

    pub fn selection(&self) -> &ScreenSelection {
        &self.selection.scope
    }

    pub fn extent(&self) -> ScreenSize {
        self.extent
    }

    pub fn review_remaining(&self) -> Option<Duration> {
        self.review_expires_at
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
    }

    pub fn is_available(&self) -> bool {
        self.source.is_available() && (self.admitted)()
    }

    pub fn subscribe_closed(
        &self,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<ScreenSourceClosedSubscription, ScreenCaptureError> {
        self.source.subscribe_closed(callback)
    }

    /// The owner awaits this operation through native worker and PNG teardown.
    /// The returned QPC stamp starts the frame upload limit conservatively
    /// before WGC reads the source.
    pub async fn capture(
        &self,
        request_admitted: ImageAdmission,
    ) -> Result<(u64, CapturedVisualFrame), ScreenContextError> {
        let admitted: ImageAdmission = Arc::new({
            let scope_admitted = Arc::clone(&self.admitted);
            let source = self.source.clone();
            move || request_admitted() && scope_admitted() && source.is_available()
        });
        if !admitted() {
            return Err(ScreenContextError::Stale);
        }
        let captured_at = clock_ns().ok_or(ScreenContextError::Stale)?;
        let (extent, encoded) = self.selection.capture(admitted).await?;
        if extent != self.extent {
            return Err(ScreenCaptureError::SourceResized.into());
        }
        Ok((
            captured_at,
            CapturedVisualFrame {
                png: encoded.png,
                width: encoded.width,
                height: encoded.height,
                selection_revision: self.revision,
            },
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScreenContextError {
    RecipientUnavailable,
    RecipientChanged,
    SelectionRequired,
    ContextStillEnabled,
    ContextOff,
    Stale,
    PreviewInProgress,
    ConfirmationRequired,
    Encoding,
    Native(ScreenCaptureError),
}

impl fmt::Display for ScreenContextError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::RecipientUnavailable => {
                "Select an answer connection with confirmed image support."
            }
            Self::RecipientChanged => "The answer recipient has changed. Review a new preview.",
            Self::SelectionRequired => "Choose a screen source to preview.",
            Self::ContextStillEnabled => "Turn off Screen Context before preparing a new preview.",
            Self::ContextOff => "Screen Context is off.",
            Self::Stale => "The screen selection or consent has changed.",
            Self::PreviewInProgress => "A preview is already being prepared.",
            Self::ConfirmationRequired => {
                "Review a current preview and confirm sharing with the selected model."
            }
            Self::Encoding => "Could not prepare a bounded screen image.",
            Self::Native(error) => return fmt::Display::fmt(error, formatter),
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ScreenContextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Native(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ScreenCaptureError> for ScreenContextError {
    fn from(error: ScreenCaptureError) -> Self {
        Self::Native(error)
    }
}

type CaptureFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ScreenFrame, ScreenCaptureError>> + Send + 'a>>;

trait ScreenSource: Send + Sync {
    fn is_available(&self) -> bool;
    fn capture(&self, crop: Option<ScreenCrop>, admitted: ImageAdmission) -> CaptureFuture<'_>;
    fn native_picker_source(&self) -> Option<&WindowsScreenSource> {
        None
    }
    fn image_admission(&self) -> Option<ImageAdmission> {
        None
    }
}

impl ScreenSource for WindowsScreenSource {
    fn is_available(&self) -> bool {
        WindowsScreenSource::is_available(self)
    }

    fn capture(&self, crop: Option<ScreenCrop>, admitted: ImageAdmission) -> CaptureFuture<'_> {
        Box::pin(self.capture_still_while(crop, move || admitted()))
    }

    fn native_picker_source(&self) -> Option<&WindowsScreenSource> {
        Some(self)
    }
}

struct ReviewedSource {
    available: ImageAdmission,
    upload: ImageAdmission,
}

impl ScreenSource for ReviewedSource {
    fn is_available(&self) -> bool {
        (self.available)()
    }

    fn capture(&self, _crop: Option<ScreenCrop>, _admitted: ImageAdmission) -> CaptureFuture<'_> {
        Box::pin(async { Err(ScreenCaptureError::SourceUnavailable) })
    }

    fn image_admission(&self) -> Option<ImageAdmission> {
        let available = Arc::clone(&self.available);
        let upload = Arc::clone(&self.upload);
        Some(Arc::new(move || available() && upload()))
    }
}

struct OwnedAutomaticSource(Arc<OwnedAutomaticCapture>);

impl ScreenSource for OwnedAutomaticSource {
    fn is_available(&self) -> bool {
        self.0.is_available()
    }

    fn capture(&self, _crop: Option<ScreenCrop>, _admitted: ImageAdmission) -> CaptureFuture<'_> {
        Box::pin(async { Err(ScreenCaptureError::SourceUnavailable) })
    }
}

struct OwnedAutomaticApproval(Arc<OwnedAutomaticCapture>);

impl Drop for OwnedAutomaticApproval {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Clone)]
struct Selection {
    source: Arc<dyn ScreenSource>,
    scope: ScreenSelection,
    crop: Option<ScreenCrop>,
}

impl Selection {
    async fn capture(
        &self,
        admitted: ImageAdmission,
    ) -> Result<(ScreenSize, png::EncodedFrame), ScreenContextError> {
        let frame = self
            .source
            .capture(self.crop, Arc::clone(&admitted))
            .await?;
        if self
            .crop
            .is_some_and(|crop| frame.size.width != crop.width || frame.size.height != crop.height)
        {
            return Err(ScreenCaptureError::InvalidFrame.into());
        }
        let source_size = self.crop.map_or(frame.size, |crop| crop.preview_size);
        if !admitted() {
            return Err(ScreenContextError::Stale);
        }
        let encoded = png::encode(frame, Arc::clone(&admitted)).await?;
        if !admitted() {
            return Err(ScreenContextError::Stale);
        }
        Ok((source_size, encoded))
    }
}

struct StagedPreview {
    frame: ScreenPreview,
    expires_at: Instant,
    owned_question: Option<QuestionId>,
}

enum Approval {
    OneFrame(StagedPreview),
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
    preparing: Option<VisualSnapshotId>,
    preview: Option<StagedPreview>,
    approval: Option<Approval>,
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

enum CaptureWorkers {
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
    /// Build with the same frozen settings used by the meeting's answer provider.
    pub fn new(settings: Option<&ApiAnswerSettings>) -> Self {
        let recipient = settings
            .filter(|settings| settings.image_input_verified() && !settings.model.trim().is_empty())
            .map(|settings| ScreenContextRecipient {
                connection_id: settings.credential_id.to_string(),
                provider_label: settings.provider.label().into(),
                model_id: settings.model.clone(),
            });
        Self {
            recipient,
            state: Mutex::default(),
            revisions: watch::channel(0).0,
            capture_workers: watch::channel(CaptureWorkers::Running(0)).0,
        }
    }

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
            if state.preparing.is_some() {
                return Err(ScreenContextError::PreviewInProgress);
            }
            let selection = self.current_selection(&mut state)?.clone();
            state.preview = None;
            state.approval = None;
            state.preparing = Some(id);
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
        if state.revision != revision || state.preparing != Some(id) {
            return Err(ScreenContextError::Stale);
        }
        self.current_selection(&mut state)?;
        state.preview = Some(StagedPreview {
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
            && state.preview.as_ref().is_some_and(|preview| {
                preview.frame.id == id && Instant::now() < preview.expires_at
            })
    }

    pub fn expire_preview(&self) -> bool {
        let mut state = self.state.lock();
        if state
            .preview
            .as_ref()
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
            state.approval = None;
            self.advance_revision(&mut state);
        }
    }

    /// Serialize confirmation, committing Manual, and submitting the question.
    pub fn confirm_one_frame(
        &self,
        id: VisualSnapshotId,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        self.confirm(id, recipient, Approval::OneFrame)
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
        let mut selection = self.current_selection(&mut state)?.clone();
        if reviewed.frame.selection != selection.scope {
            return Err(ScreenContextError::Stale);
        }
        let source = selection
            .source
            .native_picker_source()
            .cloned()
            .ok_or(ScreenContextError::SelectionRequired)?;
        let extent = reviewed.frame.source_size;
        if source.current_size()? != extent {
            return Err(ScreenCaptureError::SourceResized.into());
        }
        // Even a full-frame request is bound to the reviewed physical extent
        // at WGC admission. Leave the published crop metadata unchanged.
        if selection.crop.is_none() {
            selection.crop = Some(ScreenCrop {
                preview_size: extent,
                x: 0,
                y: 0,
                width: extent.width,
                height: extent.height,
            });
        }
        let revision = state.revision;
        let revisions = self.revisions.subscribe();
        Ok(ReviewedAutomaticScope {
            id: reviewed.frame.id,
            recipient: reviewed.frame.recipient,
            selection,
            source,
            extent,
            revision,
            review_expires_at: reviewed.expires_at,
            admitted: Arc::new(move || {
                revisions.has_changed().is_ok() && *revisions.borrow() == revision
            }),
        })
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
        state.approval = Some(Approval::OneFrame(StagedPreview {
            owned_question: Some(QuestionId::from_uuid(preview.id.raw_value())),
            frame: preview,
            expires_at,
        }));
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
            || matches!(state.approval.as_ref(), Some(Approval::OwnedAutomatic(current))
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
        state.approval = Some(Approval::OwnedAutomatic(OwnedAutomaticApproval(broker)));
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
        state.approval = Some(approve(preview));
        Ok(())
    }

    fn require_recipient(
        &self,
        recipient: &ScreenContextRecipient,
    ) -> Result<(), ScreenContextError> {
        let current = self
            .recipient()
            .ok_or(ScreenContextError::RecipientUnavailable)?;
        if current != recipient {
            return Err(ScreenContextError::RecipientChanged);
        }
        Ok(())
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
            .preview
            .as_ref()
            .filter(|preview| preview.frame.id == id)
            .ok_or(ScreenContextError::ConfirmationRequired)?;
        if Instant::now() >= preview.expires_at {
            self.advance_revision(state);
            return Err(ScreenContextError::ConfirmationRequired);
        }
        Ok(state.preview.take().expect("validated preview"))
    }

    /// Check the native closure flag without grabbing pixels. If this reports
    /// source loss, clear the corresponding coordinator selection.
    pub fn refresh_source_availability(&self) -> Result<(), ScreenContextError> {
        let mut state = self.state.lock();
        self.check_source(&mut state)
    }

    async fn capture_approved(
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
                        state.approval.as_ref(),
                        Some(Approval::OneFrame(preview))
                            if preview.owned_question.is_some_and(|question| {
                                request.map(|request| request.identity.question_id) != Some(question)
                            })
                    ) {
                        return Err(ScreenContextError::ConfirmationRequired);
                    }
                    match state.approval.take() {
                        Some(Approval::OneFrame(preview))
                            if Instant::now() < preview.expires_at =>
                        {
                            Some(preview)
                        }
                        _ => return Err(ScreenContextError::ConfirmationRequired),
                    }
                }
                ScreenContextMode::Automatic
                    if matches!(state.approval, Some(Approval::Automatic)) =>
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
        if !self.is_current(&captured) {
            return Err(ScreenContextError::Stale);
        }
        Ok(captured)
    }

    fn capture_admission(&self, revision: u64) -> ImageAdmission {
        let revisions = self.revisions.subscribe();
        Arc::new(move || *revisions.borrow() == revision)
    }

    fn reserve_still_capture(&self, revision: u64) -> Result<ImageAdmission, ScreenContextError> {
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
        let Some(Approval::OwnedAutomatic(approval)) = state.approval.as_ref() else {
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
        if !self.is_current(&capture.frame) {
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

    async fn await_current<T>(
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
        if matches!(
            &result,
            Err(ScreenContextError::Native(
                ScreenCaptureError::SourceUnavailable
                    | ScreenCaptureError::SourceResized
                    | ScreenCaptureError::InvalidCrop
                    | ScreenCaptureError::AccessDenied
            ))
        ) {
            self.lose_source(&mut state);
        } else {
            self.current_selection(&mut state)?;
        }
        result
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
        state.approval = None;
        self.advance_revision(state);
    }

    fn lose_source(&self, state: &mut State) {
        self.reset(state);
        state.source_lost = true;
    }

    fn advance_revision(&self, state: &mut State) {
        state.preparing = None;
        state.preview = None;
        state.revision = state.revision.wrapping_add(1);
        self.revisions.send_replace(state.revision);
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
            state.approval = state
                .approval
                .take()
                .filter(|approval| approval.mode() == mode);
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

    fn is_current(&self, frame: &CapturedVisualFrame) -> bool {
        let state = self.state.lock();
        state.mode != ScreenContextMode::Off
            && state.revision == frame.selection_revision
            && state
                .selection()
                .is_ok_and(|selection| selection.source.is_available())
    }

    fn image_admission(&self, frame: &CapturedVisualFrame) -> Option<ImageAdmission> {
        let state = self.state.lock();
        let revision = frame.selection_revision;
        if state.revision != revision || state.mode == ScreenContextMode::Off {
            return None;
        }
        let permit = state.selection().ok()?.source.image_admission()?;
        let revisions = self.revisions.subscribe();
        Some(Arc::new(move || {
            *revisions.borrow() == revision && permit()
        }))
    }

    fn clear(&self) {
        self.reset(&mut self.state.lock());
    }
}

struct PreviewLease<'a> {
    context: &'a WindowsScreenContext,
    id: VisualSnapshotId,
}

impl Drop for PreviewLease<'_> {
    fn drop(&mut self) {
        let mut state = self.context.state.lock();
        if state.preparing == Some(self.id) {
            state.preparing = None;
        }
    }
}

fn crop_coordinates(crop: ScreenCrop) -> Result<[i32; 4], ScreenCaptureError> {
    let [Ok(x), Ok(y), Ok(width), Ok(height)] =
        [crop.x, crop.y, crop.width, crop.height].map(i32::try_from)
    else {
        return Err(ScreenCaptureError::InvalidCrop);
    };
    if width == 0
        || height == 0
        || crop
            .x
            .checked_add(crop.width)
            .is_none_or(|right| right > crop.preview_size.width)
        || crop
            .y
            .checked_add(crop.height)
            .is_none_or(|bottom| bottom > crop.preview_size.height)
    {
        return Err(ScreenCaptureError::InvalidCrop);
    }
    Ok([x, y, width, height])
}

#[cfg(test)]
mod tests {
    use super::automatic::AutomaticCaptureCredit;
    use super::*;
    use freely_core::{GenerationIdentity, SessionEpoch};
    use freely_storage::ApiAnswerProvider;
    use std::future;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct FixtureSource {
        calls: AtomicUsize,
        closed: AtomicBool,
        stalled: AtomicBool,
        worker_admission: Mutex<Option<ImageAdmission>>,
    }

    impl ScreenSource for FixtureSource {
        fn is_available(&self) -> bool {
            !self.closed.load(Ordering::Acquire)
        }

        fn capture(&self, crop: Option<ScreenCrop>, admitted: ImageAdmission) -> CaptureFuture<'_> {
            Box::pin(async move {
                if !admitted() {
                    return Err(ScreenCaptureError::Cancelled);
                }
                let marker = self.calls.fetch_add(1, Ordering::AcqRel) as u8;
                if self.stalled.load(Ordering::Acquire) {
                    *self.worker_admission.lock() = Some(admitted);
                    return future::pending().await;
                }
                let size = crop.map_or(
                    ScreenSize {
                        width: 2,
                        height: 1,
                    },
                    |crop| ScreenSize {
                        width: crop.width,
                        height: crop.height,
                    },
                );
                let bgra = [marker, 32, 64, 255].repeat((size.width * size.height) as usize);
                Ok(ScreenFrame { size, bgra })
            })
        }
    }

    fn verified_settings() -> ApiAnswerSettings {
        let mut settings =
            ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        assert!(settings.record_image_input_verification());
        settings
    }

    fn select_fixture(
        context: &WindowsScreenContext,
        crop: Option<ScreenCrop>,
    ) -> (Arc<FixtureSource>, ScreenSelection) {
        let source = Arc::<FixtureSource>::default();
        let scope = context.stage_source(source.clone(), crop).unwrap();
        context.configure(ScreenContextMode::Off, Some(scope.clone()));
        (source, scope)
    }

    #[tokio::test]
    async fn end_waits_for_native_preview_after_the_foreground_wait_is_cancelled() {
        let settings = verified_settings();
        let context = WindowsScreenContext::new(Some(&settings));
        let (source, _) = select_fixture(&context, None);
        source.stalled.store(true, Ordering::Release);
        let preview = context.preview();
        tokio::pin!(preview);
        tokio::select! {
            biased;
            _ = &mut preview => panic!("fixture should wait for revocation"),
            _ = future::ready(()) => {}
        }
        let worker = source.worker_admission.lock().take().unwrap();
        assert!(worker());

        let deadline = TokioInstant::now() - Duration::from_millis(1);
        context.close_capture_workers();
        assert!(!worker());
        assert!(matches!(
            context.reserve_still_capture(0),
            Err(ScreenContextError::Stale)
        ));
        context.clear();
        assert_eq!(preview.await.err(), Some(ScreenContextError::Stale));
        let drained = context.drain_capture_workers(deadline);
        tokio::pin!(drained);
        tokio::select! {
            biased;
            _ = &mut drained => panic!("native preview should still be owned"),
            _ = future::ready(()) => {}
        }
        drop(worker);
        assert!(!drained.await);

        let next = WindowsScreenContext::new(Some(&settings));
        select_fixture(&next, None);
        assert!(next.preview().await.is_ok());
    }

    #[tokio::test]
    async fn end_waits_for_a_running_png_worker_after_its_caller_is_cancelled() {
        let context = WindowsScreenContext::new(None);
        let admission = context.reserve_still_capture(0).unwrap();
        let (entered, worker_started) = tokio::sync::oneshot::channel();
        let (release, worker_release) = std::sync::mpsc::channel();
        let entered = Mutex::new(Some(entered));
        let worker_release = Mutex::new(worker_release);
        let admitted: ImageAdmission = Arc::new(move || {
            let _ = entered.lock().take().unwrap().send(());
            let _ = worker_release.lock().recv();
            admission()
        });
        let frame = ScreenFrame {
            size: ScreenSize {
                width: 1,
                height: 1,
            },
            bgra: vec![0, 0, 0, 255],
        };
        let mut encode = Box::pin(png::encode(frame, admitted));
        tokio::select! {
            _ = &mut encode => panic!("PNG worker should still be running"),
            started = worker_started => started.unwrap(),
        }

        let deadline = TokioInstant::now() - Duration::from_millis(1);
        context.close_capture_workers();
        drop(encode);
        let drained = context.drain_capture_workers(deadline);
        tokio::pin!(drained);
        tokio::select! {
            biased;
            _ = &mut drained => panic!("PNG worker should still be owned"),
            _ = future::ready(()) => {}
        }
        release.send(()).unwrap();
        assert!(!drained.await);
    }

    #[test]
    fn only_the_exact_verified_responses_route_can_receive_screen_frames() {
        let mut settings = verified_settings();
        assert!(WindowsScreenContext::new(None).recipient().is_none());
        let context = WindowsScreenContext::new(Some(&settings));
        assert_eq!(context.recipient().unwrap().model_id, "fixture-model");
        settings.credential_id = verified_settings().credential_id;
        assert!(WindowsScreenContext::new(Some(&settings))
            .recipient()
            .is_none());
        let mut settings = verified_settings();
        settings.set_model("other-model".into());
        assert!(WindowsScreenContext::new(Some(&settings))
            .recipient()
            .is_none());
        let mut settings = verified_settings();
        settings.provider = ApiAnswerProvider::Xai;
        assert!(WindowsScreenContext::new(Some(&settings))
            .recipient()
            .is_none());
        assert!(settings.record_image_input_verification());
        let xai = WindowsScreenContext::new(Some(&settings));
        let recipient = xai.recipient().unwrap();
        assert_eq!(recipient.provider_label, ApiAnswerProvider::Xai.label());
        assert_eq!(recipient.connection_id, settings.credential_id.to_string());
        assert_eq!(recipient.model_id, settings.model);
        settings.provider = ApiAnswerProvider::Anthropic;
        assert!(WindowsScreenContext::new(Some(&settings))
            .recipient()
            .is_none());
    }

    #[tokio::test]
    async fn owned_automatic_requires_committed_scope_and_fences_returned_upload() {
        let settings = verified_settings();
        let panel = WindowsScreenContext::new(Some(&settings));
        let (_, approved) = select_fixture(&panel, None);
        let preview = panel.preview().await.unwrap();
        let child = WindowsScreenContext::new(Some(&settings));
        let epoch = SessionEpoch::new(1);
        let grant = VisualSnapshotId::new();
        let (broker, mut requests) = OwnedAutomaticCapture::new(
            grant,
            epoch,
            Arc::new(|| true),
            AutomaticCaptureCredit::new(1, Arc::new(|| true), Arc::new(|| {})),
        );
        let scope = child
            .stage_owned_automatic(&preview.recipient, approved, Arc::clone(&broker))
            .unwrap();
        assert_eq!(scope.source_id, grant.raw_value().to_string());
        let request = ScreenCaptureRequest {
            identity: GenerationIdentity::new(epoch, QuestionId::new(), 1),
            manual: false,
            mode: ScreenContextMode::Automatic,
            consent_revision: 2,
        };
        assert!(child.capture_for_generation(request).await.is_err());
        child.configure(ScreenContextMode::Off, Some(scope.clone()));
        assert!(child.capture_for_generation(request).await.is_err());
        child.configure(ScreenContextMode::Automatic, Some(scope));
        assert!(child
            .capture_for_generation(ScreenCaptureRequest {
                mode: ScreenContextMode::Manual,
                ..request
            })
            .await
            .is_err());
        assert!(requests.try_recv().is_err());

        let captured = {
            let capture = child.capture_for_generation(request);
            tokio::pin!(capture);
            let issued = tokio::select! {
                request = requests.recv() => request.unwrap(),
                _ = &mut capture => panic!("owned Automatic must request its frame"),
            };
            assert_eq!(issued.identity, request.identity);
            assert_eq!(issued.consent_revision, request.consent_revision);
            assert_eq!(issued.grant, grant);
            assert!(broker.fulfill(
                issued,
                issued.requested_at,
                CapturedVisualFrame {
                    png: preview.png.to_vec(),
                    width: preview.width,
                    height: preview.height,
                    selection_revision: u64::MAX,
                }
            ));
            capture.await.unwrap()
        };
        assert_eq!(
            captured.frame.selection_revision,
            child.state.lock().revision
        );
        assert_eq!(captured.frame.png, preview.png.as_ref());
        assert!(child.is_current(&captured.frame));
        let upload = captured.upload_admission.unwrap();
        assert!(upload());
        drop(child);
        assert!(!broker.is_available());
        assert!(!upload());
    }

    #[tokio::test]
    async fn replacing_owned_automatic_scope_cancels_a_pending_request() {
        let settings = verified_settings();
        let child = WindowsScreenContext::new(Some(&settings));
        let recipient = child.recipient().unwrap().clone();
        let epoch = SessionEpoch::new(1);
        let aborted = Arc::new(AtomicBool::new(false));
        let (broker, mut requests) = OwnedAutomaticCapture::new(
            VisualSnapshotId::new(),
            epoch,
            Arc::new(|| true),
            AutomaticCaptureCredit::new(1, Arc::new(|| true), {
                let aborted = Arc::clone(&aborted);
                Arc::new(move || aborted.store(true, Ordering::Release))
            }),
        );
        let scope = child
            .stage_owned_automatic(
                &recipient,
                ScreenSelection {
                    source_id: VisualSnapshotId::new().raw_value().to_string(),
                    display_crop: None,
                },
                Arc::clone(&broker),
            )
            .unwrap();
        child.configure(ScreenContextMode::Off, Some(scope.clone()));
        child.configure(ScreenContextMode::Automatic, Some(scope));

        let capture = child.capture_for_generation(ScreenCaptureRequest {
            identity: GenerationIdentity::new(epoch, QuestionId::new(), 1),
            manual: false,
            mode: ScreenContextMode::Automatic,
            consent_revision: 1,
        });
        tokio::pin!(capture);
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut capture => panic!("owned Automatic must request its frame"),
        };
        select_fixture(&child, None);
        assert!(capture.await.is_err());
        assert!(aborted.load(Ordering::Acquire));
        assert!(!broker.is_available());
        assert!(!broker.reject(issued));
    }

    #[tokio::test]
    async fn transferred_review_authorizes_exactly_one_child_frame_and_fences_revocation() {
        let settings = verified_settings();
        let panel = WindowsScreenContext::new(Some(&settings));
        let child = WindowsScreenContext::new(Some(&settings));
        let (source, panel_scope) = select_fixture(&panel, None);
        let preview = panel.preview().await.unwrap();
        let wrong_route = WindowsScreenContext::new(Some(&verified_settings()));
        assert!(matches!(
            panel.take_reviewed_frame(preview.id, wrong_route.recipient().unwrap()),
            Err(ScreenContextError::RecipientChanged)
        ));
        let (reviewed, remaining) = panel
            .take_reviewed_frame(preview.id, &preview.recipient)
            .unwrap();
        assert!(Arc::ptr_eq(&reviewed.png, &preview.png));
        assert!(!panel.is_preview_current(preview.id));
        panel.configure(ScreenContextMode::Manual, Some(panel_scope.clone()));
        assert!(matches!(
            panel.capture_approved(true).await,
            Err(ScreenContextError::ConfirmationRequired)
        ));

        let admitted = Arc::new(AtomicBool::new(true));
        let child_gate = admitted.clone();
        let upload = Arc::new(AtomicBool::new(true));
        let upload_gate = upload.clone();
        let child_scope = child
            .stage_owned_frame(
                reviewed,
                remaining,
                Arc::new(move || child_gate.load(Ordering::Acquire)),
                Arc::new(move || upload_gate.load(Ordering::Acquire)),
            )
            .unwrap();
        assert_ne!(child_scope.source_id, panel_scope.source_id);
        child.configure(ScreenContextMode::Off, Some(child_scope.clone()));
        child.configure(ScreenContextMode::Manual, Some(child_scope));
        assert!(matches!(
            child.capture_approved(false).await,
            Err(ScreenContextError::ConfirmationRequired)
        ));
        assert!(matches!(
            child.capture_approved(true).await,
            Err(ScreenContextError::ConfirmationRequired)
        ));
        let request = ScreenCaptureRequest {
            identity: freely_core::GenerationIdentity::new(
                freely_core::SessionEpoch::new(1),
                QuestionId::from_uuid(preview.id.raw_value()),
                1,
            ),
            manual: true,
            mode: ScreenContextMode::Manual,
            consent_revision: 1,
        };
        assert!(child
            .capture_for_generation(ScreenCaptureRequest {
                identity: freely_core::GenerationIdentity::new(
                    request.identity.session_epoch,
                    QuestionId::new(),
                    1,
                ),
                ..request
            })
            .await
            .is_err());
        let ScreenCapture {
            frame: captured,
            upload_admission,
        } = child.capture_for_generation(request).await.unwrap();
        assert_eq!(captured.png, preview.png.as_ref());
        assert_eq!(source.calls.load(Ordering::Acquire), 1);
        assert!(child.is_current(&captured));
        let body_gate = upload_admission.unwrap();
        assert!(body_gate());
        upload.store(false, Ordering::Release);
        assert!(!body_gate());
        // Losing permission to send bytes does not invalidate a displayed reply.
        assert!(child.is_current(&captured));
        assert!(child.capture_for_generation(request).await.is_err());
        admitted.store(false, Ordering::Release);
        assert!(!child.is_current(&captured));
    }

    #[tokio::test]
    async fn manual_consent_uses_the_reviewed_crop_bytes_exactly_once() {
        let context = WindowsScreenContext::new(Some(&verified_settings()));
        let source_size = ScreenSize {
            width: 10,
            height: 3,
        };
        let (source, scope) = select_fixture(
            &context,
            Some(ScreenCrop {
                preview_size: source_size,
                x: 5,
                y: 2,
                width: 2,
                height: 1,
            }),
        );
        let preview = context.preview().await.unwrap();
        assert_eq!(preview.source_size, source_size);
        assert_eq!(preview.selection.display_crop, Some([5, 2, 2, 1]));
        assert!(context.is_preview_current(preview.id));
        let other_account = WindowsScreenContext::new(Some(&verified_settings()));
        assert_eq!(
            context.confirm_one_frame(preview.id, other_account.recipient().unwrap()),
            Err(ScreenContextError::RecipientChanged),
        );
        context
            .confirm_one_frame(preview.id, &preview.recipient)
            .unwrap();
        assert!(!context.is_preview_current(preview.id));
        context.configure(ScreenContextMode::Manual, Some(scope));
        assert!(matches!(
            context.capture_approved(false).await,
            Err(ScreenContextError::ConfirmationRequired)
        ));
        let frame = context.capture_approved(true).await.unwrap();
        assert_eq!(frame.png, preview.png.as_ref());
        assert_eq!(source.calls.load(Ordering::Acquire), 1);
        assert!(context.is_current(&frame));
        assert!(matches!(
            context.capture_approved(true).await,
            Err(ScreenContextError::ConfirmationRequired)
        ));
        source.closed.store(true, Ordering::Release);
        assert!(!context.is_current(&frame));
        assert_eq!(
            context.refresh_source_availability(),
            Err(ScreenCaptureError::SourceUnavailable.into())
        );
        assert_eq!(
            context.refresh_source_availability(),
            Err(ScreenCaptureError::SourceUnavailable.into())
        );
        context.configure(ScreenContextMode::Off, None);
        assert_eq!(context.refresh_source_availability(), Ok(()));
    }

    #[tokio::test]
    async fn automatic_captures_need_their_own_confirmation_and_revoke_in_flight() {
        let context = WindowsScreenContext::new(Some(&verified_settings()));
        let (source, scope) = select_fixture(&context, None);
        let preview = context.preview().await.unwrap();
        context
            .confirm_one_frame(preview.id, &preview.recipient)
            .unwrap();
        context.configure(ScreenContextMode::Automatic, Some(scope.clone()));
        assert!(matches!(
            context.capture_approved(false).await,
            Err(ScreenContextError::ConfirmationRequired)
        ));
        context.configure(ScreenContextMode::Off, Some(scope.clone()));
        let preview = context.preview().await.unwrap();
        context
            .confirm_automatic(preview.id, &preview.recipient)
            .unwrap();
        context.configure(ScreenContextMode::Automatic, Some(scope));
        let fresh = context.capture_approved(false).await.unwrap();
        assert_ne!(fresh.png, preview.png.as_ref());

        source.stalled.store(true, Ordering::Release);
        let pending = context.capture_approved(false);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("fixture should wait for revocation"),
            _ = future::ready(()) => {}
        }
        let worker_admission = source.worker_admission.lock().take().unwrap();
        assert!(worker_admission());
        context.clear();
        // The native worker sees revocation even before the outer future
        // has been polled again and dropped its cancellation guard.
        assert!(!worker_admission());
        assert_eq!(pending.await.unwrap_err(), ScreenContextError::Stale);
        assert!(!context.is_current(&fresh));
    }
}
