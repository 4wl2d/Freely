//! The pages behind the rows of Prepare, local speech model selection and
//! background readiness checks.
use super::{
    session::{prepare_models, LocalModelPreparation},
    Desktop, ModelState, SetupWindow, SourceChooser, UpdateCheck,
};
use freely_desktop::updates;
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, InterfaceLanguage};
use freely_stt::ModelInstallError;
use gpui::{Context, Window};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A decision behind a row of Prepare. Its page takes the window until Done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Audio,
    Transcription,
    Answers,
    Notes,
}

impl Part {
    /// The words of its row.
    pub(super) fn title(self, russian: bool) -> &'static str {
        match (self, russian) {
            (Self::Audio, false) => "Audio",
            (Self::Audio, true) => "Звук",
            (Self::Transcription, false) => "Transcription",
            (Self::Transcription, true) => "Расшифровка",
            (Self::Answers, false) => "AI answers",
            (Self::Answers, true) => "Ответы ИИ",
            (Self::Notes, false) => "Meeting notes",
            (Self::Notes, true) => "Заметки встречи",
        }
    }
}

impl Desktop {
    /// The chosen local model is on its way, and nobody stopped it.
    pub(super) fn model_arriving(&self) -> bool {
        let model = &self.local_model;
        self.settings.cloud_speech.is_none()
            && model.selection == self.settings.local_speech
            && matches!(model.state, ModelState::Downloading)
            && model
                .cancel
                .as_ref()
                .is_some_and(|cancel| !cancel.load(Ordering::Acquire))
    }

    /// Nothing is left to do about transcription. A download goes on by
    /// itself, so it never holds the setup up: only Start waits for it.
    pub(super) fn speech_settled(&self) -> bool {
        self.speech_ready() || self.model_arriving()
    }

    /// Another model would stop the download of the chosen one. The files
    /// that arrived stay, but only the answer to the question stops it, never
    /// a second press of the same row.
    fn asks_before_switching(&mut self, other: &DesktopLocalSpeechModel, answered: bool) -> bool {
        let asks = self.model_arriving() && !answered;
        if asks {
            self.local_model.waiting = Some(other.clone());
        }
        asks
    }
}

impl SetupWindow {
    /// Opens the page behind a row of Prepare.
    pub(super) fn open_part(&mut self, part: Part, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self
                .desktop
                .as_ref()
                .is_none_or(|desktop| !desktop.is_idle() || desktop.guide().is_some())
        {
            return;
        }
        self.show_part(Some(part), cx);
        if part == Part::Notes {
            self.open_meeting_context_draft(cx);
            if let Some(draft) = &self.meeting_context_draft {
                draft.focus(cx);
            }
        }
    }

    /// Goes back to the rows. Their choices are saved already.
    pub(super) fn close_part(&mut self, cx: &mut Context<Self>) {
        if self.prepare_part.is_some() && !self.display_ui_hidden() {
            self.show_part(None, cx);
        }
    }

    /// Lists that were open on the page it leaves do not stay open.
    fn show_part(&mut self, part: Option<Part>, cx: &mut Context<Self>) {
        self.prepare_part = part;
        self.local_model_options_open = false;
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.more_connections = Default::default();
            desktop.chooser = None;
            desktop.local_model.waiting = None;
        }
        cx.notify();
    }

    /// Whether the text of this meeting's notes is entered, so a start takes
    /// what the person sees.
    pub(super) fn notes_committed(&self, cx: &Context<Self>) -> bool {
        self.meeting_context_draft
            .as_ref()
            .is_none_or(|draft| draft.snapshot(cx).is_some())
    }

    /// Whether Start meeting would start one now.
    pub(super) fn ready_to_start(&self, cx: &Context<Self>) -> bool {
        self.desktop
            .as_ref()
            .is_some_and(|desktop| desktop.can_start(self.transcription_only))
            && self.notes_committed(cx)
    }

    /// Puts the failure on screen away.
    pub(super) fn dismiss_failure(&mut self, cx: &mut Context<Self>) {
        if let Some(desktop) = self.desktop.as_mut() {
            if desktop.error.take().is_some() {
                desktop.start_error = None;
                cx.notify();
            }
        }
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
        self.use_local_model(selection, false, cx);
    }

    fn use_local_model(
        &mut self,
        selection: DesktopLocalSpeechModel,
        may_stop_download: bool,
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
            if desktop.asks_before_switching(&selection, may_stop_download) {
                cx.notify();
                return;
            }
            let chosen = LocalModelPreparation::new(selection.clone(), &desktop.model_root);
            // The catalog only exposes linked, bundled variants. Recheck at the action
            // boundary before replacing the saved selection.
            if chosen.installation.is_none() {
                desktop.error = Some(
                    match desktop.settings.interface_language {
                        InterfaceLanguage::English => {
                            "This speech model is not included in this version of Freely. Choose another model."
                        }
                        InterfaceLanguage::Russian => {
                            "Эта модель речи не входит в эту версию Freely. Выберите другую модель."
                        }
                    }
                    .into(),
                );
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
        desktop.local_model.waiting = None;
        if self.settings_window.is_some() {
            self.local_model_options_open = false;
        }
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

    /// The answer that the download may stop for the other model.
    pub(super) fn switch_model(&mut self, cx: &mut Context<Self>) {
        let waiting = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.local_model.waiting.clone());
        if let Some(model) = waiting {
            self.use_local_model(model, true, cx);
        }
    }

    pub(super) fn keep_download(&mut self, cx: &mut Context<Self>) {
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.local_model.waiting = None;
        }
        cx.notify();
    }

    /// Opens or closes the choice of another model. On the Transcription
    /// page of Prepare the models are listed already, and this shows every
    /// variant of them.
    pub(super) fn toggle_local_model_options(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if self.prepare_part.is_some() {
            return self.toggle_chooser(SourceChooser::Models, cx);
        }
        self.local_model_options_open = !self.local_model_options_open;
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.chooser = None;
            desktop.local_model.waiting = None;
        }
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
                    model.waiting = None;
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
            cx.notify();
        }
    }

    pub(super) fn toggle_transcription_only(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.primary_window(window)
            && self.can_open_settings()
            && self.settings_window.is_none()
            && self.actions.is_none()
            && self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.can_change_answer_mode(self.transcription_only))
        {
            self.transcription_only = !self.transcription_only;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_download_never_holds_the_setup_up_until_it_is_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::load(
            root.path().to_owned(),
            tokio::runtime::Handle::current(),
            Default::default(),
        )
        .unwrap();
        assert!(!desktop.speech_settled());
        let cancel = Arc::<AtomicBool>::default();
        desktop.local_model.state = ModelState::Downloading;
        desktop.local_model.cancel = Some(cancel.clone());
        assert!(desktop.speech_settled());
        // Only a meeting has to wait for it.
        assert!(!desktop.speech_ready());
        cancel.store(true, Ordering::Release);
        assert!(!desktop.speech_settled());
        // Pressing another model twice is not the answer that stops it.
        let other = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert!(!desktop.asks_before_switching(&other, false));
        cancel.store(false, Ordering::Release);
        for _ in 0..2 {
            assert!(desktop.asks_before_switching(&other, false));
            assert!(desktop.local_model.waiting.as_ref() == Some(&other));
        }
        assert!(!desktop.asks_before_switching(&other, true));
        // The files of another model settle nothing.
        desktop.settings.local_speech = other;
        assert!(!desktop.speech_settled());
    }
}
