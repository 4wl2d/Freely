//! A picker selection stays in the panel. The child receives either a
//! one-use reviewed frame or a broker for fresh frames, never a picker handle.

use super::{
    png, ScreenContextError, ScreenContextRecipient, ScreenCrop, ScreenSize, StagedPreview,
    WindowsScreenSource,
};
use crate::clock::now_ns as clock_ns;
use crate::windows_screen_context::automatic::OwnedAutomaticCapture;
use freely_app::{CapturedVisualFrame, ScreenSelection};
use freely_core::VisualSnapshotId;
use freely_llm::ImageAdmission;
use freely_platform_win::screen_capture::{
    ScreenCaptureError, ScreenFrame, ScreenSourceClosedSubscription,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    pub(super) fn new(
        reviewed: StagedPreview,
        mut selection: Selection,
        revision: u64,
        admitted: ImageAdmission,
    ) -> Result<Self, ScreenContextError> {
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
        Ok(Self {
            id: reviewed.frame.id,
            recipient: reviewed.frame.recipient,
            selection,
            source,
            extent,
            revision,
            review_expires_at: reviewed.expires_at,
            admitted,
        })
    }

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

pub(super) type CaptureFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ScreenFrame, ScreenCaptureError>> + Send + 'a>>;

pub(super) trait ScreenSource: Send + Sync {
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

pub(super) struct ReviewedSource {
    pub(super) available: ImageAdmission,
    pub(super) upload: ImageAdmission,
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

pub(super) struct OwnedAutomaticSource(pub(super) Arc<OwnedAutomaticCapture>);

impl ScreenSource for OwnedAutomaticSource {
    fn is_available(&self) -> bool {
        self.0.is_available()
    }

    fn capture(&self, _crop: Option<ScreenCrop>, _admitted: ImageAdmission) -> CaptureFuture<'_> {
        Box::pin(async { Err(ScreenCaptureError::SourceUnavailable) })
    }
}

#[derive(Clone)]
pub(super) struct Selection {
    pub(super) source: Arc<dyn ScreenSource>,
    pub(super) scope: ScreenSelection,
    pub(super) crop: Option<ScreenCrop>,
}

impl Selection {
    pub(super) async fn capture(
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

pub(super) fn crop_coordinates(crop: ScreenCrop) -> Result<[i32; 4], ScreenCaptureError> {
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
