//! Panel layout and the frozen transcript selection are local to this
//! window. They never pause or replace the session running behind it.
use super::{
    compact_position, text_scale, SetupWindow, TextField, COMPACT_SIZE, MIN_PANEL_HEIGHT, MIN_WIDTH,
};
use freely_desktop::meeting_export::format_transcript;
use gpui::{prelude::*, size, Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_RESTORE};

impl SetupWindow {
    pub(super) fn set_meeting_preferences(&mut self, open: bool, cx: &mut Context<Self>) {
        if !self.can_open_meeting_actions() || self.actions.is_some() {
            return;
        }
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            live.preferences_open = open;
            if open {
                live.panel_scroll
                    .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
            }
            cx.notify();
        }
    }

    pub(super) fn remember_expanded_size(&mut self, window: &Window) {
        let normal_size = window.window_bounds().get_bounds().size;
        self.expanded_size = size(
            normal_size.width.max(MIN_WIDTH),
            normal_size.height.max(MIN_PANEL_HEIGHT),
        );
    }

    pub(super) fn expand_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.is_compact())
        {
            active.expanded = true;
            window.resize(self.expanded_size);
            compact_position::restore(window, cx);
            cx.notify();
        }
    }

    pub(super) fn select_transcript(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| live.can_jump_to_latest() && live.transcript_selection.is_none())
        else {
            return;
        };
        // Freeze the selected excerpt while the live session keeps transcribing.
        let text = format_transcript(&live.transcript, false, desktop.settings.interface_language);
        live.transcript_selection = Some(cx.new(|cx| TextField::answer(&text, cx)));
        live.panel_scroll.scroll_to_bottom();
        cx.notify();
    }

    pub(super) fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.hint_shortcut_editor.is_some()
        {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.can_jump_to_latest())
        {
            active.transcript_selection = None;
            active.panel_scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    pub(super) fn collapse_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.expanded && !active.confirm_end && !active.saving)
        {
            active.expanded = false;
            active.preferences_open = false;
            active.transcript_selection = None;
            if let Some(question) = &active.question {
                question.input.update(cx, TextField::deactivate_tsf);
            }
            self.remember_expanded_size(window);
            resize_to_compact(window, cx);
            cx.notify();
        }
    }

    pub(super) fn offer_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            if active.is_compact() {
                window.resize(self.expanded_size);
                compact_position::restore(window, cx);
            }
            if !active.confirm_end {
                active.end_dialog_generation += 1;
                active.confirm_end = true;
            }
            cx.notify();
        }
    }

    pub(super) fn continue_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(desktop) = self.desktop.as_mut() {
            if let Some(active) = desktop.meeting.as_mut().filter(|meeting| !meeting.saving) {
                active.confirm_end = false;
                desktop.close_after_stop = None;
                if active.is_compact() {
                    resize_to_compact(window, cx);
                }
                cx.notify();
            }
        }
    }
}

pub(super) fn resize_to_compact(window: &mut Window, cx: &Context<SetupWindow>) {
    if window.is_maximized() {
        // GPUI's Windows zoom API only maximizes. Queue restore before the resize.
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                // The handle is borrowed from the live GPUI window for this call.
                let _ = unsafe { ShowWindowAsync(HWND(handle.hwnd.get() as *mut _), SW_RESTORE) };
            }
        }
    }
    window.resize(size(
        COMPACT_SIZE.width,
        COMPACT_SIZE.height * text_scale::factor(cx),
    ));
    compact_position::restore(window, cx);
}
