use super::controls;
use super::page::{self, Screen};
use super::Style;
use crate::windows_app::accessibility::{
    invoke_setup, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::backdrop::OPACITIES;
use crate::windows_app::display_share::RecoveryAction;
use crate::windows_app::hotkey::{self, HintShortcutEditor, HintShortcutIssue};
use crate::windows_app::settings_window::{parts, rows};
use crate::windows_app::{Desktop, LiveMeeting, SetupWindow};
use freely_desktop::kit::{self, Mark, Role, States};
use freely_desktop::page::words_width;
use freely_desktop::theme::{radius, space, text, Theme, Tone};
use gpui::{
    div, prelude::*, px, relative, rems, rgb, Context, Div, ElementId, SharedString, Stateful,
    Window,
};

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

/// Freely's own shortcuts: keys, what they do and where they work. They
/// never change.
fn fixed_shortcuts(style: Style) -> [(&'static str, &'static str, &'static str); 4] {
    [
        (
            "Ctrl+K",
            style.t("Actions", "Действия"),
            style.t("In the Freely panel", "В панели Freely"),
        ),
        (
            "Ctrl+,",
            style.t("Open Settings", "Открыть настройки"),
            style.t(
                "In the Freely panel, before a meeting",
                "В панели Freely, до встречи",
            ),
        ),
        (
            "Ctrl+Shift+C",
            style.t("Copy the answer", "Скопировать ответ"),
            style.t(
                "In the Freely panel, during a meeting",
                "В панели Freely, во время встречи",
            ),
        ),
        (
            "Esc",
            style.t("Back or close", "Назад или закрыть"),
            style.t("In Freely windows", "В окнах Freely"),
        ),
    ]
}

/// The two ways back after hiding for full-display sharing.
pub(super) fn recovery_shortcuts(style: Style) -> [(&'static str, &'static str); 2] {
    [
        (
            RecoveryAction::Unlock.keys(),
            style.t("First, unlock Freely", "Сначала разблокируйте Freely"),
        ),
        (
            RecoveryAction::Show.keys(),
            style.t("Then show its windows", "Затем покажите его окна"),
        ),
    ]
}

/// The same way back without the keys, which another program may hold.
pub(super) fn recovery_from_start_menu(style: Style) -> &'static str {
    style.t(
        "Windows didn't give Freely these keys. Use Freely End Display Sharing and then Freely Show in the Start menu.",
        "Windows не отдала Freely эти сочетания. Используйте «Freely End Display Sharing», затем «Freely Show» в меню «Пуск».",
    )
}

/// The keyboard groups of the General page: every shortcut with its keys and
/// where it works. Only the hint shortcut can change.
pub(super) fn render_shortcuts(
    desktop: &Desktop,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let theme = style.theme;
    let configured = configured_hint_label(desktop, style);
    let keys = if hotkey::configured_hint(&desktop.settings).is_some() {
        kit::keycap(theme, configured)
    } else {
        kit::chip(theme, Tone::Neutral, configured)
    };
    let hint = rows::setting(
        theme,
        style.t("Ask for a hint", "Попросить подсказку"),
        Some(style.t(
            "During a meeting, anywhere in Windows",
            "Во время встречи, везде в Windows",
        )),
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::M))
            .child(keys)
            .child(parts::target_button(
                style,
                cx,
                accessibility,
                AccessibilityTarget::OpenShortcuts,
                "settings-hint-shortcut",
                style.t("Change", "Изменить"),
                Role::Secondary,
            )),
    );
    let own = fixed_shortcuts(style).into_iter().fold(
        rows::group(style.t("Keyboard shortcuts", "Сочетания клавиш")).row(hint),
        |group, (keys, action, place)| {
            group.row(rows::setting(
                theme,
                action,
                Some(place),
                kit::keycap(theme, keys),
            ))
        },
    );
    let available = view
        .display_share
        .as_ref()
        .is_some_and(|owner| owner.shortcuts_available());
    let recovery = recovery_shortcuts(style).into_iter().fold(
        rows::group(style.t("After sharing your display", "После показа экрана")),
        |group, (keys, action)| {
            group.row(rows::setting(
                theme,
                action,
                None::<&str>,
                kit::keycap(theme, keys),
            ))
        },
    );
    let recovery = recovery.row_when((!available).then(|| {
        let copy = recovery_from_start_menu(style);
        rows::row().child(parts::readable(
            kit::status_line(theme, Tone::Warning, copy),
            accessibility,
            copy,
        ))
    }));
    page::stack()
        .gap(px(space::XL + space::XS))
        .child(own.build(theme))
        .child(recovery.build(theme))
}

/// The keys that ask for a hint. In a meeting, where Settings cannot open,
/// the page also holds the panel's background.
pub(super) fn render_hint_shortcut_editor(
    desktop: &Desktop,
    editor: &HintShortcutEditor,
    translucent_backdrop: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let theme = style.theme;
    let active_issue = desktop.meeting.as_ref().and_then(|live| live.hotkey_issue);
    let issue = editor.issue.or(active_issue).map(|issue| {
        let copy = hint_issue_message(issue, style);
        parts::marked(
            page::status(Tone::Warning, copy),
            accessibility,
            AccessibilityTarget::ShortcutStatus,
            copy,
        )
    });
    let choice = |id: ElementId, target: AccessibilityTarget, chord: Option<String>| {
        let selected = editor.choice.and_then(hotkey::label) == chord;
        let off = style.t("No shortcut", "Без сочетания");
        let name = chord.clone().unwrap_or_else(|| off.to_owned());
        let row = parts::tile(
            kit::choice_row(theme, id, Mark::Radio, selected, false),
            11.,
        )
        .child(page::row_text(name.clone(), None).text_size(text::body()));
        page::whole(parts::marked_radio(
            parts::on_activate(row, cx, move |view, window, cx| {
                invoke_setup(target, view, window, cx)
            }),
            accessibility,
            target,
            &name,
            selected,
        ))
    };
    let choices = hotkey::choices()
        .enumerate()
        .filter_map(|(index, chord)| {
            Some(choice(
                ("hint-shortcut-choice", index).into(),
                AccessibilityTarget::shortcut_target(index)?,
                Some(hotkey::label(chord)?),
            ))
        })
        .collect::<Vec<_>>();
    let off = choice(
        "hint-shortcut-disabled".into(),
        AccessibilityTarget::DisableShortcut,
        None,
    );
    let in_meeting = desktop.meeting.is_some();
    let choices = div()
        .flex()
        .flex_wrap()
        .gap_x(px(space::S))
        .gap_y(px(space::XXS))
        .mx(px(-page::ROW_REACH))
        .children(choices)
        .child(off)
        // The last line keeps the columns of the others.
        .children([(); 4].map(|()| parts::tile(div(), 11.)));
    // In a meeting the page has a second group, so this one has a name too.
    let title = in_meeting.then(|| {
        let title = style.t("Ask for a hint", "Попросить подсказку");
        page::heading(kit::heading(theme, title))
    });
    let choices = page::stack()
        .gap(px(space::M))
        .children(title)
        .child(choices);
    let body = page::stack()
        .gap(px(space::XL))
        .child(page::sentence(style.t(
            "Choose the keys that ask for a hint. They work anywhere in Windows during a meeting. Nothing is sent until you press them.",
            "Выберите клавиши, которые просят подсказку. Они работают везде в Windows во время встречи. Пока вы их не нажмёте, ничего не отправляется.",
        )))
        .children(issue)
        .child(choices)
        .when(in_meeting, |body| {
            body.child(render_backdrop(
                translucent_backdrop,
                desktop.settings.panel_opacity(),
                true,
                accessibility,
                style,
                cx,
            ))
        });
    let save = style.t("Save shortcut", "Сохранить сочетание");
    let button = controls::target_button(
        style,
        cx,
        accessibility,
        AccessibilityTarget::SaveShortcut,
        save,
        page::primary("save-hint-shortcut", save),
        true,
    );
    let title = if in_meeting {
        style.t("Shortcuts and panel", "Клавиши и фон панели")
    } else {
        style.t("Hint shortcut", "Сочетание для подсказки")
    };
    Screen::new("hint-shortcuts", title, body)
        .back(Some(parts::target_way_back(
            cx,
            accessibility,
            AccessibilityTarget::CloseShortcuts,
            "cancel-hint-shortcut",
            style.t("Back", "Назад"),
        )))
        .primary(save, button)
        .enter(Some(
            |view: &mut SetupWindow, window: &mut Window, cx: &mut Context<SetupWindow>| {
                invoke_setup(AccessibilityTarget::SaveShortcut, view, window, cx);
            },
        ))
}

/// The plain name of an opacity choice with its percentage, such as
/// "Balanced 85%". The name and the number say the same in both languages.
fn opacity_name(percent: u8, russian: bool) -> String {
    let (english, russian_name) = match percent {
        0..=79 => ("See-through", "Прозрачная"),
        80..=99 => ("Balanced", "Средняя"),
        _ => ("Solid", "Непрозрачная"),
    };
    let name = if russian { russian_name } else { english };
    format!("{name} {percent}%")
}

/// How much shows through the panel, each choice as a small picture of the
/// panel over a desktop. A row for a group of [`rows`], or a part of a page
/// `on_sky`.
pub(super) fn render_backdrop(
    available: bool,
    opacity: f64,
    on_sky: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let theme = style.theme;
    let title = style.t("Panel background", "Фон панели");
    // A note only while Windows decides: the choice is kept for later.
    let solid = if !available {
        Some(style.t(
            "Windows draws the panel without transparency here, so it stays solid.",
            "Здесь Windows рисует панель без прозрачности, поэтому она непрозрачная.",
        ))
    } else if style.contrast.is_some() {
        Some(style.t(
            "A Windows contrast theme is on, so the panel stays solid.",
            "В Windows включена контрастная тема, поэтому панель непрозрачная.",
        ))
    } else {
        None
    };
    let percent = (opacity * 100.0).round() as u8;
    let mut status = title.to_owned();
    if available {
        status.push_str(" · ");
        status.push_str(&opacity_name(percent, style.russian()));
    }
    if let Some(solid) = solid {
        status.push_str(" · ");
        status.push_str(solid);
    }
    let choices = |picture: Option<f32>| {
        OPACITIES
            .into_iter()
            .zip(AccessibilityTarget::OPACITY_TARGETS)
            .map(|(percent, target)| {
                let strength = f64::from(percent) / 100.0;
                let selected = opacity == strength;
                let label = opacity_name(percent, style.russian());
                let choice = parts::on_activate(
                    background_choice(theme, percent, &label, selected, picture),
                    cx,
                    move |view, window, cx| invoke_setup(target, view, window, cx),
                );
                page::whole(parts::marked_radio(
                    choice,
                    accessibility,
                    target,
                    &label,
                    selected,
                ))
            })
            .collect::<Vec<_>>()
    };
    let choices = available.then(|| {
        let columns = choices(None);
        let (stacked, tight) = (choices(Some(5.5)), choices(Some(2.75)));
        let russian = style.russian();
        page::adaptive(move |room, window| {
            // The pictures sit on the row's edge; their tint reaches out.
            let choices = div().flex().mx(px(-space::S));
            let width = if on_sky {
                room.width * room.scale - 2. * (page::PANEL_INSET + page::INSET)
            } else {
                rows::width(room) * room.scale
            };
            if backgrounds_fit(width, room.scale, russian, window) {
                choices.gap(px(space::M)).children(columns)
            } else {
                // A name breaks inside a word only where nothing else is left.
                let fits = name_beside_picture(5.5, room.scale, russian, window) <= width;
                let stacked = if fits { stacked } else { tight };
                choices.flex_col().gap(px(space::XXS)).children(stacked)
            }
        })
    });
    let detail = style.t(
        "How much of the window behind shows through.",
        "Насколько просвечивает окно позади.",
    );
    let (row, words, solid) = if on_sky {
        let words = page::stack()
            .child(page::heading(kit::heading(theme, title)))
            .child(page::sentence(detail));
        let solid = solid.map(|note| page::status(Tone::Neutral, note));
        let row = page::stack().gap(px(space::M)).text_size(text::body());
        (row, words, solid)
    } else {
        let words = kit::row_text(theme, title, Some(detail)).flex_none();
        let solid = solid.map(|note| kit::status_line(theme, Tone::Neutral, note));
        (rows::row(), words, solid)
    };
    row.child(parts::marked(
        words,
        accessibility,
        AccessibilityTarget::OpacityStatus,
        &status,
    ))
    .children(choices)
    .children(solid)
}

/// Whether the three pictures stand side by side in `width` points with every
/// name on one line.
fn backgrounds_fit(width: f32, scale: f32, russian: bool, window: &mut Window) -> bool {
    let tile = widest_name(scale, russian, window) + 2. * (space::S + space::XS);
    let gaps = 2. * space::M - 2. * space::S;
    3. * tile + gaps <= width
}

/// The width that a list needs whose pictures are `picture` rems wide.
fn name_beside_picture(picture: f32, scale: f32, russian: bool, window: &mut Window) -> f32 {
    // The row reaches out over the page by its own margins.
    picture * 16. * scale + space::M + widest_name(scale, russian, window) + 2. * space::XS
}

/// The widest name and its mark.
fn widest_name(scale: f32, russian: bool, window: &mut Window) -> f32 {
    let names = OPACITIES
        .map(|percent| words_width(opacity_name(percent, russian).into(), text::body(), window))
        .into_iter()
        .fold(0., f32::max);
    names + scale * 16. + space::S
}

/// One background: its picture, then a radio mark and its name, which stands
/// beside the picture, `listed` rems wide, where the choices are a list.
fn background_choice(
    theme: Theme,
    percent: u8,
    label: &str,
    chosen: bool,
    listed: Option<f32>,
) -> Stateful<Div> {
    let p = theme.palette;
    let system = theme.system_colors;
    let hover = theme.row_hover_fill();
    let resting = if chosen {
        Some(rgb(p.accent_soft))
    } else {
        system.then(|| rgb(p.card))
    };
    let focus = kit::focus_look(theme, resting, p.control_hover, p.ink);
    let edge = if chosen { p.accent_fill } else { p.outline };
    let picture = opacity_picture(theme, f32::from(percent) / 100.);
    let name = div()
        .flex()
        .items_center()
        .gap(px(space::S))
        .px(px(space::XS))
        .pb(px(space::XXS))
        .text_color(rgb(if chosen { p.ink } else { p.muted }))
        .child(kit::choice_mark(theme, Mark::Radio, chosen))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(listed.is_none(), |name| name.whitespace_nowrap())
                .child(SharedString::from(label.to_owned())),
        );
    div()
        .id(("backdrop-opacity", usize::from(percent)))
        .flex()
        .min_w_0()
        .gap(px(space::M))
        .p(px(space::S))
        .rounded(px(radius::CONTROL))
        .map(|choice| {
            if let Some(width) = listed {
                choice
                    .items_center()
                    .child(picture.flex_none().w(rems(width)))
                    .child(name.flex_1().min_w_0())
            } else {
                choice
                    .flex_col()
                    .flex_1()
                    .child(picture)
                    .child(name.flex_none())
            }
        })
        .when(chosen, |choice| choice.bg(theme.soft_fill(Tone::Accent)))
        // Without a fill of its own the focus ring would show through it.
        .when(system && !chosen, |choice| choice.bg(rgb(p.card)))
        .when(theme.contrast, |choice| {
            choice.border_1().border_color(rgb(edge))
        })
        .tab_index(0)
        .focused(&focus)
        .when(!chosen, |choice| {
            choice.cursor_pointer().hover(move |style| {
                if system {
                    style.border_color(rgb(p.focus))
                } else {
                    style.bg(hover)
                }
            })
        })
}

/// The desktop behind the picture is the same in both looks, since a desktop
/// does not follow Freely.
const DESKTOP_SKY: u32 = 0x5c86a6;
const DESKTOP_DAWN: u32 = 0xf2a57e;

/// The panel at this strength over a desktop at dawn. The sun stands half
/// beside the panel and half behind it, so what shows through can be compared
/// with what does not.
fn opacity_picture(theme: Theme, strength: f32) -> Div {
    let p = theme.palette;
    let line = |width: f32, strength: f32| {
        div()
            .h(rems(0.1875))
            .w(relative(width))
            .rounded_full()
            .bg(theme.alpha(p.ink, strength))
    };
    div()
        .relative()
        .flex_none()
        .h(rems(3.75))
        .rounded(px(radius::CONTROL - space::XS))
        .overflow_hidden()
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(rgb(DESKTOP_SKY), 0.),
            gpui::linear_color_stop(rgb(DESKTOP_DAWN), 1.),
        ))
        .child(
            div()
                .absolute()
                .right(rems(-0.25))
                .bottom(rems(0.5))
                .size(rems(2.25))
                .rounded_full()
                .bg(rgb(theme.scene().sun[0])),
        )
        .child(
            div()
                .absolute()
                .left(rems(0.75))
                .right(rems(0.75))
                .top(rems(0.625))
                .bottom(rems(0.625))
                .flex()
                .flex_col()
                .justify_center()
                .gap(rems(0.375))
                .px(rems(0.625))
                .rounded(px(radius::SMALL + 1.))
                .bg(theme.alpha(p.canvas, strength))
                .child(line(0.62, 0.95))
                .child(line(0.44, 0.6)),
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_choices_are_a_name_and_the_percentage_in_both_languages() {
        let english: Vec<_> = OPACITIES
            .into_iter()
            .map(|percent| opacity_name(percent, false))
            .collect();
        assert_eq!(english, ["See-through 76%", "Balanced 85%", "Solid 100%"]);
        let russian: Vec<_> = OPACITIES
            .into_iter()
            .map(|percent| opacity_name(percent, true))
            .collect();
        assert_eq!(
            russian,
            ["Прозрачная 76%", "Средняя 85%", "Непрозрачная 100%"]
        );
        for name in english.iter().chain(&russian) {
            assert!(!name.contains('·'), "{name}");
        }
    }
}
