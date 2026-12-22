//! Connect a started session to the GPUI entity. Receivers don't own the
//! meeting. Check the weak owner on every delivery so a queued update cannot
//! affect a replacement session.
use super::{
    compact_position, hotkey,
    meeting_layout::{resize_to_compact, LineOwner, Tab},
    presentation, screen_context,
    session::Meeting,
    text_field::{SubmitQuestion, TextField},
    CloudAudio, LiveMeeting, QuestionComposer, SetupWindow,
};
use freely_app::{AnswerSlice, AppStateSlices, SessionStatusSlice, TranscriptSlice};
use freely_core::{AnswerState, GenerationId, SessionPhase};
use freely_desktop::answer_check::{meeting_access, Access};
use freely_storage::{
    DesktopLocalSpeechModel, DesktopSettings, InterfaceLanguage, SystemAudioScope,
};
use gpui::{prelude::*, Context, ScrollHandle, Window};
use std::sync::{Arc, Weak};
use tokio::sync::{mpsc, watch};

pub(super) fn selected_local_speech_model(
    settings: &DesktopSettings,
) -> Option<&DesktopLocalSpeechModel> {
    settings
        .cloud_speech
        .is_none()
        .then_some(&settings.local_speech)
}

struct Streams {
    status: watch::Receiver<SessionStatusSlice>,
    transcript: watch::Receiver<TranscriptSlice>,
    answer: watch::Receiver<AnswerSlice>,
}

struct Update {
    status: SessionStatusSlice,
    transcript: Option<TranscriptSlice>,
    answer: Option<AnswerSlice>,
}

impl Streams {
    fn subscribe(slices: &AppStateSlices) -> Self {
        Self {
            status: slices.subscribe_session_status(),
            transcript: slices.subscribe_transcript(),
            answer: slices.subscribe_answer(),
        }
    }

    async fn next(&mut self) -> Option<Update> {
        enum Changed {
            Status,
            Transcript,
            Answer,
        }
        let changed = tokio::select! {
            result = self.status.changed() => result.map(|_| Changed::Status),
            result = self.transcript.changed() => result.map(|_| Changed::Transcript),
            result = self.answer.changed() => result.map(|_| Changed::Answer),
        }
        .ok()?;
        // changed() marks the winning receiver seen. Coalesce other pending
        // updates, keeping the full answer and transcript out of status ticks.
        let status = self.status.borrow_and_update().clone();
        let transcript = (matches!(changed, Changed::Transcript)
            || self.transcript.has_changed().unwrap_or(false))
        .then(|| self.transcript.borrow_and_update().clone());
        let answer = (matches!(changed, Changed::Answer)
            || self.answer.has_changed().unwrap_or(false))
        .then(|| self.answer.borrow_and_update().clone());
        Some(Update {
            status,
            transcript,
            answer,
        })
    }
}

impl SetupWindow {
    pub(super) fn attach_meeting(
        &mut self,
        meeting: Arc<Meeting>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let owner = Arc::downgrade(&meeting);
        let mut streams = Streams::subscribe(meeting.slices());
        let initial_status = streams.status.borrow_and_update().clone();
        let initial_answer = streams.answer.borrow_and_update().clone();
        let transcription_only = self.transcription_only;
        let has_answers = !transcription_only && desktop.settings.has_answer_provider();
        let recipient = if has_answers {
            desktop.settings.answer_recipient_id()
        } else {
            None
        };
        if has_answers {
            record_access(desktop, recipient, meeting_access(&initial_answer));
        }
        // The isolated worker assigns a session ID after authenticating the plan.
        let defer_plan_controls =
            has_answers && desktop.settings.chatgpt_answer.is_some() && meeting.is_isolated();
        let initial_has_answers =
            has_answers && (!defer_plan_controls || initial_status.session_id.is_some());
        desktop.owned_session_diagnostics = meeting.owned_diagnostics();
        self.local_model_options_open = false;
        self.prepare_part = None;
        if initial_status.capture_started {
            desktop.onboarding = None;
            self.meeting_context_draft = None;
            self.transcription_only = false;
        }
        let audio = &desktop.settings.preferences.audio;
        let system_audio_name = audio
            .application_bundle_id
            .as_deref()
            .filter(|_| {
                audio.system_audio_enabled && audio.system_scope == SystemAudioScope::Application
            })
            .and_then(|id| desktop.sources.application_name(id))
            .map(str::to_owned);
        let cloud_audio = if initial_status.cloud_speech_revoked {
            CloudAudio::Revoked
        } else if desktop.settings.cloud_speech.is_some() {
            CloudAudio::Sharing
        } else {
            CloudAudio::Local
        };
        let hotkey_chord = hotkey::configured_hint(&desktop.settings);
        let panel_scroll = ScrollHandle::new();
        let question = has_answers.then(|| QuestionComposer::new(cx));
        let view = super::meeting_layout::MeetingView::new();
        // The receipt of the previous meeting's file is no longer news.
        desktop.last_saved = None;
        desktop.ended_unsaved = false;
        desktop.start_error = None;
        let mut live = LiveMeeting {
            meeting,
            local_speech_model: selected_local_speech_model(&desktop.settings).cloned(),
            cloud_audio,
            status: initial_status,
            system_audio_name,
            transcript: streams.transcript.borrow_and_update().clone(),
            transcript_selection: None,
            answer: initial_answer,
            presentation: presentation::Presentation::default(),
            screen_control: screen_context::ScreenControls::default(),
            has_answers: initial_has_answers,
            transcription_only,
            hotkey: None,
            hotkey_chord,
            hotkey_issue: None,
            question,
            expanded: false,
            preferences_open: false,
            compact_text_scale_before_show: None,
            panel_scroll,
            confirm_end: false,
            end_dialog_generation: 0,
            saving: false,
            view,
        };
        let failed = live.isolated_start_failed(&live.status);
        let receiver = live.register_hint();
        desktop.meeting = Some(live);
        if failed {
            self.end_meeting(cx);
            return;
        }
        if let Some(owner) = &mut self.display_share {
            owner.note_meeting_started();
        }
        self.remember_expanded_size(window);
        resize_to_compact(window, cx);
        if let Some(receiver) = receiver {
            self.listen_hint_registration(receiver, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = streams.next().await {
                let applied = this.update_in(cx, |this, window, cx| {
                    this.apply_update(&owner, update, defer_plan_controls, recipient, window, cx)
                });
                if !matches!(applied, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn apply_update(
        &mut self,
        owner: &Weak<Meeting>,
        update: Update,
        defer_plan_controls: bool,
        recipient: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(desktop) = self.desktop.as_mut() else {
            return false;
        };
        let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| owner.ptr_eq(&Arc::downgrade(&live.meeting)))
        else {
            return false;
        };
        let Update {
            status,
            transcript,
            answer,
        } = update;
        if live.isolated_start_failed(&status) {
            if !self.display_ui_hidden() {
                window.resize(self.expanded_size);
                compact_position::restore(window, cx);
            }
            self.end_meeting(cx);
            return false;
        }
        if status.capture_started {
            desktop.onboarding = None;
            self.meeting_context_draft = None;
            self.transcription_only = false;
        }
        let receiver = if defer_plan_controls && !live.has_answers && status.session_id.is_some() {
            live.has_answers = true;
            live.register_hint()
        } else {
            None
        };
        // A page about the screen would come back with a meeting that listens
        // again. After these two it stays away for good.
        let stopped = status.cloud_speech_revoked && live.cloud_audio != CloudAudio::Revoked;
        let locked = status.system_paused && !live.status.system_paused;
        if status.cloud_speech_revoked {
            live.cloud_audio = CloudAudio::Revoked;
        }
        if locked {
            live.transcript_selection = None;
        }
        if locked || (stopped && !live.screen_control.automatic()) {
            if live.meeting.is_isolated() {
                live.meeting.revoke_screen(&desktop.runtime);
            }
            if let Some(preview) = live.screen_control.retire() {
                let _ = window.drop_image(preview);
            }
        }
        if status.refusal_revision != live.status.refusal_revision {
            // What was asked for got no answer, so none will take the strip.
            live.view.strip.expect(false);
        }
        live.status = status;
        live.view.session_refusals(live.status.refusal_revision);
        if live.status.phase == SessionPhase::Idle {
            live.view.meeting_stopped();
        }
        if !presentation::can_present(&live.status) {
            live.presentation.close(cx);
        }
        live.screen_control
            .check_live(&live.meeting, live.status.phase, &desktop.runtime, window);
        if let Some(transcript) = transcript {
            live.update_transcript(transcript, desktop.settings.interface_language);
        }
        let failed = live.failed_sources();
        live.view.follow_sound(&live.status, &failed);
        live.note_voices();
        let mut access = None;
        if let Some(answer) = answer {
            access = if live.has_answers && !live.transcription_only {
                meeting_access(&answer)
            } else {
                None
            };
            let before = live.shown_answer();
            live.update_answer(answer, cx);
            let shown = live.shown_answer();
            if shown.is_some() && shown != before {
                live.view.answers += 1;
                live.note_answer();
            }
        }
        let said = live.said();
        live.view
            .strip
            .follow(&live.answer, said, live.status.elapsed_seconds);
        // The strip's line shows the answer that was asked for.
        if !live.expanded && live.view.strip.owner != LineOwner::Words {
            live.view.unseen_answer = None;
        }
        live.view.note_refusal(
            live.too_early(),
            live.finished_lines(),
            live.status.elapsed_seconds,
        );
        record_access(desktop, recipient, access);
        self.return_draft(cx);
        if let Some(receiver) = receiver {
            self.listen_hint_registration(receiver, cx);
        }
        cx.notify();
        true
    }
}

fn record_access(
    desktop: &mut super::Desktop,
    recipient: Option<[u8; 32]>,
    access: Option<Access>,
) {
    // A meeting keeps its original route even when the next meeting's
    // selection has already changed. Do not mark that other key as rejected.
    let (Some(recipient), Some(access)) = (recipient, access) else {
        return;
    };
    if desktop.settings.answer_recipient_id() != Some(recipient) {
        return;
    }
    match access {
        Access::Denied => desktop.reject_answers(),
        Access::Confirmed => desktop.confirm_answers(),
    }
}

#[tokio::test]
async fn live_access_results_cannot_reject_or_confirm_a_replacement_credential() {
    use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
    let root = tempfile::tempdir().unwrap();
    let mut desktop = super::Desktop::load(
        root.path().to_owned(),
        tokio::runtime::Handle::current(),
        Default::default(),
    )
    .unwrap();
    let route = || ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
    desktop.settings.select_api_answer(Some(route())).unwrap();
    let original = desktop.settings.answer_recipient_id();
    record_access(&mut desktop, original, Some(Access::Denied));
    assert!(desktop.answers_rejected());
    desktop.settings.select_api_answer(Some(route())).unwrap();
    let replacement = desktop.settings.answer_recipient_id();
    record_access(&mut desktop, original, Some(Access::Denied));
    assert!(!desktop.answers_rejected());
    record_access(&mut desktop, replacement, Some(Access::Denied));
    record_access(&mut desktop, original, Some(Access::Confirmed));
    assert!(desktop.answers_rejected());
    record_access(&mut desktop, replacement, Some(Access::Confirmed));
    assert!(!desktop.answers_rejected());
}

impl QuestionComposer {
    fn new(cx: &mut Context<SetupWindow>) -> Self {
        let input = cx.new(TextField::question);
        let submit = cx.subscribe(&input, |this, input, _: &SubmitQuestion, cx| {
            let current_input = this
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.meeting.as_ref())
                .and_then(|meeting| meeting.question.as_ref())
                .map(|question| &question.input);
            if current_input == Some(&input) {
                this.submit_question(cx);
            }
        });
        // Send is enabled only with a question to send. Repaint the panel
        // when that changes, not on every keystroke.
        let sendable = std::rc::Rc::new(std::cell::Cell::new(false));
        let typed = cx.observe(&input, move |_, input, cx| {
            let now = input.read(cx).question_to_send().is_some();
            if sendable.replace(now) != now {
                cx.notify();
            }
        });
        QuestionComposer {
            input,
            _submit: gpui::Subscription::join(submit, typed),
        }
    }
}

impl LiveMeeting {
    fn isolated_start_failed(&self, status: &SessionStatusSlice) -> bool {
        self.meeting.is_isolated()
            && status.phase == SessionPhase::Idle
            && status.session_id.is_none()
            && !status.capture_started
            && status.error.is_some()
    }
    fn register_hint(&mut self) -> Option<mpsc::Receiver<()>> {
        if !self.has_answers {
            return None;
        }
        match hotkey::HintHotkey::register(self.hotkey_chord?) {
            Ok((hotkey, receiver)) => {
                self.hotkey = Some(hotkey);
                Some(receiver)
            }
            Err(issue) => {
                self.hotkey_issue = Some(issue);
                None
            }
        }
    }

    fn update_transcript(&mut self, transcript: TranscriptSlice, language: InterfaceLanguage) {
        // Whoever reads the last words goes on doing so: the page follows them
        // as it is drawn. A selection stays only while its words do.
        if self.tab() == Tab::Transcript && self.view.selection.is_some() {
            let russian = language == InterfaceLanguage::Russian;
            let before = self.transcript_text(&self.transcript, russian);
            let now = self.transcript_text(&transcript, russian);
            let selection = &mut self.view.selection;
            selection.take_if(|kept| !kept.survives(&before, &now));
        }
        self.transcript = transcript;
    }

    fn shown_answer(&self) -> Option<GenerationId> {
        self.answer.presentation.displayed().map(|state| state.id())
    }

    pub(super) fn update_answer(&mut self, answer: AnswerSlice, cx: &mut Context<SetupWindow>) {
        self.presentation.retain_approved_answer(&answer, cx);
        let before = self.answer.presentation.displayed().map(|state| state.id());
        if self.tab() == Tab::Answer {
            let previous = self.answer.presentation.displayed();
            let current = answer.presentation.displayed();
            let same = previous.map(|state| state.identity) == current.map(|state| state.identity);
            let text =
                |state: Option<&AnswerState>| state.map_or("", |state| &state.text).to_owned();
            let (before, now) = (text(previous), text(current));
            let selection = &mut self.view.selection;
            selection.take_if(|kept| !same || !kept.survives(&before, &now));
        }
        let requests = self.answer_ids();
        self.view
            .note_stop(self.answer.controls.stop, answer.controls.stop);
        let summary = self.summary_id();
        self.answer = answer;
        if self.summary_id().is_some() && self.summary_id() != summary {
            // The one that was asked for is here.
            self.view.asked_summary = false;
        }
        let shown = self.answer.presentation.displayed().map(|state| state.id());
        let automatic = self.answer.controls.automatic;
        self.view.bind_request(self.answer_ids(), automatic);
        self.view
            .note_answers(requests, self.answer_ids(), self.status.elapsed_seconds);
        self.view.answer_changed(before, shown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn status_ticks_skip_unchanged_text_and_simultaneous_updates_are_coalesced() {
        let slices = AppStateSlices::default();
        let mut streams = Streams::subscribe(&slices);
        slices
            .session_status
            .send_modify(|status| status.elapsed_seconds = 1.);
        let tick = streams.next().await.unwrap();
        assert_eq!(tick.status.elapsed_seconds, 1.);
        assert!(tick.transcript.is_none() && tick.answer.is_none());

        slices.transcript.send_modify(|t| t.context_limited = true);
        slices.answer.send_modify(|a| a.controls.can_detail = true);
        let both = streams.next().await.unwrap();
        assert!(both.transcript.unwrap().context_limited);
        assert!(both.answer.unwrap().controls.can_detail);
        assert!(!streams.transcript.has_changed().unwrap());
        assert!(!streams.answer.has_changed().unwrap());

        slices.answer.send_modify(|a| a.controls.can_detail = false);
        let single = streams.next().await.unwrap();
        assert!(single.transcript.is_none());
        assert!(!single.answer.unwrap().controls.can_detail);
        drop(slices);
        assert!(streams.next().await.is_none());
    }
}
