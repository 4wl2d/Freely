//! GPUI state for reviewing a screen before it can be sent. A native
//! picker, a PNG preview and an approval reply can all outlive their view.
//! Bind every result to both its meeting and the current review revision.

mod picker;
mod view;

pub(super) use view::render;

use super::session::{Meeting, ScreenApproval};
use super::text_field::TextField;
use super::{LiveMeeting, SetupWindow};
use freely_core::{GenerationId, SessionPhase, VisualSnapshotId};
use freely_desktop::windows_screen_context::{
    ScreenCrop, ScreenPreview, ScreenSize, WindowsScreenSource,
};
use gpui::{prelude::*, Context, Entity, RenderImage, Window};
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
}

struct ReviewedFrame {
    frame: ScreenPreview,
    image: Arc<RenderImage>,
}

struct RegionFields {
    extent: ScreenSize,
    fields: [Entity<TextField>; 4],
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

    pub(super) fn blocks_questions(&self) -> bool {
        self.review().is_some() || self.picking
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
        let notice = if !active(phase)
            || (self.automatic() && !meeting.automatic_screen_is_active())
            || meeting.screen.refresh_source_availability().is_err()
        {
            Some(Notice::SourceLost)
        } else if meeting.screen.expire_preview() {
            Some(Notice::Stale)
        } else {
            None
        };
        if let Some(notice) = notice {
            meeting.revoke_screen(runtime);
            if let Some(image) = self.clear_source_for_review() {
                let _ = window.drop_image(image);
            }
            self.notice = Some(notice);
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
                live.screen_control.panel = ScreenPanel::Review(ReviewAction::Question);
                cx.notify();
            }
        }
    }

    pub(super) fn close_screen_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop.meeting.as_mut() else {
            return;
        };
        live.meeting.revoke_screen(&desktop.runtime);
        if let Some(image) = live.screen_control.retire() {
            let _ = window.drop_image(image);
        }
        cx.notify();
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
        let defaults = [0, 0, extent.width, extent.height];
        state.region = Some(RegionFields {
            extent,
            fields: defaults.map(|value| cx.new(|cx| TextField::endpoint(value.to_string(), cx))),
        });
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
        let [x, y, width, height] = region
            .fields
            .each_ref()
            .map(|field| field.read(cx).value().trim().parse::<u32>().ok());
        let crop = match [x, y, width, height] {
            [Some(x), Some(y), Some(width), Some(height)] => {
                crop_in_extent(region.extent, x, y, width, height)
            }
            _ => None,
        };
        let Some(crop) = crop else {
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
        match result {
            Ok(None) => state.approved(action),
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
        let Some(live) = desktop.meeting.as_mut().filter(|live| {
            ticket.owns(live)
                && live
                    .screen_control
                    .accepts_approval(ticket.revision, reviewed)
        }) else {
            return;
        };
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
    (width >= 8
        && height >= 8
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
    Open,
    Close,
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
            Self::Open => view.open_screen_context(cx),
            Self::Close => view.close_screen_context(window, cx),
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
        assert!(state.blocks_questions());
        assert_eq!(state.review(), Some(ReviewAction::Retry(generation)));

        let _ = state.retire();
        assert!(!state.blocks_questions());
        assert_eq!(state.panel, ScreenPanel::Closed);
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
        assert!(state.blocks_questions());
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
        assert!(!state.blocks_questions());
        let _ = state.retire();
        assert!(!state.automatic());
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
