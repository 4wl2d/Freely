use super::cloud_speech_ui::{self, ConsentDecision};
use super::screen_context::AutomaticState;
use super::welcome::{self, SetupPage};
use super::{
    api_answers, chatgpt_settings, custom_answers, grok_build_settings, local_answers,
    meeting_context, presentation, screen_context, DiagnosticsOrigin, EndChoice, PanelView,
};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{
    AnswerControl, Choice, ControlState, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::native::NativePanel;
use crate::preparation::Preparation;
use crate::settings_window::SettingsSection;
use crate::view::{text, MeetingUiAction};
use crate::Message;
use freely_desktop::action_menu::{Effect, Group, Input, Menu, Row};
use freely_desktop::audio_actions::SourceAction;
use freely_desktop::icons::Icon;
use freely_desktop::kit::Mark;
use freely_mac_host::protocol::{
    MeetingAudioAction, MeetingAudioSource, MeetingLanguage, MeetingQuickAction, MeetingStartId,
    Route, SessionStatus, ShellAction,
};
use gpui::{prelude::*, Div, Window};
use objc2_app_kit::NSTextInputClient;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Panel(MeetingPanelControl),
    Answer(AnswerControl),
    Quick(MeetingQuickAction),
    Settings(SettingsSection),
    Position(bool),
    Presentation,
    ClosePresentation,
    StopPresentation,
    Screen,
    CloseScreen,
    Diagnostics,
    StartMeeting,
    CheckUpdates,
    KeepMeeting(Uuid),
    /// Panel-only meeting steps, such as the stop-sending-audio question.
    MeetingUi(MeetingUiAction),
}

/// When the strip comes back after a command from the list that it opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StripTurn {
    /// The strip shows what the command did as well.
    After,
    /// The command leaves for another window, or goes back by itself to
    /// where it came from, so the strip is there first.
    Before,
    /// The command opens a page, a question or a field of the panel.
    Never,
}

impl Command {
    fn strip_turn(self) -> StripTurn {
        use MeetingPanelControl as P;
        match self {
            Self::Answer(_)
            | Self::Quick(_)
            | Self::Position(_)
            | Self::ClosePresentation
            | Self::StopPresentation
            | Self::CloseScreen
            | Self::Panel(
                P::Audio(_) | P::RetryAudio(_) | P::RetryAllAudio(_) | P::SetCapturePrivacy(_),
            ) => StripTurn::After,
            Self::Panel(P::SharingPrivacy | P::NextAnswerLanguage | P::Hide | P::End) => {
                StripTurn::Before
            }
            _ => StripTurn::Never,
        }
    }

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
            Self::ClosePresentation => Message::Presentation(presentation::Action::Close),
            Self::StopPresentation => Message::Presentation(presentation::Action::Stop),
            Self::Screen => Message::ScreenContext(screen_context::Action::Open),
            Self::CloseScreen => Message::ScreenContext(screen_context::Action::Close),
            Self::Diagnostics => Message::ChooseDiagnostics(DiagnosticsOrigin::Primary),
            Self::StartMeeting => Message::RequestStartPrepared,
            Self::CheckUpdates => Message::CheckUpdates,
            Self::KeepMeeting(revision) => Message::EndChoice(revision, EndChoice::Cancel),
            Self::MeetingUi(action) => Message::MeetingUi(action),
        }
    }
}

pub(super) struct Actions {
    menu: Menu<Command>,
    session: Option<Uuid>,
    restore_question: bool,
    /// The strip opened the list, which only needs the room of the panel.
    from_strip: bool,
}

/// What plain Escape closes, innermost layer first. Command-W always hides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EscapeLayer {
    Actions,
    Selection,
    ScreenContext,
    Presentation,
    /// The end confirmation: Keep meeting running.
    KeepMeeting(Uuid),
    /// The stop-sending-audio question: Cancel.
    CancelStopCloud,
    CloudConsent(MeetingStartId),
    Editor(SetupEditor),
    GuideBack(SetupPage),
    /// The innermost layer is busy and offers no Back right now.
    Busy,
    Hide,
}

/// Setup editors in the order the panel draws them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetupEditor {
    GrokBuild,
    ChatGpt,
    CloudSpeech,
    MeetingContext,
    CustomAnswers,
    ApiAnswers,
    LocalAnswers,
}

impl SetupEditor {
    /// The same message as the editor's visible Back or Close control.
    fn back(self) -> Message {
        match self {
            Self::GrokBuild => Message::GrokBuildSettings(grok_build_settings::Action::Back),
            Self::ChatGpt => Message::ChatGptSettings(chatgpt_settings::Action::Back),
            Self::CloudSpeech => Message::CloudSpeech(cloud_speech_ui::Action::Close),
            Self::MeetingContext => Message::MeetingContext(meeting_context::Action::Close),
            Self::CustomAnswers => Message::CustomAnswer(custom_answers::Action::Close),
            Self::ApiAnswers => Message::ApiAnswer(api_answers::Action::Back),
            Self::LocalAnswers => Message::LocalAnswer(local_answers::Action::Back),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct EscapeState {
    pub(super) actions: bool,
    pub(super) selection: bool,
    pub(super) screen_context: bool,
    pub(super) presentation: bool,
    /// The end sheet's revision, or `Some(None)` while it saves or ends.
    pub(super) end: Option<Option<Uuid>>,
    /// The stop-sending-audio question is on screen.
    pub(super) stop_cloud: bool,
    pub(super) consent: Option<MeetingStartId>,
    /// The visible setup editor and whether its Back is available now.
    pub(super) editor: Option<(SetupEditor, bool)>,
    pub(super) page: Option<SetupPage>,
}

pub(super) fn escape_layer(state: EscapeState) -> EscapeLayer {
    if state.actions {
        return EscapeLayer::Actions;
    }
    if state.selection {
        return EscapeLayer::Selection;
    }
    if state.screen_context {
        return EscapeLayer::ScreenContext;
    }
    if state.presentation {
        return EscapeLayer::Presentation;
    }
    match state.end {
        Some(Some(revision)) => return EscapeLayer::KeepMeeting(revision),
        Some(None) => return EscapeLayer::Busy,
        None => {}
    }
    if state.stop_cloud {
        return EscapeLayer::CancelStopCloud;
    }
    if let Some(request) = state.consent {
        return EscapeLayer::CloudConsent(request);
    }
    match state.editor {
        Some((editor, true)) => return EscapeLayer::Editor(editor),
        Some((_, false)) => return EscapeLayer::Busy,
        None => {}
    }
    match state.page {
        // Welcome and the returning-user summary are the base of setup.
        Some(page) if !matches!(page, SetupPage::Welcome | SetupPage::Preparation) => {
            EscapeLayer::GuideBack(page)
        }
        _ => EscapeLayer::Hide,
    }
}

impl PanelView {
    /// The palette stays available over the meeting's pickers and the end
    /// choices, where it offers their Close or Keep meeting running. It is
    /// unavailable while a save dialog or a pending end owns the panel.
    fn action_scope(&self) -> Option<Option<Uuid>> {
        if self.settings.is_some() || self.compact_meeting {
            return None;
        }
        if self.session_running && self.preparation.is_some() {
            let busy = self.diagnostics_in_progress()
                || self
                    .end_confirmation
                    .as_ref()
                    .is_some_and(|end| end.back_revision().is_none());
            return (!busy)
                .then(|| self.session.active_session_id()?.parse().ok())
                .flatten()
                .map(Some);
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
            let start = Row::new(
                "Start meeting",
                "Начать встречу",
                "begin record начать запись",
                Command::StartMeeting,
            )
            .group(Group::Session)
            .icon(Icon::Play);
            rows.push(if self.can_request_start() {
                start
            } else {
                start.unavailable(
                    "Finish the checks on this page first",
                    "Сначала завершите проверки на этой странице",
                )
            });
            rows.push(privacy);
            // One row per Settings section, in the Settings window's order.
            // General opens Settings itself, so it carries ⌘, and the words
            // people search for Settings.
            rows.extend(
                Row::settings(SettingsSection::ALL.map(Command::Settings)).map(|row| {
                    if row.action() == Some(&Command::Settings(Interface)) {
                        row.alias("settings preferences настройки параметры")
                            .shortcut("⌘,")
                    } else {
                        row
                    }
                }),
            );
            rows.push(
                Row::new(
                    "Check for updates…",
                    "Проверить обновления…",
                    "update version обновление версия",
                    Command::CheckUpdates,
                )
                .group(Group::Interface)
                .icon(Icon::Download),
            );
        } else {
            if let Some(revision) = self
                .end_confirmation
                .as_ref()
                .and_then(|end| end.back_revision())
            {
                rows.push(
                    Row::new(
                        "Keep meeting running",
                        "Не завершать",
                        "cancel back continue отмена назад продолжить",
                        Command::KeepMeeting(revision),
                    )
                    .group(Group::Session)
                    .icon(Icon::Play)
                    .detail("Close the end choices", "Закрыть выбор завершения"),
                );
            }
            // The end choices replace the question, the answer and the
            // transcript; the pickers replace the answer. Commands for a
            // view that is not on screen stay out of the list instead of
            // claiming that no answer exists.
            let reading = self.end_confirmation.is_none() && !self.session.transcription_only;
            let answer_shown =
                reading && !self.screen_picker.is_open() && !self.presentation_picker.is_open();
            if reading {
                // A quick ask that has to wait stays in its place and says why.
                let blocker = (!self.can_quick_actions()).then(|| self.question_blocker());
                rows.extend(Row::quick(Command::Quick).map(|row| {
                    let hint = row.action() == Some(&Command::Quick(MeetingQuickAction::Hint));
                    if let Some((en, ru)) = blocker {
                        return row.unavailable(en, ru);
                    }
                    match self.hint_keys().filter(|_| hint) {
                        Some(keys) => row.shortcut(keys),
                        None => row,
                    }
                }));
                rows.push(
                    Row::new(
                        "Focus question",
                        "Перейти к вопросу",
                        "ask ввод",
                        Panel(P::FocusQuestion),
                    )
                    .group(Group::AI)
                    .icon(Icon::Keyboard),
                );
            }
            if matches!(self.route, Route::Transcript) {
                if self.end_confirmation.is_none() {
                    rows.push(
                        Row::new(
                            "Jump to latest",
                            "К последней реплике",
                            "scroll прокрутка",
                            Panel(P::JumpToLatest),
                        )
                        .group(Group::Session)
                        .icon(Icon::ArrowDown),
                    );
                }
            } else if answer_shown {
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
                let commands =
                    Row::answer_commands(|action| self.answer_control(action).map(Command::Answer));
                let last = commands.len() - 1;
                rows.extend(commands.into_iter().enumerate().map(|(index, row)| {
                    // Copy answer is first; its shortcut works while the
                    // panel is key. Clear answer is last.
                    let (copy, clear) = (index == 0, index == last);
                    let refusal = self
                        .answer_refusal(copy, clear)
                        .filter(|_| row.action().is_none());
                    let row = match refusal {
                        Some((en, ru)) => row.unavailable(en, ru),
                        None => row,
                    };
                    if copy {
                        row.shortcut("⌘⇧C")
                    } else if clear {
                        row.detail("It can't be brought back", "Вернуть его не получится")
                            .confirm(
                                ("Clear this answer?", "Очистить этот ответ?"),
                                ("Clear", "Очистить"),
                            )
                    } else {
                        row
                    }
                }));
            }
            if reading {
                rows.extend([
                    Row::new(
                        "Answer",
                        "Ответ",
                        "show открыть",
                        Panel(P::SelectRoute(Route::Answer)),
                    )
                    .group(Group::Session)
                    .icon(Icon::Hint),
                    Row::new(
                        "Transcript",
                        "Транскрипт",
                        "speech речь",
                        Panel(P::SelectRoute(Route::Transcript)),
                    )
                    .group(Group::Session)
                    .icon(Icon::Transcript),
                ]);
            }
            for (action, en, ru, glyph) in [
                (
                    MeetingAudioAction::Pause,
                    "Pause meeting",
                    "Пауза встречи",
                    Icon::Pause,
                ),
                (
                    MeetingAudioAction::Resume,
                    "Resume meeting",
                    "Продолжить встречу",
                    Icon::Play,
                ),
            ] {
                if let Some(control) = self.meeting_audio_control(action) {
                    rows.push(
                        Row::new(
                            en,
                            ru,
                            "audio звук приостановить возобновить",
                            Panel(P::Audio(control)),
                        )
                        .group(Group::Session)
                        .icon(glyph),
                    );
                }
            }
            // Stopping cloud audio cannot be undone in this meeting, so the
            // row opens the same question as the cloud chip.
            if self.can_review_stop_cloud_audio() {
                rows.push(
                    Row::new(
                        "Stop sending audio…",
                        "Остановить отправку звука…",
                        "audio cloud transcription звук облако расшифровка",
                        Command::MeetingUi(MeetingUiAction::ReviewStopCloudAudio),
                    )
                    .group(Group::Audio)
                    .icon(Icon::Cloud),
                );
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
            rows.extend(self.presentation_rows());
            if self.screen_picker.is_open() {
                rows.push(
                    Row::new(
                        "Close the screen question",
                        "Закрыть вопрос про экран",
                        "screen context image cancel контекст экрана снимок кадр отмена",
                        Command::CloseScreen,
                    )
                    .group(Group::Sharing)
                    .icon(Icon::Close)
                    .detail("The picture won't be sent", "Кадр не будет отправлен"),
                );
            } else if self.screen_context_route().is_some() {
                let off = |en, ru| {
                    Row::new(
                        en,
                        ru,
                        "screen context image automatic снимок автоматический",
                        Command::CloseScreen,
                    )
                    .group(Group::Sharing)
                    .icon(Icon::Screen)
                };
                rows.push(match self.screen_picker.automatic_state() {
                    None => Row::new(
                        "Ask about screen…",
                        "Спросить про экран…",
                        "screen context image контекст экрана снимок",
                        Command::Screen,
                    )
                    .group(Group::Sharing)
                    .icon(Icon::Screen),
                    Some(AutomaticState::On) => off(
                        "Turn automatic screen context off",
                        "Отключить автоматический контекст экрана",
                    ),
                    Some(AutomaticState::TurningOff) => off(
                        "Turn automatic screen context off",
                        "Отключить автоматический контекст экрана",
                    )
                    .unavailable("Turning off now", "Уже отключается"),
                    Some(AutomaticState::Failed) => off(
                        "Retry turning screen context off",
                        "Повторить отключение контекста экрана",
                    )
                    .icon(Icon::Retry),
                });
            }
            if self.can_open_meeting_privacy() {
                rows.push(
                    Row::new(
                        "Hide Freely for full-display sharing…",
                        "Скрыть Freely для показа всего экрана…",
                        "sharing privacy settings lock конфиденциальность настройки",
                        Panel(P::SharingPrivacy),
                    )
                    .group(Group::Sharing)
                    .icon(Icon::Hide),
                );
            }
            if self.can_open_meeting_answer_language() {
                rows.push(
                    Row::new(
                        "Next meeting languages…",
                        "Языки следующей встречи…",
                        "settings настройки",
                        Panel(P::NextAnswerLanguage),
                    )
                    .group(Group::Interface)
                    .icon(Icon::Language),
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
                    .group(Group::Interface)
                    .icon(Icon::Export),
                );
            }
            if self.can_collapse_meeting() {
                rows.push(
                    Row::new(
                        "Collapse",
                        "Свернуть",
                        "compact компактный",
                        Panel(P::Collapse),
                    )
                    .group(Group::Interface)
                    .icon(Icon::Collapse),
                );
            }
        }
        let position = Row::position(
            self.position_locked,
            Command::Position(!self.position_locked),
        );
        rows.push(if self.position_saving {
            position.unavailable("Saving it now", "Сохраняем")
        } else {
            position
        });
        rows.push(
            Row::new(
                "Hide Freely",
                "Скрыть Freely",
                "window окно",
                Panel(P::Hide),
            )
            .group(Group::Interface)
            .icon(Icon::Hide)
            .shortcut("⌘W"),
        );
        if self.session_running && self.end_confirmation.is_none() {
            rows.push(Row::end_meeting(Panel(P::End)));
        }
        rows
    }

    /// Why a command for the answer on screen has to wait, when the answer
    /// itself is there.
    fn answer_refusal(&self, copy: bool, clear: bool) -> Option<(&'static str, &'static str)> {
        let controls = self.session.answer_controls;
        controls
            .displayed
            .filter(|_| !self.session.answer.is_empty())?;
        if self.session.system_paused || (!copy && self.session.status == SessionStatus::Paused) {
            return Some(("Resume the meeting first", "Сначала продолжите встречу"));
        }
        if self.screen_picker.blocks_questions() {
            return Some(self.question_blocker());
        }
        (clear && controls.stop.is_some() && !controls.frozen)
            .then_some(("Stop the answer first", "Сначала остановите ответ"))
    }

    fn presentation_rows(&self) -> Vec<Row<Command>> {
        let mut rows = Vec::new();
        if self.presentation_picker.is_open() {
            rows.push(
                Row::new(
                    "Close Presentation settings",
                    "Закрыть настройки презентации",
                    "share показ presentation презентация",
                    Command::ClosePresentation,
                )
                .group(Group::Sharing)
                .icon(Icon::Close),
            );
        } else if self.presentation_status().is_some() {
            rows.push(
                Row::new(
                    "Presentation…",
                    "Презентация…",
                    "share показ",
                    Command::Presentation,
                )
                .group(Group::Sharing)
                .icon(Icon::Present),
            );
        }
        if self
            .presentation_picker
            .can_stop(self.presentation_status())
        {
            rows.push(
                Row::new(
                    "Stop Presentation",
                    "Остановить презентацию",
                    "share показ end",
                    Command::StopPresentation,
                )
                .group(Group::Sharing)
                .icon(Icon::Stop),
            );
        }
        rows
    }

    fn setup_editor(&self) -> Option<(SetupEditor, bool)> {
        use SetupEditor::*;
        Some(if self.grok_build_settings.open {
            (GrokBuild, true)
        } else if self.chatgpt_settings.open {
            (ChatGpt, true)
        } else if self.cloud_speech.open {
            (CloudSpeech, true)
        } else if self.meeting_context.notes_open() {
            (MeetingContext, true)
        } else if self.custom_answers.open {
            (CustomAnswers, true)
        } else if self.api_answers.as_ref().is_some_and(|api| api.open) {
            (ApiAnswers, true)
        } else if self.local_answers.as_ref().is_some_and(|local| local.open) {
            (LocalAnswers, true)
        } else {
            return None;
        })
    }

    pub(super) fn escape_state(&self) -> EscapeState {
        let setup = !self.session_running && self.preparation.is_some();
        EscapeState {
            actions: self.actions.is_some(),
            selection: self.copy_selection_id().is_some(),
            screen_context: self.screen_picker.is_open(),
            presentation: self.presentation_picker.is_open(),
            end: self
                .end_confirmation
                .as_ref()
                .map(|end| end.back_revision()),
            stop_cloud: self.stop_cloud_question_shown(),
            consent: self.cloud_speech.consent_id().filter(|_| setup),
            editor: self.setup_editor().filter(|_| setup),
            page: self
                .preparation
                .as_ref()
                .filter(|_| setup)
                .map(|prep| prep.page),
        }
    }

    /// Plain Escape: clear a reading selection here, or return the Back
    /// message of the innermost layer. Hide only at the base of the panel.
    pub(crate) fn escape(&mut self) -> Option<Message> {
        Some(match escape_layer(self.escape_state()) {
            EscapeLayer::Actions => Message::Actions(Input::Dismiss),
            EscapeLayer::Selection => {
                self.selection = None;
                return None;
            }
            EscapeLayer::ScreenContext => Message::ScreenContext(self.screen_picker.back_action()),
            EscapeLayer::Presentation => Message::Presentation(presentation::Action::Close),
            EscapeLayer::KeepMeeting(revision) => Message::EndChoice(revision, EndChoice::Cancel),
            EscapeLayer::CancelStopCloud => {
                Message::MeetingUi(MeetingUiAction::CancelStopCloudAudio)
            }
            EscapeLayer::CloudConsent(request) => Message::CloudSpeech(
                cloud_speech_ui::Action::Consent(ConsentDecision::Cancel(request)),
            ),
            EscapeLayer::Editor(editor) => editor.back(),
            EscapeLayer::GuideBack(page) => Message::Welcome(welcome::Action::Back(page)),
            EscapeLayer::Busy => return None,
            EscapeLayer::Hide => Message::Action(ShellAction::Hide),
        })
    }

    pub(crate) fn dismiss_actions(&mut self, panel: &NativePanel, restore: bool) {
        if let Some(state) = self.actions.take() {
            // The end choices keep the question hidden under the palette.
            panel.end_actions(
                self.session_running && !self.compact_meeting && self.end_confirmation.is_none(),
                restore && state.restore_question,
            );
        }
    }

    /// `from_strip` says that the panel was the strip when the list opened.
    pub(crate) fn handle_actions(&mut self, input: Input, panel: &NativePanel, from_strip: bool) {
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
                    from_strip,
                });
            }
            return;
        }
        if !self.actions_current() {
            self.dismiss_actions(panel, false);
            return;
        }
        let Some(state) = &mut self.actions else {
            return;
        };
        let strip = state.from_strip;
        let (turn, action) = match state.menu.input(input) {
            Effect::Stay => return,
            Effect::Close => (StripTurn::After, None),
            Effect::Invoke(action) => (action.strip_turn(), Some(action.message())),
        };
        self.dismiss_actions(panel, true);
        let back = |at| (strip && turn == at).then_some(Message::BackToStrip);
        for message in [back(StripTurn::Before), action, back(StripTurn::After)]
            .into_iter()
            .flatten()
        {
            let _ = self.send.send(message);
        }
    }

    pub(crate) fn can_show_actions(&self) -> bool {
        self.action_scope().is_some()
    }

    /// Rows follow the meeting while the palette is open; a replaced row
    /// set retires clicks and accessibility presses for the old one.
    pub(super) fn render_actions(&mut self, window: &Window) -> Option<Div> {
        if self.actions_current() {
            let rows = self.rows();
            if let Some(state) = &mut self.actions {
                state.menu.refresh(rows);
            }
        }
        let menu = &self.actions.as_ref()?.menu;
        let send = self.send.clone();
        let language = self.settings_language();
        let accessibility = self.accessibility.clone().map(AccessibilityFrame::new);
        let overlay = menu.render_with_marks(
            window,
            theme(),
            move |input, _, _| {
                let _ = send.send(Message::Actions(input));
            },
            |id, index, label, enabled| {
                // The name carries the words at the end of the row, such as
                // the reason an unavailable one is dimmed.
                let frame = accessibility.as_ref()?;
                let identifier = menu.row_action(index).map_or_else(
                    || format!("freely-action-row-{index}"),
                    |command| command.identifier(index),
                );
                let label = match menu.row_aside(index) {
                    Some(aside) => format!("{} · {aside}", label.trim_end_matches('…')),
                    None => label.to_string(),
                };
                Some(
                    frame
                        .choice_marker_with_state(
                            identifier,
                            label,
                            Choice::MenuRow(id, index),
                            ControlState::mark(Mark::Disclosure, false).enabled(enabled),
                        )
                        .into_any_element(),
                )
            },
            || {
                let frame = accessibility.as_ref()?;
                Some(
                    frame
                        .actions_close_marker(
                            text(language, "Close Actions", "Закрыть действия").into(),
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
    use freely_desktop::answer_actions::AnswerAction;
    use freely_mac_host::protocol::{AnswerControls, AudioSourceActivity, SessionSnapshot};

    fn invoke(view: &PanelView, query: &str) -> Option<Message> {
        let mut menu = Menu::new(view.rows(), !query.is_ascii());
        menu.input(Input::Type(query.to_owned()));
        match menu.input(Input::Enter) {
            Effect::Invoke(command) => Some(command.message()),
            _ => None,
        }
    }

    #[test]
    fn escape_closes_the_innermost_layer_before_hiding_the_panel() {
        let revision = Uuid::new_v4();
        let all = EscapeState {
            actions: true,
            selection: true,
            screen_context: true,
            presentation: true,
            end: Some(Some(revision)),
            stop_cloud: true,
            consent: Some([7; 16]),
            editor: Some((SetupEditor::ApiAnswers, true)),
            page: Some(SetupPage::Speech),
        };
        let mut state = all;
        let mut order = Vec::new();
        loop {
            let layer = escape_layer(state);
            order.push(layer);
            match layer {
                EscapeLayer::Actions => state.actions = false,
                EscapeLayer::Selection => state.selection = false,
                EscapeLayer::ScreenContext => state.screen_context = false,
                EscapeLayer::Presentation => state.presentation = false,
                EscapeLayer::KeepMeeting(_) => state.end = None,
                EscapeLayer::CancelStopCloud => state.stop_cloud = false,
                EscapeLayer::CloudConsent(_) => state.consent = None,
                EscapeLayer::Editor(_) => state.editor = None,
                EscapeLayer::GuideBack(_) => state.page = Some(SetupPage::Welcome),
                EscapeLayer::Busy | EscapeLayer::Hide => break,
            }
        }
        assert_eq!(
            order,
            [
                EscapeLayer::Actions,
                EscapeLayer::Selection,
                EscapeLayer::ScreenContext,
                EscapeLayer::Presentation,
                EscapeLayer::KeepMeeting(revision),
                EscapeLayer::CancelStopCloud,
                EscapeLayer::CloudConsent([7; 16]),
                EscapeLayer::Editor(SetupEditor::ApiAnswers),
                EscapeLayer::GuideBack(SetupPage::Speech),
                EscapeLayer::Hide,
            ]
        );
    }

    #[test]
    fn escape_waits_for_a_busy_layer_and_hides_only_at_the_base() {
        let busy_end = EscapeState {
            end: Some(None),
            page: Some(SetupPage::Speech),
            ..Default::default()
        };
        assert_eq!(escape_layer(busy_end), EscapeLayer::Busy);
        let saving_editor = EscapeState {
            editor: Some((SetupEditor::MeetingContext, false)),
            ..Default::default()
        };
        assert_eq!(escape_layer(saving_editor), EscapeLayer::Busy);
        for page in [SetupPage::Welcome, SetupPage::Preparation] {
            let base = EscapeState {
                page: Some(page),
                ..Default::default()
            };
            assert_eq!(escape_layer(base), EscapeLayer::Hide);
        }
        assert_eq!(escape_layer(EscapeState::default()), EscapeLayer::Hide);
    }

    #[test]
    fn escape_in_a_meeting_keeps_it_running_from_the_end_sheet_then_hides() {
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            ..Default::default()
        });
        view.confirm_end();
        let Some(Message::EndChoice(revision, EndChoice::Cancel)) = view.escape() else {
            panic!("Escape must keep the meeting running first");
        };
        assert!(matches!(
            view.choose_end(revision, EndChoice::Cancel),
            Some(crate::view::EndChoiceEffect::Cancelled)
        ));
        assert!(matches!(
            view.escape(),
            Some(Message::Action(ShellAction::Hide))
        ));
    }

    #[test]
    fn the_palette_stays_over_the_end_choices_and_offers_keep_meeting_running() {
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            ..Default::default()
        });
        assert!(matches!(
            invoke(&view, "End meeting"),
            Some(Message::ConfirmEnd)
        ));
        view.confirm_end();
        assert!(view.action_scope().is_some());
        let Some(Message::EndChoice(_, EndChoice::Cancel)) = invoke(&view, "Keep meeting running")
        else {
            panic!("the end choices must offer Keep meeting running");
        };
        assert!(!matches!(
            invoke(&view, "End meeting"),
            Some(Message::ConfirmEnd)
        ));
        // The question editor is hidden under the end choices, and the
        // answer and transcript are not on screen.
        assert!(invoke(&view, "Focus question").is_none());
        for query in ["copy answer", "transcript", "jump to latest"] {
            let mut menu = Menu::new(view.rows(), false);
            menu.input(Input::Type(query.into()));
            assert_eq!(menu.selection_text(), "No matching actions", "{query}");
        }
    }

    #[test]
    fn the_idle_palette_starts_a_meeting_opens_settings_and_checks_for_updates() {
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            ..Default::default()
        });
        view.update_session(false, SessionSnapshot::default());
        assert!(matches!(
            invoke(&view, "Check for updates"),
            Some(Message::CheckUpdates)
        ));
        assert!(matches!(
            invoke(&view, "Настройки"),
            Some(Message::OpenSettingsSection(SettingsSection::Interface))
        ));
        let mut menu = Menu::new(view.rows(), false);
        menu.input(Input::Type("start meeting".into()));
        if view.can_request_start() {
            assert!(matches!(
                menu.input(Input::Enter),
                Effect::Invoke(Command::StartMeeting)
            ));
        } else {
            // Unavailable, but still listed with the reason.
            assert!(matches!(menu.input(Input::Enter), Effect::Stay));
            assert!(menu
                .selection_text()
                .ends_with(" · Finish the checks on this page first"));
        }
    }

    #[test]
    fn every_suggested_search_finds_a_command_before_and_during_a_meeting() {
        // The empty result offers these words, so each must lead somewhere.
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            microphone_activity: AudioSourceActivity::Medium,
            ..Default::default()
        });
        for _ in 0..2 {
            for query in [
                "audio",
                "screen",
                "answer",
                "settings",
                "звук",
                "экран",
                "ответ",
                "настройки",
            ] {
                let mut menu = Menu::new(view.rows(), false);
                menu.input(Input::Type(query.into()));
                assert_ne!(menu.selection_text(), "No matching actions", "{query}");
            }
            view.update_session(false, SessionSnapshot::default());
        }
    }

    #[test]
    fn clearing_an_answer_asks_in_the_sheet_and_only_for_that_answer() {
        let first = [1; 16];
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            answer: "An answer".into(),
            answer_controls: AnswerControls {
                displayed: Some(first),
                ..Default::default()
            },
            ..Default::default()
        });
        let mut menu = Menu::new(view.rows(), false);
        menu.input(Input::Type("clear answer".into()));
        assert!(matches!(menu.input(Input::Enter), Effect::Stay));
        let asked = menu.selection_text();
        assert!(asked.starts_with("Clear this answer?"), "{asked}");
        assert!(asked.ends_with("It can't be brought back"), "{asked}");
        // Another answer arrives while the question shows: it is not the
        // one that was asked about.
        view.session.answer_controls.displayed = Some([2; 16]);
        menu.refresh(view.rows());
        assert!(matches!(menu.input(Input::Enter), Effect::Stay));
        assert!(matches!(
            menu.input(Input::Enter),
            Effect::Invoke(Command::Answer(AnswerControl::Displayed(
                AnswerAction::Clear,
                id
            ))) if id == [2; 16]
        ));
    }

    #[test]
    fn commands_that_have_to_wait_stay_listed_with_the_true_reason() {
        let answer = [1; 16];
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            answer: "An answer".into(),
            answer_controls: AnswerControls {
                displayed: Some(answer),
                stop: Some(answer),
                ..Default::default()
            },
            ..Default::default()
        });
        let said = |view: &PanelView, query: &str| {
            let mut menu = Menu::new(view.rows(), false);
            menu.input(Input::Type(query.to_owned()));
            menu.selection_text()
        };
        // While it is written there is an answer; it just cannot go yet.
        assert!(said(&view, "clear answer").ends_with(" · Stop the answer first"));
        view.session.status = SessionStatus::Paused;
        view.session.answer_controls.stop = None;
        for name in ["What to say", "Clarify", "Pin answer", "Clear answer"] {
            let text = said(&view, name);
            assert!(text.starts_with(name), "{text}");
            assert!(text.ends_with(" · Resume the meeting first"), "{text}");
        }
        view.session.answer.clear();
        view.session.answer_controls = Default::default();
        assert!(said(&view, "clear answer").ends_with(" · No answer available"));
        view.position_saving = true;
        assert!(said(&view, "position").starts_with("Lock position · "));
    }

    #[test]
    fn a_command_from_the_strip_gives_it_back_unless_it_needs_the_panel() {
        use MeetingPanelControl as P;
        for command in [
            Command::Quick(MeetingQuickAction::Say),
            Command::Panel(P::SetCapturePrivacy(true)),
            Command::Position(true),
            Command::CloseScreen,
        ] {
            assert_eq!(command.strip_turn(), StripTurn::After);
        }
        // Keep meeting running, and closing Settings, lead back to the strip.
        for command in [P::End, P::SharingPrivacy, P::NextAnswerLanguage, P::Hide] {
            assert_eq!(Command::Panel(command).strip_turn(), StripTurn::Before);
        }
        for command in [
            Command::Screen,
            Command::Presentation,
            Command::Panel(P::SelectRoute(Route::Transcript)),
            Command::Panel(P::FocusQuestion),
            // It asks first, and the question stands on the page.
            Command::MeetingUi(MeetingUiAction::ReviewStopCloudAudio),
        ] {
            assert_eq!(command.strip_turn(), StripTurn::Never);
        }
    }

    #[test]
    fn stop_sending_audio_asks_first_like_the_cloud_chip() {
        let view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            cloud_speech_active: true,
            ..Default::default()
        });
        assert!(view
            .meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech)
            .is_some());
        for query in ["Stop sending audio", "Остановить отправку звука"] {
            assert!(
                matches!(
                    invoke(&view, query),
                    Some(Message::MeetingUi(MeetingUiAction::ReviewStopCloudAudio))
                ),
                "{query}"
            );
        }
    }

    #[test]
    fn the_palette_names_every_settings_section_as_the_window_does() {
        let mut view = super::super::tests::active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some(Uuid::new_v4().to_string()),
            ..Default::default()
        });
        view.update_session(false, SessionSnapshot::default());
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            for (section, name) in crate::settings_window::settings_sections(language) {
                let row = format!("{name}…");
                assert!(
                    matches!(
                        invoke(&view, &row),
                        Some(Message::OpenSettingsSection(opened)) if opened == section
                    ),
                    "{row}"
                );
            }
        }
        // The palette lists the sections in the window's order.
        let names: Vec<_> = Row::settings(SettingsSection::ALL)
            .map(|row| row.action().copied())
            .collect();
        assert_eq!(
            names,
            SettingsSection::ALL.map(Some).to_vec(),
            "one row per section, in order"
        );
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
            invoke(&view, "Hide Freely for full-display"),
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
            from_strip: false,
        });
        snapshot.microphone_activity = AudioSourceActivity::Paused;
        view.update_session(true, snapshot.clone());
        assert!(view.meeting_audio_control(control.action).is_none());
        snapshot.diagnostics_session_id = Some(Uuid::new_v4().to_string());
        view.update_session(true, snapshot);
        assert!(!view.actions_current());
    }
}
