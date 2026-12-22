//! What VoiceOver speaks on its own. A value change is heard only on a node
//! that was already shown, so a question, an error or an outcome that
//! appears while the focus stays where it was is announced once, in words.
use super::{Sample, Target, NODE_COUNT};
use freely_desktop::page::joined;

/// How an announcement treats what VoiceOver is saying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Urgency {
    /// Waits for the current sentence, as a polite live region does.
    Polite,
    /// Interrupts it: something failed.
    Assertive,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Announcement {
    pub(super) target: Target,
    pub(super) words: String,
    pub(super) urgency: Urgency,
}

struct Message {
    target: Target,
    words: String,
    /// The words without the node's name, to follow a failed answer from
    /// one node to the other.
    text: String,
    /// Whether its node was in view in the last frame.
    shown: bool,
}

/// The messages on screen and what was last said about each. A message that
/// returns unchanged from under a sheet, a compact strip, a scroll or a
/// hidden panel stays silent. One that went away and comes back, such as a
/// second refusal in the same words, speaks again.
#[derive(Default)]
pub(super) struct Announcements(Vec<Message>);

impl Announcements {
    /// Takes the next frame and returns what to say about it, errors first
    /// because they would cut off anything said before them.
    pub(super) fn next(
        &mut self,
        visible: bool,
        frame: &[Option<Sample>; NODE_COUNT],
    ) -> Vec<Announcement> {
        // A hidden or cleared window says nothing and ends nothing.
        if !visible || frame.iter().all(Option::is_none) {
            for message in &mut self.0 {
                message.shown = false;
            }
            return Vec::new();
        }
        let sample = |target: Target| frame[target as usize].as_ref();
        self.follow_answer_failure(frame);
        self.0.retain_mut(|message| {
            if sample(message.target).is_some() {
                return true;
            }
            message.shown = false;
            Target::ALL
                .into_iter()
                .any(|cover| cover.covers(message.target) && sample(cover).is_some())
        });
        let mut announcements = Vec::new();
        for target in Target::ALL {
            let (Some(urgency), Some(sample)) = (target.announces_on_appearance(), sample(target))
            else {
                continue;
            };
            let Some(words) = spoken(target, &sample.label, sample.value.as_deref()) else {
                self.0.retain(|message| message.target != target);
                continue;
            };
            let shown = !sample.clipped;
            let text = message_text(sample).to_owned();
            let unheard = match self.0.iter_mut().find(|message| message.target == target) {
                Some(message) => {
                    // A node that stays in view posts its own value change.
                    let unheard = message.words != words && !(message.shown && shown);
                    message.words.clone_from(&words);
                    message.text = text;
                    message.shown = shown;
                    unheard
                }
                None => {
                    self.0.push(Message {
                        target,
                        words: words.clone(),
                        text,
                        shown,
                    });
                    true
                }
            };
            if unheard {
                announcements.push(Announcement {
                    target,
                    words,
                    urgency,
                });
            }
        }
        announcements.sort_by_key(|announcement| announcement.urgency == Urgency::Polite);
        // A second error waits as well, or it would cut off the first.
        for later in announcements.iter_mut().skip(1) {
            later.urgency = Urgency::Polite;
        }
        announcements
    }

    /// A failed answer is read on its card, or in a banner while the
    /// Transcript, a sheet or a pinned answer takes the card's place.
    /// Changing the view moves the message to the other node, which is not
    /// news, so it is not said again.
    fn follow_answer_failure(&mut self, frame: &[Option<Sample>; NODE_COUNT]) {
        let sample = |target: Target| frame[target as usize].as_ref();
        for (from, to) in [
            (Target::AnswerFailure, Target::MeetingError),
            (Target::MeetingError, Target::AnswerFailure),
        ] {
            let Some(next) = sample(to).filter(|_| sample(from).is_none()) else {
                continue;
            };
            let text = message_text(next);
            if self.0.iter().any(|message| message.target == to) {
                continue;
            }
            // The banner puts a title before the words of the card.
            let same = |heard: &str| {
                !heard.is_empty()
                    && !text.is_empty()
                    && (heard.ends_with(text) || text.ends_with(heard))
            };
            let moved = self
                .0
                .iter_mut()
                .find(|message| message.target == from && same(&message.text));
            if let (Some(message), Some(words)) =
                (moved, spoken(to, &next.label, next.value.as_deref()))
            {
                message.target = to;
                message.words = words;
            }
        }
    }
}

/// What a message says, without the name of its node.
fn message_text(sample: &Sample) -> &str {
    sample.value.as_deref().unwrap_or(&sample.label)
}

impl Target {
    /// A surface that takes the place of the page, and of `message` with
    /// it, until it closes. The End sheet shows its own status, so that one
    /// is not hidden by it.
    fn covers(self, message: Self) -> bool {
        match self {
            Self::ActionDismiss | Self::MeetingExpand => true,
            Self::EndPrompt => message != Self::EndStatus,
            // These reviews replace the page that opened them.
            Self::SpeechConsent | Self::CustomAnswerReview => message != self,
            _ => false,
        }
    }

    /// The messages this line repeats. While one of them is announced, a
    /// change of this line stays silent, so the words are heard once.
    pub(super) fn repeats(self) -> &'static [Self] {
        match self {
            // The header leads with the newest notice, and its state names
            // what stopped or paused the meeting, as the banner does.
            Self::Status => &[Self::Notices, Self::MeetingError, Self::MeetingMessage],
            // A failed answer has one line for its status and its error.
            Self::AnswerStatus => &[Self::AnswerFailure],
            _ => &[],
        }
    }

    /// Whether the node announces later changes of the words it shows: every
    /// message that is announced when it appears, and the lines and controls
    /// that stand there all along. The answer's status posts the changes of
    /// the error on the same line.
    pub(super) fn announces_changes(self) -> bool {
        match self {
            Self::AnswerFailure => false,
            Self::Status
            | Self::WelcomeTitle
            | Self::WelcomeData
            | Self::PreparationStatus
            | Self::AnswerOptionsStatus
            | Self::PresentationState
            | Self::AnswerStatus
            | Self::ApiImageStatus
            | Self::ActionSelection
            | Self::LocalSpeechModelStatus
            | Self::SettingsAnswerLanguageStatus
            | Self::SettingsSpeechLanguageStatus
            | Self::SettingsContextEmpty
            | Self::ToggleShortcutSetting
            | Self::HintSetting
            | Self::OpacitySetting
            | Self::SettingsPrivacyStatus
            | Self::UpdateStatus => true,
            _ => self.announces_on_appearance().is_some(),
        }
    }
}

/// The name and the text of a message as one utterance, or nothing for a
/// line that only marks a short wait.
fn spoken(target: Target, label: &str, value: Option<&str>) -> Option<String> {
    Some(match (target, value) {
        // The Settings footer asks about unsaved changes under a title. In
        // the same place it says that a save is running, for a moment after
        // every choice, and the choice itself has been read already.
        (Target::SettingsLeaveStatus, Some(value)) if value == label => return None,
        // These sheets put a question and list who receives what under it.
        // The question is announced; the list is read at the user's pace.
        (Target::SpeechConsent | Target::CustomAnswerReview, _) | (_, None) => label.to_owned(),
        // These names say nothing about the message under them.
        (Target::Notices | Target::MeetingMessage, Some(value)) => value.to_owned(),
        // Many messages open with their name already.
        (_, Some(value)) if value.starts_with(label) => value.to_owned(),
        (_, Some(value)) => joined(label, value),
    })
}

#[cfg(test)]
mod tests {
    use super::super::ControlState;
    use super::*;
    use gpui::Bounds;

    type Painted<'a> = (Target, &'a str, Option<&'a str>);

    fn frame(painted: &[Painted]) -> [Option<Sample>; NODE_COUNT] {
        let mut frame = std::array::from_fn(|_| None);
        for (target, label, value) in painted {
            frame[*target as usize] = Some(Sample {
                bounds: Bounds::default(),
                clipped: false,
                label: (*label).to_owned(),
                value: value.map(str::to_owned),
                action: None,
                help: None,
                state: ControlState::button(),
            });
        }
        frame
    }

    fn scrolled_away(target: Target, painted: &[Painted]) -> [Option<Sample>; NODE_COUNT] {
        let mut frame = frame(painted);
        frame[target as usize].as_mut().unwrap().clipped = true;
        frame
    }

    fn said(announcements: Vec<Announcement>) -> Vec<(Urgency, String)> {
        announcements
            .into_iter()
            .map(|announcement| (announcement.urgency, announcement.words))
            .collect()
    }

    const PAGE: Painted<'static> = (Target::Status, "Meeting status", Some("Listening"));
    const ERROR: Painted<'static> = (
        Target::MeetingError,
        "Meeting error",
        Some("The microphone stopped."),
    );

    fn error_words() -> Vec<(Urgency, String)> {
        vec![(
            Urgency::Assertive,
            "Meeting error. The microphone stopped.".into(),
        )]
    }

    #[test]
    fn messages_are_announced_once_when_they_appear() {
        for (painted, urgency, words) in [
            (
                ERROR,
                Urgency::Assertive,
                "Meeting error. The microphone stopped.",
            ),
            // A failed start names itself by its title.
            (
                (
                    Target::MeetingError,
                    "Microphone access is off",
                    Some("Microphone access is off. Allow it in System Settings."),
                ),
                Urgency::Assertive,
                "Microphone access is off. Allow it in System Settings.",
            ),
            (
                (
                    Target::AnswerFailure,
                    "Answer error",
                    Some("The AI service refused the request."),
                ),
                Urgency::Assertive,
                "Answer error. The AI service refused the request.",
            ),
            (
                (
                    Target::Notices,
                    "Messages",
                    Some("Freely 1.3.0 is available"),
                ),
                Urgency::Polite,
                "Freely 1.3.0 is available",
            ),
            // Neither a pause nor a request that has to wait is an error.
            (
                (
                    Target::MeetingMessage,
                    "Meeting message",
                    Some("Not enough conversation yet. Wait for a few finished lines."),
                ),
                Urgency::Polite,
                "Not enough conversation yet. Wait for a few finished lines.",
            ),
            (
                (
                    Target::EndStatus,
                    "Choose where to save the file…",
                    Some("Choose where to save the file…"),
                ),
                Urgency::Polite,
                "Choose where to save the file…",
            ),
            (
                (
                    Target::StopCloudQuestion,
                    "Остановить отправку звука?",
                    Some("Расшифровка остановится до конца встречи."),
                ),
                Urgency::Polite,
                "Остановить отправку звука? Расшифровка остановится до конца встречи.",
            ),
            (
                (
                    Target::SpeechConsent,
                    "Send meeting audio to Deepgram?",
                    Some("Recipient, sources and price"),
                ),
                Urgency::Polite,
                "Send meeting audio to Deepgram?",
            ),
        ] {
            let mut heard = Announcements::default();
            assert_eq!(heard.next(true, &frame(&[PAGE])), []);
            let shown = frame(&[PAGE, painted]);
            assert_eq!(said(heard.next(true, &shown)), [(urgency, words.into())]);
            // The same words stay silent for as long as they show.
            assert_eq!(heard.next(true, &shown), []);
        }
    }

    #[test]
    fn a_later_change_is_left_to_the_nodes_value_change() {
        let mut heard = Announcements::default();
        let checking = (Target::Notices, "Messages", Some("Checking for updates…"));
        let current = (Target::Notices, "Messages", Some("Freely is up to date"));
        assert_eq!(heard.next(true, &frame(&[PAGE, checking])).len(), 1);
        assert_eq!(heard.next(true, &frame(&[PAGE, current])), []);
        assert!(Target::Notices.announces_changes());
        // Once the message is gone, its next appearance speaks again, even
        // in the same words.
        assert_eq!(heard.next(true, &frame(&[PAGE])), []);
        assert_eq!(heard.next(true, &frame(&[PAGE, current])).len(), 1);
    }

    #[test]
    fn a_message_that_returns_from_under_a_surface_stays_silent() {
        let actions = (Target::ActionDismiss, "Close", None);
        let compact = (Target::MeetingExpand, "Expand", None);
        let end = (
            Target::EndPrompt,
            "End this meeting?",
            Some("End this meeting?"),
        );
        let mut heard = Announcements::default();
        let shown = frame(&[PAGE, ERROR]);
        assert_eq!(said(heard.next(true, &shown)), error_words());
        for cover in [actions, compact] {
            assert_eq!(heard.next(true, &frame(&[PAGE, cover])), []);
            assert_eq!(heard.next(true, &shown), []);
        }
        assert_eq!(
            said(heard.next(true, &frame(&[PAGE, end]))),
            [(Urgency::Polite, "End this meeting?".into())]
        );
        assert_eq!(heard.next(true, &shown), []);
        // Hide clears the nodes; a frame may still arrive after it.
        assert_eq!(heard.next(true, &frame(&[])), []);
        assert_eq!(heard.next(false, &shown), []);
        assert_eq!(heard.next(true, &shown), []);
        // Scrolled away with the transcript, then back.
        let away = scrolled_away(Target::MeetingError, &[PAGE, ERROR]);
        assert_eq!(heard.next(true, &away), []);
        assert_eq!(heard.next(true, &shown), []);
        // Other words are news after a cover, because the hidden node could
        // not say that they changed.
        assert_eq!(heard.next(true, &frame(&[PAGE, actions])), []);
        let other = (
            Target::MeetingError,
            "Meeting error",
            Some("Meeting audio stopped."),
        );
        assert_eq!(heard.next(true, &frame(&[PAGE, other])).len(), 1);
    }

    #[test]
    fn a_message_out_of_view_is_still_heard_when_it_first_appears() {
        let mut heard = Announcements::default();
        let away = scrolled_away(Target::MeetingError, &[PAGE, ERROR]);
        assert_eq!(said(heard.next(true, &away)), error_words());
        assert_eq!(heard.next(true, &frame(&[PAGE, ERROR])), []);
    }

    #[test]
    fn the_end_sheet_repeats_a_second_refusal() {
        let sheet = (
            Target::EndPrompt,
            "End this meeting?",
            Some("End this meeting?"),
        );
        let failed = (
            Target::EndStatus,
            "The file could not be saved.",
            Some("The file could not be saved."),
        );
        let mut heard = Announcements::default();
        assert_eq!(heard.next(true, &frame(&[PAGE, sheet])).len(), 1);
        for _ in 0..2 {
            assert_eq!(heard.next(true, &frame(&[PAGE, sheet, failed])).len(), 1);
            assert_eq!(heard.next(true, &frame(&[PAGE, sheet])), []);
        }
    }

    #[test]
    fn a_running_save_stays_silent_and_the_question_after_it_does_not() {
        let mut heard = Announcements::default();
        let saving = (Target::SettingsLeaveStatus, "Saving…", Some("Saving…"));
        let question = (
            Target::SettingsLeaveStatus,
            "Save your changes?",
            Some("Save your changes? They are not saved yet."),
        );
        for _ in 0..2 {
            assert_eq!(heard.next(true, &frame(&[PAGE, saving])), []);
            assert_eq!(
                said(heard.next(true, &frame(&[PAGE, question]))),
                [(
                    Urgency::Polite,
                    "Save your changes? They are not saved yet.".into()
                )]
            );
        }
    }

    #[test]
    fn errors_are_said_first_and_a_repeating_line_stays_silent() {
        let mut heard = Announcements::default();
        let notice = (Target::Notices, "Messages", Some("Settings were not saved"));
        let failure = (
            Target::AnswerFailure,
            "Answer error",
            Some("The AI service refused the request."),
        );
        let spoken = heard.next(true, &frame(&[PAGE, notice, failure]));
        let targets: Vec<_> = spoken.iter().map(|words| words.target).collect();
        assert_eq!(targets, [Target::AnswerFailure, Target::Notices]);
        // The header leads with the notice and the answer's status line
        // shows its failure, so neither line posts its own change then.
        for line in [Target::Status, Target::AnswerStatus] {
            assert!(line.repeats().iter().any(|said| targets.contains(said)));
            assert_eq!(line.announces_on_appearance(), None);
        }
        assert!(!Target::AnswerFailure.announces_changes());
        // The header names a stopped source or a pause as its banner does.
        for banner in [Target::MeetingError, Target::MeetingMessage] {
            assert!(Target::Status.repeats().contains(&banner));
        }
    }

    #[test]
    fn a_second_error_does_not_cut_off_the_first() {
        let failure = (
            Target::AnswerFailure,
            "Answer error",
            Some("Answer failed · No reply"),
        );
        let mut heard = Announcements::default();
        assert_eq!(
            said(heard.next(true, &frame(&[PAGE, ERROR, failure]))),
            [
                (
                    Urgency::Assertive,
                    "Meeting error. The microphone stopped.".into()
                ),
                (
                    Urgency::Polite,
                    "Answer error. Answer failed · No reply".into()
                ),
            ]
        );
    }

    #[test]
    fn a_failed_answer_is_not_said_again_when_the_view_changes() {
        let card = (
            Target::AnswerFailure,
            "Answer error",
            Some("The AI service refused the request."),
        );
        let banner = (
            Target::MeetingError,
            "Meeting error",
            Some("The answer failed. The AI service refused the request."),
        );
        // Whichever view shows it first, moving between them is silent.
        for (first, second) in [(card, banner), (banner, card)] {
            let mut heard = Announcements::default();
            assert_eq!(heard.next(true, &frame(&[PAGE, first])).len(), 1);
            for shown in [second, first, second, second] {
                assert_eq!(heard.next(true, &frame(&[PAGE, shown])), []);
            }
            // The next answer starts, then fails in the same words.
            assert_eq!(heard.next(true, &frame(&[PAGE])), []);
            assert_eq!(heard.next(true, &frame(&[PAGE, second])).len(), 1);
        }
        // Another failure in the other view is news.
        let mut heard = Announcements::default();
        assert_eq!(heard.next(true, &frame(&[PAGE, card])).len(), 1);
        assert_eq!(
            said(heard.next(true, &frame(&[PAGE, ERROR]))),
            error_words()
        );
        assert_eq!(heard.next(true, &frame(&[PAGE, ERROR, card])).len(), 1);
    }

    #[test]
    fn a_cancelled_review_does_not_repeat_the_page_under_it() {
        for (page, review) in [
            (
                (
                    Target::BroadAudioNotice,
                    "All system audio is off for this meeting",
                    None,
                ),
                (
                    Target::SpeechConsent,
                    "Send meeting audio to Deepgram?",
                    None,
                ),
            ),
            (
                (
                    Target::CustomAnswerStatus,
                    "Connection test",
                    Some("Choose a model."),
                ),
                (Target::CustomAnswerReview, "Send a test request?", None),
            ),
        ] {
            let mut heard = Announcements::default();
            assert_eq!(heard.next(true, &frame(&[PAGE, page])).len(), 1);
            for _ in 0..2 {
                // The review itself is asked every time it opens.
                assert_eq!(heard.next(true, &frame(&[PAGE, review])).len(), 1);
                assert_eq!(heard.next(true, &frame(&[PAGE, page])), []);
            }
        }
    }
}
