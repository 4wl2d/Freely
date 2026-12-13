use super::accessibility::{Frame, Target};
use super::settings_window::Section;
use super::text_field::TextField;
use super::view::Style;
use super::{Desktop, SetupWindow};
use freely_desktop::profiles::{Action, Editor, Effect};
use freely_storage::{AppPreferences, MeetingContextPreset, PreferencesError, ProfileTextImporter};
use gpui::{
    div, prelude::*, AppContext, Context, Div, Entity, FontWeight, PathPromptOptions, Stateful,
    Window,
};
use uuid::Uuid;

struct PresetEditor {
    preset: MeetingContextPreset,
    saved_instructions: String,
    field: Entity<TextField>,
}

#[derive(Clone, Copy)]
enum Notice {
    FinishTyping,
    SaveFailed,
}

pub(super) struct ContextSettings {
    initial_selection: Option<Uuid>,
    profile: Option<Editor>,
    profile_field: Option<Entity<TextField>>,
    presets: [PresetEditor; MeetingContextPreset::ALL.len()],
    editing: MeetingContextPreset,
    selection: Option<MeetingContextPreset>,
    notice: Option<Notice>,
}

impl ContextSettings {
    fn new(preferences: &AppPreferences, cx: &mut Context<SetupWindow>) -> Self {
        let selection = preferences.selected_meeting_preset().or_else(|| {
            preferences
                .selected_profile_id
                .is_none()
                .then_some(MeetingContextPreset::General)
        });
        Self {
            initial_selection: preferences.selected_profile_id,
            profile: None,
            profile_field: None,
            presets: MeetingContextPreset::ALL.map(|preset| {
                let saved_instructions = preferences.meeting_preset(preset).custom_instructions;
                let field = cx.new(|cx| TextField::instructions(saved_instructions.clone(), cx));
                PresetEditor {
                    preset,
                    saved_instructions,
                    field,
                }
            }),
            editing: selection.unwrap_or(MeetingContextPreset::General),
            selection,
            notice: None,
        }
    }

    pub(super) fn importing(&self) -> bool {
        self.profile.as_ref().is_some_and(Editor::importing)
    }

    pub(super) fn profile_revision(&self) -> Option<Uuid> {
        self.profile.as_ref().map(Editor::revision)
    }

    pub(super) fn confirming_delete(&self) -> bool {
        self.profile.as_ref().is_some_and(|editor| {
            editor
                .actions()
                .any(|action| action == Action::CancelDelete)
        })
    }

    fn refresh_profile_field(&mut self, cx: &mut Context<SetupWindow>) {
        self.profile_field = self
            .profile
            .as_mut()
            .and_then(Editor::value)
            .map(|value| cx.new(|cx| TextField::profile(value, cx)));
    }

    fn field(&self) -> &Entity<TextField> {
        &self
            .presets
            .iter()
            .find(|editor| editor.preset == self.editing)
            .expect("all meeting presets have an editor")
            .field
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
                .is_some_and(|desktop| !desktop.stopping && desktop.meeting.is_none())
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
        match editor.act(editor.revision(), action, text) {
            Effect::Keep => {}
            Effect::Refresh => settings.refresh_profile_field(cx),
            Effect::Close => self.close_context_settings(cx),
            Effect::Save => {
                let Some(desktop) = self.desktop.as_mut() else {
                    return;
                };
                if let Some(saved) = editor.save(&desktop.settings_store) {
                    desktop.settings = saved;
                    self.close_context_settings(cx);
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

    fn choose_context_preset(&mut self, preset: MeetingContextPreset, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(settings) = self.context_settings.as_mut() {
            if settings.field().read(cx).committed_value().is_none() {
                settings.notice = Some(Notice::FinishTyping);
            } else {
                settings.editing = preset;
                settings.selection = Some(preset);
                settings.notice = None;
            }
            cx.notify();
        }
    }

    fn reset_context_instructions(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(settings) = self.context_settings.as_mut() {
            let field = settings.field().clone();
            if field.read(cx).committed_value().is_none() {
                settings.notice = Some(Notice::FinishTyping);
            } else {
                let defaults = settings.editing.default_instructions().to_owned();
                field.update(cx, move |editor, cx| editor.set(defaults, cx));
                settings.notice = None;
            }
            cx.notify();
        }
    }

    fn save_context_settings(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(settings) = self.context_settings.as_mut() else {
            return;
        };
        let mut edits = Vec::new();
        for editor in &settings.presets {
            let Some(text) = editor.field.read(cx).committed_value() else {
                settings.notice = Some(Notice::FinishTyping);
                cx.notify();
                return;
            };
            if text != editor.saved_instructions {
                edits.push((editor.preset, text.to_owned()));
            }
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| !desktop.stopping) else {
            return;
        };
        if persist(desktop, edits, settings).is_ok() {
            self.close_context_settings(cx);
        } else {
            settings.notice = Some(Notice::SaveFailed);
            cx.notify();
        }
    }
}

fn persist(
    desktop: &mut Desktop,
    edits: Vec<(MeetingContextPreset, String)>,
    editor: &ContextSettings,
) -> anyhow::Result<()> {
    let mut writer = desktop.settings_store.open_writer()?;
    let mut settings = desktop.settings_store.read_existing()?;
    anyhow::ensure!(
        settings.preferences.selected_profile_id == editor.initial_selection
            && editor.presets.iter().all(|preset| settings
                .preferences
                .meeting_preset(preset.preset)
                .custom_instructions
                == preset.saved_instructions),
        "Meeting context changed while editing."
    );
    apply(&mut settings.preferences, edits, editor.selection)?;
    writer.save(&settings)?;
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

pub(super) fn entry(style: Style, cx: &Context<SetupWindow>) -> Stateful<Div> {
    style.control(
        cx,
        "configure-meeting-context",
        style.t("Context and instructions", "Контекст и инструкции"),
        false,
        SetupWindow::open_context_settings,
    )
}

pub(super) fn render_settings(
    settings: &ContextSettings,
    style: Style,
    frame: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let Some(editor) = &settings.profile else {
        return render(settings, style, cx);
    };
    let russian = style.russian();
    let title = editor.title(russian);
    let field = editor.field().map(|field| field.label(russian));
    let message = editor.message(russian);
    style
        .box_()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title.clone()))
        .child(style.muted(message).when_some(frame, |row, frame| {
            row.relative().child(frame.marker(
                Target::ProfileStatus,
                format!("{title}. {}. {message}", field.unwrap_or_default()),
                None,
            ))
        }))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(editor.actions().map(|action| {
                    let revision = editor.revision();
                    let label = action.label(russian);
                    style
                        .window_control(
                            cx,
                            action.label(false),
                            label,
                            action == Action::Save,
                            move |view, window, cx| {
                                if view
                                    .context_settings
                                    .as_ref()
                                    .and_then(ContextSettings::profile_revision)
                                    == Some(revision)
                                {
                                    view.profile_action(action, window, cx);
                                }
                            },
                        )
                        .when_some(frame, |button, frame| {
                            button.relative().child(frame.marker(
                                Target::for_profile(action),
                                label.to_owned(),
                                None,
                            ))
                        })
                })),
        )
        .when_some(
            field.zip(settings.profile_field.as_ref()),
            |body, (label, field)| body.child(div().child(label)).child(field.clone()),
        )
}

pub(super) fn render(settings: &ContextSettings, style: Style, cx: &Context<SetupWindow>) -> Div {
    if settings.profile.is_some() {
        return style.box_().child(style.t(
            "Editing profiles in Settings",
            "Редактирование профилей в настройках",
        ));
    }
    style
        .box_()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Context and instructions", "Контекст и инструкции")),
        )
        .child(style.muted(style.t(
            "Saved changes apply to the next meeting.",
            "Сохранённые изменения применятся на следующей встрече.",
        )))
        .when(settings.selection.is_none(), |card| {
            card.child(style.muted(style.t(
                "Your current profile stays selected until you choose a preset.",
                "Текущий профиль останется выбранным, пока вы не выберете пресет.",
            )))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(MeetingContextPreset::ALL.map(|preset| {
                    let (id, label) = match preset {
                        MeetingContextPreset::General => (
                            "context-general",
                            style.t("General assistant", "Общий помощник"),
                        ),
                        MeetingContextPreset::WorkMeeting => (
                            "context-work-meeting",
                            style.t("Work meeting", "Рабочая встреча"),
                        ),
                        MeetingContextPreset::Interview => {
                            ("context-interview", style.t("Interview", "Интервью"))
                        }
                        MeetingContextPreset::LanguageLearning => (
                            "context-language-learning",
                            style.t("Language learning", "Изучение языка"),
                        ),
                    };
                    style.control(
                        cx,
                        id,
                        label,
                        settings.editing == preset,
                        move |view, cx| {
                            view.choose_context_preset(preset, cx);
                        },
                    )
                })),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Instructions", "Инструкции")),
        )
        .child(settings.field().clone())
        .when_some(settings.notice, |card, notice| {
            card.child(style.muted(match notice {
                Notice::FinishTyping => style.t(
                    "Finish composing the text first.",
                    "Сначала завершите ввод текста.",
                ),
                Notice::SaveFailed => style.t(
                    "Freely could not save these instructions. Your draft is still here.",
                    "Не удалось сохранить инструкции. Черновик остался здесь.",
                ),
            }))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.control(
                    cx,
                    "context-save",
                    style.t("Save for next meeting", "Сохранить для следующей встречи"),
                    true,
                    SetupWindow::save_context_settings,
                ))
                .child(style.control(
                    cx,
                    "context-reset",
                    style.t("Reset instructions", "Сбросить инструкции"),
                    false,
                    SetupWindow::reset_context_instructions,
                ))
                .child(style.control(
                    cx,
                    "context-cancel",
                    style.t("Cancel", "Отмена"),
                    false,
                    SetupWindow::close_context_settings,
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::UserProfile;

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
