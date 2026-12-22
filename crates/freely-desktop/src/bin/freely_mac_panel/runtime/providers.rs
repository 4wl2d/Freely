//! Provider actions run in the primary panel. The editor owns probes and
//! drafts. Only acknowledged host writes can change which route is selected.

use super::{publish, publish_if_some, PanelRuntime};
use crate::official_page::{self, OfficialPage};
use crate::view::api_answers::editor::Origin;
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
            let from_settings = view.editor_from_settings();
            let event = edit(view);
            // An editor the Settings window opened goes back there when it
            // closes, as its Back says.
            if let Some(section) = view.settings_return(from_settings) {
                let _ = self.send.send(crate::Message::OpenSettingsSection(section));
            }
            cx.notify();
            event
        })?;
        publish_if_some(event)?;
        Ok(())
    }

    /// A saved connection has nothing left to ask, so its editor leads
    /// straight back: to Prepare, or to the Settings page that opened it.
    fn leave_settled_editor(&self, view: &mut PanelView) -> (bool, bool) {
        let from_settings = view.editor_from_settings();
        let Some(connected) = view.settled_editor() else {
            return (false, false);
        };
        view.close_setup_editors(&self.panel);
        let plans = view.close_plans();
        if let Some(section) = view.settings_return(from_settings) {
            let _ = self.send.send(crate::Message::OpenSettingsSection(section));
        } else if connected {
            // The rows show the new choice. After a disconnect the list of
            // other ways stays.
            view.close_setup_section();
        }
        plans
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
            let origin = Origin::of(view);
            let local = view.local_answers.as_mut()?;
            if matches!(action, LocalAnswerAction::Open) && !local.open {
                local.origin = origin;
                local.list = view.provider_fields.scroll().clone();
            }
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
            let origin = Origin::of(view);
            let api = view.api_answers.as_mut()?;
            if matches!(action, ApiAnswerAction::Open) && !api.open {
                api.origin = origin;
                api.list = view.provider_fields.scroll().clone();
            }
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
                    view.custom_answers.origin = Origin::of(view);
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
            match action {
                CloudSpeechAction::Consent(decision) => return view.finish_consent(decision),
                CloudSpeechAction::ConsentLanguage(request, language) => {
                    view.change_consent_language(request, language);
                    return None;
                }
                _ => {}
            }
            if (matches!(action, CloudSpeechAction::Open) && !view.can_open_setup_editor())
                || view.cloud_speech.awaiting_consent()
            {
                return None;
            }
            let language = view.settings_language();
            if matches!(action, CloudSpeechAction::Open) && !view.cloud_speech.open {
                view.cloud_speech.origin = Origin::of(view);
            }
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
            if matches!(action, chatgpt_settings::Action::Open) {
                if !view.can_open_setup_editor() {
                    return None;
                }
                if !view.chatgpt_settings.open {
                    view.chatgpt_settings.origin = Origin::of(view);
                    view.chatgpt_settings.list = view.provider_fields.scroll().clone();
                }
            }
            if matches!(action, chatgpt_settings::Action::ManageUsage) && view.chatgpt_settings.open
            {
                official_page::open(OfficialPage::ChatGptUsage);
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
            if matches!(action, grok_build_settings::Action::Open) {
                if !view.can_open_setup_editor() {
                    return None;
                }
                if !view.grok_build_settings.open {
                    view.grok_build_settings.origin = Origin::of(view);
                }
            }
            view.grok_build_settings.action(action)
        })
    }

    pub(super) fn local_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<LocalAnswerSettingsUpdate, String>,
    ) -> anyhow::Result<()> {
        let plans = self.window.update(cx, |view, _, cx| {
            if !view
                .local_answers
                .as_ref()
                .is_some_and(local_answers::LocalAnswers::awaiting_save_receipt)
            {
                return (false, false);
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
            self.leave_settled_editor(view)
        })?;
        super::lifecycle::close_plan_settings(plans)?;
        Ok(())
    }

    pub(super) fn api_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
    ) -> anyhow::Result<()> {
        let plans = self.window.update(cx, |view, _, cx| {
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
            self.leave_settled_editor(view)
        })?;
        super::lifecycle::close_plan_settings(plans)?;
        Ok(())
    }

    pub(super) fn custom_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>,
    ) -> anyhow::Result<()> {
        let plans = self.window.update(cx, |view, _, cx| {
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
            self.leave_settled_editor(view)
        })?;
        super::lifecycle::close_plan_settings(plans)?;
        Ok(())
    }

    pub(super) fn speech_saved(
        &self,
        cx: &mut AsyncApp,
        result: Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>,
    ) -> anyhow::Result<bool> {
        let (changed, plans) = self.window.update(cx, |view, _, cx| {
            let was_cloud = view.cloud_speech.saved.is_some();
            let language = view.settings_language();
            view.cloud_speech.saved(result, &self.panel, language);
            cx.notify();
            (
                was_cloud != view.cloud_speech.saved.is_some(),
                self.leave_settled_editor(view),
            )
        })?;
        super::lifecycle::close_plan_settings(plans)?;
        Ok(changed)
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
        let (response, plans) = self.window.update(cx, |view, _, cx| {
            match view
                .chatgpt_settings
                .received(request_id, event, self.panel.window.isVisible())
            {
                ChatGptSettingsReceived::Ignored => return (None, (false, false)),
                ChatGptSettingsReceived::OpenBrowser(url) => {
                    // Close the one-shot listener immediately if the OS
                    // cannot open a browser.
                    if !super::open_url(url.as_str()) {
                        cx.notify();
                        return (
                            view.chatgpt_settings.browser_unavailable(request_id),
                            (false, false),
                        );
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
                    return (Some(*event), (false, false));
                }
                ChatGptSettingsReceived::Updated => {}
            }
            cx.notify();
            let models = view.chatgpt_settings.load_models();
            (models, self.leave_settled_editor(view))
        })?;
        if let Some(response) = response {
            publish(&response)?;
        }
        super::lifecycle::close_plan_settings(plans)?;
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
        let (continuation, plans) = self.window.update(cx, |view, _, cx| {
            match view.grok_build_settings.received(request_id, event) {
                GrokBuildSettingsReceived::Ignored => return (None, (false, false)),
                GrokBuildSettingsReceived::Send(event) => {
                    cx.notify();
                    return (Some(*event), (false, false));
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
            (None, self.leave_settled_editor(view))
        })?;
        publish_if_some(continuation)?;
        super::lifecycle::close_plan_settings(plans)?;
        Ok(())
    }
}
