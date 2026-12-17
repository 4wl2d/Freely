//! Panel visibility, focus, motion and keyboard navigation.
use super::sharing::publish_screen_request;
use super::{publish, PanelRuntime};
use crate::appearance;
use crate::native::provider_fields::Field;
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
        if self.desktop && self.panel.window.isVisible() && self.settings.is_none() {
            if matches!(input, Input::Toggle) {
                // Command+K can interrupt a drag before the mouse-up.
                self.panel.cancel_drag();
                self.end_drag()?;
                if running {
                    self.set_compact(cx, false)?;
                }
            }
            self.window.update(cx, |view, _, cx| {
                view.handle_actions(input, &self.panel);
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
            if locked {
                publish_placement(self.placement.finish_placement(&self.panel.window))?;
            }
            publish(&PanelEvent::SetPositionLock {
                revision: self.revision,
                locked,
            })?;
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
        running && self.panel.window.isVisible() && self.settings.is_none()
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
            if appearance::refresh(&self.panel.window, self.mtm, view.panel_opacity.saved) {
                if let Some(settings) = &self.settings {
                    appearance::apply_backdrop(settings.native_window(), self.mtm);
                }
                cx.notify();
            }
        })?;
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
            if view.cloud_speech.open || view.custom_answers.open {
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
        self.window.update(cx, |_, window, _| {
            if backwards {
                window.focus_prev();
            } else {
                window.focus_next();
            }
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
        }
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
        let panel = &self.panel;
        let placement = &mut self.placement;
        if compact && panel.question.editor.hasMarkedText() {
            return Ok(());
        }
        let resize = self.window.update(cx, |view, _, cx| {
            if view.compact_meeting == compact || (compact && !view.can_collapse_meeting()) {
                return None;
            }
            view.compact_meeting = compact;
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
