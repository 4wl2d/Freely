//! Shared GPUI controls. The dense setup rows and meeting toolbar have
//! different sizing, but use the same keyboard and focus conventions.
use super::meeting::text_width;
use super::PanelView;
use crate::appearance::{theme, PANEL_GAP, PANEL_INSET};
use crate::native::meeting_accessibility::{
    Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::{self, joined};
use freely_desktop::theme::{radius, space, text as type_scale, Theme, Tone};
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, ClickEvent, Context, Div, FontWeight, KeyDownEvent,
    SharedString, Stateful, Window,
};

/// Whether a press was meant for the control under the pointer. The second
/// press of a double click lands on whatever the first one put there: the
/// next page's button, or the answer to a question nobody has read.
pub(crate) fn meant(press: &ClickEvent) -> bool {
    press.click_count() < 2
}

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

/// How much of the privacy state the pill spells out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrivacyWords {
    /// "Privacy on · Limited" or "Privacy off".
    Full,
    /// "Privacy on" with a warning mark, or "Privacy off".
    Short,
    /// The shield alone.
    Icon,
}

/// The words of the privacy toggle: the full ones, which are also its
/// accessible name, and the short ones.
pub(super) fn privacy_words(on: bool, language: MeetingLanguage) -> (&'static str, &'static str) {
    if on {
        (
            text(language, "Privacy on · Limited", "Защита вкл. · Частично"),
            text(language, "Privacy on", "Защита вкл."),
        )
    } else {
        let off = text(language, "Privacy off", "Защита выкл.");
        (off, off)
    }
}

/// The width of a small button with these words, as kit draws it.
pub(super) fn small_button_width(label: &str, icon: bool, rem: f32) -> f32 {
    let icon = if icon { 0.875 * rem + space::S } else { 0.0 };
    2.0 * 0.625 * rem + icon + text_width(label, rem)
}

/// The width of the privacy toggle, as [`PanelView::privacy_pill`] draws it.
pub(super) fn privacy_width(
    on: bool,
    words: PrivacyWords,
    language: MeetingLanguage,
    rem: f32,
) -> f32 {
    let (full, short) = privacy_words(on, language);
    match words {
        PrivacyWords::Full => small_button_width(full, true, rem),
        PrivacyWords::Short if on => small_button_width(short, true, rem) + 0.875 * rem + space::S,
        PrivacyWords::Short => small_button_width(short, true, rem),
        PrivacyWords::Icon => 1.625 * rem,
    }
}

impl PanelView {
    pub(super) fn privacy_warning(&self) -> &'static str {
        text(
            self.settings_language(),
            "macOS may still record Freely. Check the shared view or video.",
            "В записи экрана macOS Freely может быть виден. Проверьте показ или видео.",
        )
    }

    /// What the privacy toggle does in its current state: the limitation
    /// while privacy is on, what turning it on asks of macOS while it is off.
    pub(super) fn privacy_help(&self) -> &'static str {
        if self.capture_privacy {
            self.privacy_warning()
        } else {
            text(
                self.settings_language(),
                "Ask macOS to exclude Freely from screenshots, screen sharing and recording.",
                "Попросить macOS скрывать Freely на снимках, при показе экрана и в записи.",
            )
        }
    }

    /// The screen-privacy toggle: quiet while it is off, a mint shield while
    /// it is on. Shorter forms keep the full words in the tooltip and the
    /// accessible name.
    pub(super) fn privacy_pill(
        &self,
        frame: Option<&AccessibilityFrame>,
        words: PrivacyWords,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let on = self.capture_privacy;
        let (label, short) = privacy_words(on, self.settings_language());
        let glyph = if on { Icon::Shield } else { Icon::ShieldOff };
        let button = match words {
            PrivacyWords::Full => kit::button("capture-privacy", label).icon(glyph),
            // The mark stands for the word "Limited".
            PrivacyWords::Short if on => kit::button("capture-privacy", short)
                .icon(glyph)
                .trailing(Icon::Warning),
            PrivacyWords::Short => kit::button("capture-privacy", short).icon(glyph),
            PrivacyWords::Icon => kit::icon_button("capture-privacy", glyph),
        };
        let help = self.privacy_help();
        let tooltip = if words == PrivacyWords::Full {
            help.to_owned()
        } else {
            format!("{label}. {help}")
        };
        let control = MeetingPanelControl::SetCapturePrivacy(!on);
        button
            .role(Role::Quiet)
            .pressed(on)
            .size(Size::Small)
            .build(theme)
            .rounded_full()
            // "Off" is the usual state, so it stays in the background.
            .when(!on && !theme.system_colors, |pill| {
                pill.text_color(rgb(theme.palette.muted))
            })
            .tooltip(kit::tooltip(theme, tooltip))
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(control.message());
            }))
            .relative()
            .when_some(frame, |pill, frame| {
                pill.child(frame.meeting_panel_marker(label, control, Some(help)))
            })
    }

    /// What privacy cannot promise, said once in a meeting. The shield and
    /// Settings keep it.
    pub(super) fn capture_note(
        &self,
        dismiss: Stateful<Div>,
        frame: Option<&AccessibilityFrame>,
    ) -> Div {
        let notice = self.privacy_warning();
        div()
            .relative()
            .flex()
            .flex_none()
            .items_start()
            .gap(px(space::M))
            .when_some(frame, |row, frame| {
                row.child(frame.marker(Target::CaptureNotice, notice.into(), None))
            })
            .child(
                kit::status_line(theme(), Tone::Warning, notice)
                    .flex_1()
                    .min_w_0(),
            )
            .child(dismiss)
    }
}

/// A message of the panel, drawn where it belongs in the page.
pub(super) struct Message {
    pub(super) tone: Tone,
    /// What happened.
    pub(super) title: SharedString,
    /// What it means, and what to do.
    pub(super) body: Option<SharedString>,
    /// The buttons that fix it.
    pub(super) fixes: Vec<AnyElement>,
    pub(super) dismiss: Option<AnyElement>,
}

impl Message {
    fn glyph(&self) -> Icon {
        match self.tone {
            Tone::Neutral | Tone::Accent => Icon::Info,
            Tone::Success => Icon::Success,
            Tone::Warning => Icon::Warning,
            Tone::Danger => Icon::Error,
            Tone::Insight => Icon::Hint,
        }
    }

    /// A pane for something that needs the person: the words at the left,
    /// the fix at the right and a cross to put it away.
    pub(super) fn pane(self, theme: Theme) -> Div {
        let p = theme.palette;
        let glyph = self.glyph();
        div()
            .flex()
            .flex_none()
            .items_start()
            .gap(px(space::M))
            .pl(px(space::L))
            .pr(px(space::M))
            .py(px(space::M))
            .rounded(px(radius::CARD))
            .bg(theme.control_fill())
            .when(theme.contrast, |pane| {
                pane.border_1().border_color(rgb(p.tone(self.tone)))
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .gap(px(space::M))
                    // One line of words stands level with the buttons.
                    .py(rems(0.1875))
                    .child(
                        icon_sized(glyph, rems(1.125))
                            .flex_none()
                            .mt(rems(0.0625))
                            .text_color(rgb(p.tone(self.tone))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(space::XXS))
                            .text_size(type_scale::body())
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .child(self.title),
                            )
                            .children(
                                self.body
                                    .map(|body| div().text_color(rgb(p.muted)).child(body)),
                            ),
                    ),
            )
            .children(self.fixes)
            .children(self.dismiss)
    }

    /// One quiet line for good news and for what can wait. In a narrow panel
    /// its words may take a second and a third one.
    pub(super) fn line(self, theme: Theme) -> Div {
        let p = theme.palette;
        let glyph = self.glyph();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::S))
            .min_h(Size::Small.height())
            .px(px(space::XS))
            .text_size(type_scale::body())
            .child(
                icon_sized(glyph, rems(1.))
                    .flex_none()
                    .text_color(rgb(match self.tone {
                        Tone::Neutral => p.muted,
                        tone => p.tone(tone),
                    })),
            )
            .child({
                // Without a fix the line has to say what to do.
                let words = match self.body.filter(|_| self.fixes.is_empty()) {
                    Some(body) => SharedString::from(joined(&self.title, &body)),
                    None => self.title,
                };
                page::text_lines::cut(3, move || words.clone())
                    .flex_1()
                    .text_color(rgb(p.ink))
            })
            .children(self.fixes)
            .children(self.dismiss)
    }
}

#[cfg(test)]
#[test]
fn only_the_first_press_of_a_double_click_is_meant_for_the_page_it_opens() {
    let press = |click_count| {
        ClickEvent::Mouse(gpui::MouseClickEvent {
            down: gpui::MouseDownEvent {
                click_count,
                ..Default::default()
            },
            up: gpui::MouseUpEvent {
                click_count,
                ..Default::default()
            },
        })
    };
    assert!(meant(&press(1)));
    assert!(!meant(&press(2)));
    assert!(!meant(&press(3)));
    // Return and Space press once each time.
    assert!(meant(&ClickEvent::default()));
}

pub(super) fn panel_surface() -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .rounded(px(radius::PANEL))
        .p(px(PANEL_INSET))
        .gap(px(PANEL_GAP))
        .text_color(rgb(theme().palette.ink))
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
    move_keyboard(key.modifiers.shift, window, cx);
}

/// Gives the keyboard to the control before or after the one that has it, and
/// brings that into sight.
pub(crate) fn move_keyboard(backwards: bool, window: &mut Window, cx: &mut gpui::App) {
    if backwards {
        window.focus_prev();
    } else {
        window.focus_next();
    }
    page::show_keyboard(window, cx);
}
