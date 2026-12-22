//! Keep next-meeting preset edits, profile drafts, and per-meeting notes
//! distinct. Only a matching capture acknowledgement consumes private notes.
mod controls;
mod notes;

use crate::native::meeting_context_editor::InstructionsSlot;
use crate::native::{InstructionsHost, NotesHost};
use crate::view::text;
pub(crate) use controls::{context_button, preset_label, render, render_ending, ContextSurface};
use freely_desktop::profiles::{self, Action as ProfileAction, Field as ProfileField};
use freely_mac_host::protocol::{
    MeetingContextSave, MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage,
    MeetingStartContext, MeetingStartId, PanelEvent,
};
use freely_storage::{DesktopSettingsStore, MeetingContextPreset as Preset, PreferencesError};
use gpui::{point, px, App, FocusHandle, ScrollHandle, Window};
pub(crate) use notes::render as render_notes;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    OpenProfiles,
    Profile(Uuid, ProfileAction),
    /// A row of the profile list: the revision it was drawn for and its
    /// profile.
    ChooseProfile(Uuid, Uuid),
    /// A row of the list of a profile's parts.
    OpenField(Uuid, ProfileField),
    OpenNotes,
    Close,
    Select(Preset),
    FocusNote(MeetingNoteField),
    UseNotes,
    /// Keeps the notes and starts the meeting they are for.
    StartWithNotes,
    DiscardNotes,
    FocusInstructions,
    RestoreDefault,
    Save,
    EditorTab {
        backwards: bool,
    },
}

impl Action {
    /// Whether the action must wait while Settings asks about the open
    /// editor's unsaved edits: each of these would drop them.
    pub(crate) fn waits_for_question(self) -> bool {
        matches!(
            self,
            Self::Close | Self::RestoreDefault | Self::OpenProfiles | Self::Profile(..)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeetingNoteField {
    Notes,
    PinnedFacts,
}

impl MeetingNoteField {
    /// In the order the page shows them.
    pub(crate) const ALL: [Self; 2] = [Self::Notes, Self::PinnedFacts];

    pub(crate) fn label(self, language: MeetingLanguage) -> &'static str {
        match self {
            Self::Notes => text(language, "Meeting notes", "Заметки встречи"),
            Self::PinnedFacts => text(language, "Pinned facts", "Закреплённые факты"),
        }
    }

    /// The accessibility identifier of the native field.
    pub(crate) fn identifier(self) -> &'static str {
        match self {
            Self::Notes => "freely-notes-text",
            Self::PinnedFacts => "freely-facts-text",
        }
    }

    pub(crate) fn content(self, context: &MeetingStartContext) -> &str {
        match self {
            Self::Notes => &context.notes,
            Self::PinnedFacts => &context.pinned_facts,
        }
    }

    pub(crate) fn replace(self, context: &mut MeetingStartContext, content: String) {
        match self {
            Self::Notes => context.notes = content,
            Self::PinnedFacts => context.pinned_facts = content,
        }
    }

    /// The field Tab goes to from this one.
    pub(crate) fn beside(self, backwards: bool) -> Option<Self> {
        match (self, backwards) {
            (Self::Notes, false) => Some(Self::PinnedFacts),
            (Self::PinnedFacts, true) => Some(Self::Notes),
            _ => None,
        }
    }
}

/// What the open notes page asks or waits for. The words are in its fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotesPage {
    Writing,
    /// Done was pressed with words that cannot be used as they are.
    Leaving,
    /// Text is still being composed.
    Composing,
}

enum Status {
    Editing,
    FinishComposition,
    Saving(MeetingContextSettings),
    Saved,
    Unavailable,
    Reload(Reload),
}

/// Why only a fresh read of the saved settings can settle the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reload {
    /// A save went out, and Freely could not confirm what was saved.
    Unconfirmed,
    /// The saved instructions and profiles could not be read.
    ReadFailed,
}

/// What Save did when Settings asked about leaving the editor.
pub(crate) enum LeaveSave {
    /// Saved and closed: the close or switch can go ahead.
    Done,
    /// The save to send. Leave once it succeeds.
    Sent(Box<PanelEvent>),
    /// Nothing was saved. The editor says why.
    Stay,
}

pub(crate) struct MeetingContextPanel {
    saved: Option<MeetingContextSettings>,
    profiles: Option<profiles::Editor>,
    draft: Option<MeetingContextSettings>,
    status: Status,
    notes: MeetingStartContext,
    notes_page: Option<NotesPage>,
    /// Words that were not used when the page had to close. It opens with
    /// them again.
    notes_kept: Option<MeetingStartContext>,
    notes_submitted: Option<MeetingStartId>,
    /// The native fields of the notes page with their places in its Tab
    /// order.
    pub(crate) fields: Option<[(InstructionsSlot, FocusHandle); 2]>,
    notes_scroll: ScrollHandle,
}

impl MeetingContextPanel {
    pub(super) fn new(saved: Option<MeetingContextSettings>) -> Self {
        Self {
            saved,
            profiles: None,
            draft: None,
            status: Status::Editing,
            notes: MeetingStartContext::default(),
            notes_page: None,
            notes_kept: None,
            notes_submitted: None,
            fields: None,
            notes_scroll: ScrollHandle::new(),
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
        if self.is_open() && !self.locked() {
            self.status = Status::FinishComposition;
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.draft.is_some() || self.profiles.is_some() || self.notes_open()
    }

    /// The revision of the open profile editor that its controls carry.
    pub(crate) fn profile_revision(&self) -> Option<Uuid> {
        self.profiles.as_ref().map(profiles::Editor::revision)
    }

    /// Whether the panel shows the notes page. The other editors live in
    /// the Settings window.
    pub(crate) fn notes_open(&self) -> bool {
        self.notes_page.is_some()
    }

    pub(crate) fn blocks_start(&self) -> bool {
        self.is_open() || self.locked()
    }

    /// The text and the choice of a preset wait for a save, or for a fresh
    /// read of what is saved.
    fn locked(&self) -> bool {
        matches!(self.status, Status::Saving(_) | Status::Reload(_))
    }

    pub(crate) fn requires_reload(&self) -> bool {
        matches!(self.status, Status::Reload(_))
    }

    /// Whether the last read of the saved instructions failed, as opposed
    /// to a save Freely could not confirm.
    pub(crate) fn read_failed(&self) -> bool {
        matches!(self.status, Status::Reload(Reload::ReadFailed))
    }

    /// Whether leaving the open editor would drop edits. `host` reads the
    /// text as typed. Text still being composed, an open import and a save
    /// that has not finished all count as unsaved.
    pub(crate) fn has_unsaved_changes(
        &self,
        host: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) -> bool {
        self.differs(host.meeting_instructions(), language)
    }

    /// The same for the words that stand in the field now.
    fn differs(&self, typed: Option<String>, language: MeetingLanguage) -> bool {
        if let Some(editor) = &self.profiles {
            return editor.importing() || editor.has_unsaved_changes(typed.as_deref());
        }
        let Some(draft) = &self.draft else {
            return false;
        };
        if matches!(self.status, Status::Saving(_)) {
            return true;
        }
        let mut current = draft.clone();
        if let Some(preset) = draft.selected {
            let Some(entered) = typed else {
                return true;
            };
            record_edit(&mut current, preset, entered, language);
        }
        self.saved.as_ref() != Some(&current)
    }

    /// Whether the open preset or profile editor can save right now, so
    /// the leave question can offer Save.
    pub(crate) fn can_save_before_leaving(&self) -> bool {
        if let Some(editor) = &self.profiles {
            return editor.actions().any(|action| action == ProfileAction::Save);
        }
        self.selection().is_some() && self.saved.is_some() && !self.locked()
    }

    /// Save the open editor because Save was chosen when leaving.
    pub(crate) fn save_before_leaving(
        &mut self,
        host: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) -> LeaveSave {
        if !self.can_save_before_leaving() {
            return LeaveSave::Stay;
        }
        if let Some(revision) = self.profile_revision() {
            self.profile_action(
                Action::Profile(revision, ProfileAction::Save),
                host,
                language,
            );
            return if self.is_open() {
                LeaveSave::Stay
            } else {
                LeaveSave::Done
            };
        }
        match self.action(Action::Save, host, language) {
            Some(event) => LeaveSave::Sent(Box::new(event)),
            None => LeaveSave::Stay,
        }
    }

    /// The last preset save finished and matched what was sent.
    pub(crate) fn just_saved(&self) -> bool {
        matches!(self.status, Status::Saved)
    }

    /// Starts again from what a fresh read found. No editor is open while
    /// one is needed.
    pub(super) fn recover(&mut self, saved: Option<MeetingContextSettings>) {
        self.forget_drafts();
        self.saved = saved;
        self.status = Status::Editing;
    }

    /// Goes on after a fresh read showed what is saved. A save that did not
    /// go through leaves its words in the open editor, ready to save again.
    pub(crate) fn settle(
        &mut self,
        fresh: MeetingContextSettings,
        host: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) {
        let Some(draft) = self.draft.take() else {
            return self.recover(Some(fresh));
        };
        let before = self.saved.replace(fresh.clone());
        let mut kept = fresh.clone();
        for preset in Preset::ALL {
            let written = draft.instructions(preset);
            if before
                .as_ref()
                .is_none_or(|before| before.instructions(preset) != written)
            {
                kept.replace_instructions(preset, written.into());
            }
        }
        kept.selected = draft.selected;
        kept.custom_profile_id = draft.custom_profile_id;
        self.status = if kept == fresh {
            Status::Saved
        } else {
            Status::Unavailable
        };
        self.draft = Some(kept);
        self.show_draft(host, language);
    }

    /// Closes the editor in the Settings window.
    pub(crate) fn close(&mut self, host: &dyn InstructionsHost) {
        self.forget_drafts();
        host.hide_meeting_instructions();
    }

    /// Closes whatever is open because the panel goes on without it. The
    /// notes page opens with the same words again.
    pub(crate) fn close_for_panel(&mut self, panel: &dyn NotesHost) {
        self.forget_drafts();
        if self.notes_open() {
            self.notes_kept = Some(panel.notes()).filter(|typed| differ(typed, &self.notes));
            self.close_notes(panel);
        }
    }

    fn forget_drafts(&mut self) {
        self.draft = None;
        self.profiles = None;
        if !self.locked() {
            self.status = Status::Editing;
        }
    }

    fn close_notes(&mut self, panel: &dyn NotesHost) {
        self.notes_page = None;
        panel.hide_notes();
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

    /// What the notes page does. `panel` holds its words. They count as soon
    /// as the page closes, like the choices behind the other rows of Prepare.
    pub(crate) fn notes_action(
        &mut self,
        action: Action,
        panel: &dyn NotesHost,
        language: MeetingLanguage,
    ) {
        let Some(page) = self.notes_page else {
            if matches!(action, Action::OpenNotes) && !self.blocks_start() {
                let kept = self.notes_kept.take();
                panel.show_notes(kept.as_ref().unwrap_or(&self.notes), language);
                self.notes_page = Some(NotesPage::Writing);
                self.notes_scroll.set_offset(point(px(0.), px(0.)));
            }
            return;
        };
        match action {
            // Back on the question itself keeps writing.
            Action::Close if page == NotesPage::Leaving => {
                self.notes_page = Some(NotesPage::Writing);
            }
            Action::Close if panel.composing_notes() || !panel.notes().is_valid() => {
                self.notes_page = Some(NotesPage::Leaving);
            }
            Action::DiscardNotes if page == NotesPage::Leaving => self.close_notes(panel),
            Action::UseNotes | Action::StartWithNotes if panel.composing_notes() => {
                self.notes_page = Some(NotesPage::Composing);
            }
            Action::Close | Action::UseNotes | Action::StartWithNotes => {
                let typed = panel.notes();
                if typed.is_valid() {
                    self.notes = typed;
                    self.close_notes(panel);
                }
            }
            Action::FocusNote(field) => panel.focus_note(field),
            _ => {}
        }
    }

    /// Moves on from a native field, which stands in the page's own order.
    pub(crate) fn tab_from_field(&self, backwards: bool, window: &mut Window, cx: &mut App) {
        if let Some([(_, notes), (_, facts)]) = self.fields.as_ref().filter(|_| self.notes_open()) {
            window.focus(if backwards { notes } else { facts });
        }
        crate::view::move_keyboard(backwards, window, cx);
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
        match action {
            Action::Close => self.close(panel),
            Action::Open if !self.is_open() && !matches!(self.status, Status::Saving(_)) => {
                self.draft = self.saved.clone();
                self.show_draft(panel, language);
            }
            _ if !self.is_open() || self.locked() => {}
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

    /// `host` is the Settings window, while it is open.
    pub(crate) fn saved(
        &mut self,
        result: Result<MeetingContextSettings, MeetingContextSaveFailure>,
        host: Option<&dyn InstructionsHost>,
    ) {
        let Status::Saving(proposed) = &self.status else {
            return;
        };
        self.status = match result {
            Ok(saved) if &saved == proposed => {
                self.saved = Some(saved);
                Status::Saved
            }
            Err(
                MeetingContextSaveFailure::InvalidInstructions
                | MeetingContextSaveFailure::Unavailable,
            ) => Status::Unavailable,
            Ok(_)
            | Err(
                MeetingContextSaveFailure::SelectionChanged
                | MeetingContextSaveFailure::PublicationUnknown,
            ) => Status::Reload(Reload::Unconfirmed),
        };
        if let Some(host) = host.filter(|_| self.draft.is_some() && !self.requires_reload()) {
            host.set_meeting_instructions_editable(true);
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
                    // The page itself says so and offers to read them again.
                    Err(_) => self.status = Status::Reload(Reload::ReadFailed),
                }
            }
            Action::Profile(revision, action) => {
                let editor = self.profiles.as_mut()?;
                let text = panel.meeting_instructions();
                let effect = if action == ProfileAction::New {
                    editor.add(revision, text, language == MeetingLanguage::Russian)
                } else {
                    editor.act(revision, action, text)
                };
                match effect {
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
            Action::ChooseProfile(revision, id) => {
                let editor = self.profiles.as_mut()?;
                editor.select(revision, id, panel.meeting_instructions());
            }
            Action::OpenField(revision, field) => {
                let editor = self.profiles.as_mut()?;
                let opened = editor.select_field(revision, field, panel.meeting_instructions());
                if opened == profiles::Effect::Refresh {
                    self.show_profile_field(panel, language);
                }
                // The row that names a part is also the way into its text.
                panel.focus_meeting_instructions();
                return None;
            }
            _ => return None,
        }
        self.show_profile_field(panel, language);
        if matches!(action, Action::Profile(_, ProfileAction::New)) {
            // A new profile starts with its name, ready to be typed over.
            panel.select_meeting_instructions();
        }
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

    pub(crate) fn cancel_profile_import(&mut self) -> bool {
        self.profiles
            .as_mut()
            .is_some_and(|editor| editor.imported(editor.revision(), Ok(None)))
    }

    pub(crate) fn show_profile_field(
        &mut self,
        panel: &dyn InstructionsHost,
        language: MeetingLanguage,
    ) {
        if let Some(editor) = self.profiles.as_mut() {
            if let Some(field) = editor.field() {
                panel.show_meeting_instructions(
                    editor.value().unwrap_or_default(),
                    field.label(language == MeetingLanguage::Russian),
                    field.limit(),
                    field == ProfileField::Name,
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
        // The page says so while the words are too long.
        if entered.len() > Preset::MAX_INSTRUCTIONS_BYTES {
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
                Preset::MAX_INSTRUCTIONS_BYTES,
                false,
            );
            panel.set_meeting_instructions_editable(!matches!(self.status, Status::Reload(_)));
        } else {
            panel.hide_meeting_instructions();
        }
    }
}

/// Whether leaving `typed` behind would lose words.
fn differ(typed: &MeetingStartContext, used: &MeetingStartContext) -> bool {
    MeetingNoteField::ALL
        .iter()
        .any(|field| field.content(typed).trim() != field.content(used).trim())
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

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::AppPreferences;

    #[test]
    fn the_notes_page_keeps_the_header_and_the_light_of_prepare() {
        use crate::preparation::tests::{guide_with_local_speech, select_local_provider};
        use freely_desktop::horizon::Phase;
        let mut view = guide_with_local_speech();
        select_local_provider(&mut view);
        view.preparation
            .as_mut()
            .unwrap()
            .change_page(crate::view::welcome::SetupPage::Preparation);
        assert!(view.header_has_actions() && !view.preparing_notes());
        view.meeting_context.notes_page = Some(NotesPage::Writing);
        // Actions stays in its place and says what it waits for.
        assert!(view.preparing_notes() && view.header_has_actions());
        assert!(!view.can_show_actions());
        assert!(view.landscape().phase == Phase::Ready);
        // A connection that is being changed is another matter.
        view.chatgpt_settings.open = true;
        assert!(view.landscape().phase == Phase::Calm);
        view.session_running = true;
        assert!(!view.preparing_notes());
    }

    #[test]
    fn hiding_an_open_import_keeps_the_draft_editable() {
        let mut editor = profiles::Editor::new(&AppPreferences::default());
        editor.act(editor.revision(), ProfileAction::New, None);
        let profiles::Effect::Import(token) = editor.act(
            editor.revision(),
            ProfileAction::Import,
            Some("Draft".into()),
        ) else {
            panic!("the import sheet should open");
        };
        let mut context = MeetingContextPanel::new(None);
        context.profiles = Some(editor);
        assert!(context.is_open());
        // Hide cancels the native chooser without invoking its completion.
        assert!(context.cancel_profile_import());
        assert!(!context.cancel_profile_import());
        let editor = context.profiles.as_mut().unwrap();
        assert!(editor.actions().any(|action| action == ProfileAction::Save));
        assert!(!editor.imported(token, Ok(Some("late".into()))));
        assert_eq!(editor.value(), Some("Draft"));
    }

    /// The two native fields, holding `typed`.
    #[derive(Default)]
    struct Fields {
        typed: std::cell::RefCell<MeetingStartContext>,
        composing: std::cell::Cell<bool>,
        shown: std::cell::Cell<bool>,
    }

    impl NotesHost for Fields {
        fn show_notes(&self, notes: &MeetingStartContext, _: MeetingLanguage) {
            self.typed.replace(notes.clone());
            self.shown.set(true);
        }
        fn hide_notes(&self) {
            self.shown.set(false);
        }
        fn notes(&self) -> MeetingStartContext {
            self.typed.borrow().clone()
        }
        fn composing_notes(&self) -> bool {
            self.composing.get()
        }
        fn focus_note(&self, _: MeetingNoteField) {}
    }

    #[test]
    fn notes_count_as_soon_as_their_page_closes() {
        let mut panel = MeetingContextPanel::new(None);
        let fields = Fields::default();
        let act = |panel: &mut MeetingContextPanel, action| {
            panel.notes_action(action, &fields, MeetingLanguage::English);
        };
        for (action, words) in [
            (Action::Close, "Done keeps this."),
            (Action::UseNotes, "So does going back to the review."),
            (Action::StartWithNotes, "And so does Start."),
        ] {
            act(&mut panel, Action::OpenNotes);
            assert!(panel.notes_open() && fields.shown.get());
            fields.typed.borrow_mut().notes = words.into();
            act(&mut panel, action);
            assert!(!panel.notes_open() && !fields.shown.get());
            assert_eq!(panel.start_context().notes, words);
        }

        // Words that cannot be used as they are ask first and start nothing.
        act(&mut panel, Action::OpenNotes);
        fields.typed.borrow_mut().notes = "x".repeat(200_000);
        for action in [Action::UseNotes, Action::StartWithNotes] {
            act(&mut panel, action);
            assert_eq!(panel.notes_page, Some(NotesPage::Writing));
        }
        act(&mut panel, Action::Close);
        assert_eq!(panel.notes_page, Some(NotesPage::Leaving));
        act(&mut panel, Action::DiscardNotes);
        assert!(!panel.notes_open());
        assert_eq!(panel.start_context().notes, "And so does Start.");

        act(&mut panel, Action::OpenNotes);
        fields.composing.set(true);
        act(&mut panel, Action::StartWithNotes);
        assert_eq!(panel.notes_page, Some(NotesPage::Composing));
        act(&mut panel, Action::Close);
        assert_eq!(panel.notes_page, Some(NotesPage::Leaving));
        act(&mut panel, Action::Close);
        assert_eq!(panel.notes_page, Some(NotesPage::Writing));
    }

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

    /// The instructions field as the person left it.
    struct Typed(std::cell::RefCell<Option<String>>);

    impl InstructionsHost for Typed {
        fn show_meeting_instructions(&self, instructions: &str, _: &str, _: usize, _: bool) {
            *self.0.borrow_mut() = Some(instructions.into());
        }
        fn hide_meeting_instructions(&self) {
            *self.0.borrow_mut() = None;
        }
        fn meeting_instructions(&self) -> Option<String> {
            self.0.borrow().clone()
        }
        fn set_meeting_instructions_editable(&self, _: bool) {}
        fn focus_meeting_instructions(&self) {}
        fn select_meeting_instructions(&self) {}
    }

    #[test]
    fn leaving_asks_only_about_edits_that_would_be_lost() {
        let english = MeetingLanguage::English;
        let host = Typed(Default::default());
        let mut saved = MeetingContextSettings::from_preferences(&AppPreferences::default());
        saved.selected = Some(Preset::Interview);
        saved.custom_profile_id = None;
        let mut panel = MeetingContextPanel::new(Some(saved));
        assert!(!panel.has_unsaved_changes(&host, english));
        panel.action(Action::Open, &host, english);
        assert!(panel.is_open());
        // Opening and reading is not an edit.
        assert!(!panel.has_unsaved_changes(&host, english));
        // Choosing another preset is a change to the saved settings.
        panel.action(Action::Select(Preset::WorkMeeting), &host, english);
        assert!(panel.has_unsaved_changes(&host, english));
        panel.action(Action::Select(Preset::Interview), &host, english);
        assert!(!panel.has_unsaved_changes(&host, english));
        *host.0.borrow_mut() = Some("Answer in short bullet points.".into());
        assert!(panel.has_unsaved_changes(&host, english));
        assert!(panel.can_save_before_leaving());
        // Text still being composed cannot be compared, so it counts.
        *host.0.borrow_mut() = None;
        assert!(panel.has_unsaved_changes(&host, english));
        *host.0.borrow_mut() = Some("Answer in short bullet points.".into());
        let LeaveSave::Sent(_) = panel.save_before_leaving(&host, english) else {
            panic!("a preset save goes to the host");
        };
        // The choices are drawn as they act: they wait for the save.
        assert!(panel.locked());
        panel.action(Action::Select(Preset::General), &host, english);
        assert_eq!(panel.selection(), Some(Preset::Interview));
        assert!(panel.has_unsaved_changes(&host, english));
        assert!(!panel.can_save_before_leaving());
    }
}
