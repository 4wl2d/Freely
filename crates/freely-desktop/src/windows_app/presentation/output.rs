//! The independent presentation window owns the latest image and the live
//! capture. Keep native window operations outside an active GPUI borrow when
//! Windows can synchronously deliver a resize.

#[cfg(test)]
use super::{completed_answer, AnswerSlice, GenerationIdentity};
use super::{ApprovedAnswer, PresentationError, SetupWindow};
use freely_platform_win::screen_capture::{
    PresentationUpdate, ScreenFrame, WindowsPresentationCapture,
};
use freely_storage::InterfaceLanguage;
use gpui::{
    div, img, prelude::*, px, relative, rgb, size, App, Bounds, Context, ObjectFit, RenderImage,
    StyledImage, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
};

const WINDOW_TITLE: &str = "Freely Presentation";
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const OUTPUT_WIDTH: f32 = 960.;
const OUTPUT_HEIGHT: f32 = 540.;

pub(super) fn open(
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
pub(in crate::windows_app) fn surface_fixture_size() -> gpui::Size<gpui::Pixels> {
    size(px(OUTPUT_WIDTH), px(OUTPUT_HEIGHT))
}

#[cfg(test)]
pub(in crate::windows_app) fn open_surface_fixture(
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
    crate::windows_app::capture_privacy::before_show(hwnd);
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

pub(super) struct Output {
    pub(super) title: String,
    capture: Option<WindowsPresentationCapture>,
    language: InterfaceLanguage,
    pub(super) image: Option<Arc<RenderImage>>,
    pub(super) approved_answer: Option<ApprovedAnswer>,
}

enum FramePoll {
    Unchanged,
    FirstFrame,
    Lost,
}

impl Output {
    pub(super) fn close(&mut self, window: &mut Window) {
        // Hide the last composed frame immediately, even if native capture teardown is delayed.
        if let Some(hwnd) = hwnd(window) {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        self.clear_capture(window);
    }

    pub(super) fn clear_capture(&mut self, window: &mut Window) {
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

pub(super) fn monitor(handle: WindowHandle<Output>, cx: &mut Context<SetupWindow>) {
    cx.spawn(async move |parent, cx| {
        let allowed = parent
            .update(cx, |this, _| {
                this.presentation_meeting().is_some_and(|meeting| {
                    meeting.presentation.output == Some(handle)
                        && super::current_meeting_allows_presentation(meeting)
                })
            })
            .unwrap_or(false);
        if !allowed {
            let _ = handle.update(cx, |output, window, _| {
                output.close(window);
                window.remove_window();
            });
            let _ = parent.update(cx, |this, cx| {
                this.presentation_closed(handle.window_id(), None, cx)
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
        crate::windows_app::text_scale::apply(window, cx);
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
