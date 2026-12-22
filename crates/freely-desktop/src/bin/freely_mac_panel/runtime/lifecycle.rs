//! Ordinary Hide keeps the GPUI entity alive. Only shutdown settles outstanding
//! credential receipts, removes AppKit hooks and releases the root window.
use super::{publish, PanelRuntime};
use crate::native::NativePanel;
use crate::view::PanelView;
use crate::Message;
use anyhow::ensure;
use freely_mac_host::protocol::{
    PanelCommand, PanelEvent, PanelLaunch, PanelSnapshot, ShellAction,
};
use gpui::{AsyncApp, Window};
use std::io;
use tokio::sync::mpsc::UnboundedReceiver;

impl PanelView {
    /// Verification workers can be cancelled. A metadata write already handed
    /// to the host may have committed and must keep its pending receipt.
    pub(super) fn close_setup_editors(&mut self, panel: &NativePanel) {
        self.cloud_speech.close(panel);
        self.meeting_context.close_for_panel(panel);
        self.custom_answers.close(panel);
        if let Some(local) = &mut self.local_answers {
            local.close(panel);
        }
        if let Some(api) = &mut self.api_answers {
            api.close(panel);
        }
    }

    pub(super) fn close_plans(&mut self) -> (bool, bool) {
        (
            self.chatgpt_settings.close(),
            self.grok_build_settings.close(),
        )
    }

    fn close_surfaces(
        &mut self,
        panel: &NativePanel,
        window: &mut Window,
    ) -> (
        Option<freely_mac_host::protocol::ScreenContextRequest>,
        (bool, bool),
    ) {
        let close_plans = self.close_plans();
        self.close_setup_editors(panel);
        self.presentation_picker.close();
        (self.screen_picker.close(window), close_plans)
    }
}

impl PanelRuntime {
    pub(super) fn publish_end(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        let (revoke, plans) = self.window.update(cx, |view, window, cx| {
            let result = view.close_surfaces(&self.panel, window);
            view.meeting_ui.ended = true;
            cx.notify();
            result
        })?;
        close_plan_settings(plans)?;
        super::sharing::publish_screen_request(revoke)?;
        publish(&PanelEvent::Action(ShellAction::End))?;
        Ok(())
    }

    fn stop_background_work(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.close_settings(cx)?;
        ensure!(
            self.export_dialog.cancel(),
            "the save sheet remained visible during shutdown"
        );
        self.pending_update.take();
        if let Some(model) = &self.model {
            model.cancel();
        }
        Ok(())
    }

    pub(super) fn disconnect(mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        self.stop_background_work(cx)?;
        // A lost host pipe leaves any staged key's publication uncertain.
        self.window.update(cx, |view, window, _| {
            let _ = view.close_surfaces(&self.panel, window);
        })?;
        self.panel.hide()?;
        self.window
            .update(cx, |_, window, _| window.remove_window())
    }

    fn hidden_receipt(&mut self, cx: &AsyncApp, revision: u64) -> anyhow::Result<PanelEvent> {
        let completed_drag = self.placement.finish_placement(&self.panel.window);
        let snapshot = self.window.read_with(cx, |view, _| PanelSnapshot {
            route: view.route,
            transcription_only: view
                .preparation
                .as_ref()
                .is_some_and(|prep| prep.transcription_only),
            scroll: view.scroll_offset(),
            draft: self.panel.question.editor.string().to_string(),
            selection: self.panel.question.selection(),
            draft_scroll: self.panel.question.scroll_offset(),
            compact: view.compact_meeting,
            expanded_size: self
                .desktop
                .then(|| self.panel.expanded_size(view.compact_meeting)),
        })?;
        let (completed_compact_drag, completed_expanded_drag) = if snapshot.compact {
            (completed_drag, None)
        } else {
            (None, completed_drag)
        };
        Ok(PanelEvent::Hidden {
            revision,
            snapshot,
            completed_compact_drag,
            completed_expanded_drag,
        })
    }

    pub(super) fn conceal(&mut self, cx: &mut AsyncApp, revision: u64) -> anyhow::Result<()> {
        if !self.desktop || revision <= self.revision {
            return Ok(());
        }
        ensure!(self.export_dialog.cancel(), "a save sheet remained visible");
        if let Some(settings) = &self.settings {
            // Only the context editor has a mutable draft in a second window.
            // Never retain a pending screen-sharing/recovery confirmation.
            if self
                .window
                .read_with(cx, |view, _| view.meeting_context.is_open())?
            {
                settings.conceal(cx)?;
            } else {
                self.close_settings(cx)?;
                self.unfold_after_settings(cx)?;
            }
        }
        let receipt = self.hidden_receipt(cx, revision)?;
        let (language, running) = self.window.update(cx, |view, window, cx| {
            view.cancel_destination();
            view.cancel_diagnostics();
            // Screen permission belongs to the old visibility revision. Never
            // silently grant it again on Show.
            view.presentation_picker.close();
            if let Some(image) = view.screen_picker.retire_visibility() {
                let _ = window.drop_image(image);
            }
            view.display_share_recovery = Default::default();
            view.dragging = false;
            // A destructive question never waits behind Hide.
            view.meeting_ui.confirm_stop_cloud = false;
            cx.notify();
            (view.settings_language(), view.session_running)
        })?;
        self.panel.conceal()?;
        self.revision = revision;
        self.hidden = true;
        self.refresh_menu(language, running);
        publish(&receipt)?;
        Ok(())
    }

    pub(super) fn restore(&mut self, cx: &mut AsyncApp, launch: PanelLaunch) -> anyhow::Result<()> {
        if !self.desktop || launch.revision <= self.revision {
            return Ok(());
        }
        self.revision = launch.revision;
        self.toggle_shortcut = launch.toggle_shortcut;
        let (language, running, reload_model) = self.window.update(cx, |view, window, cx| {
            if !self.hidden {
                // Rapid toggles can supersede a Hide before its command was
                // sent. The previous screen grant was still retired.
                view.presentation_picker.close();
                if let Some(image) = view.screen_picker.retire_visibility() {
                    let _ = window.drop_image(image);
                }
                view.display_share_recovery = Default::default();
            }
            let reload =
                launch.settings_loaded && view.refresh_saved_settings(&launch, &self.panel);
            view.hint_shortcut.toggle = launch.toggle_shortcut;
            // A new read settles what the dismissed notice reported.
            view.reload_dismissed = false;
            view.dragging = false;
            super::settings::apply_text_size(window, &self.panel, view.text_size.saved);
            cx.notify();
            (view.settings_language(), view.session_running, reload)
        })?;
        if reload_model && !running {
            self.reload_local_model(cx)?;
        }
        // A settings write with an uncertain result can change the saved
        // opacity while the panel is away. Apply it before ordering it in.
        self.refresh_appearance(cx)?;
        self.placement.displays_changed(Some(&self.panel.window));
        if let Some(settings) = &self.settings {
            settings.restore()?;
        } else {
            self.panel.show()?;
        }
        self.hidden = false;
        self.refresh_menu(language, running);
        publish(&PanelEvent::Shown {
            revision: self.revision,
        })?;
        for message in self.deferred_verifications.drain(..) {
            let _ = self.send.send(message);
        }
        Ok(())
    }

    /// Refresh settings: the same Hide and Show a person would perform. The
    /// host answers Show with a fresh read of the saved settings, and
    /// restore() reconciles it like any other Show. When both arrive before
    /// the host sends the Hide, only the Show reaches this panel.
    pub(super) fn reload_settings(
        &mut self,
        cx: &mut AsyncApp,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.desktop
            || running
            || self.hidden
            || self.settings.is_some()
            || !self.panel.window.isVisible()
            || !self
                .window
                .read_with(cx, |view, _| view.can_reload_settings())?
        {
            return Ok(());
        }
        publish(&PanelEvent::Action(ShellAction::Hide))?;
        publish(&PanelEvent::Action(ShellAction::Show))?;
        Ok(())
    }

    pub(super) async fn shutdown(
        mut self,
        cx: &mut AsyncApp,
        revision: u64,
        mut messages: UnboundedReceiver<Message>,
    ) -> anyhow::Result<()> {
        self.stop_background_work(cx)?;
        let receipt = self.hidden_receipt(cx, revision)?;
        let (revoke, plans) = self.window.update(cx, |view, window, _| {
            view.close_surfaces(&self.panel, window)
        })?;
        close_plan_settings(plans)?;
        super::sharing::publish_screen_request(revoke)?;
        self.panel.hide()?;
        self.status_item.take();

        while self
            .window
            .read_with(cx, |view, _| view.awaiting_save_receipt())?
        {
            let Some(message) = messages.recv().await else {
                return Ok(());
            };
            if matches!(message, Message::ParentClosed) {
                // Never infer rejection from a closed pipe.
                return self
                    .window
                    .update(cx, |_, window, _| window.remove_window());
            }
            if let Message::Command(command) = message {
                self.settle_hidden_receipt(cx, command)?;
            }
        }

        // Release AppKit's hooks before removing GPUI's root view.
        drop(self.panel);
        self.window
            .update(cx, |_, window, _| window.remove_window())?;
        publish(&receipt)?;
        Ok(())
    }

    fn settle_hidden_receipt(
        &self,
        cx: &mut AsyncApp,
        command: PanelCommand,
    ) -> anyhow::Result<()> {
        // Hidden panels must not reactivate UI or restart a local model check.
        match command {
            PanelCommand::ApiAnswerSettingsResult(result) => self.api_saved(cx, result),
            PanelCommand::LocalAnswerSettingsResult(result) => self.local_saved(cx, result),
            PanelCommand::CustomAnswerSettingsResult(result) => self.custom_saved(cx, result),
            PanelCommand::CloudSpeechSettingsResult(result) => {
                self.speech_saved(cx, result).map(|_| ())
            }
            _ => Ok(()),
        }
    }
}

pub(super) fn close_plan_settings((chatgpt, grok_build): (bool, bool)) -> io::Result<()> {
    if chatgpt {
        publish(&PanelEvent::CloseChatGptSettings)?;
    }
    if grok_build {
        publish(&PanelEvent::CloseGrokBuildSettings)?;
    }
    Ok(())
}
