//! Onboarding, audio source selection, model verification and download ownership.
use super::{publish, publish_if_some, PanelRuntime};
use crate::model::{
    LocalModelScan, ModelAction, ModelControl, ModelControlOrigin, ModelController, ModelState,
};
use crate::preparation::SetupChoice;
use crate::settings_window::SettingsSection;
use crate::view::welcome::{self, SetupPage};
use crate::view::PanelView;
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
        if let welcome::Action::CancelStart(request) = action {
            let pending = self.window.read_with(cx, |view, _| {
                !view.cloud_speech.awaiting_consent()
                    && view.preparation.as_ref().is_some_and(|prep| {
                        matches!(prep.page, SetupPage::Ready | SetupPage::Preparation)
                            && prep.submitting
                            && prep.pending_start == Some(request)
                    })
            })?;
            if pending {
                self.publish_end(cx)?;
            }
            return Ok(());
        }
        let (next, check_model) = self.window.update(cx, |view, window, cx| {
            if !view.can_open_setup_editor() {
                return (None, false);
            }
            let Some(prep) = &mut view.preparation else {
                return (None, false);
            };
            let previous_page = prep.page;
            if previous_page == SetupPage::Audio && action == welcome::Action::ConfirmAudio {
                prep.refresh_sources();
            }
            let next = view.activate_welcome(action);
            let Some(prep) = view.preparation.as_mut() else {
                return (None, false);
            };
            let changed = previous_page != prep.page;
            if changed {
                if matches!(prep.page, SetupPage::Audio | SetupPage::Ready) {
                    prep.refresh_sources();
                }
                if previous_page == SetupPage::Welcome && prep.page == SetupPage::Audio {
                    prep.check_initial_microphone();
                    prep.suggest_call_app();
                }
                // Return Tab navigation to the new page, never to a retired button.
                if let Some(focus) = &prep.setup_focus {
                    window.focus(focus);
                }
            }
            cx.notify();
            (
                next,
                changed && prep.page == SetupPage::Speech && view.cloud_speech.saved.is_none(),
            )
        })?;
        if check_model && self.model.is_none() {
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
            if view.can_request_start() {
                if let Some(prep) = view.preparation.as_mut() {
                    prep.refresh_sources();
                }
            }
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
        let selection = self.window.update(cx, |view, window, cx| {
            let section = |view: &PanelView| {
                view.preparation
                    .as_ref()
                    .and_then(|prep| prep.open_section())
            };
            let before = section(view);
            let selection = view.apply_setup_choice(choice);
            // A row of Prepare opened its choices or closed them: the
            // keyboard goes with the page, as it does between steps.
            if section(view) != before {
                view.focus_setup(window);
            }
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
            if let Some(prep) = view.preparation.as_mut() {
                if matches!(state, ModelState::Ready)
                    && !prep.local_models.installed.contains(&prep.local_speech)
                {
                    prep.local_models.installed.push(prep.local_speech.clone());
                }
                if let Some(model) = prep.model.as_mut() {
                    model.set_state(state);
                    cx.notify();
                }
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
                .filter(|prep| prep.page.needs_model() || speech_settings)
            {
                prep.model = if local {
                    let (controller, preview) =
                        ModelController::open(&prep.local_speech, self.send.clone());
                    self.model = controller;
                    prep.local_models = LocalModelScan::read();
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
