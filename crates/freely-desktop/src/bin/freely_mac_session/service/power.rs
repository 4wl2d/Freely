//! Native interruption observers and the explicit-resume policy.

use block2::RcBlock;
use freely_mac_host::protocol::SessionCommand;
use objc2::{
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSString,
};
use std::ptr::NonNull;
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Clone)]
pub(super) enum PowerEvent {
    Sleep(SyncSender<()>),
    Wake,
    DisplaySleep,
    DisplayWake,
    SessionInactive,
    SessionActive,
    ScreenLocked,
    ScreenUnlocked,
}

impl PowerEvent {
    fn interrupts_capture(&self) -> bool {
        !matches!(
            self,
            Self::DisplayWake | Self::SessionActive | Self::ScreenUnlocked
        )
    }
}

pub(super) async fn next_interruption(
    events: &mut UnboundedReceiver<PowerEvent>,
) -> Option<PowerEvent> {
    loop {
        let event = events.recv().await?;
        if event.interrupts_capture() {
            return Some(event);
        }
    }
}

pub(super) fn pending_interruption(
    events: &mut UnboundedReceiver<PowerEvent>,
) -> Option<PowerEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).find(PowerEvent::interrupts_capture)
}

pub(super) struct PowerWatch {
    center: Retained<NSNotificationCenter>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    lock_center: Retained<NSNotificationCenter>,
    lock_observers: [Retained<ProtocolObject<dyn NSObjectProtocol>>; 2],
}

impl PowerWatch {
    pub(super) fn start(send: UnboundedSender<PowerEvent>) -> Self {
        Self::observe(
            send,
            NSWorkspace::sharedWorkspace().notificationCenter(),
            NSDistributedNotificationCenter::defaultCenter().into_super(),
        )
    }

    fn observe(
        send: UnboundedSender<PowerEvent>,
        center: Retained<NSNotificationCenter>,
        lock_center: Retained<NSNotificationCenter>,
    ) -> Self {
        let sleep_sender = send.clone();
        let sleep = RcBlock::new(move |_: NonNull<NSNotification>| {
            let (acknowledge, stopped) = mpsc::sync_channel(1);
            if sleep_sender.send(PowerEvent::Sleep(acknowledge)).is_ok() {
                // Let the session close its input before suspension when native
                // teardown is ready. The OS must remain free to sleep if it isn't.
                let _ = stopped.recv_timeout(Duration::from_millis(500));
            }
        });
        let observers = unsafe {
            let mut observers = vec![center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceWillSleepNotification),
                None,
                None,
                &sleep,
            )];
            for (notification, event) in [
                (NSWorkspaceDidWakeNotification, PowerEvent::Wake),
                (
                    NSWorkspaceScreensDidSleepNotification,
                    PowerEvent::DisplaySleep,
                ),
                (
                    NSWorkspaceScreensDidWakeNotification,
                    PowerEvent::DisplayWake,
                ),
                (
                    NSWorkspaceSessionDidResignActiveNotification,
                    PowerEvent::SessionInactive,
                ),
                (
                    NSWorkspaceSessionDidBecomeActiveNotification,
                    PowerEvent::SessionActive,
                ),
            ] {
                let sender = send.clone();
                let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                    let _ = sender.send(event.clone());
                });
                observers.push(center.addObserverForName_object_queue_usingBlock(
                    Some(notification),
                    None,
                    None,
                    &block,
                ));
            }
            observers
        };
        // A screen lock can leave the displays and login session active. These
        // distributed notifications are advisory and may come from other apps.
        // Never read their payload or resume capture on an unlock notification.
        let lock_observers = [
            ("com.apple.screenIsLocked", PowerEvent::ScreenLocked),
            ("com.apple.screenIsUnlocked", PowerEvent::ScreenUnlocked),
        ]
        .map(|(name, event)| {
            let sender = send.clone();
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                let _ = sender.send(event.clone());
            });
            unsafe {
                lock_center.addObserverForName_object_queue_usingBlock(
                    Some(&NSString::from_str(name)),
                    None,
                    None,
                    &block,
                )
            }
        });
        Self {
            center,
            observers,
            lock_center,
            lock_observers,
        }
    }
}

impl Drop for PowerWatch {
    fn drop(&mut self) {
        for observer in &self.observers {
            unsafe { self.center.removeObserver(observer.as_ref()) };
        }
        for observer in &self.lock_observers {
            unsafe { self.lock_center.removeObserver(observer.as_ref()) };
        }
    }
}

#[derive(Default)]
pub(super) struct PowerPause {
    revision: u64,
    system_sleeping: bool,
    display_sleeping: bool,
    session_inactive: bool,
    screen_locked: bool,
    interrupted: bool,
}

impl PowerPause {
    pub(super) fn apply(&mut self, event: &PowerEvent) -> bool {
        match event {
            PowerEvent::Sleep(_) => self.system_sleeping = true,
            PowerEvent::Wake => self.system_sleeping = false,
            PowerEvent::DisplaySleep => self.display_sleeping = true,
            PowerEvent::DisplayWake => self.display_sleeping = false,
            PowerEvent::SessionInactive => self.session_inactive = true,
            PowerEvent::SessionActive => self.session_inactive = false,
            PowerEvent::ScreenLocked => self.screen_locked = true,
            PowerEvent::ScreenUnlocked => self.screen_locked = false,
        }
        if !event.interrupts_capture() {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        self.interrupted = true;
        true
    }

    pub(super) fn interrupted(&self) -> bool {
        self.interrupted
    }

    pub(super) fn can_resume(&self, pause_settled: bool) -> bool {
        self.interrupted
            && !self.system_sleeping
            && !self.display_sleeping
            && !self.session_inactive
            && !self.screen_locked
            && pause_settled
    }

    // Keep the new revision private until the interrupt has cleared and
    // capture has actually stopped. A hotkey waiting in either IPC queue
    // must not turn a pre-lock pause into a post-unlock resume.
    pub(super) fn visible_revision(&self, previous: u64, pause_settled: bool) -> u64 {
        if self.interrupted && !self.can_resume(pause_settled) {
            previous
        } else {
            self.revision
        }
    }

    pub(super) fn stale_toggle(&self, command: &SessionCommand) -> bool {
        match command {
            SessionCommand::TogglePause { power_revision }
            | SessionCommand::TogglePauseIf { power_revision, .. }
            | SessionCommand::ToggleMicrophone { power_revision }
            | SessionCommand::ToggleSystemAudio { power_revision }
            | SessionCommand::ToggleSourceIf { power_revision, .. } => {
                *power_revision != self.revision
            }
            _ => false,
        }
    }

    pub(super) fn resumed(&mut self) {
        self.interrupted = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_toggles_cannot_restart_capture_across_interruptions() {
        use freely_mac_host::protocol::MeetingAudioSource;
        let mut pause = PowerPause::default();
        let mut observed = 0;
        for (interrupt, restore) in [
            (PowerEvent::Sleep(mpsc::sync_channel(1).0), PowerEvent::Wake),
            (PowerEvent::ScreenLocked, PowerEvent::ScreenUnlocked),
            (PowerEvent::DisplaySleep, PowerEvent::DisplayWake),
            (PowerEvent::SessionInactive, PowerEvent::SessionActive),
        ] {
            let power_revision = observed;
            let queued = [
                SessionCommand::TogglePause { power_revision },
                SessionCommand::TogglePauseIf {
                    power_revision,
                    was_paused: true,
                },
                SessionCommand::ToggleMicrophone { power_revision },
                SessionCommand::ToggleSystemAudio { power_revision },
                SessionCommand::ToggleSourceIf {
                    power_revision,
                    source: MeetingAudioSource::Microphone,
                    was_paused: true,
                },
            ];
            assert!(queued.iter().all(|command| !pause.stale_toggle(command)));
            assert!(pause.apply(&interrupt));
            assert_eq!(pause.visible_revision(observed, true), observed);
            pause.apply(&restore);
            assert_eq!(pause.visible_revision(observed, false), observed);
            assert!(pause.can_resume(true));
            assert!(queued.iter().all(|command| pause.stale_toggle(command)));
            assert!(!pause.stale_toggle(&SessionCommand::End));
            assert!(!pause.stale_toggle(&SessionCommand::RevokeCloudSpeech));
            observed = pause.visible_revision(observed, true);
            assert!(!pause.stale_toggle(&SessionCommand::TogglePauseIf {
                power_revision: observed,
                was_paused: true,
            }));
            pause.resumed();
            assert!(queued.iter().all(|command| pause.stale_toggle(command)));
        }
    }

    #[test]
    fn wake_requires_explicit_resume() {
        let mut pause = PowerPause::default();
        let (acknowledge, _) = mpsc::sync_channel(1);
        assert!(pause.apply(&PowerEvent::Sleep(acknowledge)));
        assert!(!pause.can_resume(true));

        assert!(pause.apply(&PowerEvent::Wake));
        assert!(pause.interrupted());
        assert!(!pause.can_resume(false));
        assert!(pause.can_resume(true));
        pause.resumed();
        assert!(!pause.interrupted());
    }

    #[test]
    fn a_wake_without_a_sleep_event_still_requires_explicit_resume() {
        let mut pause = PowerPause::default();
        assert!(pause.apply(&PowerEvent::Wake));
        assert!(pause.interrupted());
        assert!(pause.can_resume(true));
    }

    #[test]
    fn each_restoration_releases_only_its_own_capture_blocker() {
        for restorations in [
            [
                PowerEvent::Wake,
                PowerEvent::SessionActive,
                PowerEvent::DisplayWake,
                PowerEvent::ScreenUnlocked,
            ],
            [
                PowerEvent::DisplayWake,
                PowerEvent::ScreenUnlocked,
                PowerEvent::Wake,
                PowerEvent::SessionActive,
            ],
            [
                PowerEvent::ScreenUnlocked,
                PowerEvent::SessionActive,
                PowerEvent::DisplayWake,
                PowerEvent::Wake,
            ],
            [
                PowerEvent::SessionActive,
                PowerEvent::Wake,
                PowerEvent::ScreenUnlocked,
                PowerEvent::DisplayWake,
            ],
        ] {
            let mut pause = PowerPause::default();
            let (acknowledge, _) = mpsc::sync_channel(1);
            assert!(pause.apply(&PowerEvent::ScreenLocked));
            assert!(pause.apply(&PowerEvent::DisplaySleep));
            assert!(pause.apply(&PowerEvent::SessionInactive));
            assert!(pause.apply(&PowerEvent::Sleep(acknowledge)));

            for (index, event) in restorations.iter().enumerate() {
                pause.apply(event);
                assert_eq!(pause.can_resume(true), index == restorations.len() - 1);
                assert!(!pause.can_resume(false));
            }
            assert!(pause.interrupted());
            pause.resumed();
            assert!(!pause.interrupted());
        }
    }

    #[test]
    fn display_wake_and_session_activation_alone_do_not_pause_capture() {
        let mut pause = PowerPause::default();
        assert!(!pause.apply(&PowerEvent::DisplayWake));
        assert!(!pause.apply(&PowerEvent::SessionActive));
        assert!(!pause.apply(&PowerEvent::ScreenUnlocked));
        assert!(!pause.interrupted());
        assert!(!pause.can_resume(true));
    }

    #[test]
    fn lock_alone_blocks_resume_and_the_observers_retire_with_the_meeting() {
        // Private, in-process notification centers exercise the native blocks
        // without broadcasting a lock event to other apps or locking the screen.
        let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
        let locks = NSNotificationCenter::new();
        let watch = PowerWatch::observe(send.clone(), NSNotificationCenter::new(), locks.clone());
        let post = |name| unsafe {
            locks.postNotificationName_object(&NSString::from_str(name), None);
        };
        let mut pause = PowerPause::default();
        post("com.apple.screenIsLocked");
        assert!(pause.apply(&events.try_recv().unwrap()));
        assert!(!pause.can_resume(true));
        post("com.apple.screenIsUnlocked");
        assert!(!pause.apply(&events.try_recv().unwrap()));
        assert!(pause.interrupted());
        assert!(pause.can_resume(true));
        drop(watch);
        post("com.apple.screenIsLocked");
        post("com.apple.screenIsUnlocked");
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn startup_restorations_do_not_mask_an_interruption() {
        let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
        assert!(send.send(PowerEvent::DisplayWake).is_ok());
        assert!(send.send(PowerEvent::SessionActive).is_ok());
        assert!(pending_interruption(&mut events).is_none());
        assert!(send.send(PowerEvent::SessionActive).is_ok());
        assert!(send.send(PowerEvent::SessionInactive).is_ok());
        assert!(matches!(
            pending_interruption(&mut events),
            Some(PowerEvent::SessionInactive)
        ));
        assert!(send.send(PowerEvent::DisplayWake).is_ok());
        assert!(send.send(PowerEvent::Wake).is_ok());
        drop(send);
        assert!(matches!(
            next_interruption(&mut events).await,
            Some(PowerEvent::Wake)
        ));
    }
}
