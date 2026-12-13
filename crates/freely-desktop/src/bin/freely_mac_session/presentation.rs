use freely_app::{AnswerSlice, SessionCoordinator};
use freely_core::{AnswerLifecycle, AnswerState, GenerationIdentity, SessionEpoch, SessionPhase};
use freely_mac_host::protocol::{
    PresentationAction, PresentationData, PresentationFailure, PresentationPhase,
    PresentationReply, PresentationRequest, PresentationSource, PresentationStatus, SessionEvent,
    SessionSnapshot,
};
use freely_platform_mac::presentation_stream::{PresentationStream, PresentationStreamEvent};
use freely_platform_mac::presentation_window::PresentationWindow;
use freely_platform_mac::screen_capture::{
    screen_capture_authorized, shareable_screen_sources, verify_screen_selection,
    ScreenCaptureError, ScreenCaptureSelection, ScreenSourceId,
};
use objc2_foundation::MainThreadMarker;
use std::{
    collections::HashMap,
    future::{pending, Future},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

const MAX_SOURCES: usize = 96;
const SOURCE_RECHECK_INTERVAL: Duration = Duration::from_secs(2);
pub(super) const PUBLISHED_ANSWER_BYTES: usize = 48 * 1024;

struct ApprovedText {
    identity: GenerationIdentity,
    text: Arc<str>,
    answers: watch::Receiver<AnswerSlice>,
}

#[derive(Default)]
struct OutputIntent {
    revision: u64,
    selection: Option<ScreenCaptureSelection>,
    visibility_revision: Option<u64>,
    approval: Option<ApprovedText>,
    source_lost: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct NativeStatus {
    revision: u64,
    phase: PresentationPhase,
    approved_answer: Option<GenerationIdentity>,
}

/// The meeting worker publishes only an output intent. The AppKit loop owns
/// every capture object and pixel, so control stays bounded even during a stall.
pub(super) struct PresentationBridge {
    desired: watch::Sender<OutputIntent>,
    native: watch::Sender<NativeStatus>,
}

impl PresentationBridge {
    pub(super) fn new() -> Self {
        Self {
            desired: watch::Sender::new(OutputIntent::default()),
            native: watch::Sender::new(NativeStatus {
                revision: 0,
                phase: PresentationPhase::Idle,
                approved_answer: None,
            }),
        }
    }

    fn select(&self, selection: ScreenCaptureSelection, visibility_revision: u64) {
        self.desired.send_modify(|intent| {
            intent.revision = intent.revision.wrapping_add(1);
            intent.selection = Some(selection);
            intent.visibility_revision = Some(visibility_revision);
            intent.approval = None;
            intent.source_lost = false;
        });
    }

    fn stop(&self) {
        self.desired.send_modify(|intent| {
            let revision = intent.revision.wrapping_add(1);
            *intent = OutputIntent {
                revision,
                ..OutputIntent::default()
            };
        });
    }

    fn clear_approval(&self, revision: u64, expected: Option<GenerationIdentity>) {
        self.desired.send_if_modified(|intent| {
            intent.revision == revision
                && expected.is_none_or(|identity| {
                    intent
                        .approval
                        .as_ref()
                        .is_some_and(|approval| approval.identity == identity)
                })
                && intent.approval.take().is_some()
        });
    }
}

struct RequestTarget {
    panel_revision: u64,
    request_id: u64,
    session_id: String,
    visibility_revision: u64,
}

impl RequestTarget {
    fn reply(self, result: Result<PresentationData, PresentationFailure>) -> SessionEvent {
        SessionEvent::Presentation {
            panel_revision: self.panel_revision,
            reply: PresentationReply {
                request_id: self.request_id,
                session_id: self.session_id,
                result,
            },
        }
    }
}

struct SourcePicker {
    revision: u64,
    last_request: u64,
    sources: HashMap<String, PresentationSource>,
}

enum WorkTarget {
    Request(RequestTarget),
    CheckSource { revision: u64 },
}

type SourceWork =
    Pin<Box<dyn Future<Output = Result<PresentationData, PresentationFailure>> + Send>>;

pub(super) struct PresentationSession<'a> {
    bridge: &'a PresentationBridge,
    picker: Option<SourcePicker>,
    pending: Option<(WorkTarget, SourceWork)>,
    selected: Option<PresentationSource>,
    published_revision: Option<u64>,
    check_after: Instant,
}

impl<'a> PresentationSession<'a> {
    pub(super) fn new(bridge: &'a PresentationBridge) -> Self {
        Self {
            bridge,
            picker: None,
            pending: None,
            selected: None,
            published_revision: None,
            check_after: Instant::now(),
        }
    }

    pub(super) fn request(
        &mut self,
        coordinator: &SessionCoordinator,
        published: &SessionSnapshot,
        panel_revision: u64,
        request: PresentationRequest,
        visibility_revision: Option<u64>,
        request_permission: impl FnOnce() -> oneshot::Receiver<bool>,
    ) -> Option<SessionEvent> {
        let missing_revision = visibility_revision.is_none();
        let target = RequestTarget {
            panel_revision,
            request_id: request.request_id,
            session_id: request.session_id,
            visibility_revision: visibility_revision.unwrap_or_default(),
        };
        if missing_revision || !session_matches(coordinator, &target.session_id) {
            return Some(target.reply(Err(PresentationFailure::Unavailable)));
        }
        if !self.claim_picker(panel_revision, target.request_id) {
            return Some(target.reply(Err(PresentationFailure::Stale)));
        }
        self.pending = None;
        match request.action {
            PresentationAction::List => {
                self.picker
                    .as_mut()
                    .expect("claimed picker")
                    .sources
                    .clear();
                self.pending = Some((WorkTarget::Request(target), Box::pin(list_windows())));
                None
            }
            PresentationAction::RequestPermission => {
                if screen_capture_authorized() {
                    return Some(target.reply(Ok(PresentationData::Accepted)));
                }
                self.stop_output();
                let permission = request_permission();
                self.pending = Some((
                    WorkTarget::Request(target),
                    Box::pin(async move {
                        if permission.await.unwrap_or(false) {
                            Ok(PresentationData::Accepted)
                        } else {
                            Err(PresentationFailure::PermissionRequired)
                        }
                    }),
                ));
                None
            }
            PresentationAction::Start {
                source_id,
                display_crop,
            } => {
                let result =
                    self.start_source(&source_id, display_crop, target.visibility_revision);
                Some(target.reply(result))
            }
            PresentationAction::Stop => {
                self.stop_output();
                Some(target.reply(Ok(PresentationData::Accepted)))
            }
            PresentationAction::ApproveAnswer {
                output_revision,
                answer_id,
            } => {
                let result = self.approve_answer(
                    coordinator,
                    published,
                    &target,
                    output_revision,
                    &answer_id,
                );
                Some(target.reply(result))
            }
            PresentationAction::ClearAnswer => {
                let revision = self.bridge.desired.borrow().revision;
                self.bridge.clear_approval(revision, None);
                Some(target.reply(Ok(PresentationData::Accepted)))
            }
        }
    }

    fn claim_picker(&mut self, revision: u64, request_id: u64) -> bool {
        if request_id == 0 {
            return false;
        }
        if let Some(picker) = &mut self.picker {
            if revision < picker.revision {
                return false;
            }
            if revision == picker.revision {
                if request_id <= picker.last_request {
                    return false;
                }
                picker.last_request = request_id;
                return true;
            }
        }
        self.picker = Some(SourcePicker {
            revision,
            last_request: request_id,
            sources: HashMap::new(),
        });
        true
    }

    fn start_source(
        &mut self,
        source_id: &str,
        display_crop: Option<[i32; 4]>,
        visibility_revision: u64,
    ) -> Result<PresentationData, PresentationFailure> {
        let source = self
            .picker
            .as_ref()
            .and_then(|picker| picker.sources.get(source_id))
            .filter(|source| !source.is_display)
            .ok_or(PresentationFailure::SourceUnavailable)?;
        let id: ScreenSourceId = source_id
            .parse()
            .map_err(|_| PresentationFailure::SourceUnavailable)?;
        if display_crop.is_some() || !matches!(id, ScreenSourceId::Window { .. }) {
            return Err(PresentationFailure::SourceUnavailable);
        }
        if !screen_capture_authorized() {
            self.stop_output();
            return Err(PresentationFailure::PermissionRequired);
        }
        self.selected = Some(source.clone());
        self.check_after = Instant::now() + SOURCE_RECHECK_INTERVAL;
        self.bridge.select(
            ScreenCaptureSelection {
                id,
                display_crop: None,
                reviewed_geometry: None,
            },
            visibility_revision,
        );
        Ok(PresentationData::Accepted)
    }

    fn approve_answer(
        &self,
        coordinator: &SessionCoordinator,
        published: &SessionSnapshot,
        target: &RequestTarget,
        output_revision: u64,
        answer_id: &str,
    ) -> Result<PresentationData, PresentationFailure> {
        let reviewed = published.presentation.as_ref().is_some_and(|status| {
            status.session_id == target.session_id
                && status.output_revision == output_revision
                && status.phase == PresentationPhase::Live
                && status.current_answer_id.as_deref() == Some(answer_id)
        });
        let native = *self.bridge.native.borrow();
        if !reviewed
            || native.revision != output_revision
            || native.phase != PresentationPhase::Live
            || self.published_revision != Some(native.revision)
        {
            return Err(PresentationFailure::Stale);
        }
        let epoch = coordinator.active_epoch();
        let answers = coordinator.slices.subscribe_answer();
        let (identity, text) = {
            let slice = answers.borrow();
            let answer = eligible_answer(&slice, epoch)
                .filter(|answer| {
                    answer.identity.generation_id.raw_value().to_string() == answer_id
                        && answer.text == published.answer
                })
                .ok_or(PresentationFailure::Stale)?;
            (answer.identity, Arc::from(answer.text.as_str()))
        };
        let changed = self.bridge.desired.send_if_modified(|intent| {
            if intent.revision != native.revision
                || intent.visibility_revision != Some(target.visibility_revision)
                || intent.selection.is_none()
                || intent.source_lost
            {
                return false;
            }
            intent.approval = Some(ApprovedText {
                identity,
                text,
                answers,
            });
            true
        });
        if changed {
            Ok(PresentationData::Accepted)
        } else {
            Err(PresentationFailure::Stale)
        }
    }

    pub(super) async fn next_work(&mut self) -> Result<PresentationData, PresentationFailure> {
        match &mut self.pending {
            Some((_, work)) => work.as_mut().await,
            None => pending().await,
        }
    }

    pub(super) fn finish_work(
        &mut self,
        coordinator: &SessionCoordinator,
        result: Result<PresentationData, PresentationFailure>,
        visibility_revision: Option<u64>,
    ) -> Option<SessionEvent> {
        let (target, _) = self.pending.take()?;
        let target = match target {
            WorkTarget::Request(target) => target,
            WorkTarget::CheckSource { revision } => {
                if result.is_err() {
                    self.bridge.desired.send_if_modified(|intent| {
                        if intent.revision != revision || intent.source_lost {
                            return false;
                        }
                        intent.source_lost = true;
                        intent.approval = None;
                        true
                    });
                }
                return None;
            }
        };
        if visibility_revision != Some(target.visibility_revision)
            || !session_matches(coordinator, &target.session_id)
        {
            return Some(target.reply(Err(PresentationFailure::Stale)));
        }
        let picker = self
            .picker
            .as_mut()
            .filter(|picker| picker.revision == target.panel_revision)?;
        if let Ok(PresentationData::Sources(sources)) = &result {
            picker.sources = sources
                .iter()
                .map(|source| (source.id.clone(), source.clone()))
                .collect();
        }
        Some(target.reply(result))
    }

    fn stop_output(&mut self) {
        self.selected = None;
        self.bridge.stop();
    }

    pub(super) fn revoke(&mut self) {
        self.pending = None;
        if let Some(picker) = &mut self.picker {
            picker.sources.clear();
        }
        self.stop_output();
    }

    pub(super) fn snapshot_revision_changed(&self, available: bool) -> bool {
        let current = available.then(|| self.bridge.desired.borrow().revision);
        self.published_revision != current
    }

    pub(super) fn record_snapshot(&mut self, available: bool) {
        self.published_revision = available.then(|| self.bridge.desired.borrow().revision);
    }

    /// ScreenCaptureKit may stop publishing new buffers once content is static.
    /// Check the exact window independently instead of treating idle as loss.
    pub(super) fn recheck_source(&mut self, visibility_revision: Option<u64>) {
        if self.pending.is_some() || Instant::now() < self.check_after {
            return;
        }
        let intent = self.bridge.desired.borrow();
        let native = *self.bridge.native.borrow();
        let Some(selection) = intent.selection.filter(|_| {
            native.phase == PresentationPhase::Live
                && native.revision == intent.revision
                && visibility_revision.is_some()
                && intent.visibility_revision == visibility_revision
                && !intent.source_lost
        }) else {
            return;
        };
        self.check_after = Instant::now() + SOURCE_RECHECK_INTERVAL;
        self.pending = Some((
            WorkTarget::CheckSource {
                revision: intent.revision,
            },
            Box::pin(async move {
                verify_screen_selection(selection)
                    .await
                    .map(|()| PresentationData::Accepted)
                    .map_err(|_| PresentationFailure::SourceUnavailable)
            }),
        ));
    }

    pub(super) fn status(
        &self,
        session_id: String,
        answer: Option<&AnswerState>,
    ) -> PresentationStatus {
        let intent = self.bridge.desired.borrow();
        let native = *self.bridge.native.borrow();
        let phase = if self.selected.is_none() {
            PresentationPhase::Idle
        } else if native.revision == intent.revision {
            native.phase
        } else {
            PresentationPhase::Starting
        };
        PresentationStatus {
            session_id,
            output_revision: intent.revision,
            phase,
            source: self.selected.clone(),
            current_answer_id: answer
                .map(|answer| answer.identity.generation_id.raw_value().to_string()),
            shows_answer: phase == PresentationPhase::Live
                && answer.is_some_and(|answer| Some(answer.identity) == native.approved_answer)
                && intent.approval.is_some(),
        }
    }
}

fn session_matches(coordinator: &SessionCoordinator, id: &str) -> bool {
    matches!(
        coordinator.phase(),
        SessionPhase::Running | SessionPhase::Paused | SessionPhase::Recovering
    ) && coordinator
        .slices
        .session_status
        .borrow()
        .session_id
        .is_some_and(|session_id| session_id.to_string() == id)
}

pub(super) fn eligible_answer(slice: &AnswerSlice, epoch: SessionEpoch) -> Option<&AnswerState> {
    slice.presentation.displayed().filter(|answer| {
        answer.identity.session_epoch == epoch
            && answer.lifecycle == AnswerLifecycle::Completed
            && answer.error.is_none()
            && !answer.text.trim().is_empty()
            && answer.text.len() <= PUBLISHED_ANSWER_BYTES
    })
}

async fn list_windows() -> Result<PresentationData, PresentationFailure> {
    let sources = shareable_screen_sources()
        .await
        .map_err(|error| match error {
            ScreenCaptureError::PermissionRequired => PresentationFailure::PermissionRequired,
            _ => PresentationFailure::SourceUnavailable,
        })?;
    Ok(PresentationData::Sources(
        sources
            .into_iter()
            .filter(|source| matches!(source.id, ScreenSourceId::Window { .. }))
            .take(MAX_SOURCES)
            .map(|source| {
                let id = source.id.to_string();
                let label = source
                    .window_title
                    .filter(|title| !title.trim().is_empty())
                    .or(source.application_name)
                    .unwrap_or_else(|| id.clone());
                PresentationSource {
                    id,
                    label: label
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(160)
                        .collect(),
                    is_display: false,
                }
            })
            .collect(),
    ))
}

pub(super) struct PresentationDriver {
    stream: PresentationStream,
    window: Option<PresentationWindow>,
    target: Option<(u64, bool)>,
    generation: Option<u64>,
    phase: PresentationPhase,
    expected_visible: bool,
    shown_answer: Option<GenerationIdentity>,
}

impl PresentationDriver {
    pub(super) fn new(mtm: MainThreadMarker) -> Self {
        Self {
            stream: PresentationStream::new(mtm),
            window: None,
            target: None,
            generation: None,
            phase: PresentationPhase::Idle,
            expected_visible: false,
            shown_answer: None,
        }
    }

    pub(super) fn is_drained(&self) -> bool {
        self.stream.is_drained()
            && self
                .window
                .as_ref()
                .is_none_or(|window| !window.is_visible())
    }

    pub(super) fn tick(
        &mut self,
        mtm: MainThreadMarker,
        bridge: &PresentationBridge,
        visibility_revision: Option<u64>,
    ) {
        self.stream.retry_failed_stop();
        let (status, invalidate_approval) = {
            // The writer cannot advance the intent during a native draw. This
            // also orders a racing display-lock request before any later draw.
            let intent = bridge.desired.borrow();
            let selection = intent.selection.filter(|_| {
                visibility_revision.is_some() && intent.visibility_revision == visibility_revision
            });
            let target = (intent.revision, selection.is_some());
            if self.target != Some(target) {
                self.retire(selection.is_some());
                self.target = Some(target);
                self.phase = if selection.is_some() {
                    PresentationPhase::Starting
                } else {
                    PresentationPhase::Idle
                };
            }
            if self.expected_visible
                && self
                    .window
                    .as_ref()
                    .is_none_or(|window| !window.is_visible())
            {
                self.retire(false);
                self.phase = PresentationPhase::Neutral;
            }
            if intent.source_lost && self.phase != PresentationPhase::Neutral {
                self.neutral_failure();
            }
            if let Some(selection) = selection {
                if self.phase == PresentationPhase::Starting
                    && self.generation.is_none()
                    && self.stream.is_drained()
                {
                    match self.stream.start(selection) {
                        Ok(generation) => self.generation = Some(generation),
                        Err(_) => self.neutral_failure(),
                    }
                }
            }
            let approval = intent.approval.as_ref();
            // Hold the live answer revision through the synchronous display
            // commit. A publisher cannot replace it between eligibility and draw.
            let live_answer = approval.map(|approval| approval.answers.borrow());
            let verified = approval
                .zip(live_answer.as_deref())
                .filter(|(approval, slice)| {
                    eligible_answer(slice, approval.identity.session_epoch).is_some_and(|answer| {
                        answer.identity == approval.identity
                            && answer.text.as_str() == &*approval.text
                    })
                })
                .map(|(approval, _)| approval);
            self.apply_answer(verified);
            if selection.is_some() {
                self.draw(mtm);
            }
            let invalidate = approval
                .filter(|_| verified.is_none() || self.phase != PresentationPhase::Live)
                .map(|approval| approval.identity);
            (
                NativeStatus {
                    revision: intent.revision,
                    phase: self.phase,
                    approved_answer: self.shown_answer,
                },
                invalidate,
            )
        };
        if let Some(identity) = invalidate_approval {
            bridge.clear_approval(status.revision, Some(identity));
        }
        bridge.native.send_if_modified(|previous| {
            if *previous == status {
                return false;
            }
            *previous = status;
            true
        });
    }

    fn draw(&mut self, mtm: MainThreadMarker) {
        match self.stream.take_event() {
            Some(PresentationStreamEvent::Frame(frame))
                if self.generation == Some(frame.generation) =>
            {
                if self
                    .window
                    .as_ref()
                    .is_none_or(PresentationWindow::is_closed)
                {
                    self.window = Some(PresentationWindow::new(mtm));
                }
                let window = self.window.as_ref().expect("presentation window");
                if !self.expected_visible {
                    window.show();
                    self.expected_visible = true;
                }
                if window
                    .set_frame(frame.width, frame.height, frame.width * 4, frame.bgra)
                    .is_ok()
                {
                    self.phase = PresentationPhase::Live;
                } else {
                    self.neutral_failure();
                }
            }
            Some(PresentationStreamEvent::Lost { generation, .. })
                if self.generation == Some(generation) =>
            {
                self.neutral_failure();
            }
            _ => {}
        }
    }

    fn apply_answer(&mut self, approval: Option<&ApprovedText>) {
        let approval = approval.filter(|_| self.phase == PresentationPhase::Live);
        let identity = approval.map(|approval| approval.identity);
        if self.shown_answer != identity {
            if let Some(window) = &self.window {
                window.set_approved_answer(approval.map(|approval| &*approval.text));
            }
            self.shown_answer = identity;
        }
    }

    fn neutral_failure(&mut self) {
        self.retire(true);
        self.phase = PresentationPhase::Neutral;
    }

    fn retire(&mut self, keep_window: bool) {
        if let Some(window) = &self.window {
            if keep_window && window.is_visible() {
                window.neutral();
            } else {
                window.hide();
                self.expected_visible = false;
            }
        }
        self.generation = None;
        self.shown_answer = None;
        self.stream.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::QuestionState;

    fn begin_answer(slice: &mut AnswerSlice, epoch: SessionEpoch) -> GenerationIdentity {
        let question = QuestionState::manual("review this answer");
        let identity = GenerationIdentity::new(epoch, question.id, question.revision);
        slice.presentation.begin(identity, question);
        identity
    }

    #[test]
    fn exposes_only_completed_current_epoch_answers_that_fit_the_visible_snapshot() {
        let epoch = SessionEpoch(4);
        let mut slice = AnswerSlice::default();
        let identity = begin_answer(&mut slice, epoch);
        assert!(slice.presentation.append("reviewed answer", identity));
        assert!(eligible_answer(&slice, epoch).is_none());
        assert!(slice
            .presentation
            .finish(identity, AnswerLifecycle::Completed, None, None,));
        assert_eq!(eligible_answer(&slice, epoch).unwrap().identity, identity);
        assert!(eligible_answer(&slice, SessionEpoch(5)).is_none());

        slice.presentation.pin();
        let replacement = begin_answer(&mut slice, epoch);
        assert_eq!(eligible_answer(&slice, epoch).unwrap().identity, identity);
        slice.presentation.unpin();
        assert!(eligible_answer(&slice, epoch).is_none());
        assert!(slice
            .presentation
            .append(&"a".repeat(PUBLISHED_ANSWER_BYTES + 1), replacement));
        assert!(slice
            .presentation
            .finish(replacement, AnswerLifecycle::Completed, None, None,));
        assert!(eligible_answer(&slice, epoch).is_none());
    }
}
