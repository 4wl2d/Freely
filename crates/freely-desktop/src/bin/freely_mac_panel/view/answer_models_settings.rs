use super::settings_pages::{
    caution, group, labelled, labelled_from, page, row, setting, settings_button, settings_segment,
    switch_note, switch_row, Group, ROW_INSET, ROW_MARGIN,
};
use super::PanelView;
use crate::appearance::theme;
use crate::native::meeting_accessibility::{ControlState, Frame, Target};
use crate::preparation::{self, providers, saved_connection, saved_editor, sharing};
use crate::settings_window::{AnswerSettingsEditor, SettingsControl, SettingsSection};
use crate::view::local_answers::profile_name;
use crate::view::text;
use crate::Message;
use freely_core::AnswerStyle;
use freely_desktop::answer_preferences::{
    about_words, approximate_words, reasoning_label, style_label, Action, Choice, Options,
    RATE_STEP, REASONING_LEVELS,
};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role};
use freely_desktop::page as pages;
use freely_desktop::page::joined;
use freely_desktop::theme::{space, Tone};
use freely_mac_host::protocol::{AnswerRouteSelection, LanguageSaveError, MeetingLanguage};
use freely_storage::{local_answer_origin, DesktopSettings, DesktopSettingsStore};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, SharedString, Stateful, WindowId};
use uuid::Uuid;

pub(crate) struct SavedOptions {
    pub(crate) revision: Uuid,
    value: Options,
}

impl SavedOptions {
    fn store() -> Option<DesktopSettingsStore> {
        if !freely_mac_host::local::DESKTOP_RELEASE {
            return None;
        }
        freely_mac_host::local::application_directory()
            .ok()
            .map(DesktopSettingsStore::new)
    }

    pub(crate) fn load(route: &AnswerRouteSelection) -> Option<Self> {
        let saved = Self::store()?.read_existing().ok()?;
        (AnswerRouteSelection::from_settings(&saved) == *route).then(|| Self {
            revision: Uuid::new_v4(),
            value: Options::new(&saved),
        })
    }

    pub(crate) fn edit(&self, action: Action) -> Option<Self> {
        self.write(|value, saved| value.apply(action, saved))
    }

    /// Whether a direct pick would change the saved value.
    pub(crate) fn allows_choice(&self, choice: Choice) -> bool {
        self.value.allows_choice(choice)
    }

    /// Save a value picked directly in the form.
    pub(crate) fn choose(&self, choice: Choice) -> Option<Self> {
        self.write(|value, saved| value.choose(choice, saved))
    }

    fn write(
        &self,
        change: impl FnOnce(
            &Options,
            &mut DesktopSettings,
        ) -> Result<(), freely_storage::PreferencesError>,
    ) -> Option<Self> {
        let store = Self::store()?;
        let mut writer = store.open_writer().ok()?;
        let mut saved = store.read_existing().ok()?;
        change(&self.value, &mut saved).ok()?;
        writer.save(&saved).ok()?;
        Some(Self {
            revision: Uuid::new_v4(),
            value: Options::new(&saved),
        })
    }
}

/// The saved Desktop settings, read directly in release builds.
pub(crate) fn read_saved_settings() -> Option<DesktopSettings> {
    SavedOptions::store()?.read_existing().ok()
}

/// Writes one preference straight to the saved settings, under the same
/// writer lock the host uses, and confirms it by reading it back. Only for
/// choices made while no meeting runs: the host pins the settings revision
/// at Start, and before then it reads and updates single fields under this
/// lock, so a direct write cannot undo another save. `change` returns
/// false when the value is already saved. Returns whether the value is
/// saved now. Unit tests never touch the real settings file.
fn save_preference(
    change: impl FnOnce(&mut DesktopSettings) -> bool,
    saved: impl FnOnce(&DesktopSettings) -> bool,
) -> bool {
    if cfg!(test) {
        return false;
    }
    let Some(store) = SavedOptions::store() else {
        return false;
    };
    let Ok(mut writer) = store.open_writer() else {
        return false;
    };
    let Ok(mut settings) = store.read_existing() else {
        return false;
    };
    if change(&mut settings) && writer.save(&settings).is_err() {
        return false;
    }
    drop(writer);
    store.read_existing().is_ok_and(|settings| saved(&settings))
}

/// Saves the interface language chosen before a meeting, so quitting
/// Freely keeps it. The next Start saves it as well.
pub(crate) fn save_interface_language(language: MeetingLanguage) -> bool {
    let value = match language {
        MeetingLanguage::English => freely_storage::InterfaceLanguage::English,
        MeetingLanguage::Russian => freely_storage::InterfaceLanguage::Russian,
    };
    save_preference(
        |settings| {
            let changed = settings.interface_language != value;
            settings.interface_language = value;
            changed
        },
        |settings| settings.interface_language == value,
    )
}

/// Saves the Whisper speech language chosen for the next meeting with a
/// local model. The next Start saves it as well.
pub(crate) fn save_speech_language(language: freely_mac_host::protocol::WhisperLanguage) -> bool {
    let value = language.preference();
    save_preference(
        |settings| {
            let audio = &mut settings.preferences.audio;
            let changed = audio.speech_language != value;
            audio.speech_language = value.into();
            changed
        },
        |settings| settings.preferences.audio.speech_language == value,
    )
}

fn option_target(action: Action) -> Target {
    match action {
        Action::LowerRate => Target::AnswerOptionLowerRate,
        Action::RaiseRate => Target::AnswerOptionRaiseRate,
        Action::EnableAutomatic => Target::AnswerOptionEnableAutomatic,
        Action::DisableAutomatic => Target::AnswerOptionDisableAutomatic,
        Action::EnableMicrophone => Target::AnswerOptionEnableMicrophone,
        Action::DisableMicrophone => Target::AnswerOptionDisableMicrophone,
        Action::EnableSpeculation => Target::AnswerOptionEnableSpeculation,
        Action::DisableSpeculation => Target::AnswerOptionDisableSpeculation,
        Action::LowerNormal => Target::AnswerOptionLowerNormal,
        Action::RaiseNormal => Target::AnswerOptionRaiseNormal,
        Action::LowerDetailed => Target::AnswerOptionLowerDetailed,
        Action::RaiseDetailed => Target::AnswerOptionRaiseDetailed,
    }
}

/// A switch's single node: always the Enable target, reading on or off, and
/// the action a press takes. The Disable target is never painted, so the
/// switch never reads twice.
fn switch_node(on: bool, enable: Action, disable: Action) -> (Target, Action, ControlState) {
    (
        option_target(enable),
        if on { disable } else { enable },
        ControlState::check(on),
    )
}

/// The answer options as labelled form rows. Every value is shown beside its
/// control, and billing notes sit next to the switches they concern.
fn render_options(
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let language = view.settings_language();
    let russian = language == MeetingLanguage::Russian;
    let tr = |english, russian| text(language, english, russian);
    let surface = view.settings.as_ref();
    let saved = surface.and_then(|surface| surface.answer_options.as_ref());
    let section = group(tr("How answers behave", "Как ведут себя ответы"));
    let Some(saved) = saved else {
        let failed = surface.is_some_and(|surface| surface.answer_options_failed);
        let status = if failed {
            tr(
                "Could not load or save the answer options. Reload to see the saved values.",
                "Не удалось загрузить или сохранить параметры ответов. Загрузите сохранённые значения снова.",
            )
        } else {
            tr(
                "Answer options load when Settings opens on this page.",
                "Параметры ответов загружаются при открытии этой страницы.",
            )
        };
        return section
            .row(
                row().child(labelled(
                    div()
                        .relative()
                        .child(if failed {
                            kit::status_line(theme, Tone::Danger, status)
                        } else {
                            kit::help(theme, status)
                        })
                        .when_some(accessibility, |line, frame| {
                            line.child(frame.marker(
                                Target::AnswerOptionsStatus,
                                status.into(),
                                Some(status.into()),
                            ))
                        }),
                    settings_button(
                        "settings-reload-answer-options",
                        tr("Refresh", "Обновить"),
                        Role::Secondary,
                        Some(Icon::Refresh),
                        view.can_edit_answer_models(id)
                            .then_some(SettingsControl::Select(id, SettingsSection::AnswerModels)),
                        Target::SettingsReloadAnswerOptions,
                        accessibility,
                        cx,
                    ),
                )),
            )
            .build(theme);
    };
    let options = &saved.value;
    let enabled = view.can_edit_answer_models(id);
    let revision = saved.revision;
    let edit = |action: Action| {
        (enabled && options.allows(action))
            .then_some(SettingsControl::EditAnswerOption(id, revision, action))
    };
    let choose = |choice: Choice| {
        (enabled && options.allows_choice(choice))
            .then_some(SettingsControl::ChooseAnswerOption(id, revision, choice))
    };
    let summary = options.summary(russian);
    let applies = options.destination().map_or_else(
        || {
            tr(
                "Applies from the next meeting.",
                "Применяется со следующей встречи.",
            )
            .to_owned()
        },
        |destination| {
            format!(
                "{} {} · {destination}",
                tr(
                    "Applies from the next meeting.",
                    "Применяется со следующей встречи."
                ),
                tr("Recipient", "Получатель"),
            )
        },
    );
    let segment = |element: String, label: String, selected: bool, choice: Choice| {
        let action = choose(choice);
        // VoiceOver reads every option, its size for answer lengths, and
        // which one is in use. Pressing the current value does nothing.
        let size = match choice {
            Choice::NormalCap(cap) | Choice::DetailedCap(cap) => {
                format!(" · {}", about_words(cap, russian))
            }
            Choice::Style(_) | Choice::Reasoning(_) => String::new(),
        };
        // The selection is read from the radio state, not from the name.
        let spoken = format!("{label}{size}");
        settings_segment(
            SharedString::from(element.clone()),
            label,
            selected,
            action,
            cx,
        )
        .when_some(accessibility, |segment, frame| {
            segment.child(frame.choice_marker_with_state(
                format!("freely-{element}"),
                spoken,
                SettingsControl::ChooseAnswerOption(id, revision, choice),
                ControlState::radio(selected).enabled((selected && enabled) || action.is_some()),
            ))
        })
    };
    // `note` is what the switch sends or costs, under it in the same row.
    let switch = |element: &'static str,
                  label: &'static str,
                  on: bool,
                  enable: Action,
                  disable: Action,
                  note: Option<Div>| {
        let (target, action, state) = switch_node(on, enable, disable);
        let control = edit(action);
        let switch = switch_row(theme, element, label, None, on, control.is_some())
            .when_some(control, |switch, control| {
                switch.on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(Message::Settings(control));
                }))
            })
            // One node per switch, named by its visible label, that reads
            // on or off. The action it would take is its help.
            .when_some(accessibility, |switch, frame| {
                switch.child(frame.settings_state_marker(
                    target,
                    label.to_owned(),
                    Some(action.label(russian)),
                    control,
                    state,
                ))
            });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(switch)
            .children(note.map(switch_note))
    };
    let stepper = {
        let lower = edit(Action::LowerRate);
        let raise = edit(Action::RaiseRate);
        let step_button = |action: Action, glyph: Icon, control: Option<SettingsControl>| {
            kit::icon_button(
                if action == Action::LowerRate {
                    "answer-rate-lower"
                } else {
                    "answer-rate-raise"
                },
                glyph,
            )
            .role(Role::Secondary)
            .disabled(control.is_none())
            .build(theme)
            .relative()
            .tooltip(kit::tooltip(theme, action.label(russian)))
            .when_some(control, |button, control| {
                button.on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(Message::Settings(control));
                }))
            })
            .when_some(accessibility, |button, frame| {
                button.child(frame.settings_marker(
                    option_target(action),
                    action.label(russian),
                    control,
                ))
            })
        };
        div()
            .flex()
            .items_center()
            .gap(px(space::M))
            .child(step_button(Action::LowerRate, Icon::Minus, lower))
            .child(
                div()
                    .min_w(rems(2.5))
                    .text_center()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(options.requests_per_minute().to_string()),
            )
            .child(step_button(Action::RaiseRate, Icon::Plus, raise))
    };
    // The one reason the controls below are locked comes before the rest.
    // The recipient stands in the connection above; VoiceOver reads it here.
    let lead = if enabled {
        tr(
            "Applies from the next meeting.",
            "Применяется со следующей встречи.",
        )
    } else {
        tr(
            "Options are locked while Freely saves or a meeting runs.",
            "Параметры недоступны, пока Freely сохраняет изменения или идёт встреча.",
        )
    };
    let mut section = section
        .note(
            kit::help(theme, lead)
                .relative()
                .when_some(accessibility, |line, frame| {
                    line.child(frame.marker(
                        Target::AnswerOptionsStatus,
                        applies.clone(),
                        Some(summary.clone()),
                    ))
                }),
        )
        .row(setting(
            theme,
            tr("Answer style", "Стиль ответа"),
            None,
            kit::segmented(theme).flex_wrap().children(
                AnswerStyle::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, style)| {
                        segment(
                            format!("answer-style-{index}"),
                            style_label(style, russian).to_owned(),
                            style == options.style(),
                            Choice::Style(style),
                        )
                    }),
            ),
        ))
        .row(setting(
            theme,
            tr("Requests per minute", "Запросов в минуту"),
            Some(
                format!(
                    "{} {}",
                    tr("At most. Changes in steps of", "Не больше. Меняется шагом"),
                    RATE_STEP
                )
                .into(),
            ),
            stepper,
        ));
    if let Some((normal, detailed)) = options.token_caps() {
        for (detailed_cap, current, title, prefix) in [
            (
                false,
                normal,
                tr("Normal answer length", "Длина обычного ответа"),
                "answer-normal-cap",
            ),
            (
                true,
                detailed,
                tr("Detailed answer length", "Длина подробного ответа"),
                "answer-detailed-cap",
            ),
        ] {
            let choices = options.cap_choices(detailed_cap);
            section = section.row(setting(
                theme,
                title,
                Some(
                    format!(
                        "{} {} {}",
                        tr("About", "Около"),
                        approximate_words(current),
                        tr(
                            "words. The connection sets the limit.",
                            "слов. Предел задаёт подключение."
                        )
                    )
                    .into(),
                ),
                kit::segmented(theme)
                    .flex_wrap()
                    .children(choices.into_iter().map(|cap| {
                        let choice = if detailed_cap {
                            Choice::DetailedCap(cap)
                        } else {
                            Choice::NormalCap(cap)
                        };
                        segment(
                            format!("{prefix}-{cap}"),
                            options.length_name(cap, detailed_cap, russian),
                            cap == current,
                            choice,
                        )
                    })),
            ));
        }
    }
    if let Some(reasoning) = options.reasoning() {
        section = section.row(setting(
            theme,
            tr("Reasoning", "Рассуждения"),
            Some(
                tr(
                    "How long xAI thinks before it answers.",
                    "Сколько xAI думает перед ответом.",
                )
                .into(),
            ),
            kit::segmented(theme).flex_wrap().children(
                REASONING_LEVELS
                    .into_iter()
                    .enumerate()
                    .map(|(index, level)| {
                        segment(
                            format!("answer-reasoning-{index}"),
                            reasoning_label(level, russian).to_owned(),
                            level == reasoning,
                            Choice::Reasoning(level),
                        )
                    }),
            ),
        ));
    }
    // Why the switch waits, or what it sends and costs once it is on.
    let automatic_note = if options.destination().is_none() {
        Some(caution(
            theme,
            Tone::Neutral,
            tr(
                "Connect an AI to use these options.",
                "Подключите ИИ, чтобы использовать эти параметры.",
            ),
        ))
    } else if !options.automatic_supported() {
        Some(caution(
            theme,
            Tone::Neutral,
            tr(
                "This connection answers only when you ask.",
                "Это подключение отвечает только по запросу.",
            ),
        ))
    } else {
        options
            .automatic_disclosure(russian)
            .map(|disclosure| caution(theme, kit::switch_tone(options.automatic()), disclosure))
    };
    section = section.row(switch(
        "answer-automatic",
        tr(
            "Automatic answers and summaries",
            "Автоматические ответы и итоги",
        ),
        options.automatic(),
        Action::EnableAutomatic,
        Action::DisableAutomatic,
        automatic_note,
    ));
    if options.automatic() {
        section = section
            .row(switch(
                "answer-microphone",
                tr(
                    "Microphone can trigger answers",
                    "Запуск ответов от микрофона",
                ),
                options.microphone(),
                Action::EnableMicrophone,
                Action::DisableMicrophone,
                None,
            ))
            .row(switch(
                "answer-speculation",
                tr(
                    "Early requests on partial speech",
                    "Ранние запросы до конца фразы",
                ),
                options.speculative(),
                Action::EnableSpeculation,
                Action::DisableSpeculation,
                Some(caution(
                    theme,
                    kit::switch_tone(options.speculative()),
                    options.speculation_disclosure(russian),
                )),
            ));
    }
    section.build(theme)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AnswerLanguageControl {
    pub(crate) window: WindowId,
    pub(crate) selected: MeetingLanguage,
    revision: u64,
}

#[derive(Default)]
pub(crate) struct AnswerLanguageSettings {
    saved: Option<String>,
    pending: Option<u64>,
    error: Option<LanguageSaveError>,
    revision: u64,
}

impl AnswerLanguageSettings {
    pub(super) fn recover(&mut self, saved: Option<&str>) {
        if self.error == Some(LanguageSaveError::ReloadRequired) {
            self.saved = saved.map(str::to_owned);
            self.error = None;
            self.renew_controls();
        }
    }

    pub(crate) fn new(saved: Option<String>) -> Self {
        Self {
            saved,
            ..Self::default()
        }
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.pending.is_some()
    }

    /// Only a fresh read of the saved settings settles the last save.
    pub(crate) fn needs_reload(&self) -> bool {
        self.error == Some(LanguageSaveError::ReloadRequired)
    }

    pub(crate) fn renew_controls(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn control(
        &self,
        window: WindowId,
        selected: MeetingLanguage,
    ) -> Option<AnswerLanguageControl> {
        let saved = self.saved.as_deref()?;
        (!self.is_saving()
            && saved != selected.answer_preference()
            && self.error != Some(LanguageSaveError::ReloadRequired))
        .then_some(AnswerLanguageControl {
            window,
            selected,
            revision: self.revision,
        })
    }

    pub(crate) fn begin(&mut self, control: AnswerLanguageControl) -> Option<(u64, String)> {
        if self.control(control.window, control.selected) != Some(control) {
            return None;
        }
        let expected = self.saved.clone()?;
        self.renew_controls();
        self.pending = Some(self.revision);
        self.error = None;
        Some((self.revision, expected))
    }

    pub(crate) fn finish(
        &mut self,
        request_id: u64,
        result: Result<MeetingLanguage, LanguageSaveError>,
    ) -> bool {
        if self.pending != Some(request_id) {
            return false;
        }
        self.pending = None;
        self.error = result.err();
        if let Ok(selected) = result {
            self.saved = Some(selected.answer_preference().into());
        }
        true
    }
}

/// The nodes and element of the row that connects one AI.
fn connect_nodes(editor: AnswerSettingsEditor) -> (Target, Target, &'static str) {
    use AnswerSettingsEditor::*;
    match editor {
        ChatGpt => (
            Target::SettingsChatGptSummary,
            Target::SettingsChatGptOpen,
            "settings-open-chatgpt",
        ),
        Api => (
            Target::SettingsApiAnswerSummary,
            Target::SettingsApiAnswerOpen,
            "settings-open-api-answer",
        ),
        GrokBuild => (
            Target::SettingsGrokBuildSummary,
            Target::SettingsGrokBuildOpen,
            "settings-open-grok-build",
        ),
        Local => (
            Target::SettingsLocalAnswerSummary,
            Target::SettingsLocalAnswerOpen,
            "settings-open-local-answer",
        ),
        Custom => (
            Target::SettingsCustomAnswerSummary,
            Target::SettingsCustomAnswerOpen,
            "settings-open-custom-answer",
        ),
    }
}

pub(super) fn render(
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    page(
        SettingsSection::AnswerModels,
        view.settings_language(),
        "settings-answer-models-content",
    )
    .child(connections(view, id, accessibility, cx))
    .child(render_options(view, id, accessibility, cx))
    .child(
        Group::untitled()
            .row(render_answer_language(view, id, false, accessibility, cx))
            .build(theme()),
    )
}

/// Who answers now, and every other way to connect an AI behind one row.
fn connections(
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let language = view.settings_language();
    let tr = |english, russian| text(language, english, russian);
    let reload = view.answer_settings_require_reload();
    let denied = view.answer_access_denied();
    let used = (!reload)
        .then(|| saved_editor(&view.answer_route_selection()).zip(saved_connection(view)))
        .flatten();
    let (tone, status) = if reload {
        (Tone::Warning, view.reload_copy(language).to_owned())
    } else if denied {
        (
            Tone::Danger,
            preparation::reconnect_guidance(language).to_owned(),
        )
    } else if let Some((_, connection)) = &used {
        (Tone::Neutral, sharing(Some(connection), language))
    } else {
        (
            Tone::Neutral,
            tr(
                "No AI is connected, so meetings only have a transcript.",
                "ИИ не подключён, поэтому на встречах будет только транскрипт.",
            )
            .to_owned(),
        )
    };
    let line = if tone == Tone::Neutral {
        kit::help(theme, status.clone())
    } else {
        kit::status_line(theme, tone, status.clone())
    };
    let mut connections = group(tr("Connection", "Подключение")).row(
        row().child(line).when_some(accessibility, |row, frame| {
            row.child(frame.marker(Target::SettingsAnswerStatus, status, None))
        }),
    );
    let enabled = view.can_edit_answer_models(id);
    let open = |editor| enabled.then_some(SettingsControl::OpenAnswerEditor(id, editor));
    let ways = providers(language);
    let settled = used.as_ref().map(|(editor, _)| *editor);
    if let Some((editor, connection)) = &used {
        // The state is said in words, so it never depends on colour.
        let (tone, state) = if denied {
            (Tone::Warning, tr("Needs reconnect", "Нужно переподключить"))
        } else {
            (Tone::Success, tr("In use", "Используется"))
        };
        let recipient = connection.recipient();
        let glyph = ways
            .iter()
            .find_map(|way| (way.editor == *editor).then_some(way.glyph));
        let words = named_row(
            glyph.unwrap_or(Icon::Cloud),
            theme.palette.accent,
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(space::M))
                .gap_y(px(space::XXS))
                .child(kit::row_title(theme, connection.model.clone()))
                .child(kit::chip(theme, tone, state)),
            recipient.clone(),
        )
        .when_some(accessibility, |words, frame| {
            words.child(frame.marker(
                Target::SettingsAnswerInUse,
                connection.model.clone(),
                Some(format!("{}\n{recipient}\n{state}", connection.model)),
            ))
        });
        connections = connections.row(row().child(labelled_from(
            16.,
            words,
            settings_button(
                "settings-change-connection",
                // The same words as in the guide and on Prepare.
                tr("Change connection", "Изменить подключение"),
                Role::Secondary,
                None,
                open(*editor),
                Target::SettingsAnswerChange,
                accessibility,
                cx,
            ),
        )));
    }
    let expanded = view
        .settings
        .as_ref()
        .is_some_and(|settings| settings.more_connections);
    if settled.is_some() {
        connections = connections.row(
            more_connections(view, id, expanded, accessibility, cx).when(expanded, |more| {
                more.child(kit::help(
                    theme,
                    tr(
                        "Another AI replaces the one in use. You connect it in the Freely panel.",
                        "Другой ИИ заменит нынешний. Подключается он в панели Freely.",
                    ),
                ))
            }),
        );
    }
    for way in ways
        .into_iter()
        .filter(|way| settled.is_none() || (expanded && settled != Some(way.editor)))
    {
        let (summary, button, element) = connect_nodes(way.editor);
        let words = named_row(
            way.glyph,
            theme.palette.muted,
            kit::row_title(theme, way.title),
            way.detail,
        )
        .when_some(accessibility, |words, frame| {
            words.child(frame.marker(
                summary,
                way.title.into(),
                Some(format!("{}\n{}", way.title, way.detail)),
            ))
        });
        connections = connections.row(row().child(labelled_from(
            16.,
            words,
            settings_button(
                element,
                tr("Connect", "Подключить"),
                Role::Secondary,
                None,
                open(way.editor),
                button,
                accessibility,
                cx,
            ),
        )));
    }
    // Disconnect comes after every connection, as VoiceOver reads it.
    if let Some((editor, connection)) = used {
        let asked = view.settings.as_ref().and_then(|shown| shown.disconnect);
        connections = connections.row(if asked == Some(editor) {
            disconnect_confirmation(
                editor,
                &connection.model,
                language,
                id,
                enabled,
                accessibility,
                cx,
            )
        } else {
            setting(
                theme,
                tr("Meet without AI answers", "Встречи без ответов ИИ"),
                Some(
                    tr(
                        "Freely then writes the transcript only.",
                        "Freely будет вести только расшифровку.",
                    )
                    .into(),
                ),
                settings_button(
                    "settings-answer-disconnect",
                    tr("Disconnect…", "Отключить…"),
                    Role::DestructiveQuiet,
                    None,
                    enabled.then_some(SettingsControl::ConfirmDisconnect(id, Some(editor))),
                    Target::SettingsAnswerDisconnect,
                    accessibility,
                    cx,
                ),
            )
        });
    }
    connections.build(theme)
}

/// A mark, a name and a quiet line under it.
fn named_row(glyph: Icon, tint: u32, name: Div, detail: impl Into<SharedString>) -> Div {
    div()
        .relative()
        .flex()
        .items_start()
        .gap(px(space::L))
        .child(
            icon_sized(glyph, rems(1.125))
                .mt(rems(0.125))
                .text_color(rgb(tint)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(space::XXS))
                .child(name)
                .child(kit::row_detail(theme(), detail)),
        )
}

/// The row that unfolds the other ways to connect, in the words of Prepare.
fn more_connections(
    view: &PanelView,
    id: WindowId,
    expanded: bool,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let label = text(
        view.settings_language(),
        "Connect another AI",
        "Подключить другой ИИ",
    );
    let action = SettingsControl::ToggleConnections(id);
    // The row brings its own margin, so its words line up with the others.
    let unfolds = kit::choice_row(
        theme,
        "settings-more-connections",
        Mark::Disclosure,
        false,
        false,
    )
    .relative()
    .mx(px(ROW_INSET - ROW_MARGIN))
    .child(
        icon_sized(
            if expanded {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            },
            rems(1.),
        )
        .flex_none()
        .text_color(rgb(theme.palette.muted)),
    )
    .child(kit::row_text(theme, label, None::<SharedString>))
    .on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::Settings(action));
    }))
    .when_some(accessibility, |unfolds, frame| {
        unfolds.child(frame.settings_state_marker(
            Target::SettingsMoreConnections,
            label.into(),
            None,
            Some(action),
            ControlState::disclosure(expanded),
        ))
    });
    row().py(px(space::XS)).child(unfolds)
}

/// The inline Disconnect confirmation: what goes, and what Freely uses after.
#[allow(clippy::too_many_arguments)]
fn disconnect_confirmation(
    editor: AnswerSettingsEditor,
    what: &str,
    language: MeetingLanguage,
    id: WindowId,
    enabled: bool,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    // Settings cannot disconnect by itself: the panel asks and removes the
    // saved connection, so this says exactly where that happens.
    let title = tr(
        "Disconnect in the Freely panel",
        "Отключите в панели Freely",
    );
    let body = match language {
        MeetingLanguage::English => format!("Open {what} in the Freely panel and choose Disconnect there. After that, meetings only have a transcript until you connect another AI."),
        MeetingLanguage::Russian => format!("Откройте {what} в панели Freely и выберите «Отключить». После этого на встречах будет только транскрипт, пока вы не подключите другой ИИ."),
    };
    let theme = theme();
    row()
        .child(pages::whole(
            div()
                .relative()
                .flex()
                .items_start()
                .gap(px(space::L))
                .when_some(accessibility, |question, frame| {
                    question.child(frame.marker(
                        Target::SettingsAnswerDisconnectQuestion,
                        title.into(),
                        Some(joined(title, &body)),
                    ))
                })
                .child(
                    icon_sized(Icon::Warning, rems(1.125))
                        .mt(rems(0.125))
                        .text_color(rgb(theme.palette.tone(Tone::Warning))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        // Sized from its words, not from nothing: a paragraph
                        // in a shared width reserves a one-word column.
                        .flex_auto()
                        .min_w_0()
                        .gap(px(space::XXS))
                        .child(kit::row_title(theme, title))
                        .child(kit::help(theme, body)),
                ),
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(space::M))
                .child(pages::whole(settings_button(
                    "settings-answer-confirm-disconnect",
                    tr("Open the connection", "Открыть подключение"),
                    Role::Secondary,
                    Some(Icon::External),
                    enabled.then_some(SettingsControl::OpenAnswerEditor(id, editor)),
                    Target::SettingsAnswerConfirmDisconnect,
                    accessibility,
                    cx,
                )))
                .child(pages::whole(settings_button(
                    "settings-answer-cancel-disconnect",
                    tr("Cancel", "Отмена"),
                    Role::Quiet,
                    None,
                    Some(SettingsControl::ConfirmDisconnect(id, None)),
                    Target::SettingsAnswerCancelDisconnect,
                    accessibility,
                    cx,
                ))),
        )
}

pub(super) fn render_answer_language(
    view: &PanelView,
    id: WindowId,
    next_meeting: bool,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let theme = theme();
    let tr = |english, russian| text(view.settings_language(), english, russian);
    let state = &view.answer_language;
    let saved = state.saved.as_deref();
    let tone = match state.error {
        Some(LanguageSaveError::ReloadRequired) => Tone::Warning,
        Some(_) => Tone::Danger,
        None if saved.is_none() => Tone::Warning,
        None => Tone::Neutral,
    };
    let status: String = if state.is_saving() {
        tr("Saving answer language…", "Сохраняем язык ответов…").into()
    } else {
        match state.error {
            Some(LanguageSaveError::ReloadRequired) => {
                view.reload_copy(view.settings_language()).into()
            }
            Some(LanguageSaveError::Busy | LanguageSaveError::SaveFailed) => tr(
                "Could not save the answer language. Try again.",
                "Не удалось сохранить язык ответов. Повторите попытку.",
            )
            .into(),
            None => match saved {
                Some(value) => {
                    let language = match value {
                        "English" => tr("English", "Английский"),
                        "Russian" => tr("Russian", "Русский"),
                        _ => value,
                    };
                    format!(
                        "{} · {language}",
                        if next_meeting {
                            tr("Saved answer language", "Сохранённый язык ответов")
                        } else {
                            tr("Current answer language", "Текущий язык ответов")
                        }
                    )
                }
                None => tr(
                    "The saved answer language is unavailable.",
                    "Сохранённый язык ответов недоступен.",
                )
                .into(),
            },
        }
    };
    let choices = [
        (
            MeetingLanguage::English,
            "settings-answer-language-en",
            Target::SettingsAnswerLanguageEnglish,
            tr("English", "Английский"),
        ),
        (
            MeetingLanguage::Russian,
            "settings-answer-language-ru",
            Target::SettingsAnswerLanguageRussian,
            tr("Russian", "Русский"),
        ),
    ];
    // The chosen segment shows the saved language. The status is drawn only
    // when it says more: a save, a problem or a language not offered here.
    // VoiceOver always has it on the label.
    let offered = choices
        .iter()
        .any(|(choice, ..)| saved == Some(choice.answer_preference()));
    let visible = state.is_saving() || state.error.is_some() || !offered;
    let title = tr("Answer language", "Язык ответов");
    let label = kit::row_text(theme, title, None::<SharedString>)
        .relative()
        .when_some(accessibility, |label, frame| {
            label.child(frame.marker(
                Target::SettingsAnswerLanguageStatus,
                status.clone(),
                Some(status.clone()),
            ))
        });
    // The group is available when any language can be chosen now; the
    // current one then reads selected, not dimmed.
    let available = choices
        .iter()
        .any(|(choice, ..)| view.answer_language_control(id, *choice).is_some());
    let segments = kit::segmented(theme)
        .flex_wrap()
        .children(choices.into_iter().map(|(choice, element, target, label)| {
            let selected = saved == Some(choice.answer_preference());
            let action = view
                .answer_language_control(id, choice)
                .filter(|_| !selected)
                .map(SettingsControl::ChooseAnswerLanguage);
            settings_segment(element, label, selected, action, cx).when_some(
                accessibility,
                |segment, frame| {
                    segment.child(frame.settings_state_marker(
                        target,
                        format!("{title} · {label}"),
                        None,
                        action,
                        ControlState::option(selected, available),
                    ))
                },
            )
        }));
    row().child(labelled(label, segments)).when(visible, |row| {
        row.child(if state.is_saving() {
            kit::working_line(theme, "answer-language-saving", status)
        } else {
            kit::status_line(theme, tone, status)
        })
    })
}

pub(super) fn saved_details(
    editor: AnswerSettingsEditor,
    route: &AnswerRouteSelection,
    language: MeetingLanguage,
) -> Option<String> {
    let tr = |english, russian| text(language, english, russian);
    let (model, recipient) = match editor {
        AnswerSettingsEditor::Local => {
            let selected = route.local_answer.as_ref()?;
            let origin = local_answer_origin(&selected.endpoint)?;
            (
                selected.model.as_str(),
                format!(
                    "{} · {}",
                    profile_name(selected.profile),
                    origin.origin().ascii_serialization()
                ),
            )
        }
        AnswerSettingsEditor::Api => {
            let selected = route.api_answer.as_ref()?;
            (selected.model.as_str(), selected.provider.label().into())
        }
        AnswerSettingsEditor::Custom => {
            let selected = route.custom_answer.as_ref()?;
            let base = selected.endpoint.parsed_base()?;
            // A custom server path can contain an operator-specific routing value.
            (selected.model.as_str(), base.origin().ascii_serialization())
        }
        AnswerSettingsEditor::ChatGpt => {
            let selected = route.chatgpt_answer.as_ref()?;
            (
                selected.model_slug.as_str(),
                format!(
                    "OpenAI · {} {}",
                    tr("saved account", "сохранённый аккаунт"),
                    selected
                        .account_id
                        .to_string()
                        .chars()
                        .take(8)
                        .collect::<String>()
                ),
            )
        }
        AnswerSettingsEditor::GrokBuild => {
            let selected = route.grok_build_answer.as_ref()?;
            (selected.model.as_str(), "Grok Build".into())
        }
    };
    Some(format!(
        "{} · {model}\n{} · {recipient}",
        tr("Selected model", "Выбранная модель"),
        tr("Recipient", "Получатель"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_answer_switch_publishes_one_check_box_node() {
        use crate::native::meeting_accessibility::ControlState;
        for (enable, disable) in [
            (Action::EnableAutomatic, Action::DisableAutomatic),
            (Action::EnableMicrophone, Action::DisableMicrophone),
            (Action::EnableSpeculation, Action::DisableSpeculation),
        ] {
            for on in [false, true] {
                let (target, action, state) = switch_node(on, enable, disable);
                // The same node whether on or off, never the Disable one.
                assert_eq!(target as usize, option_target(enable) as usize);
                assert_ne!(target as usize, option_target(disable) as usize);
                assert_eq!(state, ControlState::check(on));
                assert_eq!(action, if on { disable } else { enable });
            }
        }
    }

    #[test]
    fn answer_language_controls_wait_for_the_owned_request_and_retire_old_actions() {
        let window = WindowId::from(1);
        let mut state = AnswerLanguageSettings::new(Some("German".into()));
        let stale = state.control(window, MeetingLanguage::Russian).unwrap();
        assert_ne!(
            state.control(WindowId::from(2), MeetingLanguage::Russian),
            Some(stale)
        );

        state.renew_controls();
        assert!(state.begin(stale).is_none());
        let choice = state.control(window, MeetingLanguage::Russian).unwrap();
        let (request, expected) = state.begin(choice).unwrap();
        assert_eq!(expected, "German");
        assert!(state.control(window, MeetingLanguage::English).is_none());
        assert!(!state.finish(request + 1, Ok(MeetingLanguage::English)));
        assert_eq!(state.saved.as_deref(), Some("German"));
        assert!(state.finish(request, Ok(MeetingLanguage::Russian)));
        assert_eq!(state.saved.as_deref(), Some("Russian"));
        assert!(state.control(window, MeetingLanguage::Russian).is_none());
        assert!(state.control(window, MeetingLanguage::English).is_some());
    }
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, CustomAnswerAuth, CustomAnswerEndpoint,
        CustomAnswerSettings, DesktopSettings,
    };

    #[test]
    fn summaries_use_the_selected_model_and_omit_key_ids_and_custom_paths() {
        let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "gpt-exact".into());
        let credential_id = api.credential_id.to_string();
        let mut route = AnswerRouteSelection::from_settings(&DesktopSettings::default());
        route.api_answer = Some(api);
        let summary = saved_details(AnswerSettingsEditor::Api, &route, MeetingLanguage::English)
            .expect("saved API model");
        assert_eq!(summary, "Selected model · gpt-exact\nRecipient · OpenAI");
        assert!(!summary.contains(&credential_id));

        route.api_answer = None;
        assert!(
            saved_details(AnswerSettingsEditor::Api, &route, MeetingLanguage::English).is_none()
        );
        let endpoint = CustomAnswerEndpoint::new(
            "https://answers.example.test/private-routing/v1",
            CustomAnswerAuth::new_api_key(),
        )
        .unwrap();
        route.custom_answer =
            Some(CustomAnswerSettings::new(endpoint, "Vendor/Exact-ID".into()).unwrap());
        let summary = saved_details(
            AnswerSettingsEditor::Custom,
            &route,
            MeetingLanguage::English,
        )
        .expect("saved custom model");
        assert_eq!(
            summary,
            "Selected model · Vendor/Exact-ID\nRecipient · https://answers.example.test"
        );
    }

    #[test]
    fn every_way_to_connect_has_its_own_nodes() {
        let mut nodes: Vec<_> = providers(MeetingLanguage::English)
            .into_iter()
            .flat_map(|way| {
                let (summary, open, element) = connect_nodes(way.editor);
                [summary.identifier(), open.identifier(), element]
            })
            .collect();
        nodes.sort_unstable();
        nodes.dedup();
        assert_eq!(nodes.len(), 15);
    }

    #[test]
    fn answer_lengths_are_named_and_sized_in_words() {
        use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, DesktopSettings};
        let mut settings = DesktopSettings::default();
        settings.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "verified".into(),
        ));
        let options = Options::new(&settings);
        for russian in [false, true] {
            let names: Vec<_> = options
                .cap_choices(true)
                .into_iter()
                .map(|cap| options.length_name(cap, true, russian))
                .collect();
            let mut unique = names.clone();
            unique.dedup();
            assert_eq!(unique, names);
            assert!(names.iter().all(|name| !name.contains(char::is_numeric)));
        }
        assert_eq!(about_words(512, false), "about 380 words");
    }
}
