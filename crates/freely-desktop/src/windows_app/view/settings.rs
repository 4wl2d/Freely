use super::answers::{render_answer_preferences, render_answer_setup};
use super::appearance::{
    configured_hint_label, render_backdrop_controls, render_hint_shortcut_editor,
};
use super::audio::{render_model, render_sources};
use super::languages::{render_answer_language, render_whisper_language};
use super::render_updates;
use super::speech::{render_speech_preferences, render_speech_setup};
use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::display_share_owner::{DisplayShareOwner, PrivacyNotice};
use crate::windows_app::settings_window::{Section, SettingsWindow};
use crate::windows_app::{
    answer_options, can_choose_whisper_language, chatgpt_settings, context_settings, diagnostics,
    grok_build_settings, AnswerLanguageOwner, Desktop, ModelState, SetupWindow,
};
use gpui::{div, prelude::*, rgb, Context, Div, FontWeight};

pub(super) fn render_settings_window(
    view: &SetupWindow,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let Some(desktop) = view.desktop.as_ref().filter(|desk| desk.is_idle()) else {
        return div();
    };
    if view.display_ui_hidden() {
        return div();
    }
    let sections = navigation(style);
    let confirmation = view.display_share.as_ref().filter(|owner| owner.confirming);
    let content = if let Some(owner) = confirmation {
        render_display_share_confirmation(owner, accessibility, style, cx)
    } else if let Some(editor) = &view.context_settings {
        context_settings::render_settings(editor, style, accessibility, cx)
    } else if let Some(editor) = &view.hint_shortcut_editor {
        render_hint_shortcut_editor(
            desktop,
            editor,
            view.translucent_backdrop,
            accessibility,
            style,
            cx,
        )
    } else if let Some(editor) = &view.speech_setup {
        render_speech_setup(desktop, editor, true, style, cx)
    } else if let Some(editor) = &view.chatgpt_settings {
        chatgpt_settings::render(editor, style, cx)
    } else if let Some(editor) = &view.grok_build_settings {
        grok_build_settings::render(desktop, editor, style, cx)
    } else if let Some(editor) = &view.answer_setup {
        render_answer_setup(desktop, editor, accessibility, true, style, cx)
    } else {
        render_section(view, desktop, settings, accessibility, style, cx)
    };
    div()
        .relative()
        .size_full()
        .bg(style.backdrop.fill)
        .when(style.backdrop.content_tint.is_some(), |root| root.p_2())
        .text_color(rgb(style.ink))
        .child(
            div()
                .id("freely-settings")
                .track_focus(&settings.focus)
                .tab_group()
                .size_full()
                .when_some(style.backdrop.content_tint, |panel, tint| panel.bg(tint))
                .overflow_y_scroll()
                .p_6()
                .flex()
                .flex_col()
                .gap_4()
                .on_key_down(cx.listener(SetupWindow::panel_navigation))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(style.t("Freely Settings", "Настройки Freely")),
                        )
                        .when(!view.native_dialog_open(), |header| {
                            header.child(style.setup_control(
                                cx,
                                accessibility,
                                AccessibilityTarget::CloseSettings,
                                "settings-close",
                                style.t("Close", "Закрыть"),
                                false,
                            ))
                        }),
                )
                .when(
                    confirmation.is_none() && view.settings_chrome_visible(),
                    |body| {
                        body.child(div().flex().flex_wrap().gap_2().children(
                            sections.into_iter().map(|(section, id, title)| {
                                style.setup_control(
                                    cx,
                                    accessibility,
                                    section.into(),
                                    id,
                                    title,
                                    section == settings.section,
                                )
                            }),
                        ))
                    },
                )
                .child(content)
                .when_some(desktop.error.as_ref(), |body, error| {
                    let accessibility = accessibility.filter(|_| {
                        view.answer_setup.is_some()
                            || view.settings_answer_language(settings).is_some()
                    });
                    body.child(style.window_feedback(error.clone(), accessibility))
                }),
        )
        .when_some(accessibility, |root, frame| {
            root.child(frame.flush_marker())
        })
}

pub(super) fn display_privacy_notice(style: Style, notice: PrivacyNotice) -> &'static str {
    match notice {
        PrivacyNotice::NativeDialogOpen => style.t(
            "Close the source picker or save dialog before hiding Freely.",
            "Закройте окно выбора источника или сохранения перед скрытием Freely.",
        ),
        PrivacyNotice::NativeUnavailable => style.t(
            "Windows could not verify that Freely can stay hidden.",
            "Windows не подтвердила, что Freely может оставаться скрытым.",
        ),
        PrivacyNotice::StorageUnavailable => style.t(
            "Freely could not save the display sharing lock.",
            "Не удалось сохранить блокировку показа экрана.",
        ),
    }
}

pub(super) fn render_display_share_confirmation(
    owner: &DisplayShareOwner,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let title = style.t(
        "Hide Freely for full-display sharing?",
        "Скрыть Freely для показа всего экрана?",
    );
    let behaviour = style.t(
        "Freely closes its Presentation and Settings windows and hides the panel. If a meeting is running, audio capture continues.",
        "Freely закроет окна Presentation и настроек и скроет панель. Если идёт встреча, захват звука продолжится.",
    );
    let shortcuts = style.t(
        "After sharing ends, press Ctrl+Alt+Shift+F8 to unlock, then Ctrl+Alt+Shift+F9 to show Freely.",
        "После показа нажмите Ctrl+Alt+Shift+F8 для разблокировки, затем Ctrl+Alt+Shift+F9 для открытия Freely.",
    );
    let menu = style.t(
        "You can also use Freely End Display Sharing and then Freely Show in the Start menu.",
        "Также можно выбрать «Freely End Display Sharing», затем «Freely Show» в меню «Пуск».",
    );
    let notice = owner
        .notice
        .map(|notice| display_privacy_notice(style, notice));
    style
        .card()
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(style.muted(behaviour))
                .when(owner.shortcuts_available(), |card| {
                    card.child(style.muted(shortcuts))
                })
                .child(style.muted(menu))
                .when_some(notice, |card, notice| card.child(style.muted(notice)))
                .when_some(accessibility, |details, frame| {
                    let label = [
                        Some(title),
                        Some(behaviour),
                        owner.shortcuts_available().then_some(shortcuts),
                        Some(menu),
                        notice,
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                    details.child(frame.marker(
                        AccessibilityTarget::DisplayPrivacyDisclosure,
                        label,
                        None,
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::BeginDisplayPrivacy,
                    "display-privacy-begin",
                    style.t("Hide Freely", "Скрыть Freely"),
                    true,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::CancelDisplayPrivacy,
                    "display-privacy-cancel",
                    style.t("Cancel", "Отмена"),
                    false,
                )),
        )
}

fn navigation(style: Style) -> [(Section, &'static str, &'static str); 6] {
    [
        (
            Section::Audio,
            "settings-audio",
            style.t("Audio and speech", "Звук и речь"),
        ),
        (
            Section::Answers,
            "settings-answers",
            style.t("Answer models", "Модели ответов"),
        ),
        (
            Section::Context,
            "settings-context",
            style.t("Context and instructions", "Контекст и инструкции"),
        ),
        (
            Section::Interface,
            "settings-interface",
            style.t("Interface and shortcuts", "Интерфейс и клавиши"),
        ),
        (
            Section::Privacy,
            "settings-privacy",
            style.t("Privacy", "Приватность"),
        ),
        (
            Section::Diagnostics,
            "settings-diagnostics",
            style.t("Diagnostics", "Диагностика"),
        ),
    ]
}

fn render_section(
    view: &SetupWindow,
    desktop: &Desktop,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    match settings.section {
        Section::Audio => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(render_sources(desktop, accessibility, style, cx))
            .when(
                desktop.settings.cloud_speech.is_none()
                    || matches!(desktop.local_model.state, ModelState::Downloading),
                |body| {
                    body.child(render_model(
                        desktop,
                        view.local_model_options_open,
                        false,
                        accessibility,
                        style,
                        cx,
                    ))
                },
            )
            .when(can_choose_whisper_language(&desktop.settings), |body| {
                body.child(render_whisper_language(
                    &desktop.settings.preferences.audio.speech_language,
                    None,
                    accessibility,
                    style,
                    cx,
                ))
            })
            .child(render_speech_preferences(desktop, accessibility, style, cx)),
        Section::Answers => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(render_answer_preferences(desktop, accessibility, style, cx))
            .child(answer_options::render(desktop, accessibility, style, cx))
            .when_some(view.settings_answer_language(settings), |body, saved| {
                body.child(style.card().child(render_answer_language(
                    AnswerLanguageOwner::Settings(settings.handle.window_id()),
                    saved,
                    accessibility,
                    style,
                    cx,
                )))
            }),
        Section::Context => style
            .card()
            .when(
                desktop.settings.preferences.selected_profile_id.is_some()
                    && desktop
                        .settings
                        .preferences
                        .selected_meeting_preset()
                        .is_none(),
                |pane| {
                    pane.child(style.muted(style.t(
                        "A custom profile is selected for the next meeting.",
                        "Для следующей встречи выбран свой профиль.",
                    )))
                },
            )
            .child(style.control(
                cx,
                "edit-context",
                style.t(
                    "Edit meeting presets and instructions",
                    "Изменить сценарии встреч и инструкции",
                ),
                false,
                SetupWindow::open_context_settings,
            ))
            .child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::ProfilesOpen,
                "custom-profiles",
                style.t("Custom profiles", "Свои профили"),
                false,
            )),
        Section::Interface => style
            .card()
            .child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::Language,
                "settings-language",
                style.alternate_language(),
                false,
            ))
            .child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::OpenShortcuts,
                "settings-hint-shortcut",
                &configured_hint_label(desktop, style),
                false,
            ))
            .child(render_backdrop_controls(
                view.translucent_backdrop,
                desktop.settings.panel_opacity(),
                accessibility,
                style,
                cx,
            )),
        Section::Privacy => style
            .card()
            .child(style.privacy_toggle(view.privacy_status(), accessibility, cx))
            .child(style.choice_label(
                accessibility,
                style.t(
                    "Ask Windows to exclude all Freely windows, including Presentation, from supported screen shares, recordings and screenshots. Freely stays visible here. Verify the result before sharing.",
                    "Попросить Windows исключить все окна Freely, включая Presentation, из поддерживаемых показов экрана, записей и снимков. На вашем экране окна останутся. Перед показом проверьте результат.",
                ),
            ))
            .children(style.privacy_notice(view.privacy_status(), false, accessibility, cx))
            .child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::PrepareDisplayPrivacy,
                "settings-display-privacy",
                style.t(
                    "Hide Freely for full-display sharing",
                    "Скрыть Freely при демонстрации всего экрана",
                ),
                false,
            ))
            .when_some(
                view.display_share.as_ref().and_then(|owner| owner.notice),
                |body, notice| body.child(style.muted(display_privacy_notice(style, notice))),
            ),
        Section::Diagnostics => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(diagnostics::render(view, accessibility, style, cx))
            .child(render_updates(&desktop.update_check, style, cx)),
    }
}
