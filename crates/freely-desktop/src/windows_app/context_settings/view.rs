//! The pages of the instructions and the profiles. Both are a list to choose
//! from over the text of the chosen one, with what became of it beside Save.
use super::{preset_name, ContextSettings, Status, Step};
use crate::windows_app::accessibility::{Choice, ContextEdit, Frame, Target};
use crate::windows_app::answer_setup::editor::{self, Editor, Question};
use crate::windows_app::view::page::{self, Screen};
use crate::windows_app::view::setup::parts::{
    beside_name, group_name, named, row_text, Kind, Next, Ui,
};
use crate::windows_app::view::Style;
use crate::windows_app::writing::{room_in, Writing};
use crate::windows_app::SetupWindow;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, States};
use freely_desktop::profiles::{self, Action, Field, Notice};
use freely_desktop::text_room::TextRoom;
use freely_desktop::theme::{radius, space, text, weight, Tone};
use freely_storage::{AppPreferences, MeetingContextPreset};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, SharedString, Stateful};
use uuid::Uuid;

/// The width of a choice's name where its detail stands beside it, in rems.
const NAME: f32 = 10.;
/// The width of the list of a profile's parts, in rems.
const PARTS: f32 = 13.;
/// The least width of the words beside that list, in rems.
const WORDS: f32 = 15.;
/// The least width of a window that has room for two columns, in points at
/// 100% text. With less, a detail stands under its name, and the words open
/// under the name of their part.
const COLUMNS: f32 = 540.;

/// The name of the page, and of the row that opens it.
pub(in crate::windows_app) fn title(style: Style) -> &'static str {
    style.t("Instructions for the AI", "Инструкции для ИИ")
}

/// What a preset asks of the AI until its text is changed.
fn preset_detail(preset: MeetingContextPreset, style: Style) -> &'static str {
    match preset {
        MeetingContextPreset::General => style.t("No special focus", "Без особого уклона"),
        MeetingContextPreset::WorkMeeting => style.t(
            "Decisions, trade-offs and next steps",
            "Решения, компромиссы и следующие шаги",
        ),
        MeetingContextPreset::Interview => style.t(
            "Natural replies from your own experience",
            "Естественные ответы из вашего опыта",
        ),
        MeetingContextPreset::LanguageLearning => style.t(
            "Clear phrasing and helpful corrections",
            "Понятные фразы и полезные исправления",
        ),
    }
}

/// What the next meeting uses: a preset, or a profile by its name.
pub(in crate::windows_app) fn in_use(preferences: &AppPreferences, style: Style) -> SharedString {
    if let Some(preset) = super::chosen_preset(preferences) {
        return preset_name(preset, style).1.into();
    }
    match preferences.selected_profile() {
        Some(profile) => profile.name.clone().into(),
        None => style.t("None", "Нет").into(),
    }
}

/// The open editor on the panel.
pub(in crate::windows_app) fn render(
    settings: &ContextSettings,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    screen(settings, frame, style, cx, false)
}

/// The same in the Settings window.
pub(in crate::windows_app) fn render_settings(
    settings: &ContextSettings,
    style: Style,
    frame: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Screen {
    screen(settings, frame, style, cx, true)
}

fn screen(
    settings: &ContextSettings,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
    in_settings: bool,
) -> Screen {
    let pages = Pages {
        settings,
        ui: Editor {
            ui: Ui { style, frame, cx },
            result: Target::ProfileStatus,
        },
        in_settings,
    };
    if settings.confirm_discard {
        return pages.leaving();
    }
    match &settings.profile {
        Some(editor) => match editor.deleting() {
            Some(name) => pages.deleting(editor.revision(), name),
            None => pages.profiles(editor),
        },
        None => pages.instructions(),
    }
}

struct Pages<'a> {
    settings: &'a ContextSettings,
    ui: Editor<'a>,
    in_settings: bool,
}

impl Pages<'_> {
    /// Every control is bound to the question state it was drawn with.
    fn step(&self, step: Step) -> Choice {
        Choice::Context(ContextEdit {
            step,
            question: self.settings.confirm_discard,
        })
    }

    /// A page of the editor: its name and the sentence under it, or in their
    /// place why the last save did not happen, then Back and Save with what
    /// is between them.
    fn page(
        &self,
        id: &'static str,
        title: &'static str,
        about: &'static str,
        body: impl FnOnce(Div) -> Div,
        savable: bool,
    ) -> Screen {
        let ui = self.ui;
        let status = self.settings.status(ui.cx);
        let failure = match status {
            Status::Failed => Some((
                ui.tr("Couldn't save your changes", "Не удалось сохранить"),
                ui.tr(
                    "Your text is still here. Try again.",
                    "Ваш текст на месте. Повторите попытку.",
                ),
            )),
            Status::Outdated => Some((
                ui.tr("This was changed elsewhere", "Сохранённое изменилось"),
                ui.tr(
                    "Your text is still here, but Freely won't save over the newer one. Copy what you need, go back and open this again.",
                    "Ваш текст на месте, но Freely не заменит им более новый. Скопируйте нужное, вернитесь и откройте страницу снова.",
                ),
            )),
            _ => None,
        };
        let first = match failure {
            Some((_, copy)) => ui.told_result(page::sentence(copy), copy),
            None => ui.sentence(about),
        };
        let headline = failure.map_or(title, |(headline, _)| headline);
        let body = ui.filled(
            self.in_settings,
            body(page::stack().gap(px(space::L)).child(first)),
        );
        let mut screen = Screen::new(id, headline, page::stack().child(body))
            .named(ui.says(headline))
            .back(Some(ui.way_back(
                "context-back",
                ui.tr("Back", "Назад"),
                self.step(Step::Back).held(self.settings.importing()),
            )));
        if failure.is_some() {
            screen = screen.trouble(None::<Div>);
        }
        if !savable {
            return screen;
        }
        let said = match status {
            _ if self.settings.importing() => None,
            Status::Saved => Some(ui.tr("Saved", "Сохранено")),
            Status::Unsaved => Some(ui.tr("Not saved yet", "Ещё не сохранено")),
            Status::Composing => Some(ui.tr(
                "Finish composing the text first",
                "Сначала завершите ввод текста",
            )),
            Status::TooLong => Some(ui.tr("Shorten the text to save it", "Сократите текст")),
            Status::Failed => None,
            Status::Outdated => return screen,
        };
        let next = Next {
            id: "context-save",
            label: match status {
                Status::Failed => ui.tr("Try again", "Повторить"),
                _ => ui.tr("Save for next meeting", "Сохранить для следующей встречи"),
            },
            press: self.step(Step::Save).held(
                self.settings.importing() || !matches!(status, Status::Unsaved | Status::Failed),
            ),
        };
        ui.primary(ui.waits(screen, said), next)
    }

    fn instructions(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let rows = MeetingContextPreset::ALL.map(|preset| {
            let (id, name) = preset_name(preset, ui.style);
            self.option(
                id,
                name,
                Some(preset_detail(preset, ui.style).into()),
                settings.selection == Some(preset),
                false,
                Step::Preset(preset),
            )
        });
        // Only one of the two is used, and choosing here replaces the other.
        let replaces = settings.selection.is_none().then(|| {
            let copy = if settings.initial_selection.is_some() {
                ui.tr(
                    "Your own profile is in use now. A choice here takes its place.",
                    "Сейчас действует ваш профиль. Выбор здесь заменит его.",
                )
            } else {
                ui.tr(
                    "Nothing is sent now. Choose one to see its text.",
                    "Сейчас ничего не отправляется. Выберите, чтобы увидеть текст.",
                )
            };
            ui.read(page::note(Icon::Info, copy), copy)
        });
        let words = settings.field().map(|editor| {
            let changed = editor.field.read(ui.cx).value() != editor.preset.default_instructions();
            let restore = changed.then(|| {
                ui.button(
                    "context-reset",
                    ui.tr("Restore default", "Вернуть исходные"),
                    Role::Quiet,
                    None,
                    self.step(Step::Reset),
                )
                .mr(ui.outdent(10.))
                .into_any_element()
            });
            ui.writing(Writing {
                id: "context-text-name",
                label: ui.tr("What it says", "Что в них написано"),
                hint: Some(ui.tr(
                    "What your AI should know or do",
                    "Что ИИ стоит знать или делать",
                )),
                field: &editor.field,
                limit: MeetingContextPreset::MAX_INSTRUCTIONS_BYTES,
                share: 1.,
                least: if self.in_settings { 6. } else { 3. },
                end: restore,
            })
        });
        self.page(
            "context-settings",
            title(ui.style),
            ui.tr(
                "Your AI gets them with every question, from your next meeting on.",
                "ИИ получает их с каждым вопросом, начиная со следующей встречи.",
            ),
            |body| {
                body.children(replaces)
                    .child(editor::choices().children(rows))
                    .children(words)
            },
            settings.selection.is_some(),
        )
    }

    /// One choice of a list. Its detail stands beside the name while there
    /// is room for both, so the list stays short.
    fn option(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        selected: bool,
        disabled: bool,
        step: Step,
    ) -> Stateful<Div> {
        let (ui, title) = (self.ui, title.into());
        let theme = ui.style.theme;
        let name = named(&title, detail.as_ref());
        let muted = beside_name(theme, disabled);
        let words = page::adaptive(move |room, _| {
            let words = div().flex_1().min_w_0();
            match detail {
                Some(detail) if room.width >= COLUMNS => words
                    .flex()
                    .items_baseline()
                    .gap(px(space::M))
                    .child(
                        div()
                            .flex_none()
                            .w(rems(NAME))
                            .child(kit::row_title(theme, title).truncate()),
                    )
                    .child(
                        kit::help(theme, detail)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(muted)),
                    ),
                detail => words.child(row_text(title, detail, muted)),
            }
        });
        ui.wire(
            kit::choice_row(theme, id.into(), Mark::Radio, selected, disabled)
                .child(words)
                .child(page::row_bounds()),
            name,
            Kind::Row(Mark::Radio, selected),
            self.step(step).held(disabled),
        )
    }

    fn profiles(&self, editor: &profiles::Editor) -> Screen {
        let ui = self.ui;
        let revision = editor.revision();
        let importing = editor.importing();
        let selected = editor.selected();
        let mut rows = Vec::new();
        if let Some(preset) = editor.saved_preset() {
            rows.push(
                self.option(
                    "profile-preset",
                    preset_name(preset, ui.style).1,
                    Some(
                        ui.tr("The instructions you chose", "Выбранные вами инструкции")
                            .into(),
                    ),
                    selected == Some(preset.id()),
                    importing,
                    Step::ChooseProfile(revision, preset.id()),
                ),
            );
        }
        rows.push(
            self.option(
                "profile-none",
                ui.tr("No profile", "Без профиля"),
                Some(
                    ui.tr("Nothing about you is added", "О вас ничего не добавляется")
                        .into(),
                ),
                selected.is_none(),
                importing,
                Step::Profile(revision, Action::None),
            ),
        );
        for (id, name, role) in editor.entries() {
            let role = role.lines().next().unwrap_or_default().trim();
            rows.push(self.option(
                format!("profile-{id}"),
                name.to_owned(),
                (!role.is_empty()).then(|| role.to_owned().into()),
                selected == Some(id),
                importing,
                Step::ChooseProfile(revision, id),
            ));
        }
        if editor.actions().any(|action| action == Action::New) {
            rows.push(self.new_profile(revision));
        }
        let parts = (editor.field().is_some() || importing).then(|| self.parts(editor));
        self.page(
            "context-profiles",
            ui.tr("Your profiles", "Ваши профили"),
            ui.tr(
                "Kept on this PC as plain text. Your AI gets only the chosen one, from your next meeting on.",
                "Хранятся на этом компьютере обычным текстом. ИИ получает только выбранный, начиная со следующей встречи.",
            ),
            |body| {
                body.child(editor::choices().children(rows))
                    .children(parts)
            },
            true,
        )
    }

    fn new_profile(&self, revision: Uuid) -> Stateful<Div> {
        let ui = self.ui;
        let theme = ui.style.theme;
        let label = ui.tr("Add a profile", "Добавить профиль");
        // The plus stands where the other rows have their mark.
        ui.wire(
            kit::choice_row(theme, "profile-new", Mark::Disclosure, false, false)
                .child(
                    icon_sized(Icon::Plus, rems(1.))
                        .flex_none()
                        .text_color(rgb(theme.palette.accent)),
                )
                .child(page::row_text(label, None))
                .child(page::row_bounds()),
            label,
            Kind::Button,
            self.step(Step::Profile(revision, Action::New)),
        )
    }

    /// The chosen profile by its name: its parts beside the text of the open
    /// one, and what can be done with all of it.
    fn parts(&self, editor: &profiles::Editor) -> Div {
        let ui = self.ui;
        let revision = editor.revision();
        let open = editor.field();
        let mut parts: Vec<_> = Field::ALL
            .into_iter()
            .map(|field| self.part(editor, field, open == Some(field)))
            .collect();
        let before = Field::ALL
            .iter()
            .position(|field| open == Some(*field))
            .map_or(parts.len(), |at| at + 1);
        let words = match open.zip(self.settings.profile_field.as_ref()) {
            Some((field, input)) => {
                let text = input.read(ui.cx);
                let room = room_in(text, field.limit());
                let problem = editor
                    .notice
                    .and_then(|notice| problem(notice, field, text.value(), room, ui.style));
                page::stack()
                    .gap(px(space::S))
                    .child(ui.writing(Writing {
                        id: "profile-text-name",
                        label: field.label(ui.style.russian()),
                        hint: None,
                        field: input,
                        limit: field.limit(),
                        share: 0.,
                        least: if field == Field::Name { 1. } else { 10. },
                        end: None,
                    }))
                    .children(problem.map(|problem| ui.status(Tone::Danger, problem, None)))
            }
            None => ui.asking(
                "profile-importing",
                ui.tr("Importing a copy…", "Импортируем копию…"),
            ),
        };
        let name = editor
            .entries()
            .find(|(id, ..)| Some(*id) == editor.selected())
            .map(|(_, name, _)| name.to_owned())
            .unwrap_or_default();
        let step = |action| self.step(Step::Profile(revision, action));
        let delete = parts_name(ui, &name);
        let tools = open.is_some().then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::M))
                .child(page::whole(ui.button(
                    "profile-import", // A profile keeps one imported text.
                    if editor.filled(Field::Imported) {
                        ui.tr("Replace imported text…", "Заменить импорт…")
                    } else {
                        ui.tr("Import from a file…", "Импорт из файла…")
                    },
                    Role::Secondary,
                    None,
                    step(Action::Import),
                )))
                .child(page::whole(ui.button_named(
                    "profile-delete",
                    ui.tr("Delete…", "Удалить…"),
                    delete,
                    Role::DestructiveQuiet,
                    None,
                    step(Action::Delete),
                )))
        });
        let list = |parts: Vec<Stateful<Div>>| page::rows().flex_none().children(parts);
        page::stack()
            .gap(px(space::M))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(space::M))
                    .child(
                        div()
                            .flex_1()
                            .min_w(rems(8.))
                            .child(group_name(ui.style, name)),
                    )
                    .children(tools),
            )
            .child(page::adaptive(move |room, _| {
                if room.width >= COLUMNS {
                    return div()
                        .flex()
                        .gap(px(space::XXL))
                        .child(list(parts).w(rems(PARTS)))
                        .child(words.flex_1().min_w(rems(WORDS)));
                }
                let after = parts.split_off(before);
                page::stack()
                    .gap(px(space::M))
                    .child(list(parts))
                    .child(words)
                    .when(!after.is_empty(), |page| page.child(list(after)))
            }))
    }

    /// One part of a profile: its name, lit while it is open, and a check
    /// once it holds something.
    fn part(&self, editor: &profiles::Editor, field: Field, open: bool) -> Stateful<Div> {
        let ui = self.ui;
        let theme = ui.style.theme;
        let p = theme.palette;
        let label = field.label(ui.style.russian());
        // What is written in the open part counts from its first letter.
        let filled = match self.settings.profile_field.as_ref().filter(|_| open) {
            Some(input) => !input.read(ui.cx).value().trim().is_empty(),
            None => editor.filled(field),
        };
        let disabled = editor.importing();
        // As in the shared rows: system colours pair Highlight only with
        // HighlightText, and the words and the check keep WindowText. So high
        // contrast outlines the row and never fills it.
        let system = theme.system_colors;
        let hover = theme.control_hover_fill();
        let resting = (open || theme.contrast).then(|| rgb(p.card));
        let focus = kit::focus_look(theme, resting, p.control_hover, p.ink);
        let name = if filled {
            label.to_owned()
        } else {
            format!("{label} · {}", ui.tr("Empty", "Пусто"))
        };
        let row = div()
            .id(field.label(false))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .min_h(rems(1.625))
            .px(px(space::M + space::XXS))
            .rounded(px(radius::CONTROL))
            .text_size(text::body())
            .text_color(rgb(match (disabled, system) {
                (true, true) => p.disabled,
                (true, false) => theme.faint(p.ink),
                (false, _) => p.ink,
            }))
            .when(open, |row| {
                row.bg(theme.soft_fill(Tone::Accent))
                    .font_weight(weight::NAME)
            })
            .when(theme.contrast && !open, |row| row.bg(rgb(p.card)))
            .when(theme.contrast, |row| {
                row.border_1().border_color(rgb(match (open, disabled) {
                    (_, true) if system => p.disabled,
                    (true, _) => p.accent_fill,
                    (false, _) => p.outline,
                }))
            })
            .when(disabled && theme.fades() && !open, |row| row.opacity(0.55))
            .when(!disabled, |row| {
                row.cursor_pointer()
                    .hover(move |style| match (system, open) {
                        (true, _) => style.border_color(rgb(p.focus)),
                        (false, true) => style,
                        (false, false) => style.bg(hover),
                    })
                    .tab_index(0)
                    .focused(&focus)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(page::whole(div().truncate().child(label))),
            )
            .child(page::row_bounds())
            .when(filled, |row| {
                row.child(
                    icon_sized(Icon::Check, rems(0.875))
                        .flex_none()
                        .text_color(rgb(if disabled {
                            beside_name(theme, true)
                        } else {
                            p.accent
                        })),
                )
            });
        ui.wire(
            row,
            name,
            Kind::Row(Mark::Radio, open),
            self.step(Step::OpenField(editor.revision(), field))
                .held(disabled),
        )
    }

    /// Asks about a delete, and says what is lost and what stays.
    fn deleting(&self, revision: Uuid, name: &str) -> Screen {
        let ui = self.ui;
        let step = |action| self.step(Step::Profile(revision, action));
        ui.question(Question {
            id: "profile-delete-question",
            title: match ui.style.russian() {
                false => format!("Delete “{name}”?"),
                true => format!("Удалить «{name}»?"),
            }
            .into(),
            body: ui
                .tr(
                    "Everything written in it is lost once you save. The file you imported from stays.",
                    "Всё, что в нём записано, пропадёт, когда вы сохраните. Файл, из которого вы импортировали, останется.",
                )
                .into(),
            confirm: Next {
                id: "profile-confirm",
                label: ui.tr("Delete profile", "Удалить профиль"),
                press: step(Action::Confirm).into(),
            },
            keep: (
                "profile-keep",
                ui.tr("Keep profile", "Оставить профиль"),
                step(Action::CancelDelete),
            ),
            working: None,
        })
    }

    /// Asks about changes that would be lost. The question takes the page,
    /// and going back to the text is the way back.
    fn leaving(&self) -> Screen {
        let (settings, ui) = (self.settings, self.ui);
        let title = if settings.close_settings_after {
            ui.tr(
                "Save before closing Settings?",
                "Сохранить перед закрытием настроек?",
            )
        } else {
            ui.tr("Save your changes?", "Сохранить изменения?")
        };
        let changed: Vec<_> = settings
            .changed_presets(ui.cx)
            .map(|preset| preset_name(preset, ui.style).1)
            .collect();
        let what = unsaved(settings.profile.is_some(), &changed, ui.style.russian());
        let body = editor::body().child(ui.sentence(what));
        let screen = Screen::new("context-question", title, body)
            .named(ui.says(title))
            .back(Some(ui.way_back(
                "context-keep-editing",
                ui.tr("Keep editing", "Продолжить"),
                self.step(Step::KeepEditing),
            )));
        let screen = ui.other(
            screen,
            Next {
                id: "context-discard",
                label: ui.tr("Don't save", "Не сохранять"),
                press: self.step(Step::Discard).into(),
            },
        );
        ui.primary(
            screen,
            Next {
                id: "context-discard-save",
                label: ui.tr("Save", "Сохранить"),
                press: self.step(Step::Save).into(),
            },
        )
    }
}

/// The name of Delete, which says whose it is.
fn parts_name(ui: Editor<'_>, name: &str) -> String {
    format!("{} · {name}", ui.tr("Delete profile", "Удалить профиль"))
}

/// What would be lost, by name.
fn unsaved(profiles: bool, changed: &[&str], russian: bool) -> String {
    let names = changed.join(", ");
    match (profiles, changed.is_empty(), russian) {
        (true, _, false) => {
            "The changes to your profiles aren't saved yet. Without saving they are lost.".into()
        }
        (true, _, true) => {
            "Изменения в профилях ещё не сохранены. Если не сохранить, они пропадут.".into()
        }
        (false, true, false) => {
            "Your new choice isn't saved yet. Without saving the earlier one stays.".into()
        }
        (false, true, true) => {
            "Новый выбор ещё не сохранён. Если не сохранить, останется прежний.".into()
        }
        (false, false, false) => {
            format!("The new text isn't saved yet: {names}. Without saving it is lost.")
        }
        (false, false, true) => {
            format!("Новый текст ещё не сохранён: {names}. Если не сохранить, он пропадёт.")
        }
    }
}

/// What stops the open part from being kept, under its words.
fn problem(
    notice: Notice,
    field: Field,
    text: &str,
    room: TextRoom,
    style: Style,
) -> Option<&'static str> {
    match notice {
        Notice::Invalid if room.too_long() => Some(style.t(
            "Shorten the text to continue.",
            "Сократите текст, чтобы продолжить.",
        )),
        Notice::Invalid if field == Field::Name => text.trim().is_empty().then(|| {
            style.t(
                "Give the profile a name to continue.",
                "Назовите профиль, чтобы продолжить.",
            )
        }),
        Notice::Invalid => None,
        Notice::ImportFailed => Some(style.t(
            "Nothing was imported. Choose a text or Markdown file up to 128 KB.",
            "Ничего не импортировано. Выберите текстовый файл или Markdown до 128 КБ.",
        )),
        // The page says the rest where Save is.
        Notice::Composing | Notice::SaveFailed | Notice::Changed => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_names_what_would_be_lost() {
        assert_eq!(
            unsaved(false, &["General", "Interview"], false),
            "The new text isn't saved yet: General, Interview. Without saving it is lost."
        );
        assert!(unsaved(false, &[], false).contains("choice"));
        assert!(unsaved(true, &[], false).contains("profiles"));
        assert!(unsaved(true, &[], true).contains("профилях"));
    }

    #[test]
    fn a_preset_a_profile_or_nothing_is_named_as_what_is_in_use() {
        use freely_storage::UserProfile;
        let style = Style::for_tests(freely_storage::InterfaceLanguage::English);
        let mut preferences = AppPreferences::default();
        assert_eq!(in_use(&preferences, style).as_ref(), "General");

        let mut own = UserProfile::new("Product calls");
        own.role = "PM".into();
        preferences.selected_profile_id = Some(own.id);
        preferences.profiles.push(own);
        assert_eq!(in_use(&preferences, style).as_ref(), "Product calls");

        preferences
            .select_meeting_preset(MeetingContextPreset::Interview)
            .unwrap();
        assert_eq!(in_use(&preferences, style).as_ref(), "Interview");

        // General with a text of its own is not in use until it is chosen.
        preferences
            .save_meeting_preset(MeetingContextPreset::General, "Be brief.".into())
            .unwrap();
        preferences.selected_profile_id = None;
        assert_eq!(in_use(&preferences, style).as_ref(), "None");
    }
}
