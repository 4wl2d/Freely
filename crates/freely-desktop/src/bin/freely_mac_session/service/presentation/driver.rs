//! Own native stream and window objects on the AppKit thread. A stale frame
//! or an answer whose identity changed must never replace a newer approval.

use super::{eligible_answer, ApprovedText, NativeStatus, PresentationBridge};
use freely_core::GenerationIdentity;
use freely_mac_host::protocol::PresentationPhase;
use freely_platform_mac::presentation_stream::{PresentationStream, PresentationStreamEvent};
use freely_platform_mac::presentation_window::PresentationWindow;
use objc2_foundation::MainThreadMarker;

pub(crate) struct PresentationDriver {
    stream: PresentationStream,
    window: Option<PresentationWindow>,
    target: Option<(u64, bool)>,
    generation: Option<u64>,
    phase: PresentationPhase,
    expected_visible: bool,
    shown_answer: Option<GenerationIdentity>,
}

impl PresentationDriver {
    pub(crate) fn new(mtm: MainThreadMarker) -> Self {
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

    pub(crate) fn is_drained(&self) -> bool {
        self.stream.is_drained()
            && self
                .window
                .as_ref()
                .is_none_or(|window| !window.is_visible())
    }

    pub(crate) fn tick(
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
