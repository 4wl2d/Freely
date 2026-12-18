use crate::windows_app::accessibility::{
    Choice as AccessibilityChoice, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::contrast::Palette;
use crate::windows_app::SetupWindow;
use freely_core::AudioSource;
use freely_desktop::backdrop::Backdrop;
use freely_storage::InterfaceLanguage;
use gpui::{
    div, prelude::*, rgb, Context, Div, ElementId, SharedString, Stateful, Window, WindowAppearance,
};

#[derive(Clone, Copy)]
pub(in crate::windows_app) struct Style {
    pub(super) language: InterfaceLanguage,
    pub(super) contrast: Option<Palette>,
    pub(super) canvas: u32,
    pub(super) backdrop: Backdrop,
    pub(super) surface: u32,
    pub(super) ink: u32,
    pub(super) muted: u32,
    pub(super) outline: u32,
    pub(super) accent: u32,
    warning: u32,
}

impl Style {
    pub(in crate::windows_app) fn action_colors(self) -> freely_desktop::action_menu::Colors {
        freely_desktop::action_menu::Colors {
            panel: self.surface,
            ink: self.ink,
            muted: self.muted,
            accent: self.accent,
            danger: self.warning,
        }
    }

    pub(super) fn actions_button(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        compact: bool,
    ) -> Stateful<Div> {
        let full_label = self.t("Actions · Ctrl+K", "Действия · Ctrl+K");
        self.window_control(
            cx,
            "open-actions",
            if compact {
                self.t("Actions", "Действия")
            } else {
                full_label
            },
            false,
            SetupWindow::toggle_actions,
        )
        .when_some(frame, |button, frame| {
            button.relative().child(frame.marker(
                AccessibilityTarget::OpenActions,
                full_label.into(),
                None,
            ))
        })
    }

    pub(super) fn destructive(self, button: Stateful<Div>) -> Stateful<Div> {
        button
            .text_color(rgb(self.warning))
            .border_color(rgb(self.warning))
    }

    pub(in crate::windows_app) fn russian(self) -> bool {
        self.language == InterfaceLanguage::Russian
    }

    pub(super) fn new(
        window: &Window,
        language: InterfaceLanguage,
        opacity: f64,
        cx: &Context<SetupWindow>,
    ) -> Self {
        let contrast = Palette::current(cx);
        let (canvas, surface, ink, muted, outline, accent, warning) =
            match (contrast, window.appearance()) {
                (Some(colors), _) => (
                    colors.background,
                    colors.background,
                    colors.text,
                    colors.text,
                    colors.text,
                    colors.text,
                    colors.text,
                ),
                (None, WindowAppearance::Dark | WindowAppearance::VibrantDark) => (
                    0x111317, 0x22252b, 0xf0f3f8, 0xccd7e8, 0x424b59, 0xa6ceff, 0xffb4aa,
                ),
                _ => (
                    0xf4f6fa, 0xffffff, 0x171e2b, 0x374255, 0xc6cdd8, 0x0b438b, 0xa02922,
                ),
            };
        Self {
            language,
            contrast,
            canvas,
            backdrop: Backdrop::new(canvas, if contrast.is_none() { opacity } else { 1. }),
            surface,
            ink,
            muted,
            outline,
            accent,
            warning,
        }
    }

    pub(in crate::windows_app) fn t(
        self,
        english: &'static str,
        russian: &'static str,
    ) -> &'static str {
        match self.language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        }
    }

    pub(in crate::windows_app) fn muted(self, text: impl Into<SharedString>) -> Div {
        div()
            .text_sm()
            .text_color(rgb(self.muted))
            .child(text.into())
    }

    pub(super) fn window_feedback(
        self,
        text: impl Into<String>,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let text = text.into();
        self.muted(text.clone())
            .when_some(accessibility, |status, frame| {
                status.relative().child(frame.marker(
                    AccessibilityTarget::WindowFeedback,
                    text,
                    None,
                ))
            })
    }

    pub(in crate::windows_app) fn card(self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(self.outline))
            .bg(self.backdrop.card(self.surface))
            .p_4()
    }

    pub(in crate::windows_app) fn control(
        self,
        cx: &Context<SetupWindow>,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        emphasis: bool,
        apply: impl Fn(&mut SetupWindow, &mut Context<SetupWindow>) + 'static,
    ) -> Stateful<Div> {
        self.window_control(cx, id, text, emphasis, move |view, _, cx| apply(view, cx))
    }

    pub(in crate::windows_app) fn choice_control(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        emphasis: bool,
        action: AccessibilityChoice,
    ) -> Stateful<Div> {
        let label = label.into();
        let painted = action.clone();
        self.window_control(cx, id, label.clone(), emphasis, move |view, window, cx| {
            action.clone().invoke(view, window, cx);
        })
        .when_some(frame, |button, frame| {
            button
                .relative()
                .child(frame.choice_marker(label.to_string(), Some(painted)))
        })
    }

    pub(in crate::windows_app) fn choice_label(
        self,
        frame: Option<&AccessibilityFrame>,
        label: impl Into<String>,
    ) -> Div {
        let label = label.into();
        self.muted(label.clone()).when_some(frame, |row, frame| {
            row.relative().child(frame.choice_marker(label, None))
        })
    }

    pub(in crate::windows_app) fn setup_control(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        target: AccessibilityTarget,
        id: impl Into<ElementId>,
        label: &str,
        emphasis: bool,
    ) -> Stateful<Div> {
        self.window_control(
            cx,
            id,
            label.to_owned(),
            emphasis,
            move |view, window, cx| {
                crate::windows_app::accessibility::invoke_setup(target, view, window, cx)
            },
        )
        .when_some(frame, |button, frame| {
            button
                .relative()
                .child(frame.marker(target, label.to_owned(), None))
        })
        .when(
            emphasis
                && (target.guide_action().is_some()
                    || matches!(
                        target,
                        AccessibilityTarget::GuideRefresh
                            | AccessibilityTarget::DownloadModel
                            | AccessibilityTarget::RetryModel
                            | AccessibilityTarget::VerifyModel
                            | AccessibilityTarget::StartMeeting
                    )),
            |button| {
                button
                    .px_4()
                    .py_2()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .bg(rgb(self.accent))
                    .text_color(rgb(self.canvas))
            },
        )
    }

    pub(super) fn meeting_panel_button(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        target: AccessibilityTarget,
        id: &'static str,
        label: &'static str,
        emphasis: bool,
    ) -> Stateful<Div> {
        self.window_control(cx, id, label, emphasis, move |view, window, cx| {
            view.invoke_meeting_panel_button(target, window, cx);
        })
        .when_some(frame, |button, frame| {
            button
                .relative()
                .child(frame.marker(target, label.into(), None))
        })
    }

    pub(super) fn model_status(
        self,
        frame: Option<&AccessibilityFrame>,
        label: impl Into<String>,
    ) -> Div {
        let label = label.into();
        self.muted(label.clone()).when_some(frame, |row, frame| {
            row.relative()
                .child(frame.marker(AccessibilityTarget::ModelStatus, label, None))
        })
    }

    pub(in crate::windows_app) fn window_control(
        self,
        cx: &Context<SetupWindow>,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        emphasis: bool,
        apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
    ) -> Stateful<Div> {
        let ink = rgb(if emphasis { self.accent } else { self.ink });
        div()
            .id(id)
            .tab_index(0)
            .cursor_pointer()
            .rounded_md()
            .px_2()
            .py_1()
            .border_1()
            .border_color(rgb(if emphasis { self.accent } else { self.outline }))
            .bg(rgb(self.surface))
            .text_color(ink)
            .hover(move |style| match self.contrast {
                Some(colors) => style
                    .bg(rgb(colors.highlight))
                    .text_color(rgb(colors.highlight_text)),
                None => style.bg(rgb(self.canvas)).text_color(ink),
            })
            .focus(move |style| match self.contrast {
                Some(colors) => style
                    .border_2()
                    .bg(rgb(colors.highlight))
                    .text_color(rgb(colors.highlight_text)),
                None => style
                    .border_color(rgb(self.accent))
                    .bg(rgb(self.canvas))
                    .text_color(ink),
            })
            .child(text.into())
            // GPUI invokes the focused element's click handler on Enter or Space.
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.actions.is_none() && this.settings_accepts_control(window) {
                    apply(this, window, cx);
                }
            }))
    }

    pub(super) fn source_name(self, source: AudioSource) -> &'static str {
        match source {
            AudioSource::LocalUser => self.t("Microphone", "Микрофон"),
            AudioSource::SystemAudio => self.t("Computer audio", "Звук компьютера"),
        }
    }

    pub(super) fn alternate_language(self) -> &'static str {
        self.t("Русский", "English")
    }
}

pub(super) fn transcription_status(
    status: &'static str,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
) -> Div {
    style.muted(status).when_some(accessibility, |row, frame| {
        row.relative().child(frame.marker(
            AccessibilityTarget::AnswerModeStatus,
            status.into(),
            None,
        ))
    })
}
