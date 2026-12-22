use super::accessibility::{Choice, Frame, Target};
use super::capture_privacy::Status as PrivacyStatus;
use super::settings_window::Section;
use super::view::{retry_privacy, Style};
use super::{hotkey, presentation, screen_context, LiveMeeting, SetupWindow, SourceAction};
use freely_app::{AnswerRetry, QuickAction};
use freely_core::{AudioSource, GenerationId, SessionPhase};
use freely_desktop::action_menu::{Effect, Group, Input, Menu, Row};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::icons::Icon;
use freely_storage::InterfaceLanguage;
use gpui::{prelude::*, Context, Div, FocusHandle, KeyDownEvent, KeyUpEvent, Window};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum Command {
    Start,
    Answer(AnswerAction, GenerationId),
    Stop(GenerationId),
    Retry(AnswerRetry),
    Quick(QuickAction),
    FocusQuestion,
    Audio(SessionPhase, u64),
    Source(Uuid, AudioSource, SourceAction, u64),
    Revoke,
    Jump,
    Select,
    SaveTranscript,
    Presentation,
    ClosePresentation(Uuid),
    StopPresentation(gpui::WindowId),
    Screen,
    CloseScreen,
    Privacy(PrivacyStatus),
    RetryPrivacy(PrivacyStatus),
    Hide,
    Preferences(bool),
    Context,
    Shortcuts,
    Settings(Section),
    Position(bool),
    Collapse,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Setup,
    Meeting {
        session: Uuid,
        interruption_revision: u64,
    },
}

pub(super) struct Actions {
    menu: Menu<Command>,
    scope: Scope,
    restore: Option<FocusHandle>,
    enter_down: bool,
    /// The list made the strip larger, and gives it back.
    from_strip: bool,
}

impl Command {
    /// Whether the command shows what it did in the strip as well. Everything
    /// else has a page, a question or a message in the panel.
    fn fits_the_strip(&self) -> bool {
        matches!(
            self,
            Self::Answer(..)
                | Self::Stop(_)
                | Self::Retry(AnswerRetry::Text(_))
                | Self::Quick(_)
                | Self::Audio(..)
                | Self::Source(..)
                | Self::ClosePresentation(_)
                | Self::StopPresentation(_)
                | Self::CloseScreen
                | Self::Privacy(_)
                | Self::RetryPrivacy(_)
                | Self::Position(_)
        )
    }
}

/// What the rows need to know besides the meeting itself.
#[derive(Clone, Copy)]
struct Facts {
    privacy: PrivacyStatus,
    can_hide: bool,
    /// `None` while the panel's position cannot be locked.
    position_locked: Option<bool>,
    /// Whether Start meeting would start one, before a meeting.
    can_start: bool,
    /// The Presentation window that others see now.
    presentation: Option<gpui::WindowId>,
}

/// Before a meeting: start one, and the pages of Settings.
fn setup_rows(facts: Facts) -> Vec<Row<Command>> {
    let start = Row::new(
        "Start meeting",
        "Начать встречу",
        "begin record начать запись",
        Command::Start,
    )
    .group(Group::Session)
    .icon(Icon::Play);
    let mut rows = vec![if facts.can_start {
        start
    } else {
        start.unavailable(
            "Finish the checks on this page first",
            "Сначала завершите проверки на этой странице",
        )
    }];
    rows.extend(privacy_rows(facts));
    rows.extend(hide_row(facts));
    // General opens Settings itself, so it carries Ctrl+, and the words
    // people search for Settings.
    rows.extend(
        Row::settings(Section::NAVIGATION.map(Command::Settings)).map(|row| {
            if matches!(row.action(), Some(Command::Settings(Section::Interface))) {
                row.alias("settings preferences настройки параметры")
                    .shortcut("Ctrl+,")
            } else {
                row
            }
        }),
    );
    rows.extend(position_row(facts));
    rows
}

fn meeting_rows(live: &LiveMeeting, facts: Facts) -> Vec<Row<Command>> {
    let mut rows = Vec::new();
    if live.has_answers {
        rows.extend(answer_rows(live));
    }
    rows.extend(session_rows(live));
    rows.extend(audio_rows(live));
    rows.extend(privacy_rows(facts));
    rows.extend(presentation_rows(live, facts));
    rows.extend(screen_row(live));
    rows.extend(hide_row(facts));
    rows.extend(interface_rows(live, facts));
    rows.push(Row::end_meeting(Command::End));
    rows
}

fn privacy_rows(facts: Facts) -> Vec<Row<Command>> {
    let privacy = facts.privacy;
    let mut rows = vec![Row::capture_privacy(
        privacy.enabled,
        Command::Privacy(privacy),
    )];
    if privacy.failed {
        let (en, ru) = retry_privacy(privacy.enabled);
        rows.push(
            Row::new(
                en,
                ru,
                "capture sharing захват повторить",
                Command::RetryPrivacy(privacy),
            )
            .group(Group::Sharing)
            .icon(Icon::Retry),
        );
    }
    rows
}

fn hide_row(facts: Facts) -> Option<Row<Command>> {
    facts.can_hide.then(|| {
        Row::new(
            "Hide Freely for full-display sharing…",
            "Скрыть Freely для показа всего экрана…",
            "lock hide display скрыть заблокировать",
            Command::Hide,
        )
        .group(Group::Sharing)
        .icon(Icon::Hide)
    })
}

fn position_row(facts: Facts) -> Option<Row<Command>> {
    facts
        .position_locked
        .map(|locked| Row::position(locked, Command::Position(!locked)))
}

/// Why nothing else can start while a picture of the screen is chosen.
const SCREEN_FIRST: (&str, &str) = (
    "Finish with the picture of the screen first",
    "Сначала закончите с кадром экрана",
);

/// What has to happen before a new request, for a meeting that takes none.
fn request_blocker(live: &LiveMeeting) -> (&'static str, &'static str) {
    if live.waits_for_resume() {
        ("Resume the meeting first", "Сначала продолжите встречу")
    } else if live.screen_blocks() {
        SCREEN_FIRST
    } else {
        (
            "Available while the meeting is listening",
            "Доступно, пока идёт встреча",
        )
    }
}

/// Why a command for the answer on screen has to wait, when the answer
/// itself is there.
fn answer_blocker(
    live: &LiveMeeting,
    action: AnswerAction,
) -> Option<(&'static str, &'static str)> {
    let shown = live.answer.presentation.displayed()?;
    if shown.text.is_empty() {
        return None;
    }
    let paused = live.waits_for_resume() && action != AnswerAction::Copy;
    if paused || live.screen_blocks() {
        return Some(request_blocker(live));
    }
    (action == AnswerAction::Clear
        && live.answer.controls.stop.is_some()
        && !live.answer.presentation.is_pinned())
    .then_some(("Stop the answer first", "Сначала остановите ответ"))
}

fn answer_rows(live: &LiveMeeting) -> Vec<Row<Command>> {
    let mut rows = Vec::new();
    // Ask about screen and Presentation take the place of the answer, and
    // nobody stops or clears an answer that is not in sight.
    let shown = !live.setup_sheet_open();
    if shown {
        let controls = live.answer_controls();
        rows.extend(controls.stop.map(|id| Row::stop_answer(Command::Stop(id))));
        rows.extend(
            controls
                .retry
                .map(|id| Row::retry_answer(Command::Retry(id))),
        );
    }
    // A quick ask that has to wait stays in its place and says why.
    let blocker = (!live.can_request_answer()).then(|| request_blocker(live));
    let hint_keys = live
        .hotkey
        .as_ref()
        .and(live.hotkey_chord)
        .and_then(hotkey::label);
    rows.extend(Row::quick(Command::Quick).map(|row| {
        let hint = matches!(row.action(), Some(Command::Quick(QuickAction::Hint)));
        match (blocker, hint_keys.clone().filter(|_| hint)) {
            (Some((en, ru)), _) => row.unavailable(en, ru),
            (None, Some(keys)) => row.shortcut(keys),
            (None, None) => row,
        }
    }));
    if blocker.is_none() && live.question.is_some() {
        rows.push(
            Row::new(
                "Focus question",
                "Перейти к вопросу",
                "ask draft ввод спросить",
                Command::FocusQuestion,
            )
            .group(Group::AI)
            .icon(Icon::Keyboard),
        );
    }
    if !shown {
        return rows;
    }
    let frozen = live.answer_action(AnswerAction::Unfreeze).is_some();
    let actions = AnswerAction::ALL.into_iter().filter(|action| {
        *action
            != if frozen {
                AnswerAction::Freeze
            } else {
                AnswerAction::Unfreeze
            }
    });
    let commands = Row::answer_commands(|action| {
        live.answer_action(action)
            .map(|id| Command::Answer(action, id))
    });
    rows.extend(commands.into_iter().zip(actions).map(|(row, action)| {
        let row = match answer_blocker(live, action).filter(|_| row.action().is_none()) {
            Some((en, ru)) => row.unavailable(en, ru),
            None => row,
        };
        match action {
            AnswerAction::Copy if row.action().is_some() => row.shortcut("Ctrl+Shift+C"),
            AnswerAction::Clear => row
                .detail("It can't be brought back", "Вернуть его не получится")
                .confirm(
                    ("Clear this answer?", "Очистить этот ответ?"),
                    ("Clear", "Очистить"),
                ),
            _ => row,
        }
    }));
    rows
}

fn session_rows(live: &LiveMeeting) -> Vec<Row<Command>> {
    let mut rows = Vec::new();
    if live.can_jump_to_latest() {
        rows.push(
            Row::new(
                "Jump to latest",
                "К последней реплике",
                "transcript scroll транскрипт прокрутка",
                Command::Jump,
            )
            .group(Group::Session)
            .icon(Icon::ArrowDown),
        );
        if live.transcript_selection.is_none() {
            rows.push(
                Row::new(
                    "Select transcript text",
                    "Выделить текст транскрипта",
                    "retained copy сохранённый скопировать",
                    Command::Select,
                )
                .group(Group::Session)
                .icon(Icon::Transcript),
            );
        }
    }
    if live.can_export(super::MeetingFile::Transcript) {
        rows.push(
            Row::new(
                "Save transcript…",
                "Сохранить транскрипт…",
                "export txt markdown экспорт",
                Command::SaveTranscript,
            )
            .group(Group::Session)
            .icon(Icon::Export),
        );
    }
    if let Some(phase) = live.pause_control_phase() {
        let (en, ru, glyph) = if phase == SessionPhase::Paused {
            ("Resume meeting", "Продолжить встречу", Icon::Play)
        } else {
            ("Pause meeting", "Пауза встречи", Icon::Pause)
        };
        rows.push(
            Row::new(
                en,
                ru,
                "audio звук приостановить возобновить",
                Command::Audio(phase, live.status.interruption_revision),
            )
            .group(Group::Session)
            .icon(glyph),
        );
    }
    rows
}

fn audio_rows(live: &LiveMeeting) -> Vec<Row<Command>> {
    let mut rows = Vec::new();
    // Stopping cannot be undone for the meeting, so the panel asks.
    if live.can_revoke_cloud_speech() {
        rows.push(
            Row::new(
                "Stop sending audio…",
                "Остановить отправку звука…",
                "audio cloud transcription звук облако расшифровка",
                Command::Revoke,
            )
            .group(Group::Audio)
            .icon(Icon::Cloud),
        );
    }
    if let Some(session) = live.status.session_id {
        for source in AudioSource::ALL {
            if let Some(action) = live.source_action(source) {
                rows.push(Row::source(
                    source,
                    action,
                    Command::Source(session, source, action, live.status.interruption_revision),
                ));
            }
        }
    }
    rows
}

fn screen_row(live: &LiveMeeting) -> Option<Row<Command>> {
    if !screen_context::active(live.status.phase) || live.meeting.screen.recipient().is_none() {
        return None;
    }
    let aliases = "screen context image automatic контекст экрана снимок автоматический";
    let row = if live.screen_control.automatic() {
        Row::new(
            "Turn automatic screen context off",
            "Отключить автоматический контекст экрана",
            aliases,
            Command::CloseScreen,
        )
        .icon(Icon::Screen)
    } else if live.screen_blocks() {
        Row::new(
            "Close the screen question",
            "Закрыть вопрос про экран",
            "context revoke image cancel контекст экрана отозвать снимок отмена",
            Command::CloseScreen,
        )
        .icon(Icon::Close)
        .detail("The picture won't be sent", "Кадр не будет отправлен")
    } else {
        Row::new(
            "Ask about screen…",
            "Спросить про экран…",
            aliases,
            Command::Screen,
        )
        .icon(Icon::Screen)
    };
    Some(row.group(Group::Sharing))
}

fn presentation_rows(live: &LiveMeeting, facts: Facts) -> Vec<Row<Command>> {
    let mut rows = Vec::new();
    if !presentation::can_present(&live.status) {
        return rows;
    }
    rows.push(
        if let Some(picker) = &live.presentation.picker {
            Row::new(
                "Close Presentation settings",
                "Закрыть настройки презентации",
                "share показ presentation презентация",
                Command::ClosePresentation(picker.revision),
            )
            .icon(Icon::Close)
        } else {
            Row::new(
                "Presentation…",
                "Презентация…",
                "share показ",
                Command::Presentation,
            )
            .icon(Icon::Present)
        }
        .group(Group::Sharing),
    );
    if live.screen_blocks() {
        let (en, ru) = SCREEN_FIRST;
        rows = rows
            .into_iter()
            .map(|row| row.unavailable(en, ru))
            .collect();
    }
    if let Some(output) = facts.presentation {
        rows.push(
            Row::new(
                "Stop Presentation",
                "Остановить презентацию",
                "presenting share end завершить показ",
                Command::StopPresentation(output),
            )
            .group(Group::Sharing)
            .icon(Icon::Stop),
        );
    }
    rows
}

fn interface_rows(live: &LiveMeeting, facts: Facts) -> Vec<Row<Command>> {
    let mut rows = Vec::new();
    // The look of this panel comes first: it is what the words "interface"
    // and "view" ask for, as they do for General before a meeting.
    if live.has_answers && !live.screen_blocks() {
        rows.push(
            Row::new(
                "Shortcuts and panel…",
                "Клавиши и фон панели…",
                "settings background opacity hint настройки прозрачность подсказка",
                Command::Shortcuts,
            )
            .group(Group::Interface)
            .icon(Icon::Opacity),
        );
    }
    let preferences = if live.preferences_open {
        Row::new(
            "Close meeting preferences",
            "Закрыть параметры встречи",
            PREFERENCES_ALIASES,
            Command::Preferences(false),
        )
        .icon(Icon::Close)
    } else {
        Row::new(
            "Meeting preferences…",
            "Параметры встречи…",
            PREFERENCES_ALIASES,
            Command::Preferences(true),
        )
        .icon(Icon::Language)
    }
    .group(Group::Interface);
    rows.push(if live.screen_blocks() {
        let (en, ru) = SCREEN_FIRST;
        preferences.unavailable(en, ru)
    } else {
        preferences
    });
    rows.push(
        Row::new(
            "Context and instructions…",
            "Контекст и инструкции…",
            "next meeting profile профиль",
            Command::Context,
        )
        .group(Group::Interface)
        .icon(Icon::Document),
    );
    rows.extend(position_row(facts));
    rows.push(
        Row::new(
            "Collapse",
            "Свернуть",
            "compact компактный",
            Command::Collapse,
        )
        .group(Group::Interface)
        .icon(Icon::Collapse),
    );
    rows
}

const PREFERENCES_ALIASES: &str =
    "language next meeting whisper answers язык расшифровки расшифровка распознавание ответы";

/// The accessible name of an Actions row: its name and the words at its end,
/// which are why it cannot run now or what it changes.
fn row_name(label: &str, aside: Option<&str>) -> String {
    match aside {
        Some(aside) => format!("{} · {aside}", label.trim_end_matches('…')),
        None => label.to_owned(),
    }
}

impl SetupWindow {
    fn actions_meeting(&self) -> Option<&LiveMeeting> {
        self.desktop.as_ref()?.meeting.as_ref()
    }

    pub(super) fn can_open_meeting_actions(&self) -> bool {
        matches!(self.action_scope(false), Some(Scope::Meeting { .. }))
    }

    pub(super) fn can_show_meeting_actions(&self) -> bool {
        matches!(self.action_scope(true), Some(Scope::Meeting { .. }))
    }

    fn action_scope(&self, allow_compact: bool) -> Option<Scope> {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.settings_window.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || self.context_settings.is_some()
            || self.hint_shortcut_editor.is_some()
            || self.desktop.as_ref()?.stopping
        {
            return None;
        }
        if let Some(live) = self.actions_meeting() {
            if (!allow_compact && !live.expanded)
                || live.confirm_end
                || live.saving
                || live.screen_control.picking()
            {
                return None;
            }
            return Some(Scope::Meeting {
                session: live.status.session_id?,
                interruption_revision: live.status.interruption_revision,
            });
        }
        self.can_open_settings().then_some(Scope::Setup)
    }

    pub(super) fn prepare_actions(&mut self, window: &mut Window, cx: &Context<Self>) {
        if self
            .actions
            .as_ref()
            .is_some_and(|state| self.action_scope(false) != Some(state.scope))
        {
            self.actions = None;
        }
        if self.actions.is_some() || window.focused(cx).is_none() {
            window.focus(&self.action_focus);
        }
    }

    fn composing(&self, cx: &Context<Self>) -> bool {
        self.actions_meeting()
            .and_then(|live| live.question.as_ref())
            .is_some_and(|question| question.input.read(cx).composing())
            || self
                .meeting_context_draft
                .as_ref()
                .is_some_and(|draft| draft.composing(cx))
    }

    pub(super) fn toggle_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.actions.is_some() {
            self.handle_actions(Input::Dismiss, window, cx);
            return;
        }
        if self.composing(cx) || !self.primary_window(window) {
            return;
        }
        let from_strip = self.actions_meeting().is_some_and(LiveMeeting::is_compact)
            && !self.native_dialog_open();
        if from_strip {
            self.expand_meeting(window, cx);
        }
        let Some(scope) = self.action_scope(false) else {
            return;
        };
        let russian = self
            .desktop
            .as_ref()
            .is_some_and(|d| d.settings.interface_language == InterfaceLanguage::Russian);
        let position_locked = self
            .display_share
            .as_ref()
            .filter(|owner| owner.has_guard())
            .and(self.desktop.as_ref())
            .map(|desktop| desktop.settings.preferences.panel.position_locked);
        let facts = Facts {
            privacy: self.privacy_status(),
            can_hide: self.primary_privacy_control_visible(),
            position_locked,
            can_start: self.ready_to_start(cx),
            presentation: self
                .actions_meeting()
                .and_then(|live| live.presentation.status(cx))
                .map(|status| status.id),
        };
        let choices = match self.actions_meeting() {
            Some(live) => meeting_rows(live, facts),
            None => setup_rows(facts),
        };
        self.actions = Some(Actions {
            menu: Menu::new(choices, russian),
            scope,
            restore: window.focused(cx),
            enter_down: false,
            from_strip,
        });
        window.focus(&self.action_focus);
        cx.notify();
    }

    pub(super) fn handle_actions(
        &mut self,
        input: Input,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut state) = self.actions.take() else {
            return;
        };
        cx.notify();
        if !self.primary_window(window) || self.action_scope(false) != Some(state.scope) {
            return;
        }
        let action = state.menu.input(input);
        if matches!(action, Effect::Stay) {
            self.actions = Some(state);
            return;
        }
        if let Some(restore) = state.restore {
            window.focus(&restore);
        }
        let command = match action {
            Effect::Invoke(command) => Some(command),
            _ => None,
        };
        let back = state.from_strip && command.as_ref().is_none_or(Command::fits_the_strip);
        if let Some(command) = command {
            self.run(command, window, cx);
        }
        if back {
            self.return_to_strip(window, cx);
        }
    }

    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        // Bring the requested editor or answer into view when invoking Actions
        // from the bottom of a long transcript.
        if matches!(
            command,
            Command::Presentation
                | Command::Screen
                | Command::Context
                | Command::Quick(_)
                | Command::Retry(_)
        ) {
            if let Some(live) = self
                .desktop
                .as_mut()
                .and_then(|desktop| desktop.meeting.as_mut())
            {
                live.preferences_open = false;
                live.panel_scroll
                    .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
            }
        }
        match command {
            Command::Start => self.start_meeting(window, cx),
            Command::Answer(action, id) => self.perform_answer_action(action, id, cx),
            Command::Stop(generation) => self.stop_answer(generation, cx),
            Command::Retry(retry) => self.repeat_answer(retry, window, cx),
            Command::Quick(action) => self.request_quick_action(action, cx),
            Command::FocusQuestion => self.focus_question(window, cx),
            Command::Audio(phase, revision) => self.pause_or_resume(phase, revision),
            Command::Source(session, source, action, revision) => {
                self.control_source(session, source, action, revision)
            }
            Command::Revoke => self.ask_to_stop_cloud_speech(true, cx),
            Command::Jump => self.jump_to_latest(cx),
            Command::Select => self.select_transcript(cx),
            Command::SaveTranscript => self.save_transcript(cx),
            Command::Presentation => presentation::Action::Open.invoke(self, cx),
            Command::ClosePresentation(revision) => self.leave_presentation_page(revision, cx),
            Command::StopPresentation(output) => {
                presentation::Action::Stop(output).invoke(self, cx)
            }
            Command::Screen => screen_context::Action::Open.invoke(self, window, cx),
            Command::CloseScreen => self.end_screen_context(window, cx),
            Command::Privacy(status) => Choice::Privacy(status).invoke(self, window, cx),
            Command::RetryPrivacy(status) => Choice::RetryPrivacy(status).invoke(self, window, cx),
            Command::Hide => self.confirm_display_privacy(cx),
            Command::Preferences(open) => self.set_meeting_preferences(open, cx),
            Command::Context => self.open_context_settings(cx),
            Command::Shortcuts => self.open_hint_shortcuts(window, cx),
            Command::Settings(section) => self.open_settings_at(section, cx),
            Command::Position(locked) => self.set_position_lock(locked, cx),
            Command::Collapse => self.collapse_meeting(window, cx),
            Command::End => self.offer_end(window, cx),
        }
    }

    /// Locks the panel where it is, or lets it move again.
    pub(super) fn set_position_lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        let Some(owner) = self
            .display_share
            .as_ref()
            .filter(|owner| owner.has_guard())
        else {
            return;
        };
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        if desktop
            .settings_store
            .save_panel_position_lock(locked)
            .is_ok()
        {
            desktop.settings.preferences.panel.position_locked = locked;
            owner.set_position_locked(locked);
        } else {
            desktop.error = Some(
                match desktop.settings.interface_language {
                    InterfaceLanguage::English => "Could not save the position lock. Try again.",
                    InterfaceLanguage::Russian => {
                        "Не удалось сохранить блокировку положения. Повторите попытку."
                    }
                }
                .into(),
            );
        }
        cx.notify();
    }

    pub(super) fn actions_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let mods = stroke.modifiers;
        let ctrl = mods.control && !mods.alt && !mods.platform;
        let key = if ctrl {
            super::keyboard::command_key(&stroke.key)
        } else {
            stroke.key.as_str()
        };
        if ctrl && !mods.shift && key == "k" && !self.composing(cx) {
            if !event.is_held {
                self.toggle_actions(window, cx);
            }
        } else if let Some(actions) = &mut self.actions {
            if ctrl && !mods.shift && key == "[" {
                self.handle_actions(Input::Dismiss, window, cx);
            } else if !mods.alt && !mods.platform && !mods.control {
                let input = match key {
                    "tab" if mods.shift => Some(Input::Previous),
                    "down" | "tab" => Some(Input::Next),
                    "up" => Some(Input::Previous),
                    "escape" => Some(Input::Dismiss),
                    "backspace" => Some(Input::Backspace),
                    "space" => Some(Input::Type(" ".into())),
                    "enter" => {
                        if !event.is_held {
                            actions.enter_down = !mods.shift;
                        }
                        None
                    }
                    _ => stroke.key_char.clone().map(Input::Type),
                };
                if let Some(input) = input {
                    self.handle_actions(input, window, cx);
                }
            }
        } else if ctrl
            && mods.shift
            && key == "c"
            && self.can_open_meeting_actions()
            && !self.composing(cx)
        {
            if let Some(id) = self
                .actions_meeting()
                .and_then(|live| live.answer_action(AnswerAction::Copy))
                .filter(|_| !event.is_held)
            {
                self.perform_answer_action(AnswerAction::Copy, id, cx);
            }
        } else if ctrl
            && !mods.shift
            && key == ","
            && self.can_open_settings()
            && !self.composing(cx)
        {
            if !event.is_held {
                self.open_settings(cx);
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn actions_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(actions) = &self.actions {
            // GPUI also invokes the currently focused button on key-up. Consume the
            // release before switching focus back to the previous control.
            window.prevent_default();
            cx.stop_propagation();
            if event.keystroke.key == "enter" && actions.enter_down {
                self.handle_actions(Input::Enter, window, cx);
            }
        }
    }

    pub(super) fn render_actions(
        &self,
        window: &Window,
        frame: Option<&Frame>,
        style: Style,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let menu = &self.actions.as_ref()?.menu;
        let owner = cx.entity().downgrade();
        let overlay = menu.render_with_marks(
            window,
            style.action_colors(),
            move |input, window, cx| {
                let _ = owner.update(cx, |view, cx| view.handle_actions(input, window, cx));
            },
            |id, index, label, enabled| {
                frame.map(|frame| {
                    // An unavailable row stays a disabled button. The name
                    // carries the words at the end of the row, as on the Mac.
                    let name = row_name(label, menu.row_aside(index));
                    let choice = Choice::Menu(id, index);
                    if enabled {
                        frame.choice_marker(name, Some(choice)).into_any_element()
                    } else {
                        frame
                            .disabled_choice_marker(name, choice)
                            .into_any_element()
                    }
                })
            },
            || {
                frame.map(|frame| {
                    frame
                        .choice_marker(
                            style.t("Close Actions", "Закрыть действия").into(),
                            Some(Choice::CloseActions),
                        )
                        .into_any_element()
                })
            },
        );
        Some(overlay.when_some(frame, |overlay, frame| {
            overlay.child(frame.marker(
                Target::ActionsStatus,
                style.t("Actions", "Действия").into(),
                Some(format!(
                    "{} · {}",
                    menu.filter_text(),
                    menu.selection_text()
                )),
            ))
        }))
    }
}
