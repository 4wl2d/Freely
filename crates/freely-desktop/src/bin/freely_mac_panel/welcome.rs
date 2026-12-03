use crate::api_answers::Action as ApiAnswerAction;
use crate::appearance::{colors, scaled_length, PANEL_GAP};
use crate::local_answers::Action as LocalAnswerAction;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::preparation::{activates_model_control, option, option_with_label, text, Preparation};
use crate::run::Message;
use crate::view::chatgpt_settings::Action as ChatGptAction;
use crate::view::custom_answers::Action as CustomAnswerAction;
use crate::view::grok_build_settings::Action as GrokBuildAction;
use crate::view::PanelView;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, rgb, Context, Div, KeyDownEvent, Stateful};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetupPage {
    Welcome,
    AnswerConnections,
    Preparation,
}

impl SetupPage {
    pub(super) fn initial(onboarding_completed: bool) -> Self {
        if onboarding_completed {
            Self::Preparation
        } else {
            Self::Welcome
        }
    }

    pub(super) fn activate(
        &mut self,
        action: Action,
        language: &mut MeetingLanguage,
        can_continue: bool,
    ) -> Option<Message> {
        if *self == Self::Preparation {
            return None;
        }

        match action {
            Action::Local => *self = Self::Preparation,
            Action::ConnectAi => *self = Self::AnswerConnections,
            Action::Back => *self = Self::Welcome,
            Action::SetLanguage(selected) if *language != selected => {
                *language = selected;
                return Some(Message::IdleMenuLanguageChanged(selected));
            }
            Action::SetLanguage(_) => {}
            _ if *self != Self::AnswerConnections => {}
            Action::Continue if can_continue => *self = Self::Preparation,
            Action::Continue => {}
            Action::ApiKey => return Some(Message::ApiAnswer(ApiAnswerAction::Open)),
            Action::ChatGpt => return Some(Message::ChatGptSettings(ChatGptAction::Open)),
            Action::GrokBuild => return Some(Message::GrokBuildSettings(GrokBuildAction::Open)),
            Action::LocalAi => return Some(Message::LocalAnswer(LocalAnswerAction::Open)),
            Action::CustomServer => return Some(Message::CustomAnswer(CustomAnswerAction::Open)),
        }
        None
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Local,
    ConnectAi,
    Back,
    SetLanguage(MeetingLanguage),
    Continue,
    ApiKey,
    ChatGpt,
    GrokBuild,
    LocalAi,
    CustomServer,
}

fn control(
    target: Target,
    label: &'static str,
    selected: bool,
    action: Action,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let button = if matches!(action, Action::Local | Action::ConnectAi) {
        option_with_label(
            target.identifier(),
            div()
                .min_w_0()
                .whitespace_normal()
                .line_height(scaled_length(21.0))
                .child(label),
            selected,
        )
        .max_w_full()
    } else {
        option(target.identifier(), label, selected)
    };
    button
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::Welcome(action));
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            if !event.is_held && activates_model_control(event) {
                cx.stop_propagation();
                let _ = view.send.send(Message::Welcome(action));
            }
        }))
        .relative()
        .when_some(accessibility, |button, accessibility| {
            button.child(accessibility.welcome_marker(target, label, action))
        })
}

pub(super) fn render(
    prep: &Preparation,
    can_continue: bool,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let button = |target, label, selected, action| {
        control(target, label, selected, action, accessibility, cx)
    };
    let detail = |target: Target, label: &'static str| {
        div()
            .relative()
            .text_sm()
            .text_color(rgb(colors().muted))
            .child(label)
            .when_some(accessibility, |body, accessibility| {
                body.child(accessibility.marker(target, label.into(), Some(label.into())))
            })
    };
    let title = tr("Welcome to Freely", "Добро пожаловать в Freely");
    let capture = tr(
        "Choose a microphone and meeting app. You can choose all system audio in setup. Capture starts when you select Start meeting.",
        "Выберите микрофон и приложение встречи. В настройке можно выбрать весь системный звук. Захват начнётся после нажатия «Начать встречу».",
    );
    let data = tr(
        "Transcription stays on this Mac by default. Cloud transcription needs separate approval to send audio. The selected AI receives conversation context for requested answers and automatic hints when enabled.",
        "По умолчанию звук расшифровывается на этом Mac. Для облачной расшифровки нужно отдельное согласие на отправку звука. Выбранный ИИ получает контекст разговора для ответов по запросу и для автоматических подсказок, если они включены.",
    );
    let language_button = |target, label, selected| {
        button(
            target,
            label,
            selected == language,
            Action::SetLanguage(selected),
        )
    };

    let disclosures = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_3()
        .child(
            detail(Target::WelcomeTitle, title)
                .text_xl()
                .text_color(rgb(colors().foreground)),
        )
        .child(detail(Target::WelcomeCapture, capture))
        .child(detail(Target::WelcomeData, data));
    let first_page = prep.page == SetupPage::Welcome;
    let disclosures = if first_page {
        div()
            .id("first-launch-disclosures")
            .flex_initial()
            .min_h_0()
            .overflow_y_scroll()
            .child(disclosures)
            .into_any_element()
    } else {
        disclosures.into_any_element()
    };

    div()
        .id("first-launch-welcome")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .when_some(prep.welcome_focus.as_ref(), |body, focus| {
            body.track_focus(focus)
        })
        .when(first_page, |body| body.gap(px(PANEL_GAP)))
        .when(!first_page, |body| body.overflow_y_scroll())
        .child(disclosures)
        .child(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .gap_2()
                .when(first_page, |row| row.gap(px(8.0)))
                .child(button(
                    Target::WelcomeLocal,
                    tr(
                        "Start with local transcription",
                        "Начать с локальной расшифровки",
                    ),
                    true,
                    Action::Local,
                ))
                .child(button(
                    Target::WelcomeConnect,
                    tr("Connect AI", "Подключить ИИ"),
                    false,
                    Action::ConnectAi,
                )),
        )
        .when(prep.page == SetupPage::AnswerConnections, |body| {
            let title = tr(
                "Choose an answer connection",
                "Выберите подключение для ответов",
            );
            let connections = [
                (
                    Target::WelcomeApiKey,
                    tr("API key", "Ключ API"),
                    Action::ApiKey,
                ),
                (
                    Target::WelcomeChatGpt,
                    tr("ChatGPT plan", "План ChatGPT"),
                    Action::ChatGpt,
                ),
                (
                    Target::WelcomeGrokBuild,
                    tr(
                        "Connect Grok through Grok Build",
                        "Подключить Grok через Grok Build",
                    ),
                    Action::GrokBuild,
                ),
                (
                    Target::WelcomeLocalAi,
                    tr("Local AI", "Локальный ИИ"),
                    Action::LocalAi,
                ),
                (
                    Target::WelcomeCustomServer,
                    tr("Custom answer server", "Свой сервер ответов"),
                    Action::CustomServer,
                ),
            ];
            body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        detail(Target::WelcomeChoices, title).text_color(rgb(colors().foreground)),
                    )
                    .child(
                        div().flex().flex_wrap().gap_2().children(
                            connections.into_iter().map(|(target, label, action)| {
                                button(target, label, false, action)
                            }),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button(
                                Target::WelcomeBack,
                                tr("Back", "Назад"),
                                false,
                                Action::Back,
                            ))
                            .when(can_continue, |row| {
                                row.child(button(
                                    Target::WelcomeContinue,
                                    tr("Continue to meeting setup", "Перейти к подготовке встречи"),
                                    true,
                                    Action::Continue,
                                ))
                            }),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .flex_none()
                .gap_2()
                .child(language_button(
                    Target::WelcomeEnglish,
                    "English",
                    MeetingLanguage::English,
                ))
                .child(language_button(
                    Target::WelcomeRussian,
                    "Русский",
                    MeetingLanguage::Russian,
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_onboarding_opens_preparation_and_ignores_old_welcome_actions() {
        let mut page = SetupPage::initial(true);
        let mut language = MeetingLanguage::English;
        assert!(page
            .activate(Action::ConnectAi, &mut language, false)
            .is_none());
        assert_eq!(page, SetupPage::Preparation);
    }

    #[test]
    fn welcome_routes_without_starting_capture_or_contacting_a_provider() {
        let mut page = SetupPage::initial(false);
        let mut language = MeetingLanguage::English;
        assert!(page
            .activate(Action::GrokBuild, &mut language, false)
            .is_none());
        assert_eq!(page, SetupPage::Welcome);
        assert!(page
            .activate(Action::ConnectAi, &mut language, false)
            .is_none());
        assert_eq!(page, SetupPage::AnswerConnections);
        assert!(matches!(
            page.activate(Action::GrokBuild, &mut language, false),
            Some(Message::GrokBuildSettings(GrokBuildAction::Open))
        ));
        assert_eq!(page, SetupPage::AnswerConnections);
        assert!(page.activate(Action::Back, &mut language, false).is_none());
        assert_eq!(page, SetupPage::Welcome);
        assert!(matches!(
            page.activate(
                Action::SetLanguage(MeetingLanguage::Russian),
                &mut language,
                false
            ),
            Some(Message::IdleMenuLanguageChanged(MeetingLanguage::Russian))
        ));
        assert!(page.activate(Action::Local, &mut language, false).is_none());
        assert_eq!(page, SetupPage::Preparation);
        assert_eq!(language, MeetingLanguage::Russian);
    }

    #[test]
    fn continue_requires_a_saved_connection_and_an_open_chooser() {
        let mut page = SetupPage::initial(false);
        let mut language = MeetingLanguage::English;
        assert!(page
            .activate(Action::Continue, &mut language, true)
            .is_none());
        assert_eq!(page, SetupPage::Welcome);
        assert!(page
            .activate(Action::ConnectAi, &mut language, false)
            .is_none());
        assert!(page
            .activate(Action::Continue, &mut language, false)
            .is_none());
        assert_eq!(page, SetupPage::AnswerConnections);
        assert!(page
            .activate(Action::Continue, &mut language, true)
            .is_none());
        assert_eq!(page, SetupPage::Preparation);
    }
}
