use super::{preparation, PanelOpacitySettings, PanelView, TextSizeSettings};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::Message;
use freely_mac_host::protocol::{
    HintShortcutAvailability, HintShortcutError, HintShortcutState, MeetingLanguage,
    PanelOpacityError, TextSizeError, HINT_SHORTCUT_CHOICES, PANEL_OPACITY_CHOICES,
};
use freely_storage::{ShortcutChord, TEXT_SIZE_PERCENT_CHOICES};
use gpui::{div, prelude::*, rgb, Context, Div, KeyDownEvent, Stateful};

pub(crate) struct HintShortcutPanel {
    pub(crate) state: Option<HintShortcutState>,
    pub(crate) open: bool,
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
            open: false,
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
        if !self.open
            || !self.available()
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
    open: bool,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    preparation::option(id, label, false)
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::SetAppearanceSettingsOpen(open));
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            if !event.is_held && preparation::activates_model_control(event) {
                cx.stop_propagation();
                let _ = view.send.send(Message::SetAppearanceSettingsOpen(open));
            }
        }))
        .relative()
        .when_some(accessibility, |button, accessibility| {
            button.child(accessibility.appearance_marker(label, open))
        })
}

pub(super) fn render(
    settings: &HintShortcutPanel,
    state: HintShortcutState,
    opacity: &PanelOpacitySettings,
    text_size: &TextSizeSettings,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let tr = |english, russian| preparation::text(language, english, russian);
    let status = match state.availability {
        HintShortcutAvailability::Available => tr(
            "Available during meetings while the Freely shortcuts are enabled.",
            "Доступно во время встречи, пока горячие клавиши Freely включены.",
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
            "The shortcut is unavailable. Enable shortcuts or use the Hint button.",
            "Сочетание недоступно. Включите горячие клавиши или нажмите «Подсказать».",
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
        .child(render_text_size(text_size, language, accessibility, cx))
        .when_some(opacity.saved, |panel, saved| {
            panel.child(render_opacity(opacity, saved, language, accessibility, cx))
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
                        let button = preparation::option(
                            ("hint-shortcut-choice", index),
                            label.clone(),
                            state.chord == choice,
                        );
                        if !settings.available() || state.chord == choice {
                            return button.tab_stop(false).cursor_default();
                        }
                        button
                            .on_click(cx.listener(move |view, _, _, _| {
                                let _ = view.send.send(Message::SetHintShortcut {
                                    expected: state.chord,
                                    selected: choice,
                                });
                            }))
                            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                                if !event.is_held && preparation::activates_model_control(event) {
                                    cx.stop_propagation();
                                    let _ = view.send.send(Message::SetHintShortcut {
                                        expected: state.chord,
                                        selected: choice,
                                    });
                                }
                            }))
                            .relative()
                            .when_some(accessibility, |button, frame| {
                                button.child(frame.hint_shortcut_marker(
                                    index,
                                    label,
                                    state.chord,
                                    choice,
                                ))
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
            false,
            accessibility,
            cx,
        )))
}

fn render_text_size(
    settings: &TextSizeSettings,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| preparation::text(language, english, russian);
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
                        preparation::option(("text-size-choice", index), label, selected)
                            .on_click(cx.listener(move |view, _, _, _| {
                                let _ = view.send.send(Message::ChooseTextSize(choice));
                            }))
                            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                                if !event.is_held && preparation::activates_model_control(event) {
                                    cx.stop_propagation();
                                    let _ = view.send.send(Message::ChooseTextSize(choice));
                                }
                            }))
                            .relative()
                            .when_some(accessibility, |button, accessibility| {
                                button.child(accessibility.text_size_marker(
                                    index,
                                    accessible_label,
                                    choice,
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
    settings: &PanelOpacitySettings,
    saved: f64,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| preparation::text(language, english, russian);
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
                        let button = preparation::option(
                            ("panel-opacity-choice", index),
                            label.clone(),
                            saved == selected,
                        );
                        if saved == selected || !settings.can_save() {
                            return button.tab_stop(false).cursor_default();
                        }
                        button
                            .on_click(cx.listener(move |view, _, _, _| {
                                let _ = view.send.send(Message::SetPanelOpacity {
                                    expected: saved,
                                    selected,
                                });
                            }))
                            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                                if !event.is_held && preparation::activates_model_control(event) {
                                    cx.stop_propagation();
                                    let _ = view.send.send(Message::SetPanelOpacity {
                                        expected: saved,
                                        selected,
                                    });
                                }
                            }))
                            .relative()
                            .when_some(accessibility, |button, frame| {
                                button.child(frame.opacity_marker(
                                    index,
                                    format!(
                                        "{} · {label}",
                                        tr("Backdrop opacity", "Непрозрачность фона")
                                    ),
                                    saved,
                                    selected,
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
    fn shortcut_selection_requires_an_open_editor_and_its_current_value() {
        let original = HINT_SHORTCUT_CHOICES[0];
        let selected = HINT_SHORTCUT_CHOICES[1];
        let mut editor = HintShortcutPanel::new(Some(HintShortcutState {
            chord: original,
            availability: HintShortcutAvailability::Available,
        }));
        assert!(!editor.begin_save(original, selected));
        editor.open = true;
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
