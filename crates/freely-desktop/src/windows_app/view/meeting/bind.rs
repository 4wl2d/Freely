//! How a control of the meeting gets its action and its accessible name.
//! Every control says the same words to the eye, in its tooltip and to UI
//! Automation, and none runs under the Actions menu.
use super::Page;
use crate::windows_app::accessibility::{Choice, Target};
use crate::windows_app::meeting_layout::Step;
use crate::windows_app::SetupWindow;
use freely_desktop::kit;
use gpui::{prelude::*, ClickEvent, Context, Div, Stateful, Window};

/// Why a control waits, or what it runs.
pub(super) type Reason = Option<&'static str>;

impl Page<'_> {
    pub(in crate::windows_app::view) fn act(
        self,
        button: Stateful<Div>,
        apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
    ) -> Stateful<Div> {
        button.on_click(self.cx.listener(move |view, _, window, cx| {
            if view.actions.is_none() && view.settings_accepts_control(window) {
                apply(view, window, cx);
            }
        }))
    }

    /// The same for a button that changes what it does as soon as it is
    /// pressed. A double click counts once.
    pub(in crate::windows_app::view) fn act_once(
        self,
        button: Stateful<Div>,
        apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
    ) -> Stateful<Div> {
        button.on_click(
            self.cx
                .listener(move |view, event: &ClickEvent, window, cx| {
                    if event.click_count() < 2
                        && view.actions.is_none()
                        && view.settings_accepts_control(window)
                    {
                        apply(view, window, cx);
                    }
                }),
        )
    }

    /// Paints the accessibility node over exactly the control's hit area.
    pub(in crate::windows_app::view) fn named(
        self,
        control: Stateful<Div>,
        target: Target,
        name: impl Into<String>,
    ) -> Stateful<Div> {
        let name = name.into();
        control.relative().when_some(self.frame, |control, frame| {
            control.child(frame.marker(target, name, None))
        })
    }

    /// A control that cannot run now. It stays, dimmed, and says why.
    pub(in crate::windows_app::view) fn waiting(
        self,
        button: kit::Button,
        target: Target,
        name: &str,
        reason: &str,
    ) -> Stateful<Div> {
        let label = format!("{name} · {reason}");
        button
            .disabled(true)
            .build(self.style.theme)
            .tooltip(kit::tooltip(self.style.theme, format!("{name}\n{reason}")))
            .relative()
            .when_some(self.frame, |button, frame| {
                button.child(frame.disabled_marker(target, label))
            })
    }

    /// A control with a target of its own, such as Collapse.
    pub(super) fn command(
        self,
        button: kit::Button,
        target: Target,
        name: &str,
        reason: Reason,
    ) -> Stateful<Div> {
        if let Some(reason) = reason {
            return self.waiting(button, target, name, reason);
        }
        let button = self.act(button.build(self.style.theme), move |view, window, cx| {
            view.invoke_meeting_panel_button(target, window, cx);
        });
        self.named(button, target, name)
    }

    /// The same for an icon, whose tooltip has its words.
    pub(super) fn tool(self, button: kit::Button, target: Target, name: &str) -> Stateful<Div> {
        self.command(button, target, name, None)
            .tooltip(kit::tooltip(self.style.theme, name.to_owned()))
    }

    /// A command that only this page knows. Its accessibility node keeps the
    /// exact step it was painted with.
    pub(in crate::windows_app::view) fn step(
        self,
        control: Stateful<Div>,
        name: &str,
        step: Step,
    ) -> Stateful<Div> {
        self.choice(control, name, Choice::Meeting(step))
    }

    /// The same for the screen question and Presentation.
    pub(in crate::windows_app::view) fn choice(
        self,
        control: Stateful<Div>,
        name: &str,
        choice: Choice,
    ) -> Stateful<Div> {
        let name = name.to_owned();
        let painted = choice.clone();
        self.act(control, move |view, window, cx| {
            choice.clone().invoke(view, window, cx);
        })
        .relative()
        .when_some(self.frame, |control, frame| {
            control.child(frame.choice_marker(name, Some(painted)))
        })
    }
}
