//! Provider actions run in the primary panel. The editor owns probes and
//! drafts. Only acknowledged host writes can change which route is selected.

use super::{publish, publish_if_some, PanelRuntime};
use crate::view::api_answers::{self, Action as ApiAnswerAction};
use crate::view::chatgpt_settings::{self, Received as ChatGptSettingsReceived};
use crate::view::cloud_speech_ui::{self, Action as CloudSpeechAction};
use crate::view::custom_answers::{self, Action as CustomAnswerAction};
use crate::view::grok_build_settings::{self, Received as GrokBuildSettingsReceived};
use crate::view::local_answers::{self, Action as LocalAnswerAction};
use crate::view::PanelView;
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate, ChatGptSettingsEvent,
    CloudSpeechSettingsUpdate, CustomAnswerSettingsUpdate, GrokBuildSettingsEvent,
    LocalAnswerSettingsUpdate, PanelEvent,
};
use gpui::AsyncApp;

impl PanelRuntime {
    fn edit_connection(
        &self,
        cx: &mut AsyncApp,
        edit: impl FnOnce(&mut PanelView) -> Option<PanelEvent>,
    ) -> anyhow::Result<()> {
        if !self.desktop || self.settings.is_some() || !self.panel.window.isVisible() {
            return Ok(());
        }
        let event = self.window.update(cx, |view, _, cx| {
            if view.session_running {
                return None;
            }
            let event = edit(view);
            cx.notify();
            event
        })?;
        publish_if_some(event)?;
        Ok(())
    }

    pub(super) fn local_answer(
        &self,
        cx: &mut AsyncApp,
        action: LocalAnswerAction,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            if matches!(action, LocalAnswerAction::Open) && !view.can_open_setup_editor() {
                return None;
            }
            let expected = view.answer_route_selection();
            let language = view.settings_language();
            let local = view.local_answers.as_mut()?;
            local.action(action, expected, &self.panel, language, self.send.clone())
        })
    }

    pub(super) fn local_finished(
        &self,
        cx: &mut AsyncApp,
        revision: u64,
        finished: local_answers::Finished,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            view.local_answers
                .as_mut()?
                .finished(revision, finished, &self.panel)
        })
    }

    pub(super) fn api_answer(
        &self,
        cx: &mut AsyncApp,
        action: ApiAnswerAction,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            if matches!(action, ApiAnswerAction::Open) && !view.can_open_setup_editor() {
                return None;
            }
            let expected = view.answer_route_selection();
            let language = view.settings_language();
            let api = view.api_answers.as_mut()?;
            api.action(action, expected, &self.panel, language, self.send.clone())
        })
    }

    pub(super) fn api_finished(
        &self,
        cx: &mut AsyncApp,
        revision: u64,
        finished: api_answers::Finished,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            let language = view.settings_language();
            view.api_answers
                .as_mut()?
                .finished(revision, finished, &self.panel, language)
        })
    }

    pub(super) fn custom_answer(
        &self,
        cx: &mut AsyncApp,
        action: CustomAnswerAction,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            let language = view.settings_language();
            if matches!(action, CustomAnswerAction::Open) {
                if view.can_open_setup_editor() {
                    let expected = view.answer_route_selection();
                    view.custom_answers.open(expected, &self.panel, language);
                }
                return None;
            }
            view.custom_answers
                .action(action, &self.panel, language, self.send.clone())
        })
    }

    pub(super) fn custom_finished(
        &self,
        cx: &mut AsyncApp,
        revision: u64,
        finished: custom_answers::Finished,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            view.custom_answers
                .finished(revision, finished, &self.panel)
        })
    }

    pub(super) fn cloud_speech(
        &self,
        cx: &mut AsyncApp,
        action: CloudSpeechAction,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            if let CloudSpeechAction::Consent(decision) = action {
                return view.finish_consent(decision);
            }
            if (matches!(action, CloudSpeechAction::Open) && !view.can_open_setup_editor())
                || view.cloud_speech.awaiting_consent()
            {
                return None;
            }
            let language = view.settings_language();
            view.cloud_speech
                .action(action, &self.panel, language, self.send.clone())
        })
    }

    pub(super) fn speech_finished(
        &self,
        cx: &mut AsyncApp,
        revision: u64,
        finished: cloud_speech_ui::Finished,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            let language = view.settings_language();
            view.cloud_speech
                .finished(revision, finished, &self.panel, language)
        })
    }

    pub(super) fn chatgpt(
        &self,
        cx: &mut AsyncApp,
        action: chatgpt_settings::Action,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            if matches!(action, chatgpt_settings::Action::Open) && !view.can_open_setup_editor() {
                return None;
            }
            if matches!(action, chatgpt_settings::Action::ManageUsage) && view.chatgpt_settings.open
            {
                use objc2_app_kit::NSWorkspace;
                use objc2_foundation::{NSString, NSURL};
                if let Some(url) =
                    NSURL::URLWithString(&NSString::from_str("https://chatgpt.com/settings/usage"))
                {
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
                return None;
            }
            view.chatgpt_settings.action(action)
        })
    }

    pub(super) fn grok_build(
        &self,
        cx: &mut AsyncApp,
        action: grok_build_settings::Action,
    ) -> anyhow::Result<()> {
        self.edit_connection(cx, |view| {
            if matches!(action, grok_build_settings::Action::Open) && !view.can_open_setup_editor()
            {
                return None;
            }
            view.grok_build_settings.action(action)
        })
    }

    pub(super) fn local_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<LocalAnswerSettingsUpdate, String>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if !view
                .local_answers
                .as_ref()
                .is_some_and(local_answers::LocalAnswers::awaiting_save_receipt)
            {
                return;
            }
            let selected = result.as_ref().ok().filter(|update| update.saved.is_some());
            if selected.is_some() {
                view.chatgpt_settings.clear_selected();
                view.grok_build_settings.clear_selected();
            }
            let retirement_failed =
                selected
                    .zip(view.api_answers.as_mut())
                    .is_some_and(|(update, api)| {
                        api.replaced_by_local(
                            update.retired_api_answer.as_ref(),
                            update.durability_warning,
                        )
                    });
            let custom_cleanup_failed = selected.is_some_and(|update| {
                view.custom_answers.replaced(
                    update.retired_custom_answer.as_ref(),
                    update.durability_warning,
                )
            });
            if let Some(local) = view.local_answers.as_mut() {
                local.saved(
                    result,
                    &self.panel,
                    retirement_failed || custom_cleanup_failed,
                );
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn api_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            let retired = result.as_ref().ok().map(|update| {
                (
                    update.retired_custom_answer.clone(),
                    update.durability_warning,
                )
            });
            let language = view.settings_language();
            if let Some(api) = view.api_answers.as_mut() {
                if api.saved(result, &self.panel, language) {
                    if let Some((retired, durability_warning)) = retired {
                        if view
                            .custom_answers
                            .replaced(retired.as_ref(), durability_warning)
                        {
                            api.warn_about_retired_key();
                        }
                    }
                    view.chatgpt_settings.clear_selected();
                    view.grok_build_settings.clear_selected();
                    if let Some(local) = view.local_answers.as_mut() {
                        local.saved = None;
                    }
                }
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn custom_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            let api_cleanup_failed = result
                .as_ref()
                .ok()
                .filter(|update| update.saved.is_some() && view.custom_answers.acknowledges(update))
                .zip(view.api_answers.as_mut())
                .is_some_and(|(update, api)| {
                    api.replaced_by_local(
                        update.retired_api_answer.as_ref(),
                        update.durability_warning,
                    )
                });
            if view
                .custom_answers
                .saved(result, &self.panel, api_cleanup_failed)
            {
                view.chatgpt_settings.clear_selected();
                view.grok_build_settings.clear_selected();
                if let Some(local) = &mut view.local_answers {
                    local.saved = None;
                }
            }
            cx.notify();
        })?;
        Ok(())
    }
    pub(super) fn speech_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>,
    ) -> anyhow::Result<bool> {
        self.window.update(cx, |view, _, cx| {
            let was_cloud = view.cloud_speech.saved.is_some();
            let language = view.settings_language();
            view.cloud_speech.saved(result, &self.panel, language);
            cx.notify();
            was_cloud != view.cloud_speech.saved.is_some()
        })
    }

    pub(super) fn chatgpt_received(
        &self,
        cx: &mut AsyncApp,
        request_id: u64,
        event: ChatGptSettingsEvent,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.desktop || running {
            return Ok(());
        }
        let response = self.window.update(cx, |view, _, cx| {
            match view
                .chatgpt_settings
                .received(request_id, event, self.panel.window.isVisible())
            {
                ChatGptSettingsReceived::Ignored => return None,
                ChatGptSettingsReceived::OpenBrowser(url) => {
                    use objc2_app_kit::NSWorkspace;
                    use objc2_foundation::{NSString, NSURL};
                    // GPUI's open_url discards the result. Close the one-shot
                    // listener immediately if the OS cannot open a browser.
                    if !NSURL::URLWithString(&NSString::from_str(url.as_str()))
                        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
                    {
                        cx.notify();
                        return view.chatgpt_settings.browser_unavailable(request_id);
                    }
                }
                ChatGptSettingsReceived::Selected {
                    retired_custom_answer,
                } => {
                    view.grok_build_settings.clear_selected();
                    if view
                        .custom_answers
                        .replaced(retired_custom_answer.as_ref(), false)
                    {
                        view.chatgpt_settings.warn_about_retired_key();
                    }
                    if let Some(local) = &mut view.local_answers {
                        local.saved = None;
                    }
                    if let Some(api) = &mut view.api_answers {
                        api.saved = None;
                    }
                }
                ChatGptSettingsReceived::Send(event) => {
                    cx.notify();
                    return Some(*event);
                }
                ChatGptSettingsReceived::Updated => {}
            }
            cx.notify();
            None
        })?;
        if let Some(response) = response {
            publish(&response)?;
        }
        Ok(())
    }

    pub(super) fn grok_received(
        &self,
        cx: &mut AsyncApp,
        request_id: u64,
        event: GrokBuildSettingsEvent,
        running: bool,
    ) -> anyhow::Result<()> {
        if !self.desktop || running {
            return Ok(());
        }
        let continuation = self.window.update(cx, |view, _, cx| {
            match view.grok_build_settings.received(request_id, event) {
                GrokBuildSettingsReceived::Ignored => return None,
                GrokBuildSettingsReceived::Send(event) => {
                    cx.notify();
                    return Some(*event);
                }
                GrokBuildSettingsReceived::Updated => {}
                GrokBuildSettingsReceived::Selected {
                    retired_api_answer,
                    retired_custom_answer,
                } => {
                    view.chatgpt_settings.clear_selected();
                    let custom_cleanup_failed = view
                        .custom_answers
                        .replaced(retired_custom_answer.as_ref(), false);
                    if let Some(local) = &mut view.local_answers {
                        local.saved = None;
                    }
                    view.grok_build_settings.retirement_warning = view
                        .grok_build_settings
                        .selected()
                        .zip(view.api_answers.as_mut())
                        .is_some_and(|(selected, api)| {
                            api.replaced_by_grok_build(selected, retired_api_answer.as_ref())
                        })
                        || custom_cleanup_failed;
                }
            }
            cx.notify();
            None
        })?;
        publish_if_some(continuation)?;
        Ok(())
    }
}
