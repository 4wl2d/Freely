//! Reusable profile drafts stay in the panel until the user saves. Native file
//! pickers return a copy of the text, never a path stored in Desktop settings.
use freely_storage::{
    AppPreferences, DesktopSettings, DesktopSettingsStore, MeetingContextPreset, PreferencesError,
    UserProfile, MAXIMUM_CUSTOM_PROFILES, MAXIMUM_IMPORT_BYTES,
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Previous,
    Next,
    New,
    None,
    PreviousField,
    NextField,
    Import,
    Delete,
    Confirm,
    CancelDelete,
    Save,
    Close,
}

impl Action {
    pub fn label(self, russian: bool) -> &'static str {
        let (en, ru) = match self {
            Self::Previous => ("Previous profile", "Предыдущий профиль"),
            Self::Next => ("Next profile", "Следующий профиль"),
            Self::New => ("New profile", "Новый профиль"),
            Self::None => ("No profile", "Без профиля"),
            Self::PreviousField => ("Previous field", "Предыдущее поле"),
            Self::NextField => ("Next field", "Следующее поле"),
            Self::Import => ("Import TXT or Markdown", "Импорт TXT или Markdown"),
            Self::Delete => ("Delete profile…", "Удалить профиль…"),
            Self::Confirm => ("Remove from draft", "Убрать из черновика"),
            Self::CancelDelete => ("Keep profile", "Оставить профиль"),
            Self::Save => ("Save for next meeting", "Сохранить для следующей встречи"),
            Self::Close => ("Cancel", "Отмена"),
        };
        if russian {
            ru
        } else {
            en
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Name,
    Role,
    Background,
    Stack,
    Project,
    Preferences,
    Vocabulary,
    Instructions,
    Imported,
}

impl Field {
    /// The fields in the order the editor lists them.
    pub const ALL: [Self; 9] = [
        Self::Name,
        Self::Role,
        Self::Background,
        Self::Stack,
        Self::Project,
        Self::Preferences,
        Self::Vocabulary,
        Self::Instructions,
        Self::Imported,
    ];

    pub fn label(self, russian: bool) -> &'static str {
        let (en, ru) = match self {
            Self::Name => ("Profile name", "Название профиля"),
            Self::Role => ("Role", "Роль"),
            Self::Background => ("Professional background", "Опыт работы"),
            Self::Stack => ("Technology stack", "Стек технологий"),
            Self::Project => ("Project context", "Контекст проекта"),
            Self::Preferences => ("Answer preferences", "Предпочтения для ответов"),
            Self::Vocabulary => ("Vocabulary for answers", "Термины для ответов"),
            Self::Instructions => ("Custom instructions", "Свои инструкции"),
            Self::Imported => ("Imported text", "Импортированный текст"),
        };
        if russian {
            ru
        } else {
            en
        }
    }

    /// The most a custom profile keeps in this field, in UTF-8 bytes. It
    /// matches the check in [`UserProfile::validate`].
    pub fn limit(self) -> usize {
        match self {
            Self::Name => 120,
            Self::Role => 2_048,
            Self::Preferences => 4_096,
            Self::Background | Self::Project => 16_384,
            Self::Stack | Self::Vocabulary | Self::Instructions => 8_192,
            Self::Imported => MAXIMUM_IMPORT_BYTES,
        }
    }

    /// How much room is left for `text` in this field, in UTF-8 bytes.
    /// Cyrillic letters take two bytes each, so the room shrinks faster.
    /// A negative value is the amount to remove before the profile saves.
    pub fn remaining(self, text: &str) -> isize {
        self.limit() as isize - text.len() as isize
    }

    fn value(self, profile: &mut UserProfile) -> &mut String {
        match self {
            Self::Name => &mut profile.name,
            Self::Role => &mut profile.role,
            Self::Background => &mut profile.professional_background,
            Self::Stack => &mut profile.technology_stack,
            Self::Project => &mut profile.project_context,
            Self::Preferences => &mut profile.answer_preferences,
            Self::Vocabulary => &mut profile.vocabulary,
            Self::Instructions => &mut profile.custom_instructions,
            Self::Imported => &mut profile.imported_context,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Notice {
    Composing,
    Invalid,
    ImportFailed,
    SaveFailed,
    Changed,
}

#[derive(PartialEq, Debug)]
pub enum Effect {
    Keep,
    Refresh,
    Import(Uuid),
    Save,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Editing,
    ConfirmDelete,
    Importing,
}

/// A revision belongs to one rendered combination of profile, field and
/// confirmation. An old screen reader invocation cannot confirm a new delete.
pub struct Editor {
    expected: Vec<UserProfile>,
    expected_selection: Option<Uuid>,
    profiles: Vec<UserProfile>,
    selected: Option<Uuid>,
    field: Field,
    mode: Mode,
    revision: Uuid,
    pub notice: Option<Notice>,
}

fn custom(profile: &UserProfile) -> bool {
    !MeetingContextPreset::ALL
        .into_iter()
        .any(|preset| preset.id() == profile.id)
}

impl Editor {
    pub fn new(preferences: &AppPreferences) -> Self {
        Self {
            expected: preferences.profiles.clone(),
            expected_selection: preferences.selected_profile_id,
            profiles: preferences
                .profiles
                .iter()
                .filter(|p| custom(p))
                .cloned()
                .collect(),
            selected: preferences.selected_profile_id,
            field: Field::Name,
            mode: Mode::Editing,
            revision: Uuid::new_v4(),
            notice: None,
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
    }

    pub fn importing(&self) -> bool {
        self.mode == Mode::Importing
    }

    fn index(&self) -> Option<usize> {
        let id = self.selected?;
        self.profiles.iter().position(|profile| profile.id == id)
    }

    /// The custom profiles as a list shows them: id, name and role.
    pub fn entries(&self) -> impl Iterator<Item = (Uuid, &str, &str)> {
        self.profiles
            .iter()
            .map(|profile| (profile.id, profile.name.as_str(), profile.role.as_str()))
    }

    /// The profile or preset the next meeting would use.
    pub fn selected(&self) -> Option<Uuid> {
        self.selected
    }

    /// The preset that was in use when the editor opened. It stays a choice
    /// beside the custom profiles.
    pub fn saved_preset(&self) -> Option<MeetingContextPreset> {
        MeetingContextPreset::ALL
            .into_iter()
            .find(|preset| Some(preset.id()) == self.expected_selection)
    }

    /// The name of the profile a delete is asking about.
    pub fn deleting(&self) -> Option<&str> {
        self.index()
            .filter(|_| self.mode == Mode::ConfirmDelete)
            .map(|index| self.profiles[index].name.as_str())
    }

    /// Whether `field` of the chosen profile holds anything.
    pub fn filled(&self, field: Field) -> bool {
        self.index().is_some_and(|index| {
            !field
                .value(&mut self.profiles[index].clone())
                .trim()
                .is_empty()
        })
    }

    pub fn field(&self) -> Option<Field> {
        self.index()
            .filter(|_| self.mode == Mode::Editing)
            .map(|_| self.field)
    }

    pub fn value(&mut self) -> Option<&str> {
        let index = self.index()?;
        let field = self.field()?;
        Some(field.value(&mut self.profiles[index]))
    }

    /// Whether closing now would drop work: a profile or the chosen profile
    /// differs from what was read, or `text`, the open field as typed,
    /// differs from its value. Unknown text (still composing) counts.
    pub fn has_unsaved_changes(&self, text: Option<&str>) -> bool {
        let saved = self.expected.iter().filter(|profile| custom(profile));
        if !saved.eq(self.profiles.iter()) || self.selected != self.expected_selection {
            return true;
        }
        match (self.index(), self.field()) {
            (Some(index), Some(field)) => text.is_none_or(|text| {
                let mut profile = self.profiles[index].clone();
                field.value(&mut profile).as_str() != text
            }),
            _ => false,
        }
    }

    pub fn actions(&self) -> impl Iterator<Item = Action> + '_ {
        use Action::*;
        let editing_profile = self.index().is_some();
        [
            Previous,
            Next,
            New,
            None,
            PreviousField,
            NextField,
            Import,
            Delete,
            Confirm,
            CancelDelete,
            Save,
            Close,
        ]
        .into_iter()
        .filter(move |action| {
            if self.importing() {
                return false;
            }
            if self.mode == Mode::ConfirmDelete {
                return matches!(action, Confirm | CancelDelete);
            }
            match action {
                Previous | Next => self.profiles.len() > usize::from(editing_profile),
                New => self.profiles.len() < MAXIMUM_CUSTOM_PROFILES,
                None => self.selected.is_some(),
                PreviousField | NextField | Import | Delete => editing_profile,
                Confirm | CancelDelete => false,
                Save | Close => true,
            }
        })
    }

    pub fn act(&mut self, revision: Uuid, action: Action, text: Option<String>) -> Effect {
        if self.revision != revision || !self.actions().any(|available| available == action) {
            return Effect::Keep;
        }
        if action == Action::Close {
            return Effect::Close;
        }
        if !self.keep_text(text) {
            return Effect::Keep;
        }
        match action {
            Action::New => {
                let profile = UserProfile::default();
                self.selected = Some(profile.id);
                self.profiles.push(profile);
            }
            Action::Previous | Action::Next => {
                let count = self.profiles.len();
                let index = if action == Action::Previous {
                    (self.index().unwrap_or(0) + count - 1) % count
                } else {
                    (self.index().unwrap_or(count - 1) + 1) % count
                };
                self.selected = Some(self.profiles[index].id);
            }
            Action::None => self.selected = None,
            Action::PreviousField | Action::NextField => {
                let index = Field::ALL
                    .iter()
                    .position(|field| field == &self.field)
                    .unwrap();
                let count = Field::ALL.len();
                let offset = if action == Action::PreviousField {
                    count - 1
                } else {
                    1
                };
                self.field = Field::ALL[(index + offset) % count];
                return Effect::Refresh;
            }
            Action::Import => {
                self.mode = Mode::Importing;
                return Effect::Import(self.revision);
            }
            Action::Delete | Action::CancelDelete => {
                self.mode = if action == Action::Delete {
                    Mode::ConfirmDelete
                } else {
                    Mode::Editing
                };
                return Effect::Refresh;
            }
            Action::Confirm => {
                self.profiles
                    .retain(|profile| Some(profile.id) != self.selected);
                self.mode = Mode::Editing;
                self.selected = None;
            }
            Action::Save => return Effect::Save,
            Action::Close => unreachable!(),
        }
        self.field = Field::Name;
        Effect::Refresh
    }

    /// [`Action::New`], with a name in the language of the interface. It is
    /// there to be typed over.
    pub fn add(&mut self, revision: Uuid, text: Option<String>, russian: bool) -> Effect {
        let effect = self.act(revision, Action::New, text);
        if effect == Effect::Refresh {
            if let Some(profile) = self.profiles.last_mut() {
                profile.name = Action::New.label(russian).into();
            }
        }
        effect
    }

    /// Checks the text of the open field and keeps it in the draft. What was
    /// drawn before then no longer acts.
    fn keep_text(&mut self, text: Option<String>) -> bool {
        if let (Some(index), Some(field)) = (self.index(), self.field()) {
            let Some(text) = text else {
                self.notice = Some(Notice::Composing);
                return false;
            };
            let profile = &mut self.profiles[index];
            let previous = std::mem::replace(field.value(profile), text);
            if profile.validate().is_err() {
                *field.value(profile) = previous;
                self.notice = Some(Notice::Invalid);
                return false;
            }
        }
        self.notice = None;
        self.revision = Uuid::new_v4();
        true
    }

    /// Choose a profile from the list, or the preset that was in use. The
    /// open field is checked and kept first.
    pub fn select(&mut self, revision: Uuid, id: Uuid, text: Option<String>) -> Effect {
        let listed = self.profiles.iter().any(|profile| profile.id == id)
            || self.saved_preset().is_some_and(|preset| preset.id() == id);
        if self.revision != revision
            || self.mode != Mode::Editing
            || self.selected == Some(id)
            || !listed
            || !self.keep_text(text)
        {
            return Effect::Keep;
        }
        self.selected = Some(id);
        self.field = Field::Name;
        Effect::Refresh
    }

    /// Open `field` directly, as a field list row does. The current text is
    /// checked and kept exactly as Next field would keep it.
    pub fn select_field(&mut self, revision: Uuid, field: Field, text: Option<String>) -> Effect {
        if self.field() == Some(field) && self.revision == revision {
            return Effect::Keep;
        }
        match self.act(revision, Action::NextField, text) {
            Effect::Refresh => {
                self.field = field;
                Effect::Refresh
            }
            other => other,
        }
    }

    pub fn imported(
        &mut self,
        revision: Uuid,
        result: Result<Option<String>, PreferencesError>,
    ) -> bool {
        if !self.importing() || self.revision != revision {
            return false;
        }
        self.revision = Uuid::new_v4();
        self.mode = Mode::Editing;
        match result {
            Ok(Some(text)) => {
                let index = self
                    .index()
                    .expect("import requires a selected custom profile");
                self.profiles[index].imported_context = text;
                self.field = Field::Imported;
            }
            Ok(None) => {}
            Err(_) => self.notice = Some(Notice::ImportFailed),
        }
        true
    }

    pub fn save(&mut self, store: &DesktopSettingsStore) -> Option<DesktopSettings> {
        if self.mode != Mode::Editing {
            return None;
        }
        match self.commit(store) {
            Ok(settings) => {
                self.expected.clone_from(&settings.preferences.profiles);
                self.expected_selection = settings.preferences.selected_profile_id;
                self.notice = None;
                Some(settings)
            }
            Err(notice) => {
                self.notice = Some(notice);
                None
            }
        }
    }

    fn commit(&self, store: &DesktopSettingsStore) -> Result<DesktopSettings, Notice> {
        let mut writer = store.open_writer().map_err(|_| Notice::SaveFailed)?;
        let mut settings = store.read_existing().map_err(|_| Notice::SaveFailed)?;
        let preferences = &mut settings.preferences;
        if preferences.profiles != self.expected
            || preferences.selected_profile_id != self.expected_selection
        {
            return Err(Notice::Changed);
        }
        self.merge_into(preferences);
        let unchanged = preferences.profiles == self.expected
            && preferences.selected_profile_id == self.expected_selection;
        // A failed directory sync can follow a successful rename. Reconcile
        // while still holding the writer so the retry cannot overwrite a peer.
        if !unchanged
            && writer.save(&settings).is_err()
            && store.read_existing().ok().as_ref() != Some(&settings)
        {
            return Err(Notice::SaveFailed);
        }
        Ok(settings)
    }

    fn merge_into(&self, preferences: &mut AppPreferences) {
        // Preserve the relative order of existing presets and custom profiles.
        preferences.profiles.retain_mut(|profile| {
            if !custom(profile) {
                return true;
            }
            let Some(updated) = self.profiles.iter().find(|draft| draft.id == profile.id) else {
                return false;
            };
            profile.clone_from(updated);
            true
        });
        preferences.profiles.extend(
            self.profiles
                .iter()
                .filter(|draft| !self.expected.iter().any(|saved| draft.id == saved.id))
                .cloned(),
        );
        preferences.selected_profile_id = self.selected;
    }
}

#[cfg(test)]
mod tests;
