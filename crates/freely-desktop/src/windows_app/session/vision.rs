use super::revocation::RevocationEvent;
use freely_app::ScreenSelection;
use freely_core::VisualSnapshotId;
use freely_desktop::scene_trace::clock_ns;
use freely_desktop::windows_screen_context::{
    ScreenContextError, ScreenContextRecipient, ScreenPreview, ScreenSize, WindowsScreenSource,
};
use freely_platform_win::screen_capture::ScreenSourceClosedSubscription;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

pub(super) const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENCODED_EDGE: u32 = 2048;
const MAX_SOURCE_EDGE: u32 = 8192;
const MAX_SOURCE_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_PREVIEW_NS: u64 = 30_000_000_000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VisualQuestion {
    pub(super) id: VisualSnapshotId,
    selection_id: VisualSnapshotId,
    recipient: ScreenContextRecipient,
    display_crop: Option<[i32; 4]>,
    source_size: [u32; 2],
    encoded_size: [u32; 2],
    expires_at: u64,
    pub(super) image_bytes: usize,
    pub(super) revoke_handle: u64,
}

impl VisualQuestion {
    pub(super) fn remaining(&self) -> Option<Duration> {
        let elapsed = clock_ns()?;
        let remaining = self.expires_at.checked_sub(elapsed)?;
        (remaining != 0 && remaining <= MAX_PREVIEW_NS).then(|| Duration::from_nanos(remaining))
    }

    pub(super) fn into_preview(self, png: Vec<u8>) -> Option<ScreenPreview> {
        let [source_width, source_height] = self.source_size;
        let [width, height] = self.encoded_size;
        if !bounded_source(source_width, source_height)
            || width == 0
            || height == 0
            || width > MAX_ENCODED_EDGE
            || height > MAX_ENCODED_EDGE
            || png.len() != self.image_bytes
        {
            return None;
        }
        let (review_width, review_height) = match self.display_crop {
            None => (source_width, source_height),
            Some([x, y, w, h]) => {
                let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
                let (w, h) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
                if w < 8
                    || h < 8
                    || x.checked_add(w)? > source_width
                    || y.checked_add(h)? > source_height
                {
                    return None;
                }
                (w, h)
            }
        };
        if width > review_width || height > review_height {
            return None;
        }
        let dimensions =
            image::ImageReader::with_format(Cursor::new(&png), image::ImageFormat::Png)
                .into_dimensions()
                .ok()?;
        if dimensions != (width, height) {
            return None;
        }
        Some(ScreenPreview {
            id: self.id,
            recipient: self.recipient,
            selection: ScreenSelection {
                source_id: self.selection_id.raw_value().to_string(),
                display_crop: self.display_crop,
            },
            source_size: ScreenSize {
                width: source_width,
                height: source_height,
            },
            width: width as usize,
            height: height as usize,
            png: png.into(),
        })
    }
}

fn bounded_source(width: u32, height: u32) -> bool {
    width != 0
        && height != 0
        && width <= MAX_SOURCE_EDGE
        && height <= MAX_SOURCE_EDGE
        && u64::from(width) * u64::from(height) <= MAX_SOURCE_PIXELS
}

pub(super) struct PendingVisual {
    pub(super) request: VisualQuestion,
    pub(super) question: String,
    pub(super) png: Arc<[u8]>,
    pub(super) event: Arc<RevocationEvent>,
}

struct ActiveVisual {
    id: VisualSnapshotId,
    event: Arc<RevocationEvent>,
    receipt: Option<oneshot::Sender<bool>>,
    _closed: ScreenSourceClosedSubscription,
}

#[derive(Default)]
pub(super) struct VisualOwner(Mutex<Option<ActiveVisual>>);

impl VisualOwner {
    pub(super) fn prepare(
        &self,
        preview: ScreenPreview,
        now: u64,
        remaining: Duration,
        question: &str,
        source: &WindowsScreenSource,
        end: &watch::Sender<Option<Instant>>,
    ) -> Result<(PendingVisual, oneshot::Receiver<bool>), ScreenContextError> {
        let ttl = u64::try_from(remaining.as_nanos()).map_err(|_| ScreenContextError::Stale)?;
        if ttl == 0 || ttl > MAX_PREVIEW_NS {
            return Err(ScreenContextError::Stale);
        }
        let expires_at = now.checked_add(ttl).ok_or(ScreenContextError::Stale)?;
        if source.current_size()? != preview.source_size {
            return Err(ScreenContextError::Stale);
        }
        let event = Arc::new(RevocationEvent::new().map_err(|_| ScreenContextError::Stale)?);
        let closed = source.subscribe_closed({
            let event = event.clone();
            let end = end.clone();
            move || signal(&event, &end)
        })?;
        if event.is_signalled() {
            return Err(ScreenContextError::Stale);
        }
        let request = VisualQuestion {
            id: preview.id,
            selection_id: VisualSnapshotId::from_uuid(
                preview
                    .selection
                    .source_id
                    .parse()
                    .map_err(|_| ScreenContextError::Stale)?,
            ),
            recipient: preview.recipient,
            source_size: [preview.source_size.width, preview.source_size.height],
            display_crop: preview.selection.display_crop,
            encoded_size: [
                u32::try_from(preview.width).map_err(|_| ScreenContextError::Stale)?,
                u32::try_from(preview.height).map_err(|_| ScreenContextError::Stale)?,
            ],
            expires_at,
            image_bytes: preview.png.len(),
            revoke_handle: 0,
        };
        let (receipt, received) = oneshot::channel();
        let mut active = self.0.lock();
        if let Some(previous) = active.replace(ActiveVisual {
            id: request.id,
            event: event.clone(),
            receipt: Some(receipt),
            _closed: closed,
        }) {
            signal(&previous.event, end);
        }
        Ok((
            PendingVisual {
                request,
                question: question.to_owned(),
                png: preview.png,
                event,
            },
            received,
        ))
    }

    pub(super) fn accept_receipt(&self, id: VisualSnapshotId, accepted: bool) {
        if let Some(active) = self.0.lock().as_mut().filter(|current| current.id == id) {
            if let Some(receipt) = active.receipt.take() {
                let _ = receipt.send(accepted && !active.event.is_signalled());
            }
        }
    }

    pub(super) fn retire(&self, end: &watch::Sender<Option<Instant>>) {
        if let Some(active) = self.0.lock().take() {
            signal(&active.event, end);
        }
    }

    pub(super) fn disconnected(&self) {
        // Supervision has confirmed Job retirement or never started a child.
        // Drop the pending receipt and source subscription in either case.
        drop(self.0.lock().take());
    }
}

fn signal(event: &RevocationEvent, end: &watch::Sender<Option<Instant>>) {
    if event.signal().is_err() {
        // Losing the native visual fence requires immediate owned Job retirement.
        end.send_replace(Some(Instant::now()));
    }
}
