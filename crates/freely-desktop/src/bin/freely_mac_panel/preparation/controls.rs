//! Shared first-run and returning-user primary actions. A delayed Cancel
//! belongs only to the pending start it was drawn for.
use super::Preparation;
use crate::appearance::{colors, scaled_length};
use crate::native::meeting_accessibility::{Frame, Target};
use crate::view::{option, text, welcome::Action, PanelView};
use crate::Message;
use freely_desktop::onboarding::Step;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, rgb, Div, FontWeight, Stateful};

type Button = Stateful<Div>;

/// GPUI allows one hover handler per element. Build the primary separately
/// from option_with_label, which already provides its own hover and focus.
pub(super) fn primary(id: &'static str, label: &'static str) -> Button {
    let palette = colors();
    div()
        .id(id)
        .tab_index(0)
        .flex()
        .justify_center()
        .items_center()
        .cursor_pointer()
        .min_h(scaled_length(36.))
        .max_w_full()
        .px_4()
        .rounded(px(8.))
        .bg(rgb(palette.focus))
        .text_color(rgb(palette.panel))
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|style| style.opacity(0.9))
        .focus(move |style| style.shadow(palette.focus_ring()))
        .child(
            div()
                .min_w_0()
                .whitespace_normal()
                .line_height(scaled_length(21.))
                .child(label),
        )
}

#[cfg(test)]
#[test]
fn primary_control_can_mount_with_focus_hover_and_click() {
    let _ = primary("onboarding-action", "Continue")
        .relative()
        .on_click(|_, _, _| {});
}

pub(super) fn start_button(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&Frame>,
) -> Button {
    let language = prep.choices.interface_language;
    let send = view.send.clone();
    if let Some(request) = prep.pending_start.filter(|_| prep.submitting) {
        let label = text(language, "Cancel start", "Отменить запуск");
        let action = Action::CancelStart(request);
        return option("cancel-prepared-meeting", label, false)
            .min_h(scaled_length(36.))
            .px_3()
            .relative()
            .on_click(move |_, _, _| {
                let _ = send.send(Message::Welcome(action));
            })
            .when_some(accessibility, |button, frame| {
                button.child(frame.welcome_marker(Target::WelcomeCancel, label, action))
            });
    }
    let label = Step::Ready.copy(language == MeetingLanguage::Russian).next;
    if !view.can_request_start() {
        return option("start-prepared-meeting", label, false)
            .min_h(scaled_length(36.))
            .px_4()
            .rounded(px(8.))
            .text_color(rgb(colors().muted))
            .cursor_default()
            .tab_stop(false);
    }
    primary("start-prepared-meeting", label)
        .relative()
        .on_click(move |_, _, _| {
            let _ = send.send(Message::RequestStartPrepared);
        })
        .when_some(accessibility, |button, frame| {
            button.child(frame.start_marker(label))
        })
}
