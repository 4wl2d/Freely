use super::accessibility::{Frame, Target};
use super::settings_window::Section;
use super::view::Style;
use super::{presentation, screen_context, LiveMeeting, SetupWindow, SourceAction};
use freely_app::{AnswerRetry, QuickAction};
use freely_core::{AudioSource, GenerationId, SessionPhase};
use freely_desktop::action_menu::{Effect, Input, Menu, Row};
use freely_desktop::answer_actions::AnswerAction;
use freely_storage::InterfaceLanguage;
use gpui::{prelude::*, Context, Div, FocusHandle, KeyDownEvent, KeyUpEvent, Window};
use uuid::Uuid;

#[derive(Clone, Copy)]
enum Command {
    Answer(AnswerAction, GenerationId),
    Stop(GenerationId),
    Retry(AnswerRetry),
    Quick(QuickAction),
    Audio(SessionPhase, u64),
    Source(Uuid, AudioSource, SourceAction, u64),
    Revoke,
    Jump,
    Presentation,
    Screen,
    Shortcuts,
    Settings(Section),
    Position(bool),
    Collapse,
    End,
}

pub(super) struct Actions {
    menu: Menu<Command>,
    session: Option<Uuid>,
    restore: Option<FocusHandle>,
    enter_down: bool,
}

fn rows(live: Option<&LiveMeeting>) -> Vec<Row<Command>> {
    let Some(live) = live else {
        use Section::*;
        return Row::settings(
            [Audio, Answers, Context, Interface, Privacy, Diagnostics].map(Command::Settings),
        )
        .collect();
    };
    let mut rows = Vec::new();
    if live.has_answers {
        if let Some(generation) = live.answer_controls().stop {
            rows.push(Row::new(
                "Stop answer",
                "Остановить ответ",
                "cancel отмена",
                Command::Stop(generation),
            ));
        }
        if let Some(retry) = live.answer_controls().retry {
            rows.push(Row::new(
                "Retry answer",
                "Повторить ответ",
                "error try again ошибка",
                Command::Retry(retry),
            ));
        }
        rows.extend(Row::answer_commands(|action| {
            live.answer_action(action)
                .map(|id| Command::Answer(action, id))
        }));
        if screen_context::active(live.status.phase)
            && live.can_control_answer()
            && !live.cloud_speech_revocation_pending
        {
            use QuickAction::*;
            rows.extend(Row::quick(
                [Hint, Say, Clarify, Summary].map(Command::Quick),
            ));
        }
    }
    if live.can_jump_to_latest() {
        rows.push(Row::new(
            "Jump to latest",
            "К последней реплике",
            "transcript транскрипт",
            Command::Jump,
        ));
    }
    if let Some(phase) = live.pause_control_phase() {
        let (en, ru) = if phase == SessionPhase::Paused {
            ("Resume meeting", "Возобновить встречу")
        } else {
            ("Pause meeting", "Приостановить встречу")
        };
        rows.push(Row::new(
            en,
            ru,
            "audio звук",
            Command::Audio(phase, live.status.interruption_revision),
        ));
    }
    if let Some(session) = live.status.session_id {
        for source in AudioSource::ALL {
            if let Some(action) = live.source_action(source) {
                rows.push(Row::source(
                    source == AudioSource::LocalUser,
                    action == SourceAction::Pause,
                    Command::Source(session, source, action, live.status.interruption_revision),
                ));
            }
        }
    }
    if live.can_revoke_cloud_speech() {
        rows.push(Row::new(
            "Stop sending audio",
            "Остановить передачу аудио",
            "cloud облако",
            Command::Revoke,
        ));
    }
    if presentation::can_present(&live.status) {
        rows.push(Row::new(
            "Presentation",
            "Презентация",
            "share показ",
            Command::Presentation,
        ));
    }
    if screen_context::active(live.status.phase)
        && live.meeting.screen.recipient().is_some()
        && !live.screen_control.automatic()
    {
        rows.push(Row::new(
            "Screen context",
            "Контекст экрана",
            "image снимок",
            Command::Screen,
        ));
    }
    if live.has_answers {
        rows.push(Row::new(
            "Interface and shortcuts",
            "Интерфейс и клавиши",
            "settings настройки",
            Command::Shortcuts,
        ));
    }
    rows.push(Row::new(
        "Collapse",
        "Свернуть",
        "compact компактный",
        Command::Collapse,
    ));
    rows.push(Row::new(
        "End meeting…",
        "Завершить встречу…",
        "save export сохранить",
        Command::End,
    ));
    rows
}

impl SetupWindow {
    fn actions_meeting(&self) -> Option<&LiveMeeting> {
        self.desktop.as_ref()?.meeting.as_ref()
    }

    pub(super) fn can_open_meeting_actions(&self) -> bool {
        self.action_scope().is_some_and(|scope| scope.is_some())
    }

    fn action_scope(&self) -> Option<Option<Uuid>> {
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
            if !live.expanded || live.confirm_end || live.saving || live.screen_control.picking() {
                return None;
            }
            return Some(Some(live.status.session_id?));
        }
        self.can_open_settings().then_some(None)
    }

    pub(super) fn prepare_actions(&mut self, window: &mut Window, cx: &Context<Self>) {
        if self
            .actions
            .as_ref()
            .is_some_and(|state| self.action_scope() != Some(state.session))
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
        if self.actions_meeting().is_some_and(LiveMeeting::is_compact) && !self.native_dialog_open()
        {
            self.expand_meeting(window, cx);
        }
        let Some(session) = self.action_scope() else {
            return;
        };
        let russian = self
            .desktop
            .as_ref()
            .is_some_and(|d| d.settings.interface_language == InterfaceLanguage::Russian);
        let mut choices = rows(self.actions_meeting());
        if self
            .display_share
            .as_ref()
            .is_some_and(|owner| owner.has_guard())
        {
            if let Some(desktop) = &self.desktop {
                let locked = desktop.settings.preferences.panel.position_locked;
                choices.push(Row::position(locked, Command::Position(!locked)));
            }
        }
        self.actions = Some(Actions {
            menu: Menu::new(choices, russian),
            session,
            restore: window.focused(cx),
            enter_down: false,
        });
        window.focus(&self.action_focus);
        cx.notify();
    }

    fn handle_actions(&mut self, input: Input, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut state) = self.actions.take() else {
            return;
        };
        cx.notify();
        if !self.primary_window(window) || self.action_scope() != Some(state.session) {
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
        let Effect::Invoke(command) = action else {
            return;
        };
        match command {
            Command::Answer(action, id) => self.perform_answer_action(action, id, cx),
            Command::Stop(generation) => self.stop_answer(generation, cx),
            Command::Retry(retry) => self.repeat_answer(retry, window, cx),
            Command::Quick(action) => {
                if self
                    .actions_meeting()
                    .is_some_and(|live| screen_context::active(live.status.phase))
                {
                    self.request_quick_action(action, cx);
                }
            }
            Command::Audio(phase, revision) => self.pause_or_resume(phase, revision),
            Command::Source(session, source, action, revision) => {
                self.control_source(session, source, action, revision)
            }
            Command::Revoke => self.revoke_cloud_speech(cx),
            Command::Jump => self.jump_to_latest(cx),
            Command::Presentation => self.open_presentation_picker(cx),
            Command::Screen => self.open_screen_context(cx),
            Command::Shortcuts => self.open_hint_shortcuts(window, cx),
            Command::Settings(section) => self.open_settings_at(section, cx),
            Command::Position(locked) => {
                let Some(owner) = self
                    .display_share
                    .as_ref()
                    .filter(|owner| owner.has_guard())
                else {
                    return;
                };
                if let Some(desktop) = &mut self.desktop {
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
                                InterfaceLanguage::English => {
                                    "Could not save the position lock. Try again."
                                }
                                InterfaceLanguage::Russian => {
                                    "Не удалось сохранить блокировку положения. Повторите попытку."
                                }
                            }
                            .into(),
                        );
                    }
                }
            }
            Command::Collapse => self.collapse_meeting(window, cx),
            Command::End => self.offer_end(window, cx),
        }
    }

    pub(super) fn actions_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let mods = stroke.modifiers;
        let ctrl = mods.control && !mods.alt && !mods.platform;
        if ctrl && !mods.shift && matches!(key, "k" | "л") && !self.composing(cx) {
            if !event.is_held {
                self.toggle_actions(window, cx);
            }
        } else if let Some(actions) = &mut self.actions {
            if ctrl && !mods.shift && matches!(key, "[" | "х") {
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
            && matches!(key, "c" | "с")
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
        let overlay = menu.render(window, style.action_colors(), move |input, window, cx| {
            let _ = owner.update(cx, |view, cx| view.handle_actions(input, window, cx));
        });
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
