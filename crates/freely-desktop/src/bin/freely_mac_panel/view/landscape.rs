//! The landscape behind the panel: what the light says about the call, where
//! the waterline lies, and who spoke when.
use super::audio::meter_level;
use super::ending::EndConfirmation;
use super::session::{session_problem, SessionProblem};
use super::PanelView;
use crate::appearance::{theme, Landscape};
use freely_desktop::horizon::{self, Phase, Second};
use freely_desktop::onboarding::Step;
use freely_mac_host::protocol::{Route, SessionSnapshot, SessionStatus};
use gpui::AnyElement;

impl PanelView {
    /// The saved text size, where 1 is 100%.
    pub(super) fn text_scale(&self) -> f32 {
        f32::from(self.text_size.saved) / 100.
    }

    /// The panel's light and waterline. The runtime gives them to the native
    /// glass, and [`Self::render_horizon`] draws on the same line.
    pub(crate) fn landscape(&self) -> Landscape {
        let scale = self.text_scale();
        Landscape {
            phase: self.phase(),
            water: if self.compact_meeting {
                horizon::strip_height(scale)
            } else if self.onboarding_step() == Some(Step::Welcome) {
                horizon::footer_height(scale) + horizon::WELCOME_WATER
            } else {
                horizon::footer_height(scale)
            },
        }
    }

    fn phase(&self) -> Phase {
        if self.session_running {
            return self.meeting_phase();
        }
        let Some(prep) = &self.preparation else {
            return Phase::Calm;
        };
        // The sun belongs to AI answers. It waits only when they are set up,
        // and sets while their connection is being changed. Notes are one
        // more page of the same prepared meeting.
        let ready = match prep.page.step() {
            Some(Step::Welcome) => return Phase::Ready,
            Some(step) => step == Step::Ready,
            None => prep.is_preparing() && !self.connection_editor_open(),
        };
        if ready && !prep.transcription_only && self.has_answer_connection() && self.all_set() {
            Phase::Ready
        } else {
            Phase::Calm
        }
    }

    /// The sun stands for the answer a person can see: rising while one is
    /// written, up while one is read.
    fn meeting_phase(&self) -> Phase {
        let session = &self.session;
        let still = match session.status {
            _ if self.listening() => Phase::Calm,
            // Nothing more is heard, but a question still gets its answer.
            SessionStatus::Running if session.cloud_speech_revoked => Phase::Dark,
            // The first audio is still on its way.
            SessionStatus::Running | SessionStatus::Preparing | SessionStatus::Recovering => {
                return Phase::Calm
            }
            _ => return Phase::Dark,
        };
        if self.covers_answer() {
            return still;
        }
        if session.answer_controls.stop.is_some() {
            return Phase::Rising;
        }
        let failed = matches!(session_problem(session), Some(SessionProblem::Answer(_)));
        let reading = matches!(self.route, Route::Answer);
        if reading && !failed && !session.answer.trim().is_empty() {
            Phase::Up
        } else {
            still
        }
    }

    /// Whether a page of its own stands where the answer was: End, Ask about
    /// screen or Presentation.
    fn covers_answer(&self) -> bool {
        !self.compact_meeting
            && (self.end_confirmation.is_some()
                || self.screen_picker.is_open()
                || self.presentation_picker.is_open())
    }

    /// Whether the end was chosen and only its last steps remain. The page
    /// has no button in the water then.
    fn is_ending(&self) -> bool {
        self.session.status == SessionStatus::Stopping
            || matches!(self.end_confirmation, Some(EndConfirmation::Ending))
    }

    /// Notes how loud each side is.
    pub(super) fn note_voices(&mut self, running: bool, snapshot: &SessionSnapshot) {
        if !running
            || !self.session_running
            || self.session.diagnostics_session_id != snapshot.diagnostics_session_id
        {
            self.trace.clear();
        }
        if !running || self.is_ending() {
            return;
        }
        let second = snapshot.elapsed_seconds;
        self.trace_moved |= self.trace.record(
            second,
            Second {
                you: meter_level(snapshot.microphone_activity),
                others: meter_level(snapshot.system_audio_activity),
            },
        );
    }

    /// Whether `snapshot` changes anything a person can see or hear read
    /// out. A meeting reports ten times a second, mostly another loudness of
    /// the same voice. That shows only in the voices along the water, which
    /// [`Self::take_trace_moved`] speaks for.
    pub(crate) fn shows_change(&mut self, running: bool, snapshot: &SessionSnapshot) -> bool {
        let before = &mut self.session;
        before.audio_seconds = snapshot.audio_seconds;
        for (before, now) in [
            (
                &mut before.microphone_activity,
                snapshot.microphone_activity,
            ),
            (
                &mut before.system_audio_activity,
                snapshot.system_audio_activity,
            ),
        ] {
            // A quiet side is not a loud one: the page may ask about it.
            if meter_level(*before) > 1 && meter_level(now) > 1 {
                *before = now;
            }
        }
        running != self.session_running || self.session != *snapshot
    }

    pub(crate) fn take_trace_moved(&mut self) -> bool {
        std::mem::take(&mut self.trace_moved)
    }

    pub(super) fn render_horizon(&self) -> AnyElement {
        let Landscape { phase, water } = self.landscape();
        let horizon = horizon::horizon(phase, water, self.text_scale());
        let horizon = if self.session_running && self.is_ending() {
            // Nobody is heard any more, so the last voices lie down.
            horizon.over(&self.trace)
        } else if self.session_running && self.covers_answer() {
            // Its one large button stands where the newest voices would, and
            // End shows the whole call in a picture of its own.
            horizon
        } else if self.session_running {
            horizon.trace(&self.trace)
        } else {
            match self.onboarding_step() {
                Some(Step::Welcome) => horizon.welcome(),
                Some(step) => horizon.progress(step.number() - 1, Step::COUNT),
                None => horizon,
            }
        };
        horizon.build(theme())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::active_panel;
    use super::*;
    use freely_mac_host::protocol::{AnswerControls, AudioSourceActivity};

    fn call() -> SessionSnapshot {
        SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            microphone_activity: AudioSourceActivity::Low,
            system_audio_activity: AudioSourceActivity::Medium,
            elapsed_seconds: 30,
            ..Default::default()
        }
    }

    #[test]
    fn the_sun_stands_for_the_answer_in_sight() {
        let phase = |session: SessionSnapshot| active_panel(session).landscape().phase;
        let written = SessionSnapshot {
            answer: "In ten minutes.".into(),
            ..call()
        };
        assert_eq!(phase(call()), Phase::Calm);
        assert_eq!(phase(written.clone()), Phase::Up);
        let writing = SessionSnapshot {
            answer_controls: AnswerControls {
                stop: Some([1; 16]),
                ..Default::default()
            },
            ..call()
        };
        assert_eq!(phase(writing), Phase::Rising);
        let paused = SessionSnapshot {
            status: SessionStatus::Paused,
            ..written.clone()
        };
        assert_eq!(phase(paused), Phase::Dark);
        // Without its audio a meeting is still, and it still answers.
        let revoked = |session| SessionSnapshot {
            cloud_speech_revoked: true,
            ..session
        };
        assert_eq!(phase(revoked(call())), Phase::Dark);
        assert_eq!(phase(revoked(written)), Phase::Up);
    }

    #[test]
    fn another_loudness_of_the_same_voice_draws_nothing_new() {
        let mut view = active_panel(call());
        view.update_session(true, call());
        view.take_trace_moved();
        let louder = SessionSnapshot {
            system_audio_activity: AudioSourceActivity::High,
            audio_seconds: 30.4,
            ..call()
        };
        assert!(!view.shows_change(true, &louder));
        view.update_session(true, louder.clone());
        assert!(view.take_trace_moved(), "the voices along the water moved");
        view.update_session(true, louder.clone());
        assert!(!view.take_trace_moved());
        for changed in [
            SessionSnapshot {
                elapsed_seconds: 31,
                ..louder.clone()
            },
            SessionSnapshot {
                microphone_activity: AudioSourceActivity::Quiet,
                ..louder.clone()
            },
            SessionSnapshot {
                answer: "Yes.".into(),
                ..louder.clone()
            },
        ] {
            assert!(view.shows_change(true, &changed));
        }
        assert!(view.shows_change(false, &louder));
    }
}
