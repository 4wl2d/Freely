//! Panel layout and the frozen transcript selection are local to this
//! window. They never pause or replace the session running behind it.
mod follow;
mod page;
mod selection;

use super::{
    compact_position, hotkey::HintShortcutIssue, text_scale, InterfaceLanguage, LiveMeeting,
    MeetingFile, SetupWindow, TextField, COMPACT_SIZE, MIN_PANEL_HEIGHT, MIN_WIDTH,
};
use follow::Follow;
use freely_app::QuickAction;
use freely_core::{GenerationId, SegmentId};
use freely_desktop::horizon::Trace;
use freely_desktop::page::text_lines::Lines;
use gpui::{prelude::*, size, App, Context, FocusHandle, ScrollHandle, Window};
use gpui::{Bounds, Pixels, Point};
pub(super) use page::{CallAudio, Copied, Fix, HeardQuestion, LineOwner, MessageTurn, Step, Tab};
use page::{CallSound, SentDraft, StripAnswer};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
pub(super) use selection::Selection;
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_RESTORE};

/// A session message as drawn: its words and the session's refusal count
/// then. Dismiss carries the one it was drawn for, as the Mac's
/// DismissError(key) does.
pub(super) type NoticeKey = (String, u64);

/// The session message the meeting shows now, if any.
pub(super) fn notice_key(status: &freely_app::SessionStatusSlice) -> Option<NoticeKey> {
    status
        .error
        .clone()
        .map(|error| (error, status.refusal_revision))
}

/// What the End dialog keeps before the meeting ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndCopy {
    Transcript,
    Summary,
    Nothing,
}

/// A file this window saved during the meeting, shown as a receipt.
pub(super) struct SavedFile {
    pub(super) kind: MeetingFile,
    pub(super) path: PathBuf,
    /// Meeting time when the file was written, and the transcript it held.
    /// A transcript that grew afterwards makes the receipt say so.
    pub(super) at: f64,
    pub(super) contents: TranscriptMark,
}

/// How much transcript a saved file held: segment and gap counts and the
/// newest segment's revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TranscriptMark(pub(super) usize, pub(super) usize, pub(super) u64);

impl TranscriptMark {
    pub(super) fn of(transcript: &freely_app::TranscriptSlice) -> Self {
        Self(
            transcript.segments.len(),
            transcript.gaps.len(),
            transcript
                .segments
                .last()
                .map_or(0, |segment| segment.revision),
        )
    }
}

/// An answer the user asked for. The answer card names it once the first
/// answer after the request appears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AnswerRequest {
    Question(String),
    Quick(QuickAction),
    Screen(String),
    /// Detailed answer, from the answer card or Actions.
    Detailed,
}

pub(super) struct PendingRequest {
    pub(super) request: AnswerRequest,
    /// The running and the shown answer when the user asked. The request is
    /// answered by the first other one.
    before: [Option<GenerationId>; 2],
    /// The session's refusal count when the user asked. Every refused
    /// request changes it, even one that repeats the message already shown.
    refusals: u64,
    /// The first answer started or shown after the request.
    pub(super) answer: Option<GenerationId>,
}

/// View state for one meeting in this window. It never reaches the session.
#[derive(Default)]
pub(super) struct MeetingView {
    /// When the meeting started. A saved file says it.
    pub(super) began: Option<SystemTime>,
    /// Who spoke when, for the waterline.
    pub(super) trace: Trace,
    /// The End dialog choice. Opening the dialog stores its default, as on
    /// the Mac: Transcript when there is one, so the primary action keeps
    /// what was transcribed, and otherwise Don't save. A transcript line
    /// that arrives while the dialog is open never changes the choice or the
    /// primary. A chosen Summary stays chosen when the dialog opens again.
    pub(super) end_copy: Option<EndCopy>,
    /// The format chosen in the End dialog. Save… during the meeting
    /// suggests the same one.
    pub(super) end_plain_text: bool,
    pub(super) saved: Option<SavedFile>,
    /// A Save… during the meeting that failed, shown where the receipt goes
    /// until the next attempt.
    pub(super) save_error: Option<String>,
    /// Why "Save and end" wrote no file. The End page says it until the next
    /// attempt or until the person goes back.
    pub(super) end_error: Option<String>,
    pub(super) region_drag: RegionDrag,
    /// A new answer that appeared while something else was on screen. It
    /// marks the Answer tab; the panel never moves for it.
    pub(super) unseen_answer: Option<GenerationId>,
    /// When Stop left the place where Hint is now.
    stop_left: Option<Instant>,
    pub(super) request: Option<PendingRequest>,
    /// A session notice the user dismissed, with the session's refusal
    /// count when it was shown. It returns when the session reports a
    /// different message, or refuses another request with the same words.
    pub(super) dismissed_notice: Option<NoticeKey>,
    /// A request that came too early, with the second of the meeting and the
    /// finished lines at that moment.
    refusal: Option<(NoticeKey, f64, usize)>,
    /// The trouble with the Hint shortcut whose message was put away.
    pub(super) shortcut_put_away: Option<HintShortcutIssue>,
    /// Stop sending audio asks first: it cannot be undone for this meeting.
    pub(super) confirm_stop_cloud: bool,
    /// Answer or Transcript. Asking opens Answer.
    pub(super) tab: Tab,
    /// The answer scrolls apart from the transcript, which follows the call.
    pub(super) answer_scroll: ScrollHandle,
    /// The lines of the text on screen.
    pub(super) lines: Lines,
    /// The answer that a low page keeps in sight.
    pub(super) follow: Follow,
    pub(super) selection: Option<Selection>,
    /// The turns of the transcript as they were last drawn.
    pub(super) turns: Turns,
    /// They were drawn for a low page, which leaves out a line of each.
    low: Cell<bool>,
    /// When the first line of the transcript on screen begins.
    pub(super) first_line: Cell<Option<f64>>,
    reading_focus: OnceCell<FocusHandle>,
    pub(super) copied: Option<(Copied, Instant)>,
    /// The message a person turned to with the count.
    pub(super) message: Option<MessageTurn>,
    /// The stopped sides of the call that the person goes on without.
    pub(super) put_aside: Vec<freely_core::AudioSource>,
    pub(super) call: CallSound,
    /// The strip said that the call is not heard, and it was put away.
    pub(super) silence_put_aside: bool,
    /// The note about what privacy cannot promise was put away. Switching
    /// privacy on brings it back.
    pub(super) capture_note_read: bool,
    pub(super) strip: StripAnswer,
    /// The failed answer whose message was put away on the transcript.
    pub(super) failure_put_away: Option<GenerationId>,
    /// The person asked for a summary on the End page, so that page says when
    /// it could not be written.
    pub(super) asked_summary: bool,
    /// How many answers this meeting got: the suns of its picture.
    pub(super) answers: usize,
    /// Where a page of the meeting that scrolls as a whole stands.
    pub(super) page_scroll: ScrollHandle,
    /// The height of the messages when the page was last drawn.
    pub(super) told: Cell<f32>,
    /// The message over a low page has scrolled out of sight.
    pub(super) message_away: Rc<Cell<bool>>,
    /// The failed answer whose reason the page already turned to.
    failed: Cell<Option<GenerationId>>,
    /// When recent answers were asked for, in seconds into the meeting.
    times: Vec<(GenerationId, f64)>,
    /// Questions of the other side that were asked from the transcript.
    heard: Vec<(HeardQuestion, String)>,
    /// The typed question on its way.
    sent: Option<SentDraft>,
}

/// Where the screen preview was painted and where a region drag began, in
/// window pixels. The numeric fields stay the accessible way to set a region.
#[derive(Default)]
pub(super) struct RegionDrag {
    pub(super) preview: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) start: Option<Point<Pixels>>,
}

/// Where turns of the transcript stand, and the newest words of each.
pub(super) type Turns = Rc<RefCell<Vec<(Option<SegmentId>, Bounds<Pixels>)>>>;

/// The words of the last turn that ends above the foot of `view`, or of the
/// one that fills it.
fn last_in_view(
    view: Bounds<Pixels>,
    turns: &[(Option<SegmentId>, Bounds<Pixels>)],
) -> Option<SegmentId> {
    let spoken = |(said, bounds): &(Option<SegmentId>, Bounds<Pixels>)| Some(((*said)?, *bounds));
    let turns = || turns.iter().filter_map(spoken);
    turns()
        .rfind(|(_, turn)| turn.bottom() <= view.bottom() && turn.bottom() > view.top())
        .or_else(|| turns().find(|(_, turn)| turn.bottom() > view.top()))
        .map(|(said, _)| said)
}

/// The first turn that begins in `view`, or the one that fills it, and how
/// far under the upper edge it begins.
fn first_in_view(
    view: Bounds<Pixels>,
    turns: &[(Option<SegmentId>, Bounds<Pixels>)],
) -> Option<(SegmentId, Pixels)> {
    let edge = view.top() - gpui::px(1.);
    let seen = || turns.iter().filter(|(_, turn)| turn.bottom() > edge);
    seen()
        .find(|(_, turn)| turn.top() >= edge && turn.top() < view.bottom())
        .or_else(|| seen().next())
        .and_then(|(said, turn)| Some(((*said)?, turn.top() - view.top())))
}

/// How far the page has to go up for `held` to begin where it began.
pub(super) fn moved_by(
    held: (SegmentId, Pixels),
    view: Bounds<Pixels>,
    turns: &[(Option<SegmentId>, Bounds<Pixels>)],
) -> Option<Pixels> {
    turns
        .iter()
        .find(|(said, _)| *said == Some(held.0))
        .map(|(_, turn)| turn.top() - view.top() - held.1)
}

impl MeetingView {
    /// The view of a meeting that starts now.
    pub(super) fn new() -> Self {
        Self {
            began: Some(SystemTime::now()),
            ..Self::default()
        }
    }

    /// The keyboard's place in the text that is read.
    pub(super) fn reading_focus(&self, cx: &App) -> FocusHandle {
        self.reading_focus.get_or_init(|| cx.focus_handle()).clone()
    }

    /// The newest words between the edges of the scrolled transcript, unless
    /// that stands at its end.
    fn last_turn_in_view(&self, scroll: &ScrollHandle) -> Option<SegmentId> {
        if scroll.max_offset().height + scroll.offset().y <= gpui::px(24.) {
            return None;
        }
        last_in_view(scroll.bounds(), &self.turns.borrow())
    }

    /// The turn that stays in place for someone who reads further up, now that
    /// the page has become `low` or is no longer: every turn over it changes
    /// its height then.
    pub(super) fn held_turn(
        &self,
        low: bool,
        scroll: &ScrollHandle,
    ) -> Option<(SegmentId, Pixels)> {
        let changed = self.low.replace(low) != low;
        let at_end = scroll.max_offset().height + scroll.offset().y <= gpui::px(1.);
        (changed && !at_end)
            .then(|| first_in_view(scroll.bounds(), &self.turns.borrow()))
            .flatten()
    }

    /// The first line of a transcript whose end is `below` points under the
    /// edge. It stays for someone who reads further up, and while words are
    /// selected, which are counted from there. At the end, the page follows
    /// the newest lines and leaves the older ones out.
    fn reads_from(&self, below: Pixels) -> Option<f64> {
        let holds = self.selection.is_some() || below > gpui::px(1.);
        self.first_line.get().filter(|_| holds)
    }

    /// Whether `answer` failed since the page was last drawn.
    pub(super) fn fails_now(&self, answer: Option<GenerationId>) -> bool {
        self.failed.replace(answer) != answer
    }

    /// The choice the dialog shows: the one stored when it opened, or the
    /// one the user picked since. A chosen Summary stays chosen when it is
    /// cleared: the dialog says so and the primary waits, rather than
    /// silently switching to Don't save. Before the dialog first opens
    /// nothing is stored, and the transcript is the default when there is one.
    pub(super) fn end_copy(&self, transcript: bool) -> EndCopy {
        match self.end_copy {
            None | Some(EndCopy::Transcript) if transcript => EndCopy::Transcript,
            Some(EndCopy::Summary) => EndCopy::Summary,
            _ => EndCopy::Nothing,
        }
    }

    /// Each time the End dialog opens it starts again from its default, as
    /// on the Mac, and stores it: the transcript when there is one (as
    /// `transcript` says), otherwise Don't save. The first transcript line
    /// arriving while the dialog is open therefore leaves "End meeting" and
    /// its element id alone. A chosen Summary stays chosen, so leaving the
    /// dialog to run Summary again ends on it. A pending Stop sending audio
    /// question closes, as on the Mac: ending the meeting answers it, and
    /// Keep meeting running does not bring it back.
    pub(super) fn open_end_dialog(&mut self, transcript: bool) {
        if self.end_copy != Some(EndCopy::Summary) {
            self.end_copy = Some(if transcript {
                EndCopy::Transcript
            } else {
                EndCopy::Nothing
            });
        }
        self.confirm_stop_cloud = false;
        self.asked_summary = false;
        self.end_error = None;
        self.page_scroll.set_offset(Point::default());
    }

    /// Records an explicit request and opens Answer, because the person asked
    /// for it. `before` holds the running and the shown answer, and
    /// `refusals` the session's refusal count. If the session refuses this
    /// request, the refusal shows even when the user dismissed the same
    /// words before, because the count changes.
    pub(super) fn note_request(
        &mut self,
        request: AnswerRequest,
        before: [Option<GenerationId>; 2],
        refusals: u64,
    ) {
        self.request = Some(PendingRequest {
            request,
            before,
            refusals,
            answer: None,
        });
        // Whatever was sent before this got its reply.
        self.sent = None;
        self.expect_answer();
    }

    /// What was just asked for comes into view from its first words.
    fn expect_answer(&mut self) {
        self.strip.expect(true);
        self.show_tab(Tab::Answer);
        self.answer_scroll.set_offset(Point::default());
    }

    /// An explicit request this window cannot name, such as Retry for an
    /// answer it did not ask for: the answer still comes into view.
    pub(super) fn note_unnamed_request(&mut self) {
        self.request = None;
        self.expect_answer();
    }

    /// Hides the session message Dismiss was drawn for, while it is still
    /// the one shown (`shown`: the session's message and refusal count). A
    /// different message, or a refusal with the same words, that arrived
    /// just before the press stays visible. Returns whether it hid one.
    pub(super) fn dismiss_notice(&mut self, drawn: &NoticeKey, shown: (Option<&str>, u64)) -> bool {
        let (error, refusals) = shown;
        if error != Some(drawn.0.as_str()) || refusals != drawn.1 {
            return false;
        }
        self.dismissed_notice = Some(drawn.clone());
        true
    }

    /// Whether the session message shown now is the one the user dismissed.
    pub(super) fn notice_dismissed(&self, error: Option<&str>, refusals: u64) -> bool {
        self.dismissed_notice
            .as_ref()
            .is_some_and(|(dismissed, at)| Some(dismissed.as_str()) == error && *at == refusals)
    }

    pub(super) fn note_stop(&mut self, before: Option<GenerationId>, now: Option<GenerationId>) {
        if before.is_some() && now.is_none() {
            self.stop_left = Some(Instant::now());
        }
    }

    /// Whether Stop was in its place a moment ago. A press meant for Stop
    /// comes too late when the answer has just ended, and must not ask for a
    /// new one.
    pub(super) fn stop_just_left(&self) -> bool {
        self.stop_left
            .is_some_and(|left| left.elapsed() < Duration::from_millis(500))
    }

    /// Remembers a newly shown answer until the panel shows it, which begins
    /// at its first line. A cleared answer leaves nothing to show.
    pub(super) fn answer_changed(
        &mut self,
        previous: Option<GenerationId>,
        shown: Option<GenerationId>,
    ) {
        if shown != previous {
            self.unseen_answer = shown;
            self.answer_scroll.set_offset(Point::default());
        }
    }

    /// Binds the pending request to the first answer that starts or shows
    /// after it: `answers` holds the running and the shown answer. An answer
    /// that already existed when the user asked is never the one asked for,
    /// and neither is one that started by itself, which `automatic` says of
    /// the newest.
    pub(super) fn bind_request(&mut self, answers: [Option<GenerationId>; 2], automatic: bool) {
        let Some(pending) = self
            .request
            .as_mut()
            .filter(|pending| pending.answer.is_none())
        else {
            return;
        };
        if automatic {
            pending.before = answers;
            return;
        }
        pending.answer = answers
            .into_iter()
            .flatten()
            .find(|id| !pending.before.contains(&Some(*id)));
    }

    /// Retires a request that has no answer yet once the session's refusal
    /// count changes: the session refused it, so a later automatic answer
    /// never takes its name. A failed source is not a refusal and leaves
    /// the request waiting.
    pub(super) fn session_refusals(&mut self, refusals: u64) {
        if self
            .request
            .as_ref()
            .is_some_and(|pending| pending.answer.is_none() && pending.refusals != refusals)
        {
            self.request = None;
        }
    }

    /// Retires a request that has no answer yet once the meeting is over:
    /// a process that stopped answers nothing any more.
    pub(super) fn meeting_stopped(&mut self) {
        if self.pending().is_some() {
            self.request = None;
        }
    }

    /// Retires a screen question the meeting did not take because its
    /// reviewed frame expired or was withdrawn on the way. One whose answer
    /// already started keeps its name, and so does a later request.
    pub(super) fn screen_question_dropped(&mut self) {
        if matches!(self.pending(), Some(AnswerRequest::Screen(_))) {
            self.request = None;
        }
    }

    /// A request still waiting for its answer to appear.
    pub(super) fn pending(&self) -> Option<&AnswerRequest> {
        self.request
            .as_ref()
            .filter(|pending| pending.answer.is_none())
            .map(|pending| &pending.request)
    }

    /// The request the shown answer answers, when the user asked for it.
    pub(super) fn request_for(&self, shown: GenerationId) -> Option<&AnswerRequest> {
        self.request
            .as_ref()
            .filter(|pending| pending.answer == Some(shown))
            .map(|pending| &pending.request)
    }
}

impl LiveMeeting {
    /// The line that the transcript goes on from while someone reads in it.
    pub(super) fn reads_from(&self) -> Option<f64> {
        let scroll = &self.panel_scroll;
        self.view
            .reads_from(scroll.max_offset().height + scroll.offset().y)
    }

    /// Goes back from the End page. What it said about a file is over.
    pub(super) fn leave_end_page(&mut self) {
        self.confirm_end = false;
        self.view.end_error = None;
    }
}

impl SetupWindow {
    pub(super) fn choose_end_copy(&mut self, copy: EndCopy, cx: &mut Context<Self>) {
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.confirm_end && !active.saving)
        {
            active.view.end_copy = Some(copy);
            cx.notify();
        }
    }

    pub(super) fn choose_end_format(&mut self, markdown: bool, cx: &mut Context<Self>) {
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.confirm_end && !active.saving)
        {
            active.view.end_plain_text = !markdown;
            cx.notify();
        }
    }

    pub(super) fn reveal_saved_file(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        if let Some(saved) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .and_then(|active| active.view.saved.as_ref())
        {
            cx.reveal_path(&saved.path);
        }
    }

    /// Shows the folder of the file "Save and end" wrote, from the
    /// preparation page.
    pub(super) fn reveal_last_saved(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        if let Some(saved) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.last_saved.as_ref())
        {
            cx.reveal_path(&saved.path);
        }
    }

    pub(super) fn dismiss_last_saved(&mut self, cx: &mut Context<Self>) {
        if let Some(desktop) = self.desktop.as_mut() {
            if desktop.last_saved.take().is_some() {
                cx.notify();
            }
        }
    }

    pub(super) fn dismiss_saved_file(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            live.view.saved = None;
            live.view.save_error = None;
            cx.notify();
        }
    }

    /// Dismiss on the session message `drawn`. A press painted for an
    /// older message hides nothing.
    pub(super) fn dismiss_meeting_notice(&mut self, drawn: &NoticeKey, cx: &mut Context<Self>) {
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            let shown = (live.status.error.as_deref(), live.status.refusal_revision);
            if live.view.dismiss_notice(drawn, shown) {
                cx.notify();
            }
        }
    }

    pub(super) fn set_meeting_preferences(&mut self, open: bool, cx: &mut Context<Self>) {
        if !self.can_open_meeting_actions() || self.actions.is_some() {
            return;
        }
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            // They would open behind the page about the screen.
            .filter(|live| !open || !live.screen_blocks())
        {
            live.leave_pages();
            live.preferences_open = open;
            if open {
                live.view.page_scroll.set_offset(Point::default());
            }
            cx.notify();
        }
    }

    pub(super) fn remember_expanded_size(&mut self, window: &Window) {
        let normal_size = window.window_bounds().get_bounds().size;
        self.expanded_size = size(
            normal_size.width.max(MIN_WIDTH),
            normal_size.height.max(MIN_PANEL_HEIGHT),
        );
    }

    pub(super) fn expand_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.is_compact())
        {
            active.expanded = true;
            window.resize(self.expanded_size);
            compact_position::restore(window, cx);
            cx.notify();
        }
    }

    pub(super) fn select_transcript(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| live.can_jump_to_latest() && live.transcript_selection.is_none())
        else {
            return;
        };
        // Freeze the selected excerpt while the live session keeps
        // transcribing. It opens at the words that were in view.
        let russian = desktop.settings.interface_language == InterfaceLanguage::Russian;
        let reads = live.tab() == Tab::Transcript;
        let seen = live.view.last_turn_in_view(&live.panel_scroll);
        let (text, at, names) = live.words_to_select(seen.filter(|_| reads), russian);
        live.transcript_selection = Some(cx.new(|cx| TextField::excerpt(text, at, names, cx)));
        live.preferences_open = false;
        live.view.show_tab(Tab::Transcript);
        cx.notify();
    }

    pub(super) fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.hint_shortcut_editor.is_some()
        {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.can_jump_to_latest())
        {
            active.transcript_selection = None;
            active.preferences_open = false;
            active.view.show_tab(Tab::Transcript);
            active.view.selection = None;
            active.view.first_line.set(None);
            active.panel_scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    pub(super) fn collapse_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.expanded && !active.confirm_end && !active.saving)
        {
            let reads = active.tab() == Tab::Answer && active.transcript_selection.is_none();
            active
                .view
                .strip
                .collapse(reads, active.status.elapsed_seconds);
            active.expanded = false;
            active.preferences_open = false;
            active.transcript_selection = None;
            active.view.selection = None;
            if let Some(question) = &active.question {
                question.input.update(cx, TextField::deactivate_tsf);
            }
            self.remember_expanded_size(window);
            resize_to_compact(window, cx);
            self.leave_screen_page(window, cx);
            cx.notify();
        }
    }

    /// Back to the strip from a list that only needed the room. The strip goes
    /// on with the line it had, and the panel keeps the size it opens in.
    pub(super) fn return_to_strip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = self.expanded_size;
        let owner = self.strip_line().map(|owner| *owner);
        self.collapse_meeting(window, cx);
        self.expanded_size = size;
        if let Some((line, owner)) = self.strip_line().zip(owner) {
            *line = owner;
        }
    }

    fn strip_line(&mut self) -> Option<&mut LineOwner> {
        let live = self.desktop.as_mut()?.meeting.as_mut()?;
        Some(&mut live.view.strip.owner)
    }

    pub(super) fn offer_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            // The dialog needs the full panel. It stays expanded afterwards,
            // so Esc or Keep meeting running never changes the window size.
            if active.is_compact() {
                active.expanded = true;
                window.resize(self.expanded_size);
                compact_position::restore(window, cx);
            }
            if !active.confirm_end {
                active.end_dialog_generation += 1;
                let transcript = active.can_export(MeetingFile::Transcript);
                active.view.open_end_dialog(transcript);
                active.confirm_end = true;
            }
            cx.notify();
        }
    }

    pub(super) fn continue_meeting(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(desktop) = self.desktop.as_mut() {
            if let Some(active) = desktop.meeting.as_mut().filter(|meeting| !meeting.saving) {
                active.leave_end_page();
                desktop.close_after_stop = None;
                cx.notify();
            }
        }
    }
}

pub(super) fn resize_to_compact(window: &mut Window, cx: &Context<SetupWindow>) {
    if window.is_maximized() {
        // GPUI's Windows zoom API only maximizes. Queue restore before the resize.
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                // The handle is borrowed from the live GPUI window for this call.
                let _ = unsafe { ShowWindowAsync(HWND(handle.hwnd.get() as *mut _), SW_RESTORE) };
            }
        }
    }
    window.resize(compact_size(text_scale::factor(cx)));
    compact_position::restore(window, cx);
}

/// The compact bar keeps the same width in rems at every text size, so
/// Russian at 150% and 200% fits as it does at 100%. Placing the window
/// clamps it to the monitor's work area. `text_scale` does the same when the
/// text size changes while the strip is open.
pub(super) fn compact_size(factor: f32) -> gpui::Size<Pixels> {
    size(COMPACT_SIZE.width * factor, COMPACT_SIZE.height * factor)
}

#[cfg(test)]
mod tests {
    use super::{EndCopy, MeetingView, Tab};

    #[test]
    fn selecting_starts_at_the_turns_that_were_in_view() {
        let [one, two, three, four] = [(); 4].map(|()| Some(freely_core::SegmentId::new()));
        let bounds = |top: f32, bottom: f32| {
            let corner = |y| gpui::point(gpui::px(0.), gpui::px(y));
            gpui::Bounds::from_corners(corner(top), corner(bottom))
        };
        let turns = [
            (one, bounds(-80., -20.)),
            (two, bounds(-20., 40.)),
            (None, bounds(40., 60.)),
            (three, bounds(60., 90.)),
            (four, bounds(90., 160.)),
        ];
        assert_eq!(super::last_in_view(bounds(0., 100.), &turns), three);
        // One long turn fills the page.
        assert_eq!(super::last_in_view(bounds(0., 30.), &turns), two);
        assert_eq!(super::last_in_view(bounds(200., 300.), &turns), None);
    }

    #[test]
    fn a_failed_save_and_end_leaves_no_message_on_the_meeting() {
        let mut live = crate::windows_app::surface_fixture::meeting_state(true);
        live.confirm_end = true;
        live.view.end_error = Some("Nothing was saved.".into());
        live.leave_end_page();
        assert!(!live.confirm_end && live.view.end_error.is_none());
        // It is no news either when the page opens again.
        live.view.end_error = Some("Nothing was saved.".into());
        live.view.open_end_dialog(true);
        assert_eq!(live.view.end_error, None);
    }

    #[test]
    fn a_reader_keeps_the_turn_at_the_top_when_every_turn_changes_its_height() {
        use gpui::px;
        let ids = [(); 6].map(|()| freely_core::SegmentId::new());
        // Turns of one height under a page that was scrolled by `gone`.
        let turns = |height: f32, gone: f32| {
            ids.iter()
                .enumerate()
                .map(|(at, id)| {
                    let corner = |y: f32| gpui::point(px(0.), px(y));
                    let top = 100. + at as f32 * height - gone;
                    let turn = gpui::Bounds::from_corners(corner(top), corner(top + height));
                    (Some(*id), turn)
                })
                .collect::<Vec<_>>()
        };
        let view = |top: f32, bottom: f32| {
            let corner = |y: f32| gpui::point(px(0.), px(y));
            gpui::Bounds::from_corners(corner(top), corner(bottom))
        };
        let held = super::first_in_view(view(100., 200.), &turns(53., 116.)).unwrap();
        assert_eq!(held, (ids[3], px(43.)), "the third one is cut");
        // A message took 40 points from the page, and each turn lost 15.
        let low = (view(140., 200.), turns(38., 56.));
        let by = super::moved_by(held, low.0, &low.1).unwrap();
        assert_eq!(by, px(-25.));
        let again = super::first_in_view(low.0, &turns(38., 56. - 25.));
        assert_eq!(again.map(|(id, _)| id), Some(ids[2]));
        // One long turn fills the page, and a turn that is gone moves nothing.
        let long = super::first_in_view(view(100., 200.), &turns(400., 450.)).unwrap();
        assert_eq!(long, (ids[1], px(-50.)));
        assert_eq!(super::moved_by(held, low.0, &low.1[..2]), None);
    }

    #[test]
    fn only_a_page_that_became_low_or_high_holds_a_turn() {
        use gpui::px;
        let view = MeetingView::default();
        let said = freely_core::SegmentId::new();
        let turn =
            gpui::Bounds::from_corners(gpui::point(px(0.), px(-10.)), gpui::point(px(0.), px(30.)));
        view.turns.replace(vec![(Some(said), turn)]);
        let scroll = gpui::ScrollHandle::new();
        // At the end, the page follows the newest words.
        assert_eq!(view.held_turn(true, &scroll), None);
        scroll.set_offset(gpui::point(px(0.), px(20.)));
        assert_eq!(view.held_turn(true, &scroll), None);
        assert_eq!(view.held_turn(false, &scroll), Some((said, px(-10.))));
        assert_eq!(view.held_turn(false, &scroll), None);
    }

    #[test]
    fn the_first_line_stays_for_someone_who_reads_further_up() {
        use gpui::px;
        let mut view = MeetingView::default();
        assert_eq!(view.reads_from(px(200.)), None, "nothing was drawn yet");
        view.first_line.set(Some(35.));
        assert_eq!(view.reads_from(px(200.)), Some(35.));
        assert_eq!(view.reads_from(px(12.)), Some(35.));
        // At the end the page follows the newest lines.
        assert_eq!(view.reads_from(px(0.)), None);
        // Selected words are counted from the first line, also there.
        view.selection = Some(super::Selection::at(4));
        assert_eq!(view.reads_from(px(0.)), Some(35.));
    }

    #[test]
    fn the_end_dialog_never_silently_turns_a_chosen_copy_into_dont_save() {
        let mut view = MeetingView::default();
        // Until the user picks, the primary keeps the transcript when there
        // is one, as on the Mac, and keeps nothing when there is none.
        assert_eq!(view.end_copy(true), EndCopy::Transcript);
        assert_eq!(view.end_copy(true), EndCopy::Transcript);
        assert_eq!(view.end_copy(false), EndCopy::Nothing);
        view.end_copy = Some(EndCopy::Nothing);
        assert_eq!(view.end_copy(true), EndCopy::Nothing);
        view.end_copy = Some(EndCopy::Summary);
        assert_eq!(view.end_copy(true), EndCopy::Summary);
        // The summary was cleared: the choice stays, and the dialog explains
        // why Save and end waits.
        assert_eq!(view.end_copy(true), EndCopy::Summary);
        view.end_copy = Some(EndCopy::Transcript);
        assert_eq!(view.end_copy(false), EndCopy::Nothing);
        assert_eq!(view.end_copy(true), EndCopy::Transcript);
    }

    #[test]
    fn opening_the_end_dialog_again_keeps_the_transcript_unless_summary_was_chosen() {
        // Don't save, then Keep meeting running: the next End dialog starts
        // from the transcript again, as on the Mac.
        let mut view = MeetingView {
            end_copy: Some(EndCopy::Nothing),
            ..MeetingView::default()
        };
        view.open_end_dialog(true);
        assert_eq!(view.end_copy(true), EndCopy::Transcript);
        assert_eq!(view.end_copy(true), EndCopy::Transcript);
        // The user left to run Summary again: the dialog reopens on it.
        view.end_copy = Some(EndCopy::Summary);
        view.open_end_dialog(true);
        assert_eq!(view.end_copy(true), EndCopy::Summary);
        assert_eq!(view.end_copy(true), EndCopy::Summary);
        view.open_end_dialog(false);
        assert_eq!(view.end_copy(false), EndCopy::Summary);
    }

    #[test]
    fn the_first_transcript_line_never_changes_an_open_end_dialog() {
        // The dialog opened before anything was transcribed: Don't save is
        // stored, so the primary stays "End meeting" (and keeps its element
        // id) when the first line arrives while the dialog is open.
        let mut view = MeetingView::default();
        view.open_end_dialog(false);
        assert_eq!(view.end_copy, Some(EndCopy::Nothing));
        assert_eq!(view.end_copy(false), EndCopy::Nothing);
        assert_eq!(view.end_copy(true), EndCopy::Nothing);
        assert_eq!(view.end_copy(true), EndCopy::Nothing);
        // The user may still pick the transcript now that there is one.
        view.end_copy = Some(EndCopy::Transcript);
        assert_eq!(view.end_copy(true), EndCopy::Transcript);
        // Keep meeting running, then End again: the default is taken anew.
        view.open_end_dialog(true);
        assert_eq!(view.end_copy, Some(EndCopy::Transcript));
        let mut view = MeetingView {
            end_copy: Some(EndCopy::Transcript),
            ..MeetingView::default()
        };
        view.open_end_dialog(false);
        assert_eq!(view.end_copy(true), EndCopy::Nothing);
    }

    #[test]
    fn opening_the_end_dialog_closes_the_stop_sending_audio_question() {
        // As on the Mac: after Keep meeting running the question is gone,
        // and Stop sending audio asks again from the start.
        let mut view = MeetingView {
            confirm_stop_cloud: true,
            ..MeetingView::default()
        };
        view.open_end_dialog(false);
        assert!(!view.confirm_stop_cloud);
    }

    #[test]
    fn the_compact_bar_scales_both_sides_with_the_text_size() {
        use super::{compact_size, COMPACT_SIZE};
        for factor in [1., 1.25, 1.5, 2.] {
            let compact = compact_size(factor);
            assert_eq!(compact.width, COMPACT_SIZE.width * factor);
            assert_eq!(compact.height, COMPACT_SIZE.height * factor);
        }
    }

    #[test]
    fn a_new_answer_out_of_view_marks_its_tab() {
        use freely_core::GenerationId;
        let (first, second) = (GenerationId::new(), GenerationId::new());
        let mut view = MeetingView::default();
        assert_eq!(view.unseen_answer, None);
        // An answer arrives while something else is open: the panel stays
        // where it is and the tab marks the answer.
        view.answer_changed(None, Some(first));
        assert_eq!(view.unseen_answer, Some(first));
        // Text streaming into the same answer changes nothing.
        let read_on = gpui::point(gpui::px(0.), gpui::px(-240.));
        view.answer_scroll.set_offset(read_on);
        view.answer_changed(Some(first), Some(first));
        assert_eq!(view.unseen_answer, Some(first));
        assert_eq!(view.answer_scroll.offset(), read_on);
        // Another one begins at its first line, also after the pin is off.
        view.answer_changed(Some(first), Some(second));
        assert_eq!(view.unseen_answer, Some(second));
        assert_eq!(view.answer_scroll.offset(), gpui::Point::default());
        // Clearing the answer leaves nothing to offer.
        view.answer_changed(Some(second), None);
        assert_eq!(view.unseen_answer, None);
    }

    #[test]
    fn a_request_names_only_the_first_answer_started_or_shown_after_it() {
        use super::AnswerRequest;
        use freely_app::QuickAction;
        use freely_core::GenerationId;
        let (old, asked, automatic) = (
            GenerationId::new(),
            GenerationId::new(),
            GenerationId::new(),
        );
        let mut view = MeetingView::default();
        view.note_request(AnswerRequest::Quick(QuickAction::Say), [None, Some(old)], 0);
        assert_eq!(view.tab, Tab::Answer);
        view.bind_request([None, Some(old)], false);
        assert_eq!(view.request_for(old), None);
        assert!(view.pending().is_some());
        // The answer starts behind a pinned one: it is the one asked for.
        view.bind_request([Some(asked), Some(old)], false);
        assert!(view.pending().is_none());
        view.bind_request([Some(automatic), Some(asked)], false);
        assert_eq!(
            view.request_for(asked),
            Some(&AnswerRequest::Quick(QuickAction::Say))
        );
        assert_eq!(view.request_for(automatic), None);
        // An answer that starts by itself on the way of a request is not its
        // reply. A Detailed answer is named like any other request.
        view.note_request(AnswerRequest::Detailed, [None, Some(asked)], 0);
        view.bind_request([Some(automatic), Some(asked)], true);
        assert!(view.pending().is_some());
        assert_eq!(view.request_for(automatic), None);
        let detailed = GenerationId::new();
        view.bind_request([Some(detailed), Some(automatic)], false);
        assert_eq!(view.request_for(detailed), Some(&AnswerRequest::Detailed));
    }

    #[test]
    fn a_press_meant_for_stop_asks_for_no_new_hint() {
        use freely_core::GenerationId;
        let mut view = MeetingView::default();
        let answer = Some(GenerationId::new());
        view.note_stop(None, None);
        view.note_stop(None, answer);
        assert!(!view.stop_just_left());
        view.note_stop(answer, None);
        assert!(view.stop_just_left());
        view.stop_left = view
            .stop_left
            .and_then(|left| left.checked_sub(std::time::Duration::from_secs(1)));
        assert!(!view.stop_just_left());
    }

    #[test]
    fn a_refused_request_never_names_a_later_answer() {
        use super::AnswerRequest;
        use freely_app::QuickAction;
        use freely_core::GenerationId;
        let mut view = MeetingView::default();
        view.note_request(AnswerRequest::Quick(QuickAction::Summary), [None, None], 4);
        // A status update that refused nothing keeps the request waiting,
        // however long the answer takes.
        view.session_refusals(4);
        assert!(view.pending().is_some());
        // The refusal may repeat the words already shown; the count changes.
        view.session_refusals(5);
        assert!(view.pending().is_none());
        let automatic = GenerationId::new();
        view.bind_request([Some(automatic), None], false);
        assert_eq!(view.request_for(automatic), None);
        // Once answered, a later refusal does not take the name away.
        let asked = GenerationId::new();
        view.note_request(AnswerRequest::Question("Why?".into()), [None, None], 5);
        view.bind_request([Some(asked), None], false);
        view.session_refusals(6);
        assert_eq!(
            view.request_for(asked),
            Some(&AnswerRequest::Question("Why?".into()))
        );
    }

    #[tokio::test]
    async fn only_a_request_the_meeting_took_waits_for_an_answer() {
        use super::AnswerRequest;
        use crate::windows_app::session::Meeting;
        use crate::windows_app::surface_fixture::meeting_state;
        use freely_app::{AnswerEdit, QuickAction};
        use freely_core::GenerationId;
        let runtime = tokio::runtime::Handle::current();
        let old = GenerationId::new();
        // The process of this meeting is gone: every request is dropped, the
        // panel stays where it is and nothing waits.
        let mut live = meeting_state(true);
        live.preferences_open = true;
        live.ask_quick_action(QuickAction::Hint, &runtime);
        live.ask_question("Why?", &runtime);
        live.ask_again(old, &runtime);
        live.edit_answer(old, AnswerEdit::Detailed, &runtime);
        assert_eq!(live.view.pending(), None);
        assert!(live.preferences_open);
        // The next automatic answer takes no request's name.
        let automatic = GenerationId::new();
        live.view.bind_request([Some(automatic), None], false);
        assert_eq!(live.view.request_for(automatic), None);

        // A meeting that takes requests: each one waits for its answer.
        let (meeting, _reader) = Meeting::listening_fixture();
        live.meeting = meeting;
        live.ask_quick_action(QuickAction::Hint, &runtime);
        assert_eq!(
            live.view.pending(),
            Some(&AnswerRequest::Quick(QuickAction::Hint))
        );
        assert!(live.view.tab == Tab::Answer && !live.preferences_open);
        live.edit_answer(old, AnswerEdit::Detailed, &runtime);
        assert_eq!(live.view.pending(), Some(&AnswerRequest::Detailed));
        live.edit_answer(old, AnswerEdit::Freeze, &runtime);
        assert_eq!(live.view.pending(), Some(&AnswerRequest::Detailed));
        let question = AnswerRequest::Question("Why?".into());
        live.ask_question("Why?", &runtime);
        assert_eq!(live.view.pending(), Some(&question));
        // Its queue is full now. A request dropped there leaves the one the
        // meeting took before waiting for its own answer.
        live.ask_quick_action(QuickAction::Say, &runtime);
        live.ask_again(old, &runtime);
        assert_eq!(live.view.pending(), Some(&question));
    }

    #[test]
    fn a_screen_question_the_meeting_did_not_take_never_names_a_later_answer() {
        use super::AnswerRequest;
        use freely_app::QuickAction;
        use freely_core::GenerationId;
        let screen = || AnswerRequest::Screen("What is on this slide?".into());
        let mut view = MeetingView::default();
        view.note_request(screen(), [None, None], 0);
        view.screen_question_dropped();
        assert!(view.pending().is_none());
        let automatic = GenerationId::new();
        view.bind_request([Some(automatic), None], false);
        assert_eq!(view.request_for(automatic), None);
        // One whose answer already started keeps its name.
        let asked = GenerationId::new();
        view.note_request(screen(), [None, Some(automatic)], 0);
        view.bind_request([Some(asked), Some(automatic)], false);
        view.screen_question_dropped();
        assert_eq!(view.request_for(asked), Some(&screen()));
        // A late reply leaves another request alone.
        view.note_request(AnswerRequest::Quick(QuickAction::Hint), [None, None], 0);
        view.screen_question_dropped();
        assert_eq!(
            view.pending(),
            Some(&AnswerRequest::Quick(QuickAction::Hint))
        );
    }

    #[test]
    fn a_stopped_meeting_leaves_no_request_waiting() {
        use super::AnswerRequest;
        use freely_core::GenerationId;
        let mut view = MeetingView::default();
        view.note_request(AnswerRequest::Detailed, [None, None], 0);
        view.meeting_stopped();
        assert!(view.pending().is_none());
        // An answer that already appeared keeps the name of its request.
        let asked = GenerationId::new();
        view.note_request(AnswerRequest::Detailed, [None, None], 0);
        view.bind_request([None, Some(asked)], false);
        view.meeting_stopped();
        assert_eq!(view.request_for(asked), Some(&AnswerRequest::Detailed));
    }

    #[test]
    fn a_dismissed_notice_returns_for_a_new_refusal_with_the_same_words() {
        use super::AnswerRequest;
        use freely_app::QuickAction;
        let refused = "There is not enough finalized conversation for this action yet.";
        let mut view = MeetingView {
            dismissed_notice: Some((refused.into(), 2)),
            ..MeetingView::default()
        };
        assert!(view.notice_dismissed(Some(refused), 2));
        assert!(!view.notice_dismissed(Some("Another message"), 2));
        assert!(!view.notice_dismissed(None, 2));
        // Asking again does not bring the old message back by itself...
        view.note_request(AnswerRequest::Quick(QuickAction::Say), [None, None], 2);
        assert!(view.notice_dismissed(Some(refused), 2));
        // ...but its refusal does, even with the same words.
        assert!(!view.notice_dismissed(Some(refused), 3));
    }

    #[test]
    fn dismiss_hides_only_the_notice_it_was_drawn_for() {
        let refused = "There is not enough finalized conversation for this action yet.";
        let drawn = (refused.to_owned(), 2);
        let mut view = MeetingView::default();
        // A new refusal with the same words arrived just before the press:
        // it stays visible.
        assert!(!view.dismiss_notice(&drawn, (Some(refused), 3)));
        assert!(!view.notice_dismissed(Some(refused), 3));
        assert_eq!(view.dismissed_notice, None);
        // So does a different message, or none at all.
        assert!(!view.dismiss_notice(&drawn, (Some("Another message"), 2)));
        assert!(!view.notice_dismissed(Some("Another message"), 2));
        assert!(!view.dismiss_notice(&drawn, (None, 2)));
        assert_eq!(view.dismissed_notice, None);
        // The message it was drawn for, still shown, hides.
        assert!(view.dismiss_notice(&drawn, (Some(refused), 2)));
        assert!(view.notice_dismissed(Some(refused), 2));
        // An older press after a newer dismissal leaves that one in place.
        let older = (refused.to_owned(), 1);
        assert!(!view.dismiss_notice(&older, (Some(refused), 2)));
        assert_eq!(view.dismissed_notice, Some(drawn));
    }

    #[test]
    fn retry_for_an_unnamed_answer_still_shows_the_answer() {
        use super::AnswerRequest;
        let mut view = MeetingView::default();
        view.note_request(AnswerRequest::Detailed, [None, None], 0);
        view.show_tab(Tab::Transcript);
        view.note_unnamed_request();
        assert_eq!(view.tab, Tab::Answer);
        assert!(view.pending().is_none());
    }
}
