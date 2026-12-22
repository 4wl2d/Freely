//! Track one panel’s source request, local preview and screen-sharing approval.

use super::screen_sources::{allows_crop, context_sources};
use base64::{engine::general_purpose::STANDARD, Engine};
use freely_app::{ScreenIntentToken, ScreenSelection, SessionCoordinator};
use freely_core::{GenerationId, ScreenContextMode, SessionPhase, VisualSnapshotId};
use freely_desktop::macos_screen_context::{
    MacScreenContext, ScreenContextError, ScreenPreview, ScreenSourceLoss,
};
use freely_mac_host::protocol::{
    ScreenContextAction, ScreenContextData, ScreenContextFailure, ScreenContextPreview,
    ScreenContextReply, ScreenContextRequest, ScreenContextRoute, ScreenContextSource,
    SessionEvent, MAX_SCREEN_PREVIEW_PNG_BYTES,
};
use freely_platform_mac::screen_capture::{
    screen_capture_authorized, shareable_screen_sources, ScreenCaptureError,
};
use std::{
    collections::HashMap,
    future::{pending, Future},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

const SOURCE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const MAX_QUESTION_UTF16: usize = 32 * 1024;

struct PreviewTicket {
    id: VisualSnapshotId,
    wire_id: String,
}

enum PreviewApproval {
    OneFrame,
    Automatic,
}

struct OwnedPanel {
    revision: u64,
    last_request: u64,
    sources: HashMap<String, Option<[u32; 2]>>,
    preview: Option<PreviewTicket>,
    selected: bool,
}

struct ReplyTarget {
    panel_revision: u64,
    request_id: u64,
    route: ScreenContextRoute,
}

impl ReplyTarget {
    fn reply(self, result: Result<ScreenContextData, ScreenContextFailure>) -> SessionEvent {
        SessionEvent::ScreenContext {
            panel_revision: self.panel_revision,
            reply: ScreenContextReply {
                request_id: self.request_id,
                route: self.route,
                result,
            },
        }
    }
}

pub(super) enum CompletedWork {
    Sources(Vec<ScreenContextSource>),
    PermissionGranted,
    Preview(ScreenPreview),
    SourceCheck,
}

type ScreenWork = Pin<Box<dyn Future<Output = Result<CompletedWork, ScreenContextFailure>> + Send>>;

struct PendingWork {
    target: Option<ReplyTarget>,
    work: ScreenWork,
}

pub(super) struct ScreenContextSession {
    capture: Arc<MacScreenContext>,
    panel: Option<OwnedPanel>,
    retired_panel: Option<u64>,
    pending: Option<PendingWork>,
    check_after: Instant,
}

impl ScreenContextSession {
    pub(super) fn new(capture: Arc<MacScreenContext>) -> Self {
        Self {
            capture,
            panel: None,
            retired_panel: None,
            pending: None,
            check_after: Instant::now(),
        }
    }

    pub(super) fn route(
        &self,
        coordinator: &SessionCoordinator,
        hidden: bool,
    ) -> Option<ScreenContextRoute> {
        if hidden
            || !matches!(
                coordinator.phase(),
                SessionPhase::Running | SessionPhase::Recovering
            )
        {
            return None;
        }
        let recipient = self.capture.recipient()?;
        Some(ScreenContextRoute {
            session_id: coordinator
                .slices
                .session_status
                .borrow()
                .session_id?
                .to_string(),
            provider: recipient.provider_label.clone(),
            model: recipient.model_id.clone(),
        })
    }

    pub(super) fn request(
        &mut self,
        coordinator: &SessionCoordinator,
        panel_revision: u64,
        request: ScreenContextRequest,
        hidden: bool,
        request_permission: impl FnOnce() -> oneshot::Receiver<bool>,
    ) -> Option<SessionEvent> {
        let target = ReplyTarget {
            panel_revision,
            request_id: request.request_id,
            route: request.route,
        };
        let Some(route) = self.route(coordinator, hidden) else {
            return Some(target.reply(Err(ScreenContextFailure::Unavailable)));
        };
        if target.route != route
            || !self.claim_panel(coordinator, panel_revision, target.request_id)
        {
            return Some(target.reply(Err(ScreenContextFailure::Stale)));
        }
        let work: ScreenWork = match request.action {
            ScreenContextAction::List => {
                self.review(coordinator, None);
                self.panel.as_mut().expect("claimed panel").sources.clear();
                Box::pin(list_sources())
            }
            ScreenContextAction::RequestPermission => {
                self.review(coordinator, None);
                let permission = request_permission();
                Box::pin(async move {
                    if permission.await.unwrap_or(false) {
                        Ok(CompletedWork::PermissionGranted)
                    } else {
                        Err(ScreenContextFailure::PermissionRequired)
                    }
                })
            }
            ScreenContextAction::Preview {
                source_id,
                display_crop,
            } => {
                self.review(coordinator, None);
                let display_size_points = self
                    .panel
                    .as_ref()
                    .expect("claimed panel")
                    .sources
                    .get(&source_id)
                    .copied();
                let Some(display_size_points) = display_size_points else {
                    return Some(target.reply(Err(ScreenContextFailure::SourceUnavailable)));
                };
                if !allows_crop(display_size_points, display_crop) {
                    return Some(target.reply(Err(ScreenContextFailure::SourceUnavailable)));
                }
                let chosen = ScreenSelection {
                    source_id,
                    display_crop,
                };
                if !self.review(coordinator, Some(chosen)) {
                    return Some(target.reply(Err(ScreenContextFailure::Stale)));
                }
                let capture = self.capture.clone();
                Box::pin(async move {
                    capture
                        .preview_bounded(MAX_SCREEN_PREVIEW_PNG_BYTES)
                        .await
                        .map(CompletedWork::Preview)
                        .map_err(context_failure)
                })
            }
            ScreenContextAction::SendOnce {
                preview_id,
                question,
            } => {
                let result = self.send_once(coordinator, &preview_id, &question);
                return Some(target.reply(result));
            }
            ScreenContextAction::RetryOnce {
                preview_id,
                generation,
            } => {
                let generation = GenerationId::from_uuid(Uuid::from_bytes(generation));
                let result = self.retry_once(coordinator, &preview_id, generation);
                return Some(target.reply(result));
            }
            ScreenContextAction::EnableAutomatic { preview_id } => {
                let result = self
                    .approve_preview(coordinator, &preview_id, PreviewApproval::Automatic)
                    .map(|_| ScreenContextData::AutomaticEnabled);
                return Some(target.reply(result));
            }
            ScreenContextAction::Revoke => {
                self.review(coordinator, None);
                return Some(target.reply(Ok(ScreenContextData::Revoked)));
            }
        };
        self.pending = Some(PendingWork {
            target: Some(target),
            work,
        });
        None
    }

    fn claim_panel(
        &mut self,
        coordinator: &SessionCoordinator,
        revision: u64,
        request_id: u64,
    ) -> bool {
        if request_id == 0
            || self
                .retired_panel
                .is_some_and(|retired| revision <= retired)
        {
            return false;
        }
        if let Some(panel) = &mut self.panel {
            if panel.revision == revision {
                if request_id <= panel.last_request {
                    return false;
                }
                panel.last_request = request_id;
                return true;
            }
            if revision < panel.revision {
                return false;
            }
            self.revoke(coordinator);
        }
        self.panel = Some(OwnedPanel {
            revision,
            last_request: request_id,
            sources: HashMap::new(),
            preview: None,
            selected: false,
        });
        true
    }

    fn send_once(
        &mut self,
        coordinator: &SessionCoordinator,
        preview_id: &str,
        question: &str,
    ) -> Result<ScreenContextData, ScreenContextFailure> {
        let question = question.trim();
        if question.is_empty() || question.encode_utf16().count() > MAX_QUESTION_UTF16 {
            return Err(ScreenContextFailure::EmptyQuestion);
        }
        self.approve_preview(coordinator, preview_id, PreviewApproval::OneFrame)?;
        coordinator.answer_now(question, true, false);
        Ok(ScreenContextData::Sent)
    }

    fn approve_preview(
        &mut self,
        coordinator: &SessionCoordinator,
        preview_id: &str,
        approval: PreviewApproval,
    ) -> Result<ScreenIntentToken, ScreenContextFailure> {
        let Some(panel) = self.panel.as_mut() else {
            return Err(ScreenContextFailure::Stale);
        };
        if !panel
            .preview
            .as_ref()
            .is_some_and(|ticket| ticket.wire_id == preview_id)
        {
            return Err(ScreenContextFailure::Stale);
        }
        let ticket = panel.preview.take().expect("matching preview");
        self.pending = None;
        let Some(recipient) = self.capture.recipient() else {
            self.revoke(coordinator);
            return Err(ScreenContextFailure::Unavailable);
        };
        if !screen_capture_authorized() {
            self.revoke(coordinator);
            return Err(ScreenContextFailure::PermissionRequired);
        }
        let (confirmation, mode) = match approval {
            PreviewApproval::OneFrame => (
                self.capture.confirm_one_frame(ticket.id, recipient),
                ScreenContextMode::Manual,
            ),
            PreviewApproval::Automatic => (
                self.capture.confirm_automatic(ticket.id, recipient),
                ScreenContextMode::Automatic,
            ),
        };
        if let Err(error) = confirmation {
            self.review(coordinator, None);
            return Err(context_failure(error));
        }
        let intent = coordinator.prepare_screen_consent(mode);
        if !coordinator.commit_screen_intent(intent)
            || !matches!(
                coordinator.phase(),
                SessionPhase::Running | SessionPhase::Recovering
            )
        {
            self.revoke(coordinator);
            return Err(ScreenContextFailure::Stale);
        }
        Ok(intent)
    }

    fn retry_once(
        &mut self,
        coordinator: &SessionCoordinator,
        preview_id: &str,
        generation: GenerationId,
    ) -> Result<ScreenContextData, ScreenContextFailure> {
        if !coordinator.can_retry_answer_with_screen(generation) {
            return Err(ScreenContextFailure::Stale);
        }
        let consent = self.approve_preview(coordinator, preview_id, PreviewApproval::OneFrame)?;
        if !coordinator.retry_answer(generation, Some(consent)) {
            self.revoke(coordinator);
            return Err(ScreenContextFailure::Stale);
        }
        Ok(ScreenContextData::Sent)
    }

    pub(super) async fn next_work(&mut self) -> Result<CompletedWork, ScreenContextFailure> {
        match &mut self.pending {
            Some(pending) => pending.work.as_mut().await,
            None => pending().await,
        }
    }

    pub(super) fn finish_work(
        &mut self,
        coordinator: &SessionCoordinator,
        result: Result<CompletedWork, ScreenContextFailure>,
        hidden: bool,
    ) -> Option<SessionEvent> {
        let completed = self.pending.take()?;
        let Some(target) = completed.target else {
            let failure = result.err()?;
            let route = self.route(coordinator, hidden)?;
            return self.invalidate(coordinator, &route, failure);
        };
        if self.route(coordinator, hidden).as_ref() != Some(&target.route) {
            self.revoke(coordinator);
            return Some(target.reply(Err(ScreenContextFailure::Stale)));
        }
        let panel = self
            .panel
            .as_mut()
            .filter(|panel| panel.revision == target.panel_revision)?;
        let result = result.and_then(|completed| match completed {
            CompletedWork::Sources(sources) => {
                panel.sources = sources
                    .iter()
                    .map(|source| (source.id.clone(), source.display_size_points))
                    .collect();
                Ok(ScreenContextData::Sources(sources))
            }
            CompletedWork::PermissionGranted => Ok(ScreenContextData::PermissionGranted),
            CompletedWork::Preview(preview) => {
                let width = u32::try_from(preview.width)
                    .map_err(|_| ScreenContextFailure::PreviewTooLarge)?;
                let height = u32::try_from(preview.height)
                    .map_err(|_| ScreenContextFailure::PreviewTooLarge)?;
                let wire_id = preview.id.raw_value().to_string();
                panel.preview = Some(PreviewTicket {
                    id: preview.id,
                    wire_id: wire_id.clone(),
                });
                panel.selected = true;
                self.check_after = Instant::now() + SOURCE_CHECK_INTERVAL;
                Ok(ScreenContextData::Preview(ScreenContextPreview {
                    preview_id: wire_id,
                    source_id: preview.selection.source_id,
                    width,
                    height,
                    png_base64: STANDARD.encode(preview.png.as_ref()),
                }))
            }
            CompletedWork::SourceCheck => Err(ScreenContextFailure::Stale),
        });
        if result.is_err() {
            self.review(coordinator, None);
        }
        Some(target.reply(result))
    }

    pub(super) fn tick(
        &mut self,
        coordinator: &SessionCoordinator,
        route: Option<&ScreenContextRoute>,
    ) -> Option<SessionEvent> {
        let Some(route) = route else {
            if self.pending.is_some() || self.panel.as_ref().is_some_and(|panel| panel.selected) {
                self.revoke(coordinator);
            }
            return None;
        };
        if self.capture.expire_preview() {
            return self.invalidate(coordinator, route, ScreenContextFailure::Stale);
        }
        if self.pending.is_none()
            && self.panel.as_ref().is_some_and(|panel| panel.selected)
            && Instant::now() >= self.check_after
        {
            self.check_after = Instant::now() + SOURCE_CHECK_INTERVAL;
            let capture = self.capture.clone();
            self.pending = Some(PendingWork {
                target: None,
                work: Box::pin(async move {
                    capture
                        .refresh_source_availability()
                        .await
                        .map(|()| CompletedWork::SourceCheck)
                        .map_err(context_failure)
                }),
            });
        }
        None
    }

    pub(super) fn source_losses(&self) -> watch::Receiver<Option<ScreenSourceLoss>> {
        self.capture.source_losses()
    }

    pub(super) fn source_lost(
        &mut self,
        coordinator: &SessionCoordinator,
        loss: Option<ScreenSourceLoss>,
        hidden: bool,
    ) -> Option<SessionEvent> {
        let loss = loss.filter(|loss| self.capture.is_current_loss(loss))?;
        let Some(route) = self.route(coordinator, hidden) else {
            self.revoke(coordinator);
            return None;
        };
        self.invalidate(coordinator, &route, native_failure(loss.error))
    }

    fn invalidate(
        &mut self,
        coordinator: &SessionCoordinator,
        route: &ScreenContextRoute,
        failure: ScreenContextFailure,
    ) -> Option<SessionEvent> {
        let panel = self.panel.as_ref().filter(|panel| panel.selected)?;
        let (panel_revision, reviewing) = (panel.revision, panel.preview.is_some());
        if reviewing {
            // Nobody approved this picture, so no answer rests on it.
            self.review(coordinator, None);
        } else {
            self.revoke(coordinator);
        }
        Some(
            ReplyTarget {
                panel_revision,
                request_id: 0,
                route: route.clone(),
            }
            .reply(Err(failure)),
        )
    }

    pub(super) fn revoke_from_host(
        &mut self,
        coordinator: &SessionCoordinator,
        revision: u64,
        retire_panel: bool,
    ) {
        if retire_panel && self.retired_panel.is_none_or(|retired| revision > retired) {
            self.retired_panel = Some(revision);
        }
        if self.panel.as_ref().is_some_and(|panel| {
            panel.revision == revision || (retire_panel && panel.revision < revision)
        }) {
            self.revoke(coordinator);
            if retire_panel {
                self.panel = None;
            }
        }
    }

    /// Give up the picture under review and take the next choice, if any.
    /// Answers from pictures that were already sent stay; turning automatic
    /// pictures off takes back everything they showed.
    fn review(
        &mut self,
        coordinator: &SessionCoordinator,
        choice: Option<ScreenSelection>,
    ) -> bool {
        let intent = coordinator.prepare_screen_review(choice);
        let current = coordinator.commit_screen_intent(intent);
        self.forget_preview();
        current
    }

    /// Withdraw screen context together with everything pictures showed.
    pub(super) fn revoke(&mut self, coordinator: &SessionCoordinator) {
        coordinator.set_screen_mode(ScreenContextMode::Off);
        coordinator.select_screen(None);
        self.forget_preview();
    }

    fn forget_preview(&mut self) {
        self.pending = None;
        self.capture.discard_preview();
        if let Some(panel) = &mut self.panel {
            panel.preview = None;
            panel.selected = false;
        }
    }
}

async fn list_sources() -> Result<CompletedWork, ScreenContextFailure> {
    let sources = shareable_screen_sources().await.map_err(native_failure)?;
    Ok(CompletedWork::Sources(context_sources(sources)))
}

fn context_failure(error: ScreenContextError) -> ScreenContextFailure {
    match error {
        ScreenContextError::Native(error) => native_failure(error),
        ScreenContextError::RecipientUnavailable => ScreenContextFailure::Unavailable,
        _ => ScreenContextFailure::Stale,
    }
}

fn native_failure(error: ScreenCaptureError) -> ScreenContextFailure {
    match error {
        ScreenCaptureError::PermissionRequired => ScreenContextFailure::PermissionRequired,
        ScreenCaptureError::FrameTooLarge => ScreenContextFailure::PreviewTooLarge,
        ScreenCaptureError::InvalidSource
        | ScreenCaptureError::InvalidRegion
        | ScreenCaptureError::SourceUnavailable => ScreenContextFailure::SourceUnavailable,
        _ => ScreenContextFailure::Unavailable,
    }
}
