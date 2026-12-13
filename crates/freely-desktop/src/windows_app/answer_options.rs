use super::accessibility::{Frame, Target};
use super::settings_window::Section;
use super::view::Style;
use super::{Desktop, SetupWindow};
use freely_desktop::answer_preferences::{Action, Options};
use freely_storage::InterfaceLanguage;
use gpui::{div, prelude::*, Context, Div, Window};

impl SetupWindow {
    pub(super) fn edit_answer_option(
        &mut self,
        expected: &Options,
        action: Action,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !window.is_window_active()
            || !self.can_open_settings()
            || !self
                .settings_for_window(window)
                .is_some_and(|settings| settings.section == Section::Answers)
        {
            return;
        }
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        if Options::new(&desktop.settings) != *expected {
            return;
        }
        desktop.error = desktop.edit_settings_checked(|settings| {
            expected.apply(action, settings)?;
            Ok(())
        }).err().map(|_| match desktop.settings.interface_language {
            InterfaceLanguage::English => "Could not save answer settings. Reopen Freely to check the connection.".into(),
            InterfaceLanguage::Russian => "Не удалось сохранить настройки ответов. Откройте Freely заново и проверьте подключение.".into(),
        });
        cx.notify();
    }
}

pub(super) fn render(
    desktop: &Desktop,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let options = Options::new(&desktop.settings);
    let status = options.summary(style.russian());
    style
        .box_()
        .child(style.muted(status.clone()).when_some(frame, |row, frame| {
            row.relative()
                .child(frame.marker(Target::AnswerOptionsStatus, status, None))
        }))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(options.actions().map(|action| {
                    let expected = options.clone();
                    let label = action.label(style.russian());
                    style
                        .window_control(
                            cx,
                            action.label(false),
                            label,
                            false,
                            move |view, window, cx| {
                                view.edit_answer_option(&expected, action, window, cx);
                            },
                        )
                        .when_some(frame, |button, frame| {
                            button.relative().child(frame.marker(
                                Target::for_answer_option(action),
                                label.into(),
                                None,
                            ))
                        })
                })),
        )
}
