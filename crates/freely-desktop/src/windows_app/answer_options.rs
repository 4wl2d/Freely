use super::accessibility::{Choice as Published, Frame, Target};
use super::settings_window::{parts, rows, Section};
use super::view::Style;
use super::{Desktop, SetupWindow};
use freely_core::AnswerStyle;
use freely_desktop::answer_preferences::{
    about_words, approximate_words, reasoning_label, style_label, Action, Choice, Options,
    RATE_STEP, REASONING_LEVELS,
};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role};
use freely_desktop::page::{heading, stack};
use freely_desktop::theme::{space, weight, Tone};
use freely_storage::{InterfaceLanguage, XaiReasoningEffort};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, Stateful, Window};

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
        desktop.error = desktop
            .edit_settings_checked(|settings| {
                expected.apply(action, settings)?;
                Ok(())
            })
            .err()
            .map(|_| save_failed(desktop.settings.interface_language));
        cx.notify();
    }

    /// The same against the saved options, for UI Automation: the bridge has
    /// already checked that they are the ones the page was drawn with.
    pub(super) fn choose_saved_answer_option(
        &mut self,
        choice: Choice,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(desktop) = &self.desktop {
            let expected = Options::new(&desktop.settings);
            self.choose_answer_option(&expected, choice, window, cx);
        }
    }

    /// Pick an answer style, a length or a reasoning level directly. Picking the value
    /// already in use changes nothing.
    pub(super) fn choose_answer_option(
        &mut self,
        expected: &Options,
        choice: Choice,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !expected.allows_choice(choice)
            || !window.is_window_active()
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
        desktop.error = desktop
            .edit_settings_checked(|settings| {
                expected.choose(choice, settings)?;
                Ok(())
            })
            .err()
            .map(|_| save_failed(desktop.settings.interface_language));
        cx.notify();
    }
}

fn save_failed(language: InterfaceLanguage) -> String {
    match language {
        InterfaceLanguage::English => {
            "Could not save answer settings. Reopen Freely to check the connection.".into()
        }
        InterfaceLanguage::Russian => {
            "Не удалось сохранить настройки ответов. Откройте Freely заново и проверьте подключение.".into()
        }
    }
}

/// Whether the page shows this direct choice: every answer style, and the
/// reasoning levels and lengths that the connection has.
pub(super) fn offers(options: &Options, choice: Choice) -> bool {
    match choice {
        Choice::Style(_) => true,
        Choice::Reasoning(_) => options.reasoning().is_some(),
        Choice::NormalCap(cap) => options.cap_choices(false).contains(&cap),
        Choice::DetailedCap(cap) => options.cap_choices(true).contains(&cap),
    }
}

/// How answers behave: one group whose rows change something at once.
pub(super) fn render(
    desktop: &Desktop,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let options = Options::new(&desktop.settings);
    let page = Page {
        options: &options,
        frame,
        style,
        cx,
    };
    let theme = style.theme;
    let applies = style.t(
        "Applies from the next meeting.",
        "Применяется со следующей встречи.",
    );
    let mut group = rows::untitled().row(page.styles()).row(page.rate());
    if let Some((normal, detailed)) = options.token_caps() {
        group = group
            .row(page.length(
                false,
                style.t("Normal answer length", "Длина обычного ответа"),
                normal,
            ))
            .row(page.length(
                true,
                style.t("Detailed answer length", "Длина подробного ответа"),
                detailed,
            ));
    }
    if let Some(current) = options.reasoning() {
        group = group.row(page.reasoning(current));
    }
    group = group.row(page.automatic());
    if options.automatic() {
        group = group
            .row(page.switch(
                "answer-microphone",
                style.t(
                    "Microphone can trigger answers",
                    "Запуск ответов от микрофона",
                ),
                options.microphone(),
                (Action::EnableMicrophone, Action::DisableMicrophone),
                None,
            ))
            .row(page.switch(
                "answer-speculation",
                style.t(
                    "Early requests on partial speech",
                    "Ранние запросы до конца фразы",
                ),
                options.speculative(),
                (Action::EnableSpeculation, Action::DisableSpeculation),
                Some((
                    kit::switch_tone(options.speculative()),
                    options.speculation_disclosure(style.russian()),
                )),
            ));
    }
    stack()
        .flex_none()
        .gap(px(space::M))
        .child(heading(
            stack()
                .gap(px(space::XXS))
                .child(kit::heading(
                    theme,
                    style.t("How answers behave", "Как ведут себя ответы"),
                ))
                // The recipient stands in the connection above. UI Automation
                // reads the whole of it here.
                .child(kit::help(theme, applies).when_some(frame, |line, frame| {
                    line.relative().child(frame.marker(
                        Target::AnswerOptionsStatus,
                        options.summary(style.russian()),
                        None,
                    ))
                })),
        ))
        .child(group.build(theme))
}

struct Page<'a> {
    options: &'a Options,
    frame: Option<&'a Frame>,
    style: Style,
    cx: &'a Context<'a, SetupWindow>,
}

impl Page<'_> {
    /// Options side by side. The chosen one is lit and bold, never colour
    /// alone, and UI Automation reads each as a radio button with its state.
    /// Pressing the one in use changes nothing.
    fn segments(
        &self,
        group: &'static str,
        prefix: &'static str,
        current: Choice,
        choices: impl IntoIterator<Item = (Choice, String)>,
    ) -> Div {
        let russian = self.style.russian();
        kit::segmented(self.style.theme)
            .flex_wrap()
            .children(
                choices
                    .into_iter()
                    .enumerate()
                    .map(|(index, (choice, label))| {
                        let selected = choice == current;
                        let name = match choice {
                            Choice::NormalCap(cap) | Choice::DetailedCap(cap) => {
                                format!("{group} · {label} · {}", about_words(cap, russian))
                            }
                            Choice::Style(_) | Choice::Reasoning(_) => format!("{group} · {label}"),
                        };
                        let marker =
                            self.frame
                                .map(|frame| match Target::for_answer_choice(choice) {
                                    Some(target) => frame
                                        .row_marker(target, name, Mark::Radio, selected)
                                        .into_any_element(),
                                    None => frame
                                        .choice_row_marker(
                                            name,
                                            Published::AnswerLength(choice),
                                            Mark::Radio,
                                            selected,
                                        )
                                        .into_any_element(),
                                });
                        let expected = self.options.clone();
                        parts::on_activate(
                            kit::segment(self.style.theme, (prefix, index), label, selected),
                            self.cx,
                            move |view, window, cx| {
                                view.choose_answer_option(&expected, choice, window, cx);
                            },
                        )
                        .relative()
                        .children(marker)
                    }),
            )
    }

    fn styles(&self) -> Div {
        let title = self.style.t("Answer style", "Стиль ответа");
        let russian = self.style.russian();
        rows::setting(
            self.style.theme,
            title,
            None::<&str>,
            self.segments(
                title,
                "answer-style",
                Choice::Style(self.options.style()),
                AnswerStyle::ALL
                    .map(|style| (Choice::Style(style), style_label(style, russian).to_owned())),
            ),
        )
    }

    fn length(&self, detailed: bool, title: &'static str, current: usize) -> Div {
        let (style, options, russian) = (self.style, self.options, self.style.russian());
        let choice = |cap| match detailed {
            false => Choice::NormalCap(cap),
            true => Choice::DetailedCap(cap),
        };
        rows::setting(
            style.theme,
            title,
            Some(format!(
                "{} {} {}",
                style.t("About", "Около"),
                approximate_words(current),
                style.t(
                    "words. The connection sets the limit.",
                    "слов. Предел задаёт подключение.",
                ),
            )),
            self.segments(
                title,
                if detailed {
                    "answer-detailed-cap"
                } else {
                    "answer-normal-cap"
                },
                choice(current),
                options
                    .cap_choices(detailed)
                    .into_iter()
                    .map(|cap| (choice(cap), options.length_name(cap, detailed, russian))),
            ),
        )
    }

    fn reasoning(&self, current: XaiReasoningEffort) -> Div {
        let style = self.style;
        let title = style.t("Reasoning", "Рассуждения");
        rows::setting(
            style.theme,
            title,
            Some(style.t(
                "How long xAI thinks before it answers.",
                "Сколько xAI думает перед ответом.",
            )),
            self.segments(
                title,
                "answer-reasoning",
                Choice::Reasoning(current),
                REASONING_LEVELS.map(|level| {
                    (
                        Choice::Reasoning(level),
                        reasoning_label(level, style.russian()).to_owned(),
                    )
                }),
            ),
        )
    }

    fn rate(&self) -> Div {
        let style = self.style;
        rows::setting(
            style.theme,
            style.t("Requests per minute", "Запросов в минуту"),
            Some(format!(
                "{} {RATE_STEP}",
                style.t("At most. Changes in steps of", "Не больше. Меняется шагом"),
            )),
            div()
                .flex()
                .items_center()
                .gap(px(space::M))
                .child(self.step(Action::LowerRate, Icon::Minus))
                .child(
                    div()
                        .min_w(rems(2.5))
                        .text_center()
                        .font_weight(weight::NAME)
                        .child(self.options.requests_per_minute().to_string()),
                )
                .child(self.step(Action::RaiseRate, Icon::Plus)),
        )
    }

    /// One side of the stepper. At the end of its range it stays in place,
    /// and its name says why it does nothing.
    fn step(&self, action: Action, glyph: Icon) -> Stateful<Div> {
        let style = self.style;
        let label = action.label(style.russian());
        let target = Target::for_answer_option(action).zip(self.frame);
        let button = kit::icon_button(action.label(false), glyph).role(Role::Secondary);
        if !self.options.allows(action) {
            let reason = style.t("Limit reached", "Достигнут предел");
            return button
                .disabled(true)
                .build(style.theme)
                .relative()
                .tooltip(kit::tooltip(style.theme, reason))
                .children(target.map(|(target, frame)| {
                    frame.disabled_marker(target, format!("{label} · {reason}"))
                }));
        }
        let expected = self.options.clone();
        parts::on_activate(
            button
                .build(style.theme)
                .tooltip(kit::tooltip(style.theme, label)),
            self.cx,
            move |view, window, cx| view.edit_answer_option(&expected, action, window, cx),
        )
        .relative()
        .children(target.map(|(target, frame)| frame.marker(target, label.to_owned(), None)))
    }

    /// Automatic answers, with why they wait or what they send and cost.
    fn automatic(&self) -> Div {
        let (style, options) = (self.style, self.options);
        let note = if options.destination().is_none() {
            Some((
                Tone::Neutral,
                style.t(
                    "Connect an AI to use these options.",
                    "Подключите ИИ, чтобы использовать эти параметры.",
                ),
            ))
        } else if !options.automatic_supported() {
            Some((
                Tone::Neutral,
                style.t(
                    "This connection answers only when you ask.",
                    "Это подключение отвечает только по запросу.",
                ),
            ))
        } else {
            options
                .automatic_disclosure(style.russian())
                .map(|disclosure| (kit::switch_tone(options.automatic()), disclosure))
        };
        self.switch(
            "answer-automatic",
            style.t(
                "Automatic answers and summaries",
                "Автоматические ответы и итоги",
            ),
            options.automatic(),
            (Action::EnableAutomatic, Action::DisableAutomatic),
            note,
        )
    }

    /// A row that is one switch, read by its name and whether it is on, and
    /// what it sends or costs under it.
    fn switch(
        &self,
        id: &'static str,
        title: &'static str,
        on: bool,
        (enable, disable): (Action, Action),
        note: Option<(Tone, &'static str)>,
    ) -> Div {
        let theme = self.style.theme;
        let action = if on { disable } else { enable };
        let target = Target::for_answer_option(action).zip(self.frame);
        let row =
            if self.options.allows(action) {
                let expected = self.options.clone();
                parts::on_activate(
                    rows::switch_row(theme, id, title, None::<&str>, on),
                    self.cx,
                    move |view, window, cx| view.edit_answer_option(&expected, action, window, cx),
                )
                .children(target.map(|(target, frame)| {
                    frame.row_marker(target, title.to_owned(), Mark::Check, on)
                }))
                .into_any_element()
            } else {
                let (p, system) = (theme.palette, theme.system_colors);
                rows::row()
                    .when(system, |row| row.text_color(rgb(p.disabled)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::XL))
                            .child(kit::row_text(theme, title, None::<&str>))
                            .child(kit::switch_track_off(theme, on)),
                    )
                    .children(target.map(|(target, frame)| {
                        let state = match (on, self.style.russian()) {
                            (true, false) => "On",
                            (false, false) => "Off",
                            (true, true) => "Вкл.",
                            (false, true) => "Выкл.",
                        };
                        frame.disabled_marker(target, format!("{title} · {state}"))
                    }))
                    .into_any_element()
            };
        stack()
            .flex_none()
            .child(row)
            .children(note.map(|(tone, copy)| {
                rows::switch_note(parts::readable(
                    rows::caution(theme, tone, copy),
                    self.frame,
                    copy,
                ))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::DesktopSettings;

    #[test]
    fn answer_lengths_are_offered_as_far_as_the_connection_goes() {
        let mut settings = DesktopSettings::default();
        assert!(!offers(&Options::new(&settings), Choice::NormalCap(512)));
        settings.local_answer = Some(local_answer());
        let options = Options::new(&settings);
        let (normal, detailed) = options.token_caps().unwrap();
        // The length in use is always one of the choices.
        assert!(offers(&options, Choice::NormalCap(normal)));
        assert!(offers(&options, Choice::DetailedCap(detailed)));
        assert!(!offers(&options, Choice::NormalCap(normal + 1)));
        for detailed in [false, true] {
            for cap in options.cap_choices(detailed) {
                for russian in [false, true] {
                    let name = options.length_name(cap, detailed, russian).to_lowercase();
                    assert!(!name.contains("token") && !name.contains("токен"));
                }
            }
        }
    }

    #[test]
    fn length_steppers_use_the_shared_names_that_speak_of_answers() {
        for action in [
            Action::LowerNormal,
            Action::RaiseNormal,
            Action::LowerDetailed,
            Action::RaiseDetailed,
        ] {
            for russian in [false, true] {
                let label = action.label(russian).to_lowercase();
                assert!(!label.contains("token") && !label.contains("токен"));
                assert!(
                    label.contains("answers") || label.contains("ответы"),
                    "{label}"
                );
            }
        }
        assert_eq!(Action::LowerNormal.label(false), "Shorter normal answers");
        assert_eq!(
            Action::RaiseDetailed.label(true),
            "Подробные ответы длиннее"
        );
    }

    #[test]
    fn style_is_always_a_direct_choice_and_reasoning_only_for_xai() {
        use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, XaiReasoningEffort};
        let local = {
            let mut settings = DesktopSettings::default();
            settings.local_answer = Some(local_answer());
            Options::new(&settings)
        };
        let xai = {
            let mut settings = DesktopSettings::default();
            settings.api_answer = Some(ApiAnswerSettings::new(
                ApiAnswerProvider::Xai,
                "grok".into(),
            ));
            Options::new(&settings)
        };
        for style in AnswerStyle::ALL {
            assert!(offers(&local, Choice::Style(style)));
            assert!(offers(&xai, Choice::Style(style)));
            // Picking the style in use changes nothing.
            assert_eq!(
                local.allows_choice(Choice::Style(style)),
                style != local.style()
            );
        }
        for level in REASONING_LEVELS {
            assert!(!offers(&local, Choice::Reasoning(level)));
            assert!(offers(&xai, Choice::Reasoning(level)));
        }

        // The choice saves through the shared compare-before-save rule.
        let mut settings = DesktopSettings::default();
        settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::Xai,
            "grok".into(),
        ));
        let shown = Options::new(&settings);
        shown
            .choose(Choice::Reasoning(XaiReasoningEffort::Xhigh), &mut settings)
            .unwrap();
        assert_eq!(
            settings.preferences.ai.reasoning_effort,
            XaiReasoningEffort::Xhigh
        );
        // A choice made against the options shown before is refused.
        assert!(shown
            .choose(Choice::Style(AnswerStyle::Code), &mut settings)
            .is_err());
    }

    fn local_answer() -> freely_storage::LocalAnswerSettings {
        freely_storage::LocalAnswerSettings {
            profile: freely_storage::LocalAnswerProfile::Ollama,
            endpoint: "http://127.0.0.1:11434".into(),
            model: "llama3".into(),
        }
    }

    #[test]
    fn subscription_plans_have_no_length_choice() {
        let settings = DesktopSettings::default();
        assert!(Options::new(&settings).token_caps().is_none());
    }
}
