//! Keeps a preview and its approval in the capture process. The panel gets
//! pixels to display and an opaque token to confirm. It cannot replace pixels.

use freely_app::{CapturedVisualFrame, ScreenCapturing, ScreenSelection};
use freely_core::{ScreenContextMode, VisualSnapshotId};
use freely_platform_mac::screen_capture::{
    capture_still, capture_still_bounded, verify_screen_selection, ScreenCaptureError,
    ScreenCaptureSelection, ScreenFrame, ScreenGeometry,
};
use parking_lot::Mutex;
use std::{
    fmt,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const PREVIEW_LIFETIME: Duration = Duration::from_secs(30);

/// The session owner constructs this only for its frozen, vision-capable route.
/// The connection identifier is opaque and must distinguish endpoint and account.
#[derive(Clone, PartialEq, Eq)]
pub struct ScreenContextRecipient {
    pub connection_id: String,
    pub provider_label: String,
    pub model_id: String,
}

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
    preparing_preview: Option<VisualSnapshotId>,
    preview: Option<StagedPreview>,
    approval: Option<Approval>,
}

impl State {
    fn reviewed_selection(&self) -> Result<ScreenCaptureSelection, ScreenContextError> {
        let mut native = native_selection(self.selection()?)?;
        native.reviewed_geometry = match &self.approval {
            Some(Approval::OneFrame(preview)) => Some(preview.geometry),
            Some(Approval::Automatic(geometry)) => Some(*geometry),
            None => self.preview.as_ref().map(|preview| preview.geometry),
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
            .preview
            .as_ref()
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
            if state.preparing_preview.is_some() {
                return Err(ScreenContextError::PreviewInProgress);
            }
            let selection = state.selection()?.clone();
            let native = native_selection(&selection)?;
            state.preview = None;
            state.approval = None;
            state.preparing_preview = Some(id);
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
            if state.revision != revision || state.preparing_preview != Some(id) {
                return Err(ScreenContextError::Stale);
            }
            state.preview = Some(StagedPreview {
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
            state.approval = None;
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
        let current = self
            .recipient()
            .ok_or(ScreenContextError::RecipientUnavailable)?;
        if recipient != current {
            return Err(ScreenContextError::RecipientChanged);
        }
        let mut state = self.state.lock();
        if state.mode != ScreenContextMode::Off {
            return Err(ScreenContextError::ContextStillEnabled);
        }
        let Some(preview) = state
            .preview
            .as_ref()
            .filter(|preview| preview.frame.id == id)
        else {
            return Err(ScreenContextError::ConfirmationRequired);
        };
        if Instant::now() >= preview.expires_at {
            state.preview = None;
            return Err(ScreenContextError::ConfirmationRequired);
        }
        let preview = state.preview.take().expect("preview validated under lock");
        state.approval = Some(approve(preview));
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
                && state.preview.is_none()
                && state.approval.is_none()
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
                ScreenContextMode::Manual if manual => match state.approval.take() {
                    Some(Approval::OneFrame(preview)) if Instant::now() < preview.expires_at => {
                        Some(preview)
                    }
                    _ => return Err(ScreenContextError::ConfirmationRequired),
                },
                ScreenContextMode::Automatic
                    if matches!(state.approval, Some(Approval::Automatic(_))) =>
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
            state.approval = None;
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
        state.preparing_preview = None;
        state.preview = None;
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
            state.approval = None;
        } else if state.mode != mode {
            state.mode = mode;
            state.approval = state
                .approval
                .take()
                .filter(|approval| approval.mode() == mode);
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

    fn is_current(&self, captured: &CapturedVisualFrame) -> bool {
        let state = self.state.lock();
        state.mode != ScreenContextMode::Off && state.revision == captured.selection_revision
    }

    fn clear(&self) {
        let mut state = self.state.lock();
        state.mode = ScreenContextMode::Off;
        state.selection = None;
        state.approval = None;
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
        if state.preparing_preview == Some(self.id) {
            state.preparing_preview = None;
        }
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
mod tests {
    use super::*;
    use std::future;

    fn recipient() -> ScreenContextRecipient {
        ScreenContextRecipient {
            connection_id: "model-route-and-account".into(),
            provider_label: "Fixture endpoint".into(),
            model_id: "vision-model".into(),
        }
    }

    fn selection(source_id: &str) -> Option<ScreenSelection> {
        Some(ScreenSelection {
            source_id: source_id.into(),
            display_crop: None,
        })
    }

    fn frame(marker: u8) -> ScreenFrame {
        ScreenFrame {
            source_geometry: ScreenGeometry {
                width_points: 1440.,
                height_points: 900.,
                point_pixel_scale: 2.,
            },
            width: 1,
            height: 1,
            png: vec![marker],
        }
    }

    async fn fixture_preview(context: &MacScreenContext) -> ScreenPreview {
        context
            .preview_with(|_| future::ready(Ok(frame(10))))
            .await
            .unwrap()
    }

    async fn no_native_capture(
        _: ScreenCaptureSelection,
    ) -> Result<ScreenFrame, ScreenCaptureError> {
        panic!("one-frame confirmation must use the preview's pixels")
    }

    #[tokio::test]
    async fn manual_consent_consumes_only_the_bytes_previewed_for_the_confirmed_route() {
        let recipient = recipient();
        let context = MacScreenContext::new(Some(recipient.clone()));
        let selection = selection("window:113:123");
        context.configure(ScreenContextMode::Off, selection.clone());
        let preview = fixture_preview(&context).await;
        let wrong_recipient = ScreenContextRecipient {
            connection_id: "another-account".into(),
            ..recipient.clone()
        };
        assert_eq!(
            context.confirm_one_frame(preview.id, &wrong_recipient),
            Err(ScreenContextError::RecipientChanged)
        );
        context.confirm_one_frame(preview.id, &recipient).unwrap();
        assert_eq!(
            context.confirm_one_frame(preview.id, &recipient),
            Err(ScreenContextError::ConfirmationRequired)
        );
        context.configure(ScreenContextMode::Manual, selection);
        let captured = context
            .capture_with(true, no_native_capture, |selection| {
                assert_eq!(selection.reviewed_geometry, Some(frame(10).source_geometry));
                future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(captured.png, &*preview.png);
        assert!(context.is_current(&captured));
        let replay = context
            .capture_with(true, no_native_capture, |_| future::ready(Ok(())))
            .await;
        assert!(matches!(
            replay,
            Err(ScreenContextError::ConfirmationRequired)
        ));
        context.clear();
        assert!(!context.is_current(&captured));
    }

    #[tokio::test]
    async fn automatic_capture_requires_its_own_consent_and_uses_a_fresh_frame() {
        let recipient = recipient();
        let context = MacScreenContext::new(Some(recipient.clone()));
        let selection = selection("display:11");
        context.configure(ScreenContextMode::Off, selection.clone());
        let preview = fixture_preview(&context).await;
        context.confirm_one_frame(preview.id, &recipient).unwrap();
        context.configure(ScreenContextMode::Automatic, selection.clone());
        let denied = context
            .capture_with(false, no_native_capture, |_| future::ready(Ok(())))
            .await;
        assert!(matches!(
            denied,
            Err(ScreenContextError::ConfirmationRequired)
        ));

        context.configure(ScreenContextMode::Off, selection.clone());
        let preview = fixture_preview(&context).await;
        context.confirm_automatic(preview.id, &recipient).unwrap();
        context.configure(ScreenContextMode::Automatic, selection);
        let captured = context
            .capture_with(
                false,
                |_| future::ready(Ok(frame(20))),
                |_| async { panic!("automatic capture performs its own native selection check") },
            )
            .await
            .unwrap();
        assert_eq!(captured.png, vec![20]);
        assert!(context.is_current(&captured));
    }

    #[tokio::test]
    async fn automatic_capture_retires_a_changed_source_until_a_new_review() {
        let recipient = recipient();
        let context = MacScreenContext::new(Some(recipient.clone()));
        let source = selection("window:31:95");
        context.configure(ScreenContextMode::Off, source.clone());
        let preview = fixture_preview(&context).await;
        context.confirm_automatic(preview.id, &recipient).unwrap();
        context.configure(ScreenContextMode::Automatic, source);
        let lost = context
            .capture_with(
                false,
                |selection| {
                    // The user's 1x1 encoded preview came from a much larger native source.
                    assert_eq!(selection.reviewed_geometry, Some(frame(10).source_geometry));
                    future::ready(Err(ScreenCaptureError::SourceUnavailable))
                },
                |_| future::ready(Ok(())),
            )
            .await;
        assert!(matches!(
            lost,
            Err(ScreenContextError::Native(
                ScreenCaptureError::SourceUnavailable
            ))
        ));
        assert!(matches!(
            context
                .capture_with(false, no_native_capture, |_| future::ready(Ok(())))
                .await,
            Err(ScreenContextError::ContextOff)
        ));
    }

    #[tokio::test]
    async fn changing_the_selection_revokes_the_preview_and_its_in_flight_capture() {
        let recipient = recipient();
        let context = MacScreenContext::new(Some(recipient.clone()));
        context.configure(ScreenContextMode::Off, selection("display:1"));
        let old_preview = fixture_preview(&context).await;
        let (started, loading) = tokio::sync::oneshot::channel();
        let pending = context.preview_with(|_| async {
            started.send(()).unwrap();
            future::pending().await
        });
        tokio::pin!(pending);
        tokio::select! {
            result = &mut pending => assert!(matches!(result, Err(ScreenContextError::Stale))),
            result = loading => {
                result.unwrap();
                context.configure(ScreenContextMode::Off, selection("display:2"));
            }
        }
        assert!(matches!(pending.await, Err(ScreenContextError::Stale)));
        assert_eq!(
            context.confirm_one_frame(old_preview.id, &recipient),
            Err(ScreenContextError::ConfirmationRequired)
        );
        assert_eq!(
            fixture_preview(&context).await.selection.source_id,
            "display:2"
        );
    }

    #[tokio::test]
    async fn source_loss_prevents_sending_a_preview_and_cannot_clear_a_later_selection() {
        let recipient = recipient();
        let context = MacScreenContext::new(Some(recipient.clone()));
        let mut losses = context.source_losses();
        let source = selection("display:1");
        context.configure(ScreenContextMode::Off, source.clone());
        let preview = fixture_preview(&context).await;
        context.confirm_one_frame(preview.id, &recipient).unwrap();
        context.configure(ScreenContextMode::Manual, source);
        let result = context
            .capture_with(true, no_native_capture, |_| {
                future::ready(Err(ScreenCaptureError::SourceUnavailable))
            })
            .await;
        assert!(matches!(
            result,
            Err(ScreenContextError::Native(
                ScreenCaptureError::SourceUnavailable
            ))
        ));
        losses.changed().await.unwrap();
        let loss = losses.borrow_and_update().clone().unwrap();
        assert!(context.is_current_loss(&loss));
        context.configure(ScreenContextMode::Off, selection("display:2"));
        assert!(!context.is_current_loss(&loss));
    }

    #[tokio::test]
    async fn unverified_recipient_never_attempts_preview_capture() {
        let context = MacScreenContext::new(None);
        context.configure(ScreenContextMode::Off, selection("display:1"));
        assert!(matches!(
            context.preview_with(no_native_capture).await,
            Err(ScreenContextError::RecipientUnavailable),
        ));
    }

    #[tokio::test]
    async fn an_expired_or_discarded_preview_does_not_leave_an_approval() {
        let recipient = recipient();
        let context = MacScreenContext::new(Some(recipient.clone()));
        let source = selection("display:1");
        context.configure(ScreenContextMode::Off, source.clone());
        let expired = fixture_preview(&context).await;
        context.state.lock().preview.as_mut().unwrap().expires_at = Instant::now();
        assert_eq!(
            context.confirm_one_frame(expired.id, &recipient),
            Err(ScreenContextError::ConfirmationRequired)
        );
        let pending = fixture_preview(&context).await;
        context.confirm_one_frame(pending.id, &recipient).unwrap();
        context.discard_preview();
        context.configure(ScreenContextMode::Manual, source);
        let captured = context
            .capture_with(true, no_native_capture, |_| future::ready(Ok(())))
            .await;
        assert!(matches!(
            captured,
            Err(ScreenContextError::ConfirmationRequired)
        ));
    }
}
