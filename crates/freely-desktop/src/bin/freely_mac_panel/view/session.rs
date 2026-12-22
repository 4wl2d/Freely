//! Commands allowed by the current session snapshot and route. A command
//! identity must not change merely because the microphone level changed.
use super::PanelView;
use crate::native::meeting_accessibility::{
    AnswerControl, MeetingAudioControl, MeetingAudioRetryControl,
};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::meeting_export::MOST_ENTRIES;
use freely_mac_host::protocol::{
    AnswerControls, AnswerGenerationId, AnswerRetry, MeetingAudioAction, MeetingAudioSource,
    MeetingQuickAction, PresentationPhase, PresentationStatus, Route, ScreenContextRoute,
    SessionSnapshot, SessionStatus,
};
use gpui::{px, ScrollHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Panel-only meeting commands. Each one is rechecked by the runtime against
/// the current view before it has any effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeetingUiAction {
    /// Open the macOS privacy pane for a source that failed.
    OpenPrivacySettings(MeetingAudioSource),
    /// Show the inline confirmation before cloud speech stops for good.
    ReviewStopCloudAudio,
    CancelStopCloudAudio,
    /// Ask again for the request behind the displayed answer.
    RequestUpdatedAnswer(AnswerGenerationId),
    DismissDraftFeedback,
    /// Put the note about what privacy cannot promise away.
    DismissCaptureNote,
    /// Close the message for the error it was drawn with, named by
    /// `error_key`. A retained button never closes a newer error, even one
    /// with the same words.
    DismissError(u64),
    /// Go on without the sides of the call that stopped, named by the retry
    /// revision they were drawn with.
    GoOnWithoutStopped(u64),
    /// Give the strip's line back to the newest words while the call itself is
    /// not heard.
    PutSilenceAside,
    /// Show another of the messages that wait behind the first one.
    ShowMessage(MessageTurn),
    /// Open the end choices from a banner that has no other way forward.
    ReviewEnd,
    /// Expand the strip on the answer whose first words it shows.
    ReadAnswer,
    /// Expand the strip on what others see of this Mac.
    ManagePresentation,
}

/// One session error as drawn: its words and the host's refusal count,
/// and for a failed answer, that answer. A new refusal, or another answer
/// failing with the same words, is a different error.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShownError {
    error: String,
    refusals: u64,
    answer: Option<AnswerGenerationId>,
}

impl ShownError {
    pub(crate) fn of(session: &SessionSnapshot) -> Option<Self> {
        let answer = matches!(session_problem(session), Some(SessionProblem::Answer(_)))
            .then_some(session.answer_controls.displayed)
            .flatten();
        Some(Self {
            error: match reply_problem(session)? {
                SessionProblem::Answer(error) => error.to_owned(),
                _ => session.error.clone()?.to_string(),
            },
            refusals: session.refusal_revision,
            answer,
        })
    }
}

/// A stable name for one session error, so a dismissal stays bound to it.
pub(crate) fn error_key(session: &SessionSnapshot) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    ShownError::of(session).hash(&mut hasher);
    hasher.finish()
}

impl MeetingUiAction {
    pub(crate) fn privacy_url(source: MeetingAudioSource) -> &'static str {
        match source {
            MeetingAudioSource::Microphone => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
            }
            MeetingAudioSource::SystemAudio => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
        }
    }
}

/// One message stands under the composer and the others wait behind it. A
/// turn is another one that the person looked up, and it lasts as long as the
/// message it was reached from is still the most serious one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MessageTurn {
    pub(super) first: &'static str,
    pub(super) shown: &'static str,
}

/// What the user asked for, kept only in this panel and only for the live
/// meeting, so the answer card can say what it answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AnswerRequest {
    Question(String),
    /// A question about one approved picture. It cannot be asked again
    /// without another one.
    Screen(String),
    Quick(MeetingQuickAction),
    Detailed,
}

/// A request that has not produced a generation yet.
struct Pending {
    request: AnswerRequest,
    sent: SentAt,
}

/// What the host had shown when a request went to it.
#[derive(Clone, Copy)]
pub(super) struct SentAt {
    generations: [Option<AnswerGenerationId>; 2],
    refusals: u64,
}

/// What the host did with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Receipt {
    Waiting,
    /// This answer was started for it.
    Taken(AnswerGenerationId),
    Refused,
}

impl SentAt {
    pub(super) fn now(session: &SessionSnapshot) -> Self {
        let controls = &session.answer_controls;
        Self {
            generations: [controls.stop, controls.displayed],
            refusals: session.refusal_revision,
        }
    }

    /// An automatic answer can start at the same moment, and it is no
    /// receipt. A refusal changes the host's count, even when its words
    /// repeat the error already shown.
    pub(super) fn receipt(&self, session: &SessionSnapshot) -> Receipt {
        let controls = &session.answer_controls;
        [controls.stop, controls.displayed]
            .into_iter()
            .flatten()
            .find(|id| !controls.automatic && !self.generations.contains(&Some(*id)))
            .map_or(
                if session.refusal_revision == self.refusals {
                    Receipt::Waiting
                } else {
                    Receipt::Refused
                },
                Receipt::Taken,
            )
    }
}

/// What has the strip's one line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StripLineOwner {
    /// The conversation. An answer only leaves its mark beside the words.
    #[default]
    Words,
    /// The answer that somebody asked for, until the conversation goes on.
    Answer,
    /// An answer that was opened from its mark. It stays until it is closed.
    Opened,
}

/// Seconds of the meeting clock that the strip leaves a finished answer on
/// its line before new words of the call take it back.
const READING: u64 = 8;

/// How many lines of the transcript no longer change.
fn finished_lines(session: &SessionSnapshot) -> usize {
    use freely_mac_host::protocol::TranscriptDetail::Final;
    let finished = |line: &&freely_mac_host::protocol::TranscriptLine| {
        line.timing.is_some_and(|timing| timing.detail == Final)
    };
    session.transcript.iter().filter(finished).count()
}

/// Transient state of the expanded meeting body.
#[derive(Default)]
pub(crate) struct MeetingUi {
    /// Ask was pressed with an empty draft.
    pub(crate) draft_feedback: bool,
    /// The session error the user closed. A different error shows again,
    /// and so does the same refusal of a later request.
    pub(crate) dismissed_error: Option<ShownError>,
    pub(crate) confirm_stop_cloud: bool,
    /// Where that question stands on a page too low for all of it.
    pub(crate) stop_cloud_scroll: ScrollHandle,
    /// That question was asked from the strip, which comes back after it.
    pub(crate) stop_from_strip: bool,
    /// The note about what privacy cannot promise was put away. Turning
    /// privacy on again brings it back.
    pub(crate) capture_note_read: bool,
    /// The stopped sides of the call that the person goes on without.
    pub(super) went_on_without: Vec<MeetingAudioSource>,
    /// The strip said that the call is not heard, and gave its line back.
    pub(crate) silence_put_aside: bool,
    /// The message that was looked up behind the first one.
    pub(crate) message: Option<MessageTurn>,
    /// A request that came too early, with the meeting clock and the finished
    /// lines at that moment.
    refusal: Option<(ShownError, u64, usize)>,
    /// The newest answer, also behind a pinned one.
    newest: Option<AnswerGenerationId>,
    /// When the answer that was being written came to its end. Stop turns
    /// into another button then, under a pointer that may be on its way.
    stop_left: Option<Instant>,
    pub(crate) line: StripLineOwner,
    /// Freely was told to end this meeting.
    pub(crate) ended: bool,
    /// An answer arrived while the answer was not on screen: the Transcript
    /// or a sheet in its place. The Answer tab is marked until the answer
    /// shows.
    pub(crate) unseen_answer: bool,
    /// The meeting clock when the displayed answer was finished, so the
    /// strip gives it a moment before the conversation goes on.
    pub(crate) answer_finished: Option<u64>,
    /// How many answers this meeting got. Failed ones are not among them.
    pub(crate) answers: usize,
    pending: Option<Pending>,
    requests: Vec<(AnswerGenerationId, AnswerRequest)>,
}

impl MeetingUi {
    const REMEMBERED: usize = 6;
    /// Seconds it takes to read a short message.
    const READ: u64 = 3;

    pub(crate) fn requested(&mut self, request: AnswerRequest, session: &SessionSnapshot) {
        self.draft_feedback = false;
        self.pending = Some(Pending {
            request,
            sent: SentAt::now(session),
        });
    }

    /// A question that was typed outside the panel. The host names it for
    /// the panel's own questions too, which it already knows.
    pub(crate) fn asked_elsewhere(&mut self, question: String, session: &SessionSnapshot) {
        let request = AnswerRequest::Question(question);
        if self
            .pending
            .as_ref()
            .is_none_or(|own| own.request != request)
        {
            self.requested(request, session);
        }
    }

    /// Whether the message for the current session error was closed. Another
    /// answer failing with the same words shows again. The same failure
    /// read without its answer stays closed, for example while a newer
    /// answer starts behind a frozen one that failed.
    pub(crate) fn error_dismissed(&self, session: &SessionSnapshot) -> bool {
        let (Some(closed), Some(shown)) = (self.dismissed_error.as_ref(), ShownError::of(session))
        else {
            return false;
        };
        closed.error == shown.error
            && closed.refusals == shown.refusals
            && (shown.answer.is_none() || closed.answer == shown.answer)
    }

    /// Whether the summary the person asked for is on its way.
    pub(crate) fn writing_summary(&self, session: &SessionSnapshot) -> bool {
        const SUMMARY: AnswerRequest = AnswerRequest::Quick(MeetingQuickAction::Summary);
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.request == SUMMARY)
            || session
                .answer_controls
                .stop
                .is_some_and(|generation| self.request_for(generation) == Some(&SUMMARY))
    }

    /// Takes back "too early" once it is no longer true: somebody finished a
    /// line, or a few seconds went by. Nothing failed, so nobody has to put
    /// it away. It stays long enough to be read, because a line often ends
    /// right after the request.
    fn note_refusal(&mut self, next: &SessionSnapshot) {
        const SECONDS: u64 = 8;
        let early = matches!(
            reply_problem(next),
            Some(SessionProblem::NotEnoughContext | SessionProblem::NeedsQuestion)
        );
        let shown = ShownError::of(next);
        if shown.is_none() {
            self.dismissed_error = None;
        }
        let Some(shown) = shown.filter(|_| early) else {
            self.refusal = None;
            return;
        };
        let lines = finished_lines(next);
        match &self.refusal {
            Some((refused, at, before)) if *refused == shown => {
                let told = next.elapsed_seconds.saturating_sub(*at);
                if told >= SECONDS || (told >= Self::READ && lines > *before) {
                    self.dismissed_error = Some(shown);
                }
            }
            _ => self.refusal = Some((shown, next.elapsed_seconds, lines)),
        }
    }

    /// Whether "too early" stood long enough to be read. The strip has one
    /// line, and the words of the call need it back.
    pub(super) fn refusal_read(&self, session: &SessionSnapshot) -> bool {
        self.refusal
            .as_ref()
            .is_some_and(|(_, at, _)| session.elapsed_seconds.saturating_sub(*at) >= Self::READ)
    }

    /// Gives the strip's line to the answer that somebody asked for, and
    /// back to the conversation when it goes on. `spoken` says that the
    /// transcript has new words.
    fn note_line(&mut self, previous: &AnswerControls, next: &SessionSnapshot, spoken: bool) {
        let controls = &next.answer_controls;
        let newest = controls
            .stop
            .or(controls.displayed.filter(|_| !controls.frozen));
        if newest.is_some() && newest != self.newest {
            self.newest = newest;
            self.line = if controls.automatic {
                StripLineOwner::Words
            } else {
                StripLineOwner::Answer
            };
        }
        if previous.stop.is_some() && controls.stop.is_none() {
            self.stop_left = Some(Instant::now());
        }
        let read = self
            .answer_finished
            .is_none_or(|at| next.elapsed_seconds >= at + READING);
        if self.line == StripLineOwner::Answer && controls.stop.is_none() && read && spoken {
            self.line = StripLineOwner::Words;
        }
    }

    /// Whether Stop was in its place a moment ago.
    pub(super) fn stop_just_left(&self) -> bool {
        self.stop_left
            .is_some_and(|left| left.elapsed() < Duration::from_millis(500))
    }

    pub(super) fn newest(&self) -> Option<AnswerGenerationId> {
        self.newest
    }

    fn forget_pending(&mut self) {
        self.pending = None;
    }

    pub(crate) fn request_for(&self, generation: AnswerGenerationId) -> Option<&AnswerRequest> {
        self.requests
            .iter()
            .rev()
            .find(|(id, _)| *id == generation)
            .map(|(_, request)| request)
    }

    /// Bind a pending request to the first generation that appears after it.
    /// A refusal changes the host's refusal count instead and retires the
    /// request, so an unrelated automatic answer never inherits its title,
    /// even when the refusal repeats the error already shown. A source
    /// failure is not a refusal and leaves the request waiting.
    fn observe(&mut self, snapshot: &SessionSnapshot) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        match pending.sent.receipt(snapshot) {
            Receipt::Waiting => self.pending = Some(pending),
            Receipt::Refused => {}
            Receipt::Taken(generation) => {
                self.requests.push((generation, pending.request));
                if self.requests.len() > Self::REMEMBERED {
                    self.requests.remove(0);
                }
            }
        }
    }

    /// Note when the answer being written is done. One that failed or was
    /// stopped before its first words did not arrive.
    fn note_finished(&mut self, previous: &AnswerControls, next: &SessionSnapshot) {
        let controls = &next.answer_controls;
        let failed = matches!(reply_problem(next), Some(SessionProblem::Answer(_)));
        if controls.stop.is_some() || controls.displayed.is_none() {
            self.answer_finished = None;
        } else if previous.stop.is_some()
            && previous.stop == controls.displayed
            && !next.answer.trim().is_empty()
            && !failed
        {
            self.answer_finished = Some(next.elapsed_seconds);
            self.answers += 1;
        } else if controls.frozen
            && !failed
            && previous
                .stop
                .is_some_and(|written| Some(written) != controls.displayed)
        {
            // It was written behind a pinned answer.
            self.answers += 1;
        }
    }

    /// Note answers that arrive while the answer is not on screen: an
    /// automatic answer, or one asked for while a sheet stays open.
    fn note_arrivals(&mut self, previous: &AnswerControls, next: &AnswerControls, hidden: bool) {
        let fresh = [next.stop, next.displayed]
            .into_iter()
            .flatten()
            .any(|id| ![previous.stop, previous.displayed].contains(&Some(id)));
        if fresh && hidden {
            self.unseen_answer = true;
        }
    }
}

/// How the body presents the current session error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionProblem<'a> {
    /// Sleep or screen lock paused capture. The flag is authoritative.
    SystemPause,
    /// One audio source failed, with the reason the host gave.
    Source(MeetingAudioSource, &'a str),
    /// The answer request failed. The answer card owns this message.
    Answer(&'a str),
    /// The answer request could not start yet. Not a failure.
    NotEnoughContext,
    NeedsQuestion,
    Other(&'a str),
}

pub(crate) fn session_problem(session: &SessionSnapshot) -> Option<SessionProblem<'_>> {
    if session.system_paused && session.status == SessionStatus::Paused {
        return Some(SessionProblem::SystemPause);
    }
    let error = session.error.as_deref()?.trim();
    if error.is_empty() {
        return None;
    }
    for (prefix, source) in [
        ("Local microphone: ", MeetingAudioSource::Microphone),
        ("Meeting audio: ", MeetingAudioSource::SystemAudio),
    ] {
        if let Some(reason) = error.strip_prefix(prefix) {
            return Some(SessionProblem::Source(source, reason));
        }
    }
    let status = session.generation_status.as_str();
    if !status.is_empty()
        && status != "Idle"
        && (error == status
            || error
                .strip_suffix(status)
                .is_some_and(|prefix| prefix.ends_with('\n')))
    {
        return Some(SessionProblem::Answer(error));
    }
    Some(match error {
        "There is not enough finalized conversation for this action yet." => {
            SessionProblem::NotEnoughContext
        }
        "Type a question or wait for conversation context." => SessionProblem::NeedsQuestion,
        _ => SessionProblem::Other(error),
    })
}

/// What became of the last request, if it got no answer. The session names
/// one problem at a time and a stopped side of the call goes first, and the
/// answer on screen may be a pinned one, so a failure is read from the
/// status of the newest request as well.
pub(crate) fn reply_problem(session: &SessionSnapshot) -> Option<SessionProblem<'_>> {
    let problem = session_problem(session);
    match problem {
        Some(SessionProblem::SystemPause) => None,
        Some(SessionProblem::Source(..)) => failed_status(session),
        None if session.answer_controls.frozen => failed_status(session),
        problem => problem,
    }
}

fn failed_status(session: &SessionSnapshot) -> Option<SessionProblem<'_>> {
    use super::reading::{newest_state, AnswerState};
    let state = newest_state(session, freely_mac_host::protocol::MeetingLanguage::English);
    matches!(state, Some(AnswerState::Failed(_)))
        .then_some(SessionProblem::Answer(session.generation_status.as_str()))
}

impl PanelView {
    pub(crate) fn screen_context_route(&self) -> Option<&ScreenContextRoute> {
        if self.session_running
            && !self.session.transcription_only
            && self.end_confirmation.is_none()
        {
            self.session.screen_context.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn can_quick_actions(&self) -> bool {
        self.session_running
            && !self.session.transcription_only
            && self.preparation.is_some()
            && self.session.accepts_questions()
            && self.end_confirmation.is_none()
            && !self.screen_picker.blocks_questions()
    }

    pub(crate) fn question_session(&self) -> Option<Uuid> {
        self.session
            .active_session_id()
            .and_then(|id| id.parse().ok())
    }

    pub(crate) fn can_submit_draft(&self, session: Option<Uuid>) -> bool {
        self.session_running
            && !self.session.transcription_only
            && !self.compact_meeting
            && self.end_confirmation.is_none()
            && !self.screen_picker.blocks_questions()
            && (self.preparation.is_none() || session.is_some())
            && self.session.accepts_questions()
            && session == self.question_session()
    }

    pub(crate) fn can_collapse_meeting(&self) -> bool {
        self.session_running
            && self.preparation.is_some()
            && self.end_confirmation.is_none()
            && !self.diagnostics_in_progress()
            && !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
    }

    pub(crate) fn meeting_audio_control(
        &self,
        action: MeetingAudioAction,
    ) -> Option<MeetingAudioControl> {
        // The compact strip offers the same source toggles. The control
        // records the layout, so a button retained from the other layout
        // cannot act after a switch.
        if !self.session_running
            || (action != MeetingAudioAction::RevokeCloudSpeech && !self.can_collapse_meeting())
        {
            return None;
        }
        Some(MeetingAudioControl {
            session: action.session_id(&self.session)?.parse().ok()?,
            action,
            revision: self.meeting_audio_revision,
            power_revision: if action == MeetingAudioAction::RevokeCloudSpeech {
                0
            } else {
                self.session.power_revision
            },
            compact: self.compact_meeting,
        })
    }

    pub(crate) fn meeting_audio_retry_control(
        &self,
        source: MeetingAudioSource,
    ) -> Option<MeetingAudioRetryControl> {
        if !self.session_running
            || self.preparation.is_none()
            || self.end_confirmation.is_some()
            || self.diagnostics_in_progress()
            || self.screen_picker.is_open()
        {
            return None;
        }
        let session_id = self.session.active_session_id()?;
        self.session
            .audio_source_retries
            .iter()
            .find(|retry| retry.source == source && retry.session_id == session_id)?;
        Some(MeetingAudioRetryControl {
            session: session_id.parse().ok()?,
            source,
            revision: self.audio_retry_revision,
        })
    }

    pub(super) fn can_control_answer(&self) -> bool {
        // The strip has no tabs, so its Stop follows the answer alone.
        (self.compact_meeting || matches!(self.route, Route::Answer)) && self.answers_in_reach()
    }

    fn answers_in_reach(&self) -> bool {
        self.session_running
            && self.session.status.is_active()
            && !self.session.transcription_only
            && self.end_confirmation.is_none()
            && !self.presentation_picker.is_open()
            && !self.screen_picker.blocks_questions()
    }

    pub(crate) fn can_stop_answer(&self, generation: AnswerGenerationId) -> bool {
        self.can_control_answer() && self.session.answer_controls.stop == Some(generation)
    }

    pub(crate) fn answer_control(&self, action: AnswerAction) -> Option<AnswerControl> {
        if !self.can_control_answer()
            // The strip offers only Copy.
            || (self.compact_meeting && action != AnswerAction::Copy)
            || self.diagnostics_in_progress()
            || self.screen_picker.is_open()
            || (action == AnswerAction::Clear && self.session.answer_controls.stop.is_some())
            // Copying hears and sends nothing, so a pause does not stop it.
            || (action != AnswerAction::Copy
                && (self.session.system_paused || self.session.is_paused()))
        {
            return None;
        }
        let controls = self.session.answer_controls;
        let generation = controls.displayed?;
        action
            .available(&self.session.answer, controls.frozen, controls.can_detail)
            .then_some(AnswerControl::Displayed(action, generation))
    }

    /// Also from the Transcript, where a message says that the answer failed.
    pub(crate) fn can_retry_answer(&self, retry: AnswerRetry) -> bool {
        self.answers_in_reach()
            && !self.session.answer_controls.frozen
            && self.session.accepts_questions()
            && self.session.answer_controls.retry == Some(retry)
            && (!matches!(retry, AnswerRetry::Screen(_)) || self.screen_context_route().is_some())
    }

    pub(crate) fn presentation_status(&self) -> Option<&PresentationStatus> {
        if self.session_running && self.end_confirmation.is_none() {
            self.session.presentation.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn presentation_answer_id(&self) -> Option<&str> {
        if !matches!(self.route, Route::Answer)
            || self.screen_picker.is_open()
            || self.session.answer.trim().is_empty()
        {
            return None;
        }
        self.presentation_status()
            .filter(|status| status.phase == PresentationPhase::Live)
            .and_then(|status| status.current_answer_id.as_deref())
    }

    /// Show the Answer tab for a request the user just made, in the panel
    /// or from outside it. An open screen or Presentation sheet keeps the
    /// choice the user is making; the Answer tab is marked when the answer
    /// arrives instead. Meetings that only transcribe have no answers and
    /// keep their Transcript.
    pub(crate) fn show_requested_answer(&mut self) {
        if self.session_running
            && !self.session.transcription_only
            && !self.screen_picker.is_open()
            && !self.presentation_picker.is_open()
        {
            // The strip gives its line to the new answer once there is one,
            // so the last answer never stands in for it.
            let line = self.meeting_ui.line;
            self.select_route(Route::Answer);
            self.meeting_ui.line = line;
        }
    }

    /// The strip starts with the answer that is being read, unless that was
    /// a while ago: then the call goes on without it.
    pub(crate) fn note_collapse(&mut self) {
        let written = self.session.answer_controls.stop.is_some()
            || self
                .meeting_ui
                .answer_finished
                .is_some_and(|at| self.session.elapsed_seconds < at + READING);
        self.meeting_ui.line = if written && self.answer_tab_selected() {
            StripLineOwner::Answer
        } else {
            StripLineOwner::Words
        };
    }

    /// Clear the new-answer mark once the answer is on screen, for example
    /// after a sheet closes.
    pub(crate) fn note_answer_seen(&mut self) {
        if self.reads_answer() {
            self.meeting_ui.unseen_answer = false;
        }
    }

    /// Whether the answer is what the panel shows now.
    fn reads_answer(&self) -> bool {
        self.answer_tab_selected()
            && (!self.compact_meeting || self.meeting_ui.line != StripLineOwner::Words)
    }

    /// The stop-sending-audio question is drawn in the meeting body, which
    /// the end choices replace.
    pub(crate) fn can_review_stop_cloud_audio(&self) -> bool {
        self.end_confirmation.is_none()
            && self
                .meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech)
                .is_some()
    }

    /// Whether the stop-sending-audio question is on screen.
    pub(crate) fn stop_cloud_question_shown(&self) -> bool {
        self.meeting_ui.confirm_stop_cloud
            && !self.compact_meeting
            && self.can_review_stop_cloud_audio()
    }

    pub(crate) fn note_answer_request(&mut self, request: Option<AnswerRequest>) {
        match request {
            Some(request) => self.meeting_ui.requested(request, &self.session),
            None => self.meeting_ui.forget_pending(),
        }
    }

    pub(crate) fn answer_request(&self, generation: AnswerGenerationId) -> Option<&AnswerRequest> {
        self.meeting_ui.request_for(generation)
    }

    /// Sources whose failure the body explains, in display order.
    pub(crate) fn failed_sources(&self) -> Vec<MeetingAudioSource> {
        let Some(id) = self.session.active_session_id() else {
            return Vec::new();
        };
        let failed_now = session_problem(&self.session).and_then(|problem| match problem {
            SessionProblem::Source(source, _) => Some(source),
            _ => None,
        });
        [
            MeetingAudioSource::Microphone,
            MeetingAudioSource::SystemAudio,
        ]
        .into_iter()
        .filter(|source| {
            failed_now == Some(*source)
                || self
                    .session
                    .audio_source_retries
                    .iter()
                    .any(|retry| retry.session_id == id && retry.source == *source)
        })
        .collect()
    }

    /// The privacy pane is offered beside a failed source, or for meeting
    /// audio that never arrived.
    pub(crate) fn offers_privacy_settings(&self, source: MeetingAudioSource) -> bool {
        self.session_running
            && self.preparation.is_some()
            && (self.failed_sources().contains(&source)
                || (source == MeetingAudioSource::SystemAudio && self.waiting_for_call()))
    }

    /// The answer on screen ends where the person stopped it.
    pub(super) fn answer_stopped(&self) -> bool {
        !self.session.answer_controls.frozen
            && self.session.answer_controls.stop.is_none()
            && self.session.generation_status == super::reading::STOPPED
    }

    pub(crate) fn can_request_updated_answer(&self, generation: AnswerGenerationId) -> bool {
        let controls = self.session.answer_controls;
        let allowed =
            self.can_quick_actions() && self.can_control_answer() && controls.stop.is_none();
        if controls.frozen {
            // The one behind the pinned answer failed, and what it was asked
            // is known. The pinned words stay either way. The strip offers it
            // as well.
            return allowed
                && self.meeting_ui.newest == Some(generation)
                && controls.displayed != Some(generation)
                && failed_status(&self.session).is_some()
                && matches!(
                    self.answer_request(generation),
                    Some(AnswerRequest::Question(_) | AnswerRequest::Quick(_))
                );
        }
        allowed
            && !self.compact_meeting
            && controls.displayed == Some(generation)
            && !self.session.answer.trim().is_empty()
            && (super::reading::asks_for_update(&self.session.generation_status)
                || self.answer_stopped())
    }

    /// Whether the end of the page is in sight, where new words appear.
    pub(super) fn at_latest(&self) -> bool {
        self.scroll.offset().y + self.scroll.max_offset().height <= px(1.0)
    }

    /// Someone looks at older words of the transcript or has selected some.
    fn reads_back(&self) -> bool {
        matches!(self.route, Route::Transcript) && (self.selection.is_some() || !self.at_latest())
    }

    /// The session sends the newest lines only, so each new one would take
    /// the first away and move the text under the reader. What they have seen
    /// stays above `next` until they are back at the end. Returns how many
    /// lines that are.
    fn keep_read_lines(&self, running: bool, next: &mut SessionSnapshot) -> usize {
        let read = &self.session.transcript;
        let above = if running
            && self.session_running
            && self.session.diagnostics_session_id == next.diagnostics_session_id
            && self.reads_back()
        {
            super::reading::lines_above(read, &next.transcript)
        } else {
            0
        };
        let most = MOST_ENTRIES.saturating_sub(next.transcript.len());
        let kept = &read[above.saturating_sub(most)..above];
        next.transcript.splice(..0, kept.iter().cloned());
        kept.len()
    }

    /// The transcript is what the session sent last, and no more.
    pub(super) fn forget_read_lines(&mut self) {
        let above = std::mem::take(&mut self.read_above);
        self.session.transcript.drain(..above);
    }

    pub fn update_session(&mut self, running: bool, mut snapshot: SessionSnapshot) -> bool {
        let spoken = self.session.transcript[self.read_above..] != snapshot.transcript[..];
        let read_above = self.keep_read_lines(running, &mut snapshot);
        // A quiet interval after hearing the call is normal. Keep evidence
        // through Hide, but do not carry it into a different meeting.
        self.system_audio_seen = running
            && (super::audio::has_system_signal(&snapshot)
                || (self.system_audio_seen
                    && self.session_running
                    && self.session.diagnostics_session_id == snapshot.diagnostics_session_id));
        self.keep_lost_words(running, &snapshot);
        if running && self.session_running {
            self.no_sound.follow(&snapshot);
        } else {
            self.no_sound = Default::default();
        }
        self.note_voices(running, &snapshot);
        // Only consume a refusal for the route frozen by our own outstanding
        // start or meeting. Replaying a terminal snapshot after reconnect must
        // never reject a replacement key. A live meeting can still retry.
        if !running
            && (self.session_running
                || self
                    .preparation
                    .as_ref()
                    .is_some_and(|prep| prep.submitting))
        {
            if let Some(route) = snapshot.rejected_speech_route {
                self.cloud_speech.reject_start(route);
            }
        }
        if !running && snapshot.answer_access_denied && !snapshot.transcription_only {
            let answering = if self.session_running {
                !self.session.transcription_only
            } else {
                self.preparation
                    .as_ref()
                    .is_some_and(|prep| prep.submitting && !prep.transcription_only)
            };
            if answering {
                if let Some(api) = &mut self.api_answers {
                    api.reject_saved();
                }
                if let Some(local) = &mut self.local_answers {
                    local.reject_saved();
                }
                self.custom_answers.reject_saved();
                self.chatgpt_settings.reject_saved();
                self.grok_build_settings.reject_saved();
            }
        }
        if running {
            self.cloud_speech.cancel_start();
            if !self.session_running {
                self.settings_error = false;
            }
        }
        self.presentation_picker
            .update_session(snapshot.presentation.as_ref().filter(|_| running));
        let export_expired = self.reconcile_export(running, &snapshot);
        if let Some(prep) = &mut self.preparation {
            if running && !self.session_running {
                prep.session_started();
            } else if !running && self.session_running {
                prep.session_ended();
            }
            if !running {
                prep.submitting = false;
            }
        }
        if running
            && snapshot.transcription_only
            && (!self.session_running || !self.session.transcription_only)
        {
            self.select_route(Route::Transcript);
        } else if !running && self.session_running && self.preparation.is_some() {
            self.select_route(Route::Answer);
        }
        if self.session.diagnostics_session_id != snapshot.diagnostics_session_id
            || self.session.status != snapshot.status
            || self.session.cloud_speech_active != snapshot.cloud_speech_active
            || [
                MeetingAudioSource::Microphone,
                MeetingAudioSource::SystemAudio,
            ]
            .into_iter()
            .any(|source| self.session.source_action(source) != snapshot.source_action(source))
        {
            self.meeting_audio_revision = self.meeting_audio_revision.wrapping_add(1);
        }
        if self.session.audio_source_retries != snapshot.audio_source_retries {
            self.audio_retry_revision = self.audio_retry_revision.wrapping_add(1);
        }
        if running {
            self.meeting_ui.observe(&snapshot);
            let answers = self.meeting_ui.answers;
            self.meeting_ui
                .note_finished(&self.session.answer_controls, &snapshot);
            self.meeting_ui
                .note_line(&self.session.answer_controls, &snapshot, spoken);
            if self.meeting_ui.answers > answers {
                // The call's picture counts the same answers as the End page.
                self.trace.answered(snapshot.elapsed_seconds);
            }
            self.note_answer_seen();
            self.meeting_ui.note_arrivals(
                &self.session.answer_controls,
                &snapshot.answer_controls,
                self.session_running && !self.reads_answer() && !snapshot.transcription_only,
            );
            if !snapshot.cloud_speech_active || snapshot.cloud_speech_revoked {
                self.meeting_ui.confirm_stop_cloud = false;
            }
            self.meeting_ui.note_refusal(&snapshot);
        } else {
            // Questions are private to the meeting that asked them.
            self.meeting_ui = MeetingUi::default();
        }
        self.reconcile_selection(running, &snapshot);
        if running
            && self.selection.is_none()
            && self.session.transcript != snapshot.transcript
            && self.at_latest()
        {
            // Follow new words only when the reader was already at the bottom.
            self.jump_to_latest();
        }
        if self.answer_tab_selected()
            && other_answer(&self.session.answer_controls, &snapshot.answer_controls)
        {
            // Another answer is read from its first line.
            self.reset_scroll();
        }
        self.session = snapshot;
        self.read_above = read_above;
        self.session_running = running;
        // A side that is heard again, or a second one that stops, makes the
        // next message about them news.
        if self.meeting_ui.went_on_without != self.failed_sources() {
            self.meeting_ui.went_on_without.clear();
        }
        !running || export_expired
    }
}

/// Whether the page shows another answer than before. One behind a pinned
/// answer does not.
fn other_answer(before: &AnswerControls, now: &AnswerControls) -> bool {
    let shown = |controls: &AnswerControls| controls.displayed.or(controls.stop);
    shown(before).is_some_and(|answer| shown(now) != Some(answer))
}

#[cfg(test)]
mod meeting_ui_tests {
    use super::*;
    use freely_mac_host::protocol::{TranscriptDetail, TranscriptLine, TranscriptTiming};

    #[test]
    fn another_answer_starts_at_its_first_line_and_a_pinned_one_stays_put() {
        let answer = |displayed: Option<u8>, stop: Option<u8>| AnswerControls {
            displayed: displayed.map(|id| [id; 16]),
            stop: stop.map(|id| [id; 16]),
            ..Default::default()
        };
        let read = answer(Some(1), None);
        assert!(!other_answer(&answer(None, Some(1)), &read));
        // A new one behind a pin leaves the reader in place until it shows.
        assert!(!other_answer(&read, &answer(Some(1), Some(2))));
        assert!(!other_answer(&answer(Some(1), Some(2)), &read));
        assert!(other_answer(&read, &answer(Some(2), None)));
        assert!(other_answer(&read, &answer(None, Some(2))));
        assert!(!other_answer(&answer(None, None), &answer(None, Some(1))));
    }

    /// What the session sends once `said` lines were spoken, five seconds
    /// each: the newest 24, with a gap among them after the tenth.
    fn heard(id: Uuid, said: u64) -> SessionSnapshot {
        let line = |start_seconds, text: String, detail| TranscriptLine {
            source: "Speaker".into(),
            text,
            timing: Some(TranscriptTiming {
                source: MeetingAudioSource::SystemAudio,
                start_seconds,
                detail,
            }),
            scene: None,
        };
        let mut lines = Vec::new();
        for at in 0..said {
            lines.push(line(at * 5, format!("Line {at}"), TranscriptDetail::Final));
            if at == 10 {
                let lost = TranscriptDetail::Gap {
                    end_seconds: 54,
                    lost_tenths: 20,
                };
                lines.push(line(52, String::new(), lost));
            }
        }
        SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(id.to_string()),
            transcript_segments: said as usize,
            transcript: lines.split_off(lines.len().saturating_sub(24)),
            ..Default::default()
        }
    }

    fn reads(view: &PanelView, end: bool) {
        let from_end = if end { 0. } else { 300. };
        view.scroll.set_offset(gpui::point(px(0.), px(from_end)));
    }

    #[test]
    fn words_someone_reads_stay_until_they_are_back_at_the_latest() {
        let id = Uuid::new_v4();
        let mut view = crate::view::tests::active_panel(heard(id, 30));
        view.select_route(Route::Transcript);
        let first = view.session.transcript[0].clone();
        // At the end the page follows and holds what was sent.
        view.update_session(true, heard(id, 31));
        assert_eq!(view.session.transcript, heard(id, 31).transcript);

        let first_read = view.session.transcript[0].clone();
        assert_ne!(first, first_read);
        reads(&view, false);
        for said in 32..60 {
            view.update_session(true, heard(id, said));
            let shown = &view.session.transcript;
            assert_eq!(shown[0], first_read, "{said}");
            // Every line is there once and in its place, the gap as well.
            let from: Vec<_> = heard(id, said).transcript;
            assert!(shown.ends_with(&from));
            assert_eq!(shown.len(), 24 + said as usize - 31);
            assert!(shown.windows(2).all(|two| {
                two[0].timing.unwrap().start_seconds < two[1].timing.unwrap().start_seconds
            }));
        }
        let gaps = |view: &PanelView| {
            let lines = view.session.transcript.iter();
            lines
                .filter(|line| super::super::reading::is_gap(line))
                .count()
        };
        assert_eq!(gaps(&view), 1);

        // Words that are corrected change where they stand.
        let mut corrected = heard(id, 59);
        corrected.transcript[0].text = "Corrected".into();
        corrected.transcript[23].text = "Corrected too".into();
        view.update_session(true, corrected);
        let shown = &view.session.transcript;
        assert_eq!((shown.len(), &shown[0]), (52, &first_read));
        assert_eq!(shown[28].text, "Corrected");
        assert_eq!(shown[51].text, "Corrected too");

        // The way back leads to the newest lines and nothing else.
        assert!(view.jump_to_latest());
        assert_eq!(view.session.transcript.len(), 24);
        reads(&view, true);
        view.update_session(true, heard(id, 61));
        assert_eq!(view.session.transcript, heard(id, 61).transcript);
        assert_eq!(view.read_above, 0);
    }

    #[test]
    fn scrolling_back_to_the_end_or_leaving_the_page_lets_older_words_go() {
        let id = Uuid::new_v4();
        let mut view = crate::view::tests::active_panel(heard(id, 30));
        view.select_route(Route::Transcript);
        reads(&view, false);
        view.update_session(true, heard(id, 36));
        assert_eq!(view.session.transcript.len(), 30);
        reads(&view, true);
        view.update_session(true, heard(id, 36));
        assert_eq!(view.session.transcript, heard(id, 36).transcript);

        reads(&view, false);
        view.update_session(true, heard(id, 40));
        assert_eq!(view.session.transcript.len(), 28);
        view.select_route(Route::Answer);
        assert_eq!(view.session.transcript, heard(id, 40).transcript);
        reads(&view, false);
        view.update_session(true, heard(id, 44));
        assert_eq!(view.session.transcript, heard(id, 44).transcript);
    }

    #[test]
    fn a_selection_keeps_its_words_while_the_call_goes_on() {
        let id = Uuid::new_v4();
        let mut view = crate::view::tests::active_panel(heard(id, 30));
        view.select_route(Route::Transcript);
        view.select_all_reading();
        let selected = view.copy_selection_id().unwrap();
        view.update_session(true, heard(id, 40));
        assert_eq!(view.copy_selection_id(), Some(selected));
        assert_eq!(view.session.transcript.len(), 34);
        view.jump_to_latest();
        assert_eq!(view.copy_selection_id(), None);
        assert_eq!(view.session.transcript, heard(id, 40).transcript);
    }

    #[test]
    fn a_reader_never_gets_more_than_a_bounded_transcript_of_one_meeting() {
        let id = Uuid::new_v4();
        let mut view = crate::view::tests::active_panel(heard(id, 30));
        view.select_route(Route::Transcript);
        reads(&view, false);
        for said in (40..700).step_by(10) {
            view.update_session(true, heard(id, said));
        }
        assert_eq!(view.session.transcript.len(), MOST_ENTRIES);
        assert_eq!(view.session.transcript[0].text, "Line 290");
        // Lines that nobody saw arrive leave a hole, which nothing hides.
        view.update_session(true, heard(id, 900));
        assert_eq!(view.session.transcript, heard(id, 900).transcript);

        // Another meeting starts with its own words, wherever the reader was.
        view.update_session(true, heard(id, 910));
        let next = heard(Uuid::new_v4(), 30);
        view.update_session(true, next.clone());
        assert_eq!(view.session.transcript, next.transcript);
        view.update_session(false, SessionSnapshot::default());
        assert!(view.session.transcript.is_empty());
        assert_eq!(view.read_above, 0);
    }

    fn snapshot(error: Option<&str>, status: &str) -> SessionSnapshot {
        SessionSnapshot {
            error: error.map(str::to_owned),
            generation_status: status.into(),
            ..SessionSnapshot::default()
        }
    }

    #[test]
    fn problems_are_classified_by_what_the_user_can_do() {
        let mut paused = snapshot(
            Some("Capture paused for sleep or screen lock. Resume explicitly when ready."),
            "",
        );
        paused.system_paused = true;
        paused.status = SessionStatus::Paused;
        assert_eq!(session_problem(&paused), Some(SessionProblem::SystemPause));

        let microphone = snapshot(Some("Local microphone: Allow access and retry."), "");
        assert_eq!(
            session_problem(&microphone),
            Some(SessionProblem::Source(
                MeetingAudioSource::Microphone,
                "Allow access and retry."
            ))
        );
        let meeting = snapshot(Some("Meeting audio: The tap stopped."), "");
        assert!(matches!(
            session_problem(&meeting),
            Some(SessionProblem::Source(MeetingAudioSource::SystemAudio, _))
        ));

        let failure = "The connection was interrupted.";
        assert_eq!(
            session_problem(&snapshot(Some(failure), failure)),
            Some(SessionProblem::Answer(failure))
        );
        let prefixed = format!("Ending took too long.\n{failure}");
        assert_eq!(
            session_problem(&snapshot(Some(&prefixed), failure)),
            Some(SessionProblem::Answer(prefixed.as_str()))
        );
        assert_eq!(
            session_problem(&snapshot(
                Some("There is not enough finalized conversation for this action yet."),
                "Idle"
            )),
            Some(SessionProblem::NotEnoughContext)
        );
        assert_eq!(
            session_problem(&snapshot(
                Some("Type a question or wait for conversation context."),
                ""
            )),
            Some(SessionProblem::NeedsQuestion)
        );
        assert_eq!(
            session_problem(&snapshot(Some("Disk full"), "Idle")),
            Some(SessionProblem::Other("Disk full"))
        );
        assert_eq!(session_problem(&snapshot(Some("  "), "")), None);
        assert_eq!(session_problem(&snapshot(None, "Streaming")), None);
    }

    #[test]
    fn a_request_titles_only_the_generation_it_started() {
        let earlier = [1; 16];
        let asked = [2; 16];
        let mut ui = MeetingUi::default();
        let mut state = SessionSnapshot::default();
        state.answer_controls.displayed = Some(earlier);
        ui.draft_feedback = true;
        ui.requested(
            AnswerRequest::Question("What is the budget?".into()),
            &state,
        );
        assert!(!ui.draft_feedback);
        // A snapshot without a new generation keeps the request waiting.
        ui.observe(&state);
        assert_eq!(ui.request_for(earlier), None);
        state.answer_controls.stop = Some(asked);
        ui.observe(&state);
        assert_eq!(
            ui.request_for(asked),
            Some(&AnswerRequest::Question("What is the budget?".into()))
        );
        assert_eq!(ui.request_for(earlier), None);
    }

    #[test]
    fn a_refused_request_never_titles_a_later_answer() {
        let mut ui = MeetingUi::default();
        let mut state = SessionSnapshot::default();
        ui.requested(AnswerRequest::Quick(MeetingQuickAction::Summary), &state);
        state.error =
            Some("There is not enough finalized conversation for this action yet.".into());
        state.refusal_revision += 1;
        ui.observe(&state);
        state.answer_controls.stop = Some([3; 16]);
        ui.observe(&state);
        assert_eq!(ui.request_for([3; 16]), None);
    }

    #[test]
    fn a_repeated_identical_refusal_shows_again_and_never_titles_a_later_answer() {
        let refused = "There is not enough finalized conversation for this action yet.";
        let mut ui = MeetingUi::default();
        let mut state = SessionSnapshot::default();
        ui.requested(AnswerRequest::Quick(MeetingQuickAction::Summary), &state);
        state.error = Some(refused.into());
        state.refusal_revision = 1;
        ui.observe(&state);
        // The user closes the message and asks again.
        ui.dismissed_error = ShownError::of(&state);
        assert!(ui.error_dismissed(&state));
        ui.requested(AnswerRequest::Quick(MeetingQuickAction::Summary), &state);
        assert!(
            ui.error_dismissed(&state),
            "asking again does not bring back the closed message by itself"
        );
        ui.observe(&state);
        // The host refuses with the same words; its count tells them apart.
        state.refusal_revision = 2;
        assert!(!ui.error_dismissed(&state), "the new refusal shows");
        ui.observe(&state);
        state.error = None;
        state.answer_controls.stop = Some([4; 16]);
        ui.observe(&state);
        assert_eq!(ui.request_for([4; 16]), None);
    }

    #[test]
    fn a_failed_source_never_retires_a_request_that_is_starting() {
        let failed = "Local microphone: The device disconnected.";
        let mut ui = MeetingUi::default();
        let mut state = SessionSnapshot {
            error: Some(failed.into()),
            ..SessionSnapshot::default()
        };
        ui.requested(AnswerRequest::Question("Budget?".into()), &state);
        ui.observe(&state);
        state.error = Some("Meeting audio: The tap stopped.".into());
        ui.observe(&state);
        state.answer_controls.stop = Some([5; 16]);
        ui.observe(&state);
        assert_eq!(
            ui.request_for([5; 16]),
            Some(&AnswerRequest::Question("Budget?".into()))
        );
        // A request the host could not deliver is refused without new
        // words. It never titles a later answer either.
        ui.requested(AnswerRequest::Detailed, &state);
        state.refusal_revision += 1;
        ui.observe(&state);
        state.answer_controls.stop = Some([6; 16]);
        ui.observe(&state);
        assert_eq!(ui.request_for([6; 16]), None);
    }

    #[test]
    fn a_closed_answer_failure_shows_again_for_the_next_answer() {
        let failed = "The connection was interrupted.";
        let mut ui = MeetingUi::default();
        let mut state = SessionSnapshot {
            error: Some(failed.into()),
            generation_status: failed.into(),
            ..SessionSnapshot::default()
        };
        state.answer_controls.displayed = Some([8; 16]);
        ui.dismissed_error = ShownError::of(&state);
        assert!(ui.error_dismissed(&state));
        // A newer answer starts behind the frozen failed one: the same
        // failure no longer reads as the answer's and stays closed.
        state.answer_controls.frozen = true;
        state.generation_status = "Streaming".into();
        assert!(ui.error_dismissed(&state));
        state.answer_controls.frozen = false;
        state.generation_status = failed.into();
        state.answer_controls.displayed = Some([9; 16]);
        assert!(!ui.error_dismissed(&state));
        // Other errors stay closed while answers come and go.
        state.generation_status = "Streaming".into();
        state.error = Some("Disk full".into());
        ui.dismissed_error = ShownError::of(&state);
        state.answer_controls.displayed = Some([10; 16]);
        assert!(ui.error_dismissed(&state));
    }

    #[test]
    fn answers_that_arrive_out_of_sight_mark_the_answer_tab() {
        let mut ui = MeetingUi::default();
        let quiet = AnswerControls::default();
        let streaming = AnswerControls {
            stop: Some([7; 16]),
            ..AnswerControls::default()
        };
        ui.note_arrivals(&quiet, &streaming, false);
        assert!(!ui.unseen_answer, "the answer was on screen");
        ui.note_arrivals(&streaming, &streaming, true);
        assert!(!ui.unseen_answer, "nothing new arrived");
        ui.note_arrivals(&quiet, &streaming, true);
        assert!(ui.unseen_answer);
    }

    #[test]
    fn only_a_finished_answer_offers_copy_in_the_strip() {
        let answer = [1; 16];
        let writing = AnswerControls {
            stop: Some(answer),
            displayed: Some(answer),
            ..Default::default()
        };
        let mut done = snapshot(None, "");
        done.answer = "We can move it.".into();
        done.elapsed_seconds = 42;
        done.answer_controls = AnswerControls {
            displayed: Some(answer),
            ..Default::default()
        };
        let mut ui = MeetingUi::default();
        ui.note_finished(&writing, &done);
        assert_eq!((ui.answer_finished, ui.answers), (Some(42), 1));
        // Nothing was written, or something else was shown all along.
        let mut stopped = done.clone();
        stopped.answer.clear();
        let mut ui = MeetingUi::default();
        ui.note_finished(&writing, &stopped);
        ui.note_finished(&done.answer_controls, &done);
        assert_eq!((ui.answer_finished, ui.answers), (None, 0));
        // One written behind a pinned answer counts, and has no Copy.
        let mut pinned = done.clone();
        pinned.answer_controls.frozen = true;
        let behind = AnswerControls {
            stop: Some([3; 16]),
            ..pinned.answer_controls
        };
        ui.note_finished(&behind, &pinned);
        assert_eq!((ui.answer_finished, ui.answers), (None, 1));
        // The next answer starts over.
        ui.note_finished(&writing, &done);
        let mut next = done.clone();
        next.answer_controls.stop = Some([2; 16]);
        ui.note_finished(&done.answer_controls, &next);
        assert_eq!(ui.answer_finished, None);
    }

    #[test]
    fn the_strip_stops_and_copies_an_answer_whatever_the_panel_shows() {
        let answer = [1; 16];
        let mut view = crate::view::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            answer: "We can move it.".into(),
            answer_controls: AnswerControls {
                stop: Some(answer),
                displayed: Some(answer),
                ..Default::default()
            },
            ..Default::default()
        });
        view.route = Route::Transcript;
        assert!(!view.can_stop_answer(answer));
        view.compact_meeting = true;
        assert!(view.can_stop_answer(answer));
        assert!(view.answer_control(AnswerAction::Copy).is_some());
        // Everything else about an answer needs the expanded panel.
        assert!(view.answer_control(AnswerAction::Freeze).is_none());
        assert!(view.answer_control(AnswerAction::Clear).is_none());
    }

    #[test]
    fn only_recent_requests_are_remembered() {
        let mut ui = MeetingUi::default();
        let mut state = SessionSnapshot::default();
        for id in 0..=MeetingUi::REMEMBERED as u8 {
            ui.requested(AnswerRequest::Detailed, &state);
            state.answer_controls.displayed = Some([id; 16]);
            ui.observe(&state);
        }
        assert_eq!(ui.request_for([0; 16]), None);
        assert_eq!(
            ui.request_for([MeetingUi::REMEMBERED as u8; 16]),
            Some(&AnswerRequest::Detailed)
        );
    }

    #[test]
    fn a_request_that_came_too_early_stops_being_news() {
        use freely_mac_host::protocol::{TranscriptDetail, TranscriptLine, TranscriptTiming};
        let refused = |second, lines: usize| SessionSnapshot {
            status: SessionStatus::Running,
            elapsed_seconds: second,
            error: Some("There is not enough finalized conversation for this action yet.".into()),
            refusal_revision: 1,
            transcript: (0..lines)
                .map(|at| TranscriptLine {
                    source: String::new(),
                    text: "Hello.".into(),
                    timing: Some(TranscriptTiming {
                        source: MeetingAudioSource::SystemAudio,
                        start_seconds: at as u64,
                        detail: TranscriptDetail::Final,
                    }),
                    scene: None,
                })
                .collect(),
            ..Default::default()
        };
        let told = |snapshots: &[SessionSnapshot]| {
            let mut view = super::super::tests::active_panel(Default::default());
            for snapshot in snapshots {
                view.update_session(true, snapshot.clone());
            }
            !view.meeting_ui.error_dismissed(&view.session)
        };
        assert!(told(&[refused(5, 0), refused(12, 0)]));
        // It was too early eight seconds ago, or before this line ended.
        assert!(!told(&[refused(5, 0), refused(13, 0)]));
        assert!(!told(&[refused(5, 0), refused(8, 1)]));
        // Nobody could have read it yet.
        assert!(told(&[refused(5, 0), refused(6, 1)]));
        // The next request that comes too early is news again.
        let again = SessionSnapshot {
            refusal_revision: 2,
            ..refused(14, 0)
        };
        assert!(told(&[refused(5, 0), refused(13, 0), again]));
    }

    #[test]
    fn a_failure_behind_a_pinned_answer_can_be_asked_again() {
        let (pinned, failed) = ([1; 16], [2; 16]);
        let failure = "The connection was interrupted.";
        let question = AnswerRequest::Question("Budget?".into());
        let mut session = SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            answer: "Ten days.".into(),
            diagnostics_session_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        };
        session.answer_controls.displayed = Some(pinned);
        session.answer_controls.frozen = true;
        let mut view = super::super::tests::active_panel(session.clone());
        view.update_session(true, session.clone());
        view.meeting_ui.requested(question, &session);
        session.answer_controls.stop = Some(failed);
        view.update_session(true, session.clone());
        assert!(
            !view.can_request_updated_answer(failed),
            "it is being written"
        );
        session.answer_controls.stop = None;
        session.generation_status = failure.into();
        session.error = Some(failure.into());
        view.update_session(true, session);
        for strip in [false, true] {
            view.compact_meeting = strip;
            assert!(view.can_request_updated_answer(failed));
            assert!(!view.can_request_updated_answer(pinned));
        }
    }

    #[test]
    fn a_dismissal_names_the_error_it_was_drawn_with() {
        let shown = |error: Option<&str>, refusals| SessionSnapshot {
            error: error.map(str::to_owned),
            refusal_revision: refusals,
            ..SessionSnapshot::default()
        };
        assert_eq!(
            error_key(&shown(Some("Disk full"), 1)),
            error_key(&shown(Some("Disk full"), 1))
        );
        assert_ne!(
            error_key(&shown(Some("Disk full"), 1)),
            error_key(&shown(Some("Network down"), 1))
        );
        assert_ne!(
            error_key(&shown(Some("Disk full"), 1)),
            error_key(&shown(Some("Disk full"), 2)),
            "a newer refusal with the same words is another error"
        );
        assert_ne!(
            error_key(&shown(Some("Disk full"), 1)),
            error_key(&shown(None, 1))
        );
    }

    #[test]
    fn privacy_links_open_the_pane_for_the_failed_source() {
        assert!(MeetingUiAction::privacy_url(MeetingAudioSource::Microphone)
            .ends_with("?Privacy_Microphone"));
        assert!(
            MeetingUiAction::privacy_url(MeetingAudioSource::SystemAudio)
                .ends_with("?Privacy_ScreenCapture")
        );
    }
}
