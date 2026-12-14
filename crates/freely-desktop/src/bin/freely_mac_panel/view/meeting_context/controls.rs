use super::{
    instructions_label, Action, MeetingContextPanel, MeetingNoteField, NotesDraft, NotesError,
    Status,
};
use crate::appearance::PROFILE_ROW_HEIGHT;
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::native::meeting_context_editor::{
    InstructionsSlot, INSTRUCTIONS_HEIGHT, INSTRUCTIONS_LABEL_HEIGHT,
};
use crate::view::{option, text, PanelView};
use crate::Message;
use freely_desktop::profiles::{self, Action as ProfileAction};
use freely_mac_host::protocol::{MeetingLanguage, MeetingStartContext};
use freely_storage::MeetingContextPreset as Preset;
use gpui::{div, prelude::*, px, rgba, Context, Div, Stateful, WindowId};

pub(crate) fn preset_label(preset: Preset, language: MeetingLanguage) -> &'static str {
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
    context_control(id, label, selected, action, None, cx)
}

#[derive(Clone, Copy)]
pub(crate) struct ContextSurface<'a> {
    pub(crate) id: WindowId,
    pub(crate) slot: &'a InstructionsSlot,
    pub(crate) accessibility: Option<&'a AccessibilityFrame>,
}

pub(crate) fn context_control(
    id: &'static str,
    label: &'static str,
    selected: bool,
    action: Action,
    surface: Option<ContextSurface<'_>>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let window_id = surface.map(|surface| surface.id);
    let message = move || {
        window_id.map_or(Message::MeetingContext(action), |id| {
            Message::SettingsMeetingContext(id, action)
        })
    };
    option(id, label, selected)
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(message());
        }))
        .relative()
        .when_some(surface, |button, surface| {
            button.when_some(surface.accessibility, |button, frame| {
                button.children(frame.context_marker(label, surface.id, action))
            })
        })
}

pub(crate) fn render(
    view: &MeetingContextPanel,
    language: MeetingLanguage,
    surface: Option<ContextSurface<'_>>,
    cx: &Context<PanelView>,
) -> Div {
    if let Some(draft) = &view.notes_draft {
        return render_notes(draft, language, cx);
    }
    if let (Some(editor), Some(surface)) = (&view.profiles, surface) {
        return render_profiles(editor, language, surface, cx);
    }
    let tr = |english, russian| text(language, english, russian);
    let selected = view.selection();
    let control = |id, label, selected, action, cx: &Context<PanelView>| {
        context_control(id, label, selected, action, surface, cx)
    };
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
        .gap(px(PANEL_GAP))
        .child(
            div()
                .id("meeting-context-presets")
                .flex()
                .flex_none()
                .min_w_0()
                .gap_2()
                .h(scaled_length(PROFILE_ROW_HEIGHT))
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
                    .h(scaled_length(INSTRUCTIONS_LABEL_HEIGHT))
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
                    .bg(rgba(0x7a90a623))
                    .relative()
                    .when_some(surface, |slot, surface| slot.child(surface.slot.marker())),
            )
        })
        .child(
            div()
                .min_h_0()
                .flex_1()
                .text_sm()
                .when_some(notice, |body, notice: String| {
                    body.relative()
                        .when_some(
                            surface.and_then(|surface| surface.accessibility),
                            |row, frame| {
                                row.child(frame.marker(
                                    Target::ContextStatus,
                                    notice.clone(),
                                    Some(notice.clone()),
                                ))
                            },
                        )
                        .child(notice)
                }),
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

fn render_profiles(
    editor: &profiles::Editor,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Div {
    let russian = language == MeetingLanguage::Russian;
    let title = editor.title(russian);
    let message = editor.message(russian);
    let field = editor.field().map(|field| field.label(russian));
    div()
        .flex()
        .flex_col()
        .gap_2()
        .flex_none()
        .child(div().truncate().child(title.clone()))
        .child(div().text_sm().relative().child(message).when_some(
            surface.accessibility,
            |line, frame| {
                let notice = format!("{title}. {message}");
                line.child(frame.marker(Target::ContextStatus, notice.clone(), Some(notice)))
            },
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(editor.actions().map(|action| {
                    context_control(
                        action.label(false),
                        action.label(russian),
                        action == ProfileAction::Save,
                        Action::Profile(editor.revision(), action),
                        Some(surface),
                        cx,
                    )
                })),
        )
        .when_some(field, |body, label| {
            body.child(div().flex().child(context_control(
                "profile-field",
                label,
                false,
                Action::FocusInstructions,
                Some(surface),
                cx,
            )))
            .child(
                div()
                    .h(px(INSTRUCTIONS_HEIGHT))
                    .flex_none()
                    .rounded(px(5.0))
                    .bg(rgba(0x7a90a623))
                    .relative()
                    .child(surface.slot.marker()),
            )
        })
}

fn render_notes(draft: &NotesDraft, language: MeetingLanguage, cx: &Context<PanelView>) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let notice = match draft.error {
        Some(NotesError::FinishComposition) => tr(
            "Finish composing text before continuing.",
            "Завершите ввод текста перед продолжением.",
        ).into(),
        Some(NotesError::TooLong) => format!(
            "{} {}",
            tr("Maximum UTF-8 bytes per field", "Предел на поле в байтах UTF-8"),
            MeetingStartContext::MAX_FIELD_BYTES,
        ),
        None => tr(
            "Optional. Freely includes these when asking the selected answer model during this meeting.",
            "Заполнять необязательно. Freely передаст эти данные выбранной модели при запросе ответа во время встречи.",
        ).into(),
    };
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(PANEL_GAP))
        .child(
            div()
                .flex()
                .flex_none()
                .gap_2()
                .h(scaled_length(PROFILE_ROW_HEIGHT))
                .items_center()
                .children(
                    [MeetingNoteField::Notes, MeetingNoteField::PinnedFacts].map(|field| {
                        control(
                            field.label(MeetingLanguage::English),
                            field.label(language),
                            field == draft.field,
                            Action::SelectNote(field),
                            cx,
                        )
                    }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(scaled_length(INSTRUCTIONS_LABEL_HEIGHT))
                .child(control(
                    "focus-meeting-notes",
                    tr("Edit text", "Редактировать текст"),
                    false,
                    Action::FocusInstructions,
                    cx,
                )),
        )
        // The existing AppKit text view is aligned with this frame.
        .child(
            div()
                .h(px(INSTRUCTIONS_HEIGHT))
                .flex_none()
                .rounded(px(5.0))
                .bg(rgba(0x7a90a623)),
        )
        .child(div().min_h_0().flex_1().text_sm().child(notice))
        .child(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .gap_2()
                .child(control(
                    "meeting-notes-use",
                    tr("Use for this meeting", "Применить для этой встречи"),
                    true,
                    Action::UseNotes,
                    cx,
                ))
                .child(control(
                    "meeting-notes-back",
                    tr("Back", "Назад"),
                    false,
                    Action::Close,
                    cx,
                )),
        )
}
