//! Meeting preferences: the few settings a running meeting can change, and
//! the ones that wait for the next one.
use super::Page;
use crate::windows_app::accessibility::Target;
use crate::windows_app::view::controls::{target_row, Row};
use crate::windows_app::view::languages::{render_answer_language, render_whisper_language};
use crate::windows_app::view::page::{rows, stack, way_back, whole, Screen};
use crate::windows_app::AnswerLanguageOwner;
use freely_desktop::kit::Mark;
use freely_desktop::theme::space;
use gpui::{prelude::*, px};

impl Page<'_> {
    pub(super) fn preferences(self) -> Screen {
        let style = self.style;
        let live = self.live;
        let cx = self.cx;
        let shortcuts = (live.has_answers && !live.screen_blocks()).then(|| {
            let row = Row::new(
                "change-live-hint-shortcut",
                Mark::Disclosure,
                false,
                style.t("Shortcuts and panel", "Клавиши и фон панели"),
            )
            .detail(style.t(
                "The Hint shortcut and how clear the panel is",
                "Сочетание для подсказки и прозрачность панели",
            ));
            target_row(style, cx, self.frame, row, Target::OpenShortcuts)
        });
        let context = Row::new(
            "configure-meeting-context",
            Mark::Disclosure,
            false,
            style.t("Context and instructions", "Контекст и инструкции"),
        )
        .detail(style.t(
            "For your next meeting: what your AI should know",
            "Для следующей встречи: что должен знать ваш ИИ",
        ));
        let context = target_row(style, cx, self.frame, context, Target::OpenMeetingContext);
        let body = stack()
            .gap(px(space::XL))
            .child(rows().children(shortcuts).child(context))
            .when_some(
                self.view.next_answer_language(),
                |page, (session, saved)| {
                    page.child(whole(render_answer_language(
                        AnswerLanguageOwner::Meeting(session),
                        saved,
                        self.frame,
                        style,
                        cx,
                    )))
                },
            )
            .when_some(
                self.view.next_whisper_language(),
                |page, (session, model, saved)| {
                    page.child(whole(render_whisper_language(
                        saved,
                        Some((session, model)),
                        self.frame,
                        style,
                        cx,
                    )))
                },
            );
        let back = style.t("Back to the meeting", "Назад к встрече");
        Screen::new(
            "meeting-panel",
            style.t("Meeting preferences", "Параметры встречи"),
            body,
        )
        .scroll(&live.view.page_scroll)
        .back(Some(way_back(
            "close-meeting-preferences",
            back,
            false,
            |button| {
                let button = self.act(button, |view, window, cx| {
                    view.invoke_meeting_panel_button(Target::CloseMeetingPreferences, window, cx);
                });
                self.named(button, Target::CloseMeetingPreferences, back)
            },
        )))
    }
}
