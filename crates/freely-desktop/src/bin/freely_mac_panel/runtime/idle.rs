//! The status item and an optional update check belong to the idle panel.
use super::PanelRuntime;
use crate::view::UpdateNotice;
use crate::Message;
use freely_desktop::macos_status_item::StatusItem;
use freely_desktop::updates::{self, UpdateStatus};
use freely_mac_host::protocol::{MeetingLanguage, ShellAction};
use gpui::AsyncApp;
use objc2_foundation::MainThreadMarker;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone)]
enum IdleMenuAction {
    Shell(ShellAction),
    Settings,
    CheckUpdates,
}

const IDLE_MENU: &[(&str, IdleMenuAction)] = &[
    (
        "Focus question",
        IdleMenuAction::Shell(ShellAction::FocusQuestion),
    ),
    ("Start session", IdleMenuAction::Shell(ShellAction::Start)),
    ("Hide Freely", IdleMenuAction::Shell(ShellAction::Hide)),
];
const DESKTOP_IDLE_MENU_EN: &[(&str, IdleMenuAction)] = &[
    ("Prepare meeting", IdleMenuAction::Shell(ShellAction::Show)),
    ("Settings…", IdleMenuAction::Settings),
    ("Check for Updates…", IdleMenuAction::CheckUpdates),
    ("Hide Freely", IdleMenuAction::Shell(ShellAction::Hide)),
];
const DESKTOP_IDLE_MENU_RU: &[(&str, IdleMenuAction)] = &[
    (
        "Подготовка к встрече",
        IdleMenuAction::Shell(ShellAction::Show),
    ),
    ("Настройки…", IdleMenuAction::Settings),
    ("Проверить обновления…", IdleMenuAction::CheckUpdates),
    ("Скрыть Freely", IdleMenuAction::Shell(ShellAction::Hide)),
];

pub(super) fn status_item(
    mtm: MainThreadMarker,
    send: UnboundedSender<Message>,
    language: Option<MeetingLanguage>,
) -> StatusItem {
    let menu = match language {
        Some(MeetingLanguage::English) => DESKTOP_IDLE_MENU_EN,
        Some(MeetingLanguage::Russian) => DESKTOP_IDLE_MENU_RU,
        None => IDLE_MENU,
    };
    StatusItem::new(mtm, "Freely", menu, move |action| {
        let _ = send.send(match action {
            IdleMenuAction::Shell(action) => Message::Action(action),
            IdleMenuAction::Settings => {
                Message::OpenSettingsSection(crate::settings_window::SettingsSection::Interface)
            }
            IdleMenuAction::CheckUpdates => Message::CheckUpdates,
        });
    })
}

impl PanelRuntime {
    pub(super) fn refresh_menu(&mut self, language: MeetingLanguage, running: bool) {
        if self.desktop && !running {
            drop(self.status_item.take());
            self.status_item = Some(status_item(self.mtm, self.send.clone(), Some(language)));
        }
    }

    pub(super) fn check_updates(&mut self, cx: &mut AsyncApp, running: bool) -> anyhow::Result<()> {
        if !self.desktop || running || self.pending_update.is_some() {
            return Ok(());
        }
        self.update_revision = self.update_revision.wrapping_add(1);
        let revision = self.update_revision;
        self.pending_update = crate::worker::spawn(
            "freely-update-check",
            self.send.clone(),
            || async { updates::check().await.ok() },
            None,
            move |status| Message::UpdateChecked(revision, status),
        )
        .ok();
        self.window.update(cx, |view, _, cx| {
            view.update_notice = Some(if self.pending_update.is_some() {
                UpdateNotice::Checking
            } else {
                UpdateNotice::Failed
            });
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn update_checked(
        &mut self,
        cx: &mut AsyncApp,
        revision: u64,
        status: Option<UpdateStatus>,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || revision != self.update_revision || self.pending_update.take().is_none() {
            return Ok(());
        }
        self.window.update(cx, |view, _, cx| {
            view.update_notice = Some(status.map_or(UpdateNotice::Failed, UpdateNotice::Finished));
            cx.notify();
        })?;
        Ok(())
    }
}
