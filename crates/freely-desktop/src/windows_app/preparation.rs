//! Welcome, local speech model selection, and background readiness checks.
use super::{
    session::{prepare_models, LocalModelPreparation},
    ModelState, SetupWindow, UpdateCheck,
};
use freely_desktop::updates;
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, InterfaceLanguage};
use freely_stt::ModelInstallError;
use gpui::{Context, Window};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

impl SetupWindow {
    pub(super) fn welcome_language(&self) -> Option<InterfaceLanguage> {
        self.desktop.as_ref()?.welcome_language
    }

    pub(super) fn set_welcome_language(
        &mut self,
        language: InterfaceLanguage,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(language_setting) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.welcome_language.as_mut())
        {
            *language_setting = language;
            cx.notify();
        }
    }

    pub(super) fn finish_welcome(&mut self, connect_ai: bool, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(language) = desktop.welcome_language else {
            return;
        };
        let language_changed = language != desktop.settings.interface_language;
        if let Err(error) = desktop.edit_settings(|settings| {
            if language_changed {
                settings.interface_language = language;
            }
            settings.preferences.onboarding_completed = true;
        }) {
            desktop.error = Some(error.to_string());
            cx.notify();
            return;
        }
        desktop.welcome_language = None;
        desktop.error = None;
        if connect_ai {
            self.open_answers(cx);
        }
        self.prepare_model(false, cx);
        self.reload_sources(cx);
        cx.notify();
    }

    pub(super) fn check_updates(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| {
            desktop.is_idle() && !matches!(desktop.update_check, UpdateCheck::Checking)
        }) else {
            return;
        };
        desktop.update_check = UpdateCheck::Checking;
        let check = desktop.runtime.spawn(updates::check());
        cx.spawn(async move |this, cx| {
            let result = match check.await {
                Ok(Ok(status)) => UpdateCheck::Checked(status),
                _ => UpdateCheck::Failed,
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(desktop) = this.desktop.as_mut() {
                    desktop.update_check = result;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn choose_local_model(
        &mut self,
        selection: DesktopLocalSpeechModel,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden()
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.answer_setup.is_some()
            || self.speech_setup.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if !desktop.is_idle() || desktop.settings.cloud_speech.is_some() {
            return;
        }
        if desktop.settings.local_speech != selection {
            let chosen = LocalModelPreparation::new(selection.clone(), &desktop.model_root);
            // The catalog only exposes linked, bundled variants. Recheck at the action
            // boundary before replacing the saved selection.
            if chosen.installation.is_none() {
                desktop.error = Some("The selected local speech model is unavailable.".into());
                cx.notify();
                return;
            }
            if let Err(error) = desktop.edit_settings(|settings| settings.local_speech = selection)
            {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
            desktop.local_model = chosen;
        }
        self.local_model_options_open = false;
        desktop.error = None;
        if desktop
            .local_model
            .is_ready_for(&desktop.settings.local_speech)
        {
            cx.notify();
            return;
        }
        self.prepare_model(false, cx);
    }

    pub(super) fn toggle_local_model_options(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        self.local_model_options_open = !self.local_model_options_open;
        cx.notify();
    }

    pub(super) fn prepare_model(&mut self, download: bool, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.settings.cloud_speech.is_some() || !desktop.is_idle() {
            return;
        }
        desktop.sync_local_model();
        let model = &mut desktop.local_model;
        let Some(installation) = model
            .installation
            .clone()
            .filter(|_| model.cancel.is_none())
        else {
            cx.notify();
            return;
        };
        model.state = if download {
            ModelState::Downloading
        } else {
            ModelState::Checking
        };
        let cancel = Arc::<AtomicBool>::default();
        model.cancel = Some(cancel.clone());
        let job = desktop
            .runtime
            .spawn(prepare_models(installation, cancel.clone(), download));
        cx.spawn(async move |this, cx| {
            while download && !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Some(desktop) = this.desktop.as_ref() else {
                            return false;
                        };
                        if !desktop.local_model.owns_check(&cancel) {
                            return false;
                        }
                        if desktop.local_model.selection != desktop.settings.local_speech {
                            cancel.store(true, Ordering::Release);
                        } else {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(desktop) = this.desktop.as_mut() {
                    let model = &mut desktop.local_model;
                    if !model.owns_check(&cancel) {
                        return;
                    }
                    model.cancel = None;
                    if model.selection != desktop.settings.local_speech {
                        return;
                    }
                    model.state = match result {
                        Ok(Ok(())) => ModelState::Ready,
                        Ok(Err(ModelInstallError::NotInstalled | ModelInstallError::Cancelled)) => {
                            ModelState::DownloadNeeded
                        }
                        Ok(Err(error)) => ModelState::Failed(error.to_string()),
                        Err(error) => ModelState::Failed(error.to_string()),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn cancel_model(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.local_model.cancel.as_ref())
        {
            cancel.store(true, Ordering::Release);
            cx.notify();
        }
    }

    pub(super) fn edit_settings(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut DesktopSettings),
    ) {
        self.cancel_pending_plan_start(cx);
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.is_idle() {
            desktop.error = desktop
                .edit_settings(edit)
                .err()
                .map(|error| error.to_string());
            desktop.chooser = None;
            cx.notify();
        }
    }

    pub(super) fn toggle_transcription_only(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.primary_window(window)
            && self.can_open_settings()
            && self.settings_window.is_none()
            && self.actions.is_none()
            && (self.transcription_only
                || self
                    .desktop
                    .as_ref()
                    .is_some_and(|desktop| desktop.settings.has_answer_provider()))
        {
            self.transcription_only = !self.transcription_only;
            cx.notify();
        }
    }
}
