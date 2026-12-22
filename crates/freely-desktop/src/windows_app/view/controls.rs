//! Kit controls for the Windows preparation surfaces. Each control keeps the
//! guarded click path of `Style::window_control` and paints its accessibility
//! marker over exactly its own hit area.
use super::Style;
use crate::windows_app::accessibility::{
    invoke_setup, Choice as AccessibilityChoice, Frame as AccessibilityFrame,
    Target as AccessibilityTarget,
};
use crate::windows_app::SetupWindow;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Size};
use gpui::{prelude::*, Context, Div, ElementId, SharedString, Stateful, Window};

/// Runs `apply` on click, Enter or Space unless the Actions palette or another
/// window owns input. A disabled control gets no handler at all.
pub(super) fn activate(
    control: Stateful<Div>,
    enabled: bool,
    cx: &Context<SetupWindow>,
    apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
) -> Stateful<Div> {
    if !enabled {
        return control;
    }
    // GPUI invokes the focused element's click handler on Enter or Space.
    control.on_click(cx.listener(move |this, _, window, cx| {
        if this.actions.is_none() && this.settings_accepts_control(window) {
            apply(this, window, cx);
        }
    }))
}

/// A kit button bound to a fixed accessibility target. `name` is the full
/// accessible name and starts with the visible words. A disabled button
/// keeps its node, which reports IsEnabled false.
pub(super) fn target_button(
    style: Style,
    cx: &Context<SetupWindow>,
    frame: Option<&AccessibilityFrame>,
    target: AccessibilityTarget,
    name: &str,
    button: kit::Button,
    enabled: bool,
) -> Stateful<Div> {
    activate(
        button.disabled(!enabled).build(style.theme),
        enabled,
        cx,
        move |view, window, cx| invoke_setup(target, view, window, cx),
    )
    .when_some(frame, |control, frame| {
        control.relative().child(if enabled {
            frame
                .marker(target, name.to_owned(), None)
                .into_any_element()
        } else {
            frame
                .disabled_marker(target, name.to_owned())
                .into_any_element()
        })
    })
}

/// An icon-only window tool. The tooltip and the accessible name carry the
/// same full words.
pub(super) fn tool_button(
    style: Style,
    cx: &Context<SetupWindow>,
    frame: Option<&AccessibilityFrame>,
    target: AccessibilityTarget,
    id: &'static str,
    glyph: Icon,
    name: &'static str,
) -> Stateful<Div> {
    target_button(
        style,
        cx,
        frame,
        target,
        name,
        kit::icon_button(id, glyph).size(Size::Small),
        true,
    )
    .tooltip(kit::tooltip(style.theme, name))
}

/// A kit button whose action is a painted accessibility choice.
pub(super) fn choice_button(
    style: Style,
    cx: &Context<SetupWindow>,
    frame: Option<&AccessibilityFrame>,
    name: &str,
    button: kit::Button,
    action: AccessibilityChoice,
) -> Stateful<Div> {
    let painted = action.clone();
    activate(
        button.build(style.theme),
        true,
        cx,
        move |view, window, cx| {
            action.clone().invoke(view, window, cx);
        },
    )
    .when_some(frame, |control, frame| {
        control
            .relative()
            .child(frame.choice_marker(name.to_owned(), Some(painted)))
    })
}

/// A selectable row: a radio or check mark, or a chevron that opens a list.
pub(super) struct Row {
    id: ElementId,
    mark: Mark,
    selected: bool,
    title: SharedString,
    detail: Option<SharedString>,
}

impl Row {
    pub(super) fn new(
        id: impl Into<ElementId>,
        mark: Mark,
        selected: bool,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            mark,
            selected,
            title: title.into(),
            detail: None,
        }
    }

    pub(super) fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The visible words in reading order, as one accessible name.
    pub(super) fn name(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{} · {detail}", self.title),
            None => self.title.to_string(),
        }
    }

    fn build(self, style: Style) -> Stateful<Div> {
        let theme = style.theme;
        let row = kit::choice_row(theme, self.id, self.mark, self.selected, false)
            .child(kit::row_text(theme, self.title, self.detail));
        if self.mark == Mark::Disclosure {
            kit::disclosure(row, theme)
        } else {
            row
        }
    }
}

/// A row bound to a fixed accessibility target.
pub(super) fn target_row(
    style: Style,
    cx: &Context<SetupWindow>,
    frame: Option<&AccessibilityFrame>,
    row: Row,
    target: AccessibilityTarget,
) -> Stateful<Div> {
    let name = row.name();
    let (mark, selected) = (row.mark, row.selected);
    activate(row.build(style), true, cx, move |view, window, cx| {
        invoke_setup(target, view, window, cx)
    })
    .relative()
    .child(freely_desktop::page::row_bounds())
    .when_some(frame, |control, frame| {
        control
            .relative()
            .child(frame.row_marker(target, name, mark, selected))
    })
}

/// Read-only text that a screen reader reaches in reading order.
pub(super) fn readable(frame: Option<&AccessibilityFrame>, element: Div, label: String) -> Div {
    element.when_some(frame, |element, frame| {
        element.relative().child(frame.choice_marker(label, None))
    })
}
