//! Windows desktop. `startup` dispatches process roles. `resident_panel` owns
//! the profile and starts the GPUI child through `window`.
//!
//! `SetupWindow` is the shared GPUI entity behind both windows. `view`
//! renders it, `actions` and `accessibility` dispatch the same methods as the
//! buttons. Follow a meeting through `meeting_start`, `meeting_updates`,
//! `meeting_controls` and `meeting_end`. The process boundary is in `session`.

mod accessibility;
mod actions;
mod answer_options;
mod answer_setup;
mod audio_choices;
mod backdrop;
mod capture;
mod capture_privacy;
mod chatgpt_settings;
mod close_trace;
mod compact_position;
mod context_settings;
mod contrast;
mod data_cleanup;
mod diagnostics;
mod display_share;
mod display_share_control;
mod display_share_owner;
mod grok_build_settings;
mod hidden_idle;
mod hotkey;
mod keyboard;
mod languages;
mod meeting_context;
mod meeting_controls;
mod meeting_end;
mod meeting_export;
mod meeting_layout;
mod meeting_start;
mod meeting_updates;
mod onboarding;
mod panel_host;
mod panel_process;
mod preparation;
mod presentation;
mod private_pipe;
mod resident_panel;
mod screen_context;
mod session;
mod settings_window;
mod smoke;
mod speech_setup;
mod startup;
#[cfg(test)]
mod surface_fixture;
mod text_field;
mod text_scale;
mod tray;
mod view;
mod window;

use anyhow::Result;
use display_share_owner::DisplayShareOwner;
use freely_app::{AnswerSlice, SessionStatusSlice, TranscriptSlice};
use freely_desktop::audio_actions::SourceAction;
use freely_desktop::onboarding::Step;
use freely_desktop::pending_settings::PendingSettingsWork;
use freely_desktop::updates::UpdateStatus;
use freely_storage::{
    DesktopLocalSpeechModel, DesktopSettings, DesktopSettingsStore, InterfaceLanguage,
    WindowsPanelPosition,
};
use gpui::{px, size, AnyWindowHandle, Context, Entity, Pixels, ScrollHandle, Size, Subscription};
use languages::{can_choose_whisper_language, AnswerLanguageOwner, WhisperLanguageSelection};
use meeting_context::MeetingContextDraft;
use meeting_start::{PendingPlanStart, PendingSpeechStart};
use session::{LocalModelPreparation, Meeting};
use speech_setup::SpeechSetup;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use text_field::TextField;
use tokio::runtime::Handle;

const PANEL_SIZE: Size<Pixels> = size(px(520.0), px(360.0));
const ONBOARDING_SIZE: Size<Pixels> = size(px(600.0), px(500.0));
const COMPACT_SIZE: Size<Pixels> = size(px(480.0), px(108.0));
const MIN_WIDTH: Pixels = px(360.0);
const MIN_PANEL_HEIGHT: Pixels = px(280.0);

pub fn main() -> ExitCode {
    match startup::run(std::env::args_os().skip(1)) {
        Ok(exit) => exit,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SourceChooser {
    Microphone,
    Application,
}

enum ModelState {
    Checking,
    Downloading,
    DownloadNeeded,
    Ready,
    WhisperUnlinked,
    Failed(String),
}

enum UpdateCheck {
    Idle,
    Checking,
    Checked(UpdateStatus),
    Failed,
}

/// A session and its presentation state. Only this entity owns the active
/// hotkey, transcript selection, and answer widgets for the session.
struct LiveMeeting {
    meeting: Arc<Meeting>,
    status: SessionStatusSlice,
    system_audio_name: Option<String>,
    transcript: TranscriptSlice,
    transcript_selection: Option<Entity<TextField>>,
    answer: AnswerSlice,
    answer_text: Option<Entity<TextField>>,
    presentation: presentation::Presentation,
    screen_control: screen_context::ScreenControls,
    local_speech_model: Option<DesktopLocalSpeechModel>,
    cloud_audio: CloudAudio,
    has_answers: bool,
    transcription_only: bool,
    hotkey: Option<hotkey::HintHotkey>,
    hotkey_chord: Option<freely_storage::ShortcutChord>,
    hotkey_issue: Option<hotkey::HintShortcutIssue>,
    question: Option<QuestionComposer>,
    expanded: bool,
    preferences_open: bool,
    compact_text_scale_before_show: Option<f32>,
    panel_scroll: ScrollHandle,
    confirm_end: bool,
    end_dialog_generation: u64,
    saving: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloudAudio {
    Local,
    Sharing,
    Revoking,
    Revoked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeetingFile {
    Transcript,
    Summary,
}

struct QuestionComposer {
    input: Entity<TextField>,
    anchor: gpui::ScrollAnchor,
    _submit: Subscription,
}

/// Profile state and runtime handles. A smoke window never constructs this.
struct Desktop {
    settings_store: DesktopSettingsStore,
    settings: DesktopSettings,
    compact_position: Option<WindowsPanelPosition>,
    expanded_position: Option<WindowsPanelPosition>,
    onboarding: Option<Step>,
    rejected_speech: Option<freely_storage::CloudSpeechSettings>,
    rejected_answers: Option<[u8; 32]>,
    runtime: Handle,
    pending_settings: PendingSettingsWork,
    model_root: PathBuf,
    local_model: LocalModelPreparation,
    update_check: UpdateCheck,
    sources: audio_choices::Sources,
    error: Option<String>,
    chooser: Option<SourceChooser>,
    meeting: Option<LiveMeeting>,
    owned_session_diagnostics: Option<Arc<session::diagnostics::OwnerDiagnostics>>,
    stopping: bool,
    close_after_stop: Option<AnyWindowHandle>,
}

impl Desktop {
    fn load(
        directory: PathBuf,
        runtime: Handle,
        pending_settings: PendingSettingsWork,
    ) -> Result<Self> {
        let model_root = directory.join("Models");
        let settings_store = DesktopSettingsStore::new(directory);
        let (settings, revision) = settings_store.read_with_revision()?;
        let compact_position = settings_store.read_windows_panel_position().ok().flatten();
        let expanded_position = settings_store
            .read_windows_expanded_position()
            .ok()
            .flatten();
        let onboarding = freely_desktop::windows_onboarding::initial(&settings, revision.is_none());
        let local_model = LocalModelPreparation::new(settings.local_speech.clone(), &model_root);
        Ok(Self {
            settings_store,
            settings,
            compact_position,
            expanded_position,
            onboarding,
            rejected_speech: None,
            rejected_answers: None,
            runtime,
            pending_settings,
            model_root,
            local_model,
            update_check: UpdateCheck::Idle,
            sources: Default::default(),
            error: None,
            chooser: None,
            meeting: None,
            owned_session_diagnostics: None,
            stopping: false,
            close_after_stop: None,
        })
    }

    fn edit_settings(&mut self, edit: impl FnOnce(&mut DesktopSettings)) -> Result<()> {
        self.edit_settings_checked(|settings| {
            edit(settings);
            Ok(())
        })
    }

    fn edit_settings_checked(
        &mut self,
        edit: impl FnOnce(&mut DesktopSettings) -> Result<()>,
    ) -> Result<()> {
        let mut writer = self.settings_store.open_writer()?;
        let mut settings = self.settings_store.read_existing()?;
        edit(&mut settings)?;
        writer.save(&settings)?;
        self.settings = settings;
        Ok(())
    }

    /// Starting or editing setup is unsafe while the old meeting drains.
    fn is_idle(&self) -> bool {
        self.meeting.is_none() && !self.stopping
    }

    fn speech_rejected(&self) -> bool {
        self.rejected_speech.is_some() && self.rejected_speech == self.settings.cloud_speech
    }

    fn note_start_failure(&mut self, error: &anyhow::Error) {
        match session::reconnect_required(error) {
            Some(session::Reconnect::Speech) => {
                self.rejected_speech = self.settings.cloud_speech.clone()
            }
            Some(session::Reconnect::Answers) => self.reject_answers(),
            None => {}
        }
    }

    fn speech_ready(&self) -> bool {
        if self.settings.cloud_speech.is_some() {
            !self.speech_rejected()
        } else {
            self.local_model.is_ready_for(&self.settings.local_speech)
        }
    }

    fn reject_answers(&mut self) {
        self.rejected_answers = self.settings.answer_recipient_id();
        if self.onboarding == Some(Step::Ready) {
            self.onboarding = Some(Step::Answers);
        }
    }

    fn confirm_answers(&mut self) {
        self.rejected_answers = None;
    }

    fn answers_rejected(&self) -> bool {
        self.rejected_answers.is_some()
            && self.rejected_answers == self.settings.answer_recipient_id()
    }

    fn can_change_answer_mode(&self, transcription_only: bool) -> bool {
        self.settings.has_answer_provider() && (!transcription_only || !self.answers_rejected())
    }

    fn can_start(&self, transcription_only: bool) -> bool {
        self.is_idle()
            && self.guide_allows_start()
            && self.speech_ready()
            && (transcription_only || !self.answers_rejected())
            && (self.settings.preferences.audio.microphone_enabled
                || self.settings.preferences.audio.system_audio_enabled)
    }

    fn sync_local_model(&mut self) {
        if self.local_model.selection != self.settings.local_speech {
            self.local_model =
                LocalModelPreparation::new(self.settings.local_speech.clone(), &self.model_root);
        }
    }
}

struct SetupWindow {
    capture_privacy: capture_privacy::Controller,
    actions: Option<actions::Actions>,
    action_focus: gpui::FocusHandle,
    accessibility: Option<Rc<accessibility::Bridge>>,
    settings_window: Option<settings_window::SettingsWindow>,
    diagnostic_export: diagnostics::Export,
    translucent_backdrop: bool,
    desktop: Option<Desktop>,
    window: AnyWindowHandle,
    answer_setup: Option<answer_setup::AnswerSetup>,
    chatgpt_settings: Option<chatgpt_settings::ChatGptSettings>,
    grok_build_settings: Option<grok_build_settings::GrokBuildSettings>,
    context_settings: Option<context_settings::ContextSettings>,
    meeting_context_draft: Option<MeetingContextDraft>,
    transcription_only: bool,
    speech_setup: Option<SpeechSetup>,
    speech_consent: Option<PendingSpeechStart>,
    local_model_options_open: bool,
    pending_plan_start: Option<PendingPlanStart>,
    display_share: Option<DisplayShareOwner>,
    smoke_color: Option<u32>,
    expanded_size: Size<Pixels>,
    hint_shortcut_editor: Option<hotkey::HintShortcutEditor>,
}

impl SetupWindow {
    fn new(
        desktop: Option<Desktop>,
        window: AnyWindowHandle,
        display_share: Option<DisplayShareOwner>,
        cx: &mut Context<Self>,
    ) -> Self {
        let smoke_color = desktop.is_none().then_some(smoke::INITIAL_COLOR);
        if let (Some(owner), Some(desktop)) = (&display_share, &desktop) {
            owner.set_position_locked(desktop.settings.preferences.panel.position_locked);
        }
        let mut setup = Self {
            capture_privacy: capture_privacy::Controller::new(cx),
            actions: None,
            action_focus: cx.focus_handle().tab_stop(false),
            accessibility: None,
            settings_window: None,
            diagnostic_export: diagnostics::Export::Idle,
            translucent_backdrop: false,
            desktop,
            window,
            answer_setup: None,
            chatgpt_settings: None,
            grok_build_settings: None,
            context_settings: None,
            meeting_context_draft: None,
            transcription_only: false,
            speech_setup: None,
            speech_consent: None,
            local_model_options_open: false,
            pending_plan_start: None,
            display_share,
            smoke_color,
            expanded_size: PANEL_SIZE,
            hint_shortcut_editor: None,
        };
        if setup
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.onboarding != Some(Step::Welcome))
        {
            setup.prepare_model(false, cx);
            setup.reload_sources(cx);
        }
        setup
    }
}
