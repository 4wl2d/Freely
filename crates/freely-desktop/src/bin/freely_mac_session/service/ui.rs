//! Main-thread bridge for the status item, system prompts and presentation output.
//!
//! A request to hide is acknowledged only after AppKit, Keychain, native audio
//! prompts and presentation streams have all settled. The worker observes the
//! applied revision through a watch channel.

use super::fixture::FixturePresentation;
use super::native_capture::AudioAuthorization;
use super::presentation::{PresentationBridge, PresentationDriver};
use super::Input;
use freely_desktop::macos_status_item::StatusItem;
use freely_llm::{macos_keychain::KeychainInteraction, CredentialStoreError};
use freely_mac_host::local::DESKTOP_RELEASE;
use freely_mac_host::protocol::{
    SessionInitialization, SessionSnapshot, SessionStatus, ShellAction, ToggleShortcutState,
};
use freely_platform_mac::screen_capture::{
    request_screen_capture_access, screen_capture_authorized,
};
use freely_storage::InterfaceLanguage;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplication, NSEventMask};
use objc2_foundation::{MainThreadMarker, NSDate, NSDefaultRunLoopMode};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};

const TRAY_ITEMS: &[(&str, ShellAction)] = &[
    ("Show Freely", ShellAction::Show),
    ("End session", ShellAction::End),
];
const DESKTOP_TRAY_ITEMS: &[(&str, ShellAction)] = &[
    ("Show Freely", ShellAction::Show),
    ("Hide Freely", ShellAction::Hide),
    ("End meeting…", ShellAction::ConfirmEnd),
];

/// The meeting state shown on the menu's first, disabled line. The words
/// match the panel's status vocabulary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MeetingState {
    #[default]
    InProgress,
    Starting,
    WaitingForAudio,
    Listening,
    TranscriptionOnly,
    Paused,
    Recovering,
    Ending,
    AudioWithdrawn,
}

impl MeetingState {
    fn of(snapshot: &SessionSnapshot) -> Self {
        match snapshot.status {
            SessionStatus::Running | SessionStatus::Recovering | SessionStatus::Paused
                if snapshot.cloud_speech_revoked =>
            {
                Self::AudioWithdrawn
            }
            SessionStatus::Preparing => Self::Starting,
            SessionStatus::Running if !snapshot.capture_ready => Self::WaitingForAudio,
            SessionStatus::Running if snapshot.transcription_only => Self::TranscriptionOnly,
            SessionStatus::Running => Self::Listening,
            SessionStatus::Paused => Self::Paused,
            SessionStatus::Recovering => Self::Recovering,
            SessionStatus::Stopping => Self::Ending,
            _ => Self::InProgress,
        }
    }

    fn label(self, russian: bool) -> &'static str {
        match (self, russian) {
            (Self::InProgress, false) => "Meeting in progress",
            (Self::InProgress, true) => "Идёт встреча",
            (Self::Starting, false) => "Starting audio…",
            (Self::Starting, true) => "Подключаем звук…",
            (Self::WaitingForAudio, false) => "Waiting for audio",
            (Self::WaitingForAudio, true) => "Ждём звук",
            (Self::Listening, false) => "Listening",
            (Self::Listening, true) => "Слушаю",
            (Self::TranscriptionOnly, false) => "Transcription only",
            (Self::TranscriptionOnly, true) => "Только расшифровка",
            (Self::Paused, false) => "Paused",
            (Self::Paused, true) => "Пауза",
            (Self::Recovering, false) => "Reconnecting audio…",
            (Self::Recovering, true) => "Восстанавливаем звук…",
            (Self::Ending, false) => "Ending…",
            (Self::Ending, true) => "Завершаем…",
            (Self::AudioWithdrawn, false) => "Cloud audio stopped",
            (Self::AudioWithdrawn, true) => "Отправка звука остановлена",
        }
    }
}

/// Elapsed time as the panel shows it: mm:ss, then h:mm:ss after an hour.
fn elapsed(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct MeetingMenu {
    language: InterfaceLanguage,
    toggle: Option<ToggleShortcutState>,
    state: MeetingState,
    elapsed_seconds: u64,
}

impl MeetingMenu {
    fn state_line(self) -> String {
        let label = self
            .state
            .label(self.language == InterfaceLanguage::Russian);
        if self.elapsed_seconds == 0 {
            label.into()
        } else {
            format!("{label} · {}", elapsed(self.elapsed_seconds))
        }
    }

    fn update(self, item: &mut StatusItem) {
        let russian = self.language == InterfaceLanguage::Russian;
        let translated: [&str; DESKTOP_TRAY_ITEMS.len()] =
            ["Показать Freely", "Скрыть Freely", "Завершить встречу…"];
        item.set_state_line(Some(&self.state_line()));
        for (index, (english, _)) in DESKTOP_TRAY_ITEMS.iter().enumerate() {
            item.update_action(
                index,
                if russian { translated[index] } else { english },
                false,
            );
        }
        item.set_toggle(self.toggle, russian);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DisplayShare {
    pub(super) revision: u64,
    pub(super) active: bool,
}

pub(super) struct SessionUi {
    pub(super) audio_authorization: Arc<AudioAuthorization>,
    pub(super) keychain_interaction: Arc<KeychainInteraction>,
    requested: watch::Sender<Option<DisplayShare>>,
    applied: watch::Sender<Option<DisplayShare>>,
    capture_privacy: AtomicBool,
    menu: Mutex<MeetingMenu>,
    screen_permission: Mutex<Option<oneshot::Sender<bool>>>,
    pub(super) presentation: PresentationBridge,
}

impl SessionUi {
    pub(super) fn new() -> Self {
        Self {
            audio_authorization: Arc::default(),
            keychain_interaction: Arc::default(),
            requested: watch::Sender::new(None),
            applied: watch::Sender::new(None),
            capture_privacy: AtomicBool::new(false),
            menu: Mutex::default(),
            screen_permission: Mutex::default(),
            presentation: PresentationBridge::new(),
        }
    }

    pub(super) fn set_toggle(&self, status: ToggleShortcutState) {
        self.menu.lock().toggle = Some(status);
    }

    pub(super) fn set_capture_privacy(&self, enabled: bool) {
        self.capture_privacy.store(enabled, Ordering::Release);
    }

    pub(super) fn capture_privacy(&self) -> bool {
        self.capture_privacy.load(Ordering::Acquire)
    }

    pub(super) fn set_menu_language(&self, language: InterfaceLanguage) {
        self.menu.lock().language = language;
    }

    /// Mirrors the meeting state and elapsed time on the status menu.
    pub(super) fn set_meeting_state(&self, snapshot: &SessionSnapshot) {
        let mut menu = self.menu.lock();
        menu.state = MeetingState::of(snapshot);
        menu.elapsed_seconds = snapshot.elapsed_seconds;
    }

    pub(super) fn request(&self, revision: u64, active: bool) {
        self.audio_authorization.set_suppressed(active);
        self.requested
            .send_replace(Some(DisplayShare { revision, active }));
    }

    pub(super) fn hidden_for_display_share(&self) -> bool {
        self.requested.borrow().is_some_and(|mode| mode.active)
    }

    pub(super) fn presentation_revision(&self) -> Option<u64> {
        if !DESKTOP_RELEASE {
            return None;
        }
        self.visible_revision()
    }

    fn visible_revision(&self) -> Option<u64> {
        let requested = (*self.requested.borrow())?;
        (!requested.active && Some(requested) == *self.applied.borrow())
            .then_some(requested.revision)
    }

    pub(super) fn request_screen_permission(&self) -> oneshot::Receiver<bool> {
        let (reply, received) = oneshot::channel();
        *self.screen_permission.lock() = Some(reply);
        received
    }

    fn apply_screen_permission(&self, mtm: MainThreadMarker) {
        let reply = self.screen_permission.lock().take();
        if let Some(reply) = reply.filter(|reply| !reply.is_closed()) {
            let allowed = !self.hidden_for_display_share()
                && (screen_capture_authorized() || request_screen_capture_access(mtm));
            let _ = reply.send(allowed);
        }
    }

    fn apply(
        &self,
        mode: DisplayShare,
        mtm: MainThreadMarker,
        send: &mpsc::Sender<Input>,
        tray: &mut Option<StatusItem>,
        presentation_drained: bool,
    ) -> Result<(), CredentialStoreError> {
        if mode.active && tray.take().is_some() {
            // Let AppKit process the removal before acknowledging the transition.
            return Ok(());
        }
        if !self.keychain_interaction.set_suppressed(mode.active)? {
            return Ok(());
        }
        if mode.active {
            if !self.audio_authorization.is_idle() || !presentation_drained {
                return Ok(());
            }
        } else if tray.is_none() {
            let send = send.clone();
            let actions = if DESKTOP_RELEASE {
                DESKTOP_TRAY_ITEMS
            } else {
                TRAY_ITEMS
            };
            *tray = Some(StatusItem::new(
                mtm,
                "Freely",
                actions,
                true,
                move |action| {
                    let _ = send.try_send(Input::Tray(action));
                },
            ));
        }
        self.applied.send_replace(Some(mode));
        Ok(())
    }

    pub(super) fn applied_modes(&self) -> watch::Receiver<Option<DisplayShare>> {
        self.applied.subscribe()
    }

    pub(super) fn initialize(&self, start: &SessionInitialization) -> anyhow::Result<()> {
        // A headless meeting can start after the host has already reported
        // readiness. Block Keychain dialogs before the first credential lookup.
        if start.display_share_active {
            anyhow::ensure!(
                self.keychain_interaction.set_suppressed(true)?,
                "Freely could not apply the initial display-sharing Keychain mode"
            );
        }
        self.set_capture_privacy(start.capture_privacy);
        self.request(start.revision, start.display_share_active);
        Ok(())
    }

    pub(super) fn run(
        &self,
        mtm: MainThreadMarker,
        app: &NSApplication,
        send: &mpsc::Sender<Input>,
        did_finish_launching: oneshot::Sender<()>,
        is_finished: impl Fn() -> bool,
    ) {
        let mut tray: Option<StatusItem> = None;
        let mut displayed_menu = None;
        let mut capture_privacy = false;
        let mut output = PresentationDriver::new(mtm);
        let mut fixture_output = FixturePresentation::new();
        let mut failed = None;

        app.finishLaunching();
        // Workspace may report an initially inactive session during AppKit launch.
        // Let the service handle power events before it starts capture.
        let _ = did_finish_launching.send(());
        // An AVFoundation prompt belongs to the system until the completion callback runs.
        // Keep the service's UI lease until that dialog settles if teardown races
        // the share request or the host dies before it can send its saved lock.
        while !is_finished()
            || self.audio_authorization.wait_before_exit()
            || !output.is_drained()
            || fixture_output
                .as_ref()
                .is_some_and(|output| !output.is_drained())
        {
            // Status items need AppKit events even when the GPUI helper is gone.
            autoreleasepool(|_| {
                let finished = is_finished();
                // Only create the menu after reading the initial privacy choice.
                let initialized = self.requested.borrow().is_some();
                let enabled = self.capture_privacy();
                if enabled != capture_privacy {
                    freely_platform_mac::capture_privacy::set_enabled(mtm, enabled);
                    if let Some(item) = &tray {
                        item.set_capture_privacy(enabled);
                    }
                    capture_privacy = enabled;
                }
                output.tick(
                    mtm,
                    &self.presentation,
                    (!finished).then(|| self.presentation_revision()).flatten(),
                    self.menu.lock().language == InterfaceLanguage::Russian,
                );
                if let Some(fixture_output) = fixture_output.as_mut() {
                    fixture_output
                        .tick(mtm, (!finished).then(|| self.visible_revision()).flatten());
                }
                if finished {
                    drop(tray.take());
                } else if initialized {
                    let requested = *self.requested.borrow();
                    if let Some(mode) = requested.filter(|mode| {
                        Some(*mode) != *self.applied.borrow() && Some(*mode) != failed
                    }) {
                        let drained = output.is_drained()
                            && fixture_output
                                .as_ref()
                                .is_none_or(FixturePresentation::is_drained);
                        if let Err(error) = self.apply(mode, mtm, send, &mut tray, drained) {
                            eprintln!("Freely display sharing Keychain mode: {error}");
                            failed = Some(mode);
                        }
                    }
                    if let Some(item) = tray.as_mut().filter(|_| DESKTOP_RELEASE) {
                        let menu = *self.menu.lock();
                        if displayed_menu != Some(menu) {
                            menu.update(item);
                            displayed_menu = Some(menu);
                        }
                    } else {
                        displayed_menu = None;
                    }
                    self.apply_screen_permission(mtm);
                }
                let deadline = NSDate::dateWithTimeIntervalSinceNow(0.05);
                if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&deadline),
                    unsafe { NSDefaultRunLoopMode },
                    true,
                ) {
                    app.sendEvent(&event);
                }
            });
        }
        drop(tray);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meeting_menu_names_the_state_and_elapsed_time_in_both_languages() {
        let mut snapshot = SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            elapsed_seconds: 754,
            ..SessionSnapshot::default()
        };
        let mut menu = MeetingMenu::default();
        assert_eq!(menu.state_line(), "Meeting in progress");
        menu.state = MeetingState::of(&snapshot);
        menu.elapsed_seconds = snapshot.elapsed_seconds;
        assert_eq!(menu.state_line(), "Listening · 12:34");
        menu.language = InterfaceLanguage::Russian;
        assert_eq!(menu.state_line(), "Слушаю · 12:34");
        snapshot.status = SessionStatus::Paused;
        menu.state = MeetingState::of(&snapshot);
        menu.elapsed_seconds = 3661;
        assert_eq!(menu.state_line(), "Пауза · 1:01:01");
        snapshot.cloud_speech_revoked = true;
        assert_eq!(MeetingState::of(&snapshot), MeetingState::AudioWithdrawn);
        menu.state = MeetingState::of(&snapshot);
        assert_eq!(menu.state_line(), "Отправка звука остановлена · 1:01:01");
        menu.language = InterfaceLanguage::English;
        assert_eq!(menu.state_line(), "Cloud audio stopped · 1:01:01");
        snapshot.status = SessionStatus::Running;
        snapshot.cloud_speech_revoked = false;
        snapshot.capture_ready = false;
        assert_eq!(MeetingState::of(&snapshot), MeetingState::WaitingForAudio);
    }

    #[test]
    fn the_meeting_menu_keeps_its_commands() {
        assert_eq!(
            DESKTOP_TRAY_ITEMS
                .iter()
                .map(|(label, _)| *label)
                .collect::<Vec<_>>(),
            ["Show Freely", "Hide Freely", "End meeting…"]
        );
    }

    #[test]
    fn presentation_stays_hidden_until_the_exact_visibility_revision_is_applied() {
        let ui = SessionUi::new();
        ui.request(1, false);
        assert_eq!(ui.visible_revision(), None);
        ui.applied.send_replace(Some(DisplayShare {
            revision: 1,
            active: false,
        }));
        assert_eq!(ui.visible_revision(), Some(1));
        ui.request(2, true);
        assert!(ui.hidden_for_display_share());
        assert_eq!(ui.visible_revision(), None);
        ui.request(3, false);
        assert_eq!(ui.visible_revision(), None);
        ui.applied.send_replace(Some(DisplayShare {
            revision: 2,
            active: true,
        }));
        assert_eq!(ui.visible_revision(), None);
        ui.applied.send_replace(Some(DisplayShare {
            revision: 3,
            active: false,
        }));
        assert_eq!(ui.visible_revision(), Some(3));
    }
}
