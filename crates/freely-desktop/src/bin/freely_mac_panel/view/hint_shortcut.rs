use super::settings_pages::{
    form_row, group, hugging, labelled, page, row, setting, settings_button, settings_segment,
    switch_note, switch_row,
};
use super::{reload_copy, PanelOpacitySettings, PanelView, TextSizeSettings};
use crate::appearance::{force_solid, theme};
use crate::native::meeting_accessibility::{ControlState, Frame as AccessibilityFrame, Target};
use crate::preparation::{LanguageSave, ToggleHint};
use crate::settings_window::{InterfaceChange, SettingsControl, SettingsSection};
use freely_desktop::kit::{self, Mark, Role, States};
use freely_desktop::page as pages;
use freely_desktop::theme::{radius, space, Theme, Tone};
use freely_mac_host::protocol::{
    HintShortcutAvailability, HintShortcutError, HintShortcutState, MeetingLanguage,
    PanelOpacityError, TextSizeError, ToggleShortcutState, DISPLAY_SHARE_SHOW_SHORTCUT,
    DISPLAY_SHARE_UNLOCK_SHORTCUT, HINT_SHORTCUT_CHOICES, PANEL_OPACITY_CHOICES,
};
use freely_storage::{ShortcutChord, TEXT_SIZE_PERCENT_CHOICES};
use gpui::WindowId;
use gpui::{div, prelude::*, px, relative, rems, rgb, Context, Div, SharedString, Stateful};
use std::ops::Not;

pub(crate) struct HintShortcutPanel {
    pub(crate) state: Option<HintShortcutState>,
    pub(crate) saving: bool,
    pub(crate) error: Option<HintShortcutError>,
    /// The show-or-hide shortcut as the host registered it. None until the
    /// host reports it, and in builds without global shortcuts.
    pub(crate) toggle: Option<ToggleShortcutState>,
}

impl PanelOpacitySettings {
    fn can_save(&self) -> bool {
        !self.saving && self.error != Some(PanelOpacityError::ReloadRequired)
    }

    pub(crate) fn begin_save(&mut self, expected: f64, selected: f64) -> bool {
        if !self.can_save()
            || self.saved != Some(expected)
            || expected == selected
            || !PANEL_OPACITY_CHOICES.contains(&selected)
        {
            return false;
        }
        self.saving = true;
        self.error = None;
        true
    }
}

impl HintShortcutPanel {
    pub(super) fn new(state: Option<HintShortcutState>) -> Self {
        Self {
            state,
            saving: false,
            error: None,
            toggle: None,
        }
    }

    fn available(&self) -> bool {
        !self.saving && self.error != Some(HintShortcutError::ReloadRequired)
    }

    pub(crate) fn begin_save(
        &mut self,
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
    ) -> bool {
        if !self.available()
            || self.state.is_none_or(|state| state.chord != expected)
            || expected == selected
            || !HINT_SHORTCUT_CHOICES.contains(&selected)
        {
            return false;
        }
        self.saving = true;
        self.error = None;
        true
    }
}

/// The General page: interface language, text size, panel background and the
/// keyboard shortcuts. It renders before the shortcut state arrives.
pub(super) fn render(
    view: &PanelView,
    id: WindowId,
    state: Option<HintShortcutState>,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let language = view.settings_language();
    page(
        SettingsSection::Interface,
        language,
        "appearance-and-shortcuts",
    )
    .child(
        group(crate::view::text(
            language,
            "Look and language",
            "Вид и язык",
        ))
        .row(render_language(view, id, language, accessibility, cx))
        .row(render_text_size(
            id,
            &view.text_size,
            language,
            accessibility,
            cx,
        ))
        .row(render_opacity(
            id,
            &view.panel_opacity,
            view.uses_large_text(),
            language,
            accessibility,
            cx,
        ))
        .row(render_position(view, id, language, accessibility, cx))
        .build(theme()),
    )
    .children(render_shortcuts(
        view,
        id,
        state,
        language,
        accessibility,
        cx,
    ))
}

fn render_language(
    view: &PanelView,
    id: WindowId,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| crate::view::text(language, english, russian);
    let editable = view
        .preparation
        .as_ref()
        .is_some_and(|prep| !prep.submitting);
    let choices = [
        (
            MeetingLanguage::English,
            "interface-language-en",
            "English",
            Target::InterfaceLanguageEnglish,
            tr("Interface language · English", "Язык интерфейса · English"),
        ),
        (
            MeetingLanguage::Russian,
            "interface-language-ru",
            "Русский",
            Target::InterfaceLanguageRussian,
            tr("Interface language · Русский", "Язык интерфейса · Русский"),
        ),
    ];
    let deferred = view
        .preparation
        .as_ref()
        .is_some_and(|prep| prep.language_save == LanguageSave::WithNextStart);
    row()
        .child(form_row(
            theme,
            tr("Interface language", "Язык интерфейса"),
            None,
            kit::segmented(theme).children(choices.into_iter().map(
                |(choice, element, label, target, name)| {
                    let selected = choice == language;
                    let action = (editable && !selected)
                        .then_some(SettingsControl::ChooseLanguage(id, choice));
                    settings_segment(element, label, selected, action, cx).when_some(
                        accessibility,
                        |segment, frame| {
                            segment.child(frame.settings_state_marker(
                                target,
                                name.to_owned(),
                                None,
                                action,
                                ControlState::option(selected, editable),
                            ))
                        },
                    )
                },
            )),
        ))
        // The saved settings could not be written now, for example while
        // another save holds them. Start saves the choice as well.
        .when(deferred, |section| {
            section.child(kit::status_line(
                theme,
                Tone::Warning,
                tr(
                    "Freely couldn't save the language yet. It's saved when your next meeting starts.",
                    "Freely пока не удалось сохранить язык. Он сохранится при запуске следующей встречи.",
                ),
            ))
        })
        .when(!editable, |section| {
            section.child(kit::status_line(
                theme,
                Tone::Neutral,
                tr(
                    "A meeting is starting. Change the language after it ends.",
                    "Начинается встреча. Язык можно сменить после её завершения.",
                ),
            ))
        })
}

fn render_text_size(
    id: WindowId,
    settings: &TextSizeSettings,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| crate::view::text(language, english, russian);
    let title = tr("Text size", "Размер текста");
    let editable = settings.saving.not() && settings.error != Some(TextSizeError::ReloadRequired);
    let status: Option<(Tone, String)> = settings.error.map(|error| match error {
        TextSizeError::InvalidSelection => (
            Tone::Danger,
            tr("Choose a size from the list.", "Выберите размер из списка.").into(),
        ),
        TextSizeError::Busy => (Tone::Danger, busy_copy(language).into()),
        TextSizeError::SaveFailed => (
            Tone::Danger,
            tr(
                "Could not save the text size. Try again.",
                "Не удалось сохранить размер текста. Повторите попытку.",
            )
            .into(),
        ),
        // Settings cannot reread the file; the panel's Refresh settings can.
        TextSizeError::ReloadRequired => (Tone::Warning, reload_copy(true, language).into()),
    });
    row()
        .child(form_row(
            theme,
            title,
            None,
            kit::segmented(theme).flex_wrap().children(
                TEXT_SIZE_PERCENT_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let label = format!("{choice}%");
                        let selected = settings.saved == choice;
                        let control = SettingsControl::Interface(
                            id,
                            InterfaceChange::TextSize {
                                expected: settings.saved,
                                selected: choice,
                            },
                        );
                        let action = (editable && !selected).then_some(control);
                        settings_segment(
                            ("text-size-choice", index),
                            label.clone(),
                            selected,
                            action,
                            cx,
                        )
                        .when_some(accessibility, |segment, frame| {
                            segment.child(frame.text_size_marker(
                                index,
                                format!("{title} · {label}"),
                                action,
                                ControlState::option(selected, editable),
                            ))
                        })
                    }),
            ),
        ))
        // A real line at the reading size, so the choice shows at once.
        .child(pages::whole(
            div()
                .text_size(freely_desktop::theme::text::reading())
                .line_height(freely_desktop::theme::text::reading_line())
                .text_color(rgb(theme.palette.ink))
                .child(tr(
                    "Answers and the transcript appear at this size.",
                    "Ответы и транскрипт выглядят так.",
                )),
        ))
        .when(settings.saving, |section| {
            let saving = tr("Saving the text size…", "Сохраняем размер текста…");
            section.child(
                announced(accessibility, Target::SettingsTextSizeStatus, saving.into())
                    .child(kit::working_line(theme, "text-size-saving", saving)),
            )
        })
        .when_some(status, |section, (tone, status)| {
            section.child(
                announced(
                    accessibility,
                    Target::SettingsTextSizeStatus,
                    status.clone(),
                )
                .child(kit::status_line(theme, tone, status)),
            )
        })
}

/// A status line VoiceOver reads and announces when it changes.
fn announced(accessibility: Option<&AccessibilityFrame>, target: Target, status: String) -> Div {
    div().relative().when_some(accessibility, |line, frame| {
        line.child(frame.marker(target, status.clone(), Some(status)))
    })
}

/// Another save holds the settings file for a moment.
fn busy_copy(language: MeetingLanguage) -> &'static str {
    crate::view::text(
        language,
        "Freely is saving another setting. Try again in a moment.",
        "Freely сохраняет другую настройку. Повторите через несколько секунд.",
    )
}

/// The plain name of a panel background choice: "Balanced 85%". The
/// percentage comes last; QA reads it from the current value.
fn opacity_name(language: MeetingLanguage, opacity: f64) -> String {
    let name = if opacity >= 1.0 {
        crate::view::text(language, "Solid", "Непрозрачная")
    } else if opacity >= 0.85 {
        crate::view::text(language, "Balanced", "Средняя")
    } else {
        crate::view::text(language, "See-through", "Прозрачная")
    };
    format!("{name} {:.0}%", opacity * 100.0)
}

/// What a background choice looks like: the panel, at that strength, over a
/// desktop with a low sun.
fn opacity_picture(theme: Theme, opacity: f64) -> Div {
    let p = theme.palette;
    let scene = theme.scene();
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
        .w_full()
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
                // Half beside the panel and half behind it, so what shows
                // through can be compared with what does not.
                .right(rems(-0.25))
                .bottom(rems(0.5))
                .size(rems(2.25))
                .rounded_full()
                .bg(rgb(scene.sun[0])),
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
                .bg(theme.alpha(p.canvas, opacity as f32))
                .child(line(0.62, 0.95))
                .child(line(0.44, 0.6)),
        )
}

/// The desktop behind the picture is the same in both looks, since the
/// desktop does not follow Freely.
const DESKTOP_SKY: u32 = 0x5c86a6;
const DESKTOP_DAWN: u32 = 0xf2a57e;

fn render_opacity(
    id: WindowId,
    settings: &PanelOpacitySettings,
    large: bool,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| crate::view::text(language, english, russian);
    let title = tr("Panel background", "Фон панели");
    let failure: Option<(Tone, String)> = settings.error.map(|error| match error {
        PanelOpacityError::InvalidSelection | PanelOpacityError::SaveFailed => (
            Tone::Danger,
            tr(
                "Could not save the panel background. Try again.",
                "Не удалось сохранить фон панели. Повторите попытку.",
            )
            .into(),
        ),
        PanelOpacityError::Busy => (Tone::Danger, busy_copy(language).into()),
        PanelOpacityError::ReloadRequired => (Tone::Warning, reload_copy(true, language).into()),
    });
    // The value reads the saved choice and any save in progress or failed,
    // so VoiceOver announces the result. After a successful save it ends
    // with the percentage, which QA reads.
    let mut current = settings.saved.map_or_else(
        || format!("{title} · {}", tr("Loading", "Загрузка")),
        |saved| format!("{title} · {}", opacity_name(language, saved)),
    );
    if settings.saving {
        current = format!("{} · {current}", tr("Saving", "Сохраняем"));
    } else if let Some((_, message)) = &failure {
        current = format!("{message} {current}");
    }
    let choices = PANEL_OPACITY_CHOICES
        .into_iter()
        .enumerate()
        .map(|(index, selected)| {
            let label = opacity_name(language, selected);
            let chosen = settings.saved == Some(selected);
            let control = settings.saved.map(|saved| {
                SettingsControl::Interface(
                    id,
                    InterfaceChange::Opacity {
                        expected: saved,
                        selected,
                    },
                )
            });
            let available = control.is_some() && settings.can_save();
            let action = control.filter(|_| !chosen && available);
            background_choice(theme, index, &label, selected, chosen, available, large)
                .when_some(action, |choice, action| {
                    choice.on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(crate::Message::Settings(action));
                    }))
                })
                .when_some(accessibility, |choice, frame| {
                    choice.child(frame.opacity_marker(
                        index,
                        format!("{title} · {label}"),
                        action,
                        ControlState::option(chosen, available),
                    ))
                })
        });
    // A note only while macOS decides: the choice is kept for later.
    let system = if theme.contrast {
        Some(tr(
            "Increase contrast is on in macOS, so the panel stays solid and its lines are stronger.",
            "В macOS включено «Увеличить контрастность», поэтому панель непрозрачная, а линии заметнее.",
        ))
    } else if force_solid() {
        Some(tr(
            "Reduce transparency is on in macOS, so the panel stays solid.",
            "В macOS включено «Уменьшить прозрачность», поэтому панель непрозрачная.",
        ))
    } else {
        None
    };
    row()
        .child(pages::whole(
            kit::row_text(
                theme,
                title,
                Some(tr(
                    "How much of the desktop shows through.",
                    "Насколько просвечивает рабочий стол.",
                )),
            )
            .flex_none()
            .relative()
            .when_some(accessibility, |row, frame| {
                row.child(frame.marker(Target::OpacitySetting, title.into(), Some(current.clone())))
            }),
        ))
        .child(
            div()
                .flex()
                .gap(px(space::M))
                // The pictures sit on the row's edge; their tint reaches out.
                .mx(px(-space::S))
                .when(large, |choices| choices.flex_col())
                .children(choices.into_iter().map(pages::whole)),
        )
        .when(settings.saved.is_none(), |section| {
            section.child(kit::working_line(
                theme,
                "panel-opacity-loading",
                tr(
                    "Loading the saved panel background. The choices unlock when it arrives.",
                    "Загружаем сохранённый фон панели. Варианты станут доступны после этого.",
                ),
            ))
        })
        .when_some(system, |section, note| {
            section.child(kit::status_line(theme, Tone::Neutral, note))
        })
        .when(settings.saving, |section| {
            section.child(kit::working_line(
                theme,
                "panel-opacity-saving",
                tr("Saving the panel background…", "Сохраняем фон панели…"),
            ))
        })
        .when_some(failure, |section, (tone, message)| {
            section.child(kit::status_line(theme, tone, message))
        })
}

/// One background: its picture, then a radio mark and its name. At large
/// text the name stands beside the picture.
fn background_choice(
    theme: Theme,
    index: usize,
    label: &str,
    opacity: f64,
    chosen: bool,
    available: bool,
    large: bool,
) -> Stateful<Div> {
    let p = theme.palette;
    let off = !available && !chosen;
    let hover = theme.row_hover_fill();
    let focus = kit::focus_look(
        theme,
        chosen.then(|| rgb(p.accent_soft)),
        p.control_hover,
        p.ink,
    );
    let choice = div()
        .id(("panel-opacity-choice", index))
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .gap(px(space::M))
        .p(px(space::S))
        .rounded(px(radius::CONTROL))
        .map(|choice| match large {
            true => choice.items_center(),
            false => choice.flex_col(),
        })
        .when(chosen, |choice| choice.bg(theme.soft_fill(Tone::Accent)))
        .when(theme.contrast, |choice| {
            choice
                .border_1()
                .border_color(rgb(if chosen { p.accent_fill } else { p.outline }))
        })
        .child(
            opacity_picture(theme, opacity)
                .when(large, |picture| picture.w(rems(5.5)))
                .map(|picture| match off {
                    true => kit::faded(theme, picture),
                    false => picture,
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .px(px(space::XS))
                .pb(px(space::XXS))
                .child(match off {
                    true => kit::choice_mark_off(theme, Mark::Radio, false),
                    false => kit::choice_mark(theme, Mark::Radio, chosen),
                })
                .child(
                    div()
                        .min_w_0()
                        .text_color(rgb(if chosen {
                            p.ink
                        } else if available {
                            p.muted
                        } else {
                            p.disabled
                        }))
                        .child(SharedString::from(label.to_owned())),
                ),
        );
    if off {
        return choice.cursor_default().tab_stop(false);
    }
    choice.tab_index(0).focused(&focus).when(!chosen, |choice| {
        choice.cursor_pointer().hover(move |style| style.bg(hover))
    })
}

/// Whether the panel can be moved. The Actions menu calls it by the same
/// name.
fn render_position(
    view: &PanelView,
    id: WindowId,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| crate::view::text(language, english, russian);
    let locked = view.position_locked;
    let available = !view.position_saving;
    let title = tr("Lock position", "Заблокировать положение");
    let help = tr(
        "The panel can't be moved or resized by accident.",
        "Панель нельзя случайно сдвинуть или растянуть.",
    );
    let failure = view.position_error.then(|| {
        tr(
            "Could not save the position lock. Try again.",
            "Не удалось сохранить блокировку положения. Повторите попытку.",
        )
    });
    let action = available.then_some(SettingsControl::Interface(
        id,
        InterfaceChange::PositionLock { locked: !locked },
    ));
    div()
        .flex()
        .flex_col()
        .flex_none()
        .child(
            switch_row(
                theme,
                "settings-position-lock",
                title,
                Some(help.into()),
                locked,
                available,
            )
            .when_some(action, |row, action| {
                row.on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(crate::Message::Settings(action));
                }))
            })
            .when_some(accessibility, |row, frame| {
                row.child(frame.settings_state_marker(
                    Target::SettingsPositionLock,
                    title.to_owned(),
                    Some(failure.unwrap_or(help)),
                    action,
                    ControlState::check(locked),
                ))
            }),
        )
        .when_some(failure, |row, failure| {
            row.child(switch_note(kit::status_line(theme, Tone::Danger, failure)))
        })
}

/// What a shortcut row says about whether its keys work now. A shortcut
/// that is off shows the word as a chip, not as a key.
fn shortcut_row(
    theme: Theme,
    title: &'static str,
    keys: Result<String, &'static str>,
    tone: Tone,
    status: &'static str,
) -> Div {
    let keys = match keys {
        Ok(keys) => kit::keycap(theme, keys).into_any_element(),
        Err(off) => kit::chip(theme, Tone::Neutral, off).into_any_element(),
    };
    // Keys that work need only their name. A problem gets its own line,
    // with the way out, where it is read before the keys are tried.
    if matches!(tone, Tone::Warning | Tone::Danger) {
        return row()
            .child(form_row(theme, title, None, keys))
            .child(kit::status_line(theme, tone, status));
    }
    setting(theme, title, Some(status.into()), keys)
}

/// The keys that open Actions. Freely handles them itself, only while its
/// panel is in front, so they are never rebound, taken or off.
const ACTIONS_KEYS: &str = "⌘K";

/// The Actions row's name and where its keys work.
fn actions_shortcut(language: MeetingLanguage) -> (&'static str, &'static str) {
    let tr = |english, russian| crate::view::text(language, english, russian);
    (
        tr("Actions", "Действия"),
        tr(
            "Search commands while the Freely panel is in front.",
            "Поиск команд, когда панель Freely впереди.",
        ),
    )
}

/// What VoiceOver reads as a row's value: its keys, then its status.
fn spoken_shortcut(keys: &str, status: &str) -> String {
    format!("{keys}. {status}")
}

/// A row for keys that never change here. VoiceOver reads its name, its
/// keys and its status when it reaches the row, and nothing is announced.
fn fixed_shortcut_row(
    theme: Theme,
    target: Target,
    title: &'static str,
    keys: String,
    (tone, status): (Tone, &'static str),
    accessibility: Option<&AccessibilityFrame>,
) -> Div {
    let spoken = spoken_shortcut(&keys, status);
    div()
        .relative()
        .child(shortcut_row(theme, title, Ok(keys), tone, status))
        .when_some(accessibility, |row, frame| {
            row.child(frame.marker(target, title.into(), Some(spoken)))
        })
}

fn render_shortcuts(
    view: &PanelView,
    id: WindowId,
    state: Option<HintShortcutState>,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Vec<Div> {
    let theme = theme();
    let settings = &view.hint_shortcut;
    let tr = |english, russian| crate::view::text(language, english, russian);
    // The keys the host registered, not the default: they may be rebound,
    // taken by another app or off.
    let toggle = ToggleHint::of(settings.toggle);
    let (toggle_tone, toggle_status) = toggle.status(language);
    let toggle_title = tr("Show or hide Freely", "Показать или скрыть Freely");
    let (actions_title, actions_status) = actions_shortcut(language);
    let section = group(tr("Keyboard shortcuts", "Сочетания клавиш"))
        .row(
            // VoiceOver reads the keys, or Off, and whether they work now.
            div()
                .relative()
                .child(shortcut_row(
                    theme,
                    toggle_title,
                    toggle
                        .keys()
                        .map(str::to_owned)
                        .ok_or(tr("Off", "Выключено")),
                    toggle_tone,
                    toggle_status,
                ))
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(
                        Target::ToggleShortcutSetting,
                        toggle_title.into(),
                        Some(toggle.spoken(language)),
                    ))
                }),
        )
        .row(fixed_shortcut_row(
            theme,
            Target::ActionsShortcutSetting,
            actions_title,
            ACTIONS_KEYS.into(),
            (Tone::Neutral, actions_status),
            accessibility,
        ));
    let Some(state) = state else {
        return vec![section
            .row(row().child(kit::working_line(
                theme,
                "hint-shortcut-loading",
                tr(
                    "Checking the hint shortcut…",
                    "Проверяем сочетание для подсказки…",
                ),
            )))
            .build(theme)];
    };
    let extra = state.availability != HintShortcutAvailability::Unavailable;
    let (tone, status) = match state.availability {
        HintShortcutAvailability::Available => (
            Tone::Success,
            tr(
                "Use this shortcut during a meeting to request a hint.",
                "Во время встречи нажмите это сочетание, чтобы запросить подсказку.",
            ),
        ),
        HintShortcutAvailability::Disabled => (
            Tone::Neutral,
            tr(
                "The shortcut is off. Use the Hint button during the meeting.",
                "Сочетание выключено. Во время встречи нажмите «Подсказать».",
            ),
        ),
        HintShortcutAvailability::Conflict => (
            Tone::Warning,
            tr(
                "This shortcut is already used by Freely. Choose another or use the Hint button.",
                "Это сочетание уже используется в Freely. Выберите другое или нажмите «Подсказать».",
            ),
        ),
        HintShortcutAvailability::Unavailable => (
            Tone::Warning,
            tr(
                "Enable extra shortcuts below, or use the Hint button.",
                "Включите дополнительные сочетания ниже или нажмите «Подсказать».",
            ),
        ),
    };
    let current_hint = state
        .chord
        .map_or_else(|| tr("Off", "Выключено").to_owned(), |chord| chord.label());
    // Only the Privacy page test proves that a recovery shortcut reaches
    // Freely, so a row reads as ready only after its test.
    let recovery = view.display_share_recovery;
    let recovery_row = |tested: bool| match state.availability {
        HintShortcutAvailability::Available if tested => (
            Tone::Success,
            tr(
                "Tested. Ready for display sharing.",
                "Проверено. Готово для показа экрана.",
            ),
        ),
        HintShortcutAvailability::Available => (
            Tone::Neutral,
            tr(
                "Available. Test it on the Privacy page before display sharing.",
                "Доступно. Проверьте на странице «Защита» перед показом экрана.",
            ),
        ),
        // The row under these says what is missing and turns it on.
        HintShortcutAvailability::Unavailable => (
            Tone::Neutral,
            tr(
                "Needs the extra shortcuts.",
                "Нужны дополнительные сочетания.",
            ),
        ),
        HintShortcutAvailability::Disabled | HintShortcutAvailability::Conflict => (
            Tone::Neutral,
            tr(
                "Test it on the Privacy page before display sharing.",
                "Проверьте на странице «Защита» перед показом экрана.",
            ),
        ),
    };
    let failure = settings.error.map(|error| match error {
        HintShortcutError::Unsupported => (
            Tone::Danger,
            tr(
                "Choose a shortcut from the list.",
                "Выберите сочетание из списка.",
            )
            .to_owned(),
        ),
        HintShortcutError::Conflict => (
            Tone::Danger,
            tr(
                "This shortcut is assigned to another Freely action.",
                "Это сочетание назначено другому действию Freely.",
            )
            .to_owned(),
        ),
        HintShortcutError::Busy => (Tone::Danger, busy_copy(language).to_owned()),
        HintShortcutError::SaveFailed => (
            Tone::Danger,
            tr(
                "The shortcut could not be saved. Try again.",
                "Сочетание не удалось сохранить. Повторите попытку.",
            )
            .to_owned(),
        ),
        HintShortcutError::ReloadRequired => (Tone::Warning, reload_copy(true, language).into()),
    });
    // The value carries a save in progress or its failure, so VoiceOver
    // announces the result.
    let mut hint_value = format!("{current_hint}. {status}");
    if settings.saving {
        hint_value = format!(
            "{} {hint_value}",
            tr("Saving the shortcut…", "Сохраняем сочетание…")
        );
    } else if let Some((_, message)) = &failure {
        hint_value = format!("{message} {hint_value}");
    }
    let shortcut_error = view
        .session
        .error
        .as_deref()
        .and_then(|error| crate::preparation::shortcut_error_message(error, language));
    let title = tr("Hint", "Подсказка");
    let problem = tone == Tone::Warning;
    let choices = kit::segmented(theme).flex_wrap().children(
        HINT_SHORTCUT_CHOICES
            .into_iter()
            .enumerate()
            .map(|(index, choice)| {
                let label =
                    choice.map_or_else(|| tr("Off", "Выключено").to_owned(), |chord| chord.label());
                let selected = state.chord == choice;
                let control = SettingsControl::Interface(
                    id,
                    InterfaceChange::HintShortcut {
                        expected: state.chord,
                        selected: choice,
                    },
                );
                let available = settings.available();
                let action = (available && !selected).then_some(control);
                settings_segment(
                    ("hint-shortcut-choice", index),
                    label.clone(),
                    selected,
                    action,
                    cx,
                )
                .when_some(accessibility, |segment, frame| {
                    segment.child(frame.hint_shortcut_marker(
                        index,
                        label,
                        action,
                        ControlState::option(selected, available),
                    ))
                })
            }),
    );
    let hint = row()
        .child(pages::whole(
            kit::row_text(theme, title, (!problem).then_some(status))
                .flex_none()
                .relative()
                .when_some(accessibility, |label, frame| {
                    label.child(frame.marker(
                        Target::HintSetting,
                        tr("Hint shortcut", "Сочетание для подсказки").into(),
                        Some(hint_value),
                    ))
                }),
        ))
        .child(pages::whole(hugging(choices)))
        .when(problem, |row| {
            row.child(kit::status_line(theme, tone, status))
        })
        .when(settings.saving, |row| {
            row.child(kit::working_line(
                theme,
                "hint-shortcut-saving",
                tr("Saving the shortcut…", "Сохраняем сочетание…"),
            ))
        })
        .when_some(failure, |row, (tone, message)| {
            row.child(kit::status_line(theme, tone, message))
        });
    // The full Russian label is wider than the card at large text, so the
    // button may shrink and wrap it.
    let enable = (!extra).then(|| {
        row()
            .child(labelled(
                kit::row_text(
                    theme,
                    tr(
                        "Extra shortcuts are off",
                        "Дополнительные сочетания выключены",
                    ),
                    Some(tr(
                        "Hint, Unlock and Show need Accessibility access in macOS.",
                        "Подсказке, разблокировке и показу нужен универсальный доступ macOS.",
                    )),
                ),
                settings_button(
                    "enable-shortcuts",
                    tr(
                        "Enable extra shortcuts",
                        "Включить дополнительные сочетания",
                    ),
                    Role::Primary,
                    None,
                    view.preparation
                        .as_ref()
                        .is_some_and(|prep| !prep.submitting)
                        .then_some(SettingsControl::EnableShortcuts(id)),
                    Target::SettingsEnableShortcuts,
                    accessibility,
                    cx,
                ),
            ))
            // What macOS answered, under the button that asked.
            .when_some(shortcut_error, |row, message| {
                row.child(
                    announced(
                        accessibility,
                        Target::SettingsShortcutsStatus,
                        message.clone(),
                    )
                    .child(kit::status_line(theme, Tone::Warning, message)),
                )
            })
    });
    vec![
        section.row(hint).row_when(enable).build(theme),
        group(tr("After sharing your display", "После показа экрана"))
            .row(fixed_shortcut_row(
                theme,
                Target::UnlockShortcutSetting,
                tr("Unlock Freely", "Разблокировать Freely"),
                DISPLAY_SHARE_UNLOCK_SHORTCUT.label(),
                recovery_row(recovery.unlock_tested),
                accessibility,
            ))
            .row(fixed_shortcut_row(
                theme,
                Target::ShowShortcutSetting,
                tr("Show its windows", "Показать его окна"),
                DISPLAY_SHARE_SHOW_SHORTCUT.label(),
                recovery_row(recovery.show_tested),
                accessibility,
            ))
            .build(theme),
    ]
}

#[cfg(test)]
#[test]
fn opacity_choices_have_plain_names_that_end_with_the_percentage() {
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        let names: Vec<_> = PANEL_OPACITY_CHOICES
            .into_iter()
            .map(|opacity| opacity_name(language, opacity))
            .collect();
        assert_eq!(names.len(), 3);
        for (name, opacity) in names.iter().zip(PANEL_OPACITY_CHOICES) {
            assert!(
                name.ends_with(&format!("{:.0}%", opacity * 100.0)),
                "{name}"
            );
        }
    }
    assert_eq!(
        opacity_name(MeetingLanguage::English, 0.76),
        "See-through 76%"
    );
    assert_eq!(opacity_name(MeetingLanguage::English, 0.85), "Balanced 85%");
    assert_eq!(opacity_name(MeetingLanguage::English, 1.0), "Solid 100%");
    assert_eq!(
        opacity_name(MeetingLanguage::Russian, 0.76),
        "Прозрачная 76%"
    );
    assert_eq!(opacity_name(MeetingLanguage::Russian, 0.85), "Средняя 85%");
    assert_eq!(
        opacity_name(MeetingLanguage::Russian, 1.0),
        "Непрозрачная 100%"
    );
    // The names carry no separator of their own: the current value puts
    // one between the title and the name, and still ends with the percent.
    for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
        for opacity in PANEL_OPACITY_CHOICES {
            assert!(!opacity_name(language, opacity).contains('·'));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_selection_requires_its_current_value_and_no_pending_write() {
        let original = HINT_SHORTCUT_CHOICES[0];
        let selected = HINT_SHORTCUT_CHOICES[1];
        let mut editor = HintShortcutPanel::new(Some(HintShortcutState {
            chord: original,
            availability: HintShortcutAvailability::Available,
        }));
        assert!(!editor.begin_save(None, selected));
        assert!(editor.begin_save(original, selected));
        assert!(!editor.begin_save(original, HINT_SHORTCUT_CHOICES[2]));
    }

    #[test]
    fn the_show_or_hide_hint_follows_the_registered_keys() {
        use freely_storage::{ShortcutKey, ShortcutModifiers};
        let state = |chord: Option<ShortcutChord>, availability| {
            Some(ToggleShortcutState {
                chord,
                availability,
            })
        };
        let default = Some(ShortcutChord::MACOS_TOGGLE);
        let rebound = Some(ShortcutChord::from_key(
            ShortcutKey::Space,
            ShortcutModifiers::CONTROL.union(ShortcutModifiers::OPTION),
        ));
        assert_eq!(
            ToggleHint::of(state(default, HintShortcutAvailability::Available)),
            ToggleHint::Works("⌘\\".into())
        );
        // A rebound shortcut shows its own keys, not the default.
        let hint = ToggleHint::of(state(rebound, HintShortcutAvailability::Available));
        assert_eq!(hint.keys(), rebound.map(|chord| chord.label()).as_deref());
        assert_ne!(hint.keys(), Some("⌘\\"));
        assert_eq!(
            ToggleHint::of(state(default, HintShortcutAvailability::Conflict)),
            ToggleHint::InUse("⌘\\".into())
        );
        assert_eq!(
            ToggleHint::of(state(default, HintShortcutAvailability::Unavailable)),
            ToggleHint::Unavailable("⌘\\".into())
        );
        // Off, unbound or not reported: no keys are promised.
        for off in [
            state(default, HintShortcutAvailability::Disabled),
            state(None, HintShortcutAvailability::Available),
            None,
        ] {
            let hint = ToggleHint::of(off);
            assert_eq!(hint, ToggleHint::Off);
            assert_eq!(hint.keys(), None);
            assert_eq!(hint.welcome_tail(MeetingLanguage::English), None);
            // Keys turned off are still set, so the row says the shortcut
            // is off rather than that no keys exist.
            assert_eq!(
                hint.status(MeetingLanguage::English).1,
                "The shortcut is off. Open Freely from the menu bar."
            );
            assert_eq!(
                hint.status(MeetingLanguage::Russian).1,
                "Сочетание выключено. Открывайте Freely из строки меню."
            );
        }
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            for hint in [
                ToggleHint::Works("⌘\\".into()),
                ToggleHint::InUse("⌘\\".into()),
                ToggleHint::Unavailable("⌘\\".into()),
                ToggleHint::Off,
            ] {
                let (tone, status) = hint.status(language);
                assert!(!status.is_empty());
                // Only keys that work read as a plain fact.
                assert_eq!(
                    tone == Tone::Warning,
                    matches!(hint, ToggleHint::InUse(_) | ToggleHint::Unavailable(_))
                );
            }
        }
        assert_eq!(
            ToggleHint::Works(String::new()).welcome_tail(MeetingLanguage::Russian),
            Some("показывает и скрывает его")
        );
    }

    #[test]
    fn voiceover_hears_whether_the_show_or_hide_keys_work() {
        let english = MeetingLanguage::English;
        let russian = MeetingLanguage::Russian;
        let works = ToggleHint::Works("⌘\\".into());
        let in_use = ToggleHint::InUse("⌘\\".into());
        let unavailable = ToggleHint::Unavailable("⌘\\".into());
        // Welcome's line is read as written, with the keys and what they
        // do now; its value adds the same status as the Settings row.
        assert_eq!(
            works.welcome_words(english),
            "Freely lives in the menu bar · ⌘\\ shows or hides it"
        );
        assert_eq!(
            in_use.welcome_words(russian),
            "Freely живёт в строке меню · ⌘\\ уже занято"
        );
        assert_eq!(
            unavailable.welcome_words(english),
            "Freely lives in the menu bar · ⌘\\ isn't available now"
        );
        assert_eq!(
            ToggleHint::Off.welcome_words(english),
            "Freely lives in the menu bar"
        );
        // The Settings row reads the keys or Off, then its status.
        assert_eq!(
            works.spoken(english),
            "⌘\\. Works in any app. No Accessibility access needed."
        );
        assert_eq!(
            in_use.spoken(english),
            "⌘\\. These keys are already in use. Open Freely from the menu bar instead."
        );
        assert_eq!(
            unavailable.spoken(russian),
            "⌘\\. macOS не приняла это сочетание. Открывайте Freely из строки меню."
        );
        assert_eq!(
            ToggleHint::Off.spoken(english),
            "Off. The shortcut is off. Open Freely from the menu bar."
        );
        assert_eq!(
            ToggleHint::Off.spoken(russian),
            "Выключено. Сочетание выключено. Открывайте Freely из строки меню."
        );
    }

    #[test]
    fn voiceover_hears_the_keys_that_open_actions() {
        assert_eq!(actions_shortcut(MeetingLanguage::English).0, "Actions");
        assert_eq!(actions_shortcut(MeetingLanguage::Russian).0, "Действия");
        // The keys, then the line the row shows under its name.
        let spoken = |language| spoken_shortcut(ACTIONS_KEYS, actions_shortcut(language).1);
        assert_eq!(
            spoken(MeetingLanguage::English),
            "⌘K. Search commands while the Freely panel is in front."
        );
        assert_eq!(
            spoken(MeetingLanguage::Russian),
            "⌘K. Поиск команд, когда панель Freely впереди."
        );
    }

    #[test]
    fn opacity_selection_rejects_a_stale_or_duplicate_choice() {
        let mut editor = PanelOpacitySettings {
            saved: Some(0.94),
            saving: false,
            error: None,
        };
        assert!(!editor.begin_save(1.0, 0.85));
        assert!(editor.begin_save(0.94, 0.85));
        assert!(!editor.begin_save(0.94, 1.0));
    }
}
