mod chatgpt_settings;
mod child;
mod custom_answer;
mod grok_build_settings;
mod hint_shortcut;
mod meeting_context;
mod quartz;
mod run_loop;
mod state;

use chatgpt_settings::ChatGptSetup;
use child::plan_owner::PlanOwnerProcess;
use child::{Helper, Role};
use freely_mac_host::local::{
    application_directory, plan_owner_lock_path, read_application_preferences, runtime_directory,
    try_lock_file, DisplayShareStatus, HiddenIdleProof, HostStatus, LocalServer, PanelExit,
    ProcessExit, Request, DESKTOP_RELEASE, DISPLAY_SHARE_TIMEOUT,
};
use freely_mac_host::plan_owner::Scope as PlanScope;
use freely_mac_host::protocol::{
    read_message, write_message, ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate,
    ChatGptSettingsEvent, CloudSpeechSettingsUpdate, CloudSpeechStart, CustomAnswerSettingsRequest,
    CustomAnswerSettingsUpdate, DisplayShareRecovery, GrokBuildSettingsEvent,
    GrokBuildSettingsOutput, HintShortcutError, HintShortcutState, LanguageSaveError,
    LocalAnswerSettingsUpdate, MeetingAudioAction, MeetingContextSave, MeetingContextSaveFailure,
    MeetingContextSettings, MeetingLanguage, MeetingMicrophone, MeetingPreparation,
    MeetingQuickAction, MeetingStart, MeetingStartContext, MeetingStartId, MeetingSystemAudio,
    PanelCommand, PanelEvent, PanelOpacityError, PanelSnapshot, PassiveFocusReport,
    PresentationAction, PresentationFailure, PresentationReply, PresentationRequest, Route,
    ScreenContextAction, ScreenContextFailure, ScreenContextReply, SessionCommand, SessionEvent,
    SessionSnapshot, ShellAction, TextSizeError, TranscriptExportError, WhisperLanguage,
    GROK_RETIREMENT_UNCONFIRMED, PANEL_OPACITY_CHOICES,
};
use freely_mac_host::protocol::{AnswerEdit, DiagnosticsOwner, DiagnosticsReply, MeetingShortcut};
use freely_storage::{
    ApiAnswerSettings, CloudSpeechSettings, DesktopLocalSpeechModel, DesktopSettings,
    DesktopSettingsStore, HotkeyAction, InterfaceLanguage, LocalAnswerSettings, PanelGeometry,
    PanelPreferences, PreferencesError, ShortcutBinding, ShortcutChord, SystemAudioScope,
    DEFAULT_TEXT_SIZE_PERCENT, TEXT_SIZE_PERCENT_CHOICES,
};
use grok_build_settings::GrokBuildSetup;
use hint_shortcut::{desktop_shortcuts, save_hint_shortcut};
use quartz::{Hotkeys, RecoveryKey, RecoveryMode};
use run_loop::RunLoopWake;
use state::{DisplayShare, ShellState};
use std::collections::VecDeque;
use std::io::{self, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

const HIDE_TIMEOUT: Duration = Duration::from_secs(2);
const END_TIMEOUT: Duration = Duration::from_secs(2);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const PLAN_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const HELPER_RETRY: Duration = Duration::from_millis(50);
const CONNECTION_SETTINGS_UNAVAILABLE: &str =
    "Return to meeting preparation before changing the connection.";
const CONNECTION_SETTINGS_UNCONFIRMED: &str =
    "Hide and reopen Freely to confirm the saved connection before starting.";

enum Event {
    Request(Request, UnixStream),
    Hotkey(HotkeyAction),
    MeetingShortcut((u64, u32), MeetingShortcut),
    DisplayShareRecoveryKey(RecoveryMode, RecoveryKey),
    Panel(u32, PanelEvent),
    Session(u32, SessionEvent),
    ChatGptSettings(u32, ChatGptSettingsEvent),
    GrokBuildSettings(u32, GrokBuildSettingsOutput),
    PlanOwnerLaunched([u8; 16], io::Result<PlanOwnerProcess>),
    Drained(Role, u32),
}

#[derive(Clone)]
struct EventSender {
    events: Sender<Event>,
    wake: RunLoopWake,
}

impl EventSender {
    fn send(&self, event: Event) -> Result<(), mpsc::SendError<Event>> {
        self.events.send(event)?;
        self.wake.signal();
        Ok(())
    }
}

struct ClosingPanel {
    revision: u64,
    until: Instant,
    sent: bool,
    acknowledged: bool,
    forced: bool,
}

#[derive(Clone, Copy)]
enum DiagnosticsResponse {
    Preparation { request_id: u64, host_error: bool },
    Result(DiagnosticsReply),
}

#[derive(Default)]
struct DisplayShareRecoveryCheck {
    unlock_tested: bool,
    show_tested: bool,
}

struct Panel {
    process: Helper<PanelCommand>,
    revision: u64,
    startup_until: Instant,
    visible: bool,
    hint_shortcut_sent: Option<HintShortcutState>,
    panel_opacity_result: Option<Result<f64, PanelOpacityError>>,
    position_lock_result: Option<Result<bool, ()>>,
    text_size_result: Option<Result<u8, TextSizeError>>,
    answer_language_result: Option<(u64, Result<MeetingLanguage, LanguageSaveError>)>,
    whisper_language_result: Option<(u64, Result<WhisperLanguage, LanguageSaveError>)>,
    display_share_failed: bool,
    recovery_check: Option<DisplayShareRecoveryCheck>,
    recovery_status_sent: Option<DisplayShareRecovery>,
    closing: Option<ClosingPanel>,
    export_failure: Option<TranscriptExportError>,
    last_diagnostics_request: u64,
    diagnostics_response: Option<DiagnosticsResponse>,
    screen_request: Option<u64>,
    screen_reply: Option<ScreenContextReply>,
    screen_invalidation: Option<ScreenContextReply>,
    presentation_request: Option<u64>,
    presentation_reply: Option<PresentationReply>,
    last_chatgpt_request: u64,
    chatgpt_replies: VecDeque<(u64, ChatGptSettingsEvent)>,
    last_grok_build_request: u64,
    grok_build_reply: Option<(u64, GrokBuildSettingsEvent)>,
    meeting_context_result: Option<Result<MeetingContextSettings, MeetingContextSaveFailure>>,
    custom_answer_result: Option<Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>>,
}

struct Session {
    process: Helper<SessionCommand>,
    hidden_idle_end_ack: bool,
    grok_retirement_pending: bool,
    end_requested: bool,
    end_sent: bool,
    end_deadline: Option<Instant>,
    end_deadline_error: Option<&'static str>,
    ui_sent: Option<u64>,
    ui_applied: Option<u64>,
    export_panel_revision: Option<u64>,
    screen_owner: Option<u64>,
    screen_revoke_pending: bool,
    presentation_revoke: Option<(u64, PresentationRequest)>,
    startup_speech: Option<CloudSpeechStart>,
    startup_plan: Option<PlanScope>,
    plan_drained: bool,
    plan_failure: Option<&'static str>,
    uses_plan: bool,
    startup_context: MeetingStartContext,
    startup_settings_revision: Option<[u8; 32]>,
    start_request: Option<MeetingStartId>,
    revoke_cloud_speech: bool,
}

impl Session {
    fn request_end(&mut self) {
        if !self.end_requested {
            self.end_requested = true;
            self.end_deadline = Some(Instant::now() + END_TIMEOUT);
        }
    }

    fn annotate_end_timeout(&self, snapshot: &mut SessionSnapshot) {
        if let Some(message) = self.end_deadline_error {
            snapshot.error = Some(match snapshot.error.take() {
                Some(error) => format!("{message}\n{error}"),
                None => message.into(),
            });
        }
    }
}

struct PendingMeeting {
    request_id: MeetingStartId,
    context: MeetingStartContext,
    settings_revision: [u8; 32],
    transcription_only: bool,
}

struct Host {
    helpers: PathBuf,
    runtime: PathBuf,
    events: EventSender,
    hotkeys: Hotkeys,
    shell: ShellState,
    desktop_settings: Option<DesktopSettingsStore>,
    local_answer_result: Option<Result<LocalAnswerSettingsUpdate, String>>,
    api_answer_result: Option<Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>>,
    cloud_speech_result: Option<Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>>,
    local_speech_result: Option<Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>>,
    hint_shortcut_result: Option<Result<(), HintShortcutError>>,
    connection_settings_unconfirmed: bool,
    ui_revision: u64,
    share_replies: Vec<(Instant, UnixStream)>,
    revision: u64,
    desired_visible: bool,
    reveal_primary_revision: Option<u64>,
    focus_question: bool,
    show_answer: bool,
    confirm_end: bool,
    probe_passive: bool,
    passive: Option<PassiveFocusReport>,
    panel: Option<Panel>,
    panel_exit: Option<PanelExit>,
    panel_snapshot: PanelSnapshot,
    panel_writes: PanelWrites,
    chatgpt_setup: Option<ChatGptSetup>,
    grok_build_setup: Option<GrokBuildSetup>,
    session: Option<Session>,
    preview_grok_retirement_unconfirmed: bool,
    start_session: bool,
    startup_speech: Option<CloudSpeechStart>,
    startup_plan: Option<PlanScope>,
    plan_startup_until: Option<Instant>,
    plan_launching: Option<[u8; 16]>,
    plan_owner: Option<PlanOwnerProcess>,
    startup_context: Option<PendingMeeting>,
    meeting_ready: Option<MeetingStartId>,
    session_exit: Option<ProcessExit>,
    hidden_idle_end_generation: u64,
    hidden_idle_end_pid: Option<u32>,
    hidden_idle_attempt: Option<HiddenIdleProof>,
    session_snapshot: SessionSnapshot,
    session_changed: bool,
    quitting: bool,
    error: Option<String>,
}

impl Host {
    fn new(
        helpers: PathBuf,
        runtime: PathBuf,
        events: EventSender,
        hotkeys: Hotkeys,
        shell: ShellState,
        desktop_settings: Option<DesktopSettingsStore>,
    ) -> Self {
        Self {
            helpers,
            runtime,
            events,
            hotkeys,
            shell,
            desktop_settings,
            local_answer_result: None,
            api_answer_result: None,
            cloud_speech_result: None,
            local_speech_result: None,
            hint_shortcut_result: None,
            connection_settings_unconfirmed: false,
            ui_revision: 0,
            share_replies: Vec::new(),
            revision: 0,
            desired_visible: false,
            reveal_primary_revision: None,
            focus_question: false,
            show_answer: false,
            confirm_end: false,
            probe_passive: false,
            passive: None,
            panel: None,
            panel_exit: None,
            panel_snapshot: PanelSnapshot::default(),
            panel_writes: PanelWrites::default(),
            chatgpt_setup: None,
            grok_build_setup: None,
            session: None,
            preview_grok_retirement_unconfirmed: false,
            start_session: false,
            startup_speech: None,
            startup_plan: None,
            plan_startup_until: None,
            plan_launching: None,
            plan_owner: None,
            startup_context: None,
            meeting_ready: None,
            session_exit: None,
            hidden_idle_end_generation: 0,
            hidden_idle_end_pid: None,
            hidden_idle_attempt: None,
            session_snapshot: idle_snapshot("Idle"),
            session_changed: false,
            quitting: false,
            error: None,
        }
    }

    fn status(&self) -> HostStatus {
        HostStatus {
            host_pid: std::process::id(),
            revision: self.revision,
            desired_visible: self.desired_visible,
            visible: self.panel.as_ref().is_some_and(|panel| panel.visible),
            panel_pid: self.panel.as_ref().map(|panel| panel.process.pid()),
            panel_exit: self.panel_exit.clone(),
            session_pid: self.session.as_ref().map(|session| session.process.pid()),
            session_exit: self.session_exit.clone(),
            #[cfg(not(feature = "desktop-release"))]
            preview_evidence: freely_mac_host::local::preview_evidence_id().map(|run_id| {
                freely_mac_host::local::PreviewEvidenceStatus {
                    run_id,
                    capture_ready: self.session_snapshot.capture_ready,
                    interim_segments: self
                        .session_snapshot
                        .transcript
                        .iter()
                        .filter(|line| {
                            matches!(
                                line.timing.map(|timing| timing.detail),
                                Some(freely_mac_host::protocol::TranscriptDetail::Interim)
                            )
                        })
                        .count(),
                }
            }),
            hidden_idle: self.hidden_idle_attempt.filter(|proof| {
                proof.acknowledged_monotonic_ns.is_some()
                    && !self.desired_visible
                    && !self.quitting
                    && !self.start_session
                    && self.panel.is_none()
                    && self.session.is_none()
                    && self.revision == proof.hide_revision
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .panel_exit
                        .as_ref()
                        .is_some_and(|exit| proof.matches_panel_exit(exit))
            }),
            hotkeys: self.hotkeys.status(),
            hotkey_tap: self.hotkeys.tap_status(),
            display_share: self.display_share_status(),
            draft_utf16_len: self.panel_snapshot.draft.encode_utf16().count(),
            selection: self.panel_snapshot.selection,
            route: self.panel_snapshot.route,
            scroll: self.panel_snapshot.scroll,
            draft_scroll: self.panel_snapshot.draft_scroll,
            session_status: self.session_snapshot.status.clone(),
            session_error: self.session_snapshot.error.clone(),
            transcript_segments: self.session_snapshot.transcript_segments,
            audio_seconds: self.session_snapshot.audio_seconds,
            generation_status: self.session_snapshot.generation_status.clone(),
            passive: self.passive.clone(),
            error: self.error.clone(),
        }
    }

    fn event(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Request(request, mut reply) => {
                let begin = matches!(request, Request::BeginDisplayShare);
                self.reap()?;
                self.request(request);
                self.reconcile()?;
                let status = self.status();
                if begin && status.display_share.active && !status.display_share.ready {
                    self.share_replies
                        .push((Instant::now() + DISPLAY_SHARE_TIMEOUT, reply));
                } else {
                    let _ = write_message(&mut reply, &status);
                }
            }
            Event::MeetingShortcut(target, shortcut) => {
                if self.visible_meeting() == Some(target) {
                    if let (Some(panel), Some(session_id)) =
                        (&self.panel, self.session_snapshot.active_session_id())
                    {
                        // A busy panel may drop navigation. Never replay it on a successor.
                        let _ = panel.process.send(PanelCommand::MeetingShortcut {
                            revision: target.0,
                            session_id: session_id.to_owned(),
                            shortcut,
                        });
                    }
                }
            }
            Event::Hotkey(action) => {
                let action = if action == HotkeyAction::AnswerNow {
                    Some(if DESKTOP_RELEASE {
                        ShellAction::QuickAction {
                            action: MeetingQuickAction::Hint,
                        }
                    } else {
                        ShellAction::Ask {
                            question: String::new(),
                        }
                    })
                } else if DESKTOP_RELEASE
                    && self.shell.display_share() == DisplayShare::Inactive
                    && (action == HotkeyAction::EndSession
                        || (action == HotkeyAction::StartStopSession && self.session.is_some()))
                {
                    Some(ShellAction::ConfirmEnd)
                } else {
                    quartz::shell_action(action)
                };
                if let Some(action) = action {
                    self.action(action);
                }
            }
            Event::DisplayShareRecoveryKey(mode, key) => self.display_share_recovery_key(mode, key),
            Event::Panel(pid, event) => self.panel_event(pid, event),
            Event::Session(pid, event) => self.session_event(pid, event),
            Event::ChatGptSettings(pid, event) => self.chatgpt_settings_event(pid, event),
            Event::GrokBuildSettings(pid, event) => self.grok_build_settings_event(pid, event),
            Event::PlanOwnerLaunched(lease, launched) => {
                self.plan_owner_launched(lease, launched);
            }
            Event::Drained(Role::Panel, pid) => {
                if let Some(panel) = self
                    .panel
                    .as_mut()
                    .filter(|panel| panel.process.pid() == pid)
                {
                    panel.process.drained = true;
                }
            }
            Event::Drained(Role::Session, pid) => {
                if let Some(session) = self
                    .session
                    .as_mut()
                    .filter(|session| session.process.pid() == pid)
                {
                    session.process.drained = true;
                }
            }
            Event::Drained(Role::ChatGptSettings, pid) => {
                self.chatgpt_settings_drained(pid);
            }
            Event::Drained(Role::GrokBuildSettings, pid) => self.grok_build_settings_drained(pid),
        }
        Ok(())
    }

    fn request(&mut self, request: Request) {
        if self.quitting {
            return;
        }
        match request {
            Request::Status => {}
            Request::EnableHotkeys => self.set_hotkeys(true),
            Request::DisableHotkeys => self.set_hotkeys(false),
            Request::BeginDisplayShare => {
                self.begin_display_share();
            }
            Request::EndDisplayShare => self.end_display_share(),
            Request::Action(action) => self.action(action),
            Request::ProbePassive => {
                if self.show(false) {
                    self.passive = None;
                    self.probe_passive = true;
                }
            }
            Request::Quit => {
                self.quitting = true;
                self.hide();
                self.end();
            }
        }
    }

    fn set_hotkeys(&mut self, enabled: bool) {
        if !enabled && self.shell.display_share() != DisplayShare::Inactive {
            self.error = Some("Keep recovery shortcuts enabled until Freely is shown again".into());
            return;
        }
        if enabled && self.shell.display_share() == DisplayShare::Active {
            self.error = Some("End display sharing before requesting hotkey access".into());
            return;
        }
        if let Err(error) = self.shell.set_hotkeys_enabled(enabled) {
            self.error = Some(format!("Freely hotkey preference: {error}"));
            return;
        }
        self.error = None;
        if enabled {
            self.hotkeys.enable();
        } else {
            self.hotkeys.disable();
        }
    }

    fn begin_display_share(&mut self) -> bool {
        if self.shell.display_share() == DisplayShare::Active {
            return true;
        }
        if self.plan_privacy_pending_reason().is_some() {
            self.error = Some(
                "Wait for ChatGPT Plan and the meeting to finish preparing before hiding Freely."
                    .into(),
            );
            return false;
        }
        if let Err(error) = self.shell.set_display_share(DisplayShare::Active) {
            self.error = Some(format!("Freely display-share lock: {error}"));
            return false;
        }
        self.ui_revision += 1;
        self.error = None;
        self.hide();
        true
    }

    fn end_display_share(&mut self) {
        if self.shell.display_share() == DisplayShare::Active {
            self.error = self
                .shell
                .set_display_share(DisplayShare::AwaitingShow)
                .err()
                .map(|error| format!("Freely display-share unlock: {error}"));
        }
    }

    fn display_share_recovery_key(&mut self, mode: RecoveryMode, key: RecoveryKey) {
        if self.quitting || !DESKTOP_RELEASE || !self.hotkeys.recovery_available() {
            return;
        }
        match (mode, self.shell.display_share(), key) {
            (RecoveryMode::Checking(revision), DisplayShare::Inactive, key)
                if self.desired_visible && revision == self.revision =>
            {
                if let Some(check) = self
                    .panel
                    .as_mut()
                    .filter(|panel| {
                        panel.revision == revision && panel.visible && panel.closing.is_none()
                    })
                    .and_then(|panel| panel.recovery_check.as_mut())
                {
                    match key {
                        RecoveryKey::Unlock => check.unlock_tested = true,
                        RecoveryKey::Show => check.show_tested = true,
                    }
                }
            }
            (RecoveryMode::Locked, DisplayShare::Active, RecoveryKey::Unlock)
                if self.display_share_pending_reason().is_none() =>
            {
                self.end_display_share();
            }
            (RecoveryMode::AwaitingShow, DisplayShare::AwaitingShow, RecoveryKey::Show) => {
                self.action(ShellAction::Show);
            }
            _ => {}
        }
    }

    fn display_share_status(&self) -> DisplayShareStatus {
        let active = self.shell.display_share() == DisplayShare::Active;
        let reason = match self.shell.display_share() {
            DisplayShare::Inactive => None,
            DisplayShare::AwaitingShow => Some("awaiting_show"),
            DisplayShare::Active => self.display_share_pending_reason(),
        };
        DisplayShareStatus {
            active,
            ready: active && reason.is_none(),
            reason: reason.map(str::to_owned),
        }
    }

    fn display_share_pending_reason(&self) -> Option<&'static str> {
        if let Some(reason) = self.plan_privacy_pending_reason() {
            return Some(reason);
        }
        if DESKTOP_RELEASE {
            if self.grok_build_setup.is_some() {
                return Some("waiting_for_grok_build_settings_exit");
            }
            match Role::GrokBuildSettings.is_running(&self.runtime) {
                Ok(true) => return Some("waiting_for_previous_grok_build_settings_exit"),
                Err(_) => return Some("grok_build_settings_state_unavailable"),
                Ok(false) => {}
            }
        }
        if self.chatgpt_setup.is_some() {
            return Some("waiting_for_chatgpt_settings_exit");
        }
        match Role::ChatGptSettings.is_running(&self.runtime) {
            Ok(true) => return Some("waiting_for_previous_chatgpt_settings_exit"),
            Err(_) => return Some("chatgpt_settings_state_unavailable"),
            Ok(false) => {}
        }
        if self.panel.is_some() {
            return Some("waiting_for_panel_exit");
        }
        match Role::Panel.is_running(&self.runtime) {
            Ok(true) => return Some("waiting_for_previous_panel_exit"),
            Err(_) => return Some("panel_state_unavailable"),
            Ok(false) => {}
        }
        match &self.session {
            Some(session) if session.ui_applied == Some(self.ui_revision) => None,
            Some(_) => Some("waiting_for_service_ui"),
            None => match Role::Session.is_running(&self.runtime) {
                Ok(true) => Some("waiting_for_previous_service_exit"),
                Ok(false) => None,
                Err(_) => Some("service_state_unavailable"),
            },
        }
    }

    fn plan_privacy_pending_reason(&self) -> Option<&'static str> {
        if !DESKTOP_RELEASE {
            return None;
        }
        if self.session.as_ref().is_some_and(|session| {
            session.uses_plan && !session.end_requested && !self.session_snapshot.capture_ready
        }) {
            return Some("waiting_for_chatgpt_plan_meeting");
        }
        if self.startup_plan.is_some() || self.plan_launching.is_some() {
            return Some("waiting_for_chatgpt_plan_meeting");
        }
        if let Some(owner) = &self.plan_owner {
            return (!owner.permits_hidden_ui()).then_some("waiting_for_chatgpt_plan_headless");
        }
        match try_lock_file(&plan_owner_lock_path(&self.runtime)) {
            Ok(Some(_)) => None,
            Ok(None) => Some("waiting_for_previous_chatgpt_plan_exit"),
            Err(_) => Some("chatgpt_plan_state_unavailable"),
        }
    }

    fn reply_to_display_share(&mut self) {
        if self.share_replies.is_empty() {
            return;
        }
        let status = self.status();
        let now = Instant::now();
        self.share_replies.retain_mut(|(deadline, reply)| {
            if self.quitting
                || !status.display_share.active
                || status.display_share.ready
                || now >= *deadline
            {
                let _ = write_message(reply, &status);
                false
            } else {
                true
            }
        });
    }

    fn action(&mut self, action: ShellAction) {
        if self.quitting {
            return;
        }
        match action {
            ShellAction::Show => {
                if self.show(true) {
                    self.reveal_primary_revision = self.panel.as_ref().and_then(|panel| {
                        (panel.visible
                            && panel.closing.is_none()
                            && panel.revision == self.revision)
                            .then_some(panel.revision)
                    });
                }
            }
            ShellAction::Hide => self.hide_explicitly(),
            ShellAction::Toggle => {
                if self.desired_visible {
                    self.hide();
                } else {
                    self.show(false);
                }
            }
            ShellAction::FocusQuestion => {
                if self.show(false) {
                    self.focus_question = true;
                }
            }
            ShellAction::Start => self.start(),
            ShellAction::End => self.end(),
            ShellAction::ConfirmEnd if self.start_pending() => self.end(),
            ShellAction::ConfirmEnd => {
                if DESKTOP_RELEASE
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.end_requested)
                    && self.show(false)
                {
                    self.confirm_end = true;
                }
            }
            ShellAction::ToggleSession => {
                if self.start_pending()
                    || self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.end_requested)
                {
                    self.end();
                } else {
                    self.start();
                }
            }
            ShellAction::Ask { question } => self.session_command(SessionCommand::Ask { question }),
            ShellAction::QuickAction { action } => self.quick_action(action),
            ShellAction::StopAnswer { generation } => {
                self.session_command(SessionCommand::StopAnswer { generation });
            }
            ShellAction::RetryAnswer { generation } => {
                self.session_command(SessionCommand::RetryAnswer { generation });
            }
            ShellAction::TogglePause => self.session_command(SessionCommand::TogglePause {
                power_revision: self.session_snapshot.power_revision,
            }),
            ShellAction::EnableShortcuts if self.session.is_none() => {
                self.set_hotkeys(true);
                self.session_snapshot.error = self.error.clone().or_else(|| {
                    (!self.hotkeys.tap_status().enabled).then(|| {
                        "Allow Freely in macOS Accessibility, then enable shortcuts again.".into()
                    })
                });
                self.session_changed = true;
            }
            ShellAction::EnableShortcuts => {}
            ShellAction::ToggleMicrophone => {
                self.session_command(SessionCommand::ToggleMicrophone {
                    power_revision: self.session_snapshot.power_revision,
                })
            }
            ShellAction::ToggleSystemAudio => {
                self.session_command(SessionCommand::ToggleSystemAudio {
                    power_revision: self.session_snapshot.power_revision,
                })
            }
            // Audio recovery requires the authenticated panel's current snapshot.
            ShellAction::RetryAudioSource(_) => {}
            ShellAction::ClearAnswer | ShellAction::TogglePin => {
                let controls = self.session_snapshot.answer_controls;
                let Some(generation) = controls.displayed else {
                    return;
                };
                let edit = if matches!(action, ShellAction::ClearAnswer) {
                    AnswerEdit::Clear
                } else if controls.frozen {
                    AnswerEdit::Unfreeze
                } else {
                    AnswerEdit::Freeze
                };
                self.session_command(SessionCommand::EditAnswer { generation, edit });
            }
        }
    }

    fn visible_meeting(&self) -> Option<(u64, u32)> {
        let panel = self.panel.as_ref()?;
        let session = self.session.as_ref()?;
        self.session_snapshot.active_session_id()?;
        (DESKTOP_RELEASE
            && !self.quitting
            && !session.end_requested
            && self.shell.display_share() == DisplayShare::Inactive
            && self.desired_visible
            && panel.visible
            && panel.closing.is_none()
            && self.revision == panel.revision)
            .then(|| (panel.revision, session.process.pid()))
    }

    fn show(&mut self, explicit: bool) -> bool {
        match self.shell.display_share() {
            DisplayShare::Active => return false,
            DisplayShare::AwaitingShow => {
                if !explicit {
                    return false;
                }
                if let Err(error) = self.shell.set_display_share(DisplayShare::Inactive) {
                    self.error = Some(format!("Freely post-share Show: {error}"));
                    return false;
                }
                self.ui_revision += 1;
            }
            DisplayShare::Inactive => {}
        }
        if !self.desired_visible {
            self.hidden_idle_attempt = None;
            self.revision += 1;
            self.desired_visible = true;
            self.passive = None;
            self.error = None;
        }
        true
    }

    fn hide(&mut self) {
        self.reveal_primary_revision = None;
        if !self.desired_visible {
            return;
        }
        self.hidden_idle_end_pid = None;
        self.hidden_idle_attempt = None;
        self.revision += 1;
        self.desired_visible = false;
        self.focus_question = false;
        self.show_answer = false;
        self.confirm_end = false;
        self.probe_passive = false;
        if let Some(panel) = &mut self.panel {
            if panel.closing.is_none() {
                panel.closing = Some(ClosingPanel {
                    revision: self.revision,
                    until: Instant::now() + HIDE_TIMEOUT,
                    sent: false,
                    acknowledged: false,
                    forced: false,
                });
            }
        }
    }

    fn hide_explicitly(&mut self) {
        let session_pid = self.hidden_idle_end_pid.take();
        let ready_to_hide = DESKTOP_RELEASE
            && self.desired_visible
            && self.session.is_none()
            && !self.start_session
            && self.shell.display_share() == DisplayShare::Inactive;
        let panel_pid = self
            .panel
            .as_ref()
            .filter(|panel| ready_to_hide && panel.visible && panel.closing.is_none())
            .map(|panel| panel.process.pid());
        self.hide();
        if let Some((session_pid, panel_pid)) = session_pid.zip(panel_pid) {
            self.hidden_idle_attempt = Some(HiddenIdleProof {
                end_generation: self.hidden_idle_end_generation,
                session_pid,
                panel_pid,
                hide_revision: self.revision,
                acknowledged_monotonic_ns: None,
            });
        }
    }

    fn start(&mut self) {
        if self.desktop_settings.is_some() {
            if self.session.is_none() {
                self.show(false);
            }
            return;
        }
        if self.preview_grok_retirement_unconfirmed {
            return;
        }
        if self
            .session
            .as_ref()
            .is_none_or(|session| session.end_requested)
        {
            self.start_session = true;
        }
    }

    fn start_prepared(
        &mut self,
        start: MeetingStart,
        confirmed_speech: Option<CloudSpeechSettings>,
    ) {
        if self.quitting
            || self.start_session
            || self.session.is_some()
            || self.shell.display_share() != DisplayShare::Inactive
        {
            return;
        }
        if self.connection_settings_unconfirmed {
            self.session_snapshot.error = Some(CONNECTION_SETTINGS_UNCONFIRMED.into());
            self.session_changed = true;
            return;
        }
        if self.grok_build_settings_busy() {
            self.session_snapshot.error = Some("Wait for Grok Build settings to finish.".into());
            self.session_changed = true;
            return;
        }
        let Some(store) = self.desktop_settings.as_ref() else {
            return;
        };
        self.panel_snapshot.transcription_only = start.transcription_only;
        if !start.context.is_valid() {
            self.session_snapshot.error = Some(match start.preparation.interface_language {
                MeetingLanguage::English => "Shorten the meeting notes or pinned facts.".into(),
                MeetingLanguage::Russian => "Сократите заметки или закреплённые факты.".into(),
            });
            self.session_changed = true;
            return;
        }
        let preparation = match save_meeting_preparation(
            store,
            start.preparation,
            confirmed_speech,
            start.transcription_only,
        ) {
            Ok(preparation) => preparation,
            Err(error) => {
                self.session_snapshot.error = Some(error.to_string());
                self.session_changed = true;
                return;
            }
        };
        if preparation.plan.is_some()
            && (self.plan_owner.is_some() || self.plan_launching.is_some())
        {
            self.session_snapshot.error =
                Some("Wait for the previous ChatGPT Plan session to finish.".into());
            self.session_changed = true;
            return;
        }
        self.startup_speech = preparation.speech;
        self.startup_plan = preparation.plan;
        self.plan_startup_until = self
            .startup_plan
            .as_ref()
            .map(|_| Instant::now() + PLAN_STARTUP_TIMEOUT);
        self.startup_context = Some(PendingMeeting {
            request_id: start.request_id,
            context: start.context,
            settings_revision: preparation.settings_revision,
            transcription_only: start.transcription_only,
        });
        self.hidden_idle_end_pid = None;
        self.start_session = true;
    }

    fn editable_desktop_settings(&self) -> Option<&DesktopSettingsStore> {
        self.desktop_settings.as_ref().filter(|_| {
            !self.quitting
                && !self.start_session
                && !self.connection_settings_unconfirmed
                && !self.grok_build_settings_busy()
                && self.shell.display_share() == DisplayShare::Inactive
        })
    }

    fn connection_settings_store(&self) -> Option<&DesktopSettingsStore> {
        self.editable_desktop_settings()
            .filter(|_| self.session.is_none())
    }

    fn set_local_answer(&mut self, connection: Option<LocalAnswerSettings>) {
        let result = if let Some(store) = self.connection_settings_store() {
            save_local_answer(store, connection).map_err(|error| error.to_string())
        } else {
            Err(CONNECTION_SETTINGS_UNAVAILABLE.into())
        };
        self.local_answer_result = Some(result);
    }

    fn set_api_answer(&mut self, selection: ApiAnswerSelection) {
        let result = if let Some(store) = self.connection_settings_store() {
            save_api_answer(store, selection)
        } else {
            Err(ApiAnswerSettingsFailure::Rejected(
                CONNECTION_SETTINGS_UNAVAILABLE.into(),
            ))
        };
        if matches!(
            &result,
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_)
                | ApiAnswerSettingsFailure::SelectionChanged)
        ) {
            self.connection_settings_unconfirmed = true;
        }
        self.api_answer_result = Some(result);
    }

    fn set_custom_answer(&mut self, request: CustomAnswerSettingsRequest) {
        let result = self
            .connection_settings_store()
            .ok_or_else(|| {
                ApiAnswerSettingsFailure::Rejected(CONNECTION_SETTINGS_UNAVAILABLE.into())
            })
            .and_then(|store| custom_answer::save(store, request));
        if matches!(
            &result,
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_)
                | ApiAnswerSettingsFailure::SelectionChanged)
        ) || result
            .as_ref()
            .is_ok_and(|update| update.durability_warning)
        {
            self.connection_settings_unconfirmed = true;
        }
        if let Some(panel) = self.panel.as_mut() {
            panel.custom_answer_result = Some(result);
        }
    }

    fn set_cloud_speech(&mut self, connection: Option<CloudSpeechSettings>) {
        let result = match self.connection_settings_store() {
            Some(store) => save_cloud_speech(store, connection),
            None => Err(ApiAnswerSettingsFailure::Rejected(
                CONNECTION_SETTINGS_UNAVAILABLE.into(),
            )),
        };
        if matches!(
            &result,
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_)
                | ApiAnswerSettingsFailure::SelectionChanged)
        ) {
            self.connection_settings_unconfirmed = true;
        }
        self.cloud_speech_result = Some(result);
    }

    fn set_local_speech_model(&mut self, model: DesktopLocalSpeechModel) {
        let result = match self.connection_settings_store() {
            Some(store) => save_local_speech_model(store, model),
            None => Err(ApiAnswerSettingsFailure::Rejected(
                CONNECTION_SETTINGS_UNAVAILABLE.into(),
            )),
        };
        if matches!(
            &result,
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_))
        ) {
            self.connection_settings_unconfirmed = true;
        }
        self.local_speech_result = Some(result);
    }

    fn set_hint_shortcut(
        &mut self,
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
    ) {
        let result = self
            .connection_settings_store()
            .ok_or(HintShortcutError::Busy)
            .and_then(|store| save_hint_shortcut(store, expected, selected));
        self.hint_shortcut_result =
            Some(result.map(|shortcuts| self.hotkeys.replace_bindings(&shortcuts)));
    }

    fn set_panel_opacity(&mut self, expected: f64, selected: f64) {
        let result = self
            .connection_settings_store()
            .ok_or(PanelOpacityError::Busy)
            .and_then(|store| save_panel_opacity(store, expected, selected));
        if let Some(panel) = self.panel.as_mut() {
            panel.panel_opacity_result = Some(result);
        }
    }

    fn set_text_size(&mut self, expected: u8, selected: u8) {
        let result = self
            .connection_settings_store()
            .filter(|_| self.desired_visible)
            .ok_or(TextSizeError::Busy)
            .and_then(|store| save_text_size(store, expected, selected));
        if let Some(panel) = self.panel.as_mut() {
            panel.text_size_result = Some(result);
        }
    }

    fn set_answer_language(
        &mut self,
        request_id: u64,
        session_id: Option<&str>,
        expected: &str,
        selected: MeetingLanguage,
    ) {
        let store = match session_id {
            Some(session_id) => self.active_meeting_settings_store(session_id),
            None => self.connection_settings_store(),
        };
        let result = store
            .ok_or(LanguageSaveError::Busy)
            .and_then(|store| save_answer_language(store, expected, selected));
        if let Some(panel) = self.panel.as_mut() {
            panel.answer_language_result = Some((request_id, result));
        }
    }

    fn active_meeting_settings_store(&self, session_id: &str) -> Option<&DesktopSettingsStore> {
        self.editable_desktop_settings().filter(|_| {
            self.session_snapshot.active_session_id() == Some(session_id)
                && self.session.as_ref().is_some_and(|session| {
                    !session.end_requested && session.export_panel_revision.is_none()
                })
        })
    }

    fn set_meeting_context(&mut self, edit: MeetingContextSave) {
        let result = self
            .connection_settings_store()
            .ok_or(MeetingContextSaveFailure::Unavailable)
            .and_then(|store| meeting_context::save(store, edit));
        if matches!(
            &result,
            Err(MeetingContextSaveFailure::SelectionChanged
                | MeetingContextSaveFailure::PublicationUnknown)
        ) {
            self.connection_settings_unconfirmed = true;
        }
        if let Some(panel) = &mut self.panel {
            panel.meeting_context_result = Some(result);
        }
    }

    fn start_pending(&self) -> bool {
        self.start_session && self.session.is_none()
    }

    fn end(&mut self) {
        let cancelled_start = self.start_pending();
        if let Some(owner) = &mut self.plan_owner {
            owner.end();
        }
        self.start_session = false;
        self.startup_speech = None;
        self.startup_plan = None;
        self.plan_startup_until = None;
        self.startup_context = None;
        self.show_answer = false;
        self.confirm_end = false;
        if let Some(session) = &mut self.session {
            session.request_end();
            session.startup_context = MeetingStartContext::default();
        } else if cancelled_start {
            // Return the original preparation panel to its idle controls.
            self.session_snapshot = idle_snapshot("Idle");
            self.session_changed = true;
        }
    }

    fn quick_action(&mut self, action: MeetingQuickAction) {
        if self.session_snapshot.transcription_only {
            return;
        }
        if self
            .session
            .as_ref()
            .is_none_or(|session| session.end_requested)
            || !self.show(false)
        {
            return;
        }
        self.panel_snapshot.route = Route::Answer;
        self.panel_snapshot.compact = false;
        self.show_answer = true;
        self.session_command(SessionCommand::QuickAction { action });
    }

    fn session_command(&mut self, command: SessionCommand) {
        if let Some(session) = self
            .session
            .as_ref()
            .filter(|session| !session.end_requested)
        {
            let asks_for_answer = matches!(
                &command,
                SessionCommand::Ask { .. }
                    | SessionCommand::QuickAction { .. }
                    | SessionCommand::RetryAnswer { .. }
                    | SessionCommand::EditAnswer {
                        edit: freely_mac_host::protocol::AnswerEdit::Detailed,
                        ..
                    }
            );
            if asks_for_answer && self.session_snapshot.transcription_only {
                return;
            }
            if asks_for_answer
                && (session.screen_revoke_pending
                    || session.screen_owner.is_some_and(|owner| {
                        self.shell.display_share() != DisplayShare::Inactive
                            || self.panel.as_ref().is_none_or(|panel| {
                                panel.revision != owner || !panel.visible || panel.closing.is_some()
                            })
                    }))
            {
                self.error =
                    Some("Freely is revoking screen context. Try the question again.".into());
                return;
            }
            match session.process.send(command) {
                Ok(true) => {}
                Ok(false) => self.error = Some("Freely session is busy".into()),
                Err(error) => self.error = Some(format!("Freely session IPC: {error}")),
            }
        }
    }

    fn panel_event(&mut self, pid: u32, event: PanelEvent) {
        let Some(panel) = self
            .panel
            .as_mut()
            .filter(|panel| panel.process.pid() == pid)
        else {
            return;
        };
        if let Some(closing) = &mut panel.closing {
            match event {
                PanelEvent::Hidden {
                    revision,
                    snapshot,
                    completed_compact_drag,
                    completed_expanded_drag,
                } if revision == closing.revision && !closing.acknowledged && !closing.forced => {
                    closing.acknowledged = true;
                    panel.visible = false;
                    let completed_drag = if snapshot.compact {
                        completed_compact_drag.filter(|g| !g.expanded)
                    } else {
                        completed_expanded_drag.filter(|g| g.expanded)
                    };
                    if self.desktop_settings.is_none()
                        || self
                            .session
                            .as_ref()
                            .is_some_and(|session| !session.end_requested)
                    {
                        self.panel_snapshot = snapshot;
                    } else if self.session.is_none() {
                        self.panel_snapshot = preparation_snapshot(&snapshot, false);
                    }
                    if self.shell.display_share() == DisplayShare::Inactive {
                        if let Some(geometry) = completed_drag {
                            self.panel_writes.moved(geometry);
                        }
                    }
                }
                PanelEvent::SetCustomAnswerSettings(_)
                    if !closing.acknowledged && !closing.forced =>
                {
                    custom_answer::reject_while_closing(&mut panel.custom_answer_result);
                }
                _ => {}
            }
            return;
        }
        match event {
            PanelEvent::Shown { revision } if revision == panel.revision => panel.visible = true,
            PanelEvent::TestDisplayShareRecovery { revision, enabled }
                if DESKTOP_RELEASE
                    && self.desired_visible
                    && panel.visible
                    && panel.revision == revision
                    && self.revision == revision
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive =>
            {
                panel.recovery_check = enabled.then(DisplayShareRecoveryCheck::default);
            }
            PanelEvent::EnableDisplayShareRecovery { revision }
                if DESKTOP_RELEASE
                    && self.desired_visible
                    && panel.visible
                    && panel.revision == revision
                    && self.revision == revision
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive
                    && panel.recovery_check.is_some() =>
            {
                self.set_hotkeys(true);
            }
            PanelEvent::PrepareDisplayShare { revision }
                if DESKTOP_RELEASE
                    && self.desired_visible
                    && panel.visible
                    && panel.revision == revision
                    && self.revision == revision
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive =>
            {
                let authorized = self.hotkeys.recovery_authorized_now();
                let verified = panel
                    .recovery_check
                    .as_ref()
                    .is_some_and(|check| check.unlock_tested && check.show_tested)
                    && authorized;
                if !authorized && panel.recovery_check.is_some() {
                    panel.recovery_check = Some(DisplayShareRecoveryCheck::default());
                }
                if !verified || !self.begin_display_share() {
                    if let Some(panel) = &mut self.panel {
                        panel.display_share_failed = true;
                    }
                }
            }
            PanelEvent::SetPositionLock { revision, locked }
                if DESKTOP_RELEASE
                    && self.desired_visible
                    && panel.visible
                    && panel.revision == revision
                    && self.revision == revision
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive =>
            {
                self.panel_writes.lock = Some((revision, locked));
            }
            PanelEvent::MovedExpandedPanel(geometry)
                if geometry.expanded
                    && panel.visible
                    && self.desired_visible
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive =>
            {
                self.panel_writes.moved(geometry);
            }
            PanelEvent::MovedCompactPanel(geometry)
                if !geometry.expanded
                    && panel.visible
                    && self.desired_visible
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.end_requested) =>
            {
                self.panel_writes.moved(geometry);
            }
            PanelEvent::SaveDiagnostics(export)
                if export.request_id > panel.last_diagnostics_request =>
            {
                let request_id = export.request_id;
                panel.last_diagnostics_request = request_id;
                let unavailable = DiagnosticsResponse::Result(DiagnosticsReply {
                    request_id,
                    result: Err(TranscriptExportError::Unavailable),
                });
                let allowed = DESKTOP_RELEASE
                    && self.desired_visible
                    && panel.visible
                    && !self.quitting
                    && self.shell.display_share() == DisplayShare::Inactive;
                panel.diagnostics_response = if allowed {
                    match &export.owner {
                        DiagnosticsOwner::Preparation
                            if self.session.is_none() && !self.start_session =>
                        {
                            Some(DiagnosticsResponse::Preparation {
                                request_id,
                                host_error: self.error.is_some(),
                            })
                        }
                        DiagnosticsOwner::Session { session_id }
                            if self.session_snapshot.diagnostics_session_id.as_deref()
                                == Some(session_id.as_str()) =>
                        {
                            let sent = self.session.as_ref().is_some_and(|session| {
                                !session.end_requested
                                    && session.export_panel_revision.is_none()
                                    && session
                                        .process
                                        .send(SessionCommand::SaveDiagnostics {
                                            panel_revision: panel.revision,
                                            export,
                                        })
                                        .unwrap_or(false)
                            });
                            (!sent).then_some(unavailable)
                        }
                        _ => Some(unavailable),
                    }
                } else {
                    Some(unavailable)
                };
            }
            PanelEvent::SaveTranscriptAndEnd(export) => {
                let allowed = DESKTOP_RELEASE
                    && panel.visible
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self.session_snapshot.export_session_id(&export.document)
                        == Some(export.session_id.as_str());
                let accepted = allowed
                    && self.session.as_mut().is_some_and(|session| {
                        if session.end_requested || session.export_panel_revision.is_some() {
                            return false;
                        }
                        let accepted = session
                            .process
                            .send(SessionCommand::SaveTranscriptAndEnd(export))
                            .unwrap_or(false);
                        if accepted {
                            session.export_panel_revision = Some(panel.revision);
                        }
                        accepted
                    });
                if !accepted {
                    panel.export_failure = Some(TranscriptExportError::Unavailable);
                }
            }
            PanelEvent::Action(ShellAction::RetryAudioSource(retry)) => {
                if DESKTOP_RELEASE
                    && !self.quitting
                    && self.desired_visible
                    && panel.visible
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self.session_snapshot.audio_source_retries.contains(&retry)
                {
                    self.session_command(SessionCommand::RetryAudioSource(retry));
                }
            }
            PanelEvent::Action(action) => self.action(action),
            PanelEvent::StartPrepared(start) if panel.visible && panel.closing.is_none() => {
                self.start_prepared(start, None)
            }
            PanelEvent::StartWithCloudSpeech { start, connection }
                if panel.visible && panel.closing.is_none() =>
            {
                self.start_prepared(start, Some(connection))
            }
            PanelEvent::SetCloudSpeechSettings(connection) if panel.visible => {
                self.set_cloud_speech(connection)
            }
            PanelEvent::SetLocalSpeechModel(model) if panel.visible => {
                self.set_local_speech_model(model)
            }
            PanelEvent::SetHintShortcut { expected, selected } if panel.visible => {
                self.set_hint_shortcut(expected, selected)
            }
            PanelEvent::SetPanelOpacity { expected, selected } if panel.visible => {
                self.set_panel_opacity(expected, selected)
            }
            PanelEvent::SetTextSize { expected, selected } if panel.visible => {
                self.set_text_size(expected, selected)
            }
            PanelEvent::SetAnswerLanguage {
                revision,
                request_id,
                session_id,
                expected,
                selected,
            } if panel.visible
                && self.desired_visible
                && panel.revision == revision
                && self.revision == revision =>
            {
                self.set_answer_language(request_id, session_id.as_deref(), &expected, selected)
            }
            PanelEvent::SetWhisperLanguage {
                revision,
                request_id,
                session_id,
                expected_model,
                expected_language,
                selected,
            } if panel.visible
                && self.desired_visible
                && panel.revision == revision
                && self.revision == revision =>
            {
                let result = self
                    .active_meeting_settings_store(&session_id)
                    .ok_or(LanguageSaveError::Busy)
                    .and_then(|store| {
                        save_whisper_language(store, &expected_model, &expected_language, selected)
                    });
                if let Some(panel) = self.panel.as_mut() {
                    panel.whisper_language_result = Some((request_id, result));
                }
            }
            PanelEvent::EditAnswer {
                revision,
                generation,
                edit,
            } if panel.visible
                && panel.closing.is_none()
                && self.desired_visible
                && !self.quitting
                && panel.revision == revision
                && self.revision == revision
                && self.shell.display_share() == DisplayShare::Inactive
                && self.session_snapshot.answer_controls.displayed == Some(generation) =>
            {
                self.session_command(SessionCommand::EditAnswer { generation, edit });
            }
            PanelEvent::MeetingAudio {
                revision,
                session_id,
                action,
                power_revision,
            } if panel.visible
                && panel.closing.is_none()
                && self.desired_visible
                && panel.revision == revision
                && self.revision == revision
                && self.shell.display_share() == DisplayShare::Inactive
                && action.session_id(&self.session_snapshot) == Some(session_id.as_str()) =>
            {
                match action {
                    MeetingAudioAction::Pause | MeetingAudioAction::Resume => {
                        self.session_command(SessionCommand::TogglePauseIf {
                            was_paused: action == MeetingAudioAction::Resume,
                            power_revision,
                        });
                    }
                    MeetingAudioAction::PauseSource(source)
                    | MeetingAudioAction::ResumeSource(source) => {
                        self.session_command(SessionCommand::ToggleSourceIf {
                            source,
                            was_paused: action == MeetingAudioAction::ResumeSource(source),
                            power_revision,
                        });
                    }
                    MeetingAudioAction::RevokeCloudSpeech => {
                        if let Some(session) = self
                            .session
                            .as_mut()
                            .filter(|session| !session.end_requested)
                        {
                            session.revoke_cloud_speech = true;
                        }
                    }
                }
            }
            PanelEvent::SetLocalAnswerSettings(connection) => self.set_local_answer(connection),
            PanelEvent::SetApiAnswerSettings(connection) => {
                self.set_api_answer(ApiAnswerSelection::Replace(connection))
            }
            PanelEvent::ReuseApiAnswerSettings(connection) => {
                self.set_api_answer(ApiAnswerSelection::Reuse(connection))
            }
            PanelEvent::ConfirmApiImageInput(connection) => {
                self.set_api_answer(ApiAnswerSelection::ConfirmImage(connection))
            }
            PanelEvent::SetCustomAnswerSettings(request) if panel.visible => {
                self.set_custom_answer(request)
            }
            PanelEvent::SaveMeetingContext(edit) if panel.visible => self.set_meeting_context(edit),
            PanelEvent::ChatGptSettings {
                request_id,
                command,
            } if panel.visible => {
                self.chatgpt_settings_request(request_id, command);
            }
            PanelEvent::CloseChatGptSettings => self.close_chatgpt_settings(),
            PanelEvent::GrokBuildSettings {
                request_id,
                command,
            } if panel.visible => self.grok_build_settings_request(request_id, command),
            PanelEvent::CloseGrokBuildSettings => self.close_grok_build_settings(),
            PanelEvent::ScreenContext(request) if panel.visible => {
                let request_id = request.request_id;
                let route = request.route.clone();
                let clears_previous = matches!(
                    &request.action,
                    ScreenContextAction::Revoke | ScreenContextAction::Preview { .. }
                );
                panel.screen_request = Some(request_id);
                panel.screen_reply = None;
                let allowed = DESKTOP_RELEASE
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self.session_snapshot.screen_context.as_ref() == Some(&route);
                let forwarded = allowed
                    && self.session.as_mut().is_some_and(|session| {
                        if session.end_requested
                            || session.screen_revoke_pending
                            || session
                                .screen_owner
                                .is_some_and(|owner| owner != panel.revision)
                        {
                            return false;
                        }
                        let sent = session
                            .process
                            .send(SessionCommand::ScreenContext {
                                panel_revision: panel.revision,
                                request,
                            })
                            .unwrap_or(false);
                        if sent {
                            session.screen_owner = Some(panel.revision);
                        } else if clears_previous && session.screen_owner == Some(panel.revision) {
                            session.screen_revoke_pending = true;
                        }
                        sent
                    });
                if !forwarded {
                    panel.screen_reply = Some(ScreenContextReply {
                        request_id,
                        route,
                        result: Err(ScreenContextFailure::Unavailable),
                    });
                }
            }
            PanelEvent::Presentation(request) if panel.visible => {
                let request_id = request.request_id;
                let session_id = request.session_id.clone();
                let revokes = matches!(
                    &request.action,
                    PresentationAction::Stop | PresentationAction::ClearAnswer
                );
                panel.presentation_request = Some(request_id);
                panel.presentation_reply = None;
                let allowed = DESKTOP_RELEASE
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session_snapshot
                        .presentation
                        .as_ref()
                        .is_some_and(|status| status.session_id == session_id);
                let forwarded = allowed
                    && self.session.as_mut().is_some_and(|session| {
                        if session.end_requested || session.presentation_revoke.is_some() {
                            return false;
                        }
                        match session.process.send(SessionCommand::Presentation {
                            panel_revision: panel.revision,
                            request: request.clone(),
                        }) {
                            Ok(true) => true,
                            Ok(false) if revokes => {
                                session.presentation_revoke = Some((panel.revision, request));
                                true
                            }
                            _ => false,
                        }
                    });
                if !forwarded {
                    panel.presentation_reply = Some(PresentationReply {
                        request_id,
                        session_id,
                        result: Err(PresentationFailure::Unavailable),
                    });
                }
            }
            PanelEvent::PassiveResult(report) => self.passive = Some(report),
            _ => {}
        }
    }

    fn session_event(&mut self, pid: u32, event: SessionEvent) {
        let Some(session) = self
            .session
            .as_mut()
            .filter(|session| session.process.pid() == pid)
        else {
            return;
        };
        match event {
            SessionEvent::Snapshot(mut snapshot) => {
                session.startup_settings_revision = None;
                if let Some(error) = session.plan_failure {
                    snapshot.status = "Failed".into();
                    snapshot.error = Some(error.into());
                } else if session.end_requested && session.uses_plan && snapshot.status == "Stopped"
                {
                    snapshot.status = "Stopping".into();
                }
                if snapshot.capture_ready && !session.end_requested {
                    if let Some(request_id) = session.start_request.take() {
                        self.panel_snapshot.transcription_only = false;
                        self.meeting_ready = Some(request_id);
                    }
                }
                session.annotate_end_timeout(&mut snapshot);
                self.session_snapshot = snapshot;
                self.session_changed = true;
            }
            SessionEvent::HiddenIdleCaptureEnded => {
                session.hidden_idle_end_ack = session.end_requested
                    && self.session_snapshot.capture_ready
                    && self.session_snapshot.status == "Stopped"
                    && self.session_snapshot.error.is_none();
            }
            SessionEvent::GrokRetirementPending => session.grok_retirement_pending = true,
            SessionEvent::GrokRetirementConfirmed => session.grok_retirement_pending = false,
            SessionEvent::Action(action) => self.action(action),
            SessionEvent::TranscriptExportResult(Ok(())) => {
                if let Some(owner) = &mut self.plan_owner {
                    owner.end();
                }
                self.start_session = false;
                self.confirm_end = false;
                session.request_end();
                session.end_sent = true;
                session.export_panel_revision = None;
            }
            SessionEvent::TranscriptExportResult(Err(error)) => {
                let owner = session.export_panel_revision.take();
                if let Some(panel) = self
                    .panel
                    .as_mut()
                    .filter(|panel| Some(panel.revision) == owner)
                {
                    panel.export_failure = Some(error);
                }
            }
            SessionEvent::DiagnosticsSaved {
                panel_revision,
                reply,
            } => {
                if let Some(panel) = self.panel.as_mut().filter(|panel| {
                    panel.revision == panel_revision
                        && panel.visible
                        && panel.closing.is_none()
                        && panel.last_diagnostics_request == reply.request_id
                }) {
                    panel.diagnostics_response = Some(DiagnosticsResponse::Result(reply));
                }
            }
            SessionEvent::DisplayShareApplied { revision, active } => {
                if revision == self.ui_revision
                    && active == (self.shell.display_share() != DisplayShare::Inactive)
                {
                    session.ui_applied = Some(revision);
                }
            }
            SessionEvent::ScreenContext {
                panel_revision,
                reply,
            } => {
                if !session.end_requested
                    && session.screen_owner == Some(panel_revision)
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self.session_snapshot.screen_context.as_ref() == Some(&reply.route)
                {
                    if let Some(panel) = self.panel.as_mut().filter(|panel| {
                        panel.revision == panel_revision
                            && panel.visible
                            && panel.closing.is_none()
                            && (reply.request_id == 0
                                || panel.screen_request == Some(reply.request_id))
                    }) {
                        if reply.request_id == 0 {
                            panel.screen_invalidation = Some(reply);
                        } else {
                            panel.screen_reply = Some(reply);
                        }
                    }
                }
            }
            SessionEvent::Presentation {
                panel_revision,
                reply,
            } => {
                let current = !session.end_requested
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session_snapshot
                        .presentation
                        .as_ref()
                        .is_some_and(|status| status.session_id == reply.session_id);
                if current {
                    if let Some(panel) = self.panel.as_mut().filter(|panel| {
                        panel.revision == panel_revision
                            && panel.visible
                            && panel.closing.is_none()
                            && panel.presentation_request == Some(reply.request_id)
                    }) {
                        panel.presentation_reply = Some(reply);
                    }
                }
            }
        }
    }

    fn reconcile(&mut self) -> io::Result<()> {
        self.hotkeys.refresh();
        self.reap()?;
        let starting = self.startup_context.is_some()
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.startup_settings_revision.is_some());
        if let Some((revision, result)) = self
            .panel_writes
            .flush(self.desktop_settings.as_ref(), starting)
        {
            if let Some(panel) = self
                .panel
                .as_mut()
                .filter(|panel| panel.revision == revision)
            {
                panel.position_lock_result = Some(result);
            }
        }
        if self
            .plan_startup_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.fail_plan("ChatGPT Plan did not become ready in time.");
        }
        let recovery_mode = if DESKTOP_RELEASE && !self.quitting {
            match self.shell.display_share() {
                DisplayShare::Active => RecoveryMode::Locked,
                DisplayShare::AwaitingShow => RecoveryMode::AwaitingShow,
                DisplayShare::Inactive => self
                    .panel
                    .as_ref()
                    .filter(|panel| {
                        self.desired_visible
                            && panel.visible
                            && panel.closing.is_none()
                            && panel.revision == self.revision
                            && panel.recovery_check.is_some()
                    })
                    .map_or(RecoveryMode::Inactive, |panel| {
                        RecoveryMode::Checking(panel.revision)
                    }),
            }
        } else {
            RecoveryMode::Inactive
        };
        self.hotkeys.set_recovery_mode(recovery_mode);
        let shortcuts_available = self.hotkeys.recovery_available();
        self.reconcile_chatgpt_settings();
        self.reconcile_grok_build_settings();
        if self.start_session
            && !self.preview_grok_retirement_unconfirmed
            && self.session.is_none()
            && self.chatgpt_setup.is_none()
            && self.grok_build_settings_exited()
            && Role::ChatGptSettings
                .is_running(&self.runtime)
                .is_ok_and(|running| !running)
        {
            self.start_session = !self.launch_session();
        }
        if DESKTOP_RELEASE {
            self.hotkeys.set_visible_meeting(self.visible_meeting());
            self.hotkeys.set_hint_available(
                !self.quitting
                    && !self.session_snapshot.transcription_only
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.end_requested)
                    && matches!(
                        self.session_snapshot.status.as_str(),
                        "Running" | "Paused" | "Recovering"
                    ),
            );
        }
        if let Some(session) = &mut self.session {
            let plan_ready = !session.uses_plan
                || session.ui_sent.is_some()
                || self
                    .plan_owner
                    .as_ref()
                    .is_some_and(PlanOwnerProcess::begun);
            if plan_ready && !session.end_requested && session.ui_sent != Some(self.ui_revision) {
                let active = self.shell.display_share() != DisplayShare::Inactive;
                let command = if session.ui_sent.is_none() {
                    SessionCommand::Initialize {
                        revision: self.ui_revision,
                        display_share_active: active,
                        settings_revision: session.startup_settings_revision,
                        transcription_only: self.session_snapshot.transcription_only,
                        cloud_speech: session.startup_speech.clone(),
                        context: session.startup_context.clone(),
                        plan: session.startup_plan.clone(),
                    }
                } else {
                    SessionCommand::SetDisplayShare {
                        revision: self.ui_revision,
                        active,
                    }
                };
                if session.process.send(command).unwrap_or(false) {
                    session.ui_sent = Some(self.ui_revision);
                    session.startup_speech = None;
                    session.startup_plan = None;
                    self.plan_startup_until = None;
                    session.startup_context = MeetingStartContext::default();
                }
            }
            if session.end_requested && !session.end_sent {
                session.end_sent = session.process.send(SessionCommand::End).unwrap_or(true);
            }
            if session.revoke_cloud_speech
                && (session.end_requested
                    || session
                        .process
                        .send(SessionCommand::RevokeCloudSpeech)
                        .unwrap_or(true))
            {
                session.revoke_cloud_speech = false;
            }
            if let Some(panel_revision) = session.screen_owner {
                let still_visible = !session.end_requested
                    && self.shell.display_share() == DisplayShare::Inactive
                    && self.panel.as_ref().is_some_and(|panel| {
                        panel.revision == panel_revision && panel.visible && panel.closing.is_none()
                    });
                if (!still_visible || session.screen_revoke_pending)
                    && session
                        .process
                        .send(SessionCommand::RevokeScreenContext {
                            panel_revision,
                            retire_panel: !still_visible,
                        })
                        .unwrap_or(true)
                {
                    session.screen_owner = None;
                    session.screen_revoke_pending = false;
                }
            }
            if let Some((panel_revision, request)) = &session.presentation_revoke {
                let inactive =
                    session.end_requested || self.shell.display_share() != DisplayShare::Inactive;
                if inactive
                    || session
                        .process
                        .send(SessionCommand::Presentation {
                            panel_revision: *panel_revision,
                            request: request.clone(),
                        })
                        .unwrap_or(true)
                {
                    session.presentation_revoke = None;
                }
            }
        }

        if self.desired_visible && self.panel.is_none() && self.grok_build_settings_exited() {
            if let Err(error) = self.launch_panel() {
                self.error = Some(format!("Freely panel launch: {error}"));
                self.hide();
            }
        }
        let now = Instant::now();
        if self.panel.as_ref().is_some_and(|panel| {
            panel.closing.is_none() && !panel.visible && now >= panel.startup_until
        }) {
            self.error = Some("Freely panel did not become visible".into());
            self.hide();
        }
        let hint_shortcut = DESKTOP_RELEASE.then(|| self.hotkeys.hint_shortcut_status());
        if let Some(panel) = &mut self.panel {
            if let Some(closing) = &mut panel.closing {
                panel.screen_reply = None;
                panel.screen_request = None;
                panel.screen_invalidation = None;
                panel.presentation_reply = None;
                panel.presentation_request = None;
                if now >= closing.until && !closing.forced {
                    // Only this child's owned handle can be terminated. Reaping still gates Show.
                    closing.forced = true;
                    if let Err(error) = panel.process.kill() {
                        eprintln!("Freely panel termination: {error}");
                    }
                } else if !closing.sent {
                    closing.sent = panel
                        .process
                        .send(PanelCommand::Hide {
                            revision: closing.revision,
                        })
                        .unwrap_or(true);
                }
            }
            // Put Hide ahead of the final settings result if both are queued. A
            // closing panel can still settle the staged key after hiding its windows.
            if panel
                .closing
                .as_ref()
                .is_none_or(|closing| closing.sent && !closing.forced)
            {
                if let Some(result) = &panel.custom_answer_result {
                    if panel
                        .process
                        .send(PanelCommand::CustomAnswerSettingsResult(result.clone()))
                        .unwrap_or(true)
                    {
                        panel.custom_answer_result = None;
                    }
                }
            }
            if panel.closing.is_none() {
                if DESKTOP_RELEASE
                    && panel.visible
                    && self.shell.display_share() == DisplayShare::Inactive
                {
                    if !shortcuts_available && panel.recovery_check.is_some() {
                        panel.recovery_check = Some(DisplayShareRecoveryCheck::default());
                    }
                    let check = panel.recovery_check.as_ref();
                    let status = DisplayShareRecovery {
                        shortcuts_available,
                        checking: check.is_some(),
                        unlock_tested: check.is_some_and(|check| check.unlock_tested),
                        show_tested: check.is_some_and(|check| check.show_tested),
                    };
                    if panel.recovery_status_sent != Some(status)
                        && panel
                            .process
                            .send(PanelCommand::DisplayShareRecovery {
                                revision: panel.revision,
                                status,
                            })
                            .unwrap_or(true)
                    {
                        panel.recovery_status_sent = Some(status);
                    }
                }
                if panel.display_share_failed
                    && panel.visible
                    && self.shell.display_share() == DisplayShare::Inactive
                    && panel
                        .process
                        .send(PanelCommand::DisplaySharePreparationFailed {
                            revision: panel.revision,
                        })
                        .unwrap_or(true)
                {
                    panel.display_share_failed = false;
                }
                if self.reveal_primary_revision == Some(panel.revision)
                    && panel.visible
                    && self.desired_visible
                    && self.revision == panel.revision
                    && self.shell.display_share() == DisplayShare::Inactive
                    && panel
                        .process
                        .send(PanelCommand::RevealPrimary {
                            revision: panel.revision,
                        })
                        .unwrap_or(true)
                {
                    self.reveal_primary_revision = None;
                }
                if self.focus_question
                    && panel.visible
                    && panel
                        .process
                        .send(PanelCommand::FocusQuestion)
                        .unwrap_or(true)
                {
                    self.focus_question = false;
                }
                if self.probe_passive
                    && panel
                        .process
                        .send(PanelCommand::ProbePassive)
                        .unwrap_or(true)
                {
                    self.probe_passive = false;
                }
                if let Some(request_id) = self.meeting_ready {
                    if panel
                        .process
                        .send(PanelCommand::MeetingStarted(request_id))
                        .unwrap_or(true)
                    {
                        self.meeting_ready = None;
                    }
                }
                if self.session_changed
                    && self.meeting_ready.is_none()
                    && panel
                        .process
                        .send(PanelCommand::Session {
                            running: self.session.is_some(),
                            snapshot: self.session_snapshot.clone(),
                        })
                        .unwrap_or(true)
                {
                    self.session_changed = false;
                }
                if self.confirm_end
                    && panel.visible
                    && !self.session_changed
                    && panel.process.send(PanelCommand::ConfirmEnd).unwrap_or(true)
                {
                    self.confirm_end = false;
                }
                if self.show_answer
                    && panel.visible
                    && !self.session_changed
                    && panel.process.send(PanelCommand::ShowAnswer).unwrap_or(true)
                {
                    self.show_answer = false;
                }
                if let Some(result) = &self.local_answer_result {
                    if panel
                        .process
                        .send(PanelCommand::LocalAnswerSettingsResult(result.clone()))
                        .unwrap_or(true)
                    {
                        self.local_answer_result = None;
                    }
                }
                if let Some(result) = &self.api_answer_result {
                    if panel
                        .process
                        .send(PanelCommand::ApiAnswerSettingsResult(result.clone()))
                        .unwrap_or(true)
                    {
                        self.api_answer_result = None;
                    }
                }
                if let Some(result) = &self.cloud_speech_result {
                    if panel
                        .process
                        .send(PanelCommand::CloudSpeechSettingsResult(result.clone()))
                        .unwrap_or(true)
                    {
                        self.cloud_speech_result = None;
                    }
                }
                if let Some(result) = &self.local_speech_result {
                    if panel
                        .process
                        .send(PanelCommand::LocalSpeechModelResult(result.clone()))
                        .unwrap_or(true)
                    {
                        self.local_speech_result = None;
                    }
                }
                if let Some(status) =
                    hint_shortcut.filter(|status| panel.hint_shortcut_sent != Some(*status))
                {
                    if panel
                        .process
                        .send(PanelCommand::HintShortcutStatus(status))
                        .unwrap_or(true)
                    {
                        panel.hint_shortcut_sent = Some(status);
                    }
                }
                if let Some(result) = self.hint_shortcut_result {
                    if panel
                        .process
                        .send(PanelCommand::HintShortcutResult(result))
                        .unwrap_or(true)
                    {
                        self.hint_shortcut_result = None;
                    }
                }
                if let Some(result) = panel.panel_opacity_result {
                    if panel
                        .process
                        .send(PanelCommand::PanelOpacityResult(result))
                        .unwrap_or(true)
                    {
                        panel.panel_opacity_result = None;
                    }
                }
                if let Some(result) = panel.position_lock_result {
                    if panel
                        .process
                        .send(PanelCommand::PositionLockResult(result))
                        .unwrap_or(true)
                    {
                        panel.position_lock_result = None;
                    }
                }
                if let Some(result) = panel.text_size_result {
                    if panel
                        .process
                        .send(PanelCommand::TextSizeResult(result))
                        .unwrap_or(true)
                    {
                        panel.text_size_result = None;
                    }
                }
                if let Some((request_id, result)) = panel.answer_language_result {
                    if panel
                        .process
                        .send(PanelCommand::AnswerLanguageResult { request_id, result })
                        .unwrap_or(true)
                    {
                        panel.answer_language_result = None;
                    }
                }
                if let Some((request_id, result)) = panel.whisper_language_result {
                    if panel
                        .process
                        .send(PanelCommand::WhisperLanguageResult { request_id, result })
                        .unwrap_or(true)
                    {
                        panel.whisper_language_result = None;
                    }
                }
                if let Some(result) = &panel.meeting_context_result {
                    if panel
                        .process
                        .send(PanelCommand::MeetingContextResult(result.clone()))
                        .unwrap_or(true)
                    {
                        panel.meeting_context_result = None;
                    }
                }
                if let Some(error) = panel.export_failure {
                    if panel
                        .process
                        .send(PanelCommand::TranscriptExportFailed(error))
                        .unwrap_or(true)
                    {
                        panel.export_failure = None;
                    }
                }
                if let Some(response) = panel.diagnostics_response {
                    let command = match response {
                        DiagnosticsResponse::Preparation {
                            request_id,
                            host_error,
                        } if self.session.is_none() && !self.start_session => {
                            PanelCommand::PreparationDiagnostics {
                                request_id,
                                host_error,
                            }
                        }
                        DiagnosticsResponse::Preparation { request_id, .. } => {
                            PanelCommand::DiagnosticsResult(DiagnosticsReply {
                                request_id,
                                result: Err(TranscriptExportError::Unavailable),
                            })
                        }
                        DiagnosticsResponse::Result(reply) => {
                            PanelCommand::DiagnosticsResult(reply)
                        }
                    };
                    if panel.process.send(command).unwrap_or(true) {
                        panel.diagnostics_response = None;
                    }
                }
                let current_route = (self.shell.display_share() == DisplayShare::Inactive
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|session| !session.end_requested))
                .then_some(self.session_snapshot.screen_context.as_ref())
                .flatten();
                if let Some(reply) = &panel.screen_invalidation {
                    if current_route != Some(&reply.route)
                        || panel
                            .process
                            .send(PanelCommand::ScreenContext(reply.clone()))
                            .unwrap_or(true)
                    {
                        panel.screen_invalidation = None;
                    }
                }
                if let Some(reply) = &panel.screen_reply {
                    if current_route != Some(&reply.route)
                        || panel
                            .process
                            .send(PanelCommand::ScreenContext(reply.clone()))
                            .unwrap_or(true)
                    {
                        panel.screen_reply = None;
                        panel.screen_request = None;
                    }
                }
                if let Some(reply) = &panel.presentation_reply {
                    let current = self.shell.display_share() == DisplayShare::Inactive
                        && self
                            .session
                            .as_ref()
                            .is_some_and(|session| !session.end_requested)
                        && self
                            .session_snapshot
                            .presentation
                            .as_ref()
                            .is_some_and(|status| status.session_id == reply.session_id);
                    if !current
                        || panel
                            .process
                            .send(PanelCommand::Presentation(reply.clone()))
                            .unwrap_or(true)
                    {
                        panel.presentation_reply = None;
                        panel.presentation_request = None;
                    }
                }
            }
        }
        self.reply_to_display_share();
        Ok(())
    }

    fn launch_panel(&mut self) -> io::Result<()> {
        let settings = self
            .desktop_settings
            .as_ref()
            .map(|store| match store.read_existing() {
                Ok(settings) => {
                    self.hotkeys.replace_bindings(&desktop_shortcuts(
                        settings.preferences.shortcuts.clone(),
                    ));
                    if self.connection_settings_unconfirmed {
                        self.connection_settings_unconfirmed = false;
                        self.session_snapshot.error = None;
                    }
                    settings
                }
                Err(error) => {
                    self.session_snapshot.error = Some(error.to_string());
                    DesktopSettings::default()
                }
            });
        let local_answer = settings
            .as_ref()
            .and_then(|settings| settings.local_answer.clone());
        let api_answer = settings
            .as_ref()
            .and_then(|settings| settings.api_answer.clone());
        let custom_answer = settings
            .as_ref()
            .and_then(|settings| settings.custom_answer.clone());
        let cloud_speech = settings
            .as_ref()
            .and_then(|settings| settings.cloud_speech.clone());
        let chatgpt_answer = settings
            .as_ref()
            .and_then(|settings| settings.chatgpt_answer.clone());
        let grok_build_answer = settings
            .as_ref()
            .and_then(|settings| settings.grok_build_answer.clone());
        let local_speech = settings
            .as_ref()
            .map(|settings| settings.local_speech.clone())
            .unwrap_or_default();
        let meeting_context = settings
            .as_ref()
            .map(|settings| MeetingContextSettings::from_preferences(&settings.preferences));
        let panel_opacity = settings
            .as_ref()
            .map(|settings| settings.preferences.overlay.opacity);
        let text_size_percent = settings
            .as_ref()
            .map_or(DEFAULT_TEXT_SIZE_PERCENT, |settings| {
                settings.appearance.text_size_percent
            });
        let position_locked = settings
            .as_ref()
            .is_some_and(|s| s.preferences.panel.position_locked);
        let placement = |expanded| {
            settings
                .as_ref()
                .and_then(|settings| last_panel_placement(&settings.preferences.panel, expanded))
                .cloned()
        };
        let compact_placement = placement(false);
        let expanded_placement = placement(true);
        let answer_language = settings
            .as_ref()
            .map(|settings| settings.preferences.ai.answer_language.clone());
        let preparation = settings.map(meeting_preparation);
        let hint_shortcut = DESKTOP_RELEASE.then(|| self.hotkeys.hint_shortcut_status());
        let Some(process) = Helper::spawn(
            &self
                .helpers
                .join("FreelyPanel.app/Contents/MacOS/FreelyPanel"),
            &self.runtime,
            Role::Panel,
            &self.events,
            Event::Panel,
        )?
        else {
            return Ok(());
        };
        let revision = self.revision;
        // Record ownership before sending the first message so even startup failures are reaped.
        let panel = self.panel.insert(Panel {
            process,
            revision,
            startup_until: Instant::now() + STARTUP_TIMEOUT,
            visible: false,
            hint_shortcut_sent: hint_shortcut,
            panel_opacity_result: None,
            position_lock_result: None,
            text_size_result: None,
            answer_language_result: None,
            whisper_language_result: None,
            display_share_failed: false,
            recovery_check: None,
            recovery_status_sent: None,
            closing: None,
            export_failure: None,
            last_diagnostics_request: 0,
            diagnostics_response: None,
            screen_request: None,
            screen_reply: None,
            screen_invalidation: None,
            presentation_request: None,
            presentation_reply: None,
            last_chatgpt_request: 0,
            chatgpt_replies: VecDeque::new(),
            last_grok_build_request: 0,
            grok_build_reply: None,
            meeting_context_result: None,
            custom_answer_result: None,
        });
        let mut snapshot = self.panel_snapshot.clone();
        if self.show_answer || self.focus_question || self.confirm_end {
            snapshot.compact = false;
        }
        if self.show_answer {
            snapshot.route = Route::Answer;
        }
        panel.process.send(PanelCommand::Show {
            revision,
            snapshot,
            session: self.session_snapshot.clone(),
            session_running: self.session.is_some(),
            focus_question: false,
            hint_shortcut,
            panel_opacity,
            text_size_percent,
            compact_placement,
            expanded_placement,
            position_locked,
            probe_passive: std::mem::take(&mut self.probe_passive),
            preparation,
            answer_language,
            local_answer,
            api_answer,
            custom_answer,
            cloud_speech,
            chatgpt_answer,
            grok_build_answer,
            local_speech,
            meeting_context,
        })?;
        self.session_changed = false;
        self.local_answer_result = None;
        self.api_answer_result = None;
        self.cloud_speech_result = None;
        self.local_speech_result = None;
        self.hint_shortcut_result = None;
        Ok(())
    }

    fn launch_session(&mut self) -> bool {
        let helper = self
            .helpers
            .join("FreelySession.app/Contents/MacOS/FreelySession");
        let uses_plan = self.startup_plan.is_some();
        let launched = if let Some(scope) = self.startup_plan.clone() {
            match Role::Session.is_running(&self.runtime) {
                Ok(true) => return false,
                Err(_) => {
                    self.fail_plan("Could not verify the previous Freely meeting exited.");
                    return true;
                }
                Ok(false) => {}
            }
            if self.plan_owner.is_none() {
                if self.plan_launching.is_none() {
                    return self.launch_plan_owner(helper, scope);
                }
                return false;
            }
            let Some(relay) = self
                .plan_owner
                .as_mut()
                .and_then(PlanOwnerProcess::take_prepared_relay)
            else {
                return false;
            };
            Helper::spawn_plan_session(&helper, &self.runtime, &self.events, Event::Session, relay)
        } else {
            Helper::spawn(
                &helper,
                &self.runtime,
                Role::Session,
                &self.events,
                Event::Session,
            )
        };
        match launched {
            Ok(Some(process)) => {
                self.session_exit = None;
                self.session_snapshot = idle_snapshot("Preparing");
                let pending = self.startup_context.take();
                self.session_snapshot.transcription_only = pending
                    .as_ref()
                    .is_some_and(|start| start.transcription_only);
                self.session = Some(Session {
                    process,
                    hidden_idle_end_ack: false,
                    grok_retirement_pending: false,
                    end_requested: false,
                    end_sent: false,
                    end_deadline: None,
                    end_deadline_error: None,
                    ui_sent: None,
                    ui_applied: None,
                    export_panel_revision: None,
                    screen_owner: None,
                    screen_revoke_pending: false,
                    presentation_revoke: None,
                    startup_speech: self.startup_speech.take(),
                    startup_plan: self.startup_plan.take(),
                    uses_plan,
                    plan_drained: false,
                    plan_failure: None,
                    startup_settings_revision: pending
                        .as_ref()
                        .map(|start| start.settings_revision),
                    start_request: pending.as_ref().map(|start| start.request_id),
                    startup_context: pending.map(|start| start.context).unwrap_or_default(),
                    revoke_cloud_speech: false,
                });
                if uses_plan
                    && self
                        .plan_owner
                        .as_mut()
                        .is_none_or(|owner| owner.begin().is_err())
                {
                    self.fail_plan("Could not start the authenticated ChatGPT Plan session.");
                }
            }
            Ok(None) if uses_plan => {
                self.fail_plan("Could not reserve the Freely meeting process.")
            }
            Ok(None) => return false,
            Err(error) => {
                if uses_plan {
                    self.fail_plan("Could not start the authenticated ChatGPT Plan session.");
                    return true;
                }
                self.startup_speech = None;
                self.startup_context = None;
                self.session_snapshot.status = "Failed".into();
                self.session_snapshot.error = Some(format!("Freely session launch: {error}"));
            }
        }
        self.session_changed = true;
        true
    }

    fn launch_plan_owner(&mut self, helper: PathBuf, scope: PlanScope) -> bool {
        let lease = scope.lease;
        let runtime = self.runtime.clone();
        let events = self.events.clone();
        let launched = thread::Builder::new()
            .name("freely-plan-owner-launch".into())
            .spawn(move || {
                let owner = PlanOwnerProcess::spawn(&helper, &runtime, scope, &events);
                let _ = events.send(Event::PlanOwnerLaunched(lease, owner));
            });
        if launched.is_err() {
            self.fail_plan("Could not launch the ChatGPT Plan owner.");
            return true;
        }
        self.plan_launching = Some(lease);
        false
    }

    fn plan_owner_launched(&mut self, lease: [u8; 16], launched: io::Result<PlanOwnerProcess>) {
        if self.plan_launching != Some(lease) {
            return;
        }
        self.plan_launching = None;
        let current = !self.quitting
            && self.start_pending()
            && self
                .startup_plan
                .as_ref()
                .is_some_and(|scope| scope.lease == lease);
        let admit = current
            && self
                .plan_startup_until
                .is_some_and(|until| Instant::now() < until);
        if current && !admit {
            self.fail_plan("ChatGPT Plan did not become ready in time.");
        }
        match launched {
            Ok(mut owner) => {
                let initialized = if admit {
                    owner.initialize()
                } else {
                    owner.end();
                    Ok(())
                };
                self.plan_owner = Some(owner);
                if initialized.is_err() {
                    self.fail_plan("Could not authenticate the installed ChatGPT Plan owner.");
                }
            }
            Err(_) if admit => {
                self.fail_plan("Could not authenticate the installed ChatGPT Plan owner.")
            }
            Err(_) => {}
        }
    }

    fn fail_plan(&mut self, error: &'static str) {
        self.end();
        if let Some(session) = self.session.as_mut().filter(|session| session.uses_plan) {
            session.plan_failure = Some(error);
        }
        self.session_snapshot.status = "Failed".into();
        self.session_snapshot.error = Some(error.into());
        self.session_changed = true;
    }

    fn reap_plan_owner(&mut self) {
        let Some(owner) = &mut self.plan_owner else {
            return;
        };
        let result = owner.poll();
        let drained = owner.inference_drained();
        let live = owner.is_live();
        let finished = owner.finished();
        if let Some(session) = self.session.as_mut().filter(|session| session.uses_plan) {
            session.plan_drained |= drained;
        }
        if finished {
            self.plan_owner = None;
        }
        // The relay can reach EOF before the Session reader delivers a
        // successful Save and End receipt. Let that exact export finish first.
        if !live
            && (self.startup_plan.is_some()
                || self.session.as_ref().is_some_and(|session| {
                    session.uses_plan
                        && !session.end_requested
                        && session.export_panel_revision.is_none()
                }))
        {
            self.fail_plan("The authenticated ChatGPT Plan owner disconnected.");
        } else if result.is_err() {
            self.error.get_or_insert_with(|| {
                "Could not confirm retirement of the ChatGPT Plan owner.".into()
            });
        }
    }

    fn reap(&mut self) -> io::Result<()> {
        self.reap_chatgpt_settings()?;
        self.reap_grok_build_settings()?;
        self.reap_plan_owner();
        if let Some(panel) = &mut self.panel {
            if let Some(process) = panel.process.try_wait()? {
                let closing = panel.closing.take();
                if closing.is_none() {
                    self.desired_visible = false;
                    self.reveal_primary_revision = None;
                    self.focus_question = false;
                    self.show_answer = false;
                    self.confirm_end = false;
                    self.probe_passive = false;
                    self.error = Some("Freely panel exited unexpectedly".into());
                }
                let exit = PanelExit {
                    process,
                    revision: closing
                        .as_ref()
                        .map_or(panel.revision, |closing| closing.revision),
                    forced: closing.as_ref().is_some_and(|closing| closing.forced),
                    acknowledged: closing.is_some_and(|closing| closing.acknowledged),
                };
                let revision = self.revision;
                if let Some(proof) = self.hidden_idle_attempt.as_mut().filter(|proof| {
                    revision == proof.hide_revision && proof.matches_panel_exit(&exit)
                }) {
                    // The host establishes concealment when the matching panel has
                    // acknowledged Hide and exited, independently of status polling.
                    proof.acknowledged_monotonic_ns = hide_acknowledgment_time();
                }
                self.panel_exit = Some(exit);
                self.panel = None;
            }
        }
        if let Some(session) = &mut self.session {
            let process = session.process.try_wait();
            // Sample after polling so a late exit cannot certify the deadline.
            let observed_at = Instant::now();
            if session
                .end_deadline
                .is_some_and(|until| observed_at >= until)
            {
                session.end_deadline = None;
                let language = self
                    .desktop_settings
                    .as_ref()
                    .and_then(|store| store.read_existing().ok())
                    .map(|settings| settings.interface_language);
                session.end_deadline_error = Some(match language {
                    Some(InterfaceLanguage::Russian) => {
                        "Завершение встречи заняло больше двух секунд."
                    }
                    _ => "Meeting cleanup exceeded two seconds.",
                });
                session.annotate_end_timeout(&mut self.session_snapshot);
                self.session_changed = true;
            }
            if let Some(process) = process? {
                if session.uses_plan {
                    self.plan_startup_until = None;
                    if let Some(owner) = &mut self.plan_owner {
                        owner.end();
                    }
                    if !session.plan_drained && session.end_deadline_error.is_none() {
                        session.request_end();
                        return Ok(());
                    }
                    if !session.plan_drained {
                        self.session_snapshot.error.get_or_insert_with(|| {
                            "Could not confirm that ChatGPT Plan stopped sending requests.".into()
                        });
                    }
                }
                // The helper reader drains all owner events before try_wait returns.
                if session.grok_retirement_pending {
                    // Desktop can verify exact group receipts on a later Grok start.
                    self.preview_grok_retirement_unconfirmed = self.desktop_settings.is_none();
                    self.start_session = false;
                    self.hidden_idle_end_pid = None;
                    self.hidden_idle_attempt = None;
                    self.session_snapshot.error = Some(GROK_RETIREMENT_UNCONFIRMED.into());
                    session.annotate_end_timeout(&mut self.session_snapshot);
                }
                let stopped_cleanly = process.code == Some(0)
                    && !session.grok_retirement_pending
                    && session.plan_failure.is_none()
                    && (!session.uses_plan
                        || (session.plan_drained && session.export_panel_revision.is_none()));
                if stopped_cleanly
                    && session.hidden_idle_end_ack
                    && session.end_deadline_error.is_none()
                    && !self.quitting
                    && self.desired_visible
                    && self
                        .panel
                        .as_ref()
                        .is_some_and(|panel| panel.visible && panel.closing.is_none())
                {
                    self.hidden_idle_end_generation += 1;
                    self.hidden_idle_end_pid = Some(process.pid);
                }
                if !stopped_cleanly {
                    self.session_snapshot.status = "Failed".into();
                    self.session_snapshot
                        .error
                        .get_or_insert_with(|| "Freely session exited unexpectedly".into());
                }
                if self.desktop_settings.is_some() {
                    self.panel_snapshot =
                        preparation_snapshot(&self.panel_snapshot, session.start_request.is_none());
                    self.session_snapshot = SessionSnapshot {
                        status: if stopped_cleanly { "Stopped" } else { "Failed" }.into(),
                        error: self.session_snapshot.error.take(),
                        ..Default::default()
                    };
                }
                self.session_exit = Some(process);
                self.session = None;
                self.show_answer = false;
                self.confirm_end = false;
                self.session_changed = true;
            }
        }
        Ok(())
    }

    fn wait_timeout(&self) -> Option<Duration> {
        let draining = self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.process.drained)
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.process.drained)
            || self
                .chatgpt_setup
                .as_ref()
                .is_some_and(ChatGptSetup::is_drained)
            || self
                .grok_build_setup
                .as_ref()
                .is_some_and(GrokBuildSetup::is_drained);
        let checking_previous_helper = (self.desired_visible && self.panel.is_none())
            || (self.start_session && self.session.is_none())
            || self.quitting
            || (!self.share_replies.is_empty() && self.panel.is_none() && self.session.is_none());
        let panel_deadline = self.panel.as_ref().and_then(|panel| match &panel.closing {
            Some(closing) if !closing.forced => Some(closing.until),
            None if !panel.visible => Some(panel.startup_until),
            _ => None,
        });
        let share_deadline = self
            .share_replies
            .iter()
            .map(|(deadline, _)| *deadline)
            .min();
        let now = Instant::now();
        [
            draining.then_some(Duration::from_millis(10)),
            checking_previous_helper.then_some(HELPER_RETRY),
            panel_deadline.map(|until| until.saturating_duration_since(now)),
            self.session
                .as_ref()
                .and_then(|session| session.end_deadline)
                .map(|until| until.saturating_duration_since(now)),
            self.chatgpt_setup
                .as_ref()
                .and_then(ChatGptSetup::close_deadline)
                .map(|until| until.saturating_duration_since(now)),
            self.grok_build_setup
                .as_ref()
                .and_then(GrokBuildSetup::close_deadline)
                .map(|until| until.saturating_duration_since(now)),
            share_deadline.map(|until| until.saturating_duration_since(now)),
            self.plan_startup_until
                .map(|until| until.saturating_duration_since(now)),
            self.hotkeys
                .next_wake()
                .map(|until| until.saturating_duration_since(now)),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

fn hide_acknowledgment_time() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // The observer reads this same Darwin clock through clock_gettime_ns.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return None;
    }
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
}

fn preparation_snapshot(previous: &PanelSnapshot, captured: bool) -> PanelSnapshot {
    // Preserve an unconsumed opt-out across Hide or failed setup without
    // retaining a question, selection or any other private meeting content.
    PanelSnapshot {
        transcription_only: previous.transcription_only && !captured,
        ..Default::default()
    }
}

fn idle_snapshot(status: &str) -> SessionSnapshot {
    SessionSnapshot {
        status: status.into(),
        ..SessionSnapshot::default()
    }
}

fn serve(listener: UnixListener, events: EventSender) {
    for stream in listener.incoming() {
        if let Err(error) = stream.and_then(|stream| serve_one(stream, &events)) {
            if !matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::WouldBlock
            ) {
                eprintln!("Freely launcher IPC: {error}");
            }
        }
    }
}

fn serve_one(stream: UnixStream, events: &EventSender) -> io::Result<()> {
    // The enclosing directory and listener are private to this uid.
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let Some(request) = read_message(&mut BufReader::new(&stream))? else {
        return Ok(());
    };
    events
        .send(Event::Request(request, stream))
        .map_err(|_| io::Error::other("Freely host event loop closed"))?;
    Ok(())
}

fn save_panel_opacity(
    store: &DesktopSettingsStore,
    expected: f64,
    selected: f64,
) -> Result<f64, PanelOpacityError> {
    if !PANEL_OPACITY_CHOICES.contains(&selected) {
        return Err(PanelOpacityError::InvalidSelection);
    }
    let mut writer = store.open_writer().map_err(|_| PanelOpacityError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| PanelOpacityError::SaveFailed)?;
    let previous = settings.preferences.overlay.opacity;
    if previous != expected {
        return Err(PanelOpacityError::ReloadRequired);
    }
    if previous == selected {
        return Ok(previous);
    }
    settings.preferences.overlay.opacity = selected;
    let saved = writer.save(&settings).is_ok();
    match store
        .read_existing()
        .map(|settings| settings.preferences.overlay.opacity)
    {
        Ok(opacity) if saved && opacity == selected => Ok(opacity),
        Ok(opacity) if !saved && opacity == previous => Err(PanelOpacityError::SaveFailed),
        _ => Err(PanelOpacityError::ReloadRequired),
    }
}

fn last_panel_placement(preferences: &PanelPreferences, expanded: bool) -> Option<&PanelGeometry> {
    preferences
        .last_display_id
        .and_then(|id| preferences.geometry(id, preferences.last_display_uuid.as_deref(), expanded))
        .or_else(|| {
            preferences
                .geometries
                .iter()
                .rev()
                .find(|geometry| geometry.expanded == expanded)
        })
}

// Placement shares the settings document with capture and provider choices.
// Keep its revision stable until the child has admitted the committed Start.
#[derive(Default)]
struct PanelWrites {
    moves: Vec<PanelGeometry>,
    lock: Option<(u64, bool)>,
}

impl PanelWrites {
    fn moved(&mut self, geometry: PanelGeometry) {
        if !geometry.is_valid() || self.lock.is_some_and(|(_, locked)| locked) {
            return;
        }
        let id = geometry.id();
        self.moves.retain(|saved| saved.id() != id);
        if self.moves.len() < 32 {
            self.moves.push(geometry);
        }
    }

    fn flush(
        &mut self,
        store: Option<&DesktopSettingsStore>,
        starting: bool,
    ) -> Option<(u64, Result<bool, ()>)> {
        if starting {
            return None;
        }
        for geometry in self.moves.drain(..) {
            save_panel_placement(store, geometry);
        }
        let (revision, locked) = self.lock.take()?;
        let result = store
            .ok_or(())
            .and_then(|store| store.save_panel_position_lock(locked).map_err(|_| ()))
            .map(|()| locked);
        Some((revision, result))
    }
}

fn save_panel_placement(store: Option<&DesktopSettingsStore>, geometry: PanelGeometry) {
    let Some(store) = store.filter(|_| geometry.is_valid()) else {
        return;
    };
    let persist = || -> Result<(), PreferencesError> {
        let mut writer = store.open_writer()?;
        let mut settings = store.read_existing()?;
        let panel = &mut settings.preferences.panel;
        // A queued drag or final Hide receipt can outlive the move it describes.
        if panel.position_locked {
            return Ok(());
        }
        let key = geometry.id();
        let existing = panel.geometries.iter().position(|saved| saved.id() == key);
        if panel.last_display_id == Some(geometry.display_id)
            && panel.last_display_uuid == geometry.display_uuid
            && existing.is_some_and(|index| panel.geometries[index] == geometry)
        {
            return Ok(());
        }
        match existing {
            Some(index) => panel.geometries[index] = geometry.clone(),
            None if panel.geometries.len() < 32 => panel.geometries.push(geometry.clone()),
            None => return Err(PreferencesError::InvalidConfiguration),
        }
        panel.last_display_id = Some(geometry.display_id);
        panel.last_display_uuid = geometry.display_uuid;
        writer.save(&settings)
    };
    if persist().is_err() {
        eprintln!("Could not save Freely's panel position");
    }
}

fn save_text_size(
    store: &DesktopSettingsStore,
    expected: u8,
    selected: u8,
) -> Result<u8, TextSizeError> {
    if !TEXT_SIZE_PERCENT_CHOICES.contains(&selected) {
        return Err(TextSizeError::InvalidSelection);
    }
    let mut writer = store.open_writer().map_err(|_| TextSizeError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| TextSizeError::SaveFailed)?;
    let previous = settings.appearance.text_size_percent;
    if previous != expected {
        return Err(TextSizeError::ReloadRequired);
    }
    if previous == selected {
        return Ok(previous);
    }
    settings.appearance.text_size_percent = selected;
    let saved = writer.save(&settings).is_ok();
    match store
        .read_existing()
        .map(|settings| settings.appearance.text_size_percent)
    {
        Ok(percent) if saved && percent == selected => Ok(percent),
        Ok(percent) if !saved && percent == previous => Err(TextSizeError::SaveFailed),
        _ => Err(TextSizeError::ReloadRequired),
    }
}

fn save_answer_language(
    store: &DesktopSettingsStore,
    expected: &str,
    selected: MeetingLanguage,
) -> Result<MeetingLanguage, LanguageSaveError> {
    let mut writer = store.open_writer().map_err(|_| LanguageSaveError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| LanguageSaveError::SaveFailed)?;
    if settings.preferences.ai.answer_language != expected {
        return Err(LanguageSaveError::ReloadRequired);
    }
    let language = selected.answer_preference();
    if expected == language {
        return Ok(selected);
    }
    settings.preferences.ai.answer_language = language.into();
    let saved = writer.save(&settings).is_ok();
    match store
        .read_existing()
        .map(|settings| settings.preferences.ai.answer_language)
    {
        Ok(current) if saved && current == language => Ok(selected),
        Ok(current) if !saved && current == expected => Err(LanguageSaveError::SaveFailed),
        _ => Err(LanguageSaveError::ReloadRequired),
    }
}

fn save_whisper_language(
    store: &DesktopSettingsStore,
    expected_model: &str,
    expected_language: &str,
    selected: WhisperLanguage,
) -> Result<WhisperLanguage, LanguageSaveError> {
    let matches_selection = |settings: &DesktopSettings| {
        settings.cloud_speech.is_none()
            && matches!(&settings.local_speech,
                DesktopLocalSpeechModel::Whisper { model_id } if model_id == expected_model)
    };
    let mut writer = store.open_writer().map_err(|_| LanguageSaveError::Busy)?;
    let mut settings = store
        .read_existing()
        .map_err(|_| LanguageSaveError::ReloadRequired)?;
    if !matches_selection(&settings)
        || settings.preferences.audio.speech_language != expected_language
    {
        return Err(LanguageSaveError::ReloadRequired);
    }
    if expected_language == selected.preference() {
        return Ok(selected);
    }
    settings.preferences.audio.speech_language = selected.preference().into();
    let saved = writer.save(&settings).is_ok();
    match store.read_existing() {
        Ok(current)
            if matches_selection(&current)
                && saved
                && current.preferences.audio.speech_language == selected.preference() =>
        {
            Ok(selected)
        }
        Ok(current)
            if matches_selection(&current)
                && !saved
                && current.preferences.audio.speech_language == expected_language =>
        {
            Err(LanguageSaveError::SaveFailed)
        }
        _ => Err(LanguageSaveError::ReloadRequired),
    }
}

fn meeting_preparation(settings: DesktopSettings) -> MeetingPreparation {
    let audio = settings.preferences.audio;
    let microphone = if audio.microphone_enabled {
        match audio.microphone_device_uid {
            Some(uid) => MeetingMicrophone::Device { uid },
            None => MeetingMicrophone::SystemDefault,
        }
    } else {
        MeetingMicrophone::Off
    };
    let system_audio =
        if audio.system_audio_enabled && audio.system_scope == SystemAudioScope::Application {
            match audio.application_bundle_id {
                Some(bundle_id) => MeetingSystemAudio::Application { bundle_id },
                None => MeetingSystemAudio::Off,
            }
        } else {
            MeetingSystemAudio::Off
        };
    let interface_language = match settings.interface_language {
        InterfaceLanguage::English => MeetingLanguage::English,
        InterfaceLanguage::Russian => MeetingLanguage::Russian,
    };
    MeetingPreparation {
        onboarding_completed: settings.preferences.onboarding_completed,
        interface_language,
        speech_language: Some(audio.speech_language),
        microphone,
        system_audio,
    }
}

#[derive(Debug, PartialEq)]
struct CommittedMeetingPreparation {
    settings_revision: [u8; 32],
    speech: Option<CloudSpeechStart>,
    plan: Option<PlanScope>,
}

fn save_meeting_preparation(
    store: &DesktopSettingsStore,
    preparation: MeetingPreparation,
    confirmed_speech: Option<CloudSpeechSettings>,
    transcription_only: bool,
) -> Result<CommittedMeetingPreparation, PreferencesError> {
    let mut writer = store.open_writer()?;
    let mut settings = store.read_existing()?;
    if settings.cloud_speech != confirmed_speech {
        return Err(PreferencesError::CloudSpeechConsentRequired);
    }
    let audio = &mut settings.preferences.audio;
    if confirmed_speech.is_some() {
        if preparation.speech_language.as_deref() != Some(audio.speech_language.as_str()) {
            return Err(PreferencesError::CloudSpeechConsentRequired);
        }
    } else if let Some(language) = preparation.speech_language {
        if language != audio.speech_language {
            if !matches!(language.as_str(), "auto" | "en" | "ru") {
                return Err(PreferencesError::InvalidConfiguration);
            }
            audio.speech_language = language;
        }
    }
    audio.microphone_enabled = preparation.microphone != MeetingMicrophone::Off;
    audio.microphone_device_uid = match preparation.microphone {
        MeetingMicrophone::Device { uid } if !uid.trim().is_empty() => Some(uid),
        MeetingMicrophone::Device { .. } => return Err(PreferencesError::InvalidConfiguration),
        MeetingMicrophone::Off | MeetingMicrophone::SystemDefault => None,
    };
    audio.system_audio_enabled = preparation.system_audio != MeetingSystemAudio::Off;
    audio.system_scope = SystemAudioScope::Application;
    audio.application_bundle_id = match preparation.system_audio {
        MeetingSystemAudio::Application { bundle_id } if !bundle_id.trim().is_empty() => {
            Some(bundle_id)
        }
        MeetingSystemAudio::Application { .. } => {
            return Err(PreferencesError::InvalidConfiguration)
        }
        MeetingSystemAudio::AllSystemAudio => {
            audio.system_scope = SystemAudioScope::AllSystemAudio;
            None
        }
        MeetingSystemAudio::Off => None,
    };
    if !audio.microphone_enabled && !audio.system_audio_enabled {
        return Err(PreferencesError::InvalidConfiguration);
    }
    settings.interface_language = match preparation.interface_language {
        MeetingLanguage::English => InterfaceLanguage::English,
        MeetingLanguage::Russian => InterfaceLanguage::Russian,
    };
    settings.preferences.onboarding_completed = true;
    writer.save(&settings)?;
    // Pin every route and the selected profile to the document committed
    // under this writer, before another settings owner can replace it.
    let (saved, revision) = store.read_with_revision()?;
    let revision = revision.ok_or(PreferencesError::InvalidConfiguration)?;
    if saved != settings {
        return Err(PreferencesError::InvalidConfiguration);
    }
    let plan = if let Some(selected) = settings.chatgpt_answer.filter(|_| !transcription_only) {
        let mut lease = [0_u8; 16];
        unsafe { libc::arc4random_buf(lease.as_mut_ptr().cast(), lease.len()) };
        Some(PlanScope {
            lease,
            revision,
            selected,
        })
    } else {
        None
    };
    let speech = confirmed_speech.map(|connection| CloudSpeechStart {
        connection,
        audio: settings.preferences.audio,
    });
    Ok(CommittedMeetingPreparation {
        settings_revision: revision,
        speech,
        plan,
    })
}

fn save_local_speech_model(
    store: &DesktopSettingsStore,
    model: DesktopLocalSpeechModel,
) -> Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    settings.local_speech = model.clone();
    if let Err(error) = writer.save(&settings) {
        match store.read_existing() {
            Ok(saved) if saved.local_speech == model => {}
            Ok(_) => return Err(rejected(error)),
            Err(_) => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ))
            }
        }
    }
    Ok(model)
}

fn save_cloud_speech(
    store: &DesktopSettingsStore,
    connection: Option<CloudSpeechSettings>,
) -> Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    if settings
        .cloud_speech
        .as_ref()
        .zip(connection.as_ref())
        .is_some_and(|(saved, next)| saved.credential_id == next.credential_id && saved != next)
    {
        return Err(ApiAnswerSettingsFailure::SelectionChanged);
    }
    let previous = std::mem::replace(&mut settings.cloud_speech, connection.clone());
    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => match store.read_existing() {
            Ok(current) if current.cloud_speech == connection => true,
            Ok(current)
                if !current
                    .cloud_speech
                    .as_ref()
                    .zip(connection.as_ref())
                    .is_some_and(|(current, pending)| {
                        current.credential_id == pending.credential_id
                    }) =>
            {
                return Err(rejected(error));
            }
            _ => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ))
            }
        },
    };
    Ok(CloudSpeechSettingsUpdate {
        retired: previous.filter(|saved| !durability_warning && Some(saved) != connection.as_ref()),
        saved: connection,
        durability_warning,
    })
}

fn save_local_answer(
    store: &DesktopSettingsStore,
    connection: Option<LocalAnswerSettings>,
) -> Result<LocalAnswerSettingsUpdate, PreferencesError> {
    let mut writer = store.open_writer()?;
    let mut settings = store.read_existing()?;
    let (retired_api_answer, retired_custom_answer) = if connection.is_some() {
        settings.chatgpt_answer = None;
        settings.grok_build_answer = None;
        (settings.api_answer.take(), settings.custom_answer.take())
    } else {
        (None, None)
    };
    settings.local_answer = connection.clone();
    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => {
            // Directory sync can fail after publication. Report whichever
            // value the next session will actually read.
            if !store
                .read_existing()
                .is_ok_and(|current| current.same_answer_routes(&settings))
            {
                return Err(error);
            }
            true
        }
    };
    Ok(LocalAnswerSettingsUpdate {
        saved: connection,
        durability_warning,
        retired_api_answer: retired_api_answer.filter(|_| !durability_warning),
        retired_custom_answer: retired_custom_answer.filter(|_| !durability_warning),
    })
}

enum ApiAnswerSelection {
    Replace(Option<ApiAnswerSettings>),
    Reuse(ApiAnswerSettings),
    ConfirmImage(ApiAnswerSettings),
}

fn save_api_answer(
    store: &DesktopSettingsStore,
    selection: ApiAnswerSelection,
) -> Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure> {
    let rejected = |error: PreferencesError| ApiAnswerSettingsFailure::Rejected(error.to_string());
    let mut writer = store.open_writer().map_err(rejected)?;
    let mut settings = store.read_existing().map_err(rejected)?;
    let current_scope = |next: &ApiAnswerSettings| {
        settings
            .api_answer
            .as_ref()
            .filter(|previous| same_api_scope(previous, next))
    };
    let connection = match selection {
        ApiAnswerSelection::Reuse(connection) => {
            let mut current = current_scope(&connection)
                .cloned()
                .ok_or(ApiAnswerSettingsFailure::SelectionChanged)?;
            current.set_model(connection.model);
            Some(current)
        }
        ApiAnswerSelection::ConfirmImage(connection) => {
            let mut current = current_scope(&connection)
                .filter(|selected| selected.model == connection.model)
                .cloned()
                .ok_or(ApiAnswerSettingsFailure::SelectionChanged)?;
            if !current.record_image_input_verification() {
                return Err(ApiAnswerSettingsFailure::SelectionChanged);
            }
            Some(current)
        }
        ApiAnswerSelection::Replace(connection)
            if connection.as_ref().and_then(current_scope).is_none()
                && !connection
                    .as_ref()
                    .is_some_and(ApiAnswerSettings::image_input_verified) =>
        {
            connection
        }
        _ => return Err(ApiAnswerSettingsFailure::SelectionChanged),
    };
    let retired_api_answer = settings.api_answer.take().filter(|previous| {
        connection
            .as_ref()
            .is_none_or(|next| !same_api_scope(previous, next))
    });
    settings.api_answer = connection.clone();
    let retired_custom_answer = if connection.is_some() {
        settings.local_answer = None;
        settings.chatgpt_answer = None;
        settings.grok_build_answer = None;
        settings.custom_answer.take()
    } else {
        None
    };
    let durability_warning = match writer.save(&settings) {
        Ok(()) => false,
        Err(error) => match store.read_existing() {
            Ok(current) if current.same_answer_routes(&settings) => true,
            Ok(current)
                if !current
                    .api_answer
                    .as_ref()
                    .zip(connection.as_ref())
                    .is_some_and(|(current, staged)| same_api_scope(current, staged)) =>
            {
                return Err(rejected(error));
            }
            _ => {
                return Err(ApiAnswerSettingsFailure::PublicationUnknown(
                    error.to_string(),
                ))
            }
        },
    };
    Ok(ApiAnswerSettingsUpdate {
        saved: connection,
        durability_warning,
        // Failed directory sync can still leave the previous selection after recovery.
        retired_api_answer: retired_api_answer.filter(|_| !durability_warning),
        retired_custom_answer: retired_custom_answer.filter(|_| !durability_warning),
    })
}

fn same_api_scope(current: &ApiAnswerSettings, other: &ApiAnswerSettings) -> bool {
    current.provider == other.provider && current.credential_id == other.credential_id
}

pub fn run() -> io::Result<()> {
    let runtime = runtime_directory()?;
    let Some(server) = LocalServer::bind(&runtime)? else {
        return Ok(());
    };
    let executable = std::env::current_exe()?;
    let helpers = executable
        .ancestors()
        .nth(4)
        .filter(|path| path.file_name().is_some_and(|name| name == "Helpers"))
        .ok_or_else(|| io::Error::other("missing Helpers directory"))?
        .to_owned();
    let directory = application_directory().map_err(io::Error::other)?;
    let shell_directory = if DESKTOP_RELEASE {
        directory.join("Shell")
    } else {
        directory.join("Rust Preview")
    };
    let shell = ShellState::load(shell_directory)?;
    let shortcuts = match read_application_preferences(&directory) {
        Ok(preferences) => preferences.shortcuts,
        Err(error) => {
            eprintln!("Freely shortcuts use defaults: {error}");
            ShortcutBinding::defaults()
        }
    };
    let shortcuts = if DESKTOP_RELEASE {
        desktop_shortcuts(shortcuts)
    } else {
        shortcuts
    };
    let (sender, events) = mpsc::channel();
    let sender = EventSender {
        events: sender,
        wake: RunLoopWake::install()?,
    };
    let listener = server.listener()?;
    let hotkeys = Hotkeys::new(&shortcuts, shell.hotkeys_enabled(), sender.clone());
    let desktop_settings = DESKTOP_RELEASE.then(|| DesktopSettingsStore::new(directory));
    let mut host = Host::new(
        helpers,
        runtime,
        sender.clone(),
        hotkeys,
        shell,
        desktop_settings,
    );
    thread::spawn(move || serve(listener, sender));
    loop {
        for event in events.try_iter() {
            host.event(event)?;
        }
        host.reconcile()?;
        if host.quitting
            && host.panel.is_none()
            && host.session.is_none()
            && host.chatgpt_setup.is_none()
            && host.plan_owner.is_none()
            && host.plan_launching.is_none()
            && host.grok_build_settings_exited()
        {
            return Ok(());
        }
        run_loop::wait(host.wait_timeout());
    }
}

#[cfg(test)]
mod desktop_settings_tests {
    use super::*;
    use freely_mac_host::protocol::AnswerRouteSelection;
    use freely_storage::{
        ApiAnswerProvider, CloudSpeechProvider, CloudSpeechRegion, CustomAnswerAuth,
        CustomAnswerEndpoint, CustomAnswerSettings, GrokBuildAnswerSettings, LocalAnswerProfile,
        MeetingContextPreset,
    };
    use std::fs;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn for_connection(connection: &ApiAnswerSettings) -> Self {
            let path = std::env::temp_dir()
                .join(format!("freely-host-settings-{}", connection.credential_id));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn custom_connection(model: &str) -> CustomAnswerSettings {
        CustomAnswerSettings {
            endpoint: CustomAnswerEndpoint::new(
                "https://answers.example.test/v1",
                CustomAnswerAuth::new_api_key(),
            )
            .unwrap(),
            model: model.into(),
        }
    }

    #[test]
    fn custom_answer_uses_the_authoritative_route_and_preserves_unrelated_changes() {
        let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&api);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        settings.api_answer = Some(api.clone());
        store.open_writer().unwrap().save(&settings).unwrap();
        let expected = AnswerRouteSelection::from_settings(&settings);

        settings.interface_language = InterfaceLanguage::Russian;
        store.open_writer().unwrap().save(&settings).unwrap();
        let selected = custom_connection("exact-model");
        let receipt = custom_answer::save(
            &store,
            CustomAnswerSettingsRequest {
                expected: expected.clone(),
                proposed: Some(selected.clone()),
            },
        )
        .unwrap();
        assert_eq!(receipt.saved, Some(selected.clone()));
        assert_eq!(receipt.retired_api_answer, Some(api));
        assert!(!receipt.durability_warning);
        let committed = store.read_existing().unwrap();
        assert_eq!(committed.custom_answer, Some(selected));
        assert!(committed.api_answer.is_none());
        assert_eq!(committed.interface_language, InterfaceLanguage::Russian);

        assert_eq!(
            custom_answer::save(
                &store,
                CustomAnswerSettingsRequest {
                    expected,
                    proposed: Some(custom_connection("stale-model")),
                }
            ),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        );
        assert_eq!(store.read_existing().unwrap(), committed);
    }

    #[test]
    fn retiring_the_custom_route_preserves_a_reused_key_and_leaves_no_fallback() {
        let fixture = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&fixture);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        let first = custom_connection("first");
        settings.select_custom_answer(Some(first.clone())).unwrap();
        store.open_writer().unwrap().save(&settings).unwrap();

        let replacement = CustomAnswerSettings {
            model: "replacement".into(),
            ..first
        };
        let saved = custom_answer::save(
            &store,
            CustomAnswerSettingsRequest {
                expected: AnswerRouteSelection::from_settings(&settings),
                proposed: Some(replacement.clone()),
            },
        )
        .unwrap();
        assert!(saved.retired_custom_answer.is_none());

        let settings = store.read_existing().unwrap();
        let removed = custom_answer::save(
            &store,
            CustomAnswerSettingsRequest {
                expected: AnswerRouteSelection::from_settings(&settings),
                proposed: None,
            },
        )
        .unwrap();
        assert!(removed.saved.is_none());
        assert_eq!(removed.retired_custom_answer, Some(replacement));
        let settings = store.read_existing().unwrap();
        assert!(settings.same_answer_routes(&DesktopSettings::default()));
        assert_eq!(
            custom_answer::save(
                &store,
                CustomAnswerSettingsRequest {
                    expected: AnswerRouteSelection::from_settings(&settings),
                    proposed: None,
                }
            ),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        );
    }

    #[test]
    fn only_a_positive_local_or_api_selection_retires_custom_answer() {
        let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&api);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        let previous = custom_connection("selected");
        settings
            .select_custom_answer(Some(previous.clone()))
            .unwrap();
        store.open_writer().unwrap().save(&settings).unwrap();

        assert!(save_local_answer(&store, None)
            .unwrap()
            .retired_custom_answer
            .is_none());
        assert!(save_api_answer(&store, ApiAnswerSelection::Replace(None))
            .unwrap()
            .retired_custom_answer
            .is_none());
        assert_eq!(store.read_existing().unwrap(), settings);

        let local = LocalAnswerSettings {
            profile: LocalAnswerProfile::Ollama,
            endpoint: "http://127.0.0.1:11434".into(),
            model: "local-model".into(),
        };
        let receipt = save_local_answer(&store, Some(local.clone())).unwrap();
        assert_eq!(receipt.retired_custom_answer, Some(previous.clone()));
        assert_eq!(store.read_existing().unwrap().local_answer, Some(local));

        store.open_writer().unwrap().save(&settings).unwrap();
        let receipt =
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(api.clone()))).unwrap();
        assert_eq!(receipt.retired_custom_answer, Some(previous));
        let settings = store.read_existing().unwrap();
        assert!(settings.custom_answer.is_none());
        assert_eq!(settings.api_answer, Some(api));
    }

    #[test]
    fn failed_meeting_keeps_only_the_pending_transcription_only_choice() {
        let previous = PanelSnapshot {
            transcription_only: true,
            draft: "Private draft".into(),
            selection: [2, 8],
            compact: true,
            ..Default::default()
        };
        let retry = preparation_snapshot(&previous, false);
        assert!(retry.transcription_only);
        assert!(retry.draft.is_empty());
        assert_eq!(retry.selection, [0, 0]);
        assert!(!retry.compact);
        assert!(!preparation_snapshot(&previous, true).transcription_only);
        assert!(!preparation_snapshot(&PanelSnapshot::default(), false).transcription_only);
    }

    #[test]
    fn dragging_and_locking_during_launch_preserves_start_until_the_first_snapshot() {
        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let committed = save_meeting_preparation(
            &store,
            MeetingPreparation {
                onboarding_completed: true,
                interface_language: MeetingLanguage::English,
                speech_language: Some("en".into()),
                microphone: MeetingMicrophone::SystemDefault,
                system_audio: MeetingSystemAudio::Off,
            },
            None,
            false,
        )
        .unwrap();
        let mut geometry = PanelGeometry {
            display_id: 3,
            expanded: true,
            x: 24.0,
            y: 36.0,
            width: 720.0,
            height: 520.0,
            display_uuid: None,
        };
        let mut writes = PanelWrites::default();
        writes.moved(geometry.clone());
        geometry.x = 66.0;
        writes.moved(geometry.clone());
        writes.lock = Some((8, true));
        assert_eq!(writes.flush(Some(&store), true), None);
        assert_eq!(
            store.read_with_revision().unwrap().1,
            Some(committed.settings_revision)
        );
        assert_eq!(writes.flush(Some(&store), false), Some((8, Ok(true))));
        let settings = store.read_existing().unwrap();
        assert_eq!(settings.preferences.panel.geometries, [geometry]);
        assert!(settings.preferences.panel.position_locked);
        assert!(settings.preferences.audio.microphone_enabled);
        assert!(!settings.preferences.audio.system_audio_enabled);
    }

    #[test]
    fn saving_compact_placement_preserves_expanded_and_disconnected_frames() {
        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        let compact = PanelGeometry {
            display_id: 1,
            expanded: false,
            x: 24.0,
            y: 36.0,
            width: 720.0,
            height: 128.0,
            display_uuid: Some("00000000-0000-0000-0000-000000000001".into()),
        };
        let expanded = PanelGeometry {
            expanded: true,
            height: 520.0,
            ..compact.clone()
        };
        let disconnected = PanelGeometry {
            display_id: 2,
            display_uuid: Some("00000000-0000-0000-0000-000000000002".into()),
            ..compact.clone()
        };
        settings.preferences.panel.geometries =
            vec![expanded.clone(), disconnected.clone(), compact.clone()];
        store.open_writer().unwrap().save(&settings).unwrap();

        let moved = PanelGeometry {
            display_id: 3,
            x: -510.0,
            ..compact
        };
        save_panel_placement(Some(&store), moved.clone());

        let panel = store.read_existing().unwrap().preferences.panel;
        assert_eq!(last_panel_placement(&panel, false), Some(&moved));
        assert_eq!(last_panel_placement(&panel, true), Some(&expanded));
        let new_expanded = PanelGeometry {
            expanded: true,
            height: 612.0,
            ..moved.clone()
        };
        save_panel_placement(Some(&store), new_expanded.clone());
        store.save_panel_position_lock(true).unwrap();
        let stale = PanelGeometry {
            x: 700.0,
            ..moved.clone()
        };
        save_panel_placement(Some(&store), stale);
        let locked = store.read_existing().unwrap().preferences.panel;
        assert_eq!(last_panel_placement(&locked, false), Some(&moved));
        assert_eq!(last_panel_placement(&locked, true), Some(&new_expanded));
        assert_eq!(panel.geometries, vec![expanded, disconnected, moved]);
        assert_eq!(
            store.read_existing().unwrap().api_answer,
            settings.api_answer
        );
    }

    #[test]
    fn saving_panel_opacity_compares_the_existing_setting_and_keeps_other_preferences() {
        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        settings.preferences.overlay.opacity = 0.42;
        settings.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&settings).unwrap();

        assert_eq!(
            save_panel_opacity(&store, 0.94, 0.85),
            Err(PanelOpacityError::ReloadRequired)
        );
        assert_eq!(
            save_panel_opacity(&store, 0.42, 0.34),
            Err(PanelOpacityError::InvalidSelection)
        );
        assert_eq!(store.read_existing().unwrap(), settings);

        assert_eq!(save_panel_opacity(&store, 0.42, 0.85), Ok(0.85));
        settings.preferences.overlay.opacity = 0.85;
        assert_eq!(store.read_existing().unwrap(), settings);
    }

    #[test]
    fn saving_text_size_rejects_a_stale_panel_without_replacing_other_settings() {
        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        settings.preferences.overlay.opacity = 0.42;
        store.open_writer().unwrap().save(&settings).unwrap();

        assert_eq!(
            save_text_size(&store, DEFAULT_TEXT_SIZE_PERCENT, 150),
            Ok(150)
        );
        settings.appearance.text_size_percent = 150;
        assert_eq!(store.read_existing().unwrap(), settings);
        assert_eq!(
            save_text_size(&store, DEFAULT_TEXT_SIZE_PERCENT, 200),
            Err(TextSizeError::ReloadRequired)
        );
        assert_eq!(
            save_text_size(&store, 150, 201),
            Err(TextSizeError::InvalidSelection)
        );
        assert_eq!(store.read_existing().unwrap(), settings);
    }

    #[test]
    fn meeting_audio_requests_match_only_the_visible_action_phase_and_active_cloud_grant() {
        let mut snapshot = SessionSnapshot {
            status: "Preparing".into(),
            diagnostics_session_id: Some("owned-session".into()),
            cloud_speech_active: true,
            ..SessionSnapshot::default()
        };
        for status in ["Preparing", "Running", "Recovering"] {
            snapshot.status = status.into();
            assert_eq!(
                MeetingAudioAction::Pause.session_id(&snapshot),
                Some("owned-session")
            );
            assert!(MeetingAudioAction::Resume.session_id(&snapshot).is_none());
            assert_eq!(
                MeetingAudioAction::RevokeCloudSpeech.session_id(&snapshot),
                Some("owned-session")
            );
        }
        snapshot.status = "Paused".into();
        assert!(MeetingAudioAction::Pause.session_id(&snapshot).is_none());
        assert_eq!(
            MeetingAudioAction::Resume.session_id(&snapshot),
            Some("owned-session")
        );
        snapshot.cloud_speech_active = false;
        assert!(MeetingAudioAction::RevokeCloudSpeech
            .session_id(&snapshot)
            .is_none());
        snapshot.status = "Stopping".into();
        snapshot.cloud_speech_active = true;
        for action in [
            MeetingAudioAction::Pause,
            MeetingAudioAction::Resume,
            MeetingAudioAction::RevokeCloudSpeech,
        ] {
            assert!(action.session_id(&snapshot).is_none());
        }
    }

    #[test]
    fn answer_language_changes_require_the_active_meeting_identity() {
        let mut snapshot = SessionSnapshot {
            status: "Preparing".into(),
            diagnostics_session_id: Some("owned-session".into()),
            ..SessionSnapshot::default()
        };
        assert!(snapshot.active_session_id().is_none());
        for status in ["Running", "Paused", "Recovering"] {
            snapshot.status = status.into();
            assert_eq!(snapshot.active_session_id(), Some("owned-session"));
        }
        snapshot.status = "Stopping".into();
        assert!(snapshot.active_session_id().is_none());
    }

    #[test]
    fn saving_next_whisper_language_compares_the_exact_engine_and_raw_locale() {
        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        settings.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        settings.preferences.audio.speech_language = "en-US".into();
        settings.preferences.audio.microphone_enabled = true;
        store.open_writer().unwrap().save(&settings).unwrap();

        for (model, locale) in [("whisper-small", "en-US"), ("whisper-base-q5_1", "en")] {
            assert_eq!(
                save_whisper_language(&store, model, locale, WhisperLanguage::Russian),
                Err(LanguageSaveError::ReloadRequired)
            );
            assert_eq!(store.read_existing().unwrap(), settings);
        }
        assert_eq!(
            save_whisper_language(
                &store,
                "whisper-base-q5_1",
                "en-US",
                WhisperLanguage::Russian
            ),
            Ok(WhisperLanguage::Russian)
        );
        settings.preferences.audio.speech_language = "ru".into();
        assert_eq!(store.read_existing().unwrap(), settings);
        let next = meeting_preparation(store.read_existing().unwrap());
        assert_eq!(next.speech_language.as_deref(), Some("ru"));
        save_meeting_preparation(&store, next, None, false).unwrap();
        assert_eq!(
            store
                .read_existing()
                .unwrap()
                .preferences
                .audio
                .speech_language,
            "ru"
        );

        settings.cloud_speech = Some(CloudSpeechSettings::new_yandex(
            freely_storage::YandexSpeechKitRegion::Kazakhstan,
            "ru-RU".into(),
            "general:rc".into(),
        ));
        store.open_writer().unwrap().save(&settings).unwrap();
        assert_eq!(
            save_whisper_language(&store, "whisper-base-q5_1", "ru", WhisperLanguage::Auto),
            Err(LanguageSaveError::ReloadRequired)
        );
        assert_eq!(store.read_existing().unwrap(), settings);
    }

    #[test]
    fn saving_answer_language_preserves_other_languages_and_the_answer_connection() {
        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = store.read_existing().unwrap();
        settings.api_answer = Some(connection);
        settings.interface_language = InterfaceLanguage::Russian;
        settings.preferences.audio.speech_language = "auto".into();
        settings.preferences.ai.answer_language = "German".into();
        store.open_writer().unwrap().save(&settings).unwrap();

        assert_eq!(
            save_answer_language(&store, "English", MeetingLanguage::Russian),
            Err(LanguageSaveError::ReloadRequired)
        );
        assert_eq!(store.read_existing().unwrap(), settings);
        assert_eq!(
            save_answer_language(&store, "German", MeetingLanguage::English),
            Ok(MeetingLanguage::English)
        );
        settings.preferences.ai.answer_language = "English".into();
        assert_eq!(store.read_existing().unwrap(), settings);
        assert_eq!(
            save_answer_language(&store, "English", MeetingLanguage::Russian),
            Ok(MeetingLanguage::Russian)
        );
        settings.preferences.ai.answer_language = "Russian".into();
        assert_eq!(store.read_existing().unwrap(), settings);

        let mut preparation = meeting_preparation(settings);
        preparation.interface_language = MeetingLanguage::English;
        preparation.speech_language = Some("ru".into());
        save_meeting_preparation(&store, preparation, None, false).unwrap();
        let started = store.read_existing().unwrap();
        assert_eq!(started.interface_language, InterfaceLanguage::English);
        assert_eq!(started.preferences.audio.speech_language, "ru");
        assert_eq!(started.preferences.ai.answer_language, "Russian");
        assert_eq!(started.api_answer.as_ref().unwrap().model, "fixture");
    }

    #[test]
    fn rejects_conflicts_and_stale_choices_before_saving_a_new_chord() {
        use freely_mac_host::protocol::{DEFAULT_HINT_SHORTCUT, HINT_SHORTCUT_CHOICES};

        let connection = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&connection);
        let store = DesktopSettingsStore::new(&directory.0);
        let selected = HINT_SHORTCUT_CHOICES[1];
        let mut settings = store.read_existing().unwrap();
        let other = settings
            .preferences
            .shortcuts
            .iter_mut()
            .find(|binding| binding.action == HotkeyAction::FocusQuestion)
            .unwrap();
        other.chord = selected;
        settings.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&settings).unwrap();

        assert_eq!(
            save_hint_shortcut(&store, Some(DEFAULT_HINT_SHORTCUT), selected),
            Err(HintShortcutError::Conflict)
        );
        assert_eq!(
            save_hint_shortcut(&store, None, HINT_SHORTCUT_CHOICES[2]),
            Err(HintShortcutError::ReloadRequired)
        );
        assert_eq!(store.read_existing().unwrap(), settings);

        let selected = HINT_SHORTCUT_CHOICES[2];
        let effective = save_hint_shortcut(&store, Some(DEFAULT_HINT_SHORTCUT), selected).unwrap();
        let reloaded = store.read_existing().unwrap();
        assert_eq!(reloaded.preferences.audio.speech_language, "ru");
        assert_eq!(desktop_shortcuts(reloaded.preferences.shortcuts), effective);
        assert_eq!(
            effective
                .iter()
                .find(|binding| binding.action == HotkeyAction::AnswerNow)
                .and_then(|binding| binding.chord),
            selected
        );
    }

    #[test]
    fn meeting_context_saves_only_against_current_presets_and_preserves_other_settings() {
        let fixture = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&fixture);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut unrelated = store.read_existing().unwrap();
        let expected = MeetingContextSettings::from_preferences(&unrelated.preferences);
        unrelated.interface_language = InterfaceLanguage::Russian;
        store.open_writer().unwrap().save(&unrelated).unwrap();

        let preset = MeetingContextPreset::WorkMeeting;
        let mut proposed = expected.clone();
        proposed.selected = Some(preset);
        proposed.replace_instructions(
            preset,
            "Prioritize decisions.\nRecord unresolved items.".into(),
        );
        let saved = meeting_context::save(
            &store,
            MeetingContextSave {
                expected: expected.clone(),
                proposed: proposed.clone(),
            },
        )
        .unwrap();
        assert_eq!(saved, proposed);
        let stored = store.read_existing().unwrap();
        assert_eq!(stored.interface_language, InterfaceLanguage::Russian);
        assert_eq!(
            stored
                .preferences
                .selected_profile()
                .unwrap()
                .custom_instructions,
            proposed.instructions(preset)
        );

        let mut stale_proposal = expected.clone();
        stale_proposal.selected = Some(MeetingContextPreset::Interview);
        assert_eq!(
            meeting_context::save(
                &store,
                MeetingContextSave {
                    expected,
                    proposed: stale_proposal,
                },
            ),
            Err(MeetingContextSaveFailure::SelectionChanged)
        );
        assert_eq!(store.read_existing().unwrap(), stored);
    }

    #[test]
    fn plan_scope_pins_the_bytes_committed_by_meeting_start() {
        use freely_storage::{
            ChatGptPendingRegistration, ChatGptPlanAnswerSettings, ChatGptPlanMetadata,
        };
        let fixture = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&fixture);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut settings = DesktopSettings::default();
        let mut accounts =
            ChatGptPlanMetadata::new("0e563bef-2c84-4c76-aa5f-9fe11eadfce2".parse().unwrap())
                .unwrap();
        let pending = ChatGptPendingRegistration {
            account_id: "b4b3a6c7-56e9-4183-aa31-89986826c2d2".parse().unwrap(),
            issued_client_id: "oaiapp_Fixture.V1".into(),
        };
        accounts.set_pending_registration(pending.clone()).unwrap();
        accounts
            .finish_pending_registration(&pending, "Fixture:Account".into())
            .unwrap();
        settings.chatgpt = Some(accounts);
        settings.chatgpt_answer = Some(ChatGptPlanAnswerSettings {
            account_id: pending.account_id,
            model_slug: "Plan:Exact/V1".into(),
        });
        store.open_writer().unwrap().save(&settings).unwrap();
        let (_, previous) = store.read_with_revision().unwrap();

        let choices = MeetingPreparation {
            onboarding_completed: true,
            interface_language: MeetingLanguage::Russian,
            speech_language: Some("ru".into()),
            microphone: MeetingMicrophone::SystemDefault,
            system_audio: MeetingSystemAudio::Off,
        };
        let transcript = save_meeting_preparation(&store, choices.clone(), None, true).unwrap();
        assert!(transcript.plan.is_none());
        assert_eq!(
            store.read_existing().unwrap().chatgpt_answer,
            settings.chatgpt_answer
        );
        let committed = save_meeting_preparation(&store, choices, None, false).unwrap();
        let (current, revision) = store.read_with_revision().unwrap();
        let scope = committed.plan.unwrap();
        assert_eq!(scope.revision, committed.settings_revision);
        assert_ne!(previous, revision);
        assert!(scope.matches_settings(&current, revision));
        assert!(!scope.matches_settings(&current, previous));
        assert_eq!(current.interface_language, InterfaceLanguage::Russian);
    }

    #[test]
    fn a_mac_meeting_requires_fresh_consent_for_the_saved_speech_connection() {
        let fixture = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        let directory = TestDirectory::for_connection(&fixture);
        let store = DesktopSettingsStore::new(&directory.0);
        let cloud = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "exact-model".into(),
        );
        let stale = CloudSpeechSettings::new(cloud.provider, cloud.region, cloud.model.clone());
        save_cloud_speech(&store, Some(cloud.clone())).unwrap();
        let prepare = MeetingPreparation {
            onboarding_completed: true,
            interface_language: MeetingLanguage::English,
            speech_language: Some("ru".into()),
            microphone: MeetingMicrophone::Off,
            system_audio: MeetingSystemAudio::Application {
                bundle_id: "org.example.Meeting".into(),
            },
        };
        for unconfirmed in [None, Some(stale)] {
            assert_eq!(
                save_meeting_preparation(&store, prepare.clone(), unconfirmed, true),
                Err(PreferencesError::CloudSpeechConsentRequired)
            );
        }
        assert_eq!(
            save_meeting_preparation(&store, prepare.clone(), Some(cloud.clone()), false),
            Err(PreferencesError::CloudSpeechConsentRequired)
        );
        let mut approved = prepare.clone();
        approved.speech_language = Some("en".into());
        let committed =
            save_meeting_preparation(&store, approved, Some(cloud.clone()), true).unwrap();
        assert_eq!(
            store.read_with_revision().unwrap().1,
            Some(committed.settings_revision)
        );
        let grant = committed.speech.unwrap();
        assert_eq!(grant.connection, cloud);
        assert_eq!(grant.audio.speech_language, "en");
        assert!(!grant.audio.microphone_enabled);
        assert!(grant.audio.system_audio_enabled);
        assert_eq!(grant.audio.system_scope, SystemAudioScope::Application);
        assert_eq!(
            grant.audio.application_bundle_id.as_deref(),
            Some("org.example.Meeting")
        );
        save_cloud_speech(&store, None).unwrap();
        assert_eq!(
            save_meeting_preparation(&store, prepare, None, false)
                .unwrap()
                .speech,
            None
        );
        assert_eq!(
            store
                .read_existing()
                .unwrap()
                .preferences
                .audio
                .speech_language,
            "ru"
        );
    }

    #[test]
    fn switching_answer_routes_retires_only_superseded_api_scopes() {
        let first = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&first);
        let store = DesktopSettingsStore::new(&directory.0);
        let local = LocalAnswerSettings {
            profile: LocalAnswerProfile::LlamaServer,
            endpoint: LocalAnswerProfile::LlamaServer.default_endpoint().into(),
            model: "local-fixture".into(),
        };
        save_local_answer(&store, Some(local.clone())).unwrap();
        let update =
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(first.clone()))).unwrap();
        assert!(update.retired_api_answer.is_none());
        assert!(store.read_existing().unwrap().local_answer.is_none());

        let mut updated = first.clone();
        updated.set_model("other-fixture".into());
        let update = save_api_answer(&store, ApiAnswerSelection::Reuse(updated.clone())).unwrap();
        assert!(update.retired_api_answer.is_none());

        let second = ApiAnswerSettings::new(ApiAnswerProvider::Anthropic, "second-fixture".into());
        let update =
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(second.clone()))).unwrap();
        assert_eq!(update.saved, Some(second.clone()));
        assert_eq!(update.retired_api_answer, Some(updated));
        assert!(save_local_answer(&store, None)
            .unwrap()
            .retired_api_answer
            .is_none());
        assert_eq!(
            store.read_existing().unwrap().api_answer,
            Some(second.clone())
        );

        let update = save_local_answer(&store, Some(local.clone())).unwrap();
        assert_eq!(update.retired_api_answer, Some(second));
        assert!(store.read_existing().unwrap().api_answer.is_none());
        assert!(save_api_answer(&store, ApiAnswerSelection::Replace(None))
            .unwrap()
            .retired_api_answer
            .is_none());
        assert_eq!(store.read_existing().unwrap().local_answer, Some(local));
    }

    #[test]
    fn local_and_api_selections_can_replace_a_saved_grok_build_model() {
        let api = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&api);
        let store = DesktopSettingsStore::new(&directory.0);
        let local = LocalAnswerSettings {
            profile: LocalAnswerProfile::LlamaServer,
            endpoint: LocalAnswerProfile::LlamaServer.default_endpoint().into(),
            model: "local-fixture".into(),
        };
        for select_local in [true, false] {
            let mut settings = DesktopSettings::default();
            let grok = GrokBuildAnswerSettings {
                model: "grok-4.7".into(),
            };
            settings
                .select_grok_build_answer(Some(grok.clone()))
                .unwrap();
            store.open_writer().unwrap().save(&settings).unwrap();
            save_local_answer(&store, None).unwrap();
            assert_eq!(store.read_existing().unwrap().grok_build_answer, Some(grok));

            if select_local {
                save_local_answer(&store, Some(local.clone())).unwrap();
            } else {
                save_api_answer(&store, ApiAnswerSelection::Replace(Some(api.clone()))).unwrap();
            }
            let saved = store.read_existing().unwrap();
            assert_eq!(saved.local_answer, select_local.then(|| local.clone()));
            assert_eq!(saved.api_answer, (!select_local).then(|| api.clone()));
            assert!(saved.grok_build_answer.is_none());
        }
    }

    #[test]
    fn xai_image_confirmation_requires_a_separate_probe_on_the_selected_provider() {
        let current = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "selected-image".into());
        let directory = TestDirectory::for_connection(&current);
        let store = DesktopSettingsStore::new(&directory.0);
        let mut bundled = current.clone();
        assert!(bundled.record_image_input_verification());
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(bundled))),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(current.clone()))).unwrap();
        let mut other_provider = current.clone();
        other_provider.provider = ApiAnswerProvider::OpenAi;
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::ConfirmImage(other_provider)),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));
        assert_eq!(
            store.read_existing().unwrap().api_answer,
            Some(current.clone())
        );
        let update = save_api_answer(&store, ApiAnswerSelection::ConfirmImage(current)).unwrap();
        assert!(update.saved.unwrap().image_input_verified());
    }

    #[test]
    fn image_confirmation_updates_only_the_exact_current_model_and_credential() {
        let current = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "selected-image".into());
        let directory = TestDirectory::for_connection(&current);
        let store = DesktopSettingsStore::new(&directory.0);
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(current.clone()))).unwrap();

        let mut other_model = current.clone();
        other_model.set_model("stale-model".into());
        let other_key = ApiAnswerSettings::new(current.provider, current.model.clone());
        for stale in [other_model, other_key] {
            assert!(matches!(
                save_api_answer(&store, ApiAnswerSelection::ConfirmImage(stale)),
                Err(ApiAnswerSettingsFailure::SelectionChanged)
            ));
        }
        let update = save_api_answer(&store, ApiAnswerSelection::ConfirmImage(current)).unwrap();
        assert!(update.retired_api_answer.is_none());
        assert!(store
            .read_existing()
            .unwrap()
            .api_answer
            .unwrap()
            .image_input_verified());
    }

    #[test]
    fn rejected_new_selection_preserves_the_previous_api_scope() {
        let prior = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&prior);
        let store = DesktopSettingsStore::new(&directory.0);
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(prior.clone()))).unwrap();

        let candidate = ApiAnswerSettings::new(ApiAnswerProvider::Anthropic, "".into());
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(candidate))),
            Err(ApiAnswerSettingsFailure::Rejected(_))
        ));
        assert_eq!(
            store.read_existing().unwrap().api_answer,
            Some(prior.clone())
        );

        let mut referenced_candidate = prior.clone();
        referenced_candidate.model.clear();
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Reuse(referenced_candidate)),
            Err(ApiAnswerSettingsFailure::PublicationUnknown(_))
        ));
        assert_eq!(store.read_existing().unwrap().api_answer, Some(prior));
    }

    #[test]
    fn reuse_cannot_reinstate_a_retired_or_different_provider_scope() {
        let previous = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
        let directory = TestDirectory::for_connection(&previous);
        let store = DesktopSettingsStore::new(&directory.0);
        save_api_answer(&store, ApiAnswerSelection::Replace(Some(previous.clone()))).unwrap();

        let mut different_provider = previous.clone();
        different_provider.provider = ApiAnswerProvider::Anthropic;
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Reuse(different_provider)),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Replace(Some(previous.clone()))),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));

        let replacement = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "new-scope".into());
        save_api_answer(
            &store,
            ApiAnswerSelection::Replace(Some(replacement.clone())),
        )
        .unwrap();
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Reuse(previous)),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));
        assert_eq!(
            store.read_existing().unwrap().api_answer,
            Some(replacement.clone())
        );

        save_api_answer(&store, ApiAnswerSelection::Replace(None)).unwrap();
        assert!(matches!(
            save_api_answer(&store, ApiAnswerSelection::Reuse(replacement)),
            Err(ApiAnswerSettingsFailure::SelectionChanged)
        ));
        assert!(store.read_existing().unwrap().api_answer.is_none());
    }
}
