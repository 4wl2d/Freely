//! Capture exclusion is a live, app-wide request. The full-display lock hides
//! the local panel and has a separate confirmation and recovery path.
use super::Style;
use crate::windows_app::accessibility::{Choice, Frame, Target};
use crate::windows_app::capture_privacy::Status;
use crate::windows_app::SetupWindow;
use gpui::{div, prelude::*, Context, Div, FontWeight, Stateful};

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
    pub(super) fn privacy_toggle(
        self,
        status: Status,
        frame: Option<&Frame>,
        cx: &Context<SetupWindow>,
    ) -> Stateful<Div> {
        self.choice_control(
            cx,
            frame,
            "capture-privacy",
            label(status, self.russian()),
            status.enabled || status.failed,
            Choice::Privacy(status),
        )
        .when(status.enabled || status.failed, |button| {
            button.font_weight(FontWeight::SEMIBOLD)
        })
    }

    pub(super) fn privacy_notice(
        self,
        status: Status,
        compact: bool,
        frame: Option<&Frame>,
        cx: &Context<SetupWindow>,
    ) -> Option<Div> {
        let message = match (status.failed, status.enabled) {
            (true, true) => self.t(
                "Windows could not exclude every window. Freely may be visible.",
                "Windows не удалось скрыть все окна. Freely может быть видно.",
            ),
            (true, false) => self.t(
                "Windows could not restore every window. Some may still be excluded.",
                "Windows не удалось вернуть все окна в захват. Некоторые могут оставаться скрытыми.",
            ),
            (false, true) if compact => self.t(
                "Some tools may still capture Freely. Check the preview.",
                "Freely может попасть в кадр. Проверьте предпросмотр.",
            ),
            (false, true) => self.t(
                "Some tools can still capture Freely. Check the shared view or recording.",
                "Некоторые программы могут захватить Freely. Проверьте показ или запись.",
            ),
            (false, false) => return None,
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    self.muted(if compact {
                        self.t("Check preview", "Проверьте показ")
                    } else {
                        message
                    })
                    .when_some(frame, |notice, frame| {
                        notice.relative().child(frame.marker(
                            Target::PrivacyStatus,
                            message.into(),
                            None,
                        ))
                    }),
                )
                .when(status.failed, |row| {
                    row.child(self.choice_control(
                        cx,
                        frame,
                        "retry-capture-privacy",
                        self.t("Retry privacy", "Повторить попытку"),
                        false,
                        Choice::RetryPrivacy(status),
                    ))
                }),
        )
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
