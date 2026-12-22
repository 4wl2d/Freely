//! Panel visibility, focus, motion and keyboard navigation.
use super::sharing::publish_screen_request;
use super::{publish, PanelRuntime};
use crate::appearance;
use crate::native::provider_fields::Field;
use crate::settings_window::{SettingsScope, SettingsSection};
use crate::view::{ChromeAction, UpdateNotice};
use freely_desktop::action_menu::Input;
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{PanelEvent, Route};
use freely_storage::PanelGeometry;
use gpui::AsyncApp;
use objc2_app_kit::NSTextInputClient;
use uuid::Uuid;

impl PanelRuntime {
    pub(super) fn set_capture_privacy(
        &self,
        cx: &mut AsyncApp,
        enabled: bool,
    ) -> anyhow::Result<()> {
        let visible = self.settings.as_ref().map_or_else(
            || self.panel.window.isVisible(),
            |settings| settings.is_visible(),
        );
        if !self.desktop || self.hidden || !visible {
            return Ok(());
        }
        // Controls send a specific choice. A second activation of an old
        // accessibility node must never undo the user's latest click.
        if self.window.read_with(cx, |view, _| view.capture_privacy)? != enabled {
            freely_platform_mac::capture_privacy::set_enabled(self.mtm, enabled);
            if let Some(item) = &self.status_item {
                item.set_capture_privacy(enabled);
            }
            publish(&PanelEvent::SetCapturePrivacy(enabled))?;
            self.window.update(cx, |view, _, cx| {
                view.capture_privacy = enabled;
                view.meeting_ui.capture_note_read = false;
                cx.notify();
            })?;
        }
        Ok(())
    }

    pub(super) fn actions(
        &mut self,
        cx: &mut AsyncApp,
        input: Input,
        running: bool,
    ) -> anyhow::Result<()> {
        if self.desktop && self.panel.window.isVisible() && (running || self.settings.is_none()) {
            let toggle = matches!(input, Input::Toggle);
            let strip = running && self.window.read_with(cx, |view, _| view.compact_meeting)?;
            if toggle {
                // Command+K can interrupt a drag before the mouse-up.
                self.panel.cancel_drag();
                self.end_drag()?;
                if running {
                    self.set_compact(cx, false)?;
                }
            }
            if self.settings.is_some() {
                return Ok(());
            }
            self.window.update(cx, |view, _, cx| {
                if toggle {
                    view.dragging = false;
                }
                view.handle_actions(input, &self.panel, strip);
                cx.notify();
            })?;
        }
        Ok(())
    }

    pub(super) fn set_position_lock(
        &mut self,
        cx: &mut AsyncApp,
        locked: bool,
    ) -> anyhow::Result<()> {
        if self.desktop
            && self.panel.window.isVisible()
            && self.settings.is_none()
            && self.window.update(cx, |view, _, cx| {
                if !view.can_set_position_lock(locked) {
                    return false;
                }
                view.position_saving = true;
                view.position_error = false;
                cx.notify();
                true
            })?
        {
            self.save_position_lock(locked)?;
        }
        Ok(())
    }

    /// Asks the host to save the lock, with the place it keeps.
    pub(super) fn save_position_lock(&mut self, locked: bool) -> anyhow::Result<()> {
        if locked {
            publish_placement(self.placement.finish_placement(&self.panel.window))?;
        }
        publish(&PanelEvent::SetPositionLock {
            revision: self.revision,
            locked,
        })?;
        Ok(())
    }

    /// Header and diagnostics actions. Each one is rechecked against the
    /// state it was offered for, since VoiceOver can retain an old button.
    pub(super) fn chrome(
        &mut self,
        cx: &mut AsyncApp,
        action: ChromeAction,
        running: bool,
    ) -> anyhow::Result<()> {
        // A hidden panel takes no action. The lock, Settings, update and
        // reload paths each require the desktop panel themselves; dismissals
        // and Show in Finder only touch this view.
        if self.hidden {
            return Ok(());
        }
        match action {
            ChromeAction::RetryPositionLock => {
                let retry = self.window.read_with(cx, |view, _| {
                    view.position_error.then_some(!view.position_locked)
                })?;
                if let Some(locked) = retry {
                    self.set_position_lock(cx, locked)?;
                }
            }
            ChromeAction::OpenSettings => {
                // Try again opens the page that failed to open.
                let retry = self.window.read_with(cx, |view, _| {
                    view.settings_error
                        .then(|| view.settings_retry.unwrap_or(SettingsSection::Interface))
                })?;
                if let Some(section) = retry.filter(|_| !running) {
                    self.open_settings(cx, SettingsScope::Preparation, Some(section))?;
                }
            }
            ChromeAction::RetryUpdateCheck => {
                if self.window.read_with(cx, |view, _| {
                    matches!(view.update_notice, Some(UpdateNotice::Failed))
                })? {
                    self.check_updates(cx, running)?;
                }
            }
            ChromeAction::ReloadSettings => self.reload_settings(cx, running)?,
            _ => self
                .window
                .update(cx, |view, _, cx| view.chrome_action(action, cx))?,
        }
        Ok(())
    }

    pub(super) fn position_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<bool, ()>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.position_saving = false;
            view.position_error = result.is_err();
            if let Ok(locked) = result {
                view.position_locked = locked;
                self.panel.set_position_locked(locked);
            }
            cx.notify();
        })?;
        Ok(())
    }
    pub(super) fn active_meeting(&self, running: bool) -> bool {
        running && self.panel.window.isVisible()
    }

    pub(super) fn focus_reading(&self, running: bool) {
        if self.active_meeting(running) {
            self.panel.focus_reading();
        }
    }

    pub(super) fn select_all_reading(
        &self,
        cx: &mut AsyncApp,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.active_meeting(running) {
            return Ok(());
        }
        self.window.update(cx, |view, _, cx| {
            view.select_all_reading();
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn copy_selection(
        &self,
        cx: &mut AsyncApp,
        running: bool,
        expected: Option<Uuid>,
    ) -> anyhow::Result<()> {
        if !self.active_meeting(running) {
            return Ok(());
        }
        self.window
            .update(cx, |view, _, cx| view.copy_selection(expected, cx))?;
        Ok(())
    }

    pub(super) fn copy_displayed_answer(
        &self,
        cx: &mut AsyncApp,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.active_meeting(running) {
            return Ok(());
        }
        if let Some(control) = self
            .window
            .read_with(cx, |view, _| view.answer_control(AnswerAction::Copy))?
        {
            let _ = self.send.send(control.message());
        }
        Ok(())
    }

    pub(super) fn refresh_appearance(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if appearance::refresh(&self.panel.window, view.panel_opacity.saved) {
                if let Some(settings) = &self.settings {
                    appearance::apply_page(settings.native_window(), self.mtm);
                }
                cx.notify();
            }
        })?;
        Ok(())
    }

    /// Moves the light behind the panel to what the view shows now.
    pub(super) fn refresh_landscape(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        let landscape = self.window.read_with(cx, |view, _| view.landscape())?;
        appearance::show_landscape(&self.panel.window, landscape, self.mtm);
        Ok(())
    }

    pub(super) fn focus_provider_field(
        &self,
        cx: &mut AsyncApp,
        row: Field,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || !self.panel.window.isKeyWindow() || self.settings.is_some() {
            return Ok(());
        }
        self.window.update(cx, |view, _, cx| {
            if view.connection_editor_open() {
                view.provider_fields.focus(row);
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn focus_control(&self, cx: &mut AsyncApp, backwards: bool) -> anyhow::Result<()> {
        if !self.panel.window.isVisible()
            || !self.panel.window.isKeyWindow()
            || self.settings.is_some()
        {
            return Ok(());
        }
        self.window.update(cx, |_, window, cx| {
            crate::view::move_keyboard(backwards, window, cx);
        })?;
        Ok(())
    }

    pub(super) fn jump_to_latest(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if view.jump_to_latest() {
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn begin_drag(
        &mut self,
        cx: &mut AsyncApp,
        origin: [f64; 2],
        compact: bool,
    ) -> anyhow::Result<()> {
        if self.desktop
            && self.panel.window.isVisible()
            && self.window.read_with(cx, |view, _| {
                view.compact_meeting == compact && !view.position_locked
            })?
        {
            self.placement.drag_started(origin);
            self.panel.watch_drag(cx, self.mtm, self.send.clone());
            self.window.update(cx, |view, _, cx| {
                view.dragging = true;
                cx.notify();
            })?;
        }
        Ok(())
    }

    pub(super) fn drag_ended(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.end_drag()?;
        self.window.update(cx, |view, _, cx| {
            if std::mem::take(&mut view.dragging) {
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn end_drag(&mut self) -> anyhow::Result<()> {
        publish_placement(self.placement.finish_drag(&self.panel.window))
    }

    pub(super) fn displays_changed(&mut self) {
        self.panel.cancel_drag();
        self.placement
            .displays_changed(self.panel.window.isVisible().then_some(&*self.panel.window));
    }

    pub(super) fn set_compact(&mut self, cx: &mut AsyncApp, compact: bool) -> anyhow::Result<()> {
        if compact && self.panel.question.editor.hasMarkedText() {
            return Ok(());
        }
        let in_meeting = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.scope().is_meeting_only());
        if !compact && in_meeting && self.leave_meeting_settings(cx)?.is_none() {
            return Ok(());
        }
        self.folded_for_settings = false;
        let panel = &self.panel;
        let placement = &mut self.placement;
        let resize = self.window.update(cx, |view, _, cx| {
            if view.compact_meeting == compact || (compact && !view.can_collapse_meeting()) {
                return None;
            }
            view.compact_meeting = compact;
            if compact {
                // The strip has no room for the stop-sending-audio question.
                view.meeting_ui.confirm_stop_cloud = false;
                view.note_collapse();
            }
            cx.notify();
            Some((view.text_size.saved, view.session_running && !compact))
        })?;
        if let Some((percent, editor_visible)) = resize {
            publish_placement(placement.finish_placement(&panel.window))?;
            panel.resize_meeting(compact, percent);
            placement.restore(&panel.window, compact);
            panel.set_editor_visible(editor_visible);
        }
        Ok(())
    }

    /// Back to the strip from the list that only needed the room of the panel.
    /// The strip goes on with the line it had.
    pub(super) fn back_to_strip(&mut self, cx: &mut AsyncApp, running: bool) -> anyhow::Result<()> {
        if !self.desktop || !self.active_meeting(running) {
            return Ok(());
        }
        let line = self.window.read_with(cx, |view, _| view.meeting_ui.line)?;
        self.set_compact(cx, true)?;
        self.window.update(cx, |view, _, _| {
            if view.compact_meeting {
                view.meeting_ui.line = line;
            }
        })?;
        Ok(())
    }

    pub(super) fn change_route(&self, cx: &mut AsyncApp, route: Route) -> anyhow::Result<()> {
        let revoke = self.window.update(cx, |view, window, cx| {
            view.presentation_picker.close();
            let revoke = view.screen_picker.close_picker(window);
            view.select_route(if view.session.transcription_only {
                Route::Transcript
            } else {
                route
            });
            cx.notify();
            revoke
        })?;
        publish_screen_request(revoke)?;
        Ok(())
    }

    pub(super) fn focus_question(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        if self
            .window
            .read_with(cx, |view, _| view.session.transcription_only)?
        {
            return Ok(());
        }
        self.set_compact(cx, false)?;
        let revoke = self.window.update(cx, |view, window, cx| {
            let revoke = if matches!(view.route, Route::Transcript) {
                view.screen_picker.close_picker(window)
            } else {
                None
            };
            view.select_route(Route::Answer);
            cx.notify();
            revoke
        })?;
        publish_screen_request(revoke)?;
        self.panel.focus_question();
        Ok(())
    }
}

fn publish_placement(placement: Option<PanelGeometry>) -> anyhow::Result<()> {
    if let Some(geometry) = placement {
        let event = if geometry.expanded {
            PanelEvent::MovedExpandedPanel(geometry)
        } else {
            PanelEvent::MovedCompactPanel(geometry)
        };
        publish(&event)?;
    }
    Ok(())
}
