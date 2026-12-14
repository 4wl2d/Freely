//! Hide is a protocol handshake. Make every window invisible before waiting
//! for the host, then settle credential changes before reporting Hidden.
use super::{publish, PanelRuntime};
use crate::native::NativePanel;
use crate::view::PanelView;
use crate::Message;
use anyhow::ensure;
use freely_mac_host::protocol::{PanelCommand, PanelEvent, PanelSnapshot, ShellAction};
use gpui::{AsyncApp, Window};
use std::io;
use tokio::sync::mpsc::UnboundedReceiver;

impl PanelView {
    /// Verification workers can be cancelled. A metadata write already handed
    /// to the host may have committed and must keep its pending receipt.
    pub(super) fn close_setup_editors(&mut self, panel: &NativePanel) {
        self.cloud_speech.close(panel);
        self.meeting_context.close(panel);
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
    pub(super) fn publish_hide_or_end(
        &self,
        cx: &mut AsyncApp,
        action: ShellAction,
    ) -> anyhow::Result<()> {
        let (revoke, plans) = self.window.update(cx, |view, window, cx| {
            let result = view.close_surfaces(&self.panel, window);
            cx.notify();
            result
        })?;
        close_plan_settings(plans)?;
        super::sharing::publish_screen_request(revoke)?;
        publish(&PanelEvent::Action(action))?;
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

    pub(super) async fn hide(
        mut self,
        cx: &mut AsyncApp,
        revision: u64,
        mut messages: UnboundedReceiver<Message>,
    ) -> anyhow::Result<()> {
        self.stop_background_work(cx)?;
        let completed_drag = self.placement.finish_placement(&self.panel.window);
        let (snapshot, revoke, plans) = self.window.update(cx, |view, window, _| {
            let (revoke, plans) = view.close_surfaces(&self.panel, window);
            let snapshot = PanelSnapshot {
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
            };
            (snapshot, revoke, plans)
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
        let (completed_compact_drag, completed_expanded_drag) = if snapshot.compact {
            (completed_drag, None)
        } else {
            (None, completed_drag)
        };
        publish(&PanelEvent::Hidden {
            revision,
            snapshot,
            completed_compact_drag,
            completed_expanded_drag,
        })?;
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
