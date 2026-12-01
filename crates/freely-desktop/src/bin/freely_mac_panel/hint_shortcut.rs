use super::{preparation, PanelView};
use crate::appearance::colors;
use crate::Message;
use freely_mac_host::protocol::{
    HintShortcutAvailability, HintShortcutError, HintShortcutState, MeetingLanguage,
    HINT_SHORTCUT_CHOICES,
};
use gpui::{div, prelude::*, rgb, Context, Div};

pub(super) struct HintShortcutPanel {
    pub(super) state: Option<HintShortcutState>,
    pub(super) open: bool,
    pub(super) saving: bool,
    pub(super) error: Option<HintShortcutError>,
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
}

pub(super) fn render(
    settings: &HintShortcutPanel,
    state: HintShortcutState,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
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
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_xl()
                .child(tr("Hint shortcut", "Клавиша подсказки")),
        )
        .child(div().text_sm().child(status))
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
                            label,
                            state.chord == choice,
                        );
                        if !settings.available() || state.chord == choice {
                            return button.tab_stop(false).cursor_default();
                        }
                        button.on_click(cx.listener(move |view, _, _, cx| {
                            let hint = &mut view.hint_shortcut;
                            if view.session_running
                                || !hint.open
                                || !hint.available()
                                || hint.state != Some(state)
                            {
                                return;
                            }
                            hint.saving = view
                                .send
                                .send(Message::SetHintShortcut {
                                    expected: state.chord,
                                    selected: choice,
                                })
                                .is_ok();
                            hint.error = None;
                            cx.notify();
                        }))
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
        .child(div().flex().child(
            preparation::option("hint-shortcut-back", tr("Back", "Назад"), false).on_click(
                cx.listener(|view, _, _, cx| {
                    view.hint_shortcut.open = false;
                    cx.notify();
                }),
            ),
        ))
}
