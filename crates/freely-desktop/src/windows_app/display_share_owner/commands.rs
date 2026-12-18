//! Handle the resident host's control protocol. Unlock changes the persisted
//! mode while keeping windows hidden. A separate Show performs the reveal.

use crate::windows_app::display_share;
use crate::windows_app::display_share_control::{
    Command, ControlFailure, ControlRequest, HiddenIdleStatus, Reason, Reply, Status,
};
use crate::windows_app::{compact_position, text_scale, SetupWindow};
use anyhow::{bail, Result};
use freely_platform_win::screen_capture::{screen_captures_drained, set_screen_captures_blocked};
use freely_storage::{DisplayShareMode, DisplayShareStore};
use gpui::{AsyncApp, Context, WeakEntity};
use std::io::{self, Write};
use tokio::sync::mpsc;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

impl SetupWindow {
    fn apply_privacy_command(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Result<NativeStatus, ControlFailure> {
        let dialog_open = self.native_dialog_open();
        let owner = self
            .display_share
            .as_mut()
            .ok_or(ControlFailure::Unavailable)?;
        if matches!(command, Command::Unlock | Command::Show)
            && owner.privacy.retired.get().is_some()
        {
            return Err(ControlFailure::Busy);
        }
        let mut reveal = None;
        match command {
            Command::Status | Command::HiddenIdleStatus => {}
            Command::Unlock => {
                if owner.mode() == DisplayShareMode::Inactive {
                    return Err(ControlFailure::Rejected);
                }
                owner
                    .privacy
                    .state
                    .unlock()
                    .map_err(|_| ControlFailure::Unavailable)?;
                owner.clear_resident_hide_proof();
                cx.notify();
            }
            Command::Show => {
                let hwnd = owner.hwnd.ok_or(ControlFailure::Unavailable)?;
                if owner.mode() != DisplayShareMode::AwaitingShow {
                    return Err(ControlFailure::Rejected);
                }
                if let Some(guard) = &owner.guard {
                    guard.set_blocked(false);
                }
                reveal = Some(hwnd);
            }
        }
        Ok(NativeStatus {
            mode: owner.mode(),
            dialog_open,
            guard_installed: owner.has_guard(),
            tray_withdrawn: owner.tray_withdrawn(),
            reveal,
            hidden_idle: (command == Command::HiddenIdleStatus).then(|| owner.hidden_idle_status()),
        })
    }
}
fn unlock(owner: &mut DisplayShareStore) -> Result<(), ControlFailure> {
    if owner.mode() == DisplayShareMode::Inactive {
        return Err(ControlFailure::Rejected);
    }
    owner.unlock().map_err(|_| ControlFailure::Unavailable)?;
    Ok(())
}

pub(in crate::windows_app) fn without_owner(
    command: Command,
    owner: &mut DisplayShareStore,
) -> Reply {
    match command {
        Command::Unlock => unlock(owner)?,
        Command::Status => {}
        Command::Show => return Err(ControlFailure::Rejected),
        Command::HiddenIdleStatus => return Err(ControlFailure::Unavailable),
    }
    if owner.mode() == DisplayShareMode::Active {
        // A stored mode alone cannot certify readiness.
        return Err(ControlFailure::Unavailable);
    }
    Ok(status(owner.mode(), false, awaiting_show(owner.mode()), 0))
}

pub(in crate::windows_app) fn report_reply(reply: Reply) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &reply)?;
    output.write_all(b"\n")?;
    if let Err(failure) = reply {
        bail!("Display sharing command failed ({failure:?})");
    }
    Ok(())
}

pub(in crate::windows_app) fn listen(
    requests: Option<mpsc::Receiver<ControlRequest>>,
    cx: &Context<SetupWindow>,
) {
    if let Some(mut requests) = requests {
        cx.spawn(async move |view, cx| {
            while let Some(request) = requests.recv().await {
                if request.pending() {
                    let result = complete_command(&view, cx, request.command);
                    let _ = request.reply.send(result);
                }
            }
        })
        .detach();
    }
}

fn complete_command(view: &WeakEntity<SetupWindow>, cx: &mut AsyncApp, command: Command) -> Reply {
    let mut native = view
        .update(cx, |view, cx| view.apply_privacy_command(command, cx))
        .map_err(|_| ControlFailure::Unavailable)??;
    let mut shown = None;
    if let Some(hwnd) = native.reveal {
        crate::windows_app::capture_privacy::before_show(hwnd);
        let result = show_panel(hwnd).and_then(|()| {
            view.update(cx, |view, cx| {
                let owner = view
                    .display_share
                    .as_mut()
                    .ok_or(ControlFailure::Unavailable)?;
                if !owner
                    .privacy
                    .state
                    .show()
                    .map_err(|_| ControlFailure::Unavailable)?
                {
                    return Err(ControlFailure::Rejected);
                }
                set_screen_captures_blocked(false);
                owner.notice = None;
                owner.clear_resident_hide_proof();
                owner.enable_tray();
                cx.notify();
                Ok(view.window.downcast::<SetupWindow>())
            })
            .map_err(|_| ControlFailure::Unavailable)?
        });
        match result {
            Ok(primary) => shown = primary.map(|window| (window, hwnd)),
            Err(error) => {
                let _ = view.update(cx, |view, _| {
                    if let Some(guard) = view
                        .display_share
                        .as_ref()
                        .and_then(|owner| owner.guard.as_ref())
                    {
                        guard.set_blocked(true);
                    }
                });
                let _ = display_share::hide_owned_windows();
                return Err(error);
            }
        }
        native.mode = DisplayShareMode::Inactive;
    } else if command == Command::Unlock {
        display_share::hide_owned_windows().map_err(|_| ControlFailure::Unavailable)?;
    }
    let mut status = native.verify()?;
    if let Some((primary, hwnd)) = shown {
        text_scale::resize_after_show(primary, hwnd, cx);
    }
    status.hidden_idle = native.hidden_idle;
    Ok(status)
}

struct NativeStatus {
    mode: DisplayShareMode,
    dialog_open: bool,
    guard_installed: bool,
    tray_withdrawn: bool,
    reveal: Option<HWND>,
    hidden_idle: Option<HiddenIdleStatus>,
}

impl NativeStatus {
    fn verify(&self) -> Reply {
        if self.mode == DisplayShareMode::Active && (!self.guard_installed || !self.tray_withdrawn)
        {
            return Err(ControlFailure::Unavailable);
        }
        let reason = if self.mode == DisplayShareMode::Active {
            if self.dialog_open {
                Some(Reason::DialogOpen)
            } else if !screen_captures_drained() {
                Some(Reason::PresentationDraining)
            } else {
                match display_share::verify_hidden() {
                    Ok(()) => return Ok(status(self.mode, true, None, 0)),
                    Err(display_share::DisplayShareError::WindowsStillVisible { count }) => {
                        return Ok(status(self.mode, false, Some(Reason::WindowVisible), count));
                    }
                    Err(_) => return Err(ControlFailure::Unavailable),
                }
            }
        } else {
            awaiting_show(self.mode)
        };
        let count =
            display_share::visible_owned_window_count().map_err(|_| ControlFailure::Unavailable)?;
        Ok(status(self.mode, false, reason, count))
    }
}

fn awaiting_show(mode: DisplayShareMode) -> Option<Reason> {
    (mode == DisplayShareMode::AwaitingShow).then_some(Reason::AwaitingShow)
}

fn status(mode: DisplayShareMode, ready: bool, reason: Option<Reason>, count: usize) -> Status {
    Status {
        mode,
        active: mode == DisplayShareMode::Active,
        ready,
        reason,
        visible_windows: u32::try_from(count).unwrap_or(u32::MAX),
        hidden_idle: None,
    }
}

fn show_panel(hwnd: HWND) -> Result<(), ControlFailure> {
    // Called on GPUI's foreground outside the App borrow.
    // A hidden panel may still be at its former monitor's coordinates.
    compact_position::place_in_work_area(hwnd, None, true).ok_or(ControlFailure::Unavailable)?;
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return Err(ControlFailure::Unavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unattended_profile_cannot_certify_a_hidden_window_or_reveal_one() {
        let directory = tempfile::tempdir().unwrap();
        let mut owner = DisplayShareStore::open(directory.path()).unwrap();
        assert_eq!(
            without_owner(Command::Unlock, &mut owner),
            Err(ControlFailure::Rejected)
        );
        assert!(owner.begin().unwrap());
        for command in [Command::Status, Command::HiddenIdleStatus] {
            assert_eq!(
                without_owner(command, &mut owner),
                Err(ControlFailure::Unavailable)
            );
        }
        let unlocked = without_owner(Command::Unlock, &mut owner).unwrap();
        assert_eq!(unlocked.mode, DisplayShareMode::AwaitingShow);
        assert_eq!(unlocked.reason, Some(Reason::AwaitingShow));
        assert!(!unlocked.ready);
        assert_eq!(
            without_owner(Command::Show, &mut owner),
            Err(ControlFailure::Rejected)
        );
        assert_eq!(owner.mode(), DisplayShareMode::AwaitingShow);
    }

    #[test]
    fn readiness_requires_both_a_live_reveal_guard_and_a_withdrawn_tray() {
        for (guard_installed, tray_withdrawn) in [(false, false), (false, true), (true, false)] {
            let native = NativeStatus {
                mode: DisplayShareMode::Active,
                dialog_open: false,
                guard_installed,
                tray_withdrawn,
                reveal: None,
                hidden_idle: None,
            };
            assert_eq!(native.verify(), Err(ControlFailure::Unavailable));
        }
    }
}
