use super::revocation::RevocationEvent;
use freely_app::{AnswerSlice, ScreenSelection};
use freely_core::{GenerationId, VisualSnapshotId};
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
    pub(super) expires_at: u64,
    pub(super) image_bytes: usize,
    pub(super) revoke_handle: u64,
    pub(super) stop_upload_handle: u64,
}

impl VisualQuestion {
    pub(super) fn remaining(&self) -> Option<Duration> {
        upload_remaining(self.expires_at, clock_ns())
    }

    pub(super) fn into_preview(self, png: Vec<u8>) -> Option<ScreenPreview> {
        let [source_width, source_height] = self.source_size;
        let [width, height] = self.encoded_size;
        checked_image(
            self.source_size,
            self.display_crop,
            self.encoded_size,
            self.image_bytes,
            &png,
        )?;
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

pub(super) fn approved_extent(
    [source_width, source_height]: [u32; 2],
    crop: Option<[i32; 4]>,
) -> Option<[u32; 2]> {
    if !bounded_source(source_width, source_height) {
        return None;
    }
    let Some([x, y, w, h]) = crop else {
        return Some([source_width, source_height]);
    };
    let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
    let (w, h) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
    (w >= 8 && h >= 8 && x.checked_add(w)? <= source_width && y.checked_add(h)? <= source_height)
        .then_some([w, h])
}

pub(super) fn checked_image(
    source: [u32; 2],
    crop: Option<[i32; 4]>,
    [width, height]: [u32; 2],
    image_bytes: usize,
    png: &[u8],
) -> Option<()> {
    let [review_width, review_height] = approved_extent(source, crop)?;
    if !(1..=MAX_ENCODED_EDGE).contains(&width)
        || !(1..=MAX_ENCODED_EDGE).contains(&height)
        || width > review_width
        || height > review_height
        || png.len() != image_bytes
        || png.len() > MAX_IMAGE_BYTES
    {
        return None;
    }
    let dimensions = image::ImageReader::with_format(Cursor::new(png), image::ImageFormat::Png)
        .into_dimensions()
        .ok()?;
    (dimensions == (width, height)).then_some(())
}

pub(super) fn upload_remaining(expires_at: u64, now: Option<u64>) -> Option<Duration> {
    let remaining = expires_at.checked_sub(now?)?;
    (remaining != 0 && remaining <= MAX_PREVIEW_NS).then(|| Duration::from_nanos(remaining))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum VisualRequest {
    Question(String),
    Retry(GenerationId),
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
    pub(super) action: VisualRequest,
    pub(super) png: Arc<[u8]>,
    pub(super) event: Arc<RevocationEvent>,
    pub(super) stop_upload: Arc<RevocationEvent>,
}

struct ActiveVisual {
    id: VisualSnapshotId,
    event: Arc<RevocationEvent>,
    stop_upload: Arc<RevocationEvent>,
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
        action: VisualRequest,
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
        let stop_upload = Arc::new(RevocationEvent::new().map_err(|_| ScreenContextError::Stale)?);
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
            stop_upload_handle: 0,
        };
        let (receipt, received) = oneshot::channel();
        let mut active = self.0.lock();
        if let Some(previous) = active.replace(ActiveVisual {
            id: request.id,
            event: event.clone(),
            stop_upload: stop_upload.clone(),
            receipt: Some(receipt),
            _closed: closed,
        }) {
            signal(&previous.event, end);
        }
        Ok((
            PendingVisual {
                request,
                action,
                png: preview.png,
                event,
                stop_upload,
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

    pub(super) fn stop_upload(
        &self,
        answer: &AnswerSlice,
        generation: GenerationId,
        end: &watch::Sender<Option<Instant>>,
    ) {
        if let Some(active) = self
            .0
            .lock()
            .as_ref()
            .filter(|current| stop_matches_review(answer, generation, current.id))
        {
            signal(&active.stop_upload, end);
        }
    }

    pub(super) fn disconnected(&self) {
        // Supervision has confirmed Job retirement or never started a child.
        // Drop the pending receipt and source subscription in either case.
        drop(self.0.lock().take());
    }
}

fn stop_matches_review(
    answer: &AnswerSlice,
    generation: GenerationId,
    review: VisualSnapshotId,
) -> bool {
    answer.controls.stop == Some(generation)
        && answer.presentation.active_identity().is_some_and(|active| {
            active.generation_id == generation
                && active.question_id.raw_value() == review.raw_value()
        })
}

fn signal(event: &RevocationEvent, end: &watch::Sender<Option<Instant>>) {
    if event.signal().is_err() {
        // Losing the native visual fence requires immediate owned Job retirement.
        end.send_replace(Some(Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{GenerationIdentity, QuestionId, QuestionState, SessionEpoch};

    #[test]
    fn absolute_upload_deadline_denies_new_chunks_at_expiry() {
        let deadline = MAX_PREVIEW_NS + 10;
        assert_eq!(
            upload_remaining(deadline, Some(10)),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            upload_remaining(deadline, Some(deadline - 1)),
            Some(Duration::from_nanos(1))
        );
        assert!(upload_remaining(deadline, Some(deadline)).is_none());
        assert!(upload_remaining(deadline, Some(deadline + 1)).is_none());
        assert!(upload_remaining(deadline, Some(9)).is_none());
        assert!(upload_remaining(deadline, None).is_none());
    }

    #[test]
    fn visual_retry_wire_names_the_failed_generation_without_replacement_text() {
        let id = GenerationId::new();
        let encoded = serde_json::to_value(VisualRequest::Retry(id)).unwrap();
        assert_eq!(encoded, serde_json::json!({ "retry": id }));
        assert!(matches!(
            serde_json::from_value::<VisualRequest>(encoded).unwrap(),
            VisualRequest::Retry(decoded) if decoded == id
        ));
        assert!(serde_json::from_value::<VisualRequest>(serde_json::json!({
            "retry": id,
            "question": "replacement text",
        }))
        .is_err());
    }

    #[test]
    fn stop_matches_only_the_active_generation_and_its_review_even_while_frozen() {
        let current = VisualSnapshotId::new();
        let replacement = VisualSnapshotId::new();
        let generation = GenerationId::new();
        let mut question = QuestionState::manual("Reviewed frame");
        question.id = QuestionId::from_uuid(current.raw_value());
        let identity = GenerationIdentity {
            session_epoch: SessionEpoch::new(1),
            generation_id: generation,
            question_id: question.id,
            question_revision: question.revision,
        };
        let mut answer = AnswerSlice::default();
        answer.presentation.begin(identity, question);
        answer.controls.stop = Some(generation);
        assert!(stop_matches_review(&answer, generation, current));
        assert!(!stop_matches_review(&answer, generation, replacement));
        assert!(!stop_matches_review(&answer, GenerationId::new(), current));
        answer.controls.stop = None;
        assert!(!stop_matches_review(&answer, generation, current));
        answer.presentation.pin();
        let mut question = QuestionState::manual("New reviewed frame");
        question.id = QuestionId::from_uuid(replacement.raw_value());
        let next = GenerationIdentity::new(identity.session_epoch, question.id, question.revision);
        answer.presentation.begin(next, question);
        answer.controls.stop = Some(next.generation_id);
        assert!(stop_matches_review(
            &answer,
            next.generation_id,
            replacement
        ));
        assert!(!stop_matches_review(&answer, next.generation_id, current));
        assert!(!stop_matches_review(&answer, generation, current));
    }
}
