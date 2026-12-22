//! Capture exclusion is a live, app-wide request. The full-display lock hides
//! the local panel and has a separate confirmation and recovery path.
use super::controls;
use super::page;
use super::Style;
use crate::windows_app::accessibility::{Choice, Frame, Target};
use crate::windows_app::capture_privacy::Status;
use crate::windows_app::SetupWindow;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::theme::Tone;
use gpui::{prelude::*, rgb, Context, Div, Stateful};

fn label(status: Status, russian: bool) -> &'static str {
    match (status.enabled, status.failed, russian) {
        (false, false, false) => "Privacy off",
        (false, false, true) => "Защита выкл.",
        (true, false, false) => "Privacy on",
        (true, false, true) => "Защита вкл.",
        (false, true, false) => "Privacy off · Check capture",
        (false, true, true) => "Защита выкл. · Проверьте показ",
        (true, true, false) => "Privacy on · Check capture",
        (true, true, true) => "Защита вкл. · Проверьте показ",
    }
}

impl Style {
    /// The words of the privacy toggle.
    pub(super) fn privacy_label(self, status: Status) -> &'static str {
        label(status, self.russian())
    }

    /// The privacy toggle, quiet while it is off, as on the Mac. The shield
    /// and the words carry the state, and a native failure adds "Check
    /// capture" in the warning tone. Without its words it keeps them as the
    /// tooltip and the accessible name, and the same element id, so focus
    /// stays on it when the form changes.
    pub(super) fn privacy_switch(
        self,
        status: Status,
        words: bool,
        frame: Option<&Frame>,
        cx: &Context<SetupWindow>,
    ) -> Stateful<Div> {
        let theme = self.theme;
        let name = label(status, self.russian());
        let glyph = if status.enabled {
            Icon::Shield
        } else {
            Icon::ShieldOff
        };
        let button = if words {
            kit::button("capture-privacy", name).icon(glyph)
        } else {
            kit::icon_button("capture-privacy", glyph)
        };
        let help = self.privacy_message(status).unwrap_or_else(|| {
            self.t(
                "Ask Windows to exclude Freely from screenshots, screen sharing and recording.",
                "Попросить Windows скрывать Freely на снимках, при показе экрана и в записи.",
            )
        });
        let tooltip = if words {
            help.to_owned()
        } else {
            page::joined(name, help)
        };
        let control = button
            .role(Role::Quiet)
            .pressed(status.enabled)
            .size(Size::Small)
            .build(theme)
            .flex_none()
            .rounded_full()
            // "Off" is the usual state, so it stays in the background.
            .when(
                !status.enabled && !status.failed && !theme.system_colors,
                |control| control.text_color(rgb(theme.palette.muted)),
            )
            .when(status.failed, |control| {
                control.text_color(rgb(theme.palette.tone(Tone::Warning)))
            })
            .tooltip(kit::tooltip(theme, tooltip));
        let painted = Choice::Privacy(status);
        controls::activate(control, true, cx, move |view, window, cx| {
            Choice::Privacy(status).invoke(view, window, cx);
        })
        .when_some(frame, |control, frame| {
            control
                .relative()
                .child(frame.choice_marker(name.to_owned(), Some(painted)))
        })
    }

    /// What privacy cannot promise now, in one sentence.
    fn privacy_message(self, status: Status) -> Option<&'static str> {
        Some(match (status.failed, status.enabled) {
            (true, true) => self.t(
                "Windows could not exclude every window. Freely may be visible.",
                "Windows не удалось скрыть все окна. Freely может быть виден.",
            ),
            (true, false) => self.t(
                "Windows could not restore every window. Some may still be excluded.",
                "Windows не удалось снова показать все окна на снимках. Некоторые могут оставаться скрытыми.",
            ),
            (false, true) => self.t(
                "Some tools may still show Freely. Check what others see.",
                "Freely может быть виден. Проверьте, что видят другие.",
            ),
            (false, false) => return None,
        })
    }

    /// Privacy that Windows refused, with the way to try again. It stays in
    /// sight on every page. What a working privacy cannot promise is said
    /// only in a running meeting, on the Privacy page of Settings and in the
    /// toggle's tooltip, as on the Mac.
    pub(super) fn privacy_failure(
        self,
        status: Status,
        frame: Option<&Frame>,
        cx: &Context<SetupWindow>,
    ) -> Option<Div> {
        let message = self.privacy_message(status).filter(|_| status.failed)?;
        let (en, ru) = retry_privacy(status.enabled);
        let retry = self.t(en, ru);
        let retry = controls::choice_button(
            self,
            cx,
            frame,
            retry,
            kit::button("retry-capture-privacy", retry)
                .role(Role::Secondary)
                .size(Size::Small)
                .icon(Icon::Retry),
            Choice::RetryPrivacy(status),
        )
        .into_any_element();
        let line = page::trouble(Tone::Warning, message, Some(retry));
        Some(
            line.relative().children(
                frame.map(|frame| frame.marker(Target::PrivacyStatus, message.into(), None)),
            ),
        )
    }

    /// What a working privacy cannot promise. A `low` window has one line
    /// for it.
    pub(super) fn privacy_limit(self, status: Status, low: bool) -> Option<&'static str> {
        let limit = self
            .privacy_message(status)
            .filter(|_| status.enabled && !status.failed)?;
        Some(if low {
            self.t(
                "Others may still see Freely",
                "Freely может быть виден другим",
            )
        } else {
            limit
        })
    }
}

/// The way to try again, named by what was asked of Windows. The banner, the
/// strip and Actions have the same words.
pub(in crate::windows_app) fn retry_privacy(enabled: bool) -> (&'static str, &'static str) {
    if enabled {
        ("Retry privacy", "Включить защиту ещё раз")
    } else {
        ("Retry privacy", "Выключить защиту ещё раз")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_labels_distinguish_the_request_and_any_native_failure() {
        for russian in [false, true] {
            let mut labels = std::collections::HashSet::new();
            for enabled in [false, true] {
                for failed in [false, true] {
                    let title = label(Status { enabled, failed }, russian);
                    assert!(labels.insert(title));
                    assert_eq!(title.contains('·'), failed);
                }
            }
        }
    }
}
