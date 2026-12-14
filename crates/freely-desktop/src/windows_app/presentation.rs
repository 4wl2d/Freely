//! Presentation belongs to the active meeting. Picker revisions identify the
//! chosen source, while a window ID and generation identify an approved answer.
//! Dropping an output does not discharge the meeting's worker join obligation.

mod controls;
mod output;

pub(super) use controls::{render_controls, Action};
use output::Output;
#[cfg(test)]
pub(super) use output::{open_surface_fixture, surface_fixture_size};

use super::{session::isolated::UnconfirmedRetirement, LiveMeeting, SetupWindow};
use freely_app::{AnswerSlice, SessionStatusSlice};
use freely_core::{AnswerLifecycle, AnswerState, GenerationIdentity, SessionPhase};
use freely_platform_win::screen_capture::{presentation_windows, PresentationWindow};
use gpui::{App, Context, SharedString, WindowHandle, WindowId};
use std::thread::JoinHandle;
use tokio::time::{timeout_at, Instant};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Presentation {
    pub(super) picker: Option<SourcePicker>,
    pub(super) error: Option<PresentationError>,
    output: Option<WindowHandle<Output>>,
    workers: Vec<JoinHandle<()>>,
}

pub(super) struct SourcePicker {
    pub(super) revision: Uuid,
    pub(super) sources: Vec<PresentationWindow>,
    pub(super) selected: Option<usize>,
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
        })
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

    pub(super) fn open_presentation_picker(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.presentation_meeting() else {
            return;
        };
        let state = &mut live.presentation;
        let (sources, error) = match presentation_windows() {
            Ok(sources) => (sources, None),
            Err(_) => (Vec::new(), Some(PresentationError::CannotList)),
        };
        state.error = error;
        state.picker = Some(SourcePicker {
            // Reopening the picker, including in a new meeting, retires all old controls.
            revision: Uuid::new_v4(),
            sources,
            selected: None,
        });
        cx.notify();
    }

    pub(super) fn close_presentation_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self.presentation_meeting() {
            live.presentation.picker = None;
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

struct ApprovedAnswer {
    identity: GenerationIdentity,
    text: SharedString,
}

impl ApprovedAnswer {
    fn matches(&self, answer: &AnswerState) -> bool {
        self.identity == answer.identity && self.text.as_ref() == answer.text.as_str()
    }
}

impl From<&AnswerState> for ApprovedAnswer {
    fn from(answer: &AnswerState) -> Self {
        Self {
            identity: answer.identity,
            text: answer.text.clone().into(),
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
