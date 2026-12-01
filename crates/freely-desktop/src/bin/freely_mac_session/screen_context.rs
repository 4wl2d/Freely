use base64::{engine::general_purpose::STANDARD, Engine};
use freely_app::{ScreenSelection, SessionCoordinator};
use freely_core::{ScreenContextMode, SessionPhase, VisualSnapshotId};
use freely_desktop::macos_screen_context::{MacScreenContext, ScreenContextError, ScreenPreview};
use freely_mac_host::protocol::{
    ScreenContextAction, ScreenContextData, ScreenContextFailure, ScreenContextPreview,
    ScreenContextReply, ScreenContextRequest, ScreenContextRoute, ScreenContextSource,
    SessionEvent, MAX_SCREEN_PREVIEW_PNG_BYTES,
};
use freely_platform_mac::screen_capture::{
    screen_capture_authorized, shareable_screen_sources, ScreenCaptureError, ScreenSourceId,
};
use std::{
    collections::HashSet,
    future::{pending, Future},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const SOURCE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const MAX_SOURCES: usize = 96;
const MAX_QUESTION_UTF16: usize = 32 * 1024;

struct PreviewTicket {
    id: VisualSnapshotId,
    wire_id: String,
}

struct OwnedPanel {
    revision: u64,
    last_request: u64,
    sources: HashSet<String>,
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
    pub(super) capture: Arc<MacScreenContext>,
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
                self.revoke(coordinator);
                self.panel.as_mut().expect("claimed panel").sources.clear();
                Box::pin(list_sources())
            }
            ScreenContextAction::RequestPermission => {
                self.revoke(coordinator);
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
                self.revoke(coordinator);
                if !self
                    .panel
                    .as_ref()
                    .expect("claimed panel")
                    .sources
                    .contains(&source_id)
                {
                    return Some(target.reply(Err(ScreenContextFailure::SourceUnavailable)));
                }
                let intent = coordinator.prepare_screen_selection(Some(ScreenSelection {
                    source_id,
                    display_crop,
                }));
                if !coordinator.commit_screen_intent(intent) {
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
            ScreenContextAction::Revoke => {
                self.revoke(coordinator);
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
            sources: HashSet::new(),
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
        if let Err(error) = self.capture.confirm_one_frame(ticket.id, recipient) {
            self.revoke(coordinator);
            return Err(context_failure(error));
        }
        let intent = coordinator.prepare_screen_consent(ScreenContextMode::Manual);
        if !coordinator.commit_screen_intent(intent)
            || !matches!(
                coordinator.phase(),
                SessionPhase::Running | SessionPhase::Recovering
            )
        {
            self.revoke(coordinator);
            return Err(ScreenContextFailure::Stale);
        }
        coordinator.answer_now(question, true, false);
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
                panel.sources = sources.iter().map(|source| source.id.clone()).collect();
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
            self.revoke(coordinator);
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

    pub(super) fn invalidate(
        &mut self,
        coordinator: &SessionCoordinator,
        route: &ScreenContextRoute,
        failure: ScreenContextFailure,
    ) -> Option<SessionEvent> {
        let panel_revision = self.panel.as_ref().filter(|panel| panel.selected)?.revision;
        self.revoke(coordinator);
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

    pub(super) fn revoke(&mut self, coordinator: &SessionCoordinator) {
        self.pending = None;
        coordinator.set_screen_mode(ScreenContextMode::Off);
        coordinator.select_screen(None);
        self.capture.discard_preview();
        if let Some(panel) = &mut self.panel {
            panel.preview = None;
            panel.selected = false;
        }
    }
}

async fn list_sources() -> Result<CompletedWork, ScreenContextFailure> {
    let sources = shareable_screen_sources().await.map_err(native_failure)?;
    let sources = sources
        .into_iter()
        .take(MAX_SOURCES)
        .map(|source| {
            let is_display = matches!(source.id, ScreenSourceId::Display { .. });
            let mut label = source
                .window_title
                .filter(|title| !title.trim().is_empty())
                .or(source.application_name)
                .unwrap_or_else(|| format!("{} × {}", source.width_points, source.height_points));
            label.retain(|character| !character.is_control());
            ScreenContextSource {
                id: source.id.to_string(),
                label: label.chars().take(160).collect(),
                is_display,
            }
        })
        .collect();
    Ok(CompletedWork::Sources(sources))
}

fn context_failure(error: ScreenContextError) -> ScreenContextFailure {
    match error {
        ScreenContextError::Native(error) => native_failure(error),
        ScreenContextError::RecipientUnavailable => ScreenContextFailure::Unavailable,
        _ => ScreenContextFailure::Stale,
    }
}

pub(super) fn native_failure(error: ScreenCaptureError) -> ScreenContextFailure {
    match error {
        ScreenCaptureError::PermissionRequired => ScreenContextFailure::PermissionRequired,
        ScreenCaptureError::FrameTooLarge => ScreenContextFailure::PreviewTooLarge,
        ScreenCaptureError::InvalidSource
        | ScreenCaptureError::InvalidRegion
        | ScreenCaptureError::SourceUnavailable => ScreenContextFailure::SourceUnavailable,
        _ => ScreenContextFailure::Unavailable,
    }
}
