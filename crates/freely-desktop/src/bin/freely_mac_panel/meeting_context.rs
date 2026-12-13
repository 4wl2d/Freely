use super::PanelView;
use crate::appearance::{scaled_length, PANEL_GAP};
use crate::local_answers::PROFILE_ROW_HEIGHT;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::native::meeting_context_editor::{
    InstructionsSlot, INSTRUCTIONS_HEIGHT, INSTRUCTIONS_LABEL_HEIGHT,
};
use crate::native::InstructionsHost;
use crate::preparation::{option, text};
use crate::Message;
use freely_desktop::profiles::{self, Action as ProfileAction};
use freely_mac_host::protocol::{
    MeetingContextSave, MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage,
    MeetingStartContext, MeetingStartId, PanelEvent,
};
use freely_storage::{DesktopSettingsStore, MeetingContextPreset as Preset, PreferencesError};
use gpui::{div, prelude::*, px, rgba, Context, Div, Stateful, WindowId};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    OpenProfiles,
    Profile(Uuid, ProfileAction),
    OpenNotes,
    Close,
    Select(Preset),
    SelectNote(MeetingNoteField),
    UseNotes,
    FocusInstructions,
    RestoreDefault,
    Save,
    EditorTab { backwards: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MeetingNoteField {
    Notes,
    PinnedFacts,
}

impl MeetingNoteField {
    fn label(self, language: MeetingLanguage) -> &'static str {
        match self {
            Self::Notes => text(language, "Meeting notes", "Заметки встречи"),
            Self::PinnedFacts => text(language, "Pinned facts", "Закреплённые факты"),
        }
    }

    fn content(self, context: &MeetingStartContext) -> &str {
        match self {
            Self::Notes => &context.notes,
            Self::PinnedFacts => &context.pinned_facts,
        }
    }

    fn replace(self, context: &mut MeetingStartContext, content: String) {
        match self {
            Self::Notes => context.notes = content,
            Self::PinnedFacts => context.pinned_facts = content,
        }
    }
}

enum NotesError {
    FinishComposition,
    TooLong,
}

struct NotesDraft {
    field: MeetingNoteField,
    context: MeetingStartContext,
    error: Option<NotesError>,
}

impl NotesDraft {
    fn capture(&mut self, panel: &dyn InstructionsHost) -> bool {
        let Some(entered) = panel.meeting_instructions() else {
            self.error = Some(NotesError::FinishComposition);
            return false;
        };
        if entered.len() > MeetingStartContext::MAX_FIELD_BYTES {
            self.error = Some(NotesError::TooLong);
            return false;
        }
        self.field.replace(&mut self.context, entered);
        self.error = None;
        true
    }

    fn show(&self, panel: &dyn InstructionsHost, language: MeetingLanguage) {
        panel.show_meeting_instructions(
            self.field.content(&self.context),
            self.field.label(language),
        );
    }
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
    profiles: Option<profiles::Editor>,
    draft: Option<MeetingContextSettings>,
    status: Status,
    notes: MeetingStartContext,
    notes_draft: Option<NotesDraft>,
    notes_submitted: Option<MeetingStartId>,
}

impl MeetingContextPanel {
    pub(super) fn new(saved: Option<MeetingContextSettings>) -> Self {
        Self {
            saved,
            profiles: None,
            draft: None,
            status: Status::Editing,
            notes: MeetingStartContext::default(),
            notes_draft: None,
            notes_submitted: None,
        }
    }

    pub(crate) fn available(&self) -> bool {
        self.saved.is_some()
    }

    pub(super) fn saved_preset(&self) -> Option<Preset> {
        self.saved.as_ref().and_then(|settings| settings.selected)
    }

    pub(super) fn custom_profile_selected(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|settings| settings.custom_profile_id.is_some())
    }

    pub(crate) fn finish_composition_before_editing(&mut self) {
        if let Some(editor) = &mut self.profiles {
            editor.notice = Some(profiles::Notice::Composing);
            return;
        }
        if self.is_open() && !matches!(self.status, Status::Saving(_) | Status::Reload) {
            self.status = Status::FinishComposition;
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.draft.is_some() || self.notes_draft.is_some() || self.profiles.is_some()
    }

    pub(crate) fn blocks_start(&self) -> bool {
        self.is_open() || matches!(self.status, Status::Saving(_) | Status::Reload)
    }

    pub(crate) fn requires_reload(&self) -> bool {
        matches!(self.status, Status::Reload)
    }

    pub(crate) fn close(&mut self, panel: &dyn InstructionsHost) {
        self.draft = None;
        self.profiles = None;
        self.notes_draft = None;
        panel.hide_meeting_instructions();
        if !matches!(self.status, Status::Saving(_) | Status::Reload) {
            self.status = Status::Editing;
        }
    }

    pub(crate) fn start_context(&self) -> &MeetingStartContext {
        &self.notes
    }

    pub(crate) fn has_start_context(&self) -> bool {
        !self.notes.notes.trim().is_empty() || !self.notes.pinned_facts.trim().is_empty()
    }

    pub(crate) fn notes_submitted(&mut self, request_id: MeetingStartId) {
        self.notes_submitted = Some(request_id);
    }

    pub(crate) fn capture_ready(&mut self, request_id: MeetingStartId) {
        if self.notes_submitted == Some(request_id) {
            self.notes_submitted = None;
            self.notes = MeetingStartContext::default();
        }
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        panel: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) -> Option<PanelEvent> {
        if self.profiles.is_some() {
            if matches!(action, Action::FocusInstructions) {
                panel.focus_meeting_instructions();
            }
            return None;
        }
        if let Some(draft) = &mut self.notes_draft {
            match action {
                Action::Close => self.close(panel),
                Action::FocusInstructions => panel.focus_meeting_instructions(),
                Action::SelectNote(field) if field != draft.field && draft.capture(panel) => {
                    draft.field = field;
                    draft.show(panel, language);
                }
                Action::UseNotes if draft.capture(panel) => {
                    self.notes = std::mem::take(&mut draft.context);
                    self.close(panel);
                }
                _ => {}
            }
            return None;
        }
        match action {
            Action::Close => self.close(panel),
            Action::OpenNotes if !self.blocks_start() => {
                let draft = NotesDraft {
                    field: MeetingNoteField::Notes,
                    context: self.notes.clone(),
                    error: None,
                };
                draft.show(panel, language);
                self.notes_draft = Some(draft);
            }
            Action::Open if !self.is_open() && !matches!(self.status, Status::Saving(_)) => {
                self.draft = self.saved.clone();
                self.show_draft(panel, language);
            }
            _ if !self.is_open() || matches!(self.status, Status::Saving(_) | Status::Reload) => {}
            Action::Select(preset) if self.selection() != Some(preset) => {
                if self.capture_draft(panel, language) {
                    if let Some(draft) = &mut self.draft {
                        draft.selected = Some(preset);
                        draft.custom_profile_id = None;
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
        panel: &dyn InstructionsHost,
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

    pub(crate) fn profile_action(
        &mut self,
        action: Action,
        panel: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) -> Option<Uuid> {
        let store =
            || freely_mac_host::local::application_directory().map(DesktopSettingsStore::new);
        match action {
            Action::OpenProfiles if self.available() && !self.blocks_start() => {
                match store().and_then(|store| store.read_existing()) {
                    Ok(settings) => {
                        self.saved = Some(MeetingContextSettings::from_preferences(
                            &settings.preferences,
                        ));
                        self.profiles = Some(profiles::Editor::new(&settings.preferences));
                        self.status = Status::Editing;
                    }
                    Err(_) => {
                        self.status = Status::Reload;
                        self.draft = self.saved.clone();
                    }
                }
            }
            Action::Profile(revision, action) => {
                let editor = self.profiles.as_mut()?;
                match editor.act(revision, action, panel.meeting_instructions()) {
                    profiles::Effect::Keep => return None,
                    profiles::Effect::Refresh => {}
                    profiles::Effect::Import(id) => {
                        panel.hide_meeting_instructions();
                        return Some(id);
                    }
                    profiles::Effect::Close => self.close(panel),
                    profiles::Effect::Save => {
                        if let Some(saved) = store().ok().and_then(|store| editor.save(&store)) {
                            self.saved =
                                Some(MeetingContextSettings::from_preferences(&saved.preferences));
                            self.close(panel);
                        } else if editor.notice.is_none() {
                            editor.notice = Some(profiles::Notice::SaveFailed);
                        }
                    }
                }
            }
            _ => return None,
        }
        self.show_profile_field(panel, language);
        None
    }

    pub(crate) fn profile_imported(
        &mut self,
        id: Uuid,
        result: Result<Option<String>, PreferencesError>,
        panel: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) {
        if self
            .profiles
            .as_mut()
            .is_some_and(|editor| editor.imported(id, result))
        {
            self.show_profile_field(panel, language);
        }
    }

    fn show_profile_field(&mut self, panel: &dyn InstructionsHost, language: MeetingLanguage) {
        if let Some(editor) = self.profiles.as_mut() {
            if let Some(field) = editor.field() {
                panel.show_meeting_instructions(
                    editor.value().unwrap_or_default(),
                    field.label(language == MeetingLanguage::Russian),
                );
                return;
            }
        }
        panel.hide_meeting_instructions();
    }

    fn capture_draft(&mut self, panel: &dyn InstructionsHost, language: MeetingLanguage) -> bool {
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

    fn show_draft(&self, panel: &dyn InstructionsHost, language: MeetingLanguage) {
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

pub(super) fn preset_label(preset: Preset, language: MeetingLanguage) -> &'static str {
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
pub(super) struct ContextSurface<'a> {
    pub(super) id: WindowId,
    pub(super) slot: &'a InstructionsSlot,
    pub(super) accessibility: Option<&'a AccessibilityFrame>,
}

pub(super) fn context_control(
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

pub(super) fn render(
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

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::AppPreferences;

    #[test]
    fn only_the_matching_capture_acknowledgement_consumes_the_meeting_notes() {
        let mut panel = MeetingContextPanel::new(None);
        panel.notes.notes = "Preserve after a failed launch.".into();
        panel.notes.pinned_facts = "First fact.".into();
        panel.notes_submitted([1; 16]);
        panel.capture_ready([2; 16]);
        assert_eq!(
            panel.start_context().notes,
            "Preserve after a failed launch."
        );
        assert_eq!(panel.start_context().pinned_facts, "First fact.");

        panel.notes.notes = "Updated notes for the retry.".into();
        panel.notes_submitted([3; 16]);
        panel.capture_ready([1; 16]);
        assert_eq!(panel.start_context().notes, "Updated notes for the retry.");
        panel.capture_ready([3; 16]);
        assert_eq!(panel.start_context(), &MeetingStartContext::default());
    }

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
