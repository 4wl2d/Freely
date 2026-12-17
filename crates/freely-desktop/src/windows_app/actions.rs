use super::accessibility::{Choice, Frame, Target};
use super::capture_privacy::Status as PrivacyStatus;
use super::settings_window::Section;
use super::view::Style;
use super::{presentation, screen_context, LiveMeeting, SetupWindow, SourceAction};
use freely_app::{AnswerRetry, QuickAction};
use freely_core::{AudioSource, GenerationId, SessionPhase};
use freely_desktop::action_menu::{Effect, Group, Input, Menu, Row};
use freely_desktop::answer_actions::AnswerAction;
use freely_storage::InterfaceLanguage;
use gpui::{prelude::*, Context, Div, FocusHandle, KeyDownEvent, KeyUpEvent, Window};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum Command {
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
}

fn rows(
    live: Option<&LiveMeeting>,
    privacy: PrivacyStatus,
    can_hide: bool,
    position_locked: Option<bool>,
    presentation_window: Option<gpui::WindowId>,
) -> Vec<Row<Command>> {
    let sharing = || {
        let mut rows = vec![Row::capture_privacy(
            privacy.enabled,
            Command::Privacy(privacy),
        )];
        if privacy.failed {
            rows.push(
                Row::new(
                    "Retry privacy",
                    "Повторить попытку защиты",
                    "capture sharing захват",
                    Command::RetryPrivacy(privacy),
                )
                .group(Group::Sharing),
            );
        }
        if can_hide {
            rows.push(
                Row::new(
                    "Hide Freely for full-display sharing…",
                    "Скрыть Freely для показа всего экрана…",
                    "lock hide display скрыть заблокировать",
                    Command::Hide,
                )
                .group(Group::Sharing),
            );
        }
        rows
    };
    let position = position_locked.map(|locked| Row::position(locked, Command::Position(!locked)));
    let Some(live) = live else {
        use Section::*;
        return Row::settings(
            [Audio, Answers, Context, Interface, Privacy, Diagnostics].map(Command::Settings),
        )
        .chain(position)
        .chain(sharing())
        .collect();
    };
    let mut rows = Vec::new();
    if live.has_answers {
        let controls = live.answer_controls();
        if let Some(generation) = controls.stop {
            rows.push(Row::stop_answer(Command::Stop(generation)));
        }
        if let Some(retry) = controls.retry {
            rows.push(Row::retry_answer(Command::Retry(retry)));
        }
        if live.can_request_answer() {
            rows.extend(Row::quick(Command::Quick));
            if live.question.is_some() {
                rows.push(
                    Row::new(
                        "Focus question",
                        "Перейти к вопросу",
                        "ask draft ввод спросить",
                        Command::FocusQuestion,
                    )
                    .group(Group::AI),
                );
            }
        }
        rows.extend(Row::answer_commands(|action| {
            live.answer_action(action)
                .map(|id| Command::Answer(action, id))
        }));
    }
    if live.can_jump_to_latest() {
        rows.push(
            Row::new(
                "Jump to latest",
                "К последней реплике",
                "transcript транскрипт",
                Command::Jump,
            )
            .group(Group::Session),
        );
        if live.transcript_selection.is_none() {
            rows.push(
                Row::new(
                    "Select retained text",
                    "Выделить сохранённый текст",
                    "transcript транскрипт",
                    Command::Select,
                )
                .group(Group::Session),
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
            .group(Group::Session),
        );
    }
    if let Some(phase) = live.pause_control_phase() {
        let (en, ru) = if phase == SessionPhase::Paused {
            ("Resume meeting", "Возобновить встречу")
        } else {
            ("Pause meeting", "Приостановить встречу")
        };
        rows.push(
            Row::new(
                en,
                ru,
                "audio звук",
                Command::Audio(phase, live.status.interruption_revision),
            )
            .group(Group::Session),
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
    if live.can_revoke_cloud_speech() {
        rows.push(
            Row::new(
                "Stop sending audio",
                "Остановить передачу аудио",
                "cloud облако",
                Command::Revoke,
            )
            .group(Group::Audio),
        );
    }
    rows.extend(sharing());
    if presentation::can_present(&live.status) {
        rows.push(
            Row::new(
                "Presentation",
                "Презентация",
                "share показ",
                Command::Presentation,
            )
            .group(Group::Sharing),
        );
        if let Some(output) = presentation_window {
            rows.push(
                Row::new(
                    "Stop presenting",
                    "Завершить показ",
                    "presentation sharing презентация",
                    Command::StopPresentation(output),
                )
                .group(Group::Sharing),
            );
        }
    }
    if screen_context::active(live.status.phase) && live.meeting.screen.recipient().is_some() {
        let (en, ru, command) = if live.screen_control.automatic() {
            (
                "Turn automatic screen context off",
                "Отключить автоматический контекст экрана",
                Command::CloseScreen,
            )
        } else if live.screen_control.blocks_questions() {
            (
                "Close and revoke screen context",
                "Закрыть и отозвать контекст экрана",
                Command::CloseScreen,
            )
        } else {
            ("Screen context", "Контекст экрана", Command::Screen)
        };
        rows.push(Row::new(en, ru, "image снимок", command).group(Group::Sharing));
    }
    let (en, ru) = if live.preferences_open {
        ("Close meeting preferences", "Закрыть параметры встречи")
    } else {
        ("Meeting preferences", "Параметры встречи")
    };
    rows.push(
        Row::new(
            en,
            ru,
            "language next meeting whisper answers язык распознавание ответы",
            Command::Preferences(!live.preferences_open),
        )
        .group(Group::Interface),
    );
    rows.push(
        Row::new(
            "Context and instructions",
            "Контекст и инструкции",
            "next meeting profile профиль",
            Command::Context,
        )
        .group(Group::Interface),
    );
    if live.has_answers && !live.screen_control.blocks_questions() {
        rows.push(
            Row::new(
                "Interface and shortcuts",
                "Интерфейс и клавиши",
                "settings настройки",
                Command::Shortcuts,
            )
            .group(Group::Interface),
        );
    }
    rows.extend(position);
    rows.push(
        Row::new(
            "Collapse",
            "Свернуть",
            "compact компактный",
            Command::Collapse,
        )
        .group(Group::Interface),
    );
    rows.push(
        Row::new(
            "End meeting…",
            "Завершить встречу…",
            "save export сохранить",
            Command::End,
        )
        .group(Group::End),
    );
    rows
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
        if self.actions_meeting().is_some_and(LiveMeeting::is_compact) && !self.native_dialog_open()
        {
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
        let choices = rows(
            self.actions_meeting(),
            self.privacy_status(),
            self.primary_privacy_control_visible(),
            position_locked,
            self.actions_meeting()
                .and_then(|live| live.presentation.status(cx))
                .map(|status| status.id),
        );
        self.actions = Some(Actions {
            menu: Menu::new(choices, russian),
            scope,
            restore: window.focused(cx),
            enter_down: false,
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
        let Effect::Invoke(command) = action else {
            return;
        };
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
            Command::Answer(action, id) => self.perform_answer_action(action, id, cx),
            Command::Stop(generation) => self.stop_answer(generation, cx),
            Command::Retry(retry) => self.repeat_answer(retry, window, cx),
            Command::Quick(action) => self.request_quick_action(action, cx),
            Command::FocusQuestion => self.focus_question(window, cx),
            Command::Audio(phase, revision) => self.pause_or_resume(phase, revision),
            Command::Source(session, source, action, revision) => {
                self.control_source(session, source, action, revision)
            }
            Command::Revoke => self.revoke_cloud_speech(cx),
            Command::Jump => self.jump_to_latest(cx),
            Command::Select => self.select_transcript(cx),
            Command::SaveTranscript => self.save_transcript(cx),
            Command::Presentation => self.open_presentation_picker(cx),
            Command::StopPresentation(output) => {
                presentation::Action::Stop(output).invoke(self, cx)
            }
            Command::Screen => self.open_screen_context(cx),
            Command::CloseScreen => self.close_screen_context(window, cx),
            Command::Privacy(status) => Choice::Privacy(status).invoke(self, window, cx),
            Command::RetryPrivacy(status) => Choice::RetryPrivacy(status).invoke(self, window, cx),
            Command::Hide => self.confirm_display_privacy(cx),
            Command::Preferences(open) => self.set_meeting_preferences(open, cx),
            Command::Context => self.open_context_settings(cx),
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
        let overlay = menu.render_with_rows(
            window,
            style.action_colors(),
            move |input, window, cx| {
                let _ = owner.update(cx, |view, cx| view.handle_actions(input, window, cx));
            },
            |menu, index, label, enabled| {
                frame.map(|frame| {
                    frame
                        .choice_marker(label.into(), enabled.then_some(Choice::Menu(menu, index)))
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
