//! GPUI state for reviewing a screen before it can be sent. A native
//! picker, a PNG preview and an approval reply can all outlive their view.
//! Bind every result to both its meeting and the current review revision.

mod picker;
mod picture;
mod view;

pub(super) use view::{render, sheet};

use super::session::{Meeting, ScreenApproval};
use super::text_field::TextField;
use super::view::sheet::Place;
use super::{LiveMeeting, SetupWindow};
use freely_core::{GenerationId, SessionPhase, VisualSnapshotId};
use freely_desktop::windows_screen_context::{
    ScreenCrop, ScreenPreview, ScreenSize, WindowsScreenSource,
};
use gpui::{prelude::*, App, Context, Entity, RenderImage, Window};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::runtime::Handle;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScreenPanel {
    #[default]
    Closed,
    Review(ReviewAction),
    Automatic,
}

#[derive(Default)]
pub(super) struct ScreenControls {
    panel: ScreenPanel,
    // Windows owns the system picker. Retiring an in-app review invalidates
    // its result, but the native dialog stays open until its callback arrives.
    picking: bool,
    preparing: bool,
    revision: u64,
    pending_approval: Option<VisualSnapshotId>,
    source: Option<WindowsScreenSource>,
    source_label: Option<String>,
    preview: Option<ReviewedFrame>,
    region: Option<RegionFields>,
    notice: Option<Notice>,
    /// Automatic screen context ended by itself. Said once, until it is
    /// closed or the person asks about the screen again.
    ended: Option<Ended>,
    /// Where the page is scrolled to.
    place: Place,
}

/// Why automatic screen context ended by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    Hidden,
    Paused,
    SourceLost,
}

struct ReviewedFrame {
    frame: ScreenPreview,
    image: Arc<RenderImage>,
}

impl ReviewedFrame {
    /// The picture's own pixels.
    fn size(&self) -> [u32; 2] {
        let size = self.image.size(0);
        [size.width.0, size.height.0].map(|edge| edge.max(1) as u32)
    }
}

struct RegionFields {
    extent: ScreenSize,
    fields: [Entity<TextField>; 4],
}

impl RegionFields {
    /// The part as the four fields say it, if it lies inside the picture.
    fn part(&self, cx: &App) -> Option<[u32; 4]> {
        let [x, y, width, height] = self
            .fields
            .each_ref()
            .map(|field| field.read(cx).value().trim().parse::<u32>().ok());
        let part = [x?, y?, width?, height?];
        let [x, y, width, height] = part;
        (width > 0
            && height > 0
            && x.checked_add(width)? <= self.extent.width
            && y.checked_add(height)? <= self.extent.height)
            .then_some(part)
    }

    /// The part once it is large enough to send.
    fn crop(&self, cx: &App) -> Option<ScreenCrop> {
        let [x, y, width, height] = self.part(cx)?;
        crop_in_extent(self.extent, x, y, width, height)
    }

    fn set(&self, part: [u32; 4], cx: &mut App) {
        for (field, value) in self.fields.iter().zip(part) {
            field.update(cx, |field, cx| field.set(value.to_string(), cx));
        }
    }
}

#[derive(Clone, Copy)]
enum Notice {
    Picker,
    Preview,
    SourceLost,
    Stale,
    Region,
    Question,
    RetryChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReviewAction {
    Question,
    Retry(GenerationId),
    Automatic,
}

impl ReviewAction {
    fn without_automatic(self) -> Self {
        match self {
            Self::Automatic => Self::Question,
            action => action,
        }
    }
}

struct ReviewTicket {
    owner: Weak<Meeting>,
    revision: u64,
}

impl LiveMeeting {
    /// The question went out with its picture, so its words leave the field
    /// as typed ones do. Words that were changed since are the next question.
    fn screen_question_sent(
        &mut self,
        question: String,
        refusals: u64,
        cx: &mut Context<SetupWindow>,
    ) {
        let Some(field) = self.question.as_ref().map(|composer| &composer.input) else {
            return;
        };
        if field.read(cx).question_to_send() == Some(&question) {
            field.update(cx, |field, cx| field.set(String::new(), cx));
            self.view.typed(question, refusals);
        }
    }
}

impl ReviewTicket {
    fn new(live: &LiveMeeting) -> Self {
        Self {
            owner: Arc::downgrade(&live.meeting),
            revision: live.screen_control.revision,
        }
    }

    fn owns(&self, live: &LiveMeeting) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(&live.meeting))
    }

    fn current(&self, live: &LiveMeeting) -> bool {
        self.owns(live)
            && live.screen_control.review().is_some()
            && self.revision == live.screen_control.revision
    }
}

impl ScreenControls {
    /// The page that asks what to look at.
    #[cfg(test)]
    pub(super) fn reviewing() -> Self {
        Self {
            panel: ScreenPanel::Review(ReviewAction::Question),
            ..Self::default()
        }
    }

    fn review(&self) -> Option<ReviewAction> {
        match self.panel {
            ScreenPanel::Review(action) => Some(action),
            _ => None,
        }
    }

    fn reset_review_action(&mut self) {
        if let Some(action) = self.review() {
            self.panel = ScreenPanel::Review(action.without_automatic());
        }
    }

    fn approved(&mut self, action: ReviewAction) {
        self.pending_approval = None;
        self.notice = None;
        self.panel = if action == ReviewAction::Automatic {
            ScreenPanel::Automatic
        } else {
            ScreenPanel::Closed
        };
    }

    pub(super) fn picking(&self) -> bool {
        self.picking
    }

    pub(super) fn automatic(&self) -> bool {
        self.panel == ScreenPanel::Automatic
    }

    /// Whether a page about the screen holds back every other question. A
    /// page that a paused meeting does not show holds back nothing.
    pub(super) fn blocks_questions(&self, phase: SessionPhase) -> bool {
        self.on_page(phase) || self.picking
    }

    /// Whether the meeting shows a page about the screen. A paused meeting
    /// keeps it but shows the answer.
    pub(super) fn on_page(&self, phase: SessionPhase) -> bool {
        self.review().is_some() && active(phase)
    }

    /// Whether the meeting has something to say about the screen outside the
    /// pages of the review.
    pub(super) fn speaks(&self) -> bool {
        self.automatic() || self.picking || self.review().is_some() || self.ended.is_some()
    }

    /// Hiding Freely ends screen context, and the meeting says so once it is
    /// back.
    pub(super) fn retire_for_display_share(&mut self) -> Option<Arc<RenderImage>> {
        let ended = self.automatic().then_some(Ended::Hidden).or(self.ended);
        let image = self.retire();
        self.ended = ended;
        image
    }

    /// The next page starts at its top.
    fn turn_page(&self) {
        self.place.turn();
    }

    fn accepts_approval(&self, revision: u64, reviewed: VisualSnapshotId) -> bool {
        self.review().is_some()
            && self.revision == revision
            && self.pending_approval == Some(reviewed)
    }

    pub(super) fn begin_retry(&mut self, generation: GenerationId, window: &mut Window) {
        if let Some(image) = self.retire() {
            let _ = window.drop_image(image);
        }
        self.panel = ScreenPanel::Review(ReviewAction::Retry(generation));
    }

    pub(super) fn retire(&mut self) -> Option<Arc<RenderImage>> {
        self.revision = self.revision.wrapping_add(1);
        self.panel = ScreenPanel::Closed;
        self.preparing = false;
        self.pending_approval = None;
        self.source = None;
        self.source_label = None;
        self.region = None;
        self.notice = None;
        self.ended = None;
        self.turn_page();
        self.preview.take().map(|preview| preview.image)
    }

    fn clear_source_for_review(&mut self) -> Option<Arc<RenderImage>> {
        let review = self.review();
        let image = self.retire();
        if let Some(action) = review {
            self.panel = ScreenPanel::Review(action.without_automatic());
        }
        image
    }

    /// The source can't be used any more. A review says so, and automatic
    /// screen context says why it ended.
    fn lose_source(&mut self, (notice, ended): (Notice, Ended)) -> Option<Arc<RenderImage>> {
        let ended = self.automatic().then_some(ended);
        let image = self.clear_source_for_review();
        self.notice = Some(notice);
        self.ended = ended;
        image
    }

    fn forget_preview(&mut self, window: &mut Window) {
        if let Some(preview) = self.preview.take() {
            let _ = window.drop_image(preview.image);
        }
        self.region = None;
        self.reset_review_action();
    }

    pub(super) fn check_live(
        &mut self,
        meeting: &Meeting,
        phase: SessionPhase,
        runtime: &Handle,
        window: &mut Window,
    ) {
        if self.source.is_none() {
            return;
        }
        // The window is still there after a pause, only the picture is old.
        let lost = if !active(phase) {
            (Notice::Stale, Ended::Paused)
        } else if (self.automatic() && !meeting.automatic_screen_is_active())
            || meeting.screen.refresh_source_availability().is_err()
        {
            (Notice::SourceLost, Ended::SourceLost)
        } else if meeting.screen.expire_preview() {
            (Notice::Stale, Ended::SourceLost)
        } else {
            return;
        };
        if self.preview.is_some() && active(phase) {
            // Nobody approved this picture, so no answer rests on it.
            meeting.review_screen(runtime);
        } else {
            meeting.revoke_screen(runtime);
        }
        if let Some(image) = self.lose_source(lost) {
            let _ = window.drop_image(image);
        }
    }
}

pub(super) fn active(phase: SessionPhase) -> bool {
    matches!(phase, SessionPhase::Running | SessionPhase::Recovering)
}

impl SetupWindow {
    pub(super) fn open_screen_context(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            if live.meeting.screen.recipient().is_some()
                && active(live.status.phase)
                && !live.confirm_end
                && live.screen_control.panel == ScreenPanel::Closed
            {
                live.leave_pages();
                live.screen_control.panel = ScreenPanel::Review(ReviewAction::Question);
                live.screen_control.ended = None;
                live.screen_control.turn_page();
                cx.notify();
            }
        }
    }

    /// Escape and Back go one step back: from a part or the question about
    /// automatic screen context to the picture, and from there to the
    /// meeting.
    pub(super) fn close_screen_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .map(|live| &live.screen_control)
            .is_some_and(|state| {
                state.preview.is_some()
                    && (state.region.is_some() || state.review() == Some(ReviewAction::Automatic))
            });
        if step {
            self.back_to_screen_preview(cx);
        } else {
            self.end_screen_context(window, cx);
        }
    }

    /// A page about the screen that leaves the panel with the meeting's page
    /// closes, so that it holds nothing back unseen. A question that is on
    /// its way goes on.
    pub(super) fn leave_screen_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .map(|live| &live.screen_control)
            .is_some_and(|state| state.review().is_some() && state.pending_approval.is_none());
        if open {
            self.end_screen_context(window, cx);
        }
    }

    /// Leaves the screen alone: the picture under review is given up, and
    /// automatic screen context is off. Finished answers to questions about
    /// approved pictures stay.
    pub(super) fn end_screen_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop.meeting.as_mut() else {
            return;
        };
        live.meeting.review_screen(&desktop.runtime);
        if let Some(image) = live.screen_control.retire() {
            let _ = window.drop_image(image);
        }
        cx.notify();
    }

    fn dismiss_screen_message(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            live.screen_control.ended = None;
            cx.notify();
        }
    }

    fn edit_screen_region(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        else {
            return;
        };
        let state = &mut live.screen_control;
        let Some(extent) = state
            .preview
            .as_ref()
            .map(|preview| preview.frame.source_size)
        else {
            return;
        };
        state.region = Some(RegionFields {
            extent,
            fields: picture::first_part(extent)
                .map(|value| cx.new(|cx| TextField::endpoint(value.to_string(), cx))),
        });
        state.turn_page();
        state.notice = None;
        cx.notify();
    }

    fn preview_screen_region(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        else {
            return;
        };
        let state = &mut live.screen_control;
        let Some(region) = &state.region else {
            return;
        };
        let Some(crop) = region.crop(cx) else {
            state.notice = Some(Notice::Region);
            cx.notify();
            return;
        };
        self.prepare_screen_frame(Some(crop), window, cx);
    }

    fn back_to_screen_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .map(|live| &mut live.screen_control)
        {
            state.region = None;
            state.reset_review_action();
            state.notice = None;
            state.turn_page();
            cx.notify();
        }
    }

    fn review_automatic_screen(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|live| live.meeting.supports_automatic_screen())
            .map(|live| &mut live.screen_control)
        {
            if state.review() == Some(ReviewAction::Question)
                && state.preview.is_some()
                && state.region.is_none()
            {
                state.panel = ScreenPanel::Review(ReviewAction::Automatic);
                state.notice = None;
                state.turn_page();
                cx.notify();
            }
        }
    }

    fn apply_screen_approval(
        &mut self,
        reviewed: VisualSnapshotId,
        action: ReviewAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| !live.confirm_end && active(live.status.phase))
        else {
            return;
        };
        if action == ReviewAction::Automatic && !live.meeting.supports_automatic_screen() {
            return;
        }
        let state = &mut live.screen_control;
        let Some(preview) = state.preview.as_ref().filter(|preview| {
            state.review() == Some(action)
                && state.region.is_none()
                && state.pending_approval.is_none()
                && preview.frame.id == reviewed
        }) else {
            return;
        };
        let mut asked = None;
        let approval = match action {
            ReviewAction::Question => {
                let Some(question) = live
                    .question
                    .as_ref()
                    .and_then(|question| question.input.read(cx).question_to_send())
                else {
                    state.notice = Some(Notice::Question);
                    cx.notify();
                    return;
                };
                asked = Some(question.to_owned());
                ScreenApproval::Question(question)
            }
            ReviewAction::Retry(generation) => ScreenApproval::Retry(generation),
            ReviewAction::Automatic => ScreenApproval::Automatic,
        };
        let result = live.meeting.confirm_screen(
            &preview.frame,
            approval,
            state.source.as_ref(),
            &desktop.runtime,
        );
        state.forget_preview(window);
        // A sent screen question is an explicit request: the answer card
        // names it and comes into view.
        let refusals = live.status.refusal_revision;
        let asked = asked.filter(|_| result.is_ok());
        if let Some(question) = asked.clone() {
            live.note_request(super::meeting_layout::AnswerRequest::Screen(question));
        }
        let state = &mut live.screen_control;
        match result {
            Ok(None) => {
                state.approved(action);
                if let Some(question) = asked {
                    live.screen_question_sent(question, refusals, cx);
                }
            }
            Ok(Some(reply)) => {
                state.pending_approval = Some(reviewed);
                state.panel = ScreenPanel::Review(action);
                state.notice = None;
                let ticket = ReviewTicket::new(live);
                let handle = self.window;
                cx.spawn(async move |this, cx| {
                    let deadline = cx.background_executor().timer(Duration::from_secs(2));
                    let accepted = tokio::select! {
                        biased;
                        receipt = reply => matches!(receipt, Ok(true)),
                        _ = deadline => false,
                    };
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(question) = asked {
                                this.settle_screen_question(
                                    &ticket, question, refusals, accepted, cx,
                                );
                            }
                            this.finish_screen_approval(
                                ticket, reviewed, action, accepted, window, cx,
                            );
                        });
                    });
                })
                .detach();
            }
            Err(_) => {
                live.meeting.revoke_screen(&desktop.runtime);
                state.source = None;
                state.source_label = None;
                state.notice = Some(match action {
                    ReviewAction::Retry(generation)
                        if !live.meeting.is_isolated()
                            && !live.meeting.can_retry_screen(generation) =>
                    {
                        Notice::RetryChanged
                    }
                    _ => Notice::Stale,
                });
            }
        }
        cx.notify();
    }

    /// The meeting took the question about a picture, or never asked it. Both
    /// hold even when its review was closed or replaced in the meantime.
    fn settle_screen_question(
        &mut self,
        ticket: &ReviewTicket,
        question: String,
        refusals: u64,
        accepted: bool,
        cx: &mut Context<Self>,
    ) {
        let meeting = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut());
        let Some(live) = meeting.filter(|live| ticket.owns(live)) else {
            return;
        };
        if accepted {
            live.screen_question_sent(question, refusals, cx);
        } else {
            live.view.screen_question_dropped();
        }
        cx.notify();
    }

    fn finish_screen_approval(
        &mut self,
        ticket: ReviewTicket,
        reviewed: VisualSnapshotId,
        action: ReviewAction,
        accepted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = !self.display_ui_hidden() && !self.native_dialog_open();
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop.meeting.as_mut().filter(|live| ticket.owns(live)) else {
            return;
        };
        if !live
            .screen_control
            .accepts_approval(ticket.revision, reviewed)
        {
            return;
        }
        let state = &mut live.screen_control;
        let may_finish = visible && !live.confirm_end && active(live.status.phase);
        if accepted
            && may_finish
            && (action != ReviewAction::Automatic || live.meeting.automatic_screen_is_active())
        {
            state.approved(action);
        } else {
            live.meeting.revoke_screen(&desktop.runtime);
            if let Some(image) = state.clear_source_for_review() {
                let _ = window.drop_image(image);
            }
            if !may_finish {
                state.panel = ScreenPanel::Closed;
            }
            state.notice = may_finish.then_some(Notice::Stale);
        }
        cx.notify();
    }
}

fn crop_in_extent(
    extent: ScreenSize,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Option<ScreenCrop> {
    (width >= picture::LEAST
        && height >= picture::LEAST
        && x.checked_add(width)? <= extent.width
        && y.checked_add(height)? <= extent.height)
        .then_some(ScreenCrop {
            preview_size: extent,
            x,
            y,
            width,
            height,
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// Asks about the screen. Windows shows its list at once.
    Open,
    Close,
    /// Closes the message that automatic screen context ended.
    Dismiss,
    Choose,
    Edit(VisualSnapshotId),
    Region(VisualSnapshotId),
    Back(VisualSnapshotId),
    Automatic(VisualSnapshotId),
    Approve(VisualSnapshotId, ReviewAction),
}

impl Action {
    fn available_in(self, review: ReviewAction, editing_region: bool) -> bool {
        match self {
            Self::Edit(_) => !editing_region && review != ReviewAction::Automatic,
            Self::Region(_) => editing_region,
            Self::Back(_) => editing_region || review == ReviewAction::Automatic,
            Self::Automatic(_) => !editing_region && review == ReviewAction::Question,
            _ => true,
        }
    }

    pub(super) fn invoke(
        self,
        view: &mut SetupWindow,
        window: &mut Window,
        cx: &mut Context<SetupWindow>,
    ) {
        if let Self::Edit(id) | Self::Region(id) | Self::Back(id) | Self::Automatic(id) = self {
            let current = view
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.meeting.as_ref())
                .is_some_and(|live| {
                    let state = &live.screen_control;
                    state
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.frame.id == id)
                        && state
                            .review()
                            .is_some_and(|review| self.available_in(review, state.region.is_some()))
                });
            if !current {
                return;
            }
        }
        match self {
            Self::Open => {
                let closed = view
                    .desktop
                    .as_ref()
                    .and_then(|desktop| desktop.meeting.as_ref())
                    .is_some_and(|live| live.screen_control.panel == ScreenPanel::Closed);
                view.open_screen_context(cx);
                if closed {
                    view.choose_screen_source(window, cx);
                }
            }
            Self::Close => view.end_screen_context(window, cx),
            Self::Dismiss => view.dismiss_screen_message(cx),
            Self::Choose => view.choose_screen_source(window, cx),
            Self::Approve(reviewed, action) => {
                view.apply_screen_approval(reviewed, action, window, cx)
            }
            Self::Edit(_) => view.edit_screen_region(cx),
            Self::Region(_) => view.preview_screen_region(window, cx),
            Self::Back(_) => view.back_to_screen_preview(cx),
            Self::Automatic(_) => view.review_automatic_screen(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_preview_actions_cannot_replace_a_newer_choice_for_the_same_frame() {
        let frame = VisualSnapshotId::new();
        assert!(Action::Edit(frame).available_in(ReviewAction::Question, false));
        assert!(!Action::Edit(frame).available_in(ReviewAction::Automatic, false));
        assert!(!Action::Automatic(frame).available_in(ReviewAction::Question, true));
        assert!(
            !Action::Automatic(frame).available_in(ReviewAction::Retry(GenerationId::new()), false)
        );
        assert!(Action::Back(frame).available_in(ReviewAction::Automatic, false));
        assert!(Action::Region(frame).available_in(ReviewAction::Question, true));
    }

    #[test]
    fn a_retired_review_cannot_accept_an_old_approval_receipt() {
        let reviewed = VisualSnapshotId::new();
        let mut state = ScreenControls {
            panel: ScreenPanel::Review(ReviewAction::Question),
            revision: 3,
            pending_approval: Some(reviewed),
            ..ScreenControls::default()
        };
        assert!(state.accepts_approval(3, reviewed));
        assert!(!state.accepts_approval(3, VisualSnapshotId::new()));
        state.clear_source_for_review();
        assert!(state.review().is_some());
        assert!(!state.accepts_approval(3, reviewed));
    }

    #[test]
    fn a_replacement_source_keeps_the_retry_intent_until_the_picker_closes() {
        let generation = GenerationId::new();
        let mut state = ScreenControls {
            panel: ScreenPanel::Review(ReviewAction::Retry(generation)),
            ..ScreenControls::default()
        };
        let _ = state.clear_source_for_review();
        assert!(state.blocks_questions(SessionPhase::Running));
        assert_eq!(state.review(), Some(ReviewAction::Retry(generation)));

        let _ = state.retire();
        assert!(!state.blocks_questions(SessionPhase::Running));
        assert_eq!(state.panel, ScreenPanel::Closed);
    }

    #[test]
    fn a_page_that_a_paused_meeting_does_not_show_holds_nothing_back() {
        let mut state = ScreenControls {
            panel: ScreenPanel::Review(ReviewAction::Question),
            ..ScreenControls::default()
        };
        assert!(state.on_page(SessionPhase::Running));
        assert!(state.blocks_questions(SessionPhase::Recovering));
        for phase in [SessionPhase::Paused, SessionPhase::Idle] {
            assert!(!state.on_page(phase));
            assert!(!state.blocks_questions(phase));
        }
        // The list of windows is on the screen whatever the meeting does.
        state.picking = true;
        assert!(state.blocks_questions(SessionPhase::Paused));
    }

    #[test]
    fn retiring_while_a_native_picker_is_open_still_blocks_questions() {
        let mut state = ScreenControls {
            panel: ScreenPanel::Review(ReviewAction::Question),
            picking: true,
            ..ScreenControls::default()
        };
        let revision = state.revision;
        let _ = state.retire();
        assert_ne!(state.revision, revision);
        assert_eq!(state.panel, ScreenPanel::Closed);
        assert!(state.picking());
        assert!(state.blocks_questions(SessionPhase::Running));
    }

    #[test]
    fn automatic_confirmation_cannot_survive_a_replaced_source() {
        let mut state = ScreenControls {
            panel: ScreenPanel::Review(ReviewAction::Automatic),
            ..ScreenControls::default()
        };
        let _ = state.clear_source_for_review();
        assert_eq!(state.review(), Some(ReviewAction::Question));
        assert!(!state.automatic());
        state.approved(ReviewAction::Automatic);
        assert!(state.automatic());
        assert!(!state.blocks_questions(SessionPhase::Running));
        let _ = state.retire();
        assert!(!state.automatic());
    }

    #[test]
    fn a_lost_source_is_said_where_it_was_used() {
        let state = |panel| ScreenControls {
            panel,
            ..ScreenControls::default()
        };
        let paused = (Notice::Stale, Ended::Paused);
        let mut automatic = state(ScreenPanel::Automatic);
        let _ = automatic.lose_source(paused);
        assert!(!automatic.automatic());
        assert!(!automatic.on_page(SessionPhase::Running));
        assert_eq!(automatic.ended, Some(Ended::Paused));

        // Nothing was sent from a review, so nothing ended either.
        let mut review = state(ScreenPanel::Review(ReviewAction::Automatic));
        let _ = review.lose_source(paused);
        assert_eq!(review.review(), Some(ReviewAction::Question));
        assert!(matches!(review.notice, Some(Notice::Stale)));
        assert_eq!(review.ended, None);
    }

    #[test]
    fn automatic_context_that_hiding_ended_is_said_once_freely_is_back() {
        let mut state = ScreenControls {
            panel: ScreenPanel::Automatic,
            ..ScreenControls::default()
        };
        let _ = state.retire_for_display_share();
        assert!(!state.automatic());
        assert!(!state.blocks_questions(SessionPhase::Running));
        assert_eq!(state.ended, Some(Ended::Hidden));
        assert!(state.speaks());
        // Hidden again before it was read.
        let _ = state.retire_for_display_share();
        assert_eq!(state.ended, Some(Ended::Hidden));
        let _ = state.retire();
        assert!(!state.speaks());

        // A review that hiding closed never sent anything.
        state.panel = ScreenPanel::Review(ReviewAction::Automatic);
        let _ = state.retire_for_display_share();
        assert!(!state.speaks());
    }

    #[test]
    fn crop_uses_the_reviewed_source_extent_and_rejects_overflow() {
        let extent = ScreenSize {
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            crop_in_extent(extent, 1912, 1072, 8, 8)
                .unwrap()
                .preview_size,
            extent
        );
        assert!(crop_in_extent(extent, 1912, 1072, 9, 8).is_none());
        assert!(crop_in_extent(extent, u32::MAX, 0, 16, 16).is_none());
        assert!(crop_in_extent(extent, 0, 0, 0, 16).is_none());
    }
}
