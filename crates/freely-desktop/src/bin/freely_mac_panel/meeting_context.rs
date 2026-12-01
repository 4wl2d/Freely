use super::PanelView;
use crate::local_answers::PROFILE_ROW_HEIGHT;
use crate::native::meeting_context_editor::{INSTRUCTIONS_HEIGHT, INSTRUCTIONS_LABEL_HEIGHT};
use crate::native::NativePanel;
use crate::preparation::{option, text};
use crate::Message;
use freely_mac_host::protocol::{
    MeetingContextSave, MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage,
    PanelEvent,
};
use freely_storage::MeetingContextPreset as Preset;
use gpui::{div, prelude::*, px, rgba, Context, Div, KeyDownEvent, Stateful};

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Close,
    Select(Preset),
    FocusInstructions,
    RestoreDefault,
    Save,
    EditorTab { backwards: bool },
}

enum Status {
    Editing,
    FinishComposition,
    TooLong,
    Saving(MeetingContextSettings),
    Saved,
    Unavailable,
    Reload,
}

pub(crate) struct MeetingContextPanel {
    saved: Option<MeetingContextSettings>,
    draft: Option<MeetingContextSettings>,
    status: Status,
}

impl MeetingContextPanel {
    pub(super) fn new(saved: Option<MeetingContextSettings>) -> Self {
        Self {
            saved,
            draft: None,
            status: Status::Editing,
        }
    }

    pub(crate) fn available(&self) -> bool {
        self.saved.is_some()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub(crate) fn blocks_start(&self) -> bool {
        self.is_open() || matches!(self.status, Status::Saving(_) | Status::Reload)
    }

    pub(crate) fn requires_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn close(&mut self, panel: &NativePanel) {
        self.draft = None;
        panel.hide_meeting_instructions();
        if !matches!(self.status, Status::Saving(_) | Status::Reload) {
            self.status = Status::Editing;
        }
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        panel: &NativePanel,
        language: MeetingLanguage,
    ) -> Option<PanelEvent> {
        match action {
            Action::Close => self.close(panel),
            Action::Open if !self.is_open() && !matches!(self.status, Status::Saving(_)) => {
                self.draft = self.saved.clone();
                self.show_draft(panel, language);
            }
            _ if !self.is_open() || matches!(self.status, Status::Saving(_) | Status::Reload) => {}
            Action::Select(preset) if self.selection() != Some(preset) => {
                if self.capture_draft(panel, language) {
                    if let Some(draft) = &mut self.draft {
                        draft.selected = Some(preset);
                    }
                    self.status = Status::Editing;
                    self.show_draft(panel, language);
                }
            }
            Action::FocusInstructions => panel.focus_meeting_instructions(),
            Action::RestoreDefault => {
                if let Some(preset) = self.selection() {
                    if let Some(draft) = &mut self.draft {
                        draft.replace_instructions(preset, preset.default_instructions().into());
                    }
                    self.status = Status::Editing;
                    self.show_draft(panel, language);
                }
            }
            Action::Save if self.selection().is_some() && self.capture_draft(panel, language) => {
                let expected = self.saved.clone()?;
                let proposed = self.draft.clone()?;
                panel.set_meeting_instructions_editable(false);
                self.status = Status::Saving(proposed.clone());
                return Some(PanelEvent::SaveMeetingContext(MeetingContextSave {
                    expected,
                    proposed,
                }));
            }
            _ => {}
        }
        None
    }

    pub(crate) fn saved(
        &mut self,
        result: Result<MeetingContextSettings, MeetingContextSaveFailure>,
        panel: &NativePanel,
    ) {
        let Status::Saving(proposed) = &self.status else {
            return;
        };
        self.status = match result {
            Ok(saved) if &saved == proposed => {
                self.saved = Some(saved);
                Status::Saved
            }
            Err(MeetingContextSaveFailure::InvalidInstructions) => Status::TooLong,
            Err(MeetingContextSaveFailure::Unavailable) => Status::Unavailable,
            Ok(_)
            | Err(
                MeetingContextSaveFailure::SelectionChanged
                | MeetingContextSaveFailure::PublicationUnknown,
            ) => Status::Reload,
        };
        if self.is_open() && !matches!(self.status, Status::Reload) {
            panel.set_meeting_instructions_editable(true);
        }
    }

    fn selection(&self) -> Option<Preset> {
        self.draft.as_ref().and_then(|settings| settings.selected)
    }

    fn capture_draft(&mut self, panel: &NativePanel, language: MeetingLanguage) -> bool {
        let Some((draft, preset)) = self
            .draft
            .as_mut()
            .and_then(|draft| draft.selected.map(|preset| (draft, preset)))
        else {
            return true;
        };
        let Some(entered) = panel.meeting_instructions() else {
            self.status = Status::FinishComposition;
            return false;
        };
        if entered.len() > Preset::MAX_INSTRUCTIONS_BYTES {
            self.status = Status::TooLong;
            return false;
        }
        record_edit(draft, preset, entered, language);
        true
    }

    fn show_draft(&self, panel: &NativePanel, language: MeetingLanguage) {
        if let Some((draft, preset)) = self
            .draft
            .as_ref()
            .and_then(|draft| draft.selected.map(|preset| (draft, preset)))
        {
            panel.show_meeting_instructions(
                display_instructions(draft, preset, language),
                instructions_label(language),
            );
            panel.set_meeting_instructions_editable(!matches!(self.status, Status::Reload));
        } else {
            panel.hide_meeting_instructions();
        }
    }
}

fn instructions_label(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Instructions for the next meeting",
        "Инструкции для следующей встречи",
    )
}

fn display_instructions(
    draft: &MeetingContextSettings,
    preset: Preset,
    language: MeetingLanguage,
) -> &str {
    let instructions = draft.instructions(preset);
    if language != MeetingLanguage::Russian || instructions != preset.default_instructions() {
        return instructions;
    }
    match preset {
        Preset::General => "",
        Preset::WorkMeeting => "Сосредоточься на конкретных решениях, компромиссах, препятствиях и следующих шагах, подтверждённых разговором.",
        Preset::Interview => "Предлагай естественные и конкретные реплики. Опирайся на опыт, которым поделился пользователь. Если деталей не хватает, предложи уточнить их.",
        Preset::LanguageLearning => "Используй понятные, естественные формулировки. Когда это уместно, кратко поясни одно удачное исправление или подходящее слово.",
    }
}

fn record_edit(
    draft: &mut MeetingContextSettings,
    preset: Preset,
    entered: String,
    language: MeetingLanguage,
) {
    if entered != display_instructions(draft, preset, language) {
        draft.replace_instructions(preset, entered);
    }
}

fn preset_label(preset: Preset, language: MeetingLanguage) -> &'static str {
    match preset {
        Preset::General => text(language, "General", "Общий"),
        Preset::WorkMeeting => text(language, "Work meeting", "Рабочая встреча"),
        Preset::Interview => text(language, "Interview", "Собеседование"),
        Preset::LanguageLearning => text(language, "Language learning", "Изучение языка"),
    }
}

pub(crate) fn control(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: Action,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    option(id, label, selected)
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::MeetingContext(action));
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
            let key = &event.keystroke;
            if matches!(key.key.as_str(), "enter" | "space")
                && !key.modifiers.platform
                && !key.modifiers.alt
                && !key.modifiers.control
                && !key.modifiers.shift
            {
                cx.stop_propagation();
                if !event.is_held {
                    let _ = view.send.send(Message::MeetingContext(action));
                }
            }
        }))
}

pub(super) fn render(
    view: &MeetingContextPanel,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let selected = view.selection();
    let saving = matches!(view.status, Status::Saving(_));
    let editable = !saving && !matches!(view.status, Status::Reload);
    let notice = match view.status {
        Status::Editing if selected.is_none() => Some(
            tr(
                "Choose a preset for your next meeting.",
                "Выберите пресет для следующей встречи.",
            )
            .into(),
        ),
        Status::Editing => None,
        Status::FinishComposition => Some(
            tr(
                "Finish composing text before continuing.",
                "Завершите ввод текста перед продолжением.",
            )
            .into(),
        ),
        Status::TooLong => Some(format!(
            "{} {}",
            tr(
                "Maximum instruction size in UTF-8 bytes",
                "Предел размера инструкций в байтах UTF-8"
            ),
            Preset::MAX_INSTRUCTIONS_BYTES
        )),
        Status::Saving(_) => Some(tr("Saving…", "Сохраняем…").into()),
        Status::Saved => Some(
            tr(
                "Saved for the next meeting.",
                "Сохранено для следующей встречи.",
            )
            .into(),
        ),
        Status::Unavailable => Some(
            tr(
                "Could not save the meeting context. Try again.",
                "Не удалось сохранить контекст встречи. Повторите попытку.",
            )
            .into(),
        ),
        Status::Reload => Some(
            tr(
                "Hide and reopen Freely to confirm the saved preset.",
                "Скройте и снова откройте Freely, чтобы подтвердить сохранённый пресет.",
            )
            .into(),
        ),
    };
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_3()
        .child(
            div()
                .id("meeting-context-presets")
                .flex()
                .flex_none()
                .min_w_0()
                .gap_2()
                .h(px(PROFILE_ROW_HEIGHT))
                .overflow_x_scroll()
                .items_center()
                .children(Preset::ALL.into_iter().map(|preset| {
                    let id = preset_label(preset, MeetingLanguage::English);
                    let label = preset_label(preset, language);
                    if editable {
                        control(
                            id,
                            label,
                            selected == Some(preset),
                            Action::Select(preset),
                            cx,
                        )
                        .flex_none()
                    } else {
                        option(id, label, selected == Some(preset)).flex_none()
                    }
                })),
        )
        .when(selected.is_some(), |body| {
            body.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(INSTRUCTIONS_LABEL_HEIGHT))
                    .child(if editable {
                        control(
                            "focus-meeting-instructions",
                            instructions_label(language),
                            false,
                            Action::FocusInstructions,
                            cx,
                        )
                    } else {
                        option(
                            "focus-meeting-instructions",
                            instructions_label(language),
                            false,
                        )
                    }),
            )
            // The AppKit editor occupies this exact frame.
            .child(
                div()
                    .h(px(INSTRUCTIONS_HEIGHT))
                    .flex_none()
                    .rounded(px(5.0))
                    .bg(rgba(0x7a90a623)),
            )
        })
        .child(
            div()
                .min_h_0()
                .flex_1()
                .text_sm()
                .when_some(notice, |body, notice: String| body.child(notice)),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .gap_2()
                .when(editable && selected.is_some(), |actions| {
                    actions
                        .child(control(
                            "meeting-context-save",
                            tr("Save for next meeting", "Сохранить для следующей встречи"),
                            true,
                            Action::Save,
                            cx,
                        ))
                        .child(control(
                            "meeting-context-reset",
                            tr("Restore default", "Вернуть исходные инструкции"),
                            false,
                            Action::RestoreDefault,
                            cx,
                        ))
                })
                .when(!saving, |actions| {
                    actions.child(control(
                        "meeting-context-back",
                        tr("Back", "Назад"),
                        false,
                        Action::Close,
                        cx,
                    ))
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::AppPreferences;

    #[test]
    fn viewing_a_localized_default_preserves_the_shared_prompt_until_edited() {
        let mut draft = MeetingContextSettings::from_preferences(&AppPreferences::default());
        let preset = Preset::Interview;
        let localized = display_instructions(&draft, preset, MeetingLanguage::Russian).to_owned();
        assert_ne!(&localized, preset.default_instructions());
        record_edit(&mut draft, preset, localized, MeetingLanguage::Russian);
        assert_eq!(draft.instructions(preset), preset.default_instructions());
        record_edit(
            &mut draft,
            preset,
            "Используй мои примеры.\nУточняй детали.".into(),
            MeetingLanguage::Russian,
        );
        assert_eq!(
            display_instructions(&draft, preset, MeetingLanguage::English),
            "Используй мои примеры.\nУточняй детали."
        );
    }
}
