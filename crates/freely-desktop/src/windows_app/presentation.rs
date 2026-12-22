//! Presentation belongs to the active meeting. Picker revisions identify the
//! chosen source, while a window ID and generation identify an approved answer.
//! Dropping an output does not discharge the meeting's worker join obligation.

mod controls;
mod output;
mod typeset;

pub(super) use controls::{render_controls, sheet, Action};
use output::Output;
#[cfg(test)]
pub(super) use output::{open_surface_fixture, surface_fixture_size};

use super::view::sheet::Place;
use super::{session::isolated::UnconfirmedRetirement, LiveMeeting, SetupWindow};
use freely_app::{AnswerSlice, SessionStatusSlice};
use freely_core::{AnswerLifecycle, AnswerState, GenerationIdentity, SessionPhase};
use freely_platform_win::screen_capture::{presentation_windows, PresentationWindow};
use gpui::{App, Context, Pixels, SharedString, Size, Window, WindowHandle, WindowId};
use std::cell::{Cell, RefCell};
use std::thread::JoinHandle;
use tokio::time::{timeout_at, Instant};
use typeset::{Passage, Set};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Presentation {
    /// The Presentation page while it is open.
    pub(super) picker: Option<SourcePicker>,
    pub(super) error: Option<PresentationError>,
    output: Option<WindowHandle<Output>>,
    workers: Vec<JoinHandle<()>>,
    /// Where the page is scrolled to.
    place: Place,
}

pub(super) struct SourcePicker {
    pub(super) revision: Uuid,
    pub(super) sources: Vec<PresentationWindow>,
    pub(super) selected: Option<usize>,
    /// The page says what others see now instead of offering windows.
    running: bool,
}

impl SourcePicker {
    /// Opening the page, including in a new meeting, retires the controls it
    /// had before.
    fn new(sources: Vec<PresentationWindow>) -> Self {
        Self {
            revision: Uuid::new_v4(),
            sources,
            selected: None,
            running: false,
        }
    }

    pub(super) fn running() -> Self {
        Self {
            running: true,
            ..Self::new(Vec::new())
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PresentationError {
    CannotList,
    CannotStart,
    SourceLost,
}

pub(super) struct OutputStatus<'a> {
    pub(super) id: WindowId,
    pub(super) title: &'a str,
    pub(super) ready: bool,
    pub(super) approved: Option<GenerationIdentity>,
    /// Others see only how the answer begins.
    cut: bool,
}

impl Presentation {
    pub(super) fn status<'a>(&self, cx: &'a App) -> Option<OutputStatus<'a>> {
        let handle = self.output?;
        let output = handle.read(cx).ok()?;
        Some(OutputStatus {
            id: handle.window_id(),
            title: &output.title,
            ready: output.image.is_some(),
            approved: output
                .approved_answer
                .as_ref()
                .map(|answer| answer.identity),
            cut: output
                .approved_answer
                .as_ref()
                .is_some_and(ApprovedAnswer::is_cut),
        })
    }

    /// Leaves the page that only says what others see. A page with a window
    /// that is not chosen yet stays.
    pub(super) fn leave_page(&mut self) {
        self.picker.take_if(|page| page.running);
    }

    /// Closes the page, whatever it shows. What others see goes on.
    pub(super) fn close_page(&mut self) {
        if self.picker.take().is_some() {
            self.forget_list_error();
        }
    }

    fn step_back(&mut self) {
        let choosing = self.picker.take().is_some_and(|page| !page.running);
        if choosing && self.output.is_some() {
            self.turn_page(SourcePicker::running());
        }
        self.forget_list_error();
    }

    /// The list that could not be read closes with its page.
    fn forget_list_error(&mut self) {
        self.error
            .take_if(|error| matches!(error, PresentationError::CannotList));
    }

    fn turn_page(&mut self, page: SourcePicker) {
        self.picker = Some(page);
        self.place.turn();
    }

    pub(super) fn close(&mut self, cx: &mut Context<SetupWindow>) {
        self.picker = None;
        if let Some(handle) = self.output.take() {
            let _ = handle.update(cx, |output, window, _| {
                output.close(window);
                window.remove_window();
            });
        }
    }

    pub(super) fn close_for_end(&mut self, cx: &mut Context<SetupWindow>) -> Vec<JoinHandle<()>> {
        self.close(cx);
        std::mem::take(&mut self.workers)
    }

    pub(super) fn retire_for_display_share(&mut self, cx: &mut Context<SetupWindow>) {
        self.picker = None;
        if let Some(handle) = self.output.take() {
            let _ = handle.update(cx, |output, window, _| {
                // The owner hides all HWNDs after releasing its GPUI borrow.
                output.clear_capture(window);
                window.remove_window();
            });
        }
    }

    pub(super) fn retain_approved_answer(
        &self,
        answer: &AnswerSlice,
        cx: &mut Context<SetupWindow>,
    ) {
        let Some(handle) = self.output else { return };
        let current = completed_answer(answer);
        let stale = handle.read(cx).is_ok_and(|output| {
            output
                .approved_answer
                .as_ref()
                .is_some_and(|approved| !current.is_some_and(|current| approved.matches(current)))
        });
        if stale {
            let _ = handle.update(cx, |output, _, cx| {
                output.approved_answer = None;
                cx.notify();
            });
        }
    }
}

pub(super) fn can_present(status: &SessionStatusSlice) -> bool {
    !status.system_paused
        && matches!(
            status.phase,
            SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused
        )
}

fn current_meeting_allows_presentation(live: &LiveMeeting) -> bool {
    let current = live.meeting.slices().session_status.borrow();
    can_present(&current)
        && current.session_id.is_some()
        && current.session_id == live.status.session_id
}

impl SetupWindow {
    fn presentation_meeting(&mut self) -> Option<&mut LiveMeeting> {
        if self.display_ui_hidden() {
            return None;
        }
        self.desktop.as_mut()?.meeting.as_mut().filter(|meeting| {
            can_present(&meeting.status) && !meeting.confirm_end && !meeting.saving
        })
    }

    /// The meeting as far as a new page of Presentation can open in it. It
    /// would open behind the page about the screen.
    fn meeting_for_page(&mut self) -> Option<&mut LiveMeeting> {
        self.presentation_meeting()
            .filter(|live| !live.screen_blocks())
    }

    /// Opens the page: what others see while Presentation runs, and otherwise
    /// the windows to choose from.
    pub(super) fn open_presentation(&mut self, cx: &mut Context<Self>) {
        match self.meeting_for_page() {
            Some(live) if live.presentation.output.is_some() => {
                live.preferences_open = false;
                live.presentation.turn_page(SourcePicker::running());
                cx.notify();
            }
            _ => self.open_presentation_picker(cx),
        }
    }

    pub(super) fn open_presentation_picker(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.meeting_for_page() else {
            return;
        };
        live.preferences_open = false;
        let state = &mut live.presentation;
        let (sources, error) = match presentation_windows() {
            Ok(sources) => (sources, None),
            Err(_) => (Vec::new(), Some(PresentationError::CannotList)),
        };
        state.error = error;
        state.turn_page(SourcePicker::new(sources));
        cx.notify();
    }

    /// Escape and Back go one step back: from the list of windows to what
    /// others see now, and from there to the meeting.
    pub(super) fn close_presentation_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self.presentation_meeting() {
            live.presentation.step_back();
            cx.notify();
        }
    }

    /// Leaves Presentation's page for the meeting. What others see goes on.
    pub(super) fn leave_presentation_page(&mut self, revision: Uuid, cx: &mut Context<Self>) {
        if let Some(live) = self.presentation_meeting().filter(|live| {
            let page = live.presentation.picker.as_ref();
            page.is_some_and(|page| page.revision == revision)
        }) {
            live.presentation.close_page();
            cx.notify();
        }
    }

    fn dismiss_presentation_error(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self.presentation_meeting() {
            live.presentation.error = None;
            cx.notify();
        }
    }

    pub(super) fn select_presentation_source(
        &mut self,
        revision: Uuid,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(picker) = self
            .presentation_meeting()
            .and_then(|meeting| meeting.presentation.picker.as_mut())
            .filter(|picker| picker.revision == revision && index < picker.sources.len())
        {
            picker.selected = Some(index);
            cx.notify();
        }
    }

    fn start_presentation(&mut self, revision: Uuid, index: usize, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_ref() else {
            return;
        };
        let language = desktop.settings.interface_language;
        let Some(live) = self.presentation_meeting() else {
            return;
        };
        if !current_meeting_allows_presentation(live) {
            return;
        }
        let Some(source) = live
            .presentation
            .picker
            .as_ref()
            .filter(|picker| picker.revision == revision && picker.selected == Some(index))
            .and_then(|picker| picker.sources.get(index))
            .cloned()
        else {
            return;
        };

        // Switching sources clears the old output and approval before starting the new capture.
        live.presentation.close(cx);
        live.presentation.error = None;
        let Some(handle) = source.start().ok().and_then(|(capture, worker)| {
            // The meeting owns this worker even if the output fails to open,
            // is closed, loses its source, or is replaced.
            for finished in live
                .presentation
                .workers
                .extract_if(.., |worker| worker.is_finished())
            {
                let _ = finished.join();
            }
            live.presentation.workers.push(worker);
            output::open(source.title().to_owned(), capture, language, cx)
        }) else {
            live.presentation.error = Some(PresentationError::CannotStart);
            cx.notify();
            return;
        };
        live.presentation.output = Some(handle);
        // The page goes on with what to share in the call.
        live.presentation.turn_page(SourcePicker::running());
        cx.notify();
        output::monitor(handle, cx);
    }

    fn presentation_closed(
        &mut self,
        id: WindowId,
        error: Option<PresentationError>,
        cx: &mut Context<Self>,
    ) {
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|live| {
                live.presentation
                    .output
                    .is_some_and(|handle| handle.window_id() == id)
            })
        {
            live.presentation.output = None;
            live.presentation.error = error;
            // The line of the meeting says that it ended, and why.
            live.presentation.leave_page();
            cx.notify();
        }
    }

    pub(super) fn stop_presentation(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self.presentation_meeting() {
            live.presentation.close(cx);
            live.presentation.error = None;
            cx.notify();
        }
    }

    pub(super) fn approve_presentation_answer(
        &mut self,
        output_id: WindowId,
        identity: GenerationIdentity,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.presentation_meeting() else {
            return;
        };
        let Some(handle) = live
            .presentation
            .output
            .filter(|window| window.window_id() == output_id)
        else {
            return;
        };
        if !current_meeting_allows_presentation(live) {
            return;
        }
        let Some(displayed) =
            completed_answer(&live.answer).filter(|answer| answer.identity == identity)
        else {
            return;
        };
        let latest = live.meeting.slices().answer.borrow();
        let Some(approved) = completed_answer(&latest)
            .filter(|answer| answer.identity == displayed.identity && answer.text == displayed.text)
            .map(ApprovedAnswer::from)
        else {
            return;
        };
        let _ = handle.update(cx, |output, _, cx| {
            if output.image.is_some() {
                output.approved_answer = Some(approved);
                cx.notify();
            }
        });
        cx.notify();
    }

    fn clear_presentation_answer(&mut self, identity: GenerationIdentity, cx: &mut Context<Self>) {
        if let Some(handle) = self
            .presentation_meeting()
            .and_then(|live| live.presentation.output)
        {
            let _ = handle.update(cx, |output, _, cx| {
                if output
                    .approved_answer
                    .as_ref()
                    .is_some_and(|approved| approved.identity == identity)
                {
                    output.approved_answer = None;
                    cx.notify();
                }
            });
            cx.notify();
        }
    }
}

pub(super) fn completed_answer(answer: &AnswerSlice) -> Option<&AnswerState> {
    answer.presentation.displayed().filter(|answer| {
        answer.lifecycle == AnswerLifecycle::Completed && !answer.text.trim().is_empty()
    })
}

/// The words as they were set for one room and one scale.
type SetFor = ((Size<Pixels>, f32), Set);

struct ApprovedAnswer {
    identity: GenerationIdentity,
    text: SharedString,
    passages: Vec<Passage>,
    /// How it stands in the window now, with the room and the scale it was
    /// set for. Every new frame of the picture draws it again.
    set: RefCell<Option<SetFor>>,
    /// What the panel was told last about how much of it fits.
    told_cut: Cell<bool>,
}

impl ApprovedAnswer {
    fn matches(&self, answer: &AnswerState) -> bool {
        self.identity == answer.identity && self.text.as_ref() == answer.text.as_str()
    }

    fn set(&self, room: Size<Pixels>, scale: f32, window: &Window) -> Set {
        let place = (room, scale);
        let mut set = self.set.borrow_mut();
        if !set.as_ref().is_some_and(|(before, _)| *before == place) {
            *set = Some((place, typeset::set(&self.passages, room, scale, window)));
        }
        let (_, set) = set.as_ref().expect("the answer was just set");
        set.clone()
    }

    /// Others see only how it begins.
    fn is_cut(&self) -> bool {
        self.set.borrow().as_ref().is_some_and(|(_, set)| set.cut)
    }

    /// Whether another part of it fits than the panel knows, once.
    fn news(&self) -> bool {
        let cut = self.is_cut();
        self.told_cut.replace(cut) != cut
    }
}

impl From<&AnswerState> for ApprovedAnswer {
    fn from(answer: &AnswerState) -> Self {
        Self {
            identity: answer.identity,
            passages: typeset::passages(&answer.text),
            text: answer.text.clone().into(),
            set: RefCell::default(),
            told_cut: Cell::default(),
        }
    }
}

pub(super) async fn drain_workers(
    workers: Vec<JoinHandle<()>>,
    deadline: Instant,
) -> Result<bool, UnconfirmedRetirement> {
    if workers.is_empty() {
        return Ok(true);
    }
    let mut joined = tokio::task::spawn_blocking(move || {
        for worker in workers {
            // An unwound worker has also exited and released its native resources.
            let _ = worker.join();
        }
    });
    match timeout_at(deadline, &mut joined).await {
        Ok(result) => {
            result.map_err(|_| UnconfirmedRetirement)?;
            Ok(Instant::now() <= deadline)
        }
        Err(_) => {
            joined.await.map_err(|_| UnconfirmedRetirement)?;
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_page_of_what_others_see_goes_with_it_and_a_list_error_with_the_list() {
        let mut state = Presentation::default();
        state.turn_page(SourcePicker::running());
        state.leave_page();
        assert!(state.picker.is_none());

        // An answer that was asked for or an output that ended does not take
        // the list of windows away.
        state.turn_page(SourcePicker::new(Vec::new()));
        state.error = Some(PresentationError::CannotList);
        state.leave_page();
        assert!(state.picker.is_some());
        // Nothing is shown to others, so the list leads back to the meeting.
        state.step_back();
        assert!(state.picker.is_none());
        assert!(state.error.is_none());

        // Why Presentation ended stays until it is read.
        state.error = Some(PresentationError::SourceLost);
        state.turn_page(SourcePicker::new(Vec::new()));
        state.step_back();
        assert!(matches!(state.error, Some(PresentationError::SourceLost)));
    }

    #[tokio::test]
    async fn a_late_end_still_joins_each_presentation_worker() {
        let (release_first, first) = std::sync::mpsc::channel();
        let (release_second, second) = std::sync::mpsc::channel();
        let workers = vec![
            std::thread::spawn(move || {
                let _ = first.recv();
            }),
            std::thread::spawn(move || {
                let _ = second.recv();
            }),
        ];

        let mut drained = tokio::spawn(drain_workers(workers, Instant::now()));
        let poll = Duration::from_millis(20);
        assert!(tokio::time::timeout(poll, &mut drained).await.is_err());
        release_first.send(()).unwrap();
        assert!(tokio::time::timeout(poll, &mut drained).await.is_err());
        release_second.send(()).unwrap();
        assert!(!drained.await.unwrap().unwrap());
    }
}
