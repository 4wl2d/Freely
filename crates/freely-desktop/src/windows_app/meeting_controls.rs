//! Derive controls from the current meeting and recheck them when invoked.
//! Mouse, keyboard, global hint, the action menu, and UIA share these gates.
use super::{screen_context, CloudAudio, LiveMeeting, MeetingFile, SetupWindow, SourceAction};
use freely_app::{AnswerControls, AnswerRetry, QuickAction};
use freely_core::{AudioSource, GenerationId, SessionPhase};
use freely_desktop::answer_actions::AnswerAction;
use gpui::{point, px, Context, Focusable, Window};
use tokio::runtime::Handle;
use uuid::Uuid;

impl LiveMeeting {
    pub(super) fn summary_id(&self) -> Option<GenerationId> {
        self.answer.completed_summary()?;
        Some(self.answer.presentation.displayed()?.id())
    }

    pub(super) fn can_export(&self, kind: MeetingFile) -> bool {
        match kind {
            MeetingFile::Transcript => {
                !self.transcript.segments.is_empty() || !self.transcript.gaps.is_empty()
            }
            MeetingFile::Summary => self.summary_id().is_some(),
        }
    }

    fn can_control_answer(&self) -> bool {
        self.has_answers
            && !self.confirm_end
            && !self.saving
            && !self.screen_control.blocks_questions()
    }

    pub(super) fn can_request_answer(&self) -> bool {
        self.can_control_answer()
            && !self.status.system_paused
            && self.cloud_audio != CloudAudio::Revoking
            && screen_context::active(self.status.phase)
    }

    pub(super) fn answer_action(&self, action: AnswerAction) -> Option<GenerationId> {
        if !self.expanded
            || !self.can_control_answer()
            || self.status.system_paused
            || self.cloud_audio == CloudAudio::Revoking
            || (action == AnswerAction::Clear && self.answer.controls.stop.is_some())
            || (action != AnswerAction::Copy && self.status.phase == SessionPhase::Paused)
            || !matches!(
                self.status.phase,
                SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused
            )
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
        if !self.expanded || !self.can_control_answer() {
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
        self.cloud_audio == CloudAudio::Sharing
    }

    pub(super) fn source_action(&self, source: AudioSource) -> Option<SourceAction> {
        if !self.expanded
            || self.confirm_end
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
        if active.meeting.revoke_cloud_speech(&desktop.runtime) {
            active.cloud_audio = CloudAudio::Revoking;
            cx.notify();
        }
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

    pub(super) fn show_hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((live, _)) = self.answer_target() else {
            return;
        };
        live.panel_scroll.set_offset(point(px(0.), px(0.)));
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            active.preferences_open = false;
        }
        self.expand_meeting(window, cx);
        self.request_quick_action(QuickAction::Hint, cx);
    }

    pub(super) fn request_quick_action(&mut self, action: QuickAction, cx: &mut Context<Self>) {
        let Some((live, runtime)) = self.answer_target() else {
            return;
        };
        live.meeting.quick_action(action, runtime);
        cx.notify();
    }

    pub(super) fn focus_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((live, _)) = self.answer_target() else {
            return;
        };
        if let Some(question) = live.question.as_ref().filter(|_| live.expanded) {
            window.focus(&question.input.focus_handle(cx));
            question.anchor.scroll_to(window, cx);
            cx.notify();
        }
    }

    pub(super) fn submit_question(&mut self, cx: &mut Context<Self>) {
        let Some((live, runtime)) = self.answer_target() else {
            return;
        };
        let Some(composer) = live.question.as_ref().filter(|_| live.expanded) else {
            return;
        };
        if let Some(text) = composer.input.read(cx).question_to_send() {
            live.meeting.ask_question(text, runtime);
            live.panel_scroll.set_offset(point(px(0.), px(0.)));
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
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(active) = desktop
            .meeting
            .as_mut()
            .filter(|meeting| meeting.answer_controls().retry == Some(retry))
        else {
            return;
        };
        match retry {
            AnswerRetry::Text(generation) => {
                active
                    .meeting
                    .retry_text_answer(generation, &desktop.runtime);
            }
            AnswerRetry::Screen(generation) if active.meeting.can_retry_screen(generation) => {
                active.meeting.revoke_screen(&desktop.runtime);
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
        use freely_app::AnswerEdit;
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_ref() else {
            return;
        };
        let Some(active) = desktop
            .meeting
            .as_ref()
            .filter(|meeting| meeting.answer_action(action) == Some(generation))
        else {
            return;
        };
        let edit = match action {
            AnswerAction::Copy => {
                if let Some(answer) = active.answer.presentation.displayed() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(answer.text.clone()));
                }
                return;
            }
            AnswerAction::Freeze => AnswerEdit::Freeze,
            AnswerAction::Unfreeze => AnswerEdit::Unfreeze,
            AnswerAction::Detailed => AnswerEdit::Detailed,
            AnswerAction::Clear => AnswerEdit::Clear,
        };
        active
            .meeting
            .edit_answer(generation, edit, &desktop.runtime);
    }
}
