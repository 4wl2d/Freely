//! The landscape behind the panel: what the light says about the call, where
//! the waterline lies, and who spoke when. GPUI paints all of it here, so the
//! panel's root has no fill of its own.
use super::meeting::source_meter;
use super::page::Room;
use super::style::Style;
use crate::windows_app::{Desktop, LiveMeeting, SetupWindow};
use freely_core::{AnswerLifecycle, AudioSource, SessionPhase};
use freely_desktop::horizon::{self, Phase, Second};
use freely_desktop::onboarding::Step;
use gpui::{AnyElement, Window};

/// Whether the window is high enough for the picture and a line of the answer
/// over it. The least window with the largest text is not, and there the words
/// win.
pub(super) fn fits(window: &Window) -> bool {
    window.viewport_size().height >= window.rem_size() * 9.
}

/// How much deeper the water of Welcome is than its button needs, for the
/// reflection of the picture. The least window keeps that room for the words.
pub(super) fn reflection(window: &Window) -> f32 {
    if Room::of(window).low() {
        0.
    } else {
        horizon::WELCOME_WATER
    }
}

impl LiveMeeting {
    fn second(&self) -> u64 {
        self.status.elapsed_seconds.max(0.) as u64
    }

    /// Notes how loud each side is now.
    pub(in crate::windows_app) fn note_voices(&mut self) {
        let level = |source| source_meter(&self.status, source).0;
        let heard = Second {
            you: level(AudioSource::LocalUser),
            others: level(AudioSource::SystemAudio),
        };
        self.view.trace.record(self.second(), heard);
    }

    /// Notes that an answer appeared.
    pub(in crate::windows_app) fn note_answer(&mut self) {
        self.view.trace.answered(self.second());
    }

    /// The sun stands for the answer a person can see: rising while one is
    /// written, up while one is read.
    fn phase(&self) -> Phase {
        let still = match self.status.phase {
            SessionPhase::Running => Phase::Calm,
            // Nothing more is heard, but a question still gets its answer.
            SessionPhase::Paused if !self.waits_for_resume() => Phase::Dark,
            SessionPhase::Idle | SessionPhase::Preparing | SessionPhase::Recovering => {
                return Phase::Calm
            }
            _ => return Phase::Dark,
        };
        if self.covers_answer() {
            return still;
        }
        if self.answer.controls.stop.is_some() {
            return Phase::Rising;
        }
        let read = self.answer_on_screen()
            && self.answer.presentation.displayed().is_some_and(|answer| {
                answer.lifecycle != AnswerLifecycle::Failed && !answer.text.trim().is_empty()
            });
        if read {
            Phase::Up
        } else {
            still
        }
    }

    /// Whether a page of its own stands where the answer was: End, Ask about
    /// screen or Presentation.
    fn covers_answer(&self) -> bool {
        !self.is_compact() && (self.confirm_end || self.setup_sheet_open())
    }
}

impl SetupWindow {
    /// The sun belongs to AI answers. It waits at the horizon only when a
    /// meeting with them can start from the page on screen.
    fn sun_waits(&self, desktop: &Desktop) -> bool {
        desktop.settings.has_answer_provider()
            && !self.transcription_only
            && desktop.can_start(false)
            && self.settings_window.is_none()
            && self.answer_setup.is_none()
            && self.chatgpt_settings.is_none()
            && self.grok_build_settings.is_none()
            && self.speech_setup.is_none()
            && self.speech_consent.is_none()
            && self.context_settings.is_none()
            && self.hint_shortcut_editor.is_none()
            && !self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
    }

    /// The panel's landscape, drawn first and under everything else.
    pub(super) fn render_horizon(
        &self,
        compact: bool,
        hidden: bool,
        style: Style,
        window: &Window,
    ) -> AnyElement {
        let scale = f32::from(window.rem_size()) / 16.;
        let water = if compact {
            horizon::strip_height(scale)
        } else {
            horizon::footer_height(scale)
        };
        let calm = horizon::horizon(Phase::Calm, water, scale);
        let Some(desktop) = self.desktop.as_ref().filter(|_| !hidden) else {
            return calm.build(style.theme);
        };
        let horizon = if let Some(live) = &desktop.meeting {
            let horizon = horizon::horizon(live.phase(), water, scale);
            if !style.voices {
                calm
            } else if live.covers_answer() {
                // Its one large button stands where the newest voices would,
                // and End shows the whole call in a picture of its own.
                horizon
            } else {
                horizon.trace(&live.view.trace)
            }
        } else {
            match desktop.guide().map(|guide| guide.step) {
                None if self.sun_waits(desktop) => horizon::horizon(Phase::Ready, water, scale),
                None if desktop.stopping => calm.over(&desktop.last_voices),
                None => calm,
                Some(Step::Welcome) => {
                    horizon::horizon(Phase::Ready, water + reflection(window), scale).welcome()
                }
                Some(step) => calm.progress(step.number() - 1, Step::COUNT),
            }
        };
        horizon.build(style.theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::meeting_layout::Tab;
    use crate::windows_app::surface_fixture::meeting_state;
    use crate::windows_app::CloudAudio;

    #[test]
    fn the_sun_stands_for_the_answer_in_sight() {
        let mut live = meeting_state(true);
        live.status.phase = SessionPhase::Running;
        assert!(live.answer_on_screen());
        assert_eq!(live.phase(), Phase::Up);
        live.view.tab = Tab::Transcript;
        assert_eq!(live.phase(), Phase::Calm);
        live.view.tab = Tab::Answer;

        // A page of its own has still water, and End its own picture.
        live.confirm_end = true;
        assert!(live.covers_answer());
        assert_eq!(live.phase(), Phase::Calm);
        live.confirm_end = false;
        live.preferences_open = true;
        assert!(!live.covers_answer());
        assert_eq!(live.phase(), Phase::Calm);
        live.preferences_open = false;

        // Without its audio a meeting is still, and it still answers.
        live.status.phase = SessionPhase::Paused;
        assert_eq!(live.phase(), Phase::Dark);
        live.cloud_audio = CloudAudio::Revoked;
        assert_eq!(live.phase(), Phase::Up);
        live.view.tab = Tab::Transcript;
        assert_eq!(live.phase(), Phase::Dark);
    }
}
