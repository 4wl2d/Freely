//! Translate window state into the commands a screen reader may invoke.
//! `target` maps fixed controls, `setup` gates settings edits, `tree` holds
//! the published frame, and `bridge` connects native UIA to the GPUI thread.
mod bridge;
mod setup;
mod target;
mod tree;

use super::{
    capture_privacy::Status as PrivacyStatus, AnswerLanguageOwner, LiveMeeting, Meeting,
    MeetingFile, SetupWindow, SourceAction, WhisperLanguageSelection,
};
use freely_app::{AnswerControls, AnswerRetry, QuickAction};
use freely_core::{AnswerState, AudioSource, GenerationId, SessionPhase};
use freely_desktop::answer_actions::AnswerAction;
use gpui::{Context, Window};
use uuid::Uuid;

pub(super) use bridge::{Bridge, Frame};
pub(super) use setup::invoke as invoke_setup;
pub(super) use target::Target;

pub(super) fn readable_answer_text(answer: &AnswerState) -> Option<&str> {
    (!answer.text.trim().is_empty()).then_some(answer.text.as_str())
}

#[derive(Clone)]
enum MeetingIdentity {
    Session(Uuid),
    // A user can cancel startup before the worker assigns a session ID.
    Starting(std::sync::Weak<Meeting>),
}

impl MeetingIdentity {
    fn current(live: &LiveMeeting) -> Self {
        live.status.session_id.map_or_else(
            || Self::Starting(std::sync::Arc::downgrade(&live.meeting)),
            Self::Session,
        )
    }

    fn session(&self) -> Option<Uuid> {
        match self {
            Self::Session(session) => Some(*session),
            Self::Starting(_) => None,
        }
    }
}

impl PartialEq for MeetingIdentity {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Session(old), Self::Session(new)) => old == new,
            (Self::Starting(old), Self::Starting(new)) => old.ptr_eq(new),
            _ => false,
        }
    }
}

impl Eq for MeetingIdentity {}

#[derive(Clone, PartialEq, Eq)]
struct MeetingScope {
    identity: MeetingIdentity,
    compact: bool,
    can_invoke: bool,
    can_control_panel: bool,
    interruption_revision: u64,
    pause_phase: Option<SessionPhase>,
    cloud_revoke_phase: Option<SessionPhase>,
    prepare_display_privacy: bool,
    preferences_open: bool,
    microphone: Option<SourceAction>,
    computer_audio: Option<SourceAction>,
    answer_controls: AnswerControls,
    answer_actions: Vec<(AnswerAction, GenerationId)>,
    next_answer_language: Option<String>,
    next_whisper_language: Option<WhisperLanguageSelection>,
}

impl MeetingScope {
    fn allows_panel_button(&self, target: Target) -> bool {
        self.can_control_panel
            && match target {
                // End cancels this specific worker even before capture gets a session ID.
                Target::OfferEndMeeting => true,
                Target::RevokeCloudSpeech => self.cloud_revoke_phase.is_some(),
                _ if self.identity.session().is_none() => false,
                Target::ExpandMeeting => self.compact,
                Target::OpenActions => true,
                Target::FocusQuestion => !self.compact && self.can_invoke,
                Target::OpenMeetingPreferences => !self.compact && !self.preferences_open,
                Target::CloseMeetingPreferences | Target::OpenMeetingContext => {
                    !self.compact && self.preferences_open
                }
                Target::CollapseMeeting
                | Target::JumpToLatest
                | Target::SelectTranscript
                | Target::SaveTranscript => !self.compact,
                Target::OpenShortcuts => true,
                Target::PauseMeeting => self.pause_phase == Some(SessionPhase::Running),
                Target::ResumeMeeting => self.pause_phase == Some(SessionPhase::Paused),
                _ => false,
            }
    }

    fn control(&self, target: Target) -> Option<Invocation> {
        if self.compact || !self.can_control_panel {
            return None;
        }
        let session = self.identity.session()?;
        if let Some(action) = target.answer_action() {
            let (_, generation) = self
                .answer_actions
                .iter()
                .find(|(item, _)| *item == action)?;
            return Some(Invocation::EditAnswer(action, *generation));
        }
        Some(match target {
            Target::StopAnswer => Invocation::StopAnswer(self.answer_controls.stop?),
            Target::RetryAnswer => Invocation::RetryAnswer(self.answer_controls.retry?),
            _ => {
                let source = target.source()?;
                let action = match source {
                    AudioSource::LocalUser => self.microphone?,
                    AudioSource::SystemAudio => self.computer_audio?,
                };
                Invocation::ControlSource {
                    session,
                    source,
                    action,
                    interruption_revision: self.interruption_revision,
                }
            }
        })
    }

    fn invocation(&self, target: Target) -> Option<Invocation> {
        if !self.can_control_panel {
            return None;
        }
        if self.allows_panel_button(target) {
            return if matches!(target, Target::PauseMeeting | Target::ResumeMeeting) {
                Some(Invocation::MeetingAudio {
                    session: self.identity.session()?,
                    expected: self.pause_phase?,
                    interruption_revision: self.interruption_revision,
                })
            } else {
                Some(Invocation::MeetingPanel(target))
            };
        }
        let session = self.identity.session()?;
        if target == Target::PrepareDisplayPrivacy {
            return self
                .prepare_display_privacy
                .then_some(Invocation::Setup(target));
        }
        if let Some(control) = self.control(target) {
            return Some(control);
        }
        if let Some(selected) = target.next_answer_language() {
            return Some(Invocation::AnswerLanguage {
                owner: AnswerLanguageOwner::Meeting(session),
                expected: self.next_answer_language.clone()?,
                selected,
            });
        }
        if let Some(selected) = target.whisper_language() {
            return Some(Invocation::NextWhisperLanguage {
                session,
                expected: self.next_whisper_language.clone()?,
                selected,
            });
        }
        let action = target.action()?;
        (self.can_invoke && (!self.compact || action == QuickAction::Hint)).then_some(
            Invocation::Meeting {
                compact: self.compact,
                action,
            },
        )
    }
}

#[derive(Clone, PartialEq)]
enum Scope {
    Actions,
    PrivacyOnly,
    Meeting(MeetingScope),
    Setup(Box<setup::Scope>),
    EndDialog(EndDialog),
}

#[derive(Clone, PartialEq)]
struct EndDialog {
    identity: MeetingIdentity,
    generation: u64,
    saving: bool,
    transcript_available: bool,
    summary: Option<GenerationId>,
}

impl EndDialog {
    fn current(live: &LiveMeeting) -> Self {
        Self {
            identity: MeetingIdentity::current(live),
            generation: live.end_dialog_generation,
            saving: live.saving,
            transcript_available: live.can_export(MeetingFile::Transcript),
            summary: live.summary_id(),
        }
    }

    fn invocation(&self, target: Target) -> Option<Invocation> {
        if self.saving {
            return None;
        }
        match target {
            Target::EndWithoutSaving => Some(Invocation::EndWithoutSaving),
            Target::ContinueMeeting => Some(Invocation::ContinueMeeting),
            _ => {
                // A save dialog is tied to an assigned session ID, never a starting worker.
                self.identity.session()?;
                let (kind, markdown) = target.meeting_export()?;
                let available = match kind {
                    MeetingFile::Transcript => self.transcript_available,
                    MeetingFile::Summary => self.summary.is_some(),
                };
                available.then_some(Invocation::SaveMeetingFile { kind, markdown })
            }
        }
    }
}

// GPUI can dispatch a queued click after Continue or after the displayed
// summary changes. Apply the same identity check as UI Automation.
pub(super) fn end_control(
    live: &LiveMeeting,
    target: Target,
) -> impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + use<> {
    let shown = EndDialog::current(live);
    move |view, window, cx| {
        if !view.primary_window(window) || view.display_ui_hidden() || view.native_dialog_open() {
            return;
        }
        let still_open = view
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.confirm_end && EndDialog::current(live) == shown);
        if still_open {
            if let Some(action) = shown.invocation(target) {
                action.apply(view, window, cx);
            }
        }
    }
}

impl Scope {
    // The UI thread may already have received a session update while AccessKit
    // still references the previous paint. A matching label is insufficient.
    fn same_owner(&self, current: &Scope, target: Target) -> bool {
        match (self, current) {
            (Self::Meeting(previous), Self::Meeting(now)) => {
                previous.identity == now.identity
                    && previous.compact == now.compact
                    && (target != Target::RevokeCloudSpeech
                        || previous.cloud_revoke_phase == now.cloud_revoke_phase)
                    && (target.action().is_none()
                        || previous.interruption_revision == now.interruption_revision)
            }
            _ => self == current,
        }
    }

    /// Both UIA capability reporting and invocation use the same authorization.
    fn invocation(&self, target: Target) -> Option<Invocation> {
        match self {
            Scope::Meeting(meeting) => meeting.invocation(target),
            Scope::Setup(scope) if scope.allows(target) => {
                if let Some(selected) = target.next_answer_language() {
                    let (owner, expected) = scope.answer_language()?;
                    Some(Invocation::AnswerLanguage {
                        owner,
                        expected: expected.to_owned(),
                        selected,
                    })
                } else {
                    Some(Invocation::Setup(target))
                }
            }
            Scope::EndDialog(dialog) => dialog.invocation(target),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Audio(super::audio_choices::Action),
    Screen(super::screen_context::Action),
    Presentation(super::presentation::Action),
    Privacy(PrivacyStatus),
    RetryPrivacy(PrivacyStatus),
    Menu(Uuid, usize),
}

impl Choice {
    fn allowed(&self, previous: &Scope, current: &Scope) -> bool {
        match (self, previous, current) {
            (Self::Menu(..), Scope::Actions, Scope::Actions) => true,
            (Self::Privacy(_) | Self::RetryPrivacy(_), Scope::PrivacyOnly, Scope::PrivacyOnly) => {
                true
            }
            (Self::Privacy(_) | Self::RetryPrivacy(_), Scope::Setup(old), Scope::Setup(new)) => {
                old == new
            }
            (
                Self::Privacy(_) | Self::RetryPrivacy(_),
                Scope::Meeting(old),
                Scope::Meeting(new),
            ) => {
                old.identity == new.identity
                    && old.compact == new.compact
                    && old.can_control_panel
                    && new.can_control_panel
            }
            (Self::Audio(action), Scope::Setup(old), Scope::Setup(new)) => {
                old == new && new.allows_audio_choice(action)
            }
            (Self::Screen(_) | Self::Presentation(_), Scope::Meeting(old), Scope::Meeting(new)) => {
                old.identity == new.identity
                    && new.identity.session().is_some()
                    && !old.compact
                    && !new.compact
                    && old.can_control_panel
                    && new.can_control_panel
            }
            _ => false,
        }
    }

    pub(super) fn invoke(
        self,
        view: &mut SetupWindow,
        window: &mut Window,
        cx: &mut Context<SetupWindow>,
    ) {
        match self {
            Self::Menu(menu, index) => view.handle_actions(
                freely_desktop::action_menu::Input::Click(menu, index),
                window,
                cx,
            ),
            // A tray command may change the request after a frame was drawn.
            // Never turn protection off in response to a stale enable action.
            Self::Privacy(shown) => {
                if shown == view.privacy_status() {
                    view.toggle_privacy(cx);
                }
            }
            Self::RetryPrivacy(shown) => {
                if shown.failed && shown == view.privacy_status() {
                    view.retry_privacy(cx);
                }
            }
            Self::Audio(action) => action.invoke(view, window, cx),
            Self::Screen(action) => action.invoke(view, window, cx),
            Self::Presentation(action) => action.invoke(view, cx),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Choice(Choice),
    Meeting {
        compact: bool,
        action: QuickAction,
    },
    MeetingPanel(Target),
    MeetingAudio {
        session: Uuid,
        expected: SessionPhase,
        interruption_revision: u64,
    },
    StopAnswer(GenerationId),
    RetryAnswer(AnswerRetry),
    EditAnswer(AnswerAction, GenerationId),
    ControlSource {
        session: Uuid,
        source: AudioSource,
        action: SourceAction,
        interruption_revision: u64,
    },
    AnswerLanguage {
        owner: AnswerLanguageOwner,
        expected: String,
        selected: &'static str,
    },
    NextWhisperLanguage {
        session: Uuid,
        expected: WhisperLanguageSelection,
        selected: &'static str,
    },
    Setup(Target),
    EndWithoutSaving,
    ContinueMeeting,
    SaveMeetingFile {
        kind: MeetingFile,
        markdown: bool,
    },
}

impl Invocation {
    fn apply(self, view: &mut SetupWindow, window: &mut Window, cx: &mut Context<SetupWindow>) {
        match self {
            Self::Choice(choice) => choice.invoke(view, window, cx),
            Self::Meeting {
                action: QuickAction::Hint,
                ..
            } => {
                view.show_hint(window, cx);
            }
            Self::Meeting { action, .. } => {
                view.request_quick_action(action, cx);
            }
            Self::MeetingPanel(target) => {
                view.invoke_meeting_panel_button(target, window, cx);
            }
            Self::MeetingAudio {
                session,
                expected,
                interruption_revision,
            } => {
                view.invoke_meeting_audio(session, expected, interruption_revision, window);
            }
            Self::ControlSource {
                session,
                source,
                action,
                interruption_revision,
            } => {
                view.control_source(session, source, action, interruption_revision);
            }
            Self::StopAnswer(generation) => {
                view.stop_answer(generation, cx);
            }
            Self::RetryAnswer(retry) => {
                view.repeat_answer(retry, window, cx);
            }
            Self::EditAnswer(action, generation) => {
                view.perform_answer_action(action, generation, cx);
            }
            Self::AnswerLanguage {
                owner,
                expected,
                selected,
            } => view.choose_answer_language(owner, &expected, selected, window, cx),
            Self::NextWhisperLanguage {
                session,
                expected,
                selected,
            } => view.choose_next_whisper_language(session, &expected, selected, window, cx),
            Self::Setup(action) => setup::invoke(action, view, window, cx),
            Self::EndWithoutSaving => view.end_meeting(cx),
            Self::ContinueMeeting => view.continue_meeting(window, cx),
            Self::SaveMeetingFile { kind, markdown } => {
                view.save_meeting_file(kind, markdown, true, cx);
            }
        }
    }
}

impl SetupWindow {
    pub(super) fn invoke_meeting_audio(
        &mut self,
        session: Uuid,
        expected: SessionPhase,
        interruption_revision: u64,
        window: &Window,
    ) {
        if self.primary_window(window)
            && !self.display_ui_hidden()
            && !self.native_dialog_open()
            && self.settings_window.is_none()
            && self.actions.is_none()
            && !self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            && self
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.meeting.as_ref())
                .and_then(|live| live.status.session_id)
                == Some(session)
        {
            self.pause_or_resume(expected, interruption_revision);
        }
    }

    pub(super) fn invoke_meeting_panel_button(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target == Target::RevokeCloudSpeech
            && (!self.primary_window(window)
                || self.display_ui_hidden()
                || self.native_dialog_open()
                || self.settings_window.is_some()
                || self
                    .display_share
                    .as_ref()
                    .is_some_and(|owner| owner.confirming))
        {
            return;
        }
        match target {
            Target::OpenActions => self.toggle_actions(window, cx),
            Target::FocusQuestion => self.focus_question(window, cx),
            Target::OpenMeetingPreferences => self.set_meeting_preferences(true, cx),
            Target::CloseMeetingPreferences => self.set_meeting_preferences(false, cx),
            Target::OpenMeetingContext => self.open_context_settings(cx),
            Target::ExpandMeeting => self.expand_meeting(window, cx),
            Target::JumpToLatest => self.jump_to_latest(cx),
            Target::SelectTranscript => self.select_transcript(cx),
            Target::OpenShortcuts => self.open_hint_shortcuts(window, cx),
            Target::SaveTranscript => self.save_transcript(cx),
            Target::CollapseMeeting => self.collapse_meeting(window, cx),
            Target::OfferEndMeeting => self.offer_end(window, cx),
            Target::RevokeCloudSpeech => self.revoke_cloud_speech(cx),
            _ => {}
        }
    }

    fn accessibility_scope(&self, window: &Window, cx: &Context<Self>) -> Option<Scope> {
        if self.display_ui_hidden() || !self.settings_accepts_control(window) {
            return None;
        }
        if let Some(generation) = self
            .display_share
            .as_ref()
            .and_then(|owner| owner.confirmation_generation())
        {
            return setup::Scope::display_privacy(self, window, generation)
                .map(|scope| Scope::Setup(Box::new(scope)));
        }
        let desktop = self.desktop.as_ref()?;
        let meeting = desktop.meeting.as_ref();
        // Closing the primary window can cover a shortcut draft with End.
        // Keep that editor for Continue, but expose only the visible dialog.
        if let Some(live) = meeting.filter(|live| live.confirm_end && self.primary_window(window)) {
            return Some(Scope::EndDialog(EndDialog::current(live)));
        }
        if let Some(editor) = &self.hint_shortcut_editor {
            return setup::Scope::shortcuts(self, window, editor)
                .map(|scope| Scope::Setup(Box::new(scope)));
        }
        if let Some(settings) = self.settings_for_window(window) {
            return setup::Scope::settings(self, settings)
                .map(|scope| Scope::Setup(Box::new(scope)));
        }
        if !self.primary_window(window) || self.settings_window.is_some() {
            return None;
        }
        if self.actions.is_some() {
            return Some(Scope::Actions);
        }
        let Some(live) = meeting else {
            // Some setup editors have their own input handling. Publish just
            // the global privacy switch there, without authorizing setup edits.
            return setup::Scope::current(self, cx)
                .map(|scope| Scope::Setup(Box::new(scope)))
                .or_else(|| {
                    (!desktop.stopping && !self.native_dialog_open()).then_some(Scope::PrivacyOnly)
                });
        };
        if live.saving {
            return None;
        }
        let identity = MeetingIdentity::current(live);
        let established = identity.session().is_some();
        Some(Scope::Meeting(MeetingScope {
            identity,
            compact: live.is_compact(),
            can_control_panel: !desktop.stopping && !self.native_dialog_open(),
            interruption_revision: live.status.interruption_revision,
            pause_phase: live.pause_control_phase(),
            cloud_revoke_phase: live.can_revoke_cloud_speech().then_some(live.status.phase),
            can_invoke: established && live.can_request_answer(),
            prepare_display_privacy: established && self.primary_privacy_control_visible(),
            preferences_open: live.preferences_open,
            microphone: live.source_action(AudioSource::LocalUser),
            computer_audio: live.source_action(AudioSource::SystemAudio),
            answer_controls: live.answer_controls(),
            answer_actions: AnswerAction::ALL
                .into_iter()
                .filter_map(|action| live.answer_action(action).map(|id| (action, id)))
                .collect(),
            next_answer_language: self
                .next_answer_language()
                .filter(|_| live.preferences_open)
                .map(|(_, language)| language.to_owned()),
            next_whisper_language: self
                .next_whisper_language()
                .filter(|_| live.preferences_open)
                .map(|(_, model, language)| WhisperLanguageSelection {
                    model: model.clone(),
                    language: language.to_owned(),
                }),
        }))
    }
}

// Exercise the real GPUI close and Continue handlers in the hosted synthetic
// panel. It has a temporary settings store and no live capture.
#[cfg(test)]
pub(super) fn verify_shortcut_end_dialog(
    view: &mut SetupWindow,
    window: &mut Window,
    cx: &mut Context<SetupWindow>,
) -> anyhow::Result<()> {
    use anyhow::{ensure, Context as _};

    view.open_hint_shortcuts(window, cx);
    let editor = view
        .accessibility_scope(window, cx)
        .context("Missing shortcut editor scope")?;
    ensure!(
        editor.invocation(Target::CloseShortcuts).is_some(),
        "Shortcut editor is not active"
    );
    ensure!(
        !view.may_close(window, cx),
        "Close bypassed meeting confirmation"
    );
    let confirmation = view
        .accessibility_scope(window, cx)
        .context("Missing End dialog over shortcut editor")?;
    ensure!(
        confirmation.invocation(Target::CloseShortcuts).is_none(),
        "Hidden shortcut editor remained interactive"
    );
    confirmation
        .invocation(Target::ContinueMeeting)
        .context("Cannot continue meeting from End dialog")?
        .apply(view, window, cx);
    ensure!(
        view.accessibility_scope(window, cx).as_ref() == Some(&editor),
        "Continue did not restore the same shortcut draft"
    );
    ensure!(
        view.desktop
            .as_ref()
            .is_some_and(|desktop| desktop.close_after_stop.is_none()),
        "Continue did not cancel the pending close"
    );
    view.close_hint_shortcuts(cx);
    Ok(())
}
