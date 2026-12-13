use super::accessibility::{Choice, Frame};
use super::{session::isolated::UnconfirmedRetirement, view::Style, LiveMeeting, SetupWindow};
use freely_app::{AnswerSlice, SessionStatusSlice};
use freely_core::{AnswerLifecycle, AnswerState, GenerationIdentity, SessionPhase};
use freely_platform_win::screen_capture::{
    presentation_windows, PresentationUpdate, PresentationWindow, ScreenFrame,
    WindowsPresentationCapture,
};
use freely_storage::InterfaceLanguage;
use gpui::{
    div, img, prelude::*, px, relative, rgb, size, App, Bounds, Context, Div, FontWeight,
    ObjectFit, RenderImage, StyledImage, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowId, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
};

const WINDOW_TITLE: &str = "Freely Presentation";
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const OUTPUT_WIDTH: f32 = 960.;
const OUTPUT_HEIGHT: f32 = 540.;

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
    pub(super) shows_answer: bool,
}

impl Presentation {
    pub(super) fn status<'a>(&self, cx: &'a App) -> Option<OutputStatus<'a>> {
        let handle = self.output?;
        let output = handle.read(cx).ok()?;
        Some(OutputStatus {
            id: handle.window_id(),
            title: &output.title,
            ready: output.image.is_some(),
            shows_answer: output.approved_answer.is_some(),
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
            open_output(source.title().to_owned(), capture, language, cx)
        }) else {
            live.presentation.error = Some(PresentationError::CannotStart);
            cx.notify();
            return;
        };
        live.presentation.output = Some(handle);
        cx.notify();
        cx.spawn(async move |parent, cx| {
            let allowed = parent
                .update(cx, |this, _| {
                    this.presentation_meeting()
                        .is_some_and(|meeting| meeting.presentation.output == Some(handle))
                })
                .unwrap_or(false);
            if !allowed {
                let _ = handle.update(cx, |output, window, _| {
                    output.close(window);
                    window.remove_window();
                });
                return;
            }
            let native = handle
                .update(cx, |_, window, _| {
                    hwnd(window).map(|hwnd| (hwnd, window.scale_factor()))
                })
                .ok()
                .flatten();
            // Release the GPUI window borrow before Windows synchronously delivers its resize.
            if !native.is_some_and(|(hwnd, scale)| show_without_activation(hwnd, scale)) {
                let _ = handle.update(cx, |output, window, _| {
                    output.close(window);
                    window.remove_window();
                });
                let _ = parent.update(cx, |this, cx| {
                    this.presentation_closed(
                        handle.window_id(),
                        Some(PresentationError::CannotStart),
                        cx,
                    )
                });
                return;
            }
            loop {
                cx.background_executor().timer(FRAME_INTERVAL).await;
                match handle.update(cx, |output, window, cx| output.poll(window, cx)) {
                    Ok(FramePoll::Unchanged) => {}
                    Ok(FramePoll::FirstFrame) => {
                        let _ = parent.update(cx, |_, cx| cx.notify());
                    }
                    Ok(FramePoll::Lost) => {
                        let _ = parent.update(cx, |this, cx| {
                            this.presentation_closed(
                                handle.window_id(),
                                Some(PresentationError::SourceLost),
                                cx,
                            )
                        });
                        break;
                    }
                    Err(_) => {
                        let _ = parent.update(cx, |this, cx| {
                            this.presentation_closed(handle.window_id(), None, cx)
                        });
                        break;
                    }
                }
            }
        })
        .detach();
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

    pub(super) fn clear_presentation_answer(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self
            .presentation_meeting()
            .and_then(|live| live.presentation.output)
        {
            let _ = handle.update(cx, |output, _, cx| {
                output.approved_answer = None;
                cx.notify();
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
    text: String,
}

impl ApprovedAnswer {
    fn matches(&self, answer: &AnswerState) -> bool {
        self.identity == answer.identity && self.text == answer.text
    }
}

impl From<&AnswerState> for ApprovedAnswer {
    fn from(answer: &AnswerState) -> Self {
        Self {
            identity: answer.identity,
            text: answer.text.clone(),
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

fn open_output(
    title: String,
    capture: WindowsPresentationCapture,
    language: InterfaceLanguage,
    cx: &mut Context<SetupWindow>,
) -> Option<WindowHandle<Output>> {
    let parent = cx.entity().downgrade();
    let options = output_window_options(cx);
    cx.open_window(options, |window, cx| {
        let output = cx.new(|_| Output {
            title,
            capture: Some(capture),
            language,
            image: None,
            approved_answer: None,
        });
        let output_ref = output.downgrade();
        let id = Window::window_handle(window).window_id();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = output_ref.update(cx, |output, _| output.close(window));
            let _ = parent.update(cx, |parent, cx| parent.presentation_closed(id, None, cx));
            true
        });
        output
    })
    .ok()
}

fn output_window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(OUTPUT_WIDTH), px(OUTPUT_HEIGHT)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(WINDOW_TITLE.into()),
            ..Default::default()
        }),
        window_min_size: Some(size(px(360.), px(240.))),
        show: false,
        focus: false,
        ..Default::default()
    }
}

#[cfg(test)]
pub(super) fn surface_fixture_size() -> gpui::Size<gpui::Pixels> {
    size(px(OUTPUT_WIDTH), px(OUTPUT_HEIGHT))
}

#[cfg(test)]
pub(super) fn open_surface_fixture(
    frame: ScreenFrame,
    answer: &AnswerSlice,
    approved_identity: GenerationIdentity,
    cx: &mut App,
) -> anyhow::Result<gpui::AnyWindowHandle> {
    use anyhow::Context as _;

    let image = Arc::new(frame_image(frame).context("invalid synthetic Presentation frame")?);
    let approved_answer = completed_answer(answer)
        .filter(|answer| answer.identity == approved_identity)
        .map(ApprovedAnswer::from)
        .context("Presentation fixture approval does not match a completed answer")?;
    let options = output_window_options(cx);
    cx.open_window(options, |window, cx| {
        let output = cx.new(|_| Output {
            title: "Synthetic source".into(),
            capture: None,
            language: InterfaceLanguage::English,
            image: Some(image),
            approved_answer: Some(approved_answer),
        });
        let weak = output.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let weak = weak.clone();
            window
                .spawn(cx, async move |cx| {
                    let _ = cx.update(|window, cx| {
                        let _ = weak.update(cx, |output, _| output.clear_capture(window));
                        window.remove_window();
                    });
                })
                .detach();
            false
        });
        output
    })
    .map(Into::into)
}

fn show_without_activation(hwnd: HWND, scale: f32) -> bool {
    // GPUI's Windows backend does not honor focus=false on the initial reveal.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            (OUTPUT_WIDTH * scale).round() as i32,
            (OUTPUT_HEIGHT * scale).round() as i32,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER | SWP_SHOWWINDOW,
        )
        .is_ok()
    }
}

fn hwnd(window: &Window) -> Option<HWND> {
    if let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw() {
        Some(HWND(handle.hwnd.get() as *mut _))
    } else {
        None
    }
}

struct Output {
    title: String,
    capture: Option<WindowsPresentationCapture>,
    language: InterfaceLanguage,
    image: Option<Arc<RenderImage>>,
    approved_answer: Option<ApprovedAnswer>,
}

enum FramePoll {
    Unchanged,
    FirstFrame,
    Lost,
}

impl Output {
    fn close(&mut self, window: &mut Window) {
        // Hide the last composed frame immediately, even if native capture teardown is delayed.
        if let Some(hwnd) = hwnd(window) {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        self.clear_capture(window);
    }

    fn clear_capture(&mut self, window: &mut Window) {
        self.approved_answer = None;
        if let Some(image) = self.image.take() {
            let _ = window.drop_image(image);
        }
        if let Some(capture) = self.capture.take() {
            capture.stop();
        }
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> FramePoll {
        let update = self.capture.as_ref().map(|capture| capture.poll());
        match update {
            Some(PresentationUpdate::Waiting) => return FramePoll::Unchanged,
            Some(PresentationUpdate::Frame(frame)) => {
                if let Some(image) = frame_image(frame) {
                    let previous = self.image.replace(Arc::new(image));
                    let first = previous.is_none();
                    if let Some(previous) = previous {
                        let _ = window.drop_image(previous);
                    }
                    window.refresh();
                    cx.notify();
                    return if first {
                        FramePoll::FirstFrame
                    } else {
                        FramePoll::Unchanged
                    };
                }
            }
            None | Some(PresentationUpdate::Lost(_) | PresentationUpdate::Stopped) => {}
        }
        self.close(window);
        window.remove_window();
        FramePoll::Lost
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Open,
    Close,
    Select(Uuid, usize),
    Start(Uuid, usize),
    Approve(WindowId, GenerationIdentity),
    Clear(WindowId),
    Stop(WindowId),
}

impl Action {
    pub(super) fn invoke(self, view: &mut SetupWindow, cx: &mut Context<SetupWindow>) {
        match self {
            Self::Open => view.open_presentation_picker(cx),
            Self::Close => view.close_presentation_picker(cx),
            Self::Select(revision, index) => view.select_presentation_source(revision, index, cx),
            Self::Start(revision, index) => view.start_presentation(revision, index, cx),
            Self::Approve(output, identity) => {
                view.approve_presentation_answer(output, identity, cx)
            }
            Self::Clear(output) | Self::Stop(output) => {
                if view
                    .presentation_meeting()
                    .and_then(|live| live.presentation.output)
                    .is_some_and(|handle| handle.window_id() == output)
                {
                    if matches!(self, Self::Clear(_)) {
                        view.clear_presentation_answer(cx);
                    } else {
                        view.stop_presentation(cx);
                    }
                }
            }
        }
    }
}

pub(super) fn render_controls(
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let presentation = &live.presentation;
    let output = presentation.status(cx);
    let mut card = style.box_().child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child("Freely Presentation"),
    );
    if let Some(output) = &output {
        card = card
            .child(style.choice_label(
                accessibility,
                format!(
                    "{} {}",
                    if output.ready {
                        style.t("Presenting", "Показываем")
                    } else {
                        style.t("Opening", "Подключаем")
                    },
                    output.title
                ),
            ))
            .child(style.choice_label(
                accessibility,
                style.t(
                    "Select the Freely Presentation window in your meeting app.",
                    "Выберите окно Freely Presentation в приложении для встречи.",
                ),
            ));
    }
    if let Some(error) = presentation.error {
        card = card.child(style.choice_label(
            accessibility,
            match error {
                PresentationError::CannotList => style.t(
                    "Windows could not list windows for presentation.",
                    "Не удалось получить список окон для показа.",
                ),
                PresentationError::CannotStart => style.t(
                    "Could not start presenting this window. Choose a source again.",
                    "Не удалось начать показ окна. Выберите источник ещё раз.",
                ),
                PresentationError::SourceLost => style.t(
                    "The source became unavailable. Freely closed the presentation.",
                    "Источник стал недоступен. Freely завершил показ.",
                ),
            },
        ));
    }
    if let Some(picker) = &presentation.picker {
        let revision = picker.revision;
        card = card
            .when(
                picker.sources.is_empty() && presentation.error.is_none(),
                |card| {
                    card.child(style.choice_label(
                        accessibility,
                        style.t(
                            "Open a window you want to present, then refresh the list.",
                            "Откройте окно для показа и обновите список.",
                        ),
                    ))
                },
            )
            .child(
                div()
                    .id("presentation-sources")
                    .max_h(px(200.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(picker.sources.iter().enumerate().map(|(index, source)| {
                        style.choice_control(
                            cx,
                            accessibility,
                            ("presentation-source", index),
                            source.title().to_owned(),
                            picker.selected == Some(index),
                            Choice::Presentation(Action::Select(revision, index)),
                        )
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when_some(picker.selected, |actions, index| {
                        actions.child(style.choice_control(
                            cx,
                            accessibility,
                            "presentation-start",
                            style.t("Present selected window", "Показать выбранное окно"),
                            true,
                            Choice::Presentation(Action::Start(revision, index)),
                        ))
                    })
                    .child(style.choice_control(
                        cx,
                        accessibility,
                        "presentation-refresh",
                        style.t("Refresh windows", "Обновить окна"),
                        false,
                        Choice::Presentation(Action::Open),
                    ))
                    .child(style.choice_control(
                        cx,
                        accessibility,
                        "presentation-picker-close",
                        style.t("Close picker", "Закрыть выбор"),
                        false,
                        Choice::Presentation(Action::Close),
                    )),
            );
    } else {
        card = card.child(style.choice_control(
            cx,
            accessibility,
            "presentation-picker",
            style.t("Choose a window", "Выбрать окно"),
            false,
            Choice::Presentation(Action::Open),
        ));
    }
    card.when_some(output, |card, output| {
        card.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(output.shows_answer, |actions| {
                    actions.child(style.choice_control(
                        cx,
                        accessibility,
                        "presentation-clear-answer",
                        style.t(
                            "Remove answer from the presentation",
                            "Убрать ответ из показа",
                        ),
                        false,
                        Choice::Presentation(Action::Clear(output.id)),
                    ))
                })
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "presentation-stop",
                    style.t("Stop presenting", "Завершить показ"),
                    false,
                    Choice::Presentation(Action::Stop(output.id)),
                )),
        )
    })
}

fn frame_image(frame: ScreenFrame) -> Option<RenderImage> {
    let width = frame.size.width;
    let height = frame.size.height;
    let expected = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    if expected == 0 || expected != frame.bgra.len() {
        return None;
    }
    // GPUI uploads BGRA directly. RgbaImage is the allocation wrapper required by RenderImage.
    let buffer = image::RgbaImage::from_raw(width, height, frame.bgra)?;
    Some(RenderImage::new(vec![image::Frame::new(buffer)]))
}

impl Render for Output {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::text_scale::apply(window, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .bg(rgb(0x101115))
            .text_color(rgb(0xf0f2f8))
            .when_some(self.image.clone(), |view, image| {
                view.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .when(self.image.is_none(), |view| {
                view.child(match self.language {
                    InterfaceLanguage::English => "Waiting for the selected window…",
                    InterfaceLanguage::Russian => "Ожидаем выбранное окно…",
                })
            })
            .when_some(self.approved_answer.as_ref(), |view, answer| {
                view.child(
                    div()
                        .id("approved-presentation-answer")
                        .absolute()
                        .left_4()
                        .right_4()
                        .bottom_4()
                        .max_h(relative(0.45))
                        .overflow_y_scroll()
                        .rounded_md()
                        .bg(rgb(0x161a23))
                        .p_3()
                        .whitespace_normal()
                        .child(answer.text.clone()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_platform_win::screen_capture::ScreenSize;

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

    #[test]
    fn presentation_frame_retains_channel_order_and_rejects_extra_bytes() {
        let size = ScreenSize {
            width: 1,
            height: 1,
        };
        let pixel = [0x12, 0x34, 0x56, 0xff];
        let image = frame_image(ScreenFrame {
            size,
            bgra: pixel.to_vec(),
        })
        .expect("one complete BGRA pixel");
        assert_eq!(image.as_bytes(0), Some(pixel.as_slice()));

        let mut extra = pixel.to_vec();
        extra.push(0);
        assert!(frame_image(ScreenFrame { size, bgra: extra }).is_none());
        assert!(frame_image(ScreenFrame {
            size: ScreenSize {
                width: 0,
                height: 1
            },
            bgra: Vec::new(),
        })
        .is_none());
    }
}
