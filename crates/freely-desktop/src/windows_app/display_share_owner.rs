//! Display privacy for the authenticated panel. The resident process holds the profile
//! lease and recovery hotkeys, and forwards commands to the foreground GPUI thread.

mod commands;

pub(super) use commands::{listen, report_reply, without_owner};

use super::display_share::{self, RecoveryAction, RecoveryHotkeys, RevealGuard};
use super::display_share_control::HiddenIdleStatus;
use super::resident_panel::Retirement;
use super::tray::{self, Tray};
use super::SetupWindow;
use freely_platform_win::screen_capture::{screen_captures_drained, set_screen_captures_blocked};
use freely_storage::{DisplayShareMode, DisplayShareState};
use gpui::{AsyncApp, Context, WeakEntity, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

pub(super) struct PanelPrivacy {
    pub(super) state: DisplayShareState,
    pub(super) shortcuts_available: bool,
    pub(super) retired: Rc<Cell<Option<Retirement>>>,
    pub(super) owner_connected: Arc<AtomicBool>,
}

impl PanelPrivacy {
    fn has_owner_control(&self) -> bool {
        self.owner_connected.load(Ordering::Acquire)
    }
}

pub(super) struct DisplayShareOwner {
    privacy: PanelPrivacy,
    guard: Option<RevealGuard>,
    hwnd: Option<HWND>,
    capture_end_tick: Option<u64>,
    hidden_capture_end_tick: Option<u64>,
    hidden_verified_at_ns: Option<u64>,
    hide_generation: u64,
    confirmation_generation: u64,
    tray_withdrawal: Option<u64>,
    pub(super) confirming: bool,
    /// Hiding also ends automatic screen context, which is on now.
    pub(super) ends_automatic_screen: bool,
    pub(super) notice: Option<PrivacyNotice>,
}

#[derive(Clone, Copy)]
pub(super) enum PrivacyNotice {
    NativeDialogOpen,
    NativeUnavailable,
    StorageUnavailable,
}

impl DisplayShareOwner {
    pub(super) fn attach(
        window: &Window,
        privacy: PanelPrivacy,
        position_events: mpsc::Sender<super::compact_position::Event>,
    ) -> Self {
        let hwnd = hwnd(window);
        // Only release the reveal guard after the resident process grants visibility.
        let guard =
            hwnd.and_then(|hwnd| RevealGuard::attach(hwnd, true, Some(position_events)).ok());
        let notice = guard.is_none().then_some(PrivacyNotice::NativeUnavailable);
        Self {
            privacy,
            guard,
            hwnd,
            capture_end_tick: None,
            hidden_capture_end_tick: None,
            hidden_verified_at_ns: None,
            hide_generation: 0,
            confirmation_generation: 0,
            tray_withdrawal: None,
            confirming: false,
            ends_automatic_screen: false,
            notice,
        }
    }

    fn mode(&self) -> DisplayShareMode {
        self.privacy.state.mode()
    }

    fn awaits_hidden_idle_ack(&self, generation: u64) -> bool {
        self.mode() == DisplayShareMode::Active
            && self.hide_generation == generation
            && self.has_guard()
            && self.hidden_verified_at_ns.is_none()
            && self.tray_withdrawn()
    }

    pub(super) fn shortcuts_available(&self) -> bool {
        self.privacy.shortcuts_available
    }

    pub(super) fn enable_bootstrap_visibility(&self) {
        if self.mode() == DisplayShareMode::Inactive {
            if let Some(guard) = &self.guard {
                guard.set_blocked(false);
            }
            self.enable_tray();
        }
    }

    pub(super) fn attach_tray(&self) -> Option<mpsc::Receiver<tray::Event>> {
        self.guard.as_ref()?.attach_tray()
    }

    fn tray(&self) -> Option<Rc<Tray>> {
        self.guard.as_ref()?.tray()
    }

    fn tray_withdrawn(&self) -> bool {
        self.tray().is_none_or(|tray| tray.withdrawn())
    }

    fn enable_tray(&self) {
        if self.mode() == DisplayShareMode::Inactive
            && self.tray_withdrawal.is_none()
            && self.privacy.has_owner_control()
        {
            if let Some(tray) = self.tray() {
                tray.enable();
            }
        }
    }

    pub(super) fn has_guard(&self) -> bool {
        self.guard.as_ref().is_some_and(RevealGuard::is_installed)
    }

    pub(super) fn set_position_locked(&self, locked: bool) {
        if let Some(guard) = &self.guard {
            guard.set_position_locked(locked);
        }
    }

    pub(super) fn confirmation_generation(&self) -> Option<u64> {
        self.confirming.then_some(self.confirmation_generation)
    }

    pub(super) fn note_meeting_started(&mut self) {
        self.capture_end_tick = None;
        self.clear_resident_hide_proof();
    }

    pub(super) fn note_meeting_ended(&mut self) {
        if self.mode() == DisplayShareMode::Inactive {
            self.capture_end_tick = Some(unsafe { GetTickCount64() });
        }
    }

    fn hidden_idle_status(&self) -> HiddenIdleStatus {
        HiddenIdleStatus {
            owner_pid: std::process::id(),
            capture_end_tick: self.hidden_capture_end_tick,
            hide_generation: self.hide_generation,
            verified_at_ns: self.hidden_verified_at_ns,
        }
    }

    fn clear_resident_hide_proof(&mut self) {
        self.hidden_capture_end_tick = None;
        self.hidden_verified_at_ns = None;
    }
}

impl SetupWindow {
    pub(super) fn tray(&self) -> Option<Rc<Tray>> {
        self.display_share.as_ref()?.tray()
    }

    pub(super) fn display_ui_hidden(&self) -> bool {
        self.display_share
            .as_ref()
            .is_some_and(|owner| owner.mode().is_hidden())
    }

    pub(super) fn primary_privacy_control_visible(&self) -> bool {
        !self.display_ui_hidden()
            && self.settings_window.is_none()
            && self
                .display_share
                .as_ref()
                .is_some_and(|owner| !owner.confirming)
            && self.answer_setup.is_none()
            && self.chatgpt_settings.is_none()
            && self.grok_build_settings.is_none()
            && self.speech_setup.is_none()
            && self.speech_consent.is_none()
            && self.hint_shortcut_editor.is_none()
            && self.pending_plan_start.is_none()
            && self.desktop.as_ref().is_some_and(|desktop| {
                !desktop.stopping
                    && desktop
                        .meeting
                        .as_ref()
                        .is_none_or(|live| !live.is_compact() && !live.confirm_end)
            })
    }

    pub(super) fn confirm_display_privacy(&mut self, cx: &mut Context<Self>) {
        let dialog_open = self.native_dialog_open();
        let automatic_screen = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.screen_control.automatic());
        if let Some(owner) = self
            .display_share
            .as_mut()
            .filter(|owner| !owner.mode().is_hidden() && owner.tray_withdrawal.is_none())
        {
            if dialog_open {
                owner.notice = Some(PrivacyNotice::NativeDialogOpen);
            } else if !owner.privacy.has_owner_control() {
                owner.notice = Some(PrivacyNotice::NativeUnavailable);
            } else if owner.has_guard() {
                owner.notice = None;
                owner.confirmation_generation = owner.confirmation_generation.wrapping_add(1);
                owner.confirming = true;
                owner.ends_automatic_screen = automatic_screen;
            }
            cx.notify();
        }
    }

    pub(super) fn cancel_display_privacy(&mut self, cx: &mut Context<Self>) {
        if let Some(owner) = self.display_share.as_mut() {
            owner.confirming = false;
            owner.tray_withdrawal = None;
            owner.enable_tray();
            cx.notify();
        }
    }

    pub(super) fn begin_display_privacy(&mut self, cx: &mut Context<Self>) {
        let dialog_open = self.native_dialog_open();
        let meeting_stopped = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.meeting.is_none() && !desktop.stopping);
        let Some(owner) = self
            .display_share
            .as_mut()
            .filter(|owner| owner.confirming && owner.tray_withdrawal.is_none())
        else {
            return;
        };
        if dialog_open {
            owner.notice = Some(PrivacyNotice::NativeDialogOpen);
            cx.notify();
            return;
        }
        if !owner.privacy.has_owner_control() {
            owner.notice = Some(PrivacyNotice::NativeUnavailable);
            cx.notify();
            return;
        }
        let Some(guard) = owner.guard.as_ref().filter(|guard| guard.is_installed()) else {
            owner.notice = Some(PrivacyNotice::NativeUnavailable);
            cx.notify();
            return;
        };
        if let Some(tray) = guard.tray() {
            tray.block();
            if !tray.withdrawn() {
                let confirmation = owner.confirmation_generation;
                owner.tray_withdrawal = Some(confirmation);
                withdraw_tray(tray, confirmation, cx);
                return;
            }
        }
        match owner.privacy.state.begin() {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => {
                owner.notice = Some(PrivacyNotice::StorageUnavailable);
                owner.enable_tray();
                cx.notify();
                return;
            }
        }
        set_screen_captures_blocked(true);
        guard.set_blocked(true);
        let end_tick = owner.capture_end_tick.take();
        owner.hidden_capture_end_tick = if meeting_stopped { end_tick } else { None };
        owner.hidden_verified_at_ns = None;
        owner.hide_generation += 1;
        let hide_generation = owner.hide_generation;
        owner.notice = None;
        owner.confirming = false;
        self.hide_for_privacy(hide_generation, meeting_stopped, cx);
    }

    fn hide_for_privacy(
        &mut self,
        hide_generation: u64,
        meeting_stopped: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(accessibility) = &self.accessibility {
            accessibility.retire();
        }
        self.retire_settings(cx);
        self.cancel_pending_plan_start(cx);
        self.speech_consent = None;
        self.meeting_context_draft = None;
        self.discard_chatgpt_settings(cx);
        self.close_grok_build_settings(cx);
        self.close_context_settings(cx);
        self.close_speech_setup(cx);
        self.close_hint_shortcuts(cx);
        self.close_answers(cx);
        let preview = self.desktop.as_mut().and_then(|desktop| {
            let live = desktop.meeting.as_mut()?;
            live.presentation.retire_for_display_share(cx);
            live.meeting.revoke_screen(&desktop.runtime);
            live.screen_control.retire_for_display_share()
        });
        let window = self.window;
        // Native visibility changes can synchronously send window messages.
        // Run them on the foreground after releasing GPUI's current App borrow.
        cx.spawn(async move |view, cx| {
            if let Some(preview) = preview {
                let _ = window.update(cx, |_, window, _| window.drop_image(preview));
            }
            if !view
                .update(cx, |view, _| {
                    view.display_share.as_ref().is_some_and(|owner| {
                        owner.mode().is_hidden() && owner.hide_generation == hide_generation
                    })
                })
                .unwrap_or(false)
            {
                return;
            }
            if display_share::hide_owned_windows().is_err() {
                let _ = view.update(cx, |view, cx| {
                    if let Some(owner) = view.display_share.as_mut() {
                        owner.notice = Some(PrivacyNotice::NativeUnavailable);
                    }
                    cx.notify();
                });
            } else if meeting_stopped {
                confirm_hidden_idle(&view, cx, hide_generation).await;
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn native_dialog_open(&self) -> bool {
        self.diagnostic_export.busy()
            || self
                .context_settings
                .as_ref()
                .is_some_and(|settings| settings.importing())
            || self.tray().is_some_and(|tray| tray.menu_open())
            || self
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.meeting.as_ref())
                .is_some_and(|live| live.saving || live.screen_control.picking())
    }
}

fn withdraw_tray(tray: Rc<Tray>, confirmation: u64, cx: &Context<SetupWindow>) {
    // Shell calls and menu cancellation may dispatch native messages.
    // Finish them before persisting Active, outside the GPUI borrow.
    cx.spawn(async move |view, cx| {
        let current = |view: &SetupWindow| {
            view.display_share.as_ref().is_some_and(|owner| {
                owner.mode() == DisplayShareMode::Inactive
                    && owner.confirmation_generation() == Some(confirmation)
                    && owner.tray_withdrawal == Some(confirmation)
                    && owner.has_guard()
                    && owner.tray().is_some_and(|live| Rc::ptr_eq(&live, &tray))
            })
        };
        if !view.update(cx, |view, _| current(view)).unwrap_or(false) {
            return;
        }
        let withdrawn = tray.withdraw();
        let _ = view.update(cx, |view, cx| {
            if !current(view) {
                return;
            }
            let Some(owner) = &mut view.display_share else {
                return;
            };
            owner.tray_withdrawal = None;
            if withdrawn {
                view.begin_display_privacy(cx);
            } else {
                owner.notice = Some(PrivacyNotice::NativeUnavailable);
                // This attempt ended without persisting Active. If Explorer
                // restarted during the attempt, it can now accept the icon
                // again so a later confirmation can delete it normally.
                if owner.hwnd.is_some_and(|hwnd| unsafe {
                    IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
                }) {
                    owner.enable_tray();
                }
                cx.notify();
            }
        });
    })
    .detach();
}

async fn confirm_hidden_idle(view: &WeakEntity<SetupWindow>, cx: &mut AsyncApp, generation: u64) {
    // Start checking at native Hide, without waiting for an observer request. The
    // capture gate is already blocked. Some owned windows hide asynchronously.
    let deadline = Instant::now() + Duration::from_secs(5);
    while view
        .update(cx, |view, _| {
            view.display_share
                .as_ref()
                .is_some_and(|owner| owner.awaits_hidden_idle_ack(generation))
        })
        .unwrap_or(false)
    {
        if screen_captures_drained() {
            match display_share::verify_hidden() {
                Ok(()) => {
                    let verified_at_ns = freely_desktop::clock::now_ns();
                    let _ = view.update(cx, |view, _| {
                        if let Some(owner) = view
                            .display_share
                            .as_mut()
                            .filter(|owner| owner.awaits_hidden_idle_ack(generation))
                        {
                            owner.hidden_verified_at_ns = verified_at_ns;
                        }
                    });
                    retire_hidden_resident(view, cx, generation).await;
                    return;
                }
                Err(display_share::DisplayShareError::WindowsStillVisible { .. }) => {}
                Err(_) => return,
            }
        }
        if Instant::now() >= deadline {
            return;
        }
        cx.background_executor()
            .timer(Duration::from_millis(15))
            .await;
    }
}

async fn retire_hidden_resident(
    view: &WeakEntity<SetupWindow>,
    cx: &mut AsyncApp,
    generation: u64,
) {
    loop {
        let pending = view.update(cx, |view, _| {
            let owner = view.display_share.as_ref()?;
            let retired = &owner.privacy.retired;
            if owner.mode() != DisplayShareMode::Active
                || !owner.has_guard()
                || owner.hide_generation != generation
                || owner.hidden_verified_at_ns.is_none()
                || !owner.tray_withdrawn()
            {
                return None;
            }
            let desktop = view.desktop.as_ref()?;
            if desktop.meeting.is_some() || desktop.stopping || view.native_dialog_open() {
                return None;
            }
            if desktop.local_model.cancel.is_some() || !desktop.pending_settings.is_idle() {
                return Some(None);
            }
            let receipt = Retirement {
                proof: owner.hidden_idle_status(),
                capture_privacy: view.privacy_status().enabled,
            };
            Some(Some((Rc::clone(retired), receipt)))
        });
        match pending.ok().flatten() {
            Some(Some((retired, proof))) => {
                if screen_captures_drained() && display_share::verify_hidden().is_ok() {
                    retired.set(Some(proof));
                    let _ = cx.update(|cx| cx.quit());
                }
                return;
            }
            Some(None) => {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await
            }
            None => return,
        }
    }
}

pub(super) fn recovery_hotkeys() -> (
    Option<RecoveryHotkeys>,
    Option<mpsc::Receiver<RecoveryAction>>,
) {
    match RecoveryHotkeys::register() {
        Ok((hotkeys, keys)) => (Some(hotkeys), Some(keys)),
        Err(_) => (None, None),
    }
}

fn hwnd(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    }
}
