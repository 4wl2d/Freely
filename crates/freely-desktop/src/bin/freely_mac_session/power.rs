use block2::RcBlock;
use freely_app::SessionStatusSlice;
use freely_core::{AudioSource, SessionPhase, SourceStatus};
use objc2::{
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};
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
}

impl PowerEvent {
    fn interrupts_capture(&self) -> bool {
        !matches!(self, Self::DisplayWake | Self::SessionActive)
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
}

impl PowerWatch {
    pub(super) fn start(send: UnboundedSender<PowerEvent>) -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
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
        Self { center, observers }
    }
}

impl Drop for PowerWatch {
    fn drop(&mut self) {
        for observer in &self.observers {
            unsafe { self.center.removeObserver(observer.as_ref()) };
        }
    }
}

#[derive(Default)]
pub(super) struct PowerPause {
    system_sleeping: bool,
    display_sleeping: bool,
    session_inactive: bool,
    interrupted: bool,
    active_sources: Option<Vec<AudioSource>>,
}

impl PowerPause {
    pub(super) fn apply(&mut self, event: &PowerEvent, status: &SessionStatusSlice) -> bool {
        match event {
            PowerEvent::Sleep(_) => self.system_sleeping = true,
            PowerEvent::Wake => self.system_sleeping = false,
            PowerEvent::DisplaySleep => self.display_sleeping = true,
            PowerEvent::DisplayWake => self.display_sleeping = false,
            PowerEvent::SessionInactive => self.session_inactive = true,
            PowerEvent::SessionActive => self.session_inactive = false,
        }
        if !event.interrupts_capture() {
            return false;
        }
        if !self.interrupted {
            self.interrupted = true;
            if status.phase != SessionPhase::Paused {
                self.active_sources = Some(
                    AudioSource::ALL
                        .into_iter()
                        .filter(|source| {
                            matches!(
                                status.sources.get(source),
                                Some(SourceStatus::Running | SourceStatus::Preparing)
                            )
                        })
                        .collect(),
                );
            }
        }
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
            && pause_settled
    }

    pub(super) fn active_sources(&self) -> Option<&[AudioSource]> {
        self.active_sources.as_deref()
    }

    pub(super) fn resumed(&mut self) {
        self.interrupted = false;
        self.active_sources = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_requires_explicit_resume_and_preserves_individual_source_pause() {
        let mut pause = PowerPause::default();
        let status = SessionStatusSlice {
            phase: SessionPhase::Running,
            sources: [
                (AudioSource::LocalUser, SourceStatus::Paused),
                (AudioSource::SystemAudio, SourceStatus::Running),
            ]
            .into_iter()
            .collect(),
            ..SessionStatusSlice::default()
        };
        let (acknowledge, _) = mpsc::sync_channel(1);
        assert!(pause.apply(&PowerEvent::Sleep(acknowledge), &status));
        assert!(!pause.can_resume(true));

        let paused = SessionStatusSlice {
            phase: SessionPhase::Paused,
            ..SessionStatusSlice::default()
        };
        assert!(pause.apply(&PowerEvent::Wake, &paused));
        assert!(pause.interrupted());
        assert!(!pause.can_resume(false));
        assert!(pause.can_resume(true));
        assert_eq!(
            pause.active_sources(),
            Some(&[AudioSource::SystemAudio][..])
        );
        pause.resumed();
        assert!(!pause.interrupted());
    }

    #[test]
    fn a_wake_without_a_sleep_event_still_requires_explicit_resume() {
        let mut pause = PowerPause::default();
        let status = SessionStatusSlice {
            phase: SessionPhase::Paused,
            ..SessionStatusSlice::default()
        };
        assert!(pause.apply(&PowerEvent::Wake, &status));
        assert!(pause.interrupted());
        assert!(pause.can_resume(true));
        assert_eq!(pause.active_sources(), None);
    }

    #[test]
    fn each_restoration_releases_only_its_own_capture_blocker() {
        let running = SessionStatusSlice {
            phase: SessionPhase::Running,
            sources: [(AudioSource::LocalUser, SourceStatus::Running)]
                .into_iter()
                .collect(),
            ..SessionStatusSlice::default()
        };
        let paused = SessionStatusSlice {
            phase: SessionPhase::Paused,
            ..SessionStatusSlice::default()
        };
        for restorations in [
            [
                PowerEvent::Wake,
                PowerEvent::SessionActive,
                PowerEvent::DisplayWake,
            ],
            [
                PowerEvent::DisplayWake,
                PowerEvent::Wake,
                PowerEvent::SessionActive,
            ],
            [
                PowerEvent::SessionActive,
                PowerEvent::DisplayWake,
                PowerEvent::Wake,
            ],
        ] {
            let mut pause = PowerPause::default();
            let (acknowledge, _) = mpsc::sync_channel(1);
            assert!(pause.apply(&PowerEvent::DisplaySleep, &running));
            assert!(pause.apply(&PowerEvent::SessionInactive, &paused));
            assert!(pause.apply(&PowerEvent::Sleep(acknowledge), &paused));

            for (index, event) in restorations.iter().enumerate() {
                pause.apply(event, &paused);
                assert_eq!(pause.can_resume(true), index == 2);
                assert!(!pause.can_resume(false));
            }
            assert!(pause.interrupted());
            assert_eq!(pause.active_sources(), Some(&[AudioSource::LocalUser][..]));
            pause.resumed();
            assert!(!pause.interrupted());
        }
    }

    #[test]
    fn display_wake_and_session_activation_alone_do_not_pause_capture() {
        let mut pause = PowerPause::default();
        let status = SessionStatusSlice::default();
        assert!(!pause.apply(&PowerEvent::DisplayWake, &status));
        assert!(!pause.apply(&PowerEvent::SessionActive, &status));
        assert!(!pause.interrupted());
        assert!(!pause.can_resume(true));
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
