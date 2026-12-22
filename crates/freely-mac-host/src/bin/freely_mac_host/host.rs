//! The main thread owns every child handle and the durable shell state.
//! IPC readers and shortcut handlers only enqueue events. Reconcile after draining those
//! events so that a cancellation can overtake work that has not been sent yet.
//!
//! Follow launcher and shortcut requests in shell, panel requests in panel,
//! and meeting startup and teardown in session. Each child owns its pending
//! replies, so dropping it cannot deliver them to a replacement process.

mod chatgpt_settings;
mod child;
mod display_share;
mod grok_build_settings;
mod launcher;
mod panel;
mod quartz;
mod run_loop;
mod session;
mod settings;
mod shell;
mod state;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

use chatgpt_settings::ChatGptSetup;
use child::plan_owner::PlanOwnerProcess;
use child::{Helper, Role};
use freely_mac_host::local::{
    application_directory, read_application_preferences, runtime_directory, HiddenIdleProof,
    LocalServer, PanelExit, ProcessExit, Request, DESKTOP_RELEASE,
};
use freely_mac_host::protocol::{
    ChatGptSettingsEvent, GrokBuildSettingsOutput, MeetingShortcut, MeetingStartId, PanelEvent,
    PanelSnapshot, PassiveFocusReport, SessionEvent, SessionSnapshot, SessionStatus,
};
use freely_storage::{DesktopSettingsStore, HotkeyAction, ShortcutBinding};
use grok_build_settings::GrokBuildSetup;
use panel::Panel;
use quartz::{Hotkeys, RecoveryKey, RecoveryMode};
use run_loop::RunLoopWake;
use session::{empty_snapshot, PendingStart, Session};
use settings::{desktop_shortcuts, load_desktop_shortcuts, PanelWrites};
use state::{DisplayShare, ShellState};
use std::io;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

const HIDE_TIMEOUT: Duration = Duration::from_secs(2);
const HELPER_RETRY: Duration = Duration::from_millis(50);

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
    fn send(&self, event: Event) -> Result<(), ()> {
        self.events.send(event).map_err(|_| ())?;
        self.wake.signal();
        Ok(())
    }
}

/// Requests that can arrive before a panel exists. Clear them as one unit
/// on Hide or unexpected panel exit. The panel owns revision-bound replies.
#[derive(Default)]
struct PanelActions {
    focus_question: bool,
    show_answer: bool,
    /// The typed question behind `show_answer`.
    asked: Option<String>,
    confirm_end: bool,
    probe_passive: bool,
}

struct Host {
    helpers: PathBuf,
    runtime: PathBuf,
    events: EventSender,
    hotkeys: Hotkeys,
    shell: ShellState,
    desktop_settings: Option<DesktopSettingsStore>,
    connection_settings_unconfirmed: bool,

    // The visibility revision changes on each Show/Hide transition. A separate
    // UI revision waits for the meeting helper's display-sharing acknowledgement.
    ui_revision: u64,
    share_replies: Vec<(Instant, UnixStream)>,
    revision: u64,
    desired_visible: bool,
    // Keep the choice across panels and meetings until the host exits.
    capture_privacy: bool,
    panel_actions: PanelActions,
    passive: Option<PassiveFocusReport>,
    panel: Option<Panel>,
    panel_exit: Option<PanelExit>,
    panel_snapshot: PanelSnapshot,
    panel_writes: PanelWrites,
    chatgpt_setup: Option<ChatGptSetup>,
    grok_build_setup: Option<GrokBuildSetup>,

    pending_start: Option<PendingStart>,
    session: Option<Session>,
    preview_grok_retirement_unconfirmed: bool,
    plan_startup_until: Option<Instant>,
    plan_launching: Option<[u8; 16]>,
    plan_owner: Option<PlanOwnerProcess>,
    meeting_ready: Option<MeetingStartId>,
    session_exit: Option<ProcessExit>,
    hidden_idle_end_generation: u64,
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
            connection_settings_unconfirmed: false,
            ui_revision: 0,
            share_replies: Vec::new(),
            revision: 0,
            desired_visible: false,
            capture_privacy: false,
            panel_actions: PanelActions::default(),
            passive: None,
            panel: None,
            panel_exit: None,
            panel_snapshot: PanelSnapshot::default(),
            panel_writes: PanelWrites::default(),
            chatgpt_setup: None,
            grok_build_setup: None,
            session: None,
            preview_grok_retirement_unconfirmed: false,
            pending_start: None,
            plan_launching: None,
            plan_owner: None,
            plan_startup_until: None,
            meeting_ready: None,
            session_exit: None,
            hidden_idle_end_generation: 0,
            hidden_idle_attempt: None,
            session_snapshot: empty_snapshot(SessionStatus::Idle),
            session_changed: false,
            quitting: false,
            error: None,
        }
    }

    fn session_executable(&self) -> PathBuf {
        self.helpers
            .join("FreelySession.app/Contents/MacOS/FreelySession")
    }

    fn event(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Request(request, reply) => self.launcher_request(request, reply)?,
            Event::MeetingShortcut(target, shortcut) => self.meeting_shortcut(target, shortcut),
            Event::Hotkey(action) => self.hotkey(action),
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

    fn reconcile(&mut self) -> io::Result<()> {
        self.hotkeys.refresh();
        self.reap()?;
        self.flush_panel_writes();
        self.check_plan_timeout();
        self.refresh_recovery_shortcuts();
        self.reconcile_chatgpt_settings();
        self.reconcile_grok_build_settings();
        self.try_start_session();
        self.refresh_meeting_shortcuts();
        self.reconcile_session();
        self.reconcile_panel();
        self.reply_to_display_share();
        Ok(())
    }

    fn reap(&mut self) -> io::Result<()> {
        self.reap_chatgpt_settings()?;
        self.reap_grok_build_settings()?;
        self.reap_plan_owner();
        self.reap_panel()?;
        self.reap_session()
    }

    fn shutdown_complete(&self) -> io::Result<bool> {
        Ok(self.quitting
            && self.panel.is_none()
            && self.session.is_none()
            && self.chatgpt_setup.is_none()
            && self.plan_owner.is_none()
            && self.plan_launching.is_none()
            && self.grok_build_settings_exited()?)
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
            || self.start_pending()
            || self.quitting
            || (!self.share_replies.is_empty() && self.panel.is_none() && self.session.is_none());
        let now = Instant::now();
        [
            self.panel.as_ref().and_then(Panel::deadline),
            self.session.as_ref().and_then(Session::end_deadline),
            self.chatgpt_setup
                .as_ref()
                .and_then(ChatGptSetup::close_deadline),
            self.grok_build_setup
                .as_ref()
                .and_then(GrokBuildSetup::close_deadline),
            self.share_replies
                .iter()
                .map(|(deadline, _)| *deadline)
                .min(),
            self.plan_startup_until,
            self.hotkeys.next_wake(),
        ]
        .into_iter()
        .flatten()
        .map(|until| until.saturating_duration_since(now))
        .chain(draining.then_some(Duration::from_millis(10)))
        .chain(checking_previous_helper.then_some(HELPER_RETRY))
        .min()
    }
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
    let desktop_settings = DESKTOP_RELEASE.then(|| DesktopSettingsStore::new(&directory));
    let shortcuts = if let Some(store) = &desktop_settings {
        load_desktop_shortcuts(store)
    } else {
        read_application_preferences(&directory).map(|preferences| preferences.shortcuts)
    }
    .unwrap_or_else(|error| {
        eprintln!("Freely shortcuts use defaults: {error}");
        if DESKTOP_RELEASE {
            desktop_shortcuts(ShortcutBinding::defaults())
        } else {
            ShortcutBinding::defaults()
        }
    });
    let (sender, events) = mpsc::channel();
    #[cfg(feature = "desktop-release")]
    run_loop::initialize()?;
    let sender = EventSender {
        events: sender,
        wake: RunLoopWake::install()?,
    };
    let listener = server.listener()?;
    let hotkeys = Hotkeys::new(&shortcuts, shell.hotkeys_enabled(), sender.clone());
    let mut host = Host::new(
        helpers,
        runtime,
        sender.clone(),
        hotkeys,
        shell,
        desktop_settings,
    );
    #[cfg(feature = "desktop-release")]
    {
        // Honor a persisted display-share lock before registering Show/Hide.
        host.refresh_recovery_shortcuts();
        host.hotkeys.set_toggle_enabled(host.shell.toggle_enabled());
    }
    thread::Builder::new()
        .name("freely-launcher".into())
        .spawn(move || launcher::serve(listener, sender))?;
    loop {
        for event in events.try_iter() {
            host.event(event)?;
        }
        host.reconcile()?;
        if host.shutdown_complete()? {
            return Ok(());
        }
        run_loop::wait(host.wait_timeout());
    }
}
