//! The instructions and profiles editors of the Settings window: what to
//! choose from, the words of the chosen one, and what becomes of them.
use super::{Action, MeetingContextPanel, Reload, Status};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{Choice, ControlState, Frame, Target};
use crate::native::meeting_context_editor::InstructionsSlot;
use crate::preparation::page::{self, Adaptive};
use crate::settings_window::SettingsControl;
use crate::view::settings_pages::{caution, group, settings_button, ROW_INSET, ROW_MARGIN};
use crate::view::{text, PanelView};
use crate::Message;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, States};
use freely_desktop::page::text_lines::cut;
use freely_desktop::profiles::{self, Action as ProfileAction, Field as ProfileField, Notice};
use freely_desktop::text_room::TextRoom;
use freely_desktop::theme::{radius, space, text as type_scale, Tone};
use freely_mac_host::protocol::MeetingLanguage;
use freely_storage::MeetingContextPreset as Preset;
use gpui::{
    div, prelude::*, px, rems, rgb, Context, Div, FocusHandle, ScrollHandle, SharedString,
    Stateful, WindowId,
};
use uuid::Uuid;

/// The width of the list of a profile's parts, in rems.
const PARTS_WIDTH: f32 = 13.;
/// The least width of the words beside that list, in rems.
const WORDS_WIDTH: f32 = 17.;
/// The least width of a window that has room for both, in points at 100%
/// text. With less, the words open under the name of their part.
const PARTS_BESIDE: f32 = 540.;

pub(crate) fn preset_label(preset: Preset, language: MeetingLanguage) -> &'static str {
    match preset {
        Preset::General => text(language, "General", "Общий"),
        Preset::WorkMeeting => text(language, "Work meeting", "Рабочая встреча"),
        Preset::Interview => text(language, "Interview", "Собеседование"),
        Preset::LanguageLearning => text(language, "Language learning", "Изучение языка"),
    }
}

/// What a preset asks of the AI until its text is changed.
fn preset_detail(preset: Preset, language: MeetingLanguage) -> &'static str {
    match preset {
        Preset::General => text(language, "No special focus", "Без особого уклона"),
        Preset::WorkMeeting => text(
            language,
            "Decisions, trade-offs and next steps",
            "Решения, компромиссы и следующие шаги",
        ),
        Preset::Interview => text(
            language,
            "Natural replies from your own experience",
            "Естественные ответы из вашего опыта",
        ),
        Preset::LanguageLearning => text(
            language,
            "Clear phrasing and helpful corrections",
            "Понятные фразы и полезные исправления",
        ),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ContextSurface<'a> {
    pub(crate) id: WindowId,
    pub(crate) field: &'a (InstructionsSlot, FocusHandle),
    /// Scrolls the page around the field.
    pub(crate) scroll: &'a ScrollHandle,
    pub(crate) accessibility: Option<&'a Frame>,
    /// Settings is asking about the editor's unsaved edits. Until it is
    /// answered, the controls that would drop them are drawn disabled.
    pub(crate) question: bool,
    /// The last Reload could not read the saved instructions.
    pub(crate) reload_failed: bool,
}

/// The accessibility identifier of the control that carries `action`.
fn identifier(action: Action) -> String {
    let id = match action {
        Action::Open => "freely-context-open",
        Action::OpenProfiles => "freely-profiles-open",
        Action::Select(Preset::General) => "freely-context-general",
        Action::Select(Preset::WorkMeeting) => "freely-context-work-meeting",
        Action::Select(Preset::Interview) => "freely-context-interview",
        Action::Select(Preset::LanguageLearning) => "freely-context-language-learning",
        Action::Save => "freely-context-save",
        Action::RestoreDefault => "freely-context-restore",
        Action::FocusInstructions => "freely-context-focus-instructions",
        Action::Profile(_, action) => match action {
            ProfileAction::New => "freely-profile-new",
            ProfileAction::None => "freely-profile-none",
            ProfileAction::Import => "freely-profile-import",
            ProfileAction::Delete => "freely-profile-delete",
            ProfileAction::Confirm => "freely-profile-confirm",
            ProfileAction::CancelDelete => "freely-profile-cancel-delete",
            ProfileAction::Save => "freely-profile-save",
            _ => "freely-profile-close",
        },
        Action::ChooseProfile(_, id) => return format!("freely-profile-choose-{id}"),
        Action::OpenField(_, field) => {
            return format!("freely-profile-field-{}", field.label(false))
                .to_lowercase()
                .replace(' ', "-")
        }
        _ => "freely-context-back",
    };
    id.into()
}

/// Lets a drawn control act and be read. A locked one stays in place, dimmed,
/// as does one that waits for the question in the footer.
#[allow(clippy::too_many_arguments)]
fn bind(
    control: Stateful<Div>,
    label: impl Into<SharedString>,
    action: Action,
    state: ControlState,
    locked: bool,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let id = surface.id;
    let held = locked || holds(surface.question, action);
    control
        .relative()
        .when(!held, |control| {
            control.on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(Message::SettingsMeetingContext(id, action));
            }))
        })
        .when_some(surface.accessibility, |control, frame| {
            control.child(frame.choice_marker_with_state(
                identifier(action),
                label.into().to_string(),
                Choice::SettingsContext(id, action),
                state.enabled(!held),
            ))
        })
}

pub(crate) fn context_button(
    id: &'static str,
    label: &'static str,
    role: Role,
    action: Action,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let button = kit::button(id, label)
        .role(role)
        .disabled(holds(surface.question, action))
        .build(theme());
    let state = ControlState::button();
    bind(button, label, action, state, false, surface, cx)
}

/// Whether Settings' question about unsaved edits holds this action back.
fn holds(question: bool, action: Action) -> bool {
    question && action.waits_for_question()
}

/// One choice of a list on a card: its radio mark, name and detail. The
/// detail stands beside the name while there is room for both.
#[allow(clippy::too_many_arguments)]
fn choice(
    id: impl Into<gpui::ElementId>,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    selected: bool,
    action: Action,
    locked: bool,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let theme = theme();
    let title = title.into();
    let spoken = match &detail {
        Some(detail) => format!("{title}, {detail}"),
        None => title.to_string(),
    };
    let row = kit::choice_row(theme, id, Mark::Radio, selected, locked)
        .px(px(ROW_MARGIN - ROW_INSET))
        .child(page::adaptive(move |room, _| {
            let words = div().flex_1().min_w_0();
            let title = |rows| cut(rows, move || kit::row_title(theme, title.clone()));
            let detail = |rows| {
                detail.map(|detail| cut(rows, move || kit::help(theme, detail.clone()).min_w_0()))
            };
            if room.wide() {
                let title = title(1).flex_none().min_w(rems(8.5));
                words
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(title.max_w(rems(16.)))
                    .children(detail(1).map(|detail| detail.flex_1()))
            } else {
                words.child(title(2)).children(detail(2))
            }
        }));
    let state = ControlState::radio(selected);
    bind(row, spoken, action, state, locked, surface, cx)
}

/// The rows of one choice, close enough together to read as a list.
fn choices(rows: Vec<Stateful<Div>>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(space::XXS))
        .p(px(ROW_INSET))
        .children(rows.into_iter().map(page::block))
}

/// The AppKit field in its place. `least` is its least height in rems.
fn writing(
    least: f32,
    locked: bool,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let theme = theme();
    let p = theme.palette;
    let (slot, stop) = surface.field;
    let id = surface.id;
    let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
    let field = kit::field(theme, slot.state().focused)
        .id("context-text")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(rems(least))
        // Words that scroll keep clear of the round corners.
        .py(px(space::S))
        .child(
            div()
                .relative()
                .flex_1()
                .child(slot.marker(surface.scroll.clone())),
        )
        .when(!locked, |field| {
            field
                .track_focus(stop)
                .focused(&focus)
                .on_click(cx.listener(move |view, _, _, _| {
                    let focus = Action::FocusInstructions;
                    let _ = view.send.send(Message::SettingsMeetingContext(id, focus));
                }))
        });
    if locked {
        kit::faded(theme, field)
    } else {
        field
    }
}

/// How much more fits, at the end of a line under the field, once that
/// matters.
fn room_line(room: TextRoom, language: MeetingLanguage) -> Option<Div> {
    let p = theme().palette;
    let over = room.too_long();
    let words = room.words(language == MeetingLanguage::Russian);
    words.map(|words| {
        div()
            .flex_none()
            .text_right()
            .text_size(type_scale::body())
            .text_color(rgb(if over { p.danger } else { p.muted }))
            .when(over, |words| {
                words.font_weight(freely_desktop::theme::weight::NAME)
            })
            .child(words)
    })
}

/// What an editor says beside the controls that settle it.
enum Said {
    Working(SharedString),
    Tone(Tone, SharedString),
}

/// The end of an editor in the window's footer: Back, what became of the
/// words, and the one action. In a narrow window or at large text the words
/// stand above the two.
fn ending(
    said: Option<Said>,
    back: Stateful<Div>,
    primary: Option<Stateful<Div>>,
    accessibility: Option<&Frame>,
) -> Adaptive {
    let theme = theme();
    let words = said.map(|said| {
        let (line, words) = match said {
            Said::Working(words) => (
                kit::working_line(theme, "context-working", words.clone()),
                words,
            ),
            Said::Tone(Tone::Neutral, words) => (kit::help(theme, words.clone()), words),
            Said::Tone(tone, words) => (kit::status_line(theme, tone, words.clone()), words),
        };
        spoken(line, words, accessibility)
    });
    let back = back.flex_none();
    let primary = primary.map(|primary| primary.flex_none());
    page::adaptive(move |room, _| {
        let line = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::XL))
            .child(back);
        // The Russian action takes more than half of the smallest window.
        if room.width >= 600. {
            let words = words.map(|words| words.min_w_0());
            line.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .children(words),
            )
            .children(primary)
        } else {
            page::stack().gap(px(space::M)).children(words).child(
                line.flex_wrap().gap_y(px(space::M)).children(
                    primary.map(|primary| div().flex().flex_grow().justify_end().child(primary)),
                ),
            )
        }
    })
}

/// Reads `words` where they are drawn. They are announced once they change.
fn spoken(line: Div, words: SharedString, accessibility: Option<&Frame>) -> Div {
    line.relative().when_some(accessibility, |line, frame| {
        line.child(frame.marker(
            Target::ContextStatus,
            words.to_string(),
            Some(words.to_string()),
        ))
    })
}

/// The open editor as the groups of its Settings page.
pub(crate) fn render(
    view: &MeetingContextPanel,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Vec<Div> {
    match &view.profiles {
        Some(editor) => render_profiles(editor, language, surface, cx),
        None => render_instructions(view, language, surface, cx),
    }
}

/// The way out of the open editor and its one action, in the footer.
pub(crate) fn render_ending(
    view: &MeetingContextPanel,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Adaptive {
    match &view.profiles {
        Some(editor) => {
            let edits = Edits::of(view, surface, language);
            profiles_ending(editor, edits, language, surface, cx)
        }
        None => instructions_ending(view, language, surface, cx),
    }
}

/// How the open editor stands to what is saved, with the words in its field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edits {
    None,
    Unsaved,
    /// Some words are still being composed.
    Composing,
    TooLong,
}

impl Edits {
    fn of(
        view: &MeetingContextPanel,
        surface: ContextSurface<'_>,
        language: MeetingLanguage,
    ) -> Self {
        let slot = &surface.field.0;
        let typed = slot.committed_text();
        let composing = typed.is_none();
        match view.differs(typed, language) {
            false => Self::None,
            true if composing => Self::Composing,
            true if slot.state().room.too_long() => Self::TooLong,
            true => Self::Unsaved,
        }
    }

    /// Whether there is something new that fits. Save asks to finish words
    /// that are being composed.
    fn can_save(self) -> bool {
        matches!(self, Self::Unsaved | Self::Composing)
    }

    fn said(self, language: MeetingLanguage) -> Said {
        let words = match self {
            Self::None => text(language, "Saved", "Сохранено"),
            _ => text(language, "Not saved yet", "Ещё не сохранено"),
        };
        Said::Tone(Tone::Neutral, words.into())
    }
}

/// What the end of the instructions editor says. Typing settles what Save
/// had to say.
fn instructions_said(
    status: &Status,
    chosen: bool,
    edits: Edits,
    reload_failed: bool,
    language: MeetingLanguage,
) -> Said {
    let tr = |english, russian| text(language, english, russian);
    let (tone, words) = match status {
        Status::Saving(_) => return Said::Working(tr("Saving…", "Сохраняем…").into()),
        Status::Editing | Status::FinishComposition | Status::Saved if !chosen => (
            Tone::Neutral,
            tr(
                "Choose one to see its text.",
                "Выберите, чтобы увидеть текст.",
            ),
        ),
        Status::Editing | Status::FinishComposition | Status::Saved | Status::Unavailable
            if edits == Edits::TooLong =>
        {
            (
                Tone::Danger,
                tr("Shorten the text to save it.", "Сократите текст."),
            )
        }
        Status::FinishComposition if edits == Edits::Composing => (
            Tone::Warning,
            tr(
                "Finish composing the text first.",
                "Сначала завершите ввод текста.",
            ),
        ),
        Status::Saved if edits == Edits::None => (
            Tone::Success,
            tr(
                "Saved for the next meeting.",
                "Сохранено для следующей встречи.",
            ),
        ),
        Status::Editing | Status::FinishComposition | Status::Saved => return edits.said(language),
        Status::Unavailable => (
            Tone::Danger,
            tr(
                "Couldn't save. Your text is still here.",
                "Не сохранилось. Текст на месте.",
            ),
        ),
        Status::Reload(_) if reload_failed => (
            Tone::Danger,
            tr(
                "Still can't read what is saved. Your text is here.",
                "Сохранённое не читается. Текст на месте.",
            ),
        ),
        Status::Reload(Reload::Unconfirmed | Reload::ReadFailed) => (
            Tone::Warning,
            tr(
                "Freely couldn't confirm the save.",
                "Сохранение не подтверждено.",
            ),
        ),
    };
    Said::Tone(tone, words.into())
}

fn render_instructions(
    view: &MeetingContextPanel,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Vec<Div> {
    let theme = theme();
    let tr = |english, russian| text(language, english, russian);
    let selected = view.selection();
    let locked = view.locked();
    let rows = Preset::ALL
        .into_iter()
        .map(|preset| {
            choice(
                preset_label(preset, MeetingLanguage::English),
                preset_label(preset, language),
                Some(preset_detail(preset, language).into()),
                selected == Some(preset),
                Action::Select(preset),
                locked,
                surface,
                cx,
            )
        })
        .collect();
    // Only one of the two is used, and choosing here replaces the other.
    let replaces = (selected.is_none() && view.custom_profile_selected()).then(|| {
        div()
            .px(px(ROW_MARGIN))
            .py(px(space::M + space::XXS))
            .child(caution(
                theme,
                Tone::Neutral,
                tr(
                    "Your own profile is in use now. A choice here takes its place.",
                    "Сейчас действует ваш профиль. Выбор здесь заменит его.",
                ),
            ))
    });
    let list = group(tr("Instructions for the AI", "Инструкции для ИИ"))
        .note(kit::help(
            theme,
            tr(
                "Your AI gets them with every question, from your next meeting on.",
                "ИИ получает их с каждым вопросом, начиная со следующей встречи.",
            ),
        ))
        .list(choices(rows))
        .row_when(replaces)
        .build(theme);
    let words = selected.map(|_| {
        let restore = {
            let label = tr("Restore default", "Вернуть исходные");
            let action = Action::RestoreDefault;
            let button = kit::button("meeting-context-reset", label)
                .role(Role::Quiet)
                .disabled(locked || holds(surface.question, action))
                .build(theme)
                .mr(px(-space::M));
            let state = ControlState::button();
            bind(button, label, action, state, locked, surface, cx)
        };
        // The title of the text also leads into it.
        let title = {
            let label = tr("What it says", "Что в них написано");
            let title = div()
                .id("focus-meeting-instructions")
                .flex_none()
                .child(kit::row_title(theme, label));
            let state = ControlState::button();
            let action = Action::FocusInstructions;
            bind(title, label, action, state, locked, surface, cx)
        };
        let mut words = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(space::XS))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .child(title)
                    .child(restore),
            )
            .child(writing(6., locked, surface, cx))
            .children(room_line(surface.field.0.state().room, language));
        words.style().flex_grow = Some(1.);
        words
    });
    [Some(list), words].into_iter().flatten().collect()
}

fn instructions_ending(
    view: &MeetingContextPanel,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Adaptive {
    let tr = |english, russian| text(language, english, russian);
    let selected = view.selection();
    let back = back_button(
        "meeting-context-back",
        Action::Close,
        false,
        language,
        surface,
        cx,
    );
    let label = tr("Save for next meeting", "Сохранить для следующей встречи");
    let edits = Edits::of(view, surface, language);
    let primary = if matches!(view.status, Status::Reload(_)) {
        let action = SettingsControl::ReloadContext(surface.id);
        Some(settings_button(
            "settings-reload-context",
            tr("Refresh", "Обновить"),
            Role::Primary,
            Some(Icon::Refresh),
            Some(action),
            Target::SettingsReloadContext,
            surface.accessibility,
            cx,
        ))
    } else {
        let rests = matches!(view.status, Status::Saving(_)) || !edits.can_save();
        selected.is_some().then(|| {
            let button = kit::button("meeting-context-save", label)
                .role(save_role(surface.question))
                .disabled(rests)
                .build(theme());
            let state = ControlState::button();
            bind(button, label, Action::Save, state, rests, surface, cx)
        })
    };
    let said = instructions_said(
        &view.status,
        selected.is_some(),
        edits,
        surface.reload_failed,
        language,
    );
    ending(Some(said), back, primary, surface.accessibility)
}

fn back_button(
    id: &'static str,
    action: Action,
    locked: bool,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let label = text(language, "Back", "Назад");
    let held = locked || holds(surface.question, action);
    let state = ControlState::button();
    let button = page::way_back(id, label, held);
    bind(button, label, action, state, locked, surface, cx)
}

/// Saving is the one filled button until the footer asks about unsaved
/// edits and offers its own Save.
fn save_role(question: bool) -> Role {
    if question {
        Role::Secondary
    } else {
        Role::Primary
    }
}

fn render_profiles(
    editor: &profiles::Editor,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Vec<Div> {
    let revision = editor.revision();
    let can = |action| editor.actions().any(|offered| offered == action);
    let deleting = editor.deleting();
    // The question about a delete and an open file sheet come first.
    let locked = deleting.is_some() || editor.importing();
    let body = match deleting {
        Some(name) => Some(delete_question(name, revision, language, surface, cx)),
        None if editor.field().is_some() || editor.importing() => {
            Some(profile_parts(editor, language, surface, cx))
        }
        None => None,
    };
    let list = profile_list(
        editor,
        locked,
        can(ProfileAction::New),
        language,
        surface,
        cx,
    );
    [Some(list), body].into_iter().flatten().collect()
}

fn profiles_ending(
    editor: &profiles::Editor,
    edits: Edits,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Adaptive {
    let revision = editor.revision();
    let locked = editor.deleting().is_some() || editor.importing();
    let close = Action::Profile(revision, ProfileAction::Close);
    let save = Action::Profile(revision, ProfileAction::Save);
    let label = text(
        language,
        "Save for next meeting",
        "Сохранить для следующей встречи",
    );
    // Without any edits Save has nothing to do. With too many words it says
    // which part they are in.
    let rests = locked || edits == Edits::None;
    let held = rests || holds(surface.question, save);
    let button = kit::button("profile-save", label)
        .role(save_role(surface.question))
        .disabled(held)
        .build(theme());
    let state = ControlState::button();
    let said = (!locked).then(|| profile_said(editor.notice, edits, language));
    ending(
        said,
        back_button("profile-close", close, locked, language, surface, cx),
        Some(bind(button, label, save, state, rests, surface, cx)),
        surface.accessibility,
    )
}

/// The choices for the next meeting: the preset in use, no profile, and the
/// person's own.
fn profile_list(
    editor: &profiles::Editor,
    locked: bool,
    offer_new: bool,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| text(language, english, russian);
    let revision = editor.revision();
    let selected = editor.selected();
    let row = |id: String, title: SharedString, detail: Option<SharedString>, chosen, action| {
        choice(
            SharedString::from(id),
            title,
            detail,
            chosen,
            action,
            locked,
            surface,
            cx,
        )
    };
    let mut rows = Vec::new();
    if let Some(preset) = editor.saved_preset() {
        rows.push(row(
            "profile-preset".into(),
            preset_label(preset, language).into(),
            Some(tr("The instructions you chose", "Выбранные вами инструкции").into()),
            selected == Some(preset.id()),
            Action::ChooseProfile(revision, preset.id()),
        ));
    }
    rows.push(row(
        "profile-none".into(),
        tr("No profile", "Без профиля").into(),
        Some(tr("Nothing about you is added", "О вас ничего не добавляется").into()),
        selected.is_none(),
        Action::Profile(revision, ProfileAction::None),
    ));
    for (id, name, role) in editor.entries() {
        let role = role.lines().next().unwrap_or_default().trim();
        rows.push(row(
            format!("profile-{id}"),
            name.to_owned().into(),
            (!role.is_empty()).then(|| role.to_owned().into()),
            selected == Some(id),
            Action::ChooseProfile(revision, id),
        ));
    }
    if offer_new {
        rows.push(new_profile(revision, locked, language, surface, cx));
    }
    group(tr("Your profiles", "Ваши профили"))
        .note(kit::help(
            theme,
            tr(
                "Kept on this Mac as plain text. Your AI gets only the chosen one.",
                "Хранятся на этом Mac обычным текстом. ИИ получает только выбранный.",
            ),
        ))
        .list(choices(rows))
        .build(theme)
}

fn new_profile(
    revision: Uuid,
    locked: bool,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let theme = theme();
    let label = text(language, "Add a profile", "Добавить профиль");
    let action = Action::Profile(revision, ProfileAction::New);
    let locked = locked || holds(surface.question, action);
    // The plus stands where the other rows have their mark.
    let row = kit::choice_row(theme, "profile-new", Mark::Disclosure, false, locked)
        .px(px(ROW_MARGIN - ROW_INSET))
        .child(
            icon_sized(Icon::Plus, rems(1.))
                .flex_none()
                .text_color(rgb(theme.palette.accent)),
        )
        .child(kit::row_title(theme, label));
    let state = ControlState::button();
    bind(row, label, action, state, locked, surface, cx)
}

/// The parts of the chosen profile beside the words of the open one.
fn profile_parts(
    editor: &profiles::Editor,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let russian = language == MeetingLanguage::Russian;
    let tr = |english, russian| text(language, english, russian);
    let revision = editor.revision();
    let open = editor.field();
    let mut parts: Vec<_> = ProfileField::ALL
        .into_iter()
        .map(|field| {
            part(
                field.label(russian),
                open == Some(field),
                editor.filled(field),
                Action::OpenField(revision, field),
                surface,
                cx,
            )
        })
        .collect();
    let before = ProfileField::ALL
        .iter()
        .position(|field| open == Some(*field))
        .map_or(parts.len(), |at| at + 1);
    let slot = &surface.field.0;
    let state = slot.state();
    let words = div()
        .flex()
        .flex_col()
        .gap(px(space::M))
        .map(|words| match open {
            Some(field) => words
                .child(match field {
                    // A name is one line, and a long one wraps once.
                    ProfileField::Name => writing(4., false, surface, cx).flex_none(),
                    _ => writing(8., false, surface, cx),
                })
                .children(room_line(state.room, language))
                .children(
                    editor
                        .notice
                        .and_then(|notice| {
                            let typed = slot.committed_text();
                            field_problem(notice, field, typed.as_deref(), state.room, language)
                        })
                        .map(|problem| {
                            spoken(
                                kit::status_line(theme, Tone::Danger, problem),
                                problem.into(),
                                surface.accessibility,
                            )
                        }),
                ),
            None => {
                let copy = tr("Importing a copy…", "Импортируем копию…");
                words.child(spoken(
                    kit::working_line(theme, "profile-importing", copy),
                    copy.into(),
                    surface.accessibility,
                ))
            }
        });
    let name = editor
        .entries()
        .find(|(id, ..)| Some(*id) == editor.selected())
        .map(|(_, name, _)| name.to_owned());
    let tools = open.is_some().then(|| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .child(context_button(
                "profile-import",
                // A profile keeps one imported text.
                if editor.filled(ProfileField::Imported) {
                    tr("Replace imported text…", "Заменить импорт…")
                } else {
                    tr("Import from a file…", "Импорт из файла…")
                },
                Role::Secondary,
                Action::Profile(revision, ProfileAction::Import),
                surface,
                cx,
            ))
            .child(context_button(
                "profile-delete",
                tr("Delete…", "Удалить…"),
                Role::DestructiveQuiet,
                Action::Profile(revision, ProfileAction::Delete),
                surface,
                cx,
            ))
    });
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(space::M))
        .child(page::whole(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(px(space::M))
                .min_h(rems(1.75))
                .child(
                    div().flex_1().min_w(rems(8.)).child(
                        cut(1, {
                            let name = name.unwrap_or_default();
                            move || kit::heading(theme, name.clone())
                        })
                        .text_size(type_scale::heading()),
                    ),
                )
                .children(tools),
        ))
        .child(page::adaptive(move |room, _| {
            let list = |parts: Vec<Stateful<Div>>| {
                page::stack()
                    .flex_none()
                    .gap(px(space::XXS))
                    .children(parts.into_iter().map(page::block))
            };
            if room.width >= PARTS_BESIDE {
                return div()
                    .flex()
                    .gap(px(space::L))
                    .child(list(parts).w(rems(PARTS_WIDTH)))
                    .child(words.flex_1().min_w(rems(WORDS_WIDTH)));
            }
            let after = parts.split_off(before);
            page::stack()
                .gap(px(space::M))
                .child(list(parts))
                .child(words)
                .when(!after.is_empty(), |parts| parts.child(list(after)))
        }))
}

/// One part of a profile: its name, lit while it is open, and a check once
/// it holds something.
fn part(
    label: &'static str,
    selected: bool,
    filled: bool,
    action: Action,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let theme = theme();
    let p = theme.palette;
    let hover = theme.control_hover_fill();
    let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
    let row = div()
        .id(label)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::M))
        .min_h(rems(1.75))
        .px(px(space::M + space::XXS))
        .rounded(px(radius::CONTROL))
        .text_size(type_scale::body())
        .text_color(rgb(p.ink))
        .cursor_pointer()
        .tab_index(0)
        .map(|row| match selected {
            true => row
                .bg(theme.soft_fill(Tone::Accent))
                .font_weight(freely_desktop::theme::weight::NAME),
            false => row.hover(move |style| style.bg(hover)),
        })
        .when(theme.contrast, |row| {
            row.border_1()
                .border_color(rgb(if selected { p.accent_fill } else { p.outline }))
        })
        .focused(&focus)
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when(filled, |row| {
            row.child(
                icon_sized(Icon::Check, rems(0.875))
                    .flex_none()
                    .text_color(rgb(p.accent)),
            )
        });
    let state = ControlState::radio(selected);
    bind(row, label, action, state, false, surface, cx)
}

/// Asks about a delete in the place of the profile it is about.
fn delete_question(
    name: &str,
    revision: Uuid,
    language: MeetingLanguage,
    surface: ContextSurface<'_>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| text(language, english, russian);
    let title = match language {
        MeetingLanguage::English => format!("Delete “{name}”?"),
        MeetingLanguage::Russian => format!("Удалить «{name}»?"),
    };
    let body = tr(
        "Everything written in it is lost once you save. The file you imported from stays.",
        "Всё, что в нём записано, пропадёт, когда вы сохраните. Файл, из которого вы импортировали, останется.",
    );
    let words = format!("{title} {body}");
    spoken(kit::card(theme), words.into(), surface.accessibility)
        .flex_none()
        .gap(px(space::L))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::XXS))
                .child(kit::heading(theme, title))
                .child(kit::help(theme, body)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap(px(space::M))
                .child(context_button(
                    "profile-keep",
                    tr("Keep profile", "Оставить профиль"),
                    Role::Secondary,
                    Action::Profile(revision, ProfileAction::CancelDelete),
                    surface,
                    cx,
                ))
                .child(context_button(
                    "profile-confirm",
                    tr("Delete profile", "Удалить профиль"),
                    Role::Destructive,
                    Action::Profile(revision, ProfileAction::Confirm),
                    surface,
                    cx,
                )),
        )
}

/// What stops the open part from being kept, under its words. Typing
/// settles most of it.
fn field_problem(
    notice: Notice,
    field: ProfileField,
    typed: Option<&str>,
    room: TextRoom,
    language: MeetingLanguage,
) -> Option<&'static str> {
    let tr = |english, russian| text(language, english, russian);
    let blank = typed.is_some_and(|words| words.trim().is_empty());
    match notice {
        Notice::Composing => typed.is_none().then_some(tr(
            "Finish composing the text first.",
            "Сначала завершите ввод текста.",
        )),
        Notice::Invalid if room.too_long() => Some(tr(
            "Shorten the text to continue.",
            "Сократите текст, чтобы продолжить.",
        )),
        Notice::Invalid => (field == ProfileField::Name && blank).then_some(tr(
            "Give the profile a name to continue.",
            "Назовите профиль, чтобы продолжить.",
        )),
        Notice::ImportFailed => Some(tr(
            "Nothing was imported. Choose a text or Markdown file up to 128 KB.",
            "Ничего не импортировано. Выберите текстовый файл или Markdown до 128 КБ.",
        )),
        Notice::SaveFailed | Notice::Changed => None,
    }
}

/// What became of the profiles, beside Save.
fn profile_said(notice: Option<Notice>, edits: Edits, language: MeetingLanguage) -> Said {
    let words = match notice {
        Some(Notice::SaveFailed) if edits != Edits::None => text(
            language,
            "Couldn't save. Your changes are still here.",
            "Не сохранилось. Правки на месте.",
        ),
        Some(Notice::Changed) => text(
            language,
            "The saved profiles changed. Go back and open them again.",
            "Профили изменились. Вернитесь и откройте их снова.",
        ),
        _ => return edits.said(language),
    };
    Said::Tone(Tone::Danger, words.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_of_the_instructions_says_one_thing() {
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            let said = |status: &Status, edits, failed| {
                words(instructions_said(status, true, edits, failed, language))
            };
            let (none, unsaved) = (Edits::None, Edits::Unsaved);
            let unconfirmed = said(&Status::Reload(Reload::Unconfirmed), unsaved, false);
            let failed = said(&Status::Reload(Reload::Unconfirmed), unsaved, true);
            assert_ne!(unconfirmed.1, failed.1);
            assert_eq!((unconfirmed.0, failed.0), (Tone::Warning, Tone::Danger));
            assert_eq!(said(&Status::Saved, none, false).0, Tone::Success);
            assert_eq!(said(&Status::Unavailable, unsaved, false).0, Tone::Danger);

            // At rest the words are saved. The first letter changes that,
            // whatever Save said last.
            let saved = said(&Status::Editing, none, false);
            let edited = said(&Status::Editing, unsaved, false);
            assert_ne!(saved, edited);
            for status in [&Status::Editing, &Status::FinishComposition, &Status::Saved] {
                assert_eq!(said(status, unsaved, false), edited);
                let long = said(status, Edits::TooLong, false);
                assert_eq!(long.0, Tone::Danger);
                // Nothing to save until one of them is chosen.
                let unchosen = instructions_said(status, false, none, false, language);
                assert_ne!(words(unchosen).1, saved.1);
            }
            let composing = said(&Status::FinishComposition, Edits::Composing, false);
            assert_eq!(composing.0, Tone::Warning);
            assert_eq!(said(&Status::Editing, Edits::Composing, false), edited);
        }
        assert!(Edits::Unsaved.can_save() && Edits::Composing.can_save());
        assert!(!Edits::None.can_save() && !Edits::TooLong.can_save());
    }

    fn words(said: Said) -> (Tone, SharedString) {
        match said {
            Said::Tone(tone, words) => (tone, words),
            Said::Working(words) => (Tone::Neutral, words),
        }
    }

    #[test]
    fn a_profile_problem_is_told_once_where_it_can_be_fixed() {
        let english = MeetingLanguage::English;
        for notice in [
            Notice::Composing,
            Notice::Invalid,
            Notice::ImportFailed,
            Notice::SaveFailed,
            Notice::Changed,
        ] {
            let typed = (!matches!(notice, Notice::Composing)).then_some("");
            let field = field_problem(notice, ProfileField::Name, typed, TextRoom::Plenty, english);
            // Under the words or beside Save, and there is the other thing
            // that Save's place says.
            let said = words(profile_said(Some(notice), Edits::Unsaved, english));
            assert_ne!(field.is_some(), said.0 == Tone::Danger);
        }
        let problem = |typed, room| {
            let name = ProfileField::Name;
            field_problem(Notice::Invalid, name, Some(typed), room, english)
        };
        assert!(problem("  ", TextRoom::Plenty).unwrap().contains("name"));
        assert!(problem("Sales", TextRoom::Over(3))
            .unwrap()
            .contains("Shorten"));
        // A name or fewer words settle it.
        assert_eq!(problem("Sales", TextRoom::Plenty), None);
        let settled = |notice, typed| {
            field_problem(notice, ProfileField::Role, typed, TextRoom::Plenty, english)
        };
        assert_eq!(settled(Notice::Composing, Some("Sales")), None);
        assert_eq!(settled(Notice::Invalid, Some("")), None);
        // Nothing is wrong with a save that has nothing to do.
        let said = words(profile_said(Some(Notice::SaveFailed), Edits::None, english));
        assert_eq!(said, words(Edits::None.said(english)));
    }

    #[test]
    fn the_question_holds_only_the_actions_that_drop_edits() {
        let revision = Uuid::nil();
        for action in [
            Action::Close,
            Action::RestoreDefault,
            Action::OpenProfiles,
            Action::Profile(revision, ProfileAction::Save),
        ] {
            assert!(holds(true, action) && !holds(false, action));
        }
        for action in [
            Action::Save,
            Action::FocusInstructions,
            Action::Select(Preset::General),
            Action::Open,
            Action::ChooseProfile(revision, revision),
            Action::OpenField(revision, ProfileField::Role),
        ] {
            assert!(!holds(true, action));
        }
    }

    /// script/qa/journey.py presses these in a guest.
    #[test]
    fn the_guest_journey_finds_the_controls_of_the_editors() {
        let revision = Uuid::nil();
        for (action, id) in [
            (Action::Open, "freely-context-open"),
            (Action::Select(Preset::General), "freely-context-general"),
            (
                Action::FocusInstructions,
                "freely-context-focus-instructions",
            ),
            (Action::Save, "freely-context-save"),
            (Action::Close, "freely-context-back"),
            (Action::OpenProfiles, "freely-profiles-open"),
            (
                Action::Profile(revision, ProfileAction::New),
                "freely-profile-new",
            ),
            (
                Action::Profile(revision, ProfileAction::Import),
                "freely-profile-import",
            ),
            (
                Action::Profile(revision, ProfileAction::Save),
                "freely-profile-save",
            ),
            (
                Action::Profile(revision, ProfileAction::Close),
                "freely-profile-close",
            ),
        ] {
            assert_eq!(identifier(action), id);
        }
    }

    #[test]
    fn every_part_of_a_profile_has_its_own_identifier() {
        let mut ids: Vec<_> = ProfileField::ALL
            .into_iter()
            .map(|field| identifier(Action::OpenField(Uuid::nil(), field)))
            .collect();
        assert_eq!(ids[2], "freely-profile-field-professional-background");
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ProfileField::ALL.len());
    }
}
