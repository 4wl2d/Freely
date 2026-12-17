use super::{presentation, screen_context, DiagnosticsOrigin, PanelView};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{
    AnswerControl, Choice, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::native::NativePanel;
use crate::preparation::Preparation;
use crate::settings_window::SettingsSection;
use crate::view::text;
use crate::Message;
use freely_desktop::action_menu::{Colors, Effect, Group, Input, Menu, Row};
use freely_desktop::audio_actions::SourceAction;
use freely_mac_host::protocol::{
    MeetingAudioAction, MeetingAudioSource, MeetingLanguage, MeetingQuickAction, Route, ShellAction,
};
use gpui::{prelude::*, Context, Div, Stateful, Window};
use objc2_app_kit::NSTextInputClient;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum Command {
    Panel(MeetingPanelControl),
    Answer(AnswerControl),
    Quick(MeetingQuickAction),
    Settings(SettingsSection),
    Position(bool),
    Presentation,
    Screen,
    Diagnostics,
}

impl Command {
    fn identifier(self, index: usize) -> String {
        match self {
            Self::Quick(action) => Target::from(action).identifier(),
            Self::Panel(MeetingPanelControl::SharingPrivacy) => {
                Target::MeetingSharingPrivacy.identifier()
            }
            Self::Panel(MeetingPanelControl::NextAnswerLanguage) => {
                Target::MeetingNextAnswerLanguage.identifier()
            }
            Self::Panel(MeetingPanelControl::SetCapturePrivacy(_)) => {
                Target::CapturePrivacy.identifier()
            }
            Self::Panel(MeetingPanelControl::Collapse) => Target::MeetingCollapse.identifier(),
            Self::Panel(MeetingPanelControl::End) => Target::MeetingEnd.identifier(),
            Self::Panel(MeetingPanelControl::JumpToLatest) => Target::JumpToLatest.identifier(),
            Self::Diagnostics => Target::DiagnosticsSave.identifier(),
            Self::Presentation => "freely-presentation",
            Self::Screen => "freely-screen-context",
            Self::Answer(AnswerControl::Displayed(action, _)) => {
                return format!("freely-{}", action.id())
            }
            _ => return format!("freely-action-row-{index}"),
        }
        .to_owned()
    }

    fn message(self) -> Message {
        match self {
            Self::Panel(control) => control.message(),
            Self::Answer(control) => control.message(),
            Self::Quick(action) => Message::Action(ShellAction::QuickAction { action }),
            Self::Settings(section) => Message::OpenSettingsSection(section),
            Self::Position(locked) => Message::SetPositionLock(locked),
            Self::Presentation => Message::Presentation(presentation::Action::Open),
            Self::Screen => Message::ScreenContext(screen_context::Action::Open),
            Self::Diagnostics => Message::ChooseDiagnostics(DiagnosticsOrigin::Primary),
        }
    }
}

pub(super) struct Actions {
    menu: Menu<Command>,
    session: Option<Uuid>,
    restore_question: bool,
}

impl PanelView {
    fn action_scope(&self) -> Option<Option<Uuid>> {
        if self.settings.is_some() || self.compact_meeting {
            return None;
        }
        if self.can_collapse_meeting() {
            return Some(Some(self.session.active_session_id()?.parse().ok()?));
        }
        (self.can_open_settings()
            && self
                .preparation
                .as_ref()
                .is_some_and(Preparation::is_preparing))
        .then_some(None)
    }

    pub(crate) fn actions_current(&self) -> bool {
        self.actions
            .as_ref()
            .is_some_and(|state| self.action_scope() == Some(state.session))
    }

    fn rows(&self) -> Vec<Row<Command>> {
        use Command::Panel;
        use MeetingPanelControl as P;
        let mut rows = Vec::new();
        let privacy = Row::capture_privacy(
            self.capture_privacy,
            Panel(P::SetCapturePrivacy(!self.capture_privacy)),
        );
        if !self.session_running {
            use SettingsSection::*;
            rows.push(privacy);
            rows.extend(Row::settings(
                [
                    SoundAndSpeech,
                    AnswerModels,
                    ContextAndInstructions,
                    Interface,
                    Privacy,
                    Diagnostics,
                ]
                .map(Command::Settings),
            ));
        } else {
            if self.can_quick_actions() {
                rows.extend(Row::quick(Command::Quick));
            }
            if !self.session.transcription_only {
                rows.push(
                    Row::new(
                        "Focus question",
                        "Перейти к вопросу",
                        "ask ввод",
                        Panel(P::FocusQuestion),
                    )
                    .group(Group::AI),
                );
            }
            if matches!(self.route, Route::Transcript) {
                rows.push(
                    Row::new(
                        "Jump to latest",
                        "К последней реплике",
                        "scroll прокрутка",
                        Panel(P::JumpToLatest),
                    )
                    .group(Group::Session),
                );
            } else {
                if let Some(generation) = self
                    .session
                    .answer_controls
                    .stop
                    .filter(|g| self.can_stop_answer(*g))
                {
                    rows.push(Row::stop_answer(Command::Answer(AnswerControl::Stop(
                        generation,
                    ))));
                }
                if let Some(retry) = self
                    .session
                    .answer_controls
                    .retry
                    .filter(|retry| self.can_retry_answer(*retry))
                {
                    rows.push(Row::retry_answer(Command::Answer(AnswerControl::Retry(
                        retry,
                    ))));
                }
                rows.extend(Row::answer_commands(|action| {
                    self.answer_control(action).map(Command::Answer)
                }));
            }
            if !self.session.transcription_only {
                rows.extend([
                    Row::new(
                        "Answer",
                        "Ответ",
                        "show открыть",
                        Panel(P::SelectRoute(Route::Answer)),
                    )
                    .group(Group::Session),
                    Row::new(
                        "Transcript",
                        "Транскрипт",
                        "speech речь",
                        Panel(P::SelectRoute(Route::Transcript)),
                    )
                    .group(Group::Session),
                ]);
            }
            for (action, en, ru) in [
                (
                    MeetingAudioAction::Pause,
                    "Pause meeting",
                    "Приостановить встречу",
                ),
                (
                    MeetingAudioAction::Resume,
                    "Resume meeting",
                    "Возобновить встречу",
                ),
                (
                    MeetingAudioAction::RevokeCloudSpeech,
                    "Stop sending audio",
                    "Остановить передачу аудио",
                ),
            ] {
                if let Some(control) = self.meeting_audio_control(action) {
                    rows.push(
                        Row::new(en, ru, "audio звук", Panel(P::Audio(control))).group(
                            if action == MeetingAudioAction::RevokeCloudSpeech {
                                Group::Audio
                            } else {
                                Group::Session
                            },
                        ),
                    );
                }
            }
            for source in [
                MeetingAudioSource::Microphone,
                MeetingAudioSource::SystemAudio,
            ] {
                if let Some(control) = self
                    .session
                    .source_action(source)
                    .and_then(|a| self.meeting_audio_control(a))
                {
                    let operation = match control.action {
                        MeetingAudioAction::PauseSource(_) => SourceAction::Pause,
                        MeetingAudioAction::ResumeSource(_) => SourceAction::Resume,
                        _ => continue,
                    };
                    rows.push(Row::source(source, operation, Panel(P::Audio(control))));
                } else if let Some(control) = self.meeting_audio_retry_control(source) {
                    rows.push(Row::source(
                        source,
                        SourceAction::Retry,
                        Panel(P::RetryAudio(control)),
                    ));
                }
            }
            rows.push(privacy);
            if self.presentation_status().is_some() {
                rows.push(
                    Row::new(
                        "Presentation",
                        "Презентация",
                        "share показ",
                        Command::Presentation,
                    )
                    .group(Group::Sharing),
                );
            }
            if self.screen_context_route().is_some() && !self.screen_picker.has_automatic() {
                rows.push(
                    Row::new(
                        "Screen context",
                        "Контекст экрана",
                        "image снимок",
                        Command::Screen,
                    )
                    .group(Group::Sharing),
                );
            }
            if self.can_open_meeting_privacy() {
                rows.push(
                    Row::new(
                        "Hide for display sharing…",
                        "Скрыть для показа экрана…",
                        "sharing privacy settings lock конфиденциальность настройки",
                        Panel(P::SharingPrivacy),
                    )
                    .group(Group::Sharing),
                );
            }
            if self.can_open_meeting_answer_language() {
                rows.push(
                    Row::new(
                        "Next meeting language",
                        "Язык следующей встречи",
                        "settings настройки",
                        Panel(P::NextAnswerLanguage),
                    )
                    .group(Group::Interface),
                );
            }
            if self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some() {
                rows.push(
                    Row::new(
                        "Save diagnostics…",
                        "Сохранить диагностику…",
                        "report export отчёт",
                        Command::Diagnostics,
                    )
                    .group(Group::Interface),
                );
            }
            rows.push(
                Row::new(
                    "Collapse",
                    "Свернуть",
                    "compact компактный",
                    Panel(P::Collapse),
                )
                .group(Group::Interface),
            );
        }
        if !self.position_saving {
            rows.push(Row::position(
                self.position_locked,
                Command::Position(!self.position_locked),
            ));
        }
        rows.push(
            Row::new(
                "Hide Freely",
                "Скрыть Freely",
                "window окно",
                Panel(P::Hide),
            )
            .group(Group::Interface),
        );
        if self.session_running {
            rows.push(
                Row::new(
                    "End meeting…",
                    "Завершить встречу…",
                    "save export сохранить",
                    Panel(P::End),
                )
                .group(Group::End),
            );
        }
        rows
    }

    pub(crate) fn dismiss_actions(&mut self, panel: &NativePanel, restore: bool) {
        if let Some(state) = self.actions.take() {
            panel.end_actions(
                self.session_running && !self.compact_meeting,
                restore && state.restore_question,
            );
        }
    }

    pub(crate) fn handle_actions(&mut self, input: Input, panel: &NativePanel) {
        if self.actions.is_none() {
            let Some(session) = self.action_scope() else {
                return;
            };
            if matches!(input, Input::Toggle) && !panel.question.editor.hasMarkedText() {
                self.actions = Some(Actions {
                    menu: Menu::new(
                        self.rows(),
                        self.settings_language() == MeetingLanguage::Russian,
                    ),
                    session,
                    restore_question: panel.begin_actions(),
                });
            }
            return;
        }
        if !self.actions_current() {
            self.dismiss_actions(panel, false);
            return;
        }
        if let Some(state) = &mut self.actions {
            match state.menu.input(input) {
                Effect::Stay => {}
                Effect::Close => self.dismiss_actions(panel, true),
                Effect::Invoke(action) => {
                    self.dismiss_actions(panel, true);
                    let _ = self.send.send(action.message());
                }
            }
        }
    }

    pub(crate) fn can_show_actions(&self) -> bool {
        self.action_scope().is_some()
    }

    pub(crate) fn actions_button(
        &self,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.meeting_panel_control(
            "open-actions",
            text(self.settings_language(), "Actions ⌘K", "Действия ⌘K"),
            MeetingPanelControl::Actions,
            frame,
            cx,
        )
        .text_sm()
        .px(gpui::px(8.0))
    }

    pub(super) fn render_actions(&self, window: &Window) -> Option<Div> {
        let menu = &self.actions.as_ref()?.menu;
        let colors = colors();
        let send = self.send.clone();
        let language = self.settings_language();
        let accessibility = self.accessibility.clone().map(AccessibilityFrame::new);
        let overlay = menu.render_with_rows(
            window,
            Colors {
                panel: colors.panel,
                ink: colors.foreground,
                muted: colors.muted,
                accent: colors.focus,
                danger: colors.danger,
            },
            move |input, _, _| {
                let _ = send.send(Message::Actions(input));
            },
            |id, index, label, enabled| {
                let frame = accessibility.as_ref().filter(|_| enabled)?;
                Some(
                    frame
                        .choice_marker(
                            menu.row_action(index)?.identifier(index),
                            label.to_string(),
                            Choice::MenuRow(id, index),
                        )
                        .into_any_element(),
                )
            },
        );
        Some(overlay.when_some(accessibility, |overlay, frame| {
            overlay
                .child(frame.marker(
                    Target::ActionFilter,
                    text(language, "Search actions", "Поиск действий").into(),
                    Some(menu.filter_text()),
                ))
                .child(frame.marker(
                    Target::ActionSelection,
                    text(language, "Selected action", "Выбранное действие").into(),
                    Some(menu.selection_text()),
                ))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::{AudioSourceActivity, SessionSnapshot, SessionStatus};

    fn invoke(view: &PanelView, query: &str) -> Option<Message> {
        let mut menu = Menu::new(view.rows(), !query.is_ascii());
        menu.input(Input::Type(query.to_owned()));
        match menu.input(Input::Enter) {
            Effect::Invoke(command) => Some(command.message()),
            _ => None,
        }
    }

    #[test]
    fn privacy_commands_are_independent_of_end_hide_and_the_meeting_language() {
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            transcription_only: true,
            ..Default::default()
        });
        assert!(matches!(
            invoke(&view, "screen privacy"),
            Some(Message::SetCapturePrivacy(true))
        ));
        view.capture_privacy = true;
        view.select_route(Route::Transcript);
        assert!(matches!(
            invoke(&view, "Выключить защиту"),
            Some(Message::SetCapturePrivacy(false))
        ));
        assert!(matches!(
            invoke(&view, "Hide for display sharing"),
            Some(Message::OpenMeetingPrivacy)
        ));
        assert!(matches!(
            invoke(&view, "Next meeting language"),
            Some(Message::OpenNextMeetingAnswerLanguage)
        ));
        assert!(matches!(
            invoke(&view, "диагностику"),
            Some(Message::ChooseDiagnostics(DiagnosticsOrigin::Primary))
        ));
        assert!(matches!(
            invoke(&view, "End meeting"),
            Some(Message::ConfirmEnd)
        ));
        assert!(invoke(&view, "Уточнить").is_none());
        view.compact_meeting = true;
        let pause = view
            .meeting_audio_control(MeetingAudioAction::Pause)
            .unwrap();
        assert!(pause.compact);
        view.compact_meeting = false;
        assert!(view.meeting_audio_control(MeetingAudioAction::Pause) != Some(pause));
    }

    #[test]
    fn keyboard_search_can_select_an_audio_source_or_the_answer_tab_by_name() {
        let view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            system_audio_activity: AudioSourceActivity::Low,
            ..Default::default()
        });
        assert!(
            matches!(invoke(&view, "Pause meeting audio"), Some(Message::MeetingAudio(control))
            if control.action == MeetingAudioAction::PauseSource(MeetingAudioSource::SystemAudio))
        );
        assert!(matches!(
            invoke(&view, "Answer"),
            Some(Message::SelectRoute(Route::Answer))
        ));
        assert!(matches!(
            invoke(&view, "Уточнить"),
            Some(Message::Action(ShellAction::QuickAction {
                action: MeetingQuickAction::Clarify
            }))
        ));
        assert!(matches!(
            invoke(&view, "Итоги"),
            Some(Message::Action(ShellAction::QuickAction {
                action: MeetingQuickAction::Summary
            }))
        ));
    }

    #[test]
    fn meeting_action_menu_keeps_the_offered_source_and_retires_with_the_meeting() {
        let session = Uuid::new_v4();
        let mut snapshot = SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(session.to_string()),
            microphone_activity: AudioSourceActivity::Medium,
            ..Default::default()
        };
        let mut view = super::super::tests::active_panel(snapshot.clone());
        let mut menu = Menu::new(view.rows(), false);
        menu.input(Input::Type("pause microphone".into()));
        let Effect::Invoke(Command::Panel(MeetingPanelControl::Audio(control))) =
            menu.input(Input::Enter)
        else {
            panic!("microphone pause must be available");
        };
        assert!(control.session == session);
        assert!(control.action == MeetingAudioAction::PauseSource(MeetingAudioSource::Microphone));
        view.actions = Some(Actions {
            menu,
            session: Some(session),
            restore_question: false,
        });
        snapshot.microphone_activity = AudioSourceActivity::Paused;
        view.update_session(true, snapshot.clone());
        assert!(view.meeting_audio_control(control.action).is_none());
        snapshot.diagnostics_session_id = Some(Uuid::new_v4().to_string());
        view.update_session(true, snapshot);
        assert!(!view.actions_current());
    }
}
