//! Windows runs the system picker on the UI thread. The session runtime
//! owns pixel capture and encoding, then GPUI installs the reviewed image.

use super::{active, Notice, ReviewAction, ReviewTicket, ReviewedFrame};
use crate::windows_app::SetupWindow;
use freely_desktop::page::Room;
use freely_desktop::windows_screen_context::{
    pick_screen_source, ScreenCrop, ScreenPreview, WindowsScreenSource,
};
use freely_platform_win::screen_capture::ScreenCaptureError;
use gpui::{Context, Focusable, Image, ImageFormat, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

impl SetupWindow {
    pub(in crate::windows_app) fn choose_screen_source(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(hwnd) = screen_picker_owner(window) else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop.meeting.as_mut().filter(|live| {
            !live.confirm_end
                && active(live.status.phase)
                && live.meeting.screen.recipient().is_some()
        }) else {
            return;
        };
        let state = &mut live.screen_control;
        if state.picking || state.review().is_none() || state.pending_approval.is_some() {
            return;
        }
        // The child retains the exact retry after the old frame is given up,
        // even when its displayed answer disappears from the panel mirror.
        // The child validates the bound generation again on approval.
        if !live.meeting.is_isolated()
            && matches!(state.review(), Some(ReviewAction::Retry(generation)) if !live.meeting.can_retry_screen(generation))
        {
            state.notice = Some(Notice::RetryChanged);
            cx.notify();
            return;
        }
        live.meeting.review_screen(&desktop.runtime);
        if let Some(image) = state.clear_source_for_review() {
            let _ = window.drop_image(image);
        }
        state.picking = true;
        let ticket = ReviewTicket::new(live);
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            // GPUI keeps this future on the owning UI thread for the Windows picker.
            let result = pick_screen_source(hwnd).await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.finish_screen_pick(ticket, result, window, cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_screen_pick(
        &mut self,
        ticket: ReviewTicket,
        result: Result<Option<WindowsScreenSource>, ScreenCaptureError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = !self.display_ui_hidden();
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|live| ticket.owns(live))
        else {
            return;
        };
        live.screen_control.picking = false;
        if visible && ticket.current(live) && !live.confirm_end && active(live.status.phase) {
            match result {
                Ok(Some(source)) => {
                    live.screen_control.source_label = source
                        .display_name()
                        .ok()
                        .map(|label| label.chars().take(128).collect());
                    live.screen_control.source = Some(source);
                    self.prepare_screen_frame(None, window, cx);
                }
                Ok(None) => {}
                Err(_) => live.screen_control.notice = Some(Notice::Picker),
            }
        }
        cx.notify();
    }

    pub(super) fn prepare_screen_frame(
        &mut self,
        crop: Option<ScreenCrop>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| !live.confirm_end && active(live.status.phase))
        else {
            return;
        };
        let state = &mut live.screen_control;
        if state.pending_approval.is_some() {
            return;
        }
        let Some(source) = state.source.clone() else {
            return;
        };
        state.forget_preview(window);
        state.notice = None;
        if live
            .meeting
            .select_screen(source, crop, &desktop.runtime)
            .is_err()
        {
            state.source = None;
            state.source_label = None;
            state.notice = Some(Notice::Stale);
            cx.notify();
            return;
        }
        state.revision = state.revision.wrapping_add(1);
        state.preparing = true;
        let ticket = ReviewTicket::new(live);
        let screen = live.meeting.screen.clone();
        let preview = desktop.runtime.spawn(async move { screen.preview().await });
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            let result = preview.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let result = result.ok().and_then(Result::ok);
                    this.finish_screen_preview(ticket, result, window, cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_screen_preview(
        &mut self,
        ticket: ReviewTicket,
        result: Option<ScreenPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = !self.display_ui_hidden();
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|live| ticket.current(live))
        else {
            return;
        };
        let state = &mut live.screen_control;
        state.preparing = false;
        state.turn_page();
        if visible && !live.confirm_end && active(live.status.phase) {
            state.preview = result
                .filter(|frame| live.meeting.screen.is_preview_current(frame.id))
                .and_then(|frame| {
                    let image = Image::from_bytes(ImageFormat::Png, frame.png.to_vec())
                        .to_image_data(cx.svg_renderer())
                        .ok()?;
                    Some(ReviewedFrame { frame, image })
                });
            if state.preview.is_none() {
                state.notice = Some(Notice::Preview);
            } else if state.review() == Some(ReviewAction::Question)
                // In a low window the page would cover what is typed.
                && !Room::of(window).low()
            {
                // The question is what is missing now.
                if let Some(question) = live
                    .question
                    .as_ref()
                    .filter(|question| question.input.read(cx).value().trim().is_empty())
                {
                    window.focus(&question.input.focus_handle(cx));
                }
            }
        }
        cx.notify();
    }
}

fn screen_picker_owner(window: &Window) -> Option<HWND> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as *mut _))
}
