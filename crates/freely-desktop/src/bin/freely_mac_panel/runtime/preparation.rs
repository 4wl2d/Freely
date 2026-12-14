//! Onboarding, audio source selection, model verification and download ownership.
use super::{publish, publish_if_some, PanelRuntime};
use crate::model::{ModelAction, ModelControl, ModelControlOrigin, ModelController, ModelState};
use crate::preparation::SetupChoice;
use crate::settings_window::SettingsSection;
use crate::view::welcome;
use freely_mac_host::protocol::{ApiAnswerSettingsFailure, PanelEvent};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::ModelInstallProgress;
use gpui::AsyncApp;
use std::sync::Arc;

impl PanelRuntime {
    pub(super) fn welcome(
        &mut self,
        cx: &mut AsyncApp,
        action: welcome::Action,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || !self.panel.window.isVisible() {
            return Ok(());
        }
        let (next, preparing) = self.window.update(cx, |view, _, cx| {
            if !view.can_open_setup_editor() {
                return (None, false);
            }
            let can_continue = view.has_answer_connection();
            let Some(prep) = &mut view.preparation else {
                return (None, false);
            };
            let previous_page = prep.page;
            let next =
                prep.page
                    .activate(action, &mut prep.choices.interface_language, can_continue);
            let preparing = previous_page != prep.page && prep.is_preparing();
            if preparing {
                prep.refresh_sources();
            }
            if previous_page != prep.page || next.is_some() {
                cx.notify();
            }
            (next, preparing)
        })?;
        if preparing && self.model.is_none() {
            self.reload_local_model(cx)?;
        }
        if let Some(next) = next {
            let _ = self.send.send(next);
        }
        Ok(())
    }

    pub(super) fn request_start(&self, cx: &mut AsyncApp, running: bool) -> anyhow::Result<()> {
        if running || !self.panel.window.isVisible() {
            return Ok(());
        }
        let event = self.window.update(cx, |view, _, cx| {
            let event = view.start_prepared();
            cx.notify();
            event
        })?;
        publish_if_some(event)?;
        Ok(())
    }
    fn control_visible(&self, origin: ModelControlOrigin) -> bool {
        match origin {
            ModelControlOrigin::Preparation => {
                self.panel.window.isVisible() && self.settings.is_none()
            }
            ModelControlOrigin::Settings(id) => self.visible_settings(id),
        }
    }

    pub(super) fn setup_choice(
        &self,
        cx: &mut AsyncApp,
        choice: SetupChoice,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || !self.control_visible(choice.origin) {
            return Ok(());
        }
        let selection = self.window.update(cx, |view, _, cx| {
            let selection = view.apply_setup_choice(choice);
            cx.notify();
            selection
        })?;
        if let Some(selection) = selection {
            publish(&PanelEvent::SetLocalSpeechModel(selection))?;
        }
        Ok(())
    }

    pub(super) fn model_control(
        &mut self,
        cx: &mut AsyncApp,
        control: ModelControl,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || !self.control_visible(control.origin) {
            return Ok(());
        }
        let Some(controller) = &mut self.model else {
            return Ok(());
        };
        self.window.update(cx, |view, _, cx| {
            if view.model_control(control.origin) != Some(control) {
                return;
            }
            let Some(view_model) = view
                .preparation
                .as_mut()
                .and_then(|prep| prep.model.as_mut())
            else {
                return;
            };
            let state = match control.action {
                ModelAction::Download | ModelAction::Repair | ModelAction::Resume => {
                    controller.download()
                }
                ModelAction::Cancel => {
                    controller.cancel();
                    ModelState::Cancelling
                }
            };
            view_model.set_state(state);
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn model_progress(
        &self,
        cx: &mut AsyncApp,
        identity: Arc<()>,
        progress: ModelInstallProgress,
    ) -> anyhow::Result<()> {
        if !self
            .model
            .as_ref()
            .is_some_and(|controller| controller.owns_event(&identity))
        {
            return Ok(());
        }
        self.window.update(cx, |view, _, cx| {
            if let Some(model) = view
                .preparation
                .as_mut()
                .and_then(|prep| prep.model.as_mut())
            {
                if matches!(
                    model.state,
                    ModelState::Downloading | ModelState::Progress(_)
                ) {
                    model.set_state(ModelState::Progress(progress));
                    cx.notify();
                }
            }
        })?;
        Ok(())
    }

    pub(super) fn model_finished(
        &mut self,
        cx: &mut AsyncApp,
        identity: Arc<()>,
        state: ModelState,
    ) -> anyhow::Result<()> {
        let Some(controller) = self
            .model
            .as_mut()
            .filter(|controller| controller.owns_event(&identity))
        else {
            return Ok(());
        };
        controller.finished();
        self.window.update(cx, |view, _, cx| {
            if let Some(model) = view
                .preparation
                .as_mut()
                .and_then(|prep| prep.model.as_mut())
            {
                model.set_state(state);
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn speech_model_saved(
        &mut self,
        cx: &mut AsyncApp,
        result: Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.desktop || running {
            return Ok(());
        }
        let changed = self.window.update(cx, |view, _, cx| {
            let changed = view
                .preparation
                .as_mut()
                .is_some_and(|prep| prep.local_speech_saved(result));
            cx.notify();
            changed
        })?;
        if changed {
            self.reload_local_model(cx)?;
        }
        Ok(())
    }
    pub(super) fn reload_local_model(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        // Dropping the old controller cancels its work. Its identity cannot
        // match any later controller, including after switching back.
        self.model = None;
        self.window.update(cx, |view, _, cx| {
            let local = view.cloud_speech.saved.is_none();
            let speech_settings = view
                .settings
                .as_ref()
                .is_some_and(|settings| settings.section == SettingsSection::SoundAndSpeech);
            if let Some(prep) = view
                .preparation
                .as_mut()
                .filter(|prep| prep.is_preparing() || speech_settings)
            {
                prep.model = if local {
                    let (controller, preview) =
                        ModelController::open(&prep.local_speech, self.send.clone());
                    self.model = controller;
                    Some(preview)
                } else {
                    None
                };
                cx.notify();
            }
        })?;
        Ok(())
    }
}
