//! Derive controls from the current meeting and recheck them when invoked.
//! Mouse, keyboard, global hint, the action menu, and UIA share these gates.
use super::meeting_layout::{AnswerRequest, Copied};
use super::{screen_context, CloudAudio, LiveMeeting, MeetingFile, SetupWindow, SourceAction};
use freely_app::{AnswerControls, AnswerEdit, AnswerRetry, QuickAction};
use freely_core::{AudioSource, GenerationId, SessionPhase};
use freely_desktop::answer_actions::AnswerAction;
use gpui::{Context, Focusable, Window};
use tokio::runtime::Handle;
use uuid::Uuid;

impl LiveMeeting {
    /// Asks for a quick action. As for the other requests below, only one the
    /// meeting took is remembered: one dropped on the way gets no answer, so
    /// noting it would leave the card waiting and give its name to the next
    /// automatic answer.
    pub(super) fn ask_quick_action(&mut self, action: QuickAction, runtime: &Handle) {
        if self.meeting.quick_action(action, runtime) {
            self.note_request(AnswerRequest::Quick(action));
        }
    }

    /// Says whether the meeting took the question.
    pub(super) fn ask_question(&mut self, question: &str, runtime: &Handle) -> bool {
        let taken = self.meeting.ask_question(question, runtime);
        if taken {
            self.note_request(AnswerRequest::Question(question.to_owned()));
        }
        taken
    }

    pub(super) fn ask_again(&mut self, generation: GenerationId, runtime: &Handle) {
        if self.meeting.retry_text_answer(generation, runtime) {
            self.note_retry(generation);
        }
    }

    /// A detailed answer is a new request, as deliberate as Ask. The other
    /// edits change the shown answer in place.
    pub(super) fn edit_answer(
        &mut self,
        generation: GenerationId,
        edit: AnswerEdit,
        runtime: &Handle,
    ) {
        if self.meeting.edit_answer(generation, edit, runtime) && edit == AnswerEdit::Detailed {
            self.note_request(AnswerRequest::Detailed);
        }
    }

    /// Remembers an explicit request the meeting took: the page names it,
    /// preferences close and Answer opens. Automatic answers never move the
    /// panel.
    pub(super) fn note_request(&mut self, request: AnswerRequest) {
        self.preferences_open = false;
        self.presentation.leave_page();
        self.view
            .note_request(request, self.answer_ids(), self.status.refusal_revision);
    }

    /// Retry asks again for the answer behind `generation`, a request as
    /// deliberate as Ask. The card names it as before when this window knows
    /// what was asked; either way the answer comes into view.
    fn note_retry(&mut self, generation: GenerationId) {
        match self.view.request_for(generation).cloned() {
            Some(request) => self.note_request(request),
            None => {
                self.preferences_open = false;
                self.view.note_unnamed_request();
            }
        }
    }

    /// The running and the shown answer, which a new request must differ
    /// from.
    pub(super) fn answer_ids(&self) -> [Option<GenerationId>; 2] {
        [
            self.answer.controls.stop,
            self.answer.presentation.displayed().map(|state| state.id()),
        ]
    }

    /// A page about the screen or Presentation stands in the place of the
    /// answer and holds a choice the user has not finished.
    pub(super) fn setup_sheet_open(&self) -> bool {
        self.presentation.picker.is_some() || self.screen_control.on_page(self.status.phase)
    }

    /// Whether a page about the screen holds back every other question.
    pub(super) fn screen_blocks(&self) -> bool {
        self.screen_control.blocks_questions(self.status.phase)
    }

    /// Closes the pages that a new one takes the place of. Only one of them
    /// is open at a time, so none waits unseen behind another.
    pub(super) fn leave_pages(&mut self) {
        self.preferences_open = false;
        self.presentation.close_page();
    }

    pub(super) fn summary_id(&self) -> Option<GenerationId> {
        self.answer
            .written_summary
            .as_ref()
            .map(|summary| summary.generation)
    }

    pub(super) fn can_export(&self, kind: MeetingFile) -> bool {
        match kind {
            MeetingFile::Transcript => {
                !self.transcript.segments.is_empty() || !self.transcript.gaps.is_empty()
            }
            MeetingFile::Summary => self.summary_id().is_some(),
            MeetingFile::TranscriptAndSummary => {
                self.can_export(MeetingFile::Transcript) && self.can_export(MeetingFile::Summary)
            }
        }
    }

    fn can_control_answer(&self) -> bool {
        self.has_answers && !self.confirm_end && !self.saving && !self.screen_blocks()
    }

    pub(super) fn can_request_answer(&self) -> bool {
        self.can_control_answer() && self.could_request_answer()
    }

    /// The same while the End page is open, which can ask for the summary.
    pub(super) fn could_request_answer(&self) -> bool {
        self.has_answers
            && !self.screen_blocks()
            && !self.status.system_paused
            && self.cloud_audio != CloudAudio::Revoking
            && (screen_context::active(self.status.phase) || self.only_answers())
    }

    /// Cloud audio was stopped for good. Nothing listens any more and nobody
    /// can resume, but what was said can still be asked about.
    pub(super) fn only_answers(&self) -> bool {
        self.status.phase == SessionPhase::Paused
            && self.cloud_audio == CloudAudio::Revoked
            && !self.status.system_paused
    }

    /// Paused until somebody resumes it.
    pub(super) fn waits_for_resume(&self) -> bool {
        self.status.system_paused
            || (self.status.phase == SessionPhase::Paused && !self.only_answers())
    }

    pub(super) fn answer_action(&self, action: AnswerAction) -> Option<GenerationId> {
        // The strip shows the first words of an answer and offers only Copy.
        if (!self.expanded && action != AnswerAction::Copy)
            || !self.can_control_answer()
            || self.cloud_audio == CloudAudio::Revoking
            || (action == AnswerAction::Clear && self.answer.controls.stop.is_some())
            || (action != AnswerAction::Copy && self.waits_for_resume())
            // The words are still here after the meeting broke off.
            || !(action == AnswerAction::Copy && self.broke_off()
                || matches!(
                    self.status.phase,
                    SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused
                ))
        {
            return None;
        }
        let answer = self.answer.presentation.displayed()?;
        action
            .available(
                &answer.text,
                self.answer.presentation.is_pinned(),
                self.answer.can_detail(),
            )
            .then_some(answer.id())
    }

    pub(super) fn answer_controls(&self) -> AnswerControls {
        if !self.can_control_answer() {
            return AnswerControls::default();
        }
        let mut controls = self.answer.controls;
        controls.retry = controls.retry.filter(|retry| {
            !self.answer.presentation.is_pinned()
                && self.can_request_answer()
                && match retry {
                    AnswerRetry::Text(_) => true,
                    AnswerRetry::Screen(generation) => {
                        self.meeting.screen.recipient().is_some()
                            && (!self.meeting.is_isolated()
                                || self.meeting.can_retry_screen(*generation))
                    }
                }
        });
        controls
    }

    pub(super) fn is_compact(&self) -> bool {
        !self.expanded && !self.confirm_end
    }

    pub(super) fn can_jump_to_latest(&self) -> bool {
        self.expanded
            && !self.saving
            && !self.confirm_end
            && (self.transcript_selection.is_some() || self.can_export(MeetingFile::Transcript))
    }

    pub(super) fn pause_control_phase(&self) -> Option<SessionPhase> {
        (!self.confirm_end
            && !self.saving
            && matches!(self.cloud_audio, CloudAudio::Local | CloudAudio::Sharing)
            && matches!(
                self.status.phase,
                SessionPhase::Running | SessionPhase::Paused
            ))
        .then_some(self.status.phase)
    }

    pub(super) fn can_revoke_cloud_speech(&self) -> bool {
        // Nothing leaves this PC after the process that sent it is gone.
        self.cloud_audio == CloudAudio::Sharing && !self.broke_off()
    }

    pub(super) fn source_action(&self, source: AudioSource) -> Option<SourceAction> {
        if self.confirm_end
            || self.saving
            || matches!(self.cloud_audio, CloudAudio::Revoking | CloudAudio::Revoked)
            || self.status.session_id.is_none()
        {
            return None;
        }
        SourceAction::available(&self.status, source)
    }
}

impl SetupWindow {
    pub(super) fn pause_or_resume(&mut self, expected: SessionPhase, interruption_revision: u64) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| !desktop.stopping) else {
            return;
        };
        if let Some(active) = desktop.meeting.as_ref().filter(|active| {
            active.pause_control_phase() == Some(expected)
                && active.status.interruption_revision == interruption_revision
        }) {
            active.meeting.pause_or_resume(
                &desktop.runtime,
                expected == SessionPhase::Paused,
                interruption_revision,
            );
        }
    }

    pub(super) fn control_source(
        &mut self,
        session_id: Uuid,
        source: AudioSource,
        action: SourceAction,
        interruption_revision: u64,
    ) {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.settings_window.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
        {
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| !desktop.stopping) else {
            return;
        };
        if let Some(active) = desktop.meeting.as_ref().filter(|active| {
            active.status.session_id == Some(session_id)
                && active.status.interruption_revision == interruption_revision
                && active.source_action(source) == Some(action)
        }) {
            match action {
                SourceAction::Retry => active.meeting.resume_failed_source(
                    source,
                    interruption_revision,
                    &desktop.runtime,
                ),
                SourceAction::Pause | SourceAction::Resume => {
                    active.meeting.pause_or_resume_source(
                        source,
                        action == SourceAction::Resume,
                        interruption_revision,
                        &desktop.runtime,
                    )
                }
            }
        }
    }

    /// Stop sending audio asks first: it cannot be undone for this meeting.
    /// `confirm` opens or closes the question where the user is looking.
    pub(super) fn ask_to_stop_cloud_speech(&mut self, confirm: bool, cx: &mut Context<Self>) {
        let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| !confirm || active.can_revoke_cloud_speech())
        else {
            return;
        };
        if confirm {
            // The question stands on the meeting's page.
            active.leave_pages();
        }
        active.view.confirm_stop_cloud = confirm;
        cx.notify();
    }

    pub(super) fn revoke_cloud_speech(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(active) = desktop
            .meeting
            .as_mut()
            .filter(|active| active.can_revoke_cloud_speech())
        else {
            return;
        };
        active.view.confirm_stop_cloud = false;
        if active.meeting.revoke_cloud_speech(&desktop.runtime) {
            active.cloud_audio = CloudAudio::Revoking;
        }
        cx.notify();
    }

    pub(super) fn answer_target(&self) -> Option<(&LiveMeeting, &Handle)> {
        if self.display_ui_hidden()
            || self.actions.is_some()
            || self.native_dialog_open()
            || self.hint_shortcut_editor.is_some()
            || self.settings_window.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
        {
            return None;
        }
        let desktop = self.desktop.as_ref()?;
        let live = desktop
            .meeting
            .as_ref()
            .filter(|live| live.can_request_answer())?;
        Some((live, &desktop.runtime))
    }

    /// Hint keeps the panel as it is: the strip shows the first words of the
    /// answer and opens the rest on request.
    pub(super) fn show_hint(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.request_quick_action(QuickAction::Hint, cx);
    }

    /// The button that Stop and Hint share.
    pub(super) fn hint_in_place_of_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stop_just_left = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.view.stop_just_left());
        if !stop_just_left {
            self.show_hint(window, cx);
        }
    }

    pub(super) fn request_quick_action(&mut self, action: QuickAction, cx: &mut Context<Self>) {
        if self.answer_target().is_none() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if let Some(live) = desktop.meeting.as_mut() {
            live.ask_quick_action(action, &desktop.runtime);
        }
        cx.notify();
    }

    pub(super) fn focus_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((live, _)) = self.answer_target() else {
            return;
        };
        if let Some(question) = live.question.as_ref().filter(|_| live.expanded) {
            window.focus(&question.input.focus_handle(cx));
            cx.notify();
        }
    }

    pub(super) fn submit_question(&mut self, cx: &mut Context<Self>) {
        if self.answer_target().is_none() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop.meeting.as_mut().filter(|live| live.expanded) else {
            return;
        };
        let Some(input) = live
            .question
            .as_ref()
            .map(|composer| composer.input.clone())
        else {
            return;
        };
        let question = input.read(cx).question_to_send().map(str::to_owned);
        if let Some(question) = question {
            // Words that were sent leave the field. They come back if the
            // meeting refuses them, and stay if it is too busy to take them.
            if live.ask_question(&question, &desktop.runtime) {
                live.view.typed(question, live.status.refusal_revision);
                input.update(cx, |field, cx| field.set(String::new(), cx));
            }
            cx.notify();
        }
    }

    pub(super) fn repeat_answer(
        &mut self,
        retry: AnswerRetry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let possible = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.answer_controls().retry == Some(retry));
        if !possible {
            return;
        }
        if matches!(retry, AnswerRetry::Screen(_)) {
            // The new frame is reviewed on the full panel.
            self.expand_meeting(window, cx);
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(active) = desktop.meeting.as_mut() else {
            return;
        };
        match retry {
            AnswerRetry::Text(generation) => {
                active.ask_again(generation, &desktop.runtime);
            }
            AnswerRetry::Screen(generation) if active.meeting.can_retry_screen(generation) => {
                active.leave_pages();
                active.meeting.review_screen(&desktop.runtime);
                active.screen_control.begin_retry(generation, window);
            }
            AnswerRetry::Screen(_) => return,
        }
        cx.notify();
    }

    pub(super) fn stop_answer(&mut self, generation: GenerationId, _: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        if let Some(desktop) = self.desktop.as_ref() {
            if let Some(active) = desktop
                .meeting
                .as_ref()
                .filter(|meeting| meeting.answer_controls().stop == Some(generation))
            {
                active.meeting.stop_answer(generation, &desktop.runtime);
            }
        }
    }

    pub(super) fn perform_answer_action(
        &mut self,
        action: AnswerAction,
        generation: GenerationId,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(active) = desktop
            .meeting
            .as_mut()
            .filter(|meeting| meeting.answer_action(action) == Some(generation))
        else {
            return;
        };
        let edit = match action {
            AnswerAction::Copy => {
                if let Some(answer) = active.answer.presentation.displayed() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(answer.text.clone()));
                    self.note_copied(Copied::Answer, cx);
                }
                return;
            }
            AnswerAction::Freeze => AnswerEdit::Freeze,
            AnswerAction::Unfreeze => AnswerEdit::Unfreeze,
            AnswerAction::Detailed => AnswerEdit::Detailed,
            AnswerAction::Clear => AnswerEdit::Clear,
        };
        active.edit_answer(generation, edit, &desktop.runtime);
        if edit == AnswerEdit::Detailed {
            cx.notify();
        }
    }
}
