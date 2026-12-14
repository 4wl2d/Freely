//! Shared GPUI controls. The dense setup rows and meeting toolbar have
//! different sizing, but use the same keyboard and focus conventions.
use super::PanelView;
use crate::appearance::{colors, scaled_length, PANEL_GAP, PANEL_INSET};
use crate::native::meeting_accessibility::{Choice, Frame as AccessibilityFrame, Target};
use crate::settings_window::SettingsControl;
use crate::Message;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{
    div, prelude::*, px, rgb, Context, Div, ElementId, KeyDownEvent, SharedString, Stateful, Window,
};

pub(crate) fn text(
    language: MeetingLanguage,
    english: &'static str,
    russian: &'static str,
) -> &'static str {
    match language {
        MeetingLanguage::English => english,
        MeetingLanguage::Russian => russian,
    }
}

pub(crate) fn option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    option_with_label(id, div().min_w_0().truncate().child(label.into()), selected)
}

pub(crate) fn option_with_label(
    id: impl Into<ElementId>,
    label: Div,
    selected: bool,
) -> Stateful<Div> {
    let control = div()
        .id(id)
        .tab_index(0)
        .flex()
        .items_center()
        .min_h(scaled_length(26.0))
        .px_2()
        .rounded(px(5.0))
        .cursor_pointer()
        .child(label);
    colors().style_control(control, selected)
}

pub(super) fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    // GPUI synthesizes a click on unmodified Enter or Space key-up for focused
    // controls. A second key-down handler can run the new action on a toggle.
    let control = div()
        .id(id)
        .tab_index(0)
        .h(scaled_length(28.0))
        .flex()
        .items_center()
        .px_3()
        .rounded(px(6.0))
        .cursor_pointer()
        .child(label.into());
    colors().style_control(control, selected)
}

pub(super) fn settings_control(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: Option<SettingsControl>,
    target: Target,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let control = button(id, label, selected)
        .relative()
        .when_some(accessibility, |button, frame| {
            button.child(frame.settings_marker(target, label, action))
        });
    let Some(action) = action else {
        return control.tab_stop(false).cursor_default();
    };
    control.on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::Settings(action));
    }))
}

pub(super) fn panel_surface() -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .rounded(px(12.0))
        .p(px(PANEL_INSET))
        .gap(px(PANEL_GAP))
        .text_color(rgb(colors().foreground))
        .tab_group()
        .on_key_down(navigate_tab)
}

/// All GPUI groups follow the same Tab order. The native input monitor
/// hands focus back here only after the user has finished composing.
pub(crate) fn navigate_tab(event: &KeyDownEvent, window: &mut Window, cx: &mut gpui::App) {
    let key = &event.keystroke;
    if key.key != "tab" || key.modifiers.platform || key.modifiers.alt || key.modifiers.control {
        return;
    }
    cx.stop_propagation();
    if key.modifiers.shift {
        window.focus_prev();
    } else {
        window.focus_next();
    }
}

pub(super) fn sharing_control(
    cx: &Context<PanelView>,
    accessibility: Option<&AccessibilityFrame>,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    action: impl Into<Choice>,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let choice = action.into();
    // GPUI also invokes this click on Enter/Space release. VoiceOver sends
    // the same scoped action and cannot replace an already reviewed frame.
    option(id.clone(), label.clone(), selected)
        .relative()
        .when_some(accessibility, |button, frame| {
            button.child(frame.choice_marker(
                format!("freely-{id}"),
                label.to_string(),
                choice.clone(),
            ))
        })
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(choice.clone().message());
        }))
}

pub(super) fn sharing_text(
    accessibility: Option<&AccessibilityFrame>,
    target: Target,
    label: &'static str,
    value: String,
) -> Div {
    div()
        .relative()
        .when_some(accessibility, |row, frame| {
            row.child(frame.marker(target, label.into(), Some(value.clone())))
        })
        .child(value)
}
