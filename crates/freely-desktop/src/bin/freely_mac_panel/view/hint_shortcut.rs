use super::{PanelOpacitySettings, PanelView, TextSizeSettings};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::settings_window::{InterfaceChange, SettingsControl, SettingsSection};
use crate::Message;
use freely_mac_host::protocol::{
    HintShortcutAvailability, HintShortcutError, HintShortcutState, MeetingLanguage,
    PanelOpacityError, TextSizeError, HINT_SHORTCUT_CHOICES, PANEL_OPACITY_CHOICES,
};
use freely_storage::{ShortcutChord, TEXT_SIZE_PERCENT_CHOICES};
use gpui::WindowId;
use gpui::{div, prelude::*, rgb, Context, Div, Stateful};

pub(crate) struct HintShortcutPanel {
    pub(crate) state: Option<HintShortcutState>,
    pub(crate) saving: bool,
    pub(crate) error: Option<HintShortcutError>,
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

pub(super) fn appearance_button(
    id: &'static str,
    label: &'static str,
    done: Option<WindowId>,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    crate::view::option(id, label, false)
        .on_click(cx.listener(move |view, _, _, _| {
            let message = match done {
                Some(id) => Message::Settings(SettingsControl::Done(id)),
                None => Message::OpenSettingsSection(SettingsSection::Interface),
            };
            let _ = view.send.send(message);
        }))
        .relative()
        .when_some(accessibility, |button, accessibility| {
            button.child(accessibility.appearance_marker(label, done))
        })
}

pub(super) fn render(
    view: &PanelView,
    id: WindowId,
    state: HintShortcutState,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let settings = &view.hint_shortcut;
    let language = view.settings_language();
    let opacity = &view.panel_opacity;
    let tr = |english, russian| crate::view::text(language, english, russian);
    let status = match state.availability {
        HintShortcutAvailability::Available => tr(
            "Use this shortcut during a meeting to request a hint.",
            "Во время встречи нажмите это сочетание, чтобы запросить подсказку.",
        ),
        HintShortcutAvailability::Disabled => tr(
            "The shortcut is off. Use the Hint button during the meeting.",
            "Горячая клавиша выключена. Во время встречи нажмите «Подсказать».",
        ),
        HintShortcutAvailability::Conflict => tr(
            "This shortcut is already used by Freely. Choose another or use the Hint button.",
            "Это сочетание уже используется в Freely. Выберите другое или нажмите «Подсказать».",
        ),
        HintShortcutAvailability::Unavailable => tr(
            "In meeting setup, choose “Enable extra shortcuts” or use the Hint button. The panel shortcut doesn’t need Accessibility access.",
            "При подготовке к встрече выберите «Включить доп. сочетания» или нажмите «Подсказать». Для показа и скрытия панели универсальный доступ не нужен.",
        ),
    };
    let current_hint = state
        .chord
        .map_or_else(|| tr("Off", "Выключено").to_owned(), |chord| chord.label());
    div()
        .id("appearance-and-shortcuts")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .gap_3()
        .child(
            div()
                .text_xl()
                .child(tr("Interface and shortcuts", "Интерфейс и клавиши")),
        )
        .child(render_text_size(
            id,
            &view.text_size,
            language,
            accessibility,
            cx,
        ))
        .when_some(opacity.saved, |panel, saved| {
            panel.child(render_opacity(
                id,
                opacity,
                saved,
                language,
                accessibility,
                cx,
            ))
        })
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(tr("Hint shortcut", "Клавиша подсказки")),
        )
        .child(
            div()
                .text_sm()
                .relative()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(
                        Target::HintSetting,
                        tr("Hint shortcut", "Клавиша подсказки").into(),
                        Some(format!("{current_hint}. {status}")),
                    ))
                })
                .child(status),
        )
        .when_some(state.chord, |panel, chord| {
            panel.child(div().text_sm().child(format!(
                "{} · {}",
                tr("Current shortcut", "Текущее сочетание"),
                chord.label()
            )))
        })
        .child(
            div().flex().flex_wrap().gap_2().children(
                HINT_SHORTCUT_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let label = choice.map_or_else(
                            || tr("Off", "Выключено").to_owned(),
                            |chord| chord.label(),
                        );
                        let button = crate::view::option(
                            ("hint-shortcut-choice", index),
                            label.clone(),
                            state.chord == choice,
                        );
                        if !settings.available() || state.chord == choice {
                            return button.tab_stop(false).cursor_default();
                        }
                        let control = SettingsControl::Interface(
                            id,
                            InterfaceChange::HintShortcut {
                                expected: state.chord,
                                selected: choice,
                            },
                        );
                        button
                            .on_click(cx.listener(move |view, _, _, _| {
                                let _ = view.send.send(Message::Settings(control));
                            }))
                            .relative()
                            .when_some(accessibility, |button, frame| {
                                button.child(frame.hint_shortcut_marker(index, label, control))
                            })
                    }),
            ),
        )
        .when(settings.saving, |panel| {
            panel.child(tr("Saving…", "Сохраняем…"))
        })
        .when_some(settings.error, |panel, error| {
            let message = match error {
                HintShortcutError::Unsupported => tr(
                    "Choose a shortcut from the list.",
                    "Выберите сочетание из списка.",
                ),
                HintShortcutError::Conflict => tr(
                    "This shortcut is assigned to another Freely action.",
                    "Это сочетание назначено другому действию Freely.",
                ),
                HintShortcutError::Busy => tr(
                    "Settings are busy. Try again from meeting preparation.",
                    "Настройки заняты. Повторите из подготовки к встрече.",
                ),
                HintShortcutError::SaveFailed => tr(
                    "The shortcut could not be saved. Try again.",
                    "Сочетание не удалось сохранить. Повторите попытку.",
                ),
                HintShortcutError::ReloadRequired => tr(
                    "Hide and reopen Freely to reload the saved shortcut.",
                    "Скройте и снова откройте Freely, чтобы перечитать сохранённое сочетание.",
                ),
            };
            panel.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(message),
            )
        })
        .child(div().flex().child(appearance_button(
            "hint-shortcut-back",
            tr("Done", "Готово"),
            Some(id),
            accessibility,
            cx,
        )))
}

fn render_text_size(
    id: WindowId,
    settings: &TextSizeSettings,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| crate::view::text(language, english, russian);
    let title = tr("Text size", "Размер текста");
    let status = settings.error.map(|error| match error {
        TextSizeError::InvalidSelection => {
            tr("Choose a size from the list.", "Выберите размер из списка.")
        }
        TextSizeError::Busy => tr(
            "Try again from meeting preparation.",
            "Повторите из подготовки к встрече.",
        ),
        TextSizeError::SaveFailed => tr(
            "Could not save the text size. Try again.",
            "Не удалось сохранить размер текста. Повторите попытку.",
        ),
        TextSizeError::ReloadRequired => tr(
            "Hide and reopen Freely to load the saved text size.",
            "Скройте и снова откройте Freely, чтобы перечитать размер текста.",
        ),
    });
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
        .child(
            div().flex().flex_wrap().gap_2().children(
                TEXT_SIZE_PERCENT_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let label = format!("{choice}%");
                        let selected = settings.saved == choice;
                        let accessible_label = if selected {
                            format!("{title} · {label} · {}", tr("Selected", "Выбрано"))
                        } else {
                            format!("{title} · {label}")
                        };
                        let control = SettingsControl::Interface(
                            id,
                            InterfaceChange::TextSize {
                                expected: settings.saved,
                                selected: choice,
                            },
                        );
                        crate::view::option(("text-size-choice", index), label, selected)
                            .on_click(cx.listener(move |view, _, _, _| {
                                let _ = view.send.send(Message::Settings(control));
                            }))
                            .relative()
                            .when_some(accessibility, |button, accessibility| {
                                button.child(accessibility.text_size_marker(
                                    index,
                                    accessible_label,
                                    control,
                                ))
                            })
                    }),
            ),
        )
        .when(settings.saving, |section| {
            section.child(div().text_sm().child(tr("Saving…", "Сохраняем…")))
        })
        .when_some(status, |section, status| {
            section.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(status),
            )
        })
}

fn render_opacity(
    id: WindowId,
    settings: &PanelOpacitySettings,
    saved: f64,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| crate::view::text(language, english, russian);
    let current = format!(
        "{} · {:.0}%",
        tr("Backdrop opacity", "Непрозрачность фона"),
        saved * 100.0,
    );
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .relative()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(
                        Target::OpacitySetting,
                        tr("Backdrop opacity", "Непрозрачность фона").into(),
                        Some(current.clone()),
                    ))
                })
                .child(current),
        )
        .child(
            div().flex().flex_wrap().gap_2().children(
                PANEL_OPACITY_CHOICES
                    .into_iter()
                    .enumerate()
                    .map(|(index, selected)| {
                        let label = format!("{:.0}%", selected * 100.0);
                        let button = crate::view::option(
                            ("panel-opacity-choice", index),
                            label.clone(),
                            saved == selected,
                        );
                        if saved == selected || !settings.can_save() {
                            return button.tab_stop(false).cursor_default();
                        }
                        let control = SettingsControl::Interface(
                            id,
                            InterfaceChange::Opacity {
                                expected: saved,
                                selected,
                            },
                        );
                        button
                            .on_click(cx.listener(move |view, _, _, _| {
                                let _ = view.send.send(Message::Settings(control));
                            }))
                            .relative()
                            .when_some(accessibility, |button, frame| {
                                button.child(frame.opacity_marker(
                                    index,
                                    format!(
                                        "{} · {label}",
                                        tr("Backdrop opacity", "Непрозрачность фона")
                                    ),
                                    control,
                                ))
                            })
                    }),
            ),
        )
        .when(colors().force_solid && saved < 1.0, |section| {
            section.child(div().text_sm().child(tr(
                "macOS accessibility settings currently use a solid backdrop.",
                "Настройки универсального доступа macOS сейчас делают фон сплошным.",
            )))
        })
        .when(settings.saving, |section| {
            section.child(div().text_sm().child(tr("Saving…", "Сохраняем…")))
        })
        .when_some(settings.error, |section, error| {
            let message = match error {
                PanelOpacityError::InvalidSelection | PanelOpacityError::SaveFailed => tr(
                    "Could not save the backdrop opacity. Try again.",
                    "Не удалось сохранить непрозрачность фона. Повторите попытку.",
                ),
                PanelOpacityError::Busy => tr(
                    "Settings are busy. Try again from meeting preparation.",
                    "Настройки заняты. Повторите из подготовки к встрече.",
                ),
                PanelOpacityError::ReloadRequired => tr(
                    "Hide and reopen Freely to reload the saved opacity.",
                    "Скройте и снова откройте Freely, чтобы перечитать непрозрачность.",
                ),
            };
            section.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(message),
            )
        })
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
