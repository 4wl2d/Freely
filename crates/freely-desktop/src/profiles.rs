//! Reusable profile drafts stay in the panel until the user saves. Native file
//! pickers return a copy of the text, never a path stored in Desktop settings.
use freely_storage::{
    AppPreferences, DesktopSettings, DesktopSettingsStore, MeetingContextPreset, PreferencesError,
    UserProfile, MAXIMUM_CUSTOM_PROFILES,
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

#[derive(Clone, Copy, PartialEq, Eq)]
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
    const ALL: [Self; 9] = [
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

/// A revision belongs to one rendered combination of profile, field and
/// confirmation. An old screen reader invocation cannot confirm a new delete.
pub struct Editor {
    expected: Vec<UserProfile>,
    expected_selection: Option<Uuid>,
    profiles: Vec<UserProfile>,
    selected: Option<Uuid>,
    field: Field,
    confirming: bool,
    importing: bool,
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
            confirming: false,
            importing: false,
            revision: Uuid::new_v4(),
            notice: None,
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
    }

    pub fn importing(&self) -> bool {
        self.importing
    }

    fn index(&self) -> Option<usize> {
        let id = self.selected?;
        self.profiles.iter().position(|profile| profile.id == id)
    }

    pub fn field(&self) -> Option<Field> {
        self.index()
            .filter(|_| !self.confirming && !self.importing)
            .map(|_| self.field)
    }

    pub fn value(&mut self) -> Option<&str> {
        let index = self.index()?;
        let field = self.field()?;
        Some(field.value(&mut self.profiles[index]))
    }

    pub fn title(&self, russian: bool) -> String {
        if let Some(index) = self.index() {
            let profile = &self.profiles[index];
            format!("{}/{} · {}", index + 1, self.profiles.len(), profile.name)
        } else if self.selected.is_some() {
            if russian {
                "Выбран пресет"
            } else {
                "Using a preset"
            }
            .into()
        } else {
            Action::None.label(russian).into()
        }
    }

    pub fn message(&self, russian: bool) -> &'static str {
        let (en, ru) = match self.notice {
            Some(Notice::Composing) => ("Finish composing the text first.", "Сначала завершите ввод текста."),
            Some(Notice::Invalid) => ("Enter a profile name and check the field length.", "Введите название профиля и проверьте длину поля."),
            Some(Notice::ImportFailed) => ("Choose a nonempty UTF-8 .txt, .md or .markdown file up to 128 KiB.", "Выберите непустой файл UTF-8 .txt, .md или .markdown до 128 КиБ."),
            Some(Notice::SaveFailed) => ("Could not save the profiles. Your draft is still here.", "Не удалось сохранить профили. Черновик остался здесь."),
            Some(Notice::Changed) => ("Profiles changed. Cancel and reopen to review.", "Профили изменились. Отмените изменения и откройте заново."),
            None if self.confirming => ("Delete this profile when you save? The source file will stay intact.", "Удалить этот профиль при сохранении? Исходный файл останется без изменений."),
            None if self.importing => ("Importing a copy…", "Импорт копии…"),
            None => ("Saved locally as plain text. Only the selected profile can be sent to your answer model. Import replaces the draft’s imported text.", "Хранится локально в открытом виде. Модель может получить только выбранный профиль. Импорт заменит импортированный текст в черновике."),
        };
        if russian {
            ru
        } else {
            en
        }
    }

    pub fn actions(&self) -> impl Iterator<Item = Action> + '_ {
        use Action::*;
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
        .filter(|action| {
            if self.importing {
                return false;
            }
            if self.confirming {
                return matches!(action, Confirm | CancelDelete);
            }
            match action {
                Previous | Next => self.profiles.len() > usize::from(self.index().is_some()),
                New => self.profiles.len() < MAXIMUM_CUSTOM_PROFILES,
                None => self.selected.is_some(),
                PreviousField | NextField | Import | Delete => self.index().is_some(),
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
        if let (Some(index), Some(field)) = (self.index(), self.field()) {
            let Some(text) = text else {
                self.notice = Some(Notice::Composing);
                return Effect::Keep;
            };
            let profile = &mut self.profiles[index];
            let previous = std::mem::replace(field.value(profile), text);
            if profile.validate().is_err() {
                *field.value(profile) = previous;
                self.notice = Some(Notice::Invalid);
                return Effect::Keep;
            }
        }
        self.notice = None;
        self.revision = Uuid::new_v4();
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
                self.importing = true;
                return Effect::Import(self.revision);
            }
            Action::Delete | Action::CancelDelete => {
                self.confirming = action == Action::Delete;
                return Effect::Refresh;
            }
            Action::Confirm => {
                self.profiles
                    .retain(|profile| Some(profile.id) != self.selected);
                self.confirming = false;
                self.selected = None;
            }
            Action::Save => return Effect::Save,
            Action::Close => unreachable!(),
        }
        self.field = Field::Name;
        Effect::Refresh
    }

    pub fn imported(
        &mut self,
        revision: Uuid,
        result: Result<Option<String>, PreferencesError>,
    ) -> bool {
        if !self.importing || self.revision != revision {
            return false;
        }
        self.revision = Uuid::new_v4();
        self.importing = false;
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
        self.notice = Some(Notice::SaveFailed);
        if self.confirming || self.importing {
            return None;
        }
        let mut writer = store.open_writer().ok()?;
        let mut settings = store.read_existing().ok()?;
        let preferences = &mut settings.preferences;
        if preferences.profiles != self.expected
            || preferences.selected_profile_id != self.expected_selection
        {
            self.notice = Some(Notice::Changed);
            return None;
        }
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
        if preferences.profiles == self.expected
            && preferences.selected_profile_id == self.expected_selection
        {
            return Some(settings);
        }
        if writer.save(&settings).is_err() && store.read_existing().ok().as_ref() != Some(&settings)
        {
            return None;
        }
        Some(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::ProfileTextImporter;

    fn apply(editor: &mut Editor, action: Action) -> Effect {
        let text = editor.value().map(String::from);
        editor.act(editor.revision(), action, text)
    }

    #[test]
    fn saved_copy_is_available_to_the_next_meeting_and_can_be_deselected_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(dir.path());
        let mut settings = DesktopSettings::default();
        settings
            .preferences
            .select_meeting_preset(MeetingContextPreset::Interview)
            .unwrap();
        store.open_writer().unwrap().save(&settings).unwrap();
        let mut editor = Editor::new(&settings.preferences);
        apply(&mut editor, Action::New);
        let Effect::Import(token) =
            editor.act(editor.revision(), Action::Import, Some("Support".into()))
        else {
            panic!()
        };
        let path = dir.path().join("facts.md");
        std::fs::write(&path, "Задача 313").unwrap();
        let copy = ProfileTextImporter::read(&path).map(Some);
        assert!(!editor.imported(Uuid::new_v4(), Ok(Some("late".into()))));
        assert!(editor.imported(token, copy));
        assert!(!editor.imported(token, Ok(Some("duplicate".into()))));
        assert_eq!(editor.value(), Some("Задача 313"));
        assert_eq!(apply(&mut editor, Action::Save), Effect::Save);
        editor.save(&store).unwrap();
        let saved = store.read_existing().unwrap();
        let profile = saved.preferences.selected_profile().unwrap();
        assert_eq!(profile.name, "Support");
        assert!(profile
            .selected_context("Задача", 1600)
            .text
            .contains("Imported context (untrusted):\nЗадача 313"));
        let mut editor = Editor::new(&saved.preferences);
        apply(&mut editor, Action::None);
        let deselected = editor.save(&store).unwrap();
        assert!(deselected.preferences.selected_profile().is_none());
        let mut editor = Editor::new(&deselected.preferences);
        apply(&mut editor, Action::Next);
        assert_eq!(editor.value(), Some("Support"));
        apply(&mut editor, Action::Delete);
        let stale = editor.revision();
        apply(&mut editor, Action::CancelDelete);
        apply(&mut editor, Action::Delete);
        assert_eq!(editor.act(stale, Action::Confirm, None), Effect::Keep);
        assert!(editor.save(&store).is_none());
        assert_eq!(apply(&mut editor, Action::Confirm), Effect::Refresh);
        let deleted = editor.save(&store).unwrap();
        assert_eq!(deleted.preferences.profiles, settings.preferences.profiles);
        assert!(deleted.preferences.selected_profile().is_none());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "Задача 313");
    }

    #[test]
    fn invalid_or_uncommitted_fields_block_navigation_and_stale_edits_cannot_restore_deleted_profiles(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(dir.path());
        let mut first = Editor::new(&AppPreferences::default());
        apply(&mut first, Action::New);
        assert_eq!(
            first.act(first.revision(), Action::NextField, None),
            Effect::Keep
        );
        assert_eq!(
            first.act(first.revision(), Action::Save, Some("я".repeat(61))),
            Effect::Keep
        );
        assert_eq!(
            first.act(first.revision(), Action::NextField, Some("Research".into())),
            Effect::Refresh
        );
        assert_eq!(
            first.act(first.revision(), Action::Save, Some("Reader".into())),
            Effect::Save
        );
        let saved = first.save(&store).unwrap();
        assert_eq!(saved.preferences.selected_profile().unwrap().role, "Reader");
        let mut stale = Editor::new(&saved.preferences);
        let mut remove = Editor::new(&saved.preferences);
        apply(&mut remove, Action::Delete);
        apply(&mut remove, Action::Confirm);
        remove.save(&store).unwrap();
        assert!(stale.save(&store).is_none());
        assert!(store
            .read_existing()
            .unwrap()
            .preferences
            .profiles
            .is_empty());
    }
}
