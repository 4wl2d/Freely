use super::accessibility::{Choice, Frame};
use super::session::{Meeting, ScreenApproval};
use super::text_field::TextField;
use super::view::Style;
use super::{LiveMeeting, SetupWindow};
use freely_core::{GenerationId, SessionPhase, VisualSnapshotId};
use freely_desktop::windows_screen_context::{
    pick_screen_source, ScreenCrop, ScreenPreview, ScreenSize, WindowsScreenSource,
};
use gpui::{
    div, img, prelude::*, px, Context, Div, Entity, Image, ImageFormat, ObjectFit, RenderImage,
    Window,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use windows::Win32::Foundation::HWND;

#[derive(Default)]
pub(super) struct ScreenControls {
    open: bool,
    picking: bool,
    preparing: bool,
    automatic: bool,
    review: ReviewAction,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReviewAction {
    #[default]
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

impl ScreenControls {
    pub(super) fn picking(&self) -> bool {
        self.picking
    }

    pub(super) fn automatic(&self) -> bool {
        self.automatic
    }

    pub(super) fn blocks_questions(&self) -> bool {
        self.open || self.picking
    }

    fn accepts_approval(&self, revision: u64, reviewed: VisualSnapshotId) -> bool {
        self.open && self.revision == revision && self.pending_approval == Some(reviewed)
    }

    pub(super) fn begin_retry(&mut self, generation: GenerationId, window: &mut Window) {
        if let Some(image) = self.retire() {
            let _ = window.drop_image(image);
        }
        self.open = true;
        self.review = ReviewAction::Retry(generation);
    }

    pub(super) fn retire(&mut self) -> Option<Arc<RenderImage>> {
        self.revision = self.revision.wrapping_add(1);
        self.open = false;
        self.preparing = false;
        self.automatic = false;
        self.review = ReviewAction::Question;
        self.pending_approval = None;
        self.source = None;
        self.source_label = None;
        self.region = None;
        self.notice = None;
        self.preview.take().map(|preview| preview.image)
    }

    fn clear_source_for_review(&mut self) -> Option<Arc<RenderImage>> {
        let was_open = self.open;
        let review = self.review.without_automatic();
        let image = self.retire();
        self.open = was_open;
        self.review = review;
        image
    }

    fn forget_preview(&mut self, window: &mut Window) {
        if let Some(preview) = self.preview.take() {
            let _ = window.drop_image(preview.image);
        }
        self.region = None;
        self.review = self.review.without_automatic();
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
            || (self.automatic && !meeting.automatic_screen_is_active())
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
                && !live.screen_control.automatic
            {
                live.screen_control.open = true;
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

    pub(super) fn choose_screen_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(hwnd) = screen_picker_owner(window) else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop.meeting.as_mut().filter(|live| {
            !live.confirm_end
                && active(live.status.phase)
                && live.meeting.screen.recipient().is_some()
        }) else {
            return;
        };
        let state = &mut live.screen_control;
        if state.picking || !state.open || state.pending_approval.is_some() {
            return;
        }
        // The child retains the exact retry after the old frame is revoked,
        // even when its displayed answer disappears from the panel mirror.
        // The child validates the bound generation again on approval.
        if !live.meeting.is_isolated()
            && matches!(state.review, ReviewAction::Retry(generation) if !live.meeting.can_retry_screen(generation))
        {
            state.notice = Some(Notice::RetryChanged);
            cx.notify();
            return;
        }
        live.meeting.revoke_screen(&desktop.runtime);
        if let Some(image) = state.clear_source_for_review() {
            let _ = window.drop_image(image);
        }
        state.picking = true;
        let revision = state.revision;
        let owner = Arc::downgrade(&live.meeting);
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            // GPUI keeps this future on the owning UI thread for the Windows picker.
            let result = pick_screen_source(hwnd).await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let current = this
                        .desktop
                        .as_mut()
                        .and_then(|desktop| desktop.meeting.as_mut())
                        .filter(|live| {
                            std::sync::Weak::ptr_eq(&owner, &Arc::downgrade(&live.meeting))
                        });
                    let Some(live) = current else {
                        return;
                    };
                    live.screen_control.picking = false;
                    if live.screen_control.revision == revision && live.screen_control.open {
                        match result {
                            Ok(Some(source)) => {
                                live.screen_control.source_label = source
                                    .display_name()
                                    .ok()
                                    .map(|label| label.chars().take(128).collect());
                                live.screen_control.source = Some(source);
                                this.prepare_screen_frame(None, window, cx);
                            }
                            Ok(None) => {}
                            Err(_) => live.screen_control.notice = Some(Notice::Picker),
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn prepare_screen_frame(
        &mut self,
        crop: Option<ScreenCrop>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() {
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
        let state = &mut live.screen_control;
        if state.pending_approval.is_some() {
            return;
        }
        let Some(source) = state.source.clone() else {
            return;
        };
        state.forget_preview(window);
        state.notice = None;
        if live
            .meeting
            .select_screen(source, crop, &desktop.runtime)
            .is_err()
        {
            state.source = None;
            state.source_label = None;
            state.notice = Some(Notice::Stale);
            cx.notify();
            return;
        }
        state.revision = state.revision.wrapping_add(1);
        let revision = state.revision;
        state.preparing = true;
        let owner = Arc::downgrade(&live.meeting);
        let screen = live.meeting.screen.clone();
        let preview = desktop.runtime.spawn(async move { screen.preview().await });
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            let result = preview.await;
            let _ = handle.update(cx, |_, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    let hidden = this.display_ui_hidden();
                    let Some(live) = this
                        .desktop
                        .as_mut()
                        .and_then(|desktop| desktop.meeting.as_mut())
                        .filter(|live| {
                            std::sync::Weak::ptr_eq(&owner, &Arc::downgrade(&live.meeting))
                        })
                        .filter(|live| {
                            live.screen_control.revision == revision && live.screen_control.open
                        })
                    else {
                        return;
                    };
                    let state = &mut live.screen_control;
                    state.preparing = false;
                    if !hidden && !live.confirm_end && active(live.status.phase) {
                        state.preview = result
                            .ok()
                            .and_then(Result::ok)
                            .filter(|frame| live.meeting.screen.is_preview_current(frame.id))
                            .and_then(|frame| {
                                let image = Image::from_bytes(ImageFormat::Png, frame.png.to_vec())
                                    .to_image_data(cx.svg_renderer())
                                    .ok()?;
                                Some(ReviewedFrame { frame, image })
                            });
                        if state.preview.is_none() {
                            state.notice = Some(Notice::Preview);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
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
        let Some(crop) = x
            .zip(y)
            .zip(width.zip(height))
            .and_then(|((x, y), (width, height))| {
                crop_in_extent(region.extent, x, y, width, height)
            })
        else {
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
            state.review = state.review.without_automatic();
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
            if state.open
                && state.review == ReviewAction::Question
                && state.preview.is_some()
                && state.region.is_none()
            {
                state.review = ReviewAction::Automatic;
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
            state.open
                && state.region.is_none()
                && state.pending_approval.is_none()
                && preview.frame.id == reviewed
                && state.review == action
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
            Ok(None) => {
                state.open = false;
                state.automatic = action == ReviewAction::Automatic;
                state.review = ReviewAction::Question;
                state.notice = None;
            }
            Ok(Some(reply)) => {
                state.pending_approval = Some(reviewed);
                state.review = action;
                state.notice = None;
                let revision = state.revision;
                let owner = Arc::downgrade(&live.meeting);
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
                            let visible = !this.display_ui_hidden() && !this.native_dialog_open();
                            let Some(desktop) = this.desktop.as_mut() else {
                                return;
                            };
                            let Some(live) = desktop.meeting.as_mut().filter(|live| {
                                std::sync::Weak::ptr_eq(&owner, &Arc::downgrade(&live.meeting))
                                    && live.screen_control.accepts_approval(revision, reviewed)
                            }) else {
                                return;
                            };
                            let state = &mut live.screen_control;
                            let may_finish =
                                visible && !live.confirm_end && active(live.status.phase);
                            if accepted
                                && may_finish
                                && (action != ReviewAction::Automatic
                                    || live.meeting.automatic_screen_is_active())
                            {
                                state.pending_approval = None;
                                state.open = false;
                                state.automatic = action == ReviewAction::Automatic;
                                state.review = ReviewAction::Question;
                            } else {
                                live.meeting.revoke_screen(&desktop.runtime);
                                if let Some(image) = state.clear_source_for_review() {
                                    let _ = window.drop_image(image);
                                }
                                state.open = may_finish;
                                state.notice = may_finish.then_some(Notice::Stale);
                            }
                            cx.notify();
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

fn screen_picker_owner(window: &Window) -> Option<HWND> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as *mut _))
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
                .and_then(|live| live.screen_control.preview.as_ref())
                .is_some_and(|preview| preview.frame.id == id);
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

pub(super) fn render(
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let state = &live.screen_control;
    let Some(recipient) = live.meeting.screen.recipient() else {
        return div();
    };
    if state.automatic {
        return div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(state.source_label.as_ref(), |status, label| {
                status.child(style.choice_label(
                    accessibility,
                    format!(
                        "{} · {}",
                        style.t("Automatic screen context", "Автоматический контекст экрана"),
                        label
                    ),
                ))
            })
            .child(style.choice_control(
                cx,
                accessibility,
                "screen-auto-turn-off",
                style.t(
                    "Turn automatic screen context off",
                    "Отключить автоматический контекст экрана",
                ),
                true,
                Choice::Screen(Action::Close),
            ));
    }
    if !state.open {
        return div().child(style.choice_control(
            cx,
            accessibility,
            "screen-context-open",
            style.t("Screen context", "Контекст экрана"),
            false,
            Choice::Screen(Action::Open),
        ));
    }
    style.box_()
        .child(style.choice_label(accessibility, format!("{} · {} · {}",
            style.t("Image recipient", "Получатель кадра"), recipient.provider_label, recipient.model_id)))
        .when(matches!(state.review, ReviewAction::Retry(_)), |card| {
            card.child(style.choice_label(accessibility, style.t(
                "Review and approve a new frame to retry this answer.",
                "Просмотрите и подтвердите новый кадр, чтобы повторить ответ.",
            )))
        })
        .when_some(state.source_label.as_ref(), |card, label| card.child(style.choice_label(accessibility, format!(
            "{} · {}", style.t("Selected source", "Выбранный источник"), label))))
        .when(state.picking, |card| card.child(style.choice_label(accessibility, style.t("Waiting for Windows source picker…", "Ожидаем выбора источника Windows…"))))
        .when(state.preparing, |card| card.child(style.choice_label(accessibility, style.t("Preparing preview…", "Готовим предпросмотр…"))))
        .when(state.pending_approval.is_some(), |card| {
            let pending = if state.review == ReviewAction::Automatic {
                style.t(
                    "Turning on automatic screen context…",
                    "Включаем автоматический контекст экрана…",
                )
            } else {
                style.t(
                    "Waiting for the meeting to accept this frame…",
                    "Ожидаем подтверждения кадра от сессии…",
                )
            };
            card.child(style.choice_label(accessibility, pending))
        })
        .when_some(state.notice, |card, notice| card.child(style.choice_label(accessibility, match notice {
            Notice::Picker => style.t("Could not open the Windows source picker.", "Не удалось открыть выбор источника Windows."),
            Notice::Preview => style.t("Could not preview the source. Choose it again.", "Не удалось показать кадр. Выберите источник снова."),
            Notice::SourceLost => style.t("The selected source is unavailable.", "Выбранный источник недоступен."),
            Notice::Stale => style.t("The preview or consent changed. Choose a new source.", "Кадр или согласие изменились. Выберите источник снова."),
            Notice::Region => style.t("Enter a region within the source, at least 8 × 8 pixels.", "Введите область внутри источника размером не менее 8 × 8 пикселей."),
            Notice::Question => style.t("Write a question before sending the image.", "Введите вопрос перед отправкой кадра."),
            Notice::RetryChanged => style.t("The answer changed. Close screen context and try again.", "Ответ изменился. Закройте контекст экрана и повторите попытку."),
        })))
        .when_some(state.preview.as_ref(), |card, preview| {
            let reviewed = preview.frame.id;
            let action = state.review;
            card.child(img(preview.image.clone()).object_fit(ObjectFit::Contain).w_full().h(px(196.0)))
                .when_some(preview.frame.selection.display_crop, |card, [x, y, width, height]| {
                    card.child(style.choice_label(accessibility, format!("{} · {width} × {height} · {x}, {y}",
                        style.t("Region", "Область"))))
                })
                .when(state.region.is_none() && action != ReviewAction::Automatic, |card| {
                    let label = if matches!(action, ReviewAction::Retry(_)) {
                        style.t("Send new frame and retry", "Отправить новый кадр и повторить")
                    } else {
                        style.t("Send once with question", "Отправить один кадр с вопросом")
                    };
                    card.child(style.choice_control(cx, accessibility, "screen-region-edit", style.t("Choose region", "Выбрать область"),
                            false, Choice::Screen(Action::Edit(reviewed))))
                        .child(style.choice_control(cx, accessibility, "screen-send-once", label, true,
                            Choice::Screen(Action::Approve(reviewed, action))))
                        .when(action == ReviewAction::Question && live.meeting.supports_automatic_screen(), |card| card.child(style.choice_control(cx, accessibility, "screen-auto-review",
                            style.t("Automatic screen context", "Автоматический контекст экрана"),
                            false, Choice::Screen(Action::Automatic(reviewed)))))
                })
                .when(action == ReviewAction::Automatic, |card| {
                    card.child(style.choice_label(accessibility, style.t(
                        "The model above may receive a fresh frame of this source for questions about the screen, including automatic answers if enabled.",
                        "Эта модель может получать новый кадр источника для вопросов об экране, в том числе для автоматических ответов, если они включены.",
                    )))
                        .child(style.choice_control(cx, accessibility, "screen-auto-enable",
                            style.t("Enable automatic screen context", "Включить автоматический контекст экрана"),
                            true, Choice::Screen(Action::Approve(reviewed, action))))
                        .child(style.choice_control(cx, accessibility, "screen-auto-cancel",
                            style.t("Back to preview", "Назад к предпросмотру"),
                            false, Choice::Screen(Action::Back(reviewed))))
                })
        })
        .when_some(state.region.as_ref().zip(state.preview.as_ref()), |card, (region, preview)| {
            let reviewed = preview.frame.id;
            let labels = [
                style.t("Left (px)", "Слева (пиксели)"),
                style.t("Top (px)", "Сверху (пиксели)"),
                style.t("Width (px)", "Ширина (пиксели)"),
                style.t("Height (px)", "Высота (пиксели)"),
            ];
            card.children(labels.into_iter().zip(region.fields.iter()).map(|(label, field)| {
                div().flex().items_center().gap_2().child(style.choice_label(accessibility, label)).child(field.clone())
            }))
                .child(style.choice_control(cx, accessibility, "screen-region-preview", style.t("Preview region", "Предпросмотр области"),
                    true, Choice::Screen(Action::Region(reviewed))))
                .child(style.choice_control(cx, accessibility, "screen-region-cancel", style.t("Back to preview", "Назад к предпросмотру"),
                    false, Choice::Screen(Action::Back(reviewed))))
        })
        .child(div().flex().flex_wrap().gap_2()
            .when(!state.picking && state.pending_approval.is_none(), |controls| {
                controls.child(style.choice_control(cx, accessibility, "screen-source-choose",
                    style.t("Choose window or display", "Выбрать окно или дисплей"),
                    false, Choice::Screen(Action::Choose)))
            })
            .child(style.choice_control(cx, accessibility, "screen-context-close", style.t("Close and revoke", "Закрыть и отозвать"),
                false, Choice::Screen(Action::Close))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retired_review_cannot_accept_an_old_approval_receipt() {
        let reviewed = VisualSnapshotId::new();
        let mut state = ScreenControls {
            open: true,
            revision: 3,
            pending_approval: Some(reviewed),
            ..ScreenControls::default()
        };
        assert!(state.accepts_approval(3, reviewed));
        assert!(!state.accepts_approval(3, VisualSnapshotId::new()));
        state.clear_source_for_review();
        assert!(state.open);
        assert!(!state.accepts_approval(3, reviewed));
    }

    #[test]
    fn a_replacement_source_keeps_the_retry_intent_until_the_picker_closes() {
        let generation = GenerationId::new();
        let mut state = ScreenControls {
            open: true,
            review: ReviewAction::Retry(generation),
            ..ScreenControls::default()
        };
        let _ = state.clear_source_for_review();
        assert!(state.blocks_questions());
        assert_eq!(state.review, ReviewAction::Retry(generation));

        let _ = state.retire();
        assert!(!state.blocks_questions());
        assert_eq!(state.review, ReviewAction::Question);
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
