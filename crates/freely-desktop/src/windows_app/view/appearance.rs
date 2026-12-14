use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::backdrop::OPACITIES;
use crate::windows_app::hotkey::{self, HintShortcutEditor, HintShortcutIssue};
use crate::windows_app::{Desktop, LiveMeeting, SetupWindow};
use gpui::{div, prelude::*, Context, Div, FontWeight};

pub(super) fn configured_hint_label(desktop: &Desktop, style: Style) -> String {
    let choice = desktop.meeting.as_ref().map_or_else(
        || hotkey::configured_hint(&desktop.settings),
        |live| live.hotkey_chord,
    );
    match choice {
        None => style.t("Off", "Выкл.").into(),
        Some(chord) => hotkey::label(chord).unwrap_or_else(|| {
            style
                .t("Unsupported shortcut", "Неподдерживаемое сочетание")
                .into()
        }),
    }
}

pub(super) fn hint_issue_message(issue: HintShortcutIssue, style: Style) -> &'static str {
    match issue {
        HintShortcutIssue::Unsupported => style.t(
            "This shortcut is unavailable on Windows. Choose one of the supported combinations.",
            "Это сочетание недоступно в Windows. Выберите одно из поддерживаемых сочетаний.",
        ),
        HintShortcutIssue::InUse => style.t(
            "Windows reports that this shortcut is already in use. Choose another combination or use the Hint button.",
            "Windows сообщает, что сочетание уже занято. Выберите другое или нажмите «Подсказать».",
        ),
        HintShortcutIssue::Unavailable => style.t(
            "Windows could not activate the shortcut. Retry or use the Hint button.",
            "Не удалось включить сочетание в Windows. Повторите попытку или нажмите «Подсказать».",
        ),
        HintShortcutIssue::AlreadyAssigned => style.t(
            "This shortcut is assigned to another Freely action. Choose another combination.",
            "Это сочетание назначено другому действию Freely. Выберите другое.",
        ),
        HintShortcutIssue::SettingsChanged => style.t(
            "The saved shortcut changed. Reopen these settings before saving.",
            "Сохранённое сочетание изменилось. Откройте настройки заново.",
        ),
        HintShortcutIssue::SaveFailed => style.t(
            "Could not save the shortcut. Review the settings and try again.",
            "Не удалось сохранить сочетание. Проверьте настройки и повторите попытку.",
        ),
    }
}

pub(super) fn render_hint_shortcut_editor(
    desktop: &Desktop,
    editor: &HintShortcutEditor,
    translucent_backdrop: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let current = editor
        .choice
        .and_then(hotkey::label)
        .unwrap_or_else(|| style.t("Off", "Выкл.").to_owned());
    let active_issue = desktop.meeting.as_ref().and_then(|live| live.hotkey_issue);
    let mut status = format!(
        "{} · {current}",
        style.t("Hint shortcut", "Клавиши подсказки")
    );
    if let Some(issue) = editor.issue.or(active_issue) {
        status.push_str(" · ");
        status.push_str(hint_issue_message(issue, style));
    }
    style
        .card()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Interface and shortcuts", "Интерфейс и клавиши")),
        )
        .child(
            style
                .muted(status.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::ShortcutStatus,
                        status,
                        None,
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(hotkey::choices().enumerate().filter_map(|(index, chord)| {
                    Some(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::shortcut_target(index)?,
                        ("hint-shortcut-choice", index),
                        &hotkey::label(chord)?,
                        editor.choice == Some(chord),
                    ))
                })),
        )
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::DisableShortcut,
            "hint-shortcut-disabled",
            style.t("Disable shortcut", "Отключить сочетание"),
            editor.choice.is_none(),
        ))
        .child(render_backdrop_controls(
            translucent_backdrop,
            desktop.settings.preferences.overlay.opacity,
            accessibility,
            style,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::CloseShortcuts,
                    "cancel-hint-shortcut",
                    style.t("Back", "Назад"),
                    false,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::SaveShortcut,
                    "save-hint-shortcut",
                    style.t("Save shortcut", "Сохранить сочетание"),
                    true,
                )),
        )
}

pub(super) fn render_backdrop_controls(
    available: bool,
    opacity: f64,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let label = style.t("Panel background opacity", "Непрозрачность фона панели");
    let section = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(label));
    let status = if !available {
        style
            .t(
                "The current Windows renderer uses a solid background.",
                "Текущий режим отрисовки Windows использует сплошной фон.",
            )
            .to_owned()
    } else {
        let mut value = format!(
            "{} · {:.0}%",
            style.t("Saved opacity", "Сохранённая непрозрачность"),
            opacity * 100.0,
        );
        if style.contrast.is_some() {
            value.push_str(" · ");
            value.push_str(style.t(
                "The current Windows contrast theme uses a solid background.",
                "Текущая контрастная тема Windows использует сплошной фон.",
            ));
        }
        value
    };
    section
        .child(
            style
                .muted(status.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::OpacityStatus,
                        status,
                        None,
                    ))
                }),
        )
        .when(available, |section| {
            section.child(
                div().flex().gap_2().children(
                    OPACITIES
                        .into_iter()
                        .zip(AccessibilityTarget::OPACITY_TARGETS)
                        .map(|(percent, target)| {
                            style.setup_control(
                                cx,
                                accessibility,
                                target,
                                ("backdrop-opacity", usize::from(percent)),
                                &format!("{percent}%"),
                                opacity == f64::from(percent) / 100.0,
                            )
                        }),
                ),
            )
        })
}

pub(super) fn hint_label(live: &LiveMeeting, style: Style) -> String {
    let (en, ru) = freely_desktop::quick_actions::HINT.label;
    let action = style.t(en, ru);
    if live.hotkey.is_some() {
        if let Some(chord) = live.hotkey_chord.and_then(hotkey::label) {
            return format!("{action} · {chord}");
        }
    }
    action.into()
}
