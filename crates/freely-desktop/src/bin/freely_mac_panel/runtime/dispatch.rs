//! Route messages on the main thread. Grouped handlers revalidate the
//! originating session, window, or revision before applying a delayed action.

use super::{Flow, PanelRuntime};
use crate::native::provider_fields::Field;
use crate::settings_window::SettingsScope;
use crate::Message;
use freely_mac_host::protocol::{PanelCommand, ShellAction};
use gpui::AsyncApp;

impl PanelRuntime {
    pub(super) fn dispatch(&mut self, cx: &mut AsyncApp, message: Message) -> anyhow::Result<Flow> {
        // A verification can finish after ordering out the panel. Defer its
        // publication until the owning editor is visible to recheck it.
        if self.hidden
            && matches!(
                message,
                Message::ApiAnswerFinished(..)
                    | Message::LocalAnswerFinished(..)
                    | Message::CustomAnswerFinished(..)
                    | Message::CloudSpeechFinished(..)
            )
        {
            self.deferred_verifications.push(message);
            return Ok(Flow::Continue);
        }
        if self.panel.actions_open() && !message.keeps_actions_open() {
            self.window.update(cx, |view, _, cx| {
                view.dismiss_actions(&self.panel, false);
                cx.notify();
            })?;
        }
        // Commands can change the running state. Each handler sees the latest
        // published GPUI state before processing the next item in the queue.
        let running = self.session_running(cx)?;
        match message {
            Message::Command(command) => return self.host_command(cx, command, running),
            Message::ParentClosed => return Ok(Flow::ParentClosed),

            Message::Actions(input) => self.actions(cx, input, running)?,
            Message::SetPositionLock(locked) => self.set_position_lock(cx, locked)?,
            Message::SetCapturePrivacy(enabled) => self.set_capture_privacy(cx, enabled)?,
            Message::Chrome(action) => self.chrome(cx, action, running)?,
            Message::FocusReading => self.focus_reading(running),
            Message::SelectAllReading => self.select_all_reading(cx, running)?,
            Message::CopySelection(expected) => self.copy_selection(cx, running, expected)?,
            Message::CopyDisplayedAnswer => self.copy_displayed_answer(cx, running)?,
            Message::RefreshAppearance => self.refresh_appearance(cx)?,
            Message::SelectRoute(route) => self.change_route(cx, route)?,
            Message::FocusProviderField(row) => self.focus_provider_field(cx, row, running)?,
            Message::FindModel => self.panel.focus_speech_model(),
            Message::FieldTyped(field) => self.window.update(cx, |view, _, cx| {
                if field == Field::Model {
                    view.find_model(&self.panel.speech_model());
                    if view.model_search().is_some() {
                        // The page is as long as what was found. The field
                        // stays in sight, with the first models under it.
                        view.provider_fields.show(Field::Model);
                    }
                }
                view.typed_in(field, &self.panel);
                cx.notify();
            })?,
            Message::FieldFocusChanged => {
                // A click leaves the keyboard with the page: Return stays with
                // the page's next step instead of the control under the mouse.
                let writing = self.panel.field_has_keyboard();
                self.window.update(cx, |view, window, cx| {
                    if !writing {
                        view.focus_setup(window);
                    }
                    cx.notify();
                })?
            }
            Message::PageStep => {
                let step = self.window.read_with(cx, |view, _| view.page_step())?;
                if let Some(step) = step.filter(|_| !self.hidden) {
                    return self.dispatch(cx, step);
                }
            }
            Message::FocusPanelControl { backwards } => self.focus_control(cx, backwards)?,
            Message::JumpToLatest => self.jump_to_latest(cx)?,
            Message::ReadOn => self.window.update(cx, |view, _, cx| {
                view.read_on();
                cx.notify();
            })?,
            Message::SetCompactMeeting(compact) => {
                if self.desktop && running && self.panel.window.isVisible() {
                    self.set_compact(cx, compact)?;
                }
            }
            Message::BackToStrip => self.back_to_strip(cx, running)?,
            Message::PanelDragStarted { origin, compact } => {
                self.begin_drag(cx, origin, compact)?
            }
            Message::PanelDragEnded => self.drag_ended(cx)?,
            Message::DisplaysChanged => self.displays_changed(),

            Message::SettingsShortcut => self.settings_shortcut(cx, running)?,
            Message::OpenSettingsSection(section) => {
                self.window
                    .update(cx, |view, _, _| view.settings_retry = Some(section))?;
                self.open_settings(cx, SettingsScope::Preparation, Some(section))?
            }
            Message::OpenMeetingPrivacy => {
                self.open_settings(cx, SettingsScope::MeetingPrivacy, None)?
            }
            Message::OpenNextMeetingAnswerLanguage => {
                self.open_settings(cx, SettingsScope::MeetingAnswerLanguage, None)?
            }
            Message::CloseSettingsWindow(id) => self.dismiss_settings(cx, id)?,
            Message::Settings(control) => self.settings_control(cx, control)?,
            Message::SettingsMeetingContext(id, action) => {
                self.settings_context(cx, id, action, running)?
            }
            Message::ProfileImported(id, revision, result) => {
                self.profile_imported(cx, id, revision, result, running)?
            }

            Message::CheckUpdates => self.check_updates(cx, running)?,
            Message::UpdateChecked(revision, status) => {
                self.update_checked(cx, revision, status, running)?
            }
            Message::IdleMenuLanguageChanged(language) => self.refresh_menu(language, running),
            Message::Quit => {
                if self.desktop && !running {
                    super::publish(&freely_mac_host::protocol::PanelEvent::Quit)?;
                }
            }
            Message::ProbeFinished => self.probing = false,

            Message::Welcome(action) => self.welcome(cx, action, running)?,
            Message::RequestStartPrepared => self.request_start(cx, running)?,
            Message::SetupChoice(choice) => self.setup_choice(cx, choice, running)?,
            Message::ModelControl(control) => self.model_control(cx, control, running)?,
            Message::ModelProgress(identity, progress) => {
                self.model_progress(cx, identity, progress)?
            }
            Message::ModelFinished(identity, state) => self.model_finished(cx, identity, state)?,
            Message::MeetingContext(action) => self.meeting_context(cx, action, running)?,
            Message::ContextText => self.window.update(cx, |_, _, cx| cx.notify())?,
            Message::LocalAnswer(action) => self.local_answer(cx, action)?,
            Message::LocalAnswerFinished(revision, finished) => {
                self.local_finished(cx, revision, finished)?
            }
            Message::ApiAnswer(action) => self.api_answer(cx, action)?,
            Message::ApiAnswerFinished(revision, finished) => {
                self.api_finished(cx, revision, finished)?
            }
            Message::CustomAnswer(action) => self.custom_answer(cx, action)?,
            Message::CustomAnswerFinished(revision, finished) => {
                self.custom_finished(cx, revision, finished)?
            }
            Message::CloudSpeech(action) => self.cloud_speech(cx, action)?,
            Message::CloudSpeechFinished(revision, finished) => {
                self.speech_finished(cx, revision, finished)?
            }
            Message::ChatGptSettings(action) => self.chatgpt(cx, action)?,
            Message::GrokBuildSettings(action) => self.grok_build(cx, action)?,
            Message::OpenOfficialPage(page) => crate::official_page::open(page),

            Message::Escape => {
                // The view resolves the innermost layer; its Back runs through
                // the same guarded handler as the visible control.
                let back = self.window.update(cx, |view, window, cx| {
                    let mut back = view.escape();
                    // The choices behind a row of Prepare close before the
                    // panel does.
                    if matches!(back, Some(Message::Action(ShellAction::Hide)))
                        && view.close_setup_section()
                    {
                        view.focus_setup(window);
                        back = None;
                    }
                    cx.notify();
                    back
                })?;
                if let Some(back) = back {
                    return self.dispatch(cx, back);
                }
            }
            Message::Action(action) => self.shell_action(cx, action)?,
            Message::DisplayedAnswer(action, generation) => {
                self.displayed_answer(cx, action, generation, running)?
            }
            Message::MeetingAudio(control) => self.audio_control(cx, control, running)?,
            Message::RetryMeetingAudio(control) => self.retry_audio(cx, control, running)?,
            Message::RetryAllMeetingAudio(controls) => {
                for control in controls {
                    self.retry_audio(cx, control, running)?;
                }
            }
            Message::MeetingUi(action) => self.meeting_ui(cx, action, running)?,
            Message::SubmitDraft(session, submitted) => {
                self.submit_draft(cx, session, submitted, running)?
            }
            Message::QuestionEditor(state) => self.window.update(cx, |view, _, cx| {
                view.page.editor = state;
                cx.notify();
            })?,
            Message::AnswerThis(question) => self.answer_this(cx, question, running)?,
            Message::OpenMeetingFix(fix) => self.open_meeting_fix(cx, fix, running)?,
            Message::ScreenContext(action) => self.screen_action(cx, action)?,
            Message::Presentation(action) => self.presentation_action(cx, action)?,
            Message::ConfirmEnd => self.confirm_end(cx, false)?,
            Message::EndChoice(revision, choice) => self.end_choice(cx, revision, choice)?,
            Message::TranscriptDestination(revision, result) => {
                self.transcript_destination(cx, revision, result)?
            }
            Message::ChooseDiagnostics(origin) => self.choose_diagnostics(cx, origin)?,
            Message::DiagnosticsDestination { request_id, result } => {
                self.diagnostics_destination(cx, request_id, result)?
            }
        }
        Ok(Flow::Continue)
    }

    fn host_command(
        &mut self,
        cx: &mut AsyncApp,
        command: PanelCommand,
        running: bool,
    ) -> anyhow::Result<Flow> {
        use PanelCommand::*;
        match command {
            Show(launch) => self.restore(cx, *launch)?,
            Hide { revision } => self.conceal(cx, revision)?,
            Shutdown { revision } => {
                if revision >= self.revision {
                    return Ok(Flow::Shutdown(revision));
                }
            }
            RevealPrimary { revision } => self.reveal(cx, revision)?,
            FocusQuestion => {
                if !self.desktop || running {
                    self.focus_question(cx)?;
                }
            }
            ShowAnswer { asked } => self.show_requested_answer(cx, asked)?,
            Session { running, snapshot } => self.update_session(cx, running, *snapshot)?,
            MeetingStarted(request_id) => self.meeting_started(cx, request_id)?,
            MeetingShortcut {
                revision,
                session_id,
                shortcut,
            } => self.shortcut(cx, revision, &session_id, shortcut, running)?,
            ConfirmEnd => self.confirm_end(cx, true)?,
            ProbePassive => self.request_probe(cx),

            PositionLockResult(result) => self.position_saved(cx, result)?,
            PanelOpacityResult(result) => self.opacity_saved(cx, result)?,
            TextSizeResult(result) => self.text_size_saved(cx, result)?,
            HintShortcutStatus(status) => {
                self.hint_status(cx, status)?;
                // The empty question field names the shortcut.
                self.window.read_with(cx, |view, _| {
                    self.panel.set_question_prompt(&view.question_prompt());
                })?;
            }
            ToggleShortcutStatus(status) => self.toggle_status(cx, status, running)?,
            HintShortcutResult(result) => self.hint_saved(cx, result)?,
            AnswerLanguageResult { request_id, result } => {
                self.answer_language_saved(cx, request_id, result)?
            }
            WhisperLanguageResult { request_id, result } => {
                self.whisper_language_saved(cx, request_id, result)?
            }
            DisplayShareRecovery { revision, status } => {
                self.recovery_status(cx, revision, status)?
            }
            DisplaySharePreparationFailed { revision } => self.recovery_failed(cx, revision)?,

            LocalSpeechModelResult(result) => self.speech_model_saved(cx, result, running)?,
            MeetingContextResult(result) => self.context_saved(cx, result)?,
            LocalAnswerSettingsResult(result) => self.local_saved(cx, result)?,
            ApiAnswerSettingsResult(result) => self.api_saved(cx, result)?,
            CustomAnswerSettingsResult(result) => self.custom_saved(cx, result)?,
            CloudSpeechSettingsResult(result) => {
                if self.speech_saved(cx, result)? && !running {
                    self.reload_local_model(cx)?;
                }
            }
            ChatGptSettings { request_id, event } => {
                self.chatgpt_received(cx, request_id, event, running)?
            }
            GrokBuildSettings { request_id, event } => {
                self.grok_received(cx, request_id, event, running)?
            }

            ScreenContext(reply) => self.screen_reply(cx, reply)?,
            Presentation(reply) => self.presentation_reply(cx, reply)?,
            TranscriptExportFailed(error) => self.export_failed(cx, error)?,
            PreparationDiagnostics {
                request_id,
                host_error,
            } => self.preparation_diagnostics(cx, request_id, host_error)?,
            DiagnosticsResult(reply) => self.diagnostics_result(cx, reply)?,
        }
        Ok(Flow::Continue)
    }
}
