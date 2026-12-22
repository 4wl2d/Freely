//! The independent presentation window owns the latest image and the live
//! capture. Keep native window operations outside an active GPUI borrow when
//! Windows can synchronously deliver a resize.

#[cfg(test)]
use super::{completed_answer, AnswerSlice, GenerationIdentity};
use super::{typeset, ApprovedAnswer, PresentationError, SetupWindow};
use freely_desktop::theme::Theme;
use freely_platform_win::screen_capture::{
    PresentationUpdate, ScreenFrame, WindowsPresentationCapture,
};
use freely_storage::InterfaceLanguage;
use gpui::{
    div, img, prelude::*, px, rgb, size, App, Bounds, Context, Div, ObjectFit, Pixels, RenderImage,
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
const OUTPUT_WIDTH: f32 = typeset::WINDOW[0];
const OUTPUT_HEIGHT: f32 = typeset::WINDOW[1];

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
    /// The panel says something else now: the first frame is here, or
    /// another part of the answer fits.
    Changed,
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
        let answer = self
            .approved_answer
            .as_ref()
            .is_some_and(ApprovedAnswer::news);
        let changed = |first: bool| match first || answer {
            true => FramePoll::Changed,
            false => FramePoll::Unchanged,
        };
        match update {
            Some(PresentationUpdate::Waiting) => return changed(false),
            Some(PresentationUpdate::Frame(frame)) => {
                if let Some(image) = frame_image(frame) {
                    let previous = self.image.replace(Arc::new(image));
                    let first = previous.is_none();
                    if let Some(previous) = previous {
                        let _ = window.drop_image(previous);
                    }
                    window.refresh();
                    cx.notify();
                    return changed(first);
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
                Ok(FramePoll::Changed) => {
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

/// Participants see this window, so it stays dark and high contrast whatever
/// the panel uses: the Daybreak dark palette, or the Windows high-contrast
/// colours when that theme is on.
fn presentation_theme(cx: &App) -> Theme {
    let reduce_motion = crate::windows_app::contrast::animations_reduced();
    match crate::windows_app::contrast::Palette::current(cx) {
        Some(colors) => Theme::system_contrast(colors.theme_palette(), reduce_motion),
        None => Theme::new(true, false, 1., true, reduce_motion),
    }
}

/// The picture in its place. The window is never clear, so neither is the
/// place of a picture that has gone.
fn picture(image: Arc<RenderImage>, at: Bounds<Pixels>, corner: f32) -> Div {
    div()
        .absolute()
        .left(at.left())
        .top(at.top())
        .w(at.size.width)
        .h(at.size.height)
        .child(
            img(image)
                .size_full()
                .rounded(px(corner))
                .object_fit(ObjectFit::Fill),
        )
}

impl Render for Output {
    /// Its sizes follow the window and not the size of Windows text, which
    /// is a choice for the reader of this screen and not for the others.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = presentation_theme(cx).palette;
        let size = window.viewport_size();
        let page = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(palette.canvas));
        let Some(image) = self.image.clone() else {
            let scale = typeset::layout(size, 1., false).scale;
            let words = match self.language {
                InterfaceLanguage::English => "Nothing is shown right now",
                InterfaceLanguage::Russian => "Сейчас ничего не показывается",
            };
            return page.child(typeset::empty(words, scale, palette));
        };
        let natural = image.size(0);
        let aspect = natural.width.0 as f32 / natural.height.0.max(1) as f32;
        let layout = typeset::layout(size, aspect, self.approved_answer.is_some());
        let (Some(answer), Some(room)) = (&self.approved_answer, layout.answer) else {
            return page.child(picture(image, layout.picture, 0.));
        };
        let set = answer.set(room.size, layout.scale, window);
        let [shown, words] = set.settle(layout, room);
        page.child(picture(image, shown, typeset::CORNER * layout.scale))
            .child(
                div()
                    .absolute()
                    .left(words.left())
                    .top(words.top())
                    .w(words.size.width)
                    .h(words.size.height)
                    .child(set.draw(palette)),
            )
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
