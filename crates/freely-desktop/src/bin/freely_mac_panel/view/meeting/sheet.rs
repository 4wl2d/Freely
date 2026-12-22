//! A page of the meeting that takes the place of the answer: Ask about
//! screen and Presentation. The composer stays where it is. Under it come
//! the page's one line, what scrolls, and the water with the way back and
//! the page's one action.
use crate::appearance::PANEL_INSET;
use crate::native::meeting_accessibility::{Choice, ControlState, Frame as AccessibilityFrame};
use crate::preparation::page::{self, Water};
use freely_desktop::horizon;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::Mark;
use freely_desktop::theme::{space, text as type_scale};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Div, ScrollHandle, SharedString, Stateful};

/// The smallest a page's line gets before it wraps, in rems.
const LINE: f32 = 1.;

pub(in crate::view) struct Sheet {
    pub(in crate::view) title: SharedString,
    /// What VoiceOver reads for the title.
    pub(in crate::view) marker: Option<AnyElement>,
    /// The page can do nothing until something is fixed.
    pub(in crate::view) blocked: bool,
    pub(in crate::view) scroll: ScrollHandle,
    pub(in crate::view) body: Div,
    pub(in crate::view) water: Water,
}

impl Sheet {
    /// `above` are the messages of the meeting. In a low panel they and the
    /// title scroll with the page, which would have no room otherwise.
    pub(super) fn render(self, above: Option<Div>, low: bool, scale: f32) -> Div {
        let (marker, title, blocked) = (self.marker, self.title, self.blocked);
        let line = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .min_h(rems(1.875))
            .when(!low, |line| line.px(px(page::INSET)))
            .when(blocked, |line| {
                line.child(
                    icon_sized(Icon::Warning, rems(1.125))
                        .flex_none()
                        .text_color(rgb(crate::appearance::theme().palette.warning)),
                )
            })
            .child(
                page::stack()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .children(marker)
                    .child(page::adaptive(move |_, window| {
                        let mark = if blocked { 18. * scale + space::M } else { 0. };
                        let width = f32::from(window.viewport_size().width)
                            - 2. * (PANEL_INSET + page::INSET)
                            - mark;
                        page::one_line(title, type_scale::title().0, LINE, width, window)
                    })),
            );
        let (fixed, scrolled) = if low {
            let top = page::stack().gap(px(space::M)).children(above);
            (None, Some(top.child(page::whole(line))))
        } else {
            let top = page::stack().flex_none().gap(px(space::M));
            (Some(top.children(above).child(line)), None)
        };
        let body = page::stack()
            .gap(px(space::S))
            .children(scrolled)
            .child(self.body);
        page::stack()
            .flex_1()
            .min_h_0()
            .gap(px(if low { 0. } else { space::S }))
            .children(fixed)
            .child(
                page::list("meeting-sheet", body)
                    .track_scroll(&self.scroll)
                    // The voices of the call rise into this strip.
                    .mb(px((horizon::clearance(scale) - space::L).max(0.))),
            )
            .child(self.water)
    }
}

/// A control of a sheet that cannot run yet. It keeps an accessibility node
/// whose name says why. `action` is the command it stands for, so the node
/// never shares a choice with another control and keeps its place once the
/// command can run.
pub(in crate::view) fn waiting(
    element: Stateful<Div>,
    id: &'static str,
    label: &str,
    reason: Option<&str>,
    action: impl Into<Choice>,
    frame: Option<&AccessibilityFrame>,
) -> Stateful<Div> {
    let name = reason.map_or_else(|| label.to_owned(), |reason| format!("{label} · {reason}"));
    element.relative().when_some(frame, |element, frame| {
        element.child(frame.choice_marker_with_state(
            id.into(),
            name,
            action.into(),
            ControlState::mark(Mark::Disclosure, false).enabled(false),
        ))
    })
}
