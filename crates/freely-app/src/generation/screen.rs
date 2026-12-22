//! Screen consent is prepared synchronously, then committed against that revision.
//! A manual approval belongs to one request, even if it waits for provider cleanup.

use super::failure::RunError;
use super::{GenerationCoordinator, GenerationState};
use freely_core::{ContextTask, GenerationIdentity, ScreenContextMode};
use freely_llm::ImageAdmission;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::Poll;

const SCREEN_SELECTION_CHANGED: &str = "Screen selection changed. Choose a source again.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenSelection {
    pub source_id: String,
    pub display_crop: Option<[i32; 4]>,
}

#[derive(Debug, Clone)]
pub struct CapturedVisualFrame {
    pub png: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub selection_revision: u64,
}

/// The exact generation and committed consent that admitted a screen capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenCaptureRequest {
    pub identity: GenerationIdentity,
    pub manual: bool,
    pub mode: ScreenContextMode,
    pub consent_revision: u64,
}

pub struct ScreenCapture {
    pub frame: CapturedVisualFrame,
    /// Optional permission for uploading this exact frame.
    pub upload_admission: Option<ImageAdmission>,
}

pub trait ScreenCapturing: Send + Sync {
    /// Updates native selection and consent synchronously. Repeated configuration
    /// with the same intent keeps any existing capture revision current.
    fn configure(&self, mode: ScreenContextMode, selection: Option<ScreenSelection>);

    /// Capture admission and polling run under the consent lock. Keep them
    /// nonblocking. The future may be dropped when intent changes, so implementations
    /// must also clean up owned capture work and fence late native completions.
    fn capture(
        &self,
        manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>>;
    /// Bind an owned capture to one generation without changing direct capture.
    fn capture_for_generation(
        &self,
        request: ScreenCaptureRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ScreenCapture, String>> + Send + '_>> {
        let capture = self.capture(request.manual);
        Box::pin(async move {
            let frame = capture.await?;
            let upload_admission = self.image_admission(&frame);
            Ok(ScreenCapture {
                frame,
                upload_admission,
            })
        })
    }
    /// Recheck the native selection and its availability for each stream poll.
    /// The provider owns the PNG allocation once the request is admitted.
    fn is_current(&self, selection_revision: u64) -> bool;
    /// An owned image may require a synchronous admission check at the
    /// transport body, after the generation hands off to its HTTP task.
    fn image_admission(&self, _captured: &CapturedVisualFrame) -> Option<ImageAdmission> {
        None
    }
    fn clear(&self);
}

/// A capture adapter for hosts without screen context.
#[derive(Default)]
pub struct DisabledScreenCapture {}

impl ScreenCapturing for DisabledScreenCapture {
    fn configure(&self, _mode: ScreenContextMode, _selection: Option<ScreenSelection>) {}

    fn capture(
        &self,
        _manual: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CapturedVisualFrame, String>> + Send + '_>> {
        Box::pin(async { Err("Screen context is off.".to_string()) })
    }
    fn is_current(&self, _selection_revision: u64) -> bool {
        false
    }

    fn clear(&self) {}
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VisualIntent {
    None,
    Approved(u64),
    NeedsConsent,
}

impl VisualIntent {
    pub(super) fn is_requested(self) -> bool {
        self != Self::None
    }

    pub(super) fn check(self, consent: &ScreenConsent) -> Result<(), RunError> {
        match self {
            Self::None => Ok(()),
            Self::Approved(revision) if consent.is_committed(revision) => Ok(()),
            Self::Approved(_) => Err(RunError::Screen(SCREEN_SELECTION_CHANGED.into())),
            Self::NeedsConsent => Err(RunError::Screen(
                "Select a screen and confirm sharing a frame for this question.".into(),
            )),
        }
    }
}

#[derive(Default)]
pub(super) struct ScreenConsent {
    mode: ScreenContextMode,
    selection: Option<ScreenSelection>,
    revision: u64,
    committed: Option<u64>,
    manual_frame_available: bool,
}

impl ScreenConsent {
    pub(super) fn new(selection: Option<ScreenSelection>) -> Self {
        Self {
            selection,
            ..Self::default()
        }
    }

    fn advance(&mut self, mode: ScreenContextMode) {
        self.mode = mode;
        self.revision = self.revision.wrapping_add(1);
        self.manual_frame_available = false;
    }

    fn is_committed(&self, revision: u64) -> bool {
        self.mode != ScreenContextMode::Off
            && self.revision == revision
            && self.committed == Some(revision)
    }

    pub(super) fn admit(
        &mut self,
        task: ContextTask,
        manual: bool,
        capture_visual: bool,
        question: &str,
    ) -> VisualIntent {
        if task != ContextTask::Answer {
            return VisualIntent::None;
        }
        let committed = self.is_committed(self.revision);
        let automatic = committed && self.mode == ScreenContextMode::Automatic;
        if capture_visual {
            if manual
                && committed
                && (automatic || std::mem::take(&mut self.manual_frame_available))
            {
                VisualIntent::Approved(self.revision)
            } else {
                VisualIntent::NeedsConsent
            }
        } else if automatic && GenerationCoordinator::needs_screen(question) {
            VisualIntent::Approved(self.revision)
        } else {
            VisualIntent::None
        }
    }

    pub(super) fn admit_retry(&mut self, revision: u64) -> Option<VisualIntent> {
        (self.mode == ScreenContextMode::Manual
            && self.is_committed(revision)
            && std::mem::take(&mut self.manual_frame_available))
        .then_some(VisualIntent::Approved(revision))
    }
}

impl GenerationCoordinator {
    /// Each explicit Manual consent authorizes one frame of the current selection.
    /// Selection must already exist, and the returned revision must be committed.
    pub fn prepare_screen_mode(&self, mode: ScreenContextMode) -> u64 {
        let mut st = self.state.lock();
        if !st.active {
            return st.screen.revision;
        }
        let mode = if st.screen.selection.is_some() {
            mode
        } else {
            ScreenContextMode::Off
        };
        let changed = st.screen.mode != mode;
        if !changed && mode != ScreenContextMode::Manual {
            // Answers kept while another picture was chosen go now as well.
            if mode == ScreenContextMode::Off && self.invalidate_visual_locked(&mut st) {
                self.publish_answer(&st);
            }
            return st.screen.revision;
        }
        // Turning on from Off withdraws nothing.
        let withdrawn = changed && st.screen.mode != ScreenContextMode::Off;
        st.screen.advance(mode);
        if withdrawn && self.invalidate_visual_locked(&mut st) {
            self.publish_answer(&st);
        }
        st.screen.revision
    }

    /// Choose a picture for another question. A one-frame approval is used up
    /// by its own question, so finished answers stay and only one still being
    /// written is given up. Automatic sharing is withdrawn with all it showed.
    pub fn prepare_screen_review(&self, selection: Option<ScreenSelection>) -> u64 {
        let mut st = self.state.lock();
        if !st.active {
            return st.screen.revision;
        }
        let mut finished = std::mem::take(&mut st.visual_answers);
        let running = st.foreground().map(|answer| answer.identity);
        if st.screen.mode == ScreenContextMode::Automatic {
            std::mem::swap(&mut st.visual_answers, &mut finished);
        } else {
            st.visual_answers
                .extend(running.filter(|identity| finished.contains(identity)));
            finished.retain(|identity| Some(*identity) != running);
        }
        st.screen.selection = selection;
        st.screen.advance(ScreenContextMode::Off);
        if self.invalidate_visual_locked(&mut st) {
            self.publish_answer(&st);
        }
        st.visual_answers.append(&mut finished);
        st.screen.revision
    }

    pub fn prepare_screen_selection(&self, selection: Option<ScreenSelection>) -> u64 {
        let mut st = self.state.lock();
        if !st.active || st.screen.selection == selection {
            return st.screen.revision;
        }
        st.screen.selection = selection;
        st.screen.advance(ScreenContextMode::Off);
        if self.invalidate_visual_locked(&mut st) {
            self.publish_answer(&st);
        }
        st.screen.revision
    }

    pub(super) fn invalidate_visual_locked(&self, st: &mut GenerationState) -> bool {
        let queued = st.pending.as_ref().is_some_and(|p| p.visual.is_requested());
        let running = st.foreground().is_some_and(|answer| answer.visual);
        let displayed = !st.visual_answers.is_empty();
        if queued {
            st.pending = None;
        }
        if running {
            self.invalidate_foreground(st, false);
        }
        if running || (queued && st.fence.active().is_none()) {
            st.diagnostics.status = "Visual request cancelled".into();
        }
        if displayed {
            st.presentation.discard_answers(&st.visual_answers);
            st.visual_answers.clear();
            st.diagnostics.uses_visual = false;
        }
        queued || running || displayed
    }

    pub(super) fn revoke_lost_screen_locked(&self, st: &mut GenerationState) -> RunError {
        st.screen.selection = None;
        st.screen.advance(ScreenContextMode::Off);
        self.screen.clear();
        self.invalidate_visual_locked(st);
        st.diagnostics.status = SCREEN_SELECTION_CHANGED.to_string();
        self.publish_answer(st);
        RunError::Screen(SCREEN_SELECTION_CHANGED.into())
    }

    /// Applies a deferred native configuration only while its synchronous intent is current.
    pub fn commit_screen_configuration(&self, revision: u64) -> bool {
        let mut st = self.state.lock();
        if !st.active || revision != st.screen.revision {
            return false;
        }
        if st.screen.committed == Some(revision) {
            return true;
        }
        self.screen
            .configure(st.screen.mode, st.screen.selection.clone());
        st.screen.committed = Some(revision);
        st.screen.manual_frame_available = st.screen.mode == ScreenContextMode::Manual;
        true
    }

    pub(super) async fn capture_screen(
        &self,
        identity: GenerationIdentity,
        visual: VisualIntent,
        manual: bool,
    ) -> Result<Option<ScreenCapture>, RunError> {
        if !visual.is_requested() {
            return Ok(None);
        }
        let mut capture = None;
        poll_fn(|cx| {
            let mut st = self.state.lock();
            if !Self::accepts_locked(&st, self.session_epoch, identity) {
                return Poll::Ready(Err(RunError::Cancelled));
            }
            visual.check(&st.screen)?;
            capture
                .get_or_insert_with(|| {
                    st.diagnostics.status = "Capturing selected screen".to_string();
                    self.publish_answer(&st);
                    self.screen.capture_for_generation(ScreenCaptureRequest {
                        identity,
                        manual,
                        mode: st.screen.mode,
                        consent_revision: st.screen.revision,
                    })
                })
                .as_mut()
                .poll(cx)
                .map_ok(Some)
                .map_err(RunError::Screen)
        })
        .await
    }

    pub fn needs_screen(question: &str) -> bool {
        let lower = question.to_lowercase();
        lower
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "screen"
                        | "screens"
                        | "diagram"
                        | "diagrams"
                        | "chart"
                        | "charts"
                        | "screenshot"
                        | "screenshots"
                        | "slide"
                        | "slides"
                        | "shown"
                        | "highlighted"
                        | "экран"
                        | "экрана"
                        | "экране"
                        | "экраном"
                        | "экраны"
                        | "экранах"
                ) || ["скриншот", "слайд", "диаграмм"]
                    .iter()
                    .any(|stem| word.starts_with(stem))
            })
            || [
                "this code",
                "этот код",
                "этом коде",
                "этом графике",
                "выделено здесь",
                "показано здесь",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
    }
}
