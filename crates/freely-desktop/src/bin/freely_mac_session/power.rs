use block2::RcBlock;
use freely_app::SessionStatusSlice;
use freely_core::{AudioSource, SessionPhase, SourceStatus};
use objc2::{
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use std::ptr::NonNull;
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

pub(super) enum PowerEvent {
    Sleep(SyncSender<()>),
    Wake,
}

pub(super) struct PowerWatch {
    center: Retained<NSNotificationCenter>,
    observers: [Retained<ProtocolObject<dyn NSObjectProtocol>>; 2],
}

impl PowerWatch {
    pub(super) fn start(send: UnboundedSender<PowerEvent>) -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let wake_sender = send.clone();
        let sleep = RcBlock::new(move |_: NonNull<NSNotification>| {
            let (acknowledge, stopped) = mpsc::sync_channel(1);
            if send.send(PowerEvent::Sleep(acknowledge)).is_ok() {
                // Let the session close its input before suspension when native
                // teardown is ready. The OS must remain free to sleep if it isn't.
                let _ = stopped.recv_timeout(Duration::from_millis(500));
            }
        });
        let wake = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = wake_sender.send(PowerEvent::Wake);
        });
        let observers = unsafe {
            [
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceWillSleepNotification),
                    None,
                    None,
                    &sleep,
                ),
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidWakeNotification),
                    None,
                    None,
                    &wake,
                ),
            ]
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
    sleeping: bool,
    interrupted: bool,
    active_sources: Option<Vec<AudioSource>>,
}

impl PowerPause {
    pub(super) fn interrupt(&mut self, sleeping: bool, status: &SessionStatusSlice) {
        self.sleeping = sleeping;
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
    }

    pub(super) fn interrupted(&self) -> bool {
        self.interrupted
    }

    pub(super) fn can_resume(&self, pause_settled: bool) -> bool {
        self.interrupted && !self.sleeping && pause_settled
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
        pause.interrupt(true, &status);
        assert!(!pause.can_resume(true));

        let paused = SessionStatusSlice {
            phase: SessionPhase::Paused,
            ..SessionStatusSlice::default()
        };
        pause.interrupt(false, &paused);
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
        pause.interrupt(false, &status);
        assert!(pause.interrupted());
        assert!(pause.can_resume(true));
        assert_eq!(pause.active_sources(), None);
    }
}
