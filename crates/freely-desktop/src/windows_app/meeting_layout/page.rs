//! What the expanded meeting and the strip keep besides the session: which
//! view is open, what was read, copied or put aside. It goes with the meeting
//! and never reaches the session.
use super::selection::Selection;
use super::{AnswerRequest, MeetingView, NoticeKey};
use crate::windows_app::hotkey::HintShortcutIssue;
use crate::windows_app::{LiveMeeting, SetupWindow};
use freely_app::{AnswerSlice, AudioInputLevel, QuickAction, SessionStatusSlice};
use freely_core::{AudioSource, GenerationId, SegmentId, SourceStatus};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::ending::{SummaryFacts, SummaryState};
use freely_storage::InterfaceLanguage;
use gpui::{ClipboardItem, Context, Window};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// What the page under the composer shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::windows_app) enum Tab {
    #[default]
    Answer,
    Transcript,
}

/// Which button put words on the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Copied {
    Answer,
    Selection,
}

impl Copied {
    pub(in crate::windows_app) const WORD: (&'static str, &'static str) = ("Copied", "Скопировано");
    const SAID_FOR: Duration = Duration::from_secs(2);
}

/// The message a person turned to, while `first` is the most serious one. A
/// new one that is more serious shows at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) struct MessageTurn {
    pub(in crate::windows_app) first: &'static str,
    pub(in crate::windows_app) shown: &'static str,
}

impl MessageTurn {
    /// Which of `keys` shows now, and the turn that shows the one after it.
    pub(in crate::windows_app) fn of(
        keys: &[&'static str],
        asked: Option<Self>,
    ) -> Option<(usize, Self)> {
        let first = *keys.first()?;
        let shown = asked
            .filter(|turn| turn.first == first)
            .and_then(|turn| keys.iter().position(|key| *key == turn.shown))
            .unwrap_or(0);
        let next = Self {
            first,
            shown: keys[(shown + 1) % keys.len()],
        };
        Some((shown, next))
    }
}

/// A question of the other side as it was heard. The same words asked again
/// are another question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) struct HeardQuestion {
    pub(in crate::windows_app) segment: SegmentId,
    /// Where the question ends in the segment's words.
    pub(in crate::windows_app) end: usize,
}

/// A page of Windows settings that fixes what the meeting reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Fix {
    Network,
    Sound,
    Microphone,
}

impl Fix {
    pub(in crate::windows_app) fn url(self) -> &'static str {
        match self {
            Self::Network => "ms-settings:network-status",
            Self::Sound => "ms-settings:sound",
            Self::Microphone => "ms-settings:privacy-microphone",
        }
    }
}

/// A command of the meeting's page that only this window knows. Each names
/// what it was drawn for, so a late press never does something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Step {
    ShowTab(Tab),
    ShowMessage(MessageTurn),
    /// Go on without the sides that are stopped now.
    GoOnWithout(Vec<AudioSource>),
    /// The call is not heard, and the strip's line goes back to the words.
    PutSilenceAside,
    /// What privacy cannot promise was read.
    PutCaptureNoteAway,
    /// Connect every stopped side again.
    RetryAudio(Vec<AudioSource>, u64),
    /// Save the transcript after a save that failed.
    SaveAgain,
    /// End, from a message that says there is nothing else to do.
    End,
    /// Put away the message about an answer that did not arrive.
    PutFailureAway(GenerationId),
    OpenFix(Fix),
    AnswerThis(HeardQuestion),
    /// Ask the same again after an answer stopped or no longer holds.
    AskAgain(GenerationId),
    /// Unpin the answer on screen, for the newer one that waits behind it.
    ShowNewAnswer(GenerationId),
    FollowUp,
    ReadOn,
    CopySelection(Uuid),
    /// The line with the newest words of the call opens the transcript.
    OpenTranscript,
    /// The strip's line: the whole answer, the first words of it again, or
    /// the conversation.
    ReadAnswer,
    PreviewAnswer(GenerationId),
    PutAnswerAway(GenerationId),
    /// What others see, from the strip.
    ManagePresentation,
    /// Put away the message about the Hint shortcut.
    PutShortcutAway(HintShortcutIssue),
    /// Write the summary while the End page asks what to keep.
    WriteSummary,
}

/// What has the strip's one line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::windows_app) enum LineOwner {
    /// The conversation. An answer only leaves its mark beside the words.
    #[default]
    Words,
    /// The answer that the person asked for, until the conversation goes on.
    Answer,
    /// An answer that was opened from its mark. It stays until it is closed.
    Opened,
}

/// Whose turn the strip's line is, besides what the session says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::windows_app) struct StripAnswer {
    pub(in crate::windows_app) owner: LineOwner,
    /// Something was asked for here and has no answer yet.
    expected: bool,
    /// The newest answer, also behind a pinned one.
    newest: Option<GenerationId>,
    /// The second of the meeting at which it was finished, and how much had
    /// been said by then.
    finished: Option<(f64, usize)>,
}

impl StripAnswer {
    /// Seconds that a finished answer keeps the line before new words of the
    /// call take it back.
    const READING: f64 = 8.;

    pub(in crate::windows_app) fn expect(&mut self, expected: bool) {
        self.expected = expected;
    }

    /// Gives the line to the answer that was asked for, and back to the
    /// conversation when it goes on.
    pub(in crate::windows_app) fn follow(&mut self, answer: &AnswerSlice, said: usize, at: f64) {
        let writing = answer.controls.stop;
        let presentation = &answer.presentation;
        let shown = presentation.displayed().map(|answer| answer.id());
        let newest = writing.or(shown.filter(|_| !presentation.is_pinned()));
        if newest.is_some() && newest != self.newest {
            self.newest = newest;
            self.finished = None;
            let asked = !answer.controls.automatic && std::mem::take(&mut self.expected);
            self.owner = if asked {
                LineOwner::Answer
            } else {
                LineOwner::Words
            };
        }
        if writing.is_some() || newest.is_none() {
            self.finished = None;
            return;
        }
        let (finished, before) = *self.finished.get_or_insert((at, said));
        if self.owner == LineOwner::Answer && at >= finished + Self::READING && said != before {
            self.owner = LineOwner::Words;
        }
    }

    /// The strip starts with the answer that is being read, unless that was
    /// a while ago: then the call goes on without it.
    pub(in crate::windows_app) fn collapse(&mut self, reads_answer: bool, at: f64) {
        let fresh = self.newest.is_some()
            && self
                .finished
                .is_none_or(|(finished, _)| at < finished + Self::READING);
        self.owner = if reads_answer && fresh {
            LineOwner::Answer
        } else {
            LineOwner::Words
        };
    }
}

/// Whether the call is heard. Silence after the call was heard is fine and
/// says nothing for a good while.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::windows_app) struct CallSound {
    heard: bool,
    /// The second of the meeting since which nothing arrives from the call.
    silent_since: Option<f64>,
    /// The same for the microphone, which hears at least the room.
    muted_since: Option<f64>,
}

/// Why the page asks about the sound of the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum CallAudio {
    /// Nothing arrives at all.
    Missing,
    /// Sound arrives and all of it is silence. Nobody may have spoken yet.
    Silent,
    /// The call was heard, and then nothing of it for a good while.
    Gone,
}

impl CallSound {
    /// How long a call may be silent before the page asks, in seconds.
    const PATIENCE: f64 = 20.;
    /// The same after it was heard once: people listen, too.
    const LONG: f64 = 60.;

    /// A moment without a microphone is a hiccup of the device.
    const HICCUP: f64 = 10.;

    pub(in crate::windows_app) fn follow(&mut self, status: &SessionStatusSlice) {
        let microphone = AudioSource::LocalUser;
        let muted = status.sources.get(&microphone) == Some(&SourceStatus::Running)
            && status.input_levels.get(&microphone) == Some(&AudioInputLevel::NoAudio);
        self.muted_since = muted.then(|| self.muted_since.unwrap_or(status.elapsed_seconds));
        let source = AudioSource::SystemAudio;
        let running = status.sources.get(&source) == Some(&SourceStatus::Running);
        let level = status.input_levels.get(&source).copied();
        if !running {
            // A pause is not silence.
            self.silent_since = None;
            return;
        }
        match level {
            Some(AudioInputLevel::Low | AudioInputLevel::Medium | AudioInputLevel::High) => {
                self.heard = true;
                self.silent_since = None;
            }
            _ => {
                self.silent_since.get_or_insert(status.elapsed_seconds);
            }
        }
    }

    /// Whether the microphone delivers nothing, not even the noise of a quiet
    /// room.
    pub(in crate::windows_app) fn microphone_silent(&self, status: &SessionStatusSlice) -> bool {
        self.muted_since
            .is_some_and(|since| status.elapsed_seconds >= since + Self::HICCUP)
    }

    pub(in crate::windows_app) fn asks(&self, status: &SessionStatusSlice) -> Option<CallAudio> {
        let silent = status.elapsed_seconds - self.silent_since?;
        let missing =
            status.input_levels.get(&AudioSource::SystemAudio) == Some(&AudioInputLevel::NoAudio);
        if self.heard {
            return (silent >= Self::LONG).then_some(CallAudio::Gone);
        }
        if missing {
            return Some(CallAudio::Missing);
        }
        (silent >= Self::PATIENCE).then_some(CallAudio::Silent)
    }
}

/// Words that were typed and sent. The field lets go of them, and takes them
/// back when the meeting refuses the request.
#[derive(Clone, Debug)]
pub(super) struct SentDraft {
    words: String,
    /// The session's refusal count when they were sent.
    refusals: u64,
}

impl LiveMeeting {
    /// Not a word of the call was written down.
    pub(in crate::windows_app) fn nothing_heard(&self) -> bool {
        self.transcript.segments.is_empty() && self.transcript.gaps.is_empty()
    }

    /// Neither words nor answers yet, so ending deletes nothing.
    pub(in crate::windows_app) fn nothing_to_keep(&self) -> bool {
        self.nothing_heard()
            && self
                .answer
                .presentation
                .displayed()
                .is_none_or(|answer| answer.text.trim().is_empty())
    }

    pub(in crate::windows_app) fn summary_state(&self) -> SummaryState {
        // Another answer may be on its way after the summary came.
        let writing = self.answer.controls.stop.is_some_and(|running| {
            self.view.request.as_ref().is_some_and(|asked| {
                asked.request == AnswerRequest::Quick(QuickAction::Summary)
                    && asked.answer.is_none_or(|answer| answer == running)
            })
        });
        let written = self.answer.written_summary.as_ref();
        SummaryState::of(SummaryFacts {
            written: written.map(|summary| summary.period.label()).as_deref(),
            seconds: self.elapsed(),
            writing,
            transcribes_only: !self.answers(),
            heard: !self.transcript.segments.is_empty(),
            listens: !self.saving && self.could_request_answer(),
            // The page has its own words for it.
            failed: self.view.asked_summary.then(String::new),
        })
    }

    /// The meeting's clock in whole seconds.
    pub(in crate::windows_app) fn elapsed(&self) -> u64 {
        self.status.elapsed_seconds.max(0.) as u64
    }

    /// Whether Write it now can run on the End page.
    fn can_write_summary(&self) -> bool {
        self.confirm_end && self.summary_state().can_write()
    }
}

/// How many answers and questions the page remembers.
const REMEMBERED: usize = 6;

impl MeetingView {
    pub(in crate::windows_app) fn show_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.selection = None;
        }
    }

    /// Notes when the newest answers were asked for, in seconds into the
    /// meeting. `before` is what the panel already showed.
    pub(in crate::windows_app) fn note_answers(
        &mut self,
        before: [Option<GenerationId>; 2],
        now: [Option<GenerationId>; 2],
        seconds: f64,
    ) {
        for id in now.into_iter().flatten() {
            if !before.contains(&Some(id)) && self.asked_at(id).is_none() {
                self.times.push((id, seconds));
                if self.times.len() > REMEMBERED {
                    self.times.remove(0);
                }
            }
        }
    }

    pub(in crate::windows_app) fn asked_at(&self, answer: GenerationId) -> Option<f64> {
        self.times
            .iter()
            .find(|(id, _)| *id == answer)
            .map(|(_, at)| *at)
    }

    /// Whether the other side's question was already sent from here.
    pub(in crate::windows_app) fn heard(&self, question: HeardQuestion) -> bool {
        self.heard.iter().any(|(heard, _)| *heard == question)
    }

    /// Whether these words were sent as a question of the other side.
    pub(in crate::windows_app) fn heard_words(&self, words: &str) -> bool {
        self.heard.iter().any(|(_, heard)| heard == words)
    }

    /// Whether `failed` sides were put aside. Another one that stops is news.
    pub(in crate::windows_app) fn went_on_without(&self, failed: &[AudioSource]) -> bool {
        !failed.is_empty() && self.put_aside == failed
    }

    pub(in crate::windows_app) fn just_copied(&self, what: Copied) -> bool {
        self.copied
            .is_some_and(|(copied, at)| copied == what && at.elapsed() < Copied::SAID_FOR)
    }

    /// Follows what the session says about the sides of the call.
    pub(in crate::windows_app) fn follow_sound(
        &mut self,
        status: &SessionStatusSlice,
        failed: &[AudioSource],
    ) {
        self.call.follow(status);
        if self.put_aside != failed && !self.put_aside.is_empty() {
            self.put_aside.clear();
        }
    }

    /// Takes back "too early" once it is no longer true: somebody finished a
    /// line, or a few seconds went by. Nothing failed, so nobody has to put
    /// it away. It stays long enough to be read, because a line often ends
    /// right after the request.
    pub(in crate::windows_app) fn note_refusal(
        &mut self,
        early: Option<NoticeKey>,
        lines: usize,
        at: f64,
    ) {
        const SECONDS: f64 = 8.;
        const READ: f64 = 3.;
        let Some(shown) = early else {
            self.refusal = None;
            return;
        };
        match &self.refusal {
            Some((refused, since, before)) if *refused == shown => {
                let told = at - since;
                if told >= SECONDS || (told >= READ && lines > *before) {
                    self.dismissed_notice = Some(shown);
                }
            }
            _ => self.refusal = Some((shown, at, lines)),
        }
    }

    pub(in crate::windows_app) fn typed(&mut self, words: String, refusals: u64) {
        self.sent = Some(SentDraft { words, refusals });
    }

    /// The words of a refused question, once. The meeting took it when an
    /// answer to those words started.
    pub(in crate::windows_app) fn refused_draft(
        &mut self,
        answer: &AnswerSlice,
        refusals: u64,
    ) -> Option<String> {
        let sent = self.sent.as_ref()?;
        if sent.refusals != refusals {
            return self.sent.take().map(|sent| sent.words);
        }
        let presentation = &answer.presentation;
        let taken = [presentation.displayed(), presentation.latest_replacement()]
            .into_iter()
            .flatten()
            .any(|answer| answer.question.text.trim() == sent.words.trim());
        if taken {
            self.sent = None;
        }
        None
    }
}

impl LiveMeeting {
    /// The view that is open. A meeting that only transcribes has one.
    pub(in crate::windows_app) fn tab(&self) -> Tab {
        if self.answers() {
            self.view.tab
        } else {
            Tab::Transcript
        }
    }

    /// What scrolls the open view.
    pub(in crate::windows_app) fn scroll(&self) -> &gpui::ScrollHandle {
        match self.tab() {
            Tab::Answer => &self.view.answer_scroll,
            Tab::Transcript => &self.panel_scroll,
        }
    }

    /// Whether this meeting answers at all.
    pub(in crate::windows_app) fn answers(&self) -> bool {
        self.has_answers && !self.transcription_only
    }

    /// Whether the answer is what a person looks at now: the sun stands for
    /// it.
    pub(in crate::windows_app) fn answer_on_screen(&self) -> bool {
        self.answers()
            && !self.confirm_end
            && !self.preferences_open
            && !self.setup_sheet_open()
            && (self.is_compact() || self.view.tab == Tab::Answer)
    }

    /// The sides of the call that stopped by themselves.
    pub(in crate::windows_app) fn failed_sources(&self) -> Vec<AudioSource> {
        AudioSource::ALL
            .into_iter()
            .filter(|source| {
                matches!(
                    self.status.sources.get(source),
                    Some(SourceStatus::Failed(_))
                )
            })
            .collect()
    }

    /// How much of the call was written down, for noticing that it goes on.
    pub(in crate::windows_app) fn said(&self) -> usize {
        self.transcript
            .segments
            .iter()
            .map(|segment| segment.text.len())
            .sum()
    }
}

impl SetupWindow {
    /// The running meeting whose expanded page takes a press now.
    fn meeting_page_mut(&mut self) -> Option<&mut LiveMeeting> {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.hint_shortcut_editor.is_some()
        {
            return None;
        }
        self.desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|live| !live.confirm_end && !live.saving)
    }

    pub(in crate::windows_app) fn show_meeting_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let Some(live) = self.meeting_page_mut().filter(|live| live.expanded) else {
            return;
        };
        live.view.show_tab(tab);
        if tab == Tab::Answer {
            live.view.unseen_answer = None;
        }
        cx.notify();
    }

    /// Runs a command of the page that was drawn for the state it names.
    pub(in crate::windows_app) fn meeting_step(
        &mut self,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            Step::ShowTab(tab) => self.show_meeting_tab(tab, cx),
            Step::ShowMessage(turn) => {
                if let Some(live) = self.meeting_page_mut() {
                    live.view.message = Some(turn);
                }
            }
            Step::GoOnWithout(sources) => {
                if let Some(live) = self.meeting_page_mut() {
                    if live.failed_sources() == sources {
                        live.view.put_aside = sources;
                    }
                }
            }
            Step::PutSilenceAside => {
                if let Some(live) = self.meeting_page_mut() {
                    live.view.silence_put_aside = true;
                }
            }
            Step::PutCaptureNoteAway => {
                if let Some(live) = self.meeting_page_mut() {
                    live.view.capture_note_read = true;
                }
            }
            Step::RetryAudio(sources, revision) => self.retry_audio(&sources, revision),
            Step::SaveAgain => {
                if self.meeting_page_mut().is_some() {
                    self.save_transcript(cx);
                }
            }
            Step::End => self.offer_end(window, cx),
            Step::PutFailureAway(answer) => {
                if let Some(live) = self.meeting_page_mut() {
                    live.view.failure_put_away = Some(answer);
                }
            }
            Step::OpenFix(fix) => cx.open_url(fix.url()),
            Step::AnswerThis(question) => self.answer_heard(question, cx),
            Step::AskAgain(answer) => self.ask_the_same(answer, cx),
            Step::ShowNewAnswer(pinned) => {
                self.perform_answer_action(AnswerAction::Unfreeze, pinned, cx)
            }
            Step::FollowUp => self.focus_question(window, cx),
            Step::ReadOn => {
                if let Some(live) = self.meeting_page_mut() {
                    // The last lines stay in sight after reading on.
                    let overlap = 3. * f32::from(window.rem_size());
                    live.view.lines.turn(&live.view.answer_scroll, overlap);
                }
            }
            Step::WriteSummary => self.write_summary(cx),
            Step::CopySelection(selection) => self.copy_selection(Some(selection), cx),
            Step::OpenTranscript => self.show_meeting_tab(Tab::Transcript, cx),
            Step::ReadAnswer => {
                self.expand_meeting(window, cx);
                self.show_meeting_tab(Tab::Answer, cx);
            }
            Step::PreviewAnswer(answer) => self.give_line(answer, LineOwner::Opened),
            Step::PutAnswerAway(answer) => self.give_line(answer, LineOwner::Words),
            Step::ManagePresentation => {
                self.expand_meeting(window, cx);
                self.open_presentation(cx);
            }
            Step::PutShortcutAway(issue) => {
                if let Some(live) = self.meeting_page_mut() {
                    live.view.shortcut_put_away = Some(issue);
                }
            }
        }
        cx.notify();
    }

    /// The strip shows the first words of `answer`, or the conversation again.
    fn give_line(&mut self, answer: GenerationId, owner: LineOwner) {
        if let Some(live) = self.meeting_page_mut().filter(|live| {
            live.answer.presentation.displayed().map(|shown| shown.id()) == Some(answer)
        }) {
            live.view.strip.owner = owner;
            live.view.unseen_answer = None;
        }
    }

    /// Asks for the summary from the End page, which stays open meanwhile.
    fn write_summary(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.actions.is_some() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| live.can_write_summary())
        {
            live.view.asked_summary = true;
            live.ask_quick_action(QuickAction::Summary, &desktop.runtime);
        }
        cx.notify();
    }

    fn retry_audio(&mut self, sources: &[AudioSource], revision: u64) {
        use freely_desktop::audio_actions::SourceAction;
        let Some(session) = self
            .meeting_page_mut()
            .filter(|live| live.failed_sources() == sources)
            .and_then(|live| live.status.session_id)
        else {
            return;
        };
        for source in sources {
            self.control_source(session, *source, SourceAction::Retry, revision);
        }
    }

    /// Asks what the other side asked last, while it is still the question
    /// the button was drawn for.
    fn answer_heard(&mut self, question: HeardQuestion, cx: &mut Context<Self>) {
        let Some(words) = self
            .answer_target()
            .and_then(|(live, _)| live.heard_question())
            .filter(|(_, asked)| *asked == question)
            .map(|(words, _)| words)
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if let Some(live) = desktop.meeting.as_mut() {
            if live.ask_question(&words, &desktop.runtime) {
                live.view.heard.push((question, words));
                if live.view.heard.len() > REMEMBERED {
                    live.view.heard.remove(0);
                }
            }
        }
        cx.notify();
    }

    /// Asks the same again after an answer was stopped or no longer holds.
    fn ask_the_same(&mut self, answer: GenerationId, cx: &mut Context<Self>) {
        let Some(request) = self
            .answer_target()
            .and_then(|(live, _)| live.same_request(answer))
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if let Some(live) = desktop.meeting.as_mut() {
            match request {
                AnswerRequest::Quick(action) => live.ask_quick_action(action, &desktop.runtime),
                AnswerRequest::Question(question) => {
                    live.ask_question(&question, &desktop.runtime);
                }
                AnswerRequest::Screen(_) | AnswerRequest::Detailed => {}
            }
        }
        cx.notify();
    }

    /// The speakers in the transcript's text have names in this language.
    fn speaks_russian(&self) -> bool {
        self.desktop.as_ref().is_some_and(|desktop| {
            desktop.settings.interface_language == InterfaceLanguage::Russian
        })
    }

    pub(in crate::windows_app) fn select_all_reading(&mut self, cx: &mut Context<Self>) {
        let russian = self.speaks_russian();
        if let Some(live) = self.meeting_page_mut() {
            let length = live.reading_text(russian).len();
            live.view.selection = Selection::all(length);
        }
        cx.notify();
    }

    /// Copies the selected words. `expected` is the selection a button was
    /// drawn for.
    pub(in crate::windows_app) fn copy_selection(
        &mut self,
        expected: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let russian = self.speaks_russian();
        let words = self.meeting_page_mut().and_then(|live| {
            let selection = live.view.selection.as_ref().filter(|selection| {
                selection.settled() && expected.is_none_or(|expected| expected == selection.id)
            })?;
            live.reading_text(russian)
                .get(selection.range())
                .map(str::to_owned)
        });
        if let Some(words) = words {
            cx.write_to_clipboard(ClipboardItem::new_string(words));
            self.note_copied(Copied::Selection, cx);
        }
    }

    /// Says for a moment that `what` was copied.
    pub(in crate::windows_app) fn note_copied(&mut self, what: Copied, cx: &mut Context<Self>) {
        let Some(live) = self.meeting_page_mut() else {
            return;
        };
        live.view.copied = Some((what, Instant::now()));
        cx.notify();
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Copied::SAID_FOR).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Puts the words of a refused question back into the empty field.
    pub(in crate::windows_app) fn return_draft(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        else {
            return;
        };
        let refusals = live.status.refusal_revision;
        let Some(words) = live.view.refused_draft(&live.answer, refusals) else {
            return;
        };
        if let Some(question) = &live.question {
            question.input.update(cx, |field, cx| {
                // Words typed since then win over them.
                if field.value().is_empty() && !field.composing() {
                    field.set(words, cx);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::AnswerLifecycle;

    #[test]
    fn a_written_summary_stays_and_a_newer_one_can_be_written_when_the_call_goes_on() {
        use crate::windows_app::{surface_fixture::meeting_state, MeetingFile};
        use freely_app::WrittenSummary;
        use freely_core::MeetingPeriod;
        let mut live = meeting_state(true);
        live.confirm_end = true;
        assert_eq!(live.summary_state(), SummaryState::Missing);
        let [end, lookback] = [600, 300].map(Duration::from_secs);
        let summary = |later: u64| {
            Some(std::sync::Arc::new(WrittenSummary {
                generation: GenerationId::new(),
                period: MeetingPeriod::trailing(end + Duration::from_secs(later), lookback),
                text: "Ship on Friday.".into(),
            }))
        };
        // The answer on screen is another one, and the summary is there.
        live.answer.written_summary = summary(120);
        assert_eq!(live.status.elapsed_seconds, 768.);
        let written = SummaryState::Written("07:00–12:00".into());
        assert_eq!(live.summary_state(), written);
        assert!(!live.can_write_summary() && live.can_export(MeetingFile::TranscriptAndSummary));
        // It ends minutes ago.
        live.answer.written_summary = summary(0);
        assert_eq!(
            live.summary_state(),
            SummaryState::Older("05:00–10:00".into())
        );
        assert!(live.can_write_summary());
        // The newer one is on its way, and the older one can still be saved.
        let running = GenerationId::new();
        live.view.note_request(
            AnswerRequest::Quick(QuickAction::Summary),
            live.answer_ids(),
            0,
        );
        live.view.asked_summary = true;
        live.view.bind_request([Some(running), None], false);
        live.answer.controls.stop = Some(running);
        assert_eq!(live.summary_state(), SummaryState::Writing);
        assert!(live.can_export(MeetingFile::Summary));
        // An answer that starts by itself is not the summary.
        live.answer.controls.stop = Some(GenerationId::new());
        assert!(matches!(live.summary_state(), SummaryState::Failed(_)));
        live.answer.controls.stop = None;
        assert!(matches!(live.summary_state(), SummaryState::Failed(_)));
        assert!(live.can_write_summary());
        // Nobody listens any more, so it is what there is.
        live.status.phase = freely_core::SessionPhase::Idle;
        assert_eq!(
            live.summary_state(),
            SummaryState::Written("05:00–10:00".into())
        );
        live.answer.written_summary = None;
        assert!(matches!(
            live.summary_state(),
            SummaryState::Unavailable(..)
        ));
    }

    #[test]
    fn a_new_serious_message_shows_before_the_one_that_was_turned_to() {
        let (shown, next) = MessageTurn::of(&["reply", "privacy"], None).unwrap();
        assert_eq!(shown, 0);
        let (shown, back) = MessageTurn::of(&["reply", "privacy"], Some(next)).unwrap();
        assert_eq!(shown, 1);
        assert_eq!(
            MessageTurn::of(&["reply", "privacy"], Some(back))
                .unwrap()
                .0,
            0
        );
        // Something more serious comes first, and one that is gone gives its
        // turn to the first.
        assert_eq!(
            MessageTurn::of(&["stopped", "reply", "privacy"], Some(next))
                .unwrap()
                .0,
            0
        );
        assert_eq!(MessageTurn::of(&["reply"], Some(next)).unwrap().0, 0);
        assert!(MessageTurn::of(&[], Some(next)).is_none());
    }

    #[test]
    fn only_answers_that_appear_while_watching_get_a_time() {
        let mut view = MeetingView::default();
        let ids: Vec<_> = (0..9).map(|_| GenerationId::new()).collect();
        // A panel that opens on an answer cannot know when it was asked.
        view.note_answers([None, Some(ids[0])], [None, Some(ids[0])], 40.);
        assert_eq!(view.asked_at(ids[0]), None);
        for (at, pair) in ids.windows(2).enumerate() {
            let seconds = at as f64;
            view.note_answers(
                [None, Some(pair[0])],
                [Some(pair[1]), Some(pair[0])],
                seconds,
            );
            view.note_answers([None, Some(pair[0])], [None, Some(pair[1])], 99.);
            assert_eq!(view.asked_at(pair[1]), Some(seconds));
        }
        assert_eq!(view.times.len(), REMEMBERED);
        assert_eq!(view.asked_at(ids[1]), None);
    }

    fn status(seconds: f64, source: SourceStatus, level: AudioInputLevel) -> SessionStatusSlice {
        SessionStatusSlice {
            elapsed_seconds: seconds,
            sources: [(AudioSource::SystemAudio, source)].into(),
            input_levels: [(AudioSource::SystemAudio, level)].into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_quiet_call_is_asked_about_only_after_a_while() {
        use AudioInputLevel::{Medium, NoAudio, Quiet};
        let mut call = CallSound::default();
        let mut at = |seconds, source, level| {
            let status = status(seconds, source, level);
            call.follow(&status);
            call.asks(&status)
        };
        assert_eq!(at(1., SourceStatus::Running, Quiet), None);
        assert_eq!(
            at(2., SourceStatus::Running, NoAudio),
            Some(CallAudio::Missing)
        );
        assert_eq!(at(20., SourceStatus::Running, Quiet), None);
        assert_eq!(
            at(22., SourceStatus::Running, Quiet),
            Some(CallAudio::Silent)
        );
        // Once it was heard, a pause between words is nothing to speak of.
        assert_eq!(at(30., SourceStatus::Running, Medium), None);
        assert_eq!(at(80., SourceStatus::Running, Quiet), None);
        assert_eq!(at(139., SourceStatus::Running, NoAudio), None);
        assert_eq!(
            at(141., SourceStatus::Running, Quiet),
            Some(CallAudio::Gone)
        );
        // A side that is off is not silent, and the wait starts anew.
        assert_eq!(at(150., SourceStatus::Paused, Quiet), None);
        assert_eq!(at(160., SourceStatus::Running, Quiet), None);
    }

    #[test]
    fn a_finished_answer_gives_the_strip_back_when_the_talk_goes_on() {
        use freely_core::{
            GenerationIdentity, QuestionId, QuestionState, QuestionTrigger, SessionEpoch,
        };
        let question = QuestionState {
            id: QuestionId::new(),
            revision: 1,
            supporting_turn_ids: Vec::new(),
            text: "Why?".into(),
            trigger_reason: QuestionTrigger::Manual,
            related_prior_question: None,
            antecedent: None,
            source: None,
        };
        let begin = |answer: &mut AnswerSlice| {
            let identity = GenerationIdentity {
                session_epoch: SessionEpoch::new(1),
                generation_id: GenerationId::new(),
                question_id: question.id,
                question_revision: 1,
            };
            answer.presentation.begin(identity, question.clone());
            answer.presentation.append("Because.", identity);
            identity
        };
        let mut answer = AnswerSlice::default();
        let mut strip = StripAnswer::default();
        // An answer that started by itself only leaves its mark.
        let first = begin(&mut answer);
        strip.follow(&answer, 100, 10.);
        assert_eq!(strip.owner, LineOwner::Words);
        answer
            .presentation
            .finish(first, AnswerLifecycle::Completed, None, None);
        strip.follow(&answer, 100, 12.);
        // One that was asked for has the line, also while it is written.
        strip.expect(true);
        strip.follow(&answer, 120, 14.);
        assert_eq!(strip.owner, LineOwner::Words, "there is no answer yet");
        let automatic = begin(&mut answer);
        answer.controls.automatic = true;
        strip.follow(&answer, 130, 14.5);
        assert_eq!(strip.owner, LineOwner::Words, "nobody asked for this one");
        answer
            .presentation
            .finish(automatic, AnswerLifecycle::Interrupted, None, None);
        answer.controls.automatic = false;
        let second = begin(&mut answer);
        answer.controls.stop = Some(second.generation_id);
        strip.follow(&answer, 140, 15.);
        strip.follow(&answer, 900, 60.);
        assert_eq!(strip.owner, LineOwner::Answer, "it is still being written");
        answer
            .presentation
            .finish(second, AnswerLifecycle::Completed, None, None);
        answer.controls.stop = None;
        strip.follow(&answer, 900, 61.);
        strip.follow(&answer, 950, 64.);
        assert_eq!(strip.owner, LineOwner::Answer, "people need time to read");
        strip.follow(&answer, 900, 90.);
        assert_eq!(strip.owner, LineOwner::Answer, "nobody has said more");
        strip.follow(&answer, 990, 91.);
        assert_eq!(strip.owner, LineOwner::Words);
        // Opened from its mark, it stays until it is closed.
        strip.owner = LineOwner::Opened;
        strip.follow(&answer, 2000, 200.);
        assert_eq!(strip.owner, LineOwner::Opened);
        // A strip that opens over an old answer shows the conversation.
        strip.collapse(true, 200.);
        assert_eq!(strip.owner, LineOwner::Words);
        strip.collapse(true, 62.);
        assert_eq!(strip.owner, LineOwner::Answer);
        strip.collapse(false, 62.);
        assert_eq!(strip.owner, LineOwner::Words);
    }

    #[test]
    fn too_early_is_taken_back_once_it_is_no_longer_true() {
        let mut view = MeetingView::default();
        let early = || Some(("Too early".to_owned(), 1));
        view.note_refusal(early(), 4, 10.);
        view.note_refusal(early(), 5, 12.);
        assert_eq!(view.dismissed_notice, None, "nobody has read it yet");
        view.note_refusal(early(), 5, 13.);
        assert_eq!(view.dismissed_notice, early());
        // Asked again too early, it shows again, and leaves by itself.
        let again = || Some(("Too early".to_owned(), 2));
        view.note_refusal(again(), 5, 20.);
        view.note_refusal(again(), 5, 27.);
        assert_eq!(view.dismissed_notice, early());
        view.note_refusal(again(), 5, 28.);
        assert_eq!(view.dismissed_notice, again());
    }

    #[test]
    fn a_refused_question_comes_back_once_and_a_taken_one_never() {
        let answer = AnswerSlice::default();
        let mut view = MeetingView::default();
        view.typed("How much?".into(), 3);
        assert_eq!(view.refused_draft(&answer, 3), None);
        assert_eq!(view.refused_draft(&answer, 4).as_deref(), Some("How much?"));
        assert_eq!(view.refused_draft(&answer, 5), None);
    }
}
