//! Connect a started session to the GPUI entity. Receivers don't own the
//! meeting. Check the weak owner on every delivery so a queued update cannot
//! affect a replacement session.
use super::{
    compact_position, hotkey,
    meeting_layout::resize_to_compact,
    presentation, screen_context,
    session::Meeting,
    text_field::{SubmitQuestion, TextField},
    CloudAudio, LiveMeeting, QuestionComposer, SetupWindow,
};
use freely_app::{AnswerSlice, AppStateSlices, SessionStatusSlice, TranscriptSlice};
use freely_core::SessionPhase;
use freely_desktop::answer_check::{meeting_access, Access};
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, SystemAudioScope};
use gpui::{prelude::*, px, Context, ScrollHandle, Window};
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
        let answer_text = has_answers.then(|| {
            let text = initial_answer
                .presentation
                .displayed()
                .map_or("", |state| state.text.as_str());
            cx.new(|cx| TextField::answer(text, cx))
        });
        let hotkey_chord = hotkey::configured_hint(&desktop.settings);
        let panel_scroll = ScrollHandle::new();
        let question = has_answers.then(|| QuestionComposer::new(&panel_scroll, cx));
        let mut live = LiveMeeting {
            meeting,
            local_speech_model: selected_local_speech_model(&desktop.settings).cloned(),
            cloud_audio,
            status: initial_status,
            system_audio_name,
            transcript: streams.transcript.borrow_and_update().clone(),
            transcript_selection: None,
            answer: initial_answer,
            answer_text,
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
        if status.cloud_speech_revoked {
            live.cloud_audio = CloudAudio::Revoked;
        }
        if status.system_paused && !live.status.system_paused {
            live.transcript_selection = None;
            if live.meeting.is_isolated() {
                live.meeting.revoke_screen(&desktop.runtime);
            }
            if let Some(preview) = live.screen_control.retire() {
                let _ = window.drop_image(preview);
            }
        }
        live.status = status;
        if !presentation::can_present(&live.status) {
            live.presentation.close(cx);
        }
        live.screen_control
            .check_live(&live.meeting, live.status.phase, &desktop.runtime, window);
        if let Some(transcript) = transcript {
            live.update_transcript(transcript);
        }
        if let Some(answer) = answer {
            let access = if live.has_answers && !live.transcription_only {
                meeting_access(&answer)
            } else {
                None
            };
            live.update_answer(answer, cx);
            record_access(desktop, recipient, access);
        }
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
    fn new(scroll: &ScrollHandle, cx: &mut Context<SetupWindow>) -> Self {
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
        QuestionComposer {
            input,
            anchor: gpui::ScrollAnchor::for_handle(scroll.clone()),
            _submit: submit,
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

    fn update_transcript(&mut self, transcript: TranscriptSlice) {
        if self.can_jump_to_latest()
            && self.transcript_selection.is_none()
            && self.panel_scroll.max_offset().height > px(0.)
            && self.panel_scroll.max_offset().height + self.panel_scroll.offset().y <= px(1.)
            && (!Arc::ptr_eq(&self.transcript.segments, &transcript.segments)
                || self.transcript.gaps != transcript.gaps)
        {
            // Only follow if the user was reading at the bottom before this update.
            self.panel_scroll.scroll_to_bottom();
        }
        self.transcript = transcript;
    }

    pub(super) fn update_answer(&mut self, answer: AnswerSlice, cx: &mut Context<SetupWindow>) {
        self.presentation.retain_approved_answer(&answer, cx);
        if let Some(field) = &self.answer_text {
            let previous = self.answer.presentation.displayed();
            let current = answer.presentation.displayed();
            let same_identity =
                previous.map(|state| state.identity) == current.map(|state| state.identity);
            let text = current.map_or("", |state| state.text.as_str());
            field.update(cx, |field, cx| field.update_answer(text, same_identity, cx));
        }
        self.answer = answer;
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
