//! The window's own tools at the right of the header, the same on every page
//! that offers them.
use super::controls;
use super::meeting::{actions, collapse};
use super::page::{Privacy, Tools};
use super::style::Style;
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::SetupWindow;
use freely_desktop::icons::Icon;
use gpui::{prelude::*, Context};

impl SetupWindow {
    /// The tools this page offers now. A question about hiding the panel or
    /// ending the meeting, and the panel behind Settings, offer none.
    pub(super) fn header_tools(
        &self,
        frame: Option<&Frame>,
        style: Style,
        cx: &Context<Self>,
    ) -> Tools {
        let asking = self
            .display_share
            .as_ref()
            .is_some_and(|owner| owner.confirming);
        let Some(desktop) = self
            .desktop
            .as_ref()
            .filter(|desktop| !asking && self.settings_window.is_none() && !desktop.stopping)
        else {
            return Tools::default();
        };
        // Ending a meeting is a question. It takes an answer and no tools, but
        // the meeting still runs, and so does the question who sees Freely.
        let status = self.privacy_status();
        let mut tools = Tools {
            privacy: Some(Privacy {
                label: style.privacy_label(status),
                words: style
                    .privacy_switch(status, true, frame, cx)
                    .into_any_element(),
                icon: style
                    .privacy_switch(status, false, frame, cx)
                    .into_any_element(),
            }),
            ..Tools::default()
        };
        if self.asks_to_end() {
            return tools;
        }
        let live = desktop.meeting.as_ref();
        if live.is_none() && self.can_open_settings() {
            let settings = controls::tool_button(
                style,
                cx,
                frame,
                Target::OpenSettings,
                "open-settings",
                Icon::Settings,
                style.t("Settings", "Настройки"),
            );
            let menu = controls::tool_button(
                style,
                cx,
                frame,
                Target::OpenActions,
                "open-actions",
                Icon::Search,
                style.t("Actions · Ctrl+K", "Действия · Ctrl+K"),
            );
            tools.icons = vec![settings.into_any_element(), menu.into_any_element()];
        }
        if let Some(live) = self.meeting_page() {
            if self.can_show_meeting_actions() {
                tools
                    .icons
                    .push(actions(frame, style, cx).into_any_element());
            }
            if !live.saving {
                tools
                    .icons
                    .push(collapse(frame, style, cx).into_any_element());
            }
        }
        tools.hide = self.primary_privacy_control_visible().then(|| {
            let name = style.t(
                "Hide Freely for full-display sharing",
                "Скрыть Freely для показа всего экрана",
            );
            controls::tool_button(
                style,
                cx,
                frame,
                Target::PrepareDisplayPrivacy,
                "display-privacy-confirm",
                Icon::Hide,
                name,
            )
            .into_any_element()
        });
        tools
    }
}
