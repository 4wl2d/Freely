//! The standing instructions for the AI, and the profiles that can stand in
//! for them: rows to choose from, the text under its own name, and one place
//! that says whether it is saved.
mod view;

use super::accessibility::ContextEdit;
use super::settings_window::Section;
use super::text_field::TextField;
use super::view::Style;
use super::{Desktop, SetupWindow};
use freely_desktop::profiles::{Action, Editor, Effect, Field, Notice as ProfileNotice};
use freely_storage::{
    AppPreferences, InterfaceLanguage, MeetingContextPreset, PreferencesError, ProfileTextImporter,
};
use gpui::{AppContext, Context, Entity, PathPromptOptions, Window};
use uuid::Uuid;
pub(super) use view::{in_use, render, render_settings, title};

/// A control of the editor that a click, a key or UI Automation can press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Back,
    Preset(MeetingContextPreset),
    Reset,
    Save,
    Discard,
    KeepEditing,
    /// A control of the profiles, with the revision it was drawn for.
    Profile(Uuid, Action),
    ChooseProfile(Uuid, Uuid),
    OpenField(Uuid, Field),
}

struct PresetEditor {
    preset: MeetingContextPreset,
    saved_instructions: String,
    field: Entity<TextField>,
}

/// Why the last save did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    SaveFailed,
    /// The saved settings are not the ones the editor opened with.
    Changed,
}

/// What the one place about saving says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Saved,
    Unsaved,
    Composing,
    TooLong,
    Failed,
    Outdated,
}

impl Status {
    fn of(notice: Option<Notice>, composing: bool, too_long: bool, unsaved: bool) -> Self {
        match notice {
            _ if composing => Self::Composing,
            _ if too_long => Self::TooLong,
            Some(Notice::Changed) => Self::Outdated,
            // Whoever takes the changes back has nothing left to save.
            _ if !unsaved => Self::Saved,
            Some(Notice::SaveFailed) => Self::Failed,
            None => Self::Unsaved,
        }
    }
}

pub(super) struct ContextSettings {
    initial_selection: Option<Uuid>,
    profile: Option<Editor>,
    profile_field: Option<Entity<TextField>>,
    presets: [PresetEditor; MeetingContextPreset::ALL.len()],
    /// The preset whose text is on the page. A custom profile in use fills
    /// none of them.
    selection: Option<MeetingContextPreset>,
    /// The preset selected when the editor opened, to detect a changed choice.
    initial_preset: Option<MeetingContextPreset>,
    notice: Option<Notice>,
    /// Leaving with unsaved edits waits for an explicit Don't save.
    confirm_discard: bool,
    /// The question came from closing Settings, so Save or Don't save also
    /// closes Settings.
    close_settings_after: bool,
}

/// The id and the name of a preset.
pub(super) fn preset_name(
    preset: MeetingContextPreset,
    style: Style,
) -> (&'static str, &'static str) {
    match preset {
        MeetingContextPreset::General => ("context-general", style.t("General", "Общий")),
        MeetingContextPreset::WorkMeeting => (
            "context-work-meeting",
            style.t("Work meeting", "Рабочая встреча"),
        ),
        MeetingContextPreset::Interview => {
            ("context-interview", style.t("Interview", "Собеседование"))
        }
        MeetingContextPreset::LanguageLearning => (
            "context-language-learning",
            style.t("Language learning", "Изучение языка"),
        ),
    }
}

/// The preset the next meeting uses. With nothing selected nothing is sent,
/// which is what General does until it has a text of its own.
fn chosen_preset(preferences: &AppPreferences) -> Option<MeetingContextPreset> {
    let general = MeetingContextPreset::General;
    preferences.selected_meeting_preset().or_else(|| {
        (preferences.selected_profile_id.is_none()
            && preferences
                .meeting_preset(general)
                .custom_instructions
                .is_empty())
        .then_some(general)
    })
}

impl ContextSettings {
    fn new(preferences: &AppPreferences, cx: &mut Context<SetupWindow>) -> Self {
        let selection = chosen_preset(preferences);
        Self {
            initial_selection: preferences.selected_profile_id,
            profile: None,
            profile_field: None,
            presets: MeetingContextPreset::ALL.map(|preset| {
                let saved_instructions = preferences.meeting_preset(preset).custom_instructions;
                let field =
                    cx.new(|cx| TextField::instructions(saved_instructions.clone(), cx).filling());
                PresetEditor {
                    preset,
                    saved_instructions,
                    field,
                }
            }),
            selection,
            initial_preset: selection,
            notice: None,
            confirm_discard: false,
            close_settings_after: false,
        }
    }

    pub(super) fn importing(&self) -> bool {
        self.profile.as_ref().is_some_and(Editor::importing)
    }

    pub(super) fn profile_revision(&self) -> Option<Uuid> {
        self.profile.as_ref().map(Editor::revision)
    }

    /// Whether the save-or-discard question is showing.
    pub(super) fn confirming_discard(&self) -> bool {
        self.confirm_discard
    }

    pub(super) fn confirming_delete(&self) -> bool {
        self.profile
            .as_ref()
            .is_some_and(|editor| editor.deleting().is_some())
    }

    fn refresh_profile_field(&mut self, cx: &mut Context<SetupWindow>) {
        let field = self.profile.as_ref().and_then(Editor::field);
        self.profile_field =
            self.profile
                .as_mut()
                .and_then(Editor::value)
                .map(|value| match field {
                    Some(Field::Name) => cx.new(|cx| TextField::profile_name(value, cx)),
                    _ => cx.new(|cx| TextField::profile(value, cx).filling()),
                });
    }

    /// Whether leaving now would lose a different choice or text.
    fn has_unsaved_changes(&self, cx: &gpui::App) -> bool {
        if let Some(editor) = &self.profile {
            let text = self.profile_field.as_ref().map(|field| field.read(cx));
            return editor.has_unsaved_changes(text.and_then(TextField::committed_value));
        }
        self.selection != self.initial_preset || self.changed_presets(cx).next().is_some()
    }

    /// The presets whose text differs from the saved one.
    fn changed_presets<'a>(
        &'a self,
        cx: &'a gpui::App,
    ) -> impl Iterator<Item = MeetingContextPreset> + 'a {
        self.presets
            .iter()
            .filter(|editor| editor.field.read(cx).value() != editor.saved_instructions)
            .map(|editor| editor.preset)
    }

    /// The text of the chosen preset.
    fn field(&self) -> Option<&PresetEditor> {
        self.presets
            .iter()
            .find(|editor| Some(editor.preset) == self.selection)
    }

    fn composing(&self, cx: &gpui::App) -> bool {
        self.field()
            .is_some_and(|editor| editor.field.read(cx).composing())
    }

    fn status(&self, cx: &gpui::App) -> Status {
        let unsaved = self.has_unsaved_changes(cx);
        if let Some(editor) = &self.profile {
            let notice = match editor.notice {
                Some(ProfileNotice::SaveFailed) => Some(Notice::SaveFailed),
                Some(ProfileNotice::Changed) => Some(Notice::Changed),
                _ => None,
            };
            let field = self.profile_field.as_ref().map(|field| field.read(cx));
            let composing = field.is_some_and(TextField::composing);
            let too_long = field
                .zip(editor.field())
                .is_some_and(|(text, field)| field.remaining(text.value()) < 0);
            return Status::of(notice, composing, too_long, unsaved);
        }
        let field = self.field().map(|editor| editor.field.read(cx));
        Status::of(
            self.notice,
            field.is_some_and(TextField::composing),
            field.is_some_and(|field| {
                field.value().len() > MeetingContextPreset::MAX_INSTRUCTIONS_BYTES
            }),
            unsaved,
        )
    }
}

impl SetupWindow {
    fn profiles_visible(&self, window: &Window) -> bool {
        self.settings_accepts_control(window)
            && self
                .settings_for_window(window)
                .is_some_and(|settings| settings.section == Section::Context)
            && self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.is_idle())
            && !self.native_dialog_open()
    }

    pub(super) fn open_profiles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.profiles_visible(window) || !self.settings_chrome_visible() {
            return;
        }
        self.open_context_settings(cx);
        if let (Some(settings), Some(desktop)) = (&mut self.context_settings, &self.desktop) {
            settings.profile = Some(Editor::new(&desktop.settings.preferences));
            settings.refresh_profile_field(cx);
        }
    }

    pub(super) fn profile_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == Action::Close {
            return self.leave_context_settings(cx);
        }
        let russian = self.desktop.as_ref().is_some_and(|desktop| {
            desktop.settings.interface_language == InterfaceLanguage::Russian
        });
        self.change_profiles(window, cx, |editor, text| match action {
            Action::New => editor.add(editor.revision(), text, russian),
            _ => editor.act(editor.revision(), action, text),
        });
        if action == Action::New {
            self.write_profile(true, cx);
        }
    }

    /// Runs one step of the profiles with the text that is open.
    fn change_profiles(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        step: impl FnOnce(&mut Editor, Option<String>) -> Effect,
    ) {
        if !self.profiles_visible(window) {
            return;
        }
        let Some(settings) = self.context_settings.as_mut() else {
            return;
        };
        let Some(editor) = settings.profile.as_mut() else {
            return;
        };
        let text = settings
            .profile_field
            .as_ref()
            .and_then(|field| field.read(cx).committed_value())
            .map(str::to_owned);
        match step(editor, text) {
            Effect::Keep => {
                // The field that stops the step gets the keyboard.
                if matches!(editor.notice, Some(ProfileNotice::Invalid)) {
                    settings.confirm_discard = false;
                    self.write_profile(false, cx);
                }
            }
            Effect::Refresh => settings.refresh_profile_field(cx),
            Effect::Close => self.close_context_settings(cx),
            Effect::Save => {
                let Some(desktop) = self.desktop.as_mut() else {
                    return;
                };
                if let Some(saved) = editor.save(&desktop.settings_store) {
                    desktop.settings = saved;
                    self.finish_context_settings(cx);
                } else {
                    settings.confirm_discard = false;
                }
            }
            Effect::Import(revision) => {
                settings.refresh_profile_field(cx);
                let selection = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: None,
                });
                cx.spawn(async move |this, cx| {
                    let result = match selection.await {
                        Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                            let path = paths.remove(0);
                            cx.background_executor()
                                .spawn(async move { ProfileTextImporter::read(&path).map(Some) })
                                .await
                        }
                        Ok(Ok(None)) => Ok(None),
                        _ => Err(PreferencesError::StorageUnavailable),
                    };
                    let _ = this.update(cx, |view, cx| {
                        let Some(settings) = &mut view.context_settings else {
                            return;
                        };
                        if settings
                            .profile
                            .as_mut()
                            .is_some_and(|editor| editor.imported(revision, result))
                        {
                            settings.refresh_profile_field(cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Puts the keyboard in the open text of the profile.
    fn write_profile(&self, replacing: bool, cx: &mut Context<Self>) {
        let field = self
            .context_settings
            .as_ref()
            .and_then(|settings| settings.profile_field.clone());
        if let Some(field) = field {
            field.update(cx, |field, cx| match replacing {
                true => field.request_replacement(cx),
                false => field.request_focus(cx),
            });
        }
    }

    pub(super) fn open_context_settings(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || self.answer_setup.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.speech_setup.is_some()
            || self.speech_consent.is_some()
            || self.pending_plan_start.is_some()
            || self.context_settings.is_some()
            || self.hint_shortcut_editor.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| {
            !desktop.stopping
                && desktop.meeting.as_ref().is_none_or(|live| {
                    !live.is_compact()
                        && !live.confirm_end
                        && !live.saving
                        && !live.screen_control.picking()
                })
        }) else {
            return;
        };
        self.context_settings = Some(ContextSettings::new(&desktop.settings.preferences, cx));
        cx.notify();
    }

    pub(super) fn close_context_settings(&mut self, cx: &mut Context<Self>) {
        if self
            .context_settings
            .as_ref()
            .is_some_and(ContextSettings::importing)
        {
            return;
        }
        if self.context_settings.take().is_some() {
            cx.notify();
        }
    }

    /// Closing Settings while the editor holds unsaved changes asks about
    /// them instead. Returns true when the question is showing, so the
    /// caller keeps Settings open.
    pub(super) fn ask_before_discarding_context(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(settings) = self.context_settings.as_mut() else {
            return false;
        };
        if !settings.confirm_discard && !settings.has_unsaved_changes(cx) {
            return false;
        }
        settings.confirm_discard = true;
        settings.close_settings_after = true;
        cx.notify();
        true
    }

    /// Back and Esc: ask before unsaved changes are lost. While the question
    /// is showing this keeps it: only Don't save discards them.
    pub(super) fn leave_context_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(settings) = self.context_settings.as_mut() {
            if settings.confirm_discard {
                return;
            }
            if !settings.importing() && settings.has_unsaved_changes(cx) {
                settings.confirm_discard = true;
                settings.close_settings_after = false;
                cx.notify();
                return;
            }
        }
        self.close_context_settings(cx);
    }

    pub(super) fn keep_editing_context(&mut self, cx: &mut Context<Self>) {
        if let Some(settings) = self.context_settings.as_mut() {
            settings.confirm_discard = false;
            settings.close_settings_after = false;
            cx.notify();
        }
    }

    /// A press, honoured only while the editor shows the same question state
    /// it had when the control was drawn.
    pub(super) fn context_step(
        &mut self,
        edit: ContextEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(settings) = self
            .context_settings
            .as_ref()
            .filter(|settings| settings.confirm_discard == edit.question)
        else {
            return;
        };
        let shown = |revision| settings.profile_revision() == Some(revision);
        match edit.step {
            Step::Back => self.leave_context_settings(cx),
            Step::Preset(preset) => self.choose_context_preset(preset, cx),
            Step::Reset => self.reset_context_instructions(cx),
            Step::Save if settings.profile.is_some() => {
                self.profile_action(Action::Save, window, cx)
            }
            Step::Save => self.save_context_settings(cx),
            Step::Discard => self.discard_context_changes(cx),
            Step::KeepEditing => self.keep_editing_context(cx),
            Step::Profile(revision, action) if shown(revision) => {
                self.profile_action(action, window, cx)
            }
            Step::Profile(..) => {}
            Step::ChooseProfile(revision, id) => {
                self.change_profiles(window, cx, |editor, text| editor.select(revision, id, text))
            }
            Step::OpenField(revision, field) => {
                self.change_profiles(window, cx, |editor, text| {
                    editor.select_field(revision, field, text)
                });
                self.write_profile(false, cx);
            }
        }
    }

    /// Don't save: leave the editor without the edits, and finish closing
    /// Settings when that is what the user asked for.
    fn discard_context_changes(&mut self, cx: &mut Context<Self>) {
        self.finish_context_settings(cx);
    }

    /// Closes the editor with nothing left to ask, and Settings with it when
    /// the question came from closing them.
    fn finish_context_settings(&mut self, cx: &mut Context<Self>) {
        let close_settings = self
            .context_settings
            .as_ref()
            .is_some_and(|settings| settings.confirm_discard && settings.close_settings_after);
        self.close_context_settings(cx);
        if close_settings && self.context_settings.is_none() {
            self.close_settings(cx);
        }
    }

    fn choose_context_preset(&mut self, preset: MeetingContextPreset, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(settings) = self
            .context_settings
            .as_mut()
            .filter(|settings| settings.profile.is_none() && !settings.composing(cx))
        {
            settings.selection = Some(preset);
            settings.notice = None;
            cx.notify();
        }
    }

    fn reset_context_instructions(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(settings) = self
            .context_settings
            .as_mut()
            .filter(|settings| settings.profile.is_none() && !settings.composing(cx))
        {
            if let Some(editor) = settings.field() {
                let defaults = editor.preset.default_instructions();
                editor
                    .field
                    .update(cx, |field, cx| field.write_over(defaults, cx));
            }
            settings.notice = None;
            cx.notify();
        }
    }

    fn save_context_settings(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(settings) = self
            .context_settings
            .as_mut()
            .filter(|settings| settings.profile.is_none())
        else {
            return;
        };
        let mut edits = Vec::new();
        for editor in &settings.presets {
            let field = editor.field.read(cx);
            let kept = field
                .committed_value()
                .filter(|text| text.len() <= MeetingContextPreset::MAX_INSTRUCTIONS_BYTES);
            if field.value() == editor.saved_instructions {
                continue;
            }
            let Some(text) = kept else {
                // The page of this text says what is in the way.
                settings.selection = Some(editor.preset);
                settings.confirm_discard = false;
                cx.notify();
                return;
            };
            edits.push((editor.preset, text.to_owned()));
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| !desktop.stopping) else {
            return;
        };
        match persist(desktop, edits, settings) {
            Ok(()) => self.finish_context_settings(cx),
            Err(notice) => {
                settings.notice = Some(notice);
                settings.confirm_discard = false;
                cx.notify();
            }
        }
    }
}

fn persist(
    desktop: &mut Desktop,
    edits: Vec<(MeetingContextPreset, String)>,
    editor: &ContextSettings,
) -> Result<(), Notice> {
    let failed = |_| Notice::SaveFailed;
    let mut writer = desktop.settings_store.open_writer().map_err(failed)?;
    let mut settings = desktop.settings_store.read_existing().map_err(failed)?;
    let same = settings.preferences.selected_profile_id == editor.initial_selection
        && editor.presets.iter().all(|preset| {
            settings
                .preferences
                .meeting_preset(preset.preset)
                .custom_instructions
                == preset.saved_instructions
        });
    if !same {
        return Err(Notice::Changed);
    }
    apply(&mut settings.preferences, edits, editor.selection).map_err(failed)?;
    writer.save(&settings).map_err(failed)?;
    desktop.settings = settings;
    Ok(())
}

fn apply(
    preferences: &mut AppPreferences,
    edits: Vec<(MeetingContextPreset, String)>,
    selection: Option<MeetingContextPreset>,
) -> Result<(), PreferencesError> {
    for (preset, text) in edits {
        preferences.save_meeting_preset(preset, text)?;
    }
    if let Some(preset) = selection {
        preferences.select_meeting_preset(preset)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::UserProfile;

    #[test]
    fn the_page_opens_on_what_the_next_meeting_uses() {
        let general = MeetingContextPreset::General;
        let mut preferences = AppPreferences::default();
        assert_eq!(chosen_preset(&preferences), Some(general));

        // A text of General that nobody chose is not sent, so nothing is
        // shown as chosen.
        preferences
            .save_meeting_preset(general, "Keep it short.".into())
            .unwrap();
        assert_eq!(chosen_preset(&preferences), None);
        preferences.select_meeting_preset(general).unwrap();
        assert_eq!(chosen_preset(&preferences), Some(general));

        let custom = UserProfile::new("Custom");
        preferences.selected_profile_id = Some(custom.id);
        preferences.profiles.push(custom);
        assert_eq!(chosen_preset(&preferences), None);
    }

    #[test]
    fn a_new_profile_is_named_in_the_language_of_the_window() {
        let mut editor = Editor::new(&AppPreferences::default());
        let effect = editor.add(editor.revision(), None, true);
        assert!(matches!(effect, Effect::Refresh));
        assert_eq!(editor.field(), Some(Field::Name));
        assert_eq!(editor.value(), Some("Новый профиль"));
        assert_eq!(editor.entries().count(), 1);

        // The text that is open is checked first, and stops the step.
        let effect = editor.add(editor.revision(), Some(String::new()), true);
        assert!(matches!(effect, Effect::Keep));
        assert_eq!(editor.entries().count(), 1);
        assert_eq!(editor.value(), Some("Новый профиль"));
    }

    #[test]
    fn saving_names_its_first_obstacle() {
        let of = Status::of;
        assert_eq!(of(None, false, false, false), Status::Saved);
        assert_eq!(of(None, false, false, true), Status::Unsaved);
        let failed = Some(Notice::SaveFailed);
        assert_eq!(of(failed, false, false, true), Status::Failed);
        assert_eq!(of(failed, false, false, false), Status::Saved);
        assert_eq!(of(failed, false, true, true), Status::TooLong);
        assert_eq!(of(failed, true, true, true), Status::Composing);
        let changed = Some(Notice::Changed);
        assert_eq!(of(changed, false, false, true), Status::Outdated);
    }

    #[test]
    fn edits_to_multiple_presets_keep_a_custom_profile_until_explicit_selection() {
        let custom = UserProfile::new("Custom");
        let custom_id = custom.id;
        let mut preferences = AppPreferences::default();
        preferences.profiles.push(custom);
        preferences.selected_profile_id = Some(custom_id);

        let interview = MeetingContextPreset::Interview;
        let work = MeetingContextPreset::WorkMeeting;
        apply(
            &mut preferences,
            vec![
                (interview, "Отвечай кратко.\nПриводи один пример.".into()),
                (work, "Capture action items.".into()),
            ],
            None,
        )
        .unwrap();
        assert_eq!(preferences.selected_profile_id, Some(custom_id));
        assert_eq!(
            preferences.meeting_preset(interview).custom_instructions,
            "Отвечай кратко.\nПриводи один пример.",
        );

        apply(&mut preferences, vec![], Some(work)).unwrap();
        assert_eq!(preferences.selected_meeting_preset(), Some(work));
        assert_eq!(
            preferences.selected_profile().unwrap().custom_instructions,
            "Capture action items.",
        );
    }
}
