use crate::screen_capture::ScreenCaptureError;
use parking_lot::Mutex;

pub struct PresentationFrame {
    pub generation: u64,
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

pub enum PresentationStreamEvent {
    Frame(PresentationFrame),
    Lost {
        generation: u64,
        error: ScreenCaptureError,
    },
}

#[derive(Default)]
struct State {
    generation: u64,
    active: bool,
    event: Option<PresentationStreamEvent>,
}

impl State {
    fn accepts(&self, generation: u64) -> bool {
        self.active && self.generation == generation
    }
}

#[derive(Default)]
pub(super) struct Mailbox(Mutex<State>);

impl Mailbox {
    pub(super) fn start(&self) -> u64 {
        let mut state = self.0.lock();
        state.generation = state.generation.wrapping_add(1);
        state.active = true;
        state.event = None;
        state.generation
    }

    pub(super) fn stop(&self) {
        let mut state = self.0.lock();
        state.active = false;
        state.event = None;
    }

    /// Preflight before copying native pixels. Publication performs the same check again.
    pub(super) fn accepts(&self, generation: u64) -> bool {
        self.0.lock().accepts(generation)
    }

    pub(super) fn offer(&self, frame: PresentationFrame) {
        let mut state = self.0.lock();
        if state.accepts(frame.generation) {
            state.event = Some(PresentationStreamEvent::Frame(frame));
        }
    }

    pub(super) fn lose(&self, generation: u64, error: ScreenCaptureError) -> bool {
        let mut state = self.0.lock();
        if state.accepts(generation) {
            // Publish the terminal event and reject all later callbacks under the same lock.
            state.active = false;
            state.event = Some(PresentationStreamEvent::Lost { generation, error });
            true
        } else {
            false
        }
    }

    pub(super) fn take_event(&self) -> Option<PresentationStreamEvent> {
        self.0.lock().event.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(generation: u64, pixel: u8) -> PresentationFrame {
        PresentationFrame {
            generation,
            width: 1,
            height: 1,
            bgra: vec![pixel; 4],
        }
    }

    fn take_frame(mailbox: &Mailbox) -> PresentationFrame {
        let Some(PresentationStreamEvent::Frame(frame)) = mailbox.take_event() else {
            panic!("expected a presentation frame");
        };
        frame
    }

    #[test]
    fn retains_only_the_latest_frame_until_taken() {
        let mailbox = Mailbox::default();
        assert!(!mailbox.accepts(0));
        let generation = mailbox.start();
        mailbox.offer(frame(generation, 1));
        mailbox.offer(frame(generation, 2));

        let latest = take_frame(&mailbox);
        assert_eq!(latest.generation, generation);
        assert_eq!((latest.width, latest.height), (1, 1));
        assert_eq!(latest.bgra, [2; 4]);
        assert!(mailbox.take_event().is_none());
        assert!(mailbox.accepts(generation));
    }

    #[test]
    fn first_loss_replaces_pending_pixels_and_stays_terminal_after_delivery() {
        let mailbox = Mailbox::default();
        let generation = mailbox.start();
        mailbox.offer(frame(generation, 1));
        mailbox.lose(generation, ScreenCaptureError::SourceUnavailable);
        mailbox.offer(frame(generation, 2));
        mailbox.lose(generation, ScreenCaptureError::Encoding);

        assert!(matches!(
            mailbox.take_event(),
            Some(PresentationStreamEvent::Lost {
                generation: lost,
                error: ScreenCaptureError::SourceUnavailable,
            }) if lost == generation
        ));
        assert!(!mailbox.accepts(generation));
        mailbox.offer(frame(generation, 3));
        mailbox.lose(generation, ScreenCaptureError::TimedOut);
        assert!(mailbox.take_event().is_none());
    }

    #[test]
    fn stop_and_restart_fence_callbacks_already_admitted_for_copy() {
        let mailbox = Mailbox::default();
        let old = mailbox.start();
        assert!(mailbox.accepts(old));
        mailbox.offer(frame(old, 1));
        mailbox.stop();
        assert!(!mailbox.accepts(old));
        assert!(mailbox.take_event().is_none());
        mailbox.offer(frame(old, 2));
        assert!(mailbox.take_event().is_none());

        let current = mailbox.start();
        assert_ne!(old, current);
        mailbox.offer(frame(current, 3));
        mailbox.offer(frame(old, 4));
        mailbox.lose(old, ScreenCaptureError::SourceUnavailable);
        assert!(mailbox.accepts(current));
        assert_eq!(take_frame(&mailbox).bgra, [3; 4]);
    }

    #[test]
    fn explicit_stop_clears_an_undelivered_loss() {
        let mailbox = Mailbox::default();
        let generation = mailbox.start();
        mailbox.lose(generation, ScreenCaptureError::SourceUnavailable);
        mailbox.stop();
        assert!(mailbox.take_event().is_none());
    }
}
