//! What each section of Settings holds.
use super::super::answers::render_answer_preferences;
use super::super::appearance::{
    recovery_from_start_menu, recovery_shortcuts, render_backdrop, render_shortcuts,
};
use super::super::audio::{render_model, render_sources};
use super::super::languages::{render_answer_language, render_whisper_language};
use super::super::speech::render_speech_preferences;
use super::super::Style;
use super::{display_privacy_notice, update_failed};
use crate::windows_app::accessibility::{
    invoke_setup, Choice, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::capture_privacy::Status as PrivacyStatus;
use crate::windows_app::settings_window::{parts, rows, Section, SettingsWindow};
use crate::windows_app::{
    answer_options, can_choose_whisper_language, context_settings, diagnostics,
    AnswerLanguageOwner, Desktop, InterfaceLanguage, ModelState, SetupWindow, UpdateCheck,
};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role};
use freely_desktop::page::{stack, whole};
use freely_desktop::theme::{space, Tone};
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use gpui::{div, prelude::*, px, AnyElement, Context, Div};

pub(super) fn render(
    view: &SetupWindow,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let Some(desktop) = view.desktop.as_ref() else {
        return div();
    };
    let groups: Vec<AnyElement> = match settings.section {
        Section::Interface => general(view, desktop, accessibility, style, cx),
        Section::Audio => sound(view, desktop, accessibility, style, cx),
        Section::Answers => answers(view, desktop, settings, accessibility, style, cx),
        Section::Context => vec![context(desktop, accessibility, style, cx)],
        Section::Privacy => privacy(view, accessibility, style, cx),
        Section::Diagnostics => {
            vec![diagnostics::render_page(view, accessibility, style, cx).into_any_element()]
        }
        Section::About => vec![about(&desktop.update_check, accessibility, style, cx)],
    };
    stack().gap(px(space::XL + space::XS)).children(groups)
}

fn general(
    view: &SetupWindow,
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Vec<AnyElement> {
    vec![
        rows::group(style.t("Look and language", "Вид и язык"))
            .row(language(accessibility, style, cx))
            .row(render_backdrop(
                view.translucent_backdrop,
                desktop.settings.panel_opacity(),
                false,
                accessibility,
                style,
                cx,
            ))
            .row_when(position_lock(view, desktop, accessibility, style, cx))
            .build(style.theme)
            .into_any_element(),
        render_shortcuts(desktop, view, accessibility, style, cx).into_any_element(),
    ]
}

/// Each language under its own name, so it is found in either one.
fn language(
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let title = style.t("Interface language", "Язык интерфейса");
    let segments = [
        (
            "settings-language-english",
            "English",
            InterfaceLanguage::English,
        ),
        (
            "settings-language-russian",
            "Русский",
            InterfaceLanguage::Russian,
        ),
    ]
    .map(|(id, name, language)| {
        let selected = style.language == language;
        let segment = kit::segment_state(style.theme, id, name, selected, false);
        if selected {
            return match accessibility {
                Some(frame) => segment
                    .relative()
                    .child(frame.choice_marker(format!("{title} · {name}"), None)),
                None => segment,
            };
        }
        let segment = parts::on_activate(segment, cx, |view, window, cx| {
            invoke_setup(AccessibilityTarget::Language, view, window, cx)
        });
        // The visible word comes first, then what it does.
        parts::marked(
            segment,
            accessibility,
            AccessibilityTarget::Language,
            style.t(
                "Русский — switch interface language",
                "English — сменить язык интерфейса",
            ),
        )
    });
    rows::setting(
        style.theme,
        title,
        None::<&str>,
        kit::segmented(style.theme).children(segments),
    )
}

/// The same lock as in Actions. It needs the guard of the panel's window.
fn position_lock(
    view: &SetupWindow,
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<Div> {
    view.display_share
        .as_ref()
        .filter(|owner| owner.has_guard())?;
    let locked = desktop.settings.preferences.panel.position_locked;
    let title = style.t("Lock position", "Заблокировать положение");
    let row = rows::switch_row(
        style.theme,
        "settings-position-lock",
        title,
        Some(style.t(
            "The panel can't be moved or resized by accident.",
            "Панель нельзя случайно сдвинуть или растянуть.",
        )),
        locked,
    );
    let target = AccessibilityTarget::PositionLock;
    let row = parts::on_activate(row, cx, move |view, window, cx| {
        invoke_setup(target, view, window, cx)
    })
    .children(
        accessibility
            .map(|frame| frame.row_marker(target, title.to_owned(), kit::Mark::Check, locked)),
    );
    Some(stack().flex_none().child(row))
}

fn sound(
    view: &SetupWindow,
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Vec<AnyElement> {
    let mut groups = vec![render_sources(desktop, accessibility, style, cx).into_any_element()];
    if desktop.settings.cloud_speech.is_none()
        || matches!(desktop.local_model.state, ModelState::Downloading)
    {
        groups.push(
            render_model(
                desktop,
                view.local_model_options_open,
                false,
                accessibility,
                style,
                cx,
            )
            .into_any_element(),
        );
    }
    if can_choose_whisper_language(&desktop.settings) {
        groups.push(
            render_whisper_language(
                &desktop.settings.preferences.audio.speech_language,
                None,
                accessibility,
                style,
                cx,
            )
            .into_any_element(),
        );
    }
    groups.push(render_speech_preferences(desktop, accessibility, style, cx).into_any_element());
    groups
}

fn answers(
    view: &SetupWindow,
    desktop: &Desktop,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Vec<AnyElement> {
    let mut groups = vec![
        render_answer_preferences(desktop, accessibility, style, cx).into_any_element(),
        answer_options::render(desktop, accessibility, style, cx).into_any_element(),
    ];
    if let Some(saved) = view.settings_answer_language(settings) {
        groups.push(
            parts::group(
                style,
                style.t("Answer language", "Язык ответов"),
                Some(style.t(
                    "Applies from the next meeting.",
                    "Применяется со следующей встречи.",
                )),
            )
            .child(whole(render_answer_language(
                AnswerLanguageOwner::Settings(settings.handle.window_id()),
                saved,
                accessibility,
                style,
                cx,
            )))
            .into_any_element(),
        );
    }
    groups
}

/// The two editors of what the AI is told, each with what is chosen now.
fn context(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> AnyElement {
    let preferences = &desktop.settings.preferences;
    let preset = preferences.selected_meeting_preset();
    let custom = preferences.selected_profile_id.is_some() && preset.is_none();
    let instructions = match preset {
        Some(preset) => context_settings::preset_name(preset, style).1.to_owned(),
        None if custom => style
            .t(
                "Replaced by your own profile.",
                "Вместо них действует ваш профиль.",
            )
            .to_owned(),
        None => style.t("None chosen", "Не выбраны").to_owned(),
    };
    let profiles = if custom {
        style.t(
            "Your own profile is chosen for the next meeting.",
            "Для следующей встречи выбран ваш профиль.",
        )
    } else {
        style.t(
            "Your own instructions for each kind of meeting.",
            "Свои инструкции для разных встреч.",
        )
    };
    rows::group(style.t("Next meeting", "Следующая встреча"))
        .row(rows::setting(
            style.theme,
            style.t("Instructions for the AI", "Инструкции для ИИ"),
            Some(instructions),
            parts::target_button(
                style,
                cx,
                accessibility,
                AccessibilityTarget::OpenMeetingContext,
                "edit-context",
                style.t("Edit instructions", "Изменить инструкции"),
                Role::Secondary,
            ),
        ))
        .row(rows::setting(
            style.theme,
            style.t("Your profiles", "Ваши профили"),
            Some(profiles),
            parts::target_button(
                style,
                cx,
                accessibility,
                AccessibilityTarget::ProfilesOpen,
                "custom-profiles",
                style.t("Edit profiles", "Изменить профили"),
                Role::Secondary,
            ),
        ))
        .build(style.theme)
        .into_any_element()
}

fn privacy(
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Vec<AnyElement> {
    let theme = style.theme;
    vec![
        rows::group(style.t("Screenshots and recordings", "Снимки и записи экрана"))
            .row(capture(view.privacy_status(), accessibility, style, cx))
            .build(theme)
            .into_any_element(),
        recovery_shortcuts(style)
            .into_iter()
            .fold(
                rows::group(style.t("Sharing your display", "Показ всего экрана")).row(rows::row().child(kit::help(
                theme,
                style.t(
                    "Hide every Freely window while others see your display. Two shortcuts bring them back.",
                    "Скройте все окна Freely, пока другие видят ваш экран. Их вернут два сочетания.",
                ),
            ))),
                |group, (keys, title)| {
                    group.row(rows::setting(theme, title, None::<&str>, kit::keycap(theme, keys)))
                },
            )
            .row(hide(view, accessibility, style, cx))
            .build(theme)
            .into_any_element(),
    ]
}

/// The app-wide capture exclusion as one switch, with what it cannot promise
/// under it.
fn capture(
    status: PrivacyStatus,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let title = style.t(
        "Hide Freely from screenshots and recordings",
        "Скрывать Freely на снимках и записях экрана",
    );
    let choice = Choice::Privacy(status);
    let row = rows::switch_row(
        style.theme,
        "settings-capture-privacy",
        title,
        Some(style.t(
            "Freely asks Windows to leave out all its windows, Presentation too, until you turn this off or quit.",
            "Freely просит Windows не показывать все свои окна, включая презентацию, пока вы это не выключите или не выйдете.",
        )),
        status.enabled,
    );
    let row = parts::on_activate(row, cx, move |view, window, cx| {
        Choice::Privacy(status).invoke(view, window, cx);
    })
    .children(accessibility.map(|frame| {
        frame.choice_row_marker(title.to_owned(), choice, kit::Mark::Check, status.enabled)
    }));
    // What Windows refused comes with the way to try again. Otherwise the
    // limit matters while privacy is on; before that it is a plain fact.
    let note = match style.privacy_failure(status, accessibility, cx) {
        Some(failure) => failure,
        None => {
            let limit = style.t(
                "Some tools can still record Freely, even when Windows hides it from others. Check the shared view or ask what others see.",
                "Некоторые программы могут записать Freely, даже если Windows скрывает его от других. Проверьте показ или спросите, что видят участники.",
            );
            let tone = if status.enabled {
                Tone::Warning
            } else {
                Tone::Neutral
            };
            parts::readable(
                rows::caution(style.theme, tone, limit),
                accessibility,
                limit,
            )
        }
    };
    stack()
        .flex_none()
        .child(row)
        .child(rows::switch_note(note))
}

/// The way to the question before hiding, and what stands in the way of it.
fn hide(
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let owner = view.display_share.as_ref();
    let notice = owner
        .and_then(|owner| owner.notice)
        .map(|notice| (Tone::Warning, display_privacy_notice(style, notice)));
    // The shortcuts may belong to another program. The Start menu has the
    // same two commands.
    let keys = owner
        .is_some_and(|owner| !owner.shortcuts_available())
        .then(|| (Tone::Warning, recovery_from_start_menu(style)));
    let label = style.t(
        "Hide Freely for full-display sharing",
        "Скрыть Freely для показа всего экрана",
    );
    let target = AccessibilityTarget::PrepareDisplayPrivacy;
    let button = parts::marked(
        parts::on_activate(
            kit::button("settings-display-privacy", label)
                .role(Role::Primary)
                .icon(Icon::Hide)
                .build(style.theme),
            cx,
            move |view, window, cx| invoke_setup(target, view, window, cx),
        ),
        accessibility,
        target,
        label,
    );
    rows::row()
        .children([keys, notice].into_iter().flatten().map(|(tone, copy)| {
            parts::readable(
                kit::status_line(style.theme, tone, copy),
                accessibility,
                copy,
            )
        }))
        .child(div().flex().child(rows::fitting(button)))
}

/// The update status in one line under its title. Before the first check it
/// says that Freely checks only when asked.
fn update_status(state: &UpdateCheck, style: Style) -> (Tone, String) {
    let (tone, copy) = match state {
        UpdateCheck::Idle => (
            Tone::Neutral,
            style.t(
                "Freely checks the public release page only when you ask.",
                "Freely проверяет страницу выпусков только по вашей просьбе.",
            ),
        ),
        UpdateCheck::Checking => (
            Tone::Accent,
            style.t("Checking for updates…", "Проверяем обновления…"),
        ),
        UpdateCheck::Checked(UpdateStatus::Current) => (
            Tone::Success,
            style.t(
                "Freely is up to date.",
                "Установлена актуальная версия Freely.",
            ),
        ),
        UpdateCheck::Checked(UpdateStatus::Available(tag)) => {
            return (
                Tone::Accent,
                format!(
                    "{} {tag}. {}",
                    style.t("New version", "Новая версия"),
                    style.t(
                        "Open the release page to download it.",
                        "Откройте страницу выпуска, чтобы скачать её.",
                    ),
                ),
            )
        }
        UpdateCheck::Checked(UpdateStatus::Unpublished) => (
            Tone::Neutral,
            style.t(
                "No stable release is published yet.",
                "Стабильный выпуск ещё не опубликован.",
            ),
        ),
        UpdateCheck::Failed => (Tone::Danger, update_failed(style)),
    };
    (tone, copy.to_owned())
}

fn about(
    state: &UpdateCheck,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> AnyElement {
    let theme = style.theme;
    let version = format!(
        "{} {}",
        style.t("Version", "Версия"),
        env!("CARGO_PKG_VERSION")
    );
    let checking = matches!(state, UpdateCheck::Checking);
    // A found update makes the release page the main action.
    let available = matches!(state, UpdateCheck::Checked(UpdateStatus::Available(_)));
    let (check_role, open_role) = if available {
        (Role::Secondary, Role::Primary)
    } else {
        (Role::Primary, Role::Secondary)
    };
    let (tone, copy) = update_status(state, style);
    let status = match state {
        UpdateCheck::Idle => kit::row_detail(theme, copy.clone()),
        UpdateCheck::Checking => kit::working_line(theme, "update-check-spinner", copy.clone()),
        _ => kit::status_line(theme, tone, copy.clone()),
    };
    let status = parts::marked(
        status,
        accessibility,
        AccessibilityTarget::UpdateStatus,
        &copy,
    );
    let check = style.t("Check for updates", "Проверить обновления");
    let check_button = kit::button("check-for-updates", check)
        .role(check_role)
        .disabled(checking)
        .build(theme);
    let check_button = if checking {
        let name = format!("{check} · {}", style.t("Checking now", "Идёт проверка"));
        check_button.relative().children(
            accessibility
                .map(|frame| frame.disabled_marker(AccessibilityTarget::CheckUpdates, name)),
        )
    } else {
        parts::marked(
            parts::on_activate(check_button, cx, |view, _, cx| view.check_updates(cx)),
            accessibility,
            AccessibilityTarget::CheckUpdates,
            check,
        )
    };
    let open = style.t("Open release page", "Открыть страницу выпуска");
    let open_button = parts::marked(
        parts::on_activate(
            kit::button("open-freely-release", open)
                .role(open_role)
                .icon(Icon::External)
                .build(theme),
            cx,
            |_, _, cx| cx.open_url(RELEASES_URL),
        ),
        accessibility,
        AccessibilityTarget::OpenReleasePage,
        open,
    );
    rows::untitled()
        .row(parts::marked(
            rows::row().py(px(space::L)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::L))
                    .child(kit::mark(theme, kit::Pulse::Alive))
                    .child(kit::row_text(theme, "Freely", Some(version.clone()))),
            ),
            accessibility,
            AccessibilityTarget::AboutVersion,
            &version,
        ))
        .row(
            rows::row().child(rows::labelled(
                stack()
                    .gap(px(space::XXS))
                    .child(kit::row_title(theme, style.t("Updates", "Обновления")))
                    .child(status),
                check_button,
            )),
        )
        .row(rows::setting(
            theme,
            style.t("New versions", "Новые версии"),
            Some(style.t(
                "Freely does not update itself. New versions are on the release page.",
                "Freely не обновляется сам. Новые версии лежат на странице выпуска.",
            )),
            open_button,
        ))
        .build(theme)
        .into_any_element()
}
