mod accessibility;
mod actions;
mod answer_options;
mod answer_setup;
mod audio_choices;
mod backdrop;
mod capture;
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
mod meeting_context;
mod panel_host;
mod panel_process;
mod presentation;
mod resident_panel;
mod screen_context;
mod session;
mod settings_window;
mod smoke;
mod speech_setup;
#[cfg(test)]
mod surface_fixture;
mod text_field;
mod text_scale;
mod tray;
mod view;

use anyhow::{bail, Context as _, Result};
use capture::{NativeCapture, WinAudioApplication};
use display_share_control::{Command as PrivacyCommand, DisplayShareControl};
use display_share_owner::{DisplayShareOwner, PanelPrivacy};
use freely_app::{
    AnswerControls, AnswerRetry, AnswerSlice, QuickAction, SessionStatusSlice, TranscriptSlice,
};
use freely_core::{AudioSource, GenerationId, SessionPhase, SourceStatus};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::chatgpt_plan::DesktopChatGptPlan;
use freely_desktop::cloud_speech::{cloud_speech_credential_store, open_route};
use freely_desktop::grok_build::DesktopGrokBuild;
use freely_desktop::meeting_export::{format_summary, format_transcript};
use freely_desktop::pending_settings::PendingSettingsWork;
use freely_desktop::updates::{self, UpdateStatus};
use freely_llm::{ChatGptPlanVault, SharedRequestBudget, WindowsChatGptPlanVault};
use freely_platform_win::wasapi_capture::WinAudioDevice;
use freely_platform_win::{
    run_ort_worker, run_ort_worker_with_cropped_actual_mel,
    run_ort_worker_with_cropped_partial_actual_mel, run_ort_worker_without_intra_op_spinning,
    ORT_CROP_ACTUAL_MEL_WORKER_FLAG, ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG,
    ORT_NO_SPINNING_WORKER_FLAG, ORT_WORKER_FLAG,
};
#[cfg(feature = "whisper-local")]
use freely_platform_win::{run_whisper_worker, WHISPER_WORKER_FLAG};
use freely_storage::{
    DesktopLocalSpeechModel, DesktopSettings, DesktopSettingsStore, DisplayShareStore,
    InterfaceLanguage, PreferencesError, SystemAudioScope, WindowsPanelPosition,
};
use freely_stt::ModelInstallError;
use gpui::{
    point, prelude::*, px, size, AnyWindowHandle, Application, Bounds, Context, Entity, Pixels,
    ScrollHandle, Size, Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use meeting_context::{MeetingContext, MeetingContextDraft};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use session::cloud_consent::SpeechStart;
use session::{model_bytes, prepare_models, LocalModelPreparation, Meeting, MeetingAnswers};
use speech_setup::{SpeechConsent, SpeechSetup};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use text_field::{SubmitQuestion, TextField};
use tokio::runtime::{Builder, Handle};
use tokio::time::Instant;
use uuid::Uuid;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, ShowWindowAsync, MB_ICONERROR, MB_OK, SW_RESTORE,
};

const PANEL_SIZE: Size<Pixels> = size(px(520.0), px(360.0));
const COMPACT_SIZE: Size<Pixels> = size(px(480.0), px(108.0));
const MIN_WIDTH: Pixels = px(360.0);
const MIN_PANEL_HEIGHT: Pixels = px(280.0);

pub fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let result = match args.next() {
        None => resident_panel::launch(),
        Some(flag) if flag == "--smoke-test" => (|| {
            let output = PathBuf::from(args.next().context("missing smoke result path")?);
            if args.next().is_some() || !output.is_absolute() || output.file_name().is_none() {
                bail!("--smoke-test requires exactly one absolute result path");
            }
            let _deadline = smoke::start_deadline()?;
            run_direct_smoke(output)
        })(),
        Some(flag) if flag == panel_host::HOSTED_SMOKE_FLAG => panel_host::run_host(args),
        Some(flag) if flag == panel_process::HOSTED_SMOKE_CHILD_FLAG => panel_host::run_child(args),
        Some(flag) if flag == session::isolated::CHILD_FLAG => session::isolated::run_child(args),
        Some(flag) if flag == resident_panel::RESIDENT_FLAG => {
            resident_panel::run_owner(args.next())
        }
        Some(flag) if flag == panel_process::RESIDENT_CHILD_FLAG => {
            match resident_panel::run_child(args) {
                Ok(true) => return ExitCode::from(resident_panel::RETIRED_EXIT_CODE),
                Ok(false) => Ok(()),
                Err(error) => Err(error),
            }
        }
        Some(flag) if flag == "--speech-soak" => crate::speech_soak::run(args),
        Some(flag) if flag == "--hidden-idle-audit" => hidden_idle::run(args),
        Some(flag)
            if flag == ORT_WORKER_FLAG
                || flag == ORT_NO_SPINNING_WORKER_FLAG
                || flag == ORT_CROP_ACTUAL_MEL_WORKER_FLAG
                || flag == ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG =>
        {
            let mut run = || {
                let root = PathBuf::from(args.next().context("missing speech model path")?);
                if args.next().is_some() || !root.is_absolute() {
                    bail!("local speech worker requires exactly one absolute model directory");
                }
                match flag.to_str() {
                    Some(ORT_NO_SPINNING_WORKER_FLAG) => {
                        run_ort_worker_without_intra_op_spinning(root)
                    }
                    Some(ORT_CROP_ACTUAL_MEL_WORKER_FLAG) => {
                        run_ort_worker_with_cropped_actual_mel(root)
                    }
                    Some(ORT_CROP_PARTIAL_ACTUAL_MEL_WORKER_FLAG) => {
                        run_ort_worker_with_cropped_partial_actual_mel(root)
                    }
                    _ => run_ort_worker(root),
                }
                .context("running local speech worker")
            };
            run()
        }
        #[cfg(feature = "whisper-local")]
        Some(flag) if flag == WHISPER_WORKER_FLAG => (|| {
            let root = PathBuf::from(args.next().context("missing Whisper model root")?);
            let model = args
                .next()
                .context("missing bundled Whisper model ID")?
                .into_string()
                .map_err(|_| anyhow::anyhow!("Whisper model ID must be UTF-8"))?;
            let language = args
                .next()
                .map(|value| {
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Whisper language must be UTF-8"))
                })
                .transpose()?;
            if args.next().is_some() || !root.is_absolute() {
                bail!("Whisper worker requires an absolute model root, a bundled model ID, and an optional language");
            }
            run_whisper_worker(root, &model, language.as_deref()).context("running Whisper worker")
        })(),
        Some(flag) if flag == "--clear-desktop-data" => data_cleanup::run(args.next()),
        Some(flag) if flag == "--display-share-status" => {
            headless_privacy_command(PrivacyCommand::Status, args.next())
        }
        Some(flag) if flag == "--end-display-share" => {
            headless_privacy_command(PrivacyCommand::Unlock, args.next())
        }
        Some(flag) if flag == "--show" => {
            headless_privacy_command(PrivacyCommand::Show, args.next())
        }
        Some(_) => Err(anyhow::anyhow!("unrecognized startup argument")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn show_startup_error(error: &anyhow::Error) {
    let message: Vec<u16> = format!("Freely could not open.\n\n{error:#}\0")
        .encode_utf16()
        .collect();
    // MessageBoxW uses both null-terminated strings only for the duration of the call.
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            w!("Freely"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn run_direct_smoke(output: PathBuf) -> Result<()> {
    let directory = DesktopSettingsStore::default_directory()?;
    let owner = DisplayShareStore::open(&directory)?;
    if owner.mode().is_hidden() {
        bail!("Display sharing prevents the visible Windows smoke test");
    }
    run(Some(output), &directory, PanelOwner::Local(owner)).map(|_| ())
}

fn headless_privacy_command(
    command: PrivacyCommand,
    extra: Option<std::ffi::OsString>,
) -> Result<()> {
    if extra.is_some() {
        bail!("Unexpected display sharing command argument");
    }
    let directory = DesktopSettingsStore::default_directory()?;
    match DisplayShareStore::open(&directory) {
        Ok(mut owner) => {
            if matches!(command, PrivacyCommand::Show) {
                return resident_panel::show_after_unlock(&directory, owner);
            }
            display_share_owner::report_reply(display_share_owner::without_owner(
                command, &mut owner,
            ))
        }
        Err(PreferencesError::SettingsInUse) => {
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let reply = runtime.block_on(display_share_control::request(&directory, command))?;
            display_share_owner::report_reply(reply)
        }
        Err(error) => Err(error.into()),
    }
}

enum PanelOwner {
    Local(DisplayShareStore),
    HostedSmoke(panel_host::HostedSmokeControl),
    Resident(resident_panel::PanelStartup),
}

fn run_hosted_smoke(output: PathBuf, host: panel_host::HostedSmokeControl) -> Result<()> {
    let directory = DesktopSettingsStore::default_directory()?;
    run(Some(output), &directory, PanelOwner::HostedSmoke(host)).map(|_| ())
}

fn run_resident_panel(
    directory: &Path,
    startup: resident_panel::PanelStartup,
) -> Result<Option<display_share_control::HiddenIdleStatus>> {
    run(None, directory, PanelOwner::Resident(startup))
}

fn run(
    smoke_output: Option<PathBuf>,
    directory: &Path,
    owner: PanelOwner,
) -> Result<Option<display_share_control::HiddenIdleStatus>> {
    let is_smoke = smoke_output.is_some();
    let resident = matches!(&owner, PanelOwner::Resident(_));
    let visible = match &owner {
        PanelOwner::Local(owner) => !owner.mode().is_hidden(),
        PanelOwner::HostedSmoke(_) => true,
        PanelOwner::Resident(startup) => !startup.state.mode().is_hidden(),
    };
    freely_platform_win::screen_capture::set_screen_captures_blocked(!visible || resident);
    let runtime = if is_smoke {
        None
    } else {
        Some(
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
        )
    };
    let pending_settings = PendingSettingsWork::default();
    let desktop = runtime
        .as_ref()
        .map(|runtime| Desktop::load(runtime.handle().clone(), pending_settings.clone()))
        .transpose()
        .inspect_err(|error| {
            if visible && !is_smoke && !resident {
                show_startup_error(error);
            }
        })?;
    close_trace::mark("panel-desktop-loaded");
    // Keep the owner lease alive through window and runtime teardown.
    let retired = Rc::new(Cell::new(None));
    let mut bootstrap = None;
    let privacy;
    let (control, requests, smoke_owner, hosted_smoke) = match (owner, &runtime) {
        (PanelOwner::Local(owner), Some(runtime)) => {
            let (control, requests) =
                DisplayShareControl::bind(directory, owner, runtime.handle())?;
            let control = Rc::new(RefCell::new(control));
            privacy = Some(PanelPrivacy::Local(Rc::clone(&control)));
            (Some(control), Some(requests), None, None)
        }
        (PanelOwner::Local(owner), None) => {
            privacy = None;
            (None, None, Some(owner), None)
        }
        (PanelOwner::HostedSmoke(host), None) => {
            privacy = None;
            (None, None, None, Some(host))
        }
        (PanelOwner::Resident(startup), Some(_)) => {
            privacy = Some(PanelPrivacy::Resident {
                state: startup.state,
                shortcuts_available: startup.shortcuts_available,
                retired: Rc::clone(&retired),
                owner_connected: startup.owner_connected,
            });
            bootstrap = Some((startup.ready, startup.permit));
            (None, Some(startup.requests), None, None)
        }
        (PanelOwner::HostedSmoke(_), Some(_)) => {
            bail!("hosted Windows smoke cannot start a Desktop session")
        }
        (PanelOwner::Resident(_), None) => {
            bail!("resident Windows panel requires Desktop settings")
        }
    };
    let (recovery, keys) = if is_smoke || resident {
        (None, None)
    } else {
        display_share_owner::recovery_hotkeys()
    };
    let outcome = Rc::new(RefCell::new(None));
    let launch_outcome = Rc::clone(&outcome);
    Application::new().run(move |cx| {
        if close_trace::is_active() {
            cx.on_app_quit(|_| {
                close_trace::mark("gpui-app-quit");
                std::future::ready(())
            })
            .detach();
        }
        let text_scale_changes = if is_smoke {
            None
        } else {
            text_scale::initialize(cx)
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None, PANEL_SIZE, cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Freely".into()),
                ..Default::default()
            }),
            window_min_size: Some(size(MIN_WIDTH, COMPACT_SIZE.height)),
            show: false,
            focus: false,
            ..Default::default()
        };
        let handle = match cx.open_window(options, |window, cx| {
            let handle = Window::window_handle(window);
            let (position_events, positions) = tokio::sync::mpsc::channel(8);
            let privacy = privacy.map(|privacy| {
                DisplayShareOwner::attach(window, privacy, recovery, position_events)
            });
            let view = cx.new(|cx| SetupWindow::new(desktop, handle, privacy, cx));
            view.update(cx, |view, cx| {
                if close_trace::is_active() {
                    cx.on_release(|_, _| close_trace::mark("gpui-root-releasing"))
                        .detach();
                }
                display_share_owner::listen(requests, keys, cx);
                contrast::observe(window, cx);
                compact_position::observe(window, cx, positions);
                view.translucent_backdrop = backdrop::supports_translucency(window);
                view.accessibility = accessibility::Bridge::attach(window, cx);
                if let Some(events) = view
                    .display_share
                    .as_ref()
                    .and_then(DisplayShareOwner::attach_tray)
                {
                    tray::listen(events, cx);
                }
            });
            let weak = view.downgrade();
            // GPUI can release the root view during WM_DESTROY. Its native
            // callback still owns the adapter when AccessKit receives WM_NCDESTROY.
            let native_accessibility = view.read(cx).accessibility.clone();
            window.on_window_should_close(cx, move |window, cx| {
                let _keep_accessibility = &native_accessibility;
                // GPUI queues native window destruction after removing a window.
                // Keep its message loop running so that destruction can complete.
                let weak = weak.clone();
                close_trace::mark("gpui-close-queued-removal");
                window
                    .spawn(cx, async move |cx| {
                        let tray = cx
                            .update(|_, cx| weak.update(cx, |view, _| view.tray()).ok().flatten())
                            .ok()
                            .flatten();
                        if let Some(tray) = tray.filter(|tray| tray.menu_open()) {
                            tray.dismiss_menu();
                            let deadline = std::time::Instant::now() + Duration::from_secs(1);
                            while tray.menu_open() {
                                if std::time::Instant::now() >= deadline {
                                    return;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(15))
                                    .await;
                            }
                        }
                        let _ = cx.update(|window, cx| {
                            close_trace::mark("gpui-close-decision-entered");
                            let allowed = weak
                                .update(cx, |view, cx| view.may_close(window, cx))
                                .unwrap_or(true);
                            if allowed {
                                close_trace::mark("gpui-close-removing-window");
                                window.remove_window();
                            } else {
                                close_trace::mark("gpui-close-vetoed");
                            }
                        });
                        close_trace::mark("gpui-close-task-returned");
                    })
                    .detach();
                false
            });
            view
        }) {
            Ok(handle) => handle,
            Err(error) => {
                *launch_outcome.borrow_mut() =
                    Some(Err(error.context("opening the Freely window")));
                cx.quit();
                return;
            }
        };
        close_trace::mark("panel-window-opened");
        if let Some(changes) = text_scale_changes {
            text_scale::observe(handle, changes, cx);
        }
        if !handle
            .read(cx)
            .is_ok_and(|view| view.accessibility.is_some())
        {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            *launch_outcome.borrow_mut() = Some(Err(anyhow::anyhow!(
                "Could not install Windows UI Automation"
            )));
            cx.quit();
            return;
        }
        if (!visible || resident)
            && !handle.read(cx).is_ok_and(|view| {
                view.display_share
                    .as_ref()
                    .is_some_and(DisplayShareOwner::has_guard)
            })
        {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            *launch_outcome.borrow_mut() = Some(Err(anyhow::anyhow!(
                "Could not install the hidden Windows reveal guard"
            )));
            cx.quit();
            return;
        }
        if let Some((ready, permit)) = bootstrap {
            if ready.send(()).is_err() {
                *launch_outcome.borrow_mut() = Some(Err(anyhow::anyhow!(
                    "The resident Windows owner closed before bootstrap"
                )));
                cx.quit();
                return;
            }
            close_trace::mark("panel-ui-ready");
            let launch_outcome = Rc::clone(&launch_outcome);
            cx.spawn(async move |cx| {
                if permit.await.is_err() {
                    *launch_outcome.borrow_mut() = Some(Err(anyhow::anyhow!(
                        "The resident Windows owner did not authorize the panel"
                    )));
                    let _ = cx.update(|cx| cx.quit());
                    return;
                }
                if visible {
                    let _ = handle.update(cx, |view, window, _| {
                        if let Some(owner) = &view.display_share {
                            owner.enable_bootstrap_visibility();
                        }
                        freely_platform_win::screen_capture::set_screen_captures_blocked(false);
                        window.activate_window();
                        window.refresh();
                        close_trace::mark("panel-window-activation-requested");
                    });
                }
            })
            .detach();
        } else if visible && !is_smoke {
            let _ = handle.update(cx, |_, window, _| {
                window.activate_window();
                window.refresh();
            });
        }
        if let Some(output) = smoke_output {
            cx.spawn(async move |cx| {
                let result = match smoke::run(handle, cx, &output).await {
                    Ok(()) => match hosted_smoke {
                        Some(host) => host.authorize_retirement().await,
                        None => Ok(()),
                    },
                    Err(error) => Err(error),
                };
                *launch_outcome.borrow_mut() = Some(result);
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
    close_trace::mark("gpui-loop-returned");
    if let Some(runtime) = runtime {
        // Account operations may outlive the editor that initiated them.
        // Keep the profile owner's lease until their durable work settles.
        runtime.block_on(pending_settings.settle());
        runtime.shutdown_timeout(Duration::from_secs(2));
    }
    let result = match outcome.take() {
        Some(result) => result,
        None if is_smoke => Err(anyhow::anyhow!("window closed before smoke verification")),
        None => Ok(()),
    };
    if !is_smoke
        && control
            .as_ref()
            .is_some_and(|control| !control.borrow().store().mode().is_hidden())
    {
        if let Err(error) = &result {
            show_startup_error(error);
        }
    }
    drop(smoke_owner);
    result.map(|()| retired.get())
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
    cloud_speech_active: bool,
    cloud_speech_revoked: bool,
    cloud_speech_revocation_pending: bool,
    has_answers: bool,
    transcription_only: bool,
    hotkey: Option<hotkey::HintHotkey>,
    hotkey_chord: Option<freely_storage::ShortcutChord>,
    hotkey_issue: Option<hotkey::HintShortcutIssue>,
    question: Option<QuestionComposer>,
    expanded: bool,
    compact_text_scale_before_show: Option<f32>,
    panel_scroll: ScrollHandle,
    confirm_end: bool,
    end_dialog_generation: u64,
    saving: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceAction {
    Pause,
    Resume,
    Retry,
}

impl SourceAction {
    fn available(status: &SessionStatusSlice, source: AudioSource) -> Option<Self> {
        if status.system_paused || status.cloud_speech_revoked {
            return None;
        }
        match (status.phase, status.sources.get(&source)?) {
            (SessionPhase::Running | SessionPhase::Recovering, SourceStatus::Running) => {
                Some(Self::Pause)
            }
            (
                SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused,
                SourceStatus::Paused,
            ) => Some(Self::Resume),
            (SessionPhase::Running | SessionPhase::Recovering, SourceStatus::Failed(_)) => {
                Some(Self::Retry)
            }
            _ => None,
        }
    }
}

impl LiveMeeting {
    fn can_export(&self, kind: MeetingFile) -> bool {
        match kind {
            MeetingFile::Transcript => {
                !self.transcript.segments.is_empty() || !self.transcript.gaps.is_empty()
            }
            MeetingFile::Summary => self.answer.completed_summary().is_some(),
        }
    }

    fn isolated_start_failed(&self, status: &SessionStatusSlice) -> bool {
        self.meeting.is_isolated()
            && status.phase == SessionPhase::Idle
            && status.session_id.is_none()
            && !status.capture_started
            && status.error.is_some()
    }

    fn can_control_answer(&self) -> bool {
        self.has_answers
            && !self.confirm_end
            && !self.saving
            && !self.screen_control.blocks_questions()
    }

    fn answer_action(&self, action: AnswerAction) -> Option<GenerationId> {
        if !self.expanded
            || !self.can_control_answer()
            || self.status.system_paused
            || self.cloud_speech_revocation_pending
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

    fn answer_controls(&self) -> AnswerControls {
        if !self.expanded || !self.can_control_answer() {
            return AnswerControls::default();
        }
        let mut controls = self.answer.controls;
        controls.retry = controls.retry.filter(|retry| {
            !self.answer.presentation.is_pinned()
                && screen_context::active(self.status.phase)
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

    fn is_compact(&self) -> bool {
        !self.expanded && !self.confirm_end
    }

    fn can_jump_to_latest(&self) -> bool {
        self.expanded
            && !self.saving
            && !self.confirm_end
            && (self.transcript_selection.is_some() || self.can_export(MeetingFile::Transcript))
    }

    fn pause_control_phase(&self) -> Option<SessionPhase> {
        (self.expanded
            && !self.confirm_end
            && !self.saving
            && !self.cloud_speech_revoked
            && !self.cloud_speech_revocation_pending
            && matches!(
                self.status.phase,
                SessionPhase::Running | SessionPhase::Paused
            ))
        .then_some(self.status.phase)
    }

    fn can_revoke_cloud_speech(&self) -> bool {
        self.cloud_speech_active && !self.cloud_speech_revocation_pending
    }

    fn source_action(&self, source: AudioSource) -> Option<SourceAction> {
        if !self.expanded
            || self.confirm_end
            || self.saving
            || self.cloud_speech_revoked
            || self.cloud_speech_revocation_pending
            || self.status.session_id.is_none()
        {
            return None;
        }
        SourceAction::available(&self.status, source)
    }

    fn update_answer(&mut self, answer: AnswerSlice, cx: &mut Context<SetupWindow>) {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeetingFile {
    Transcript,
    Summary,
}

struct QuestionComposer {
    input: Entity<TextField>,
    _submit: Subscription,
}

enum AnswerRequest {
    Quick(QuickAction),
    Question(String),
}

struct PreparedPlanStart {
    expected: DesktopSettings,
    answers: MeetingAnswers,
}

struct PendingSpeechStart {
    id: uuid::Uuid,
    consent: SpeechConsent,
    context: MeetingContext,
}

struct PendingPlanStart {
    token: Arc<()>,
    abort: Option<tokio::task::AbortHandle>,
    context: MeetingContext,
    admission: freely_desktop::windows_session::CaptureAdmission,
}

impl Drop for PendingPlanStart {
    fn drop(&mut self) {
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
    }
}

fn same_chatgpt_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    let Some(selection) = expected.chatgpt_answer.as_ref() else {
        return committed.chatgpt_answer.is_none();
    };
    if committed.chatgpt_answer.as_ref() != Some(selection) {
        return false;
    }
    expected
        .chatgpt
        .as_ref()
        .zip(committed.chatgpt.as_ref())
        .is_some_and(|(expected, committed)| {
            expected.host_id() == committed.host_id()
                && expected
                    .account(selection.account_id)
                    .is_some_and(|account| committed.account(selection.account_id) == Some(account))
        })
}

fn same_speech_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    expected.preferences.audio == committed.preferences.audio
        && expected.cloud_speech == committed.cloud_speech
        && (committed.cloud_speech.is_some() || expected.local_speech == committed.local_speech)
}

fn selected_local_speech_model(settings: &DesktopSettings) -> Option<&DesktopLocalSpeechModel> {
    settings
        .cloud_speech
        .is_none()
        .then_some(&settings.local_speech)
}

fn failed_start_before_capture(status: &SessionStatusSlice) -> bool {
    status.session_id.is_some()
        && status.phase == SessionPhase::Recovering
        && !status.capture_started
        && !status.system_paused
        && AudioSource::ALL.iter().all(|source| {
            matches!(
                status.sources.get(source),
                Some(SourceStatus::Stopped | SourceStatus::Failed(_))
            )
        })
        && status
            .sources
            .values()
            .any(|status| matches!(status, SourceStatus::Failed(_)))
}

fn is_current_ready_local_model(
    started_model: &DesktopLocalSpeechModel,
    model: &LocalModelPreparation,
    settings: &DesktopSettings,
    store: &DesktopSettingsStore,
) -> bool {
    selected_local_speech_model(settings) == Some(started_model)
        && model.is_ready_for(started_model)
        && store.read_with_revision().is_ok_and(|(saved, revision)| {
            revision.is_some() && selected_local_speech_model(&saved) == Some(started_model)
        })
}

fn can_choose_whisper_language(settings: &DesktopSettings) -> bool {
    freely_desktop::local_speech::WHISPER_ENGINE_LINKED
        && settings.cloud_speech.is_none()
        && matches!(
            settings.local_speech,
            DesktopLocalSpeechModel::Whisper { .. }
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WhisperLanguageSelection {
    model: DesktopLocalSpeechModel,
    language: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnswerLanguageOwner {
    Meeting(Uuid),
    Settings(gpui::WindowId),
}

fn set_next_answer_language(
    settings: &mut DesktopSettings,
    expected: &str,
    selected: &str,
) -> Result<()> {
    anyhow::ensure!(
        settings.preferences.ai.answer_language == expected,
        "{}",
        match settings.interface_language {
            InterfaceLanguage::English => {
                "The saved answer language changed. Reopen Freely to load it."
            }
            InterfaceLanguage::Russian => {
                "Сохранённый язык ответов изменился. Откройте Freely заново."
            }
        }
    );
    settings.preferences.ai.answer_language = selected.to_owned();
    Ok(())
}

fn set_whisper_language(
    settings: &mut DesktopSettings,
    expected: &WhisperLanguageSelection,
    language: &str,
) -> Result<()> {
    anyhow::ensure!(
        can_choose_whisper_language(settings)
            && settings.local_speech == expected.model
            && settings.preferences.audio.speech_language == expected.language,
        "{}",
        match settings.interface_language {
            InterfaceLanguage::English => {
                "The saved Whisper model or language changed. Reopen Freely to load it."
            }
            InterfaceLanguage::Russian => {
                "Сохранённая модель Whisper или язык изменились. Откройте Freely заново."
            }
        }
    );
    settings.preferences.audio.speech_language = language.to_owned();
    Ok(())
}

fn same_answer_start_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    expected.same_answer_routes(committed)
        && expected.preferences.ai == committed.preferences.ai
        && expected.preferences.selected_profile() == committed.preferences.selected_profile()
}

fn same_grok_build_selection(expected: &DesktopSettings, committed: &DesktopSettings) -> bool {
    expected.grok_build_answer == committed.grok_build_answer
        && (committed.grok_build_answer.is_none()
            || expected.preferences.ai == committed.preferences.ai)
}

#[cfg(test)]
mod local_start_recovery_tests {
    use super::*;
    use freely_core::{AppError, AppErrorCategory, AppErrorDomain};
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

    #[test]
    fn recovery_requires_a_settled_failed_start_without_acknowledged_capture() {
        let failure = SourceStatus::Failed(AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            "Audio could not start.",
            "source_unavailable",
        ));
        let status = SessionStatusSlice {
            session_id: Some(Uuid::new_v4()),
            phase: SessionPhase::Recovering,
            sources: [
                (AudioSource::LocalUser, failure.clone()),
                (AudioSource::SystemAudio, SourceStatus::Stopped),
            ]
            .into(),
            ..Default::default()
        };
        assert!(failed_start_before_capture(&status));
        assert!(!failed_start_before_capture(&SessionStatusSlice {
            capture_started: true,
            ..status.clone()
        }));
        assert!(!failed_start_before_capture(&SessionStatusSlice {
            session_id: None,
            ..status.clone()
        }));
        assert!(!failed_start_before_capture(&SessionStatusSlice {
            phase: SessionPhase::Stopping,
            ..status.clone()
        }));
        let mut unsettled = status;
        unsettled
            .sources
            .insert(AudioSource::SystemAudio, SourceStatus::Preparing);
        assert!(!failed_start_before_capture(&unsettled));
        unsettled.sources.insert(AudioSource::SystemAudio, failure);
        assert!(failed_start_before_capture(&unsettled));
        unsettled.system_paused = true;
        assert!(!failed_start_before_capture(&unsettled));
        unsettled.system_paused = false;
        unsettled.sources.remove(&AudioSource::SystemAudio);
        assert!(!failed_start_before_capture(&unsettled));
    }

    #[test]
    fn recovery_rechecks_only_the_ready_local_model_still_committed_after_end() {
        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let settings = DesktopSettings::default();
        let started = &settings.local_speech;
        let mut model = LocalModelPreparation::new(started.clone(), root.path());
        model.state = ModelState::Ready;
        let is_current = |model: &LocalModelPreparation, settings: &DesktopSettings| {
            is_current_ready_local_model(started, model, settings, &store)
        };

        assert!(!is_current(&model, &settings));
        store.open_writer().unwrap().save(&settings).unwrap();
        assert!(is_current(&model, &settings));

        let mut changed = settings.clone();
        changed.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert!(!is_current(&model, &changed));
        store.open_writer().unwrap().save(&changed).unwrap();
        assert!(!is_current(&model, &settings));

        let mut cloud = settings.clone();
        cloud.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        store.open_writer().unwrap().save(&cloud).unwrap();
        assert!(!is_current(&model, &settings));

        store.open_writer().unwrap().save(&settings).unwrap();
        model.state = ModelState::Checking;
        assert!(!is_current(&model, &settings));
    }
}

#[cfg(test)]
mod plan_start_tests {
    use super::*;
    use freely_storage::{
        ChatGptPendingRegistration, ChatGptPlanAnswerSettings, ChatGptPlanMetadata,
    };
    use uuid::Uuid;

    #[test]
    fn a_meeting_rejects_an_answer_route_policy_or_selected_preset_change() {
        use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, UserProfile};

        let mut expected = DesktopSettings::default();
        expected.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "reviewed-model".into(),
        ));
        let profile = UserProfile::new("Meeting profile");
        expected.preferences.selected_profile_id = Some(profile.id);
        expected.preferences.profiles.push(profile);
        assert!(same_answer_start_selection(&expected, &expected.clone()));

        let mut destination = expected.clone();
        destination.api_answer.as_mut().unwrap().model = "another-model".into();
        assert!(!same_answer_start_selection(&expected, &destination));

        let mut automatic = expected.clone();
        automatic.preferences.ai.automatic_answers = !expected.preferences.ai.automatic_answers;
        assert!(!same_answer_start_selection(&expected, &automatic));

        let mut instructions = expected.clone();
        instructions.preferences.profiles[0].custom_instructions = "Use another scope.".into();
        assert!(!same_answer_start_selection(&expected, &instructions));
    }

    fn plan_settings(host: Uuid, account_id: Uuid, subject: &str) -> DesktopSettings {
        let registration = ChatGptPendingRegistration {
            account_id,
            issued_client_id: "fixture-client".into(),
        };
        let mut metadata = ChatGptPlanMetadata::new(host).unwrap();
        metadata
            .set_pending_registration(registration.clone())
            .unwrap();
        metadata
            .finish_pending_registration(&registration, subject.into())
            .unwrap();
        let mut settings = DesktopSettings::default();
        settings.chatgpt = Some(metadata);
        settings
            .select_chatgpt_answer(Some(ChatGptPlanAnswerSettings {
                account_id,
                model_slug: "exact-plan-model".into(),
            }))
            .unwrap();
        settings
    }

    #[test]
    fn plan_start_rejects_model_identity_and_billing_route_changes() {
        let host = Uuid::new_v4();
        let account = Uuid::new_v4();
        let expected = plan_settings(host, account, "fixture-subject");
        assert!(same_chatgpt_selection(&expected, &expected.clone()));

        let mut changed_model = expected.clone();
        changed_model.chatgpt_answer.as_mut().unwrap().model_slug = "different".into();
        let changed_subject = plan_settings(host, account, "different-subject");
        let changed_installation = plan_settings(Uuid::new_v4(), account, "fixture-subject");
        let changed_account = plan_settings(host, Uuid::new_v4(), "fixture-subject");
        let mut api_route = expected.clone();
        api_route.select_chatgpt_answer(None).unwrap();
        api_route.api_answer = Some(freely_storage::ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::OpenAi,
            "fallback-api-model".into(),
        ));

        for stale in [
            changed_model,
            changed_subject,
            changed_installation,
            changed_account,
            api_route,
        ] {
            assert!(!same_chatgpt_selection(&expected, &stale));
        }
    }

    #[test]
    fn plan_start_pins_the_exact_local_model_for_local_speech_only() {
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

        let parakeet = DesktopSettings::default();
        let mut original = parakeet.clone();
        original.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-large-v3-turbo".into(),
        };
        let mut quantized = original.clone();
        quantized.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-large-v3-turbo-q5_0".into(),
        };

        assert!(same_speech_selection(&original, &original.clone()));
        assert!(!same_speech_selection(&parakeet, &original));
        assert!(!same_speech_selection(&original, &quantized));

        original.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        assert!(!same_speech_selection(&original, &quantized));
        quantized.cloud_speech = original.cloud_speech.clone();
        assert!(same_speech_selection(&original, &quantized));
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn whisper_language_edit_preserves_the_rest_of_the_saved_configuration() {
        use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};

        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let mut writer = store.open_writer().unwrap();
        let model = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        let mut original = DesktopSettings::default();
        original.interface_language = InterfaceLanguage::Russian;
        original.local_speech = model.clone();
        original.preferences.audio.speech_language = "en-US".into();
        original.preferences.ai.answer_language = "French".into();
        original
            .preferences
            .select_meeting_preset(freely_storage::MeetingContextPreset::WorkMeeting)
            .unwrap();
        writer.save(&original).unwrap();

        let selection = WhisperLanguageSelection {
            model,
            language: original.preferences.audio.speech_language.clone(),
        };
        let mut edited = store.read_existing().unwrap();
        set_whisper_language(&mut edited, &selection, "ru").unwrap();
        writer.save(&edited).unwrap();
        let mut expected = original.clone();
        expected.preferences.audio.speech_language = "ru".into();
        assert_eq!(store.read_existing().unwrap(), expected);
        assert!(!same_speech_selection(&original, &edited));

        let mut changed_language = original.clone();
        changed_language.preferences.audio.speech_language = "en".into();
        let mut changed_model = original.clone();
        changed_model.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-large-v3-turbo".into(),
        };
        let mut cloud = original;
        cloud.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        for mut stale in [changed_language, changed_model, cloud] {
            let unchanged = stale.clone();
            assert!(set_whisper_language(&mut stale, &selection, "auto").is_err());
            assert_eq!(stale, unchanged);
        }
    }

    #[test]
    fn next_answer_language_save_changes_only_the_expected_value() {
        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let mut writer = store.open_writer().unwrap();
        let mut original = DesktopSettings::default();
        original.interface_language = InterfaceLanguage::Russian;
        original.preferences.ai.answer_language = "Serbian".into();
        original.preferences.audio.speech_language = "en-US".into();
        original.api_answer = Some(freely_storage::ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::OpenAi,
            "fixture-model".into(),
        ));
        writer.save(&original).unwrap();

        let mut edited = store.read_existing().unwrap();
        assert!(set_next_answer_language(&mut edited, "English", "Russian").is_err());
        assert_eq!(edited, original);
        set_next_answer_language(&mut edited, "Serbian", "Russian").unwrap();
        writer.save(&edited).unwrap();
        original.preferences.ai.answer_language = "Russian".into();
        assert_eq!(store.read_existing().unwrap(), original);
    }

    #[test]
    fn grok_start_requires_the_exact_saved_model_and_ai_preferences() {
        use freely_storage::GrokBuildAnswerSettings;

        let disconnected = DesktopSettings::default();
        let mut expected = disconnected.clone();
        expected
            .select_grok_build_answer(Some(GrokBuildAnswerSettings {
                model: "grok-4.7".into(),
            }))
            .unwrap();
        assert!(same_grok_build_selection(&expected, &expected.clone()));
        assert!(!same_grok_build_selection(&expected, &disconnected));

        let mut changed = expected.clone();
        changed.grok_build_answer.as_mut().unwrap().model = "grok-4.6".into();
        assert!(!same_grok_build_selection(&expected, &changed));

        let mut changed = expected.clone();
        changed.preferences.ai.normal_output_tokens += 1;
        assert!(!same_grok_build_selection(&expected, &changed));
    }
}

struct Desktop {
    settings_store: DesktopSettingsStore,
    settings: DesktopSettings,
    compact_position: Option<WindowsPanelPosition>,
    welcome_language: Option<InterfaceLanguage>,
    runtime: Handle,
    pending_settings: PendingSettingsWork,
    model_root: PathBuf,
    local_model: LocalModelPreparation,
    update_check: UpdateCheck,
    microphones: Vec<WinAudioDevice>,
    applications: Vec<WinAudioApplication>,
    sources_busy: bool,
    error: Option<String>,
    chooser: Option<SourceChooser>,
    meeting: Option<LiveMeeting>,
    owned_session_diagnostics: Option<Arc<session::diagnostics::OwnerDiagnostics>>,
    stopping: bool,
    close_after_stop: Option<AnyWindowHandle>,
}

impl Desktop {
    fn load(runtime: Handle, pending_settings: PendingSettingsWork) -> Result<Self> {
        let directory = DesktopSettingsStore::default_directory()?;
        let model_root = directory.join("Models");
        let settings_store = DesktopSettingsStore::new(directory);
        let (settings, revision) = settings_store.read_with_revision()?;
        let compact_position = settings_store.read_windows_panel_position().ok().flatten();
        // Earlier Windows builds saved configuration without setting onboarding_completed.
        let welcome_language = revision.is_none().then_some(settings.interface_language);
        let local_model = LocalModelPreparation::new(settings.local_speech.clone(), &model_root);
        Ok(Self {
            settings_store,
            settings,
            compact_position,
            welcome_language,
            runtime,
            pending_settings,
            model_root,
            local_model,
            update_check: UpdateCheck::Idle,
            microphones: Vec::new(),
            applications: Vec::new(),
            sources_busy: false,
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

    fn has_answer_provider(&self) -> bool {
        self.settings.local_answer.is_some()
            || self.settings.api_answer.is_some()
            || self.settings.custom_answer.is_some()
            || self.settings.chatgpt_answer.is_some()
            || self.settings.grok_build_answer.is_some()
    }

    fn can_start(&self) -> bool {
        (self.settings.cloud_speech.is_some()
            || self.local_model.is_ready_for(&self.settings.local_speech))
            && self.meeting.is_none()
            && !self.stopping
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
        if setup.welcome_language().is_none() {
            setup.prepare_model(false, cx);
            setup.reload_sources(cx);
        }
        setup
    }

    fn welcome_language(&self) -> Option<InterfaceLanguage> {
        self.desktop.as_ref()?.welcome_language
    }

    fn set_welcome_language(&mut self, language: InterfaceLanguage, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(language_setting) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.welcome_language.as_mut())
        {
            *language_setting = language;
            cx.notify();
        }
    }

    fn finish_welcome(&mut self, connect_ai: bool, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(language) = desktop.welcome_language else {
            return;
        };
        let language_changed = language != desktop.settings.interface_language;
        if let Err(error) = desktop.edit_settings(|settings| {
            if language_changed {
                settings.interface_language = language;
            }
            settings.preferences.onboarding_completed = true;
        }) {
            desktop.error = Some(error.to_string());
            cx.notify();
            return;
        }
        desktop.welcome_language = None;
        desktop.error = None;
        if connect_ai {
            self.open_answers(cx);
        }
        self.prepare_model(false, cx);
        self.reload_sources(cx);
        cx.notify();
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| {
            desktop.meeting.is_none()
                && !desktop.stopping
                && !matches!(desktop.update_check, UpdateCheck::Checking)
        }) else {
            return;
        };
        desktop.update_check = UpdateCheck::Checking;
        let check = desktop.runtime.spawn(updates::check());
        cx.spawn(async move |this, cx| {
            let result = match check.await {
                Ok(Ok(status)) => UpdateCheck::Checked(status),
                _ => UpdateCheck::Failed,
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(desktop) = this.desktop.as_mut() {
                    desktop.update_check = result;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.display_ui_hidden() || self.diagnostic_export.busy() {
            return false;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return true;
        };
        if desktop
            .meeting
            .as_ref()
            .is_some_and(|meeting| meeting.screen_control.picking())
        {
            return false;
        }
        if desktop.stopping || desktop.meeting.is_some() {
            desktop.close_after_stop = Some(Window::window_handle(window));
            self.offer_end(window, cx);
            return false;
        }
        self.close_speech_setup(cx);
        // Cancel browser waiting before draining any in-flight durable save.
        self.discard_chatgpt_settings(cx);
        self.close_settings(cx);
        if let Some(tray) = self.tray() {
            tray.block();
        }
        true
    }

    fn choose_local_model(&mut self, selection: DesktopLocalSpeechModel, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.answer_setup.is_some()
            || self.speech_setup.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.meeting.is_some() || desktop.stopping || desktop.settings.cloud_speech.is_some()
        {
            return;
        }
        if desktop.settings.local_speech != selection {
            let chosen = LocalModelPreparation::new(selection.clone(), &desktop.model_root);
            // The catalog only exposes linked, bundled variants. Recheck at the action
            // boundary before replacing the saved selection.
            if chosen.installation.is_none() {
                desktop.error = Some("The selected local speech model is unavailable.".into());
                cx.notify();
                return;
            }
            if let Err(error) = desktop.edit_settings(|settings| settings.local_speech = selection)
            {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
            desktop.local_model = chosen;
        }
        self.local_model_options_open = false;
        desktop.error = None;
        if desktop
            .local_model
            .is_ready_for(&desktop.settings.local_speech)
        {
            cx.notify();
            return;
        }
        self.prepare_model(false, cx);
    }

    fn choose_whisper_language(
        &mut self,
        language: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_accepts_control(window)
            || !self
                .settings_for_window(window)
                .is_some_and(|settings| settings.section == settings_window::Section::Audio)
            || !self.settings_chrome_visible()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.meeting.is_some()
            || desktop.stopping
            || !can_choose_whisper_language(&desktop.settings)
        {
            return;
        }
        let expected = WhisperLanguageSelection {
            model: desktop.settings.local_speech.clone(),
            language: desktop.settings.preferences.audio.speech_language.clone(),
        };
        desktop.error = desktop
            .edit_settings_checked(|settings| set_whisper_language(settings, &expected, language))
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    fn toggle_local_model_options(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        self.local_model_options_open = !self.local_model_options_open;
        cx.notify();
    }

    fn prepare_model(&mut self, download: bool, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.settings.cloud_speech.is_some() || desktop.meeting.is_some() || desktop.stopping
        {
            return;
        }
        desktop.sync_local_model();
        let model = &mut desktop.local_model;
        let Some(installation) = model
            .installation
            .clone()
            .filter(|_| model.cancel.is_none())
        else {
            cx.notify();
            return;
        };
        model.state = if download {
            ModelState::Downloading
        } else {
            ModelState::Checking
        };
        let cancel = Arc::<AtomicBool>::default();
        model.cancel = Some(cancel.clone());
        let job = desktop
            .runtime
            .spawn(prepare_models(installation, cancel.clone(), download));
        cx.spawn(async move |this, cx| {
            while download && !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Some(desktop) = this.desktop.as_ref() else {
                            return false;
                        };
                        if !desktop.local_model.owns_check(&cancel) {
                            return false;
                        }
                        if desktop.local_model.selection != desktop.settings.local_speech {
                            cancel.store(true, Ordering::Release);
                        } else {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(desktop) = this.desktop.as_mut() {
                    let model = &mut desktop.local_model;
                    if !model.owns_check(&cancel) {
                        return;
                    }
                    model.cancel = None;
                    if model.selection != desktop.settings.local_speech {
                        return;
                    }
                    model.state = match result {
                        Ok(Ok(())) => ModelState::Ready,
                        Ok(Err(ModelInstallError::NotInstalled | ModelInstallError::Cancelled)) => {
                            ModelState::DownloadNeeded
                        }
                        Ok(Err(error)) => ModelState::Failed(error.to_string()),
                        Err(error) => ModelState::Failed(error.to_string()),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_model(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.local_model.cancel.as_ref())
        {
            cancel.store(true, Ordering::Release);
            cx.notify();
        }
    }

    fn reload_sources(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.sources_busy {
            return;
        }
        desktop.sources_busy = true;
        let task = desktop.runtime.spawn(async {
            tokio::join!(capture::list_microphones(), capture::list_applications())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(desktop) = this.desktop.as_mut() else {
                    return;
                };
                desktop.sources_busy = false;
                match result {
                    Ok((microphones, applications)) => {
                        desktop.error = microphones
                            .as_ref()
                            .err()
                            .or_else(|| applications.as_ref().err())
                            .map(ToString::to_string);
                        desktop.microphones = microphones.unwrap_or_default();
                        desktop.applications = applications.unwrap_or_default();
                    }
                    Err(error) => desktop.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn edit_settings(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut DesktopSettings)) {
        self.cancel_pending_plan_start(cx);
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.meeting.is_none() && !desktop.stopping {
            desktop.error = desktop
                .edit_settings(edit)
                .err()
                .map(|error| error.to_string());
            desktop.chooser = None;
            cx.notify();
        }
    }

    fn meeting_for_next_preferences(&self) -> Option<(&Desktop, &LiveMeeting)> {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.settings_window.is_some()
            || self.context_settings.is_some()
            || self.hint_shortcut_editor.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
        {
            return None;
        }
        let desktop = self.desktop.as_ref().filter(|desktop| !desktop.stopping)?;
        let live = desktop.meeting.as_ref()?;
        if live.is_compact()
            || live.confirm_end
            || !matches!(
                live.status.phase,
                SessionPhase::Running | SessionPhase::Paused | SessionPhase::Recovering
            )
        {
            return None;
        }
        Some((desktop, live))
    }

    fn next_answer_language(&self) -> Option<(Uuid, &str)> {
        let (desktop, live) = self.meeting_for_next_preferences()?;
        Some((
            live.status.session_id?,
            &desktop.settings.preferences.ai.answer_language,
        ))
    }

    fn next_whisper_language(&self) -> Option<(Uuid, &DesktopLocalSpeechModel, &str)> {
        let (desktop, live) = self.meeting_for_next_preferences()?;
        let model = live.local_speech_model.as_ref()?;
        if self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || !desktop.pending_settings.is_idle()
            || !can_choose_whisper_language(&desktop.settings)
            || model != &desktop.settings.local_speech
        {
            return None;
        }
        Some((
            live.status.session_id?,
            model,
            &desktop.settings.preferences.audio.speech_language,
        ))
    }

    fn choose_next_whisper_language(
        &mut self,
        session: Uuid,
        expected: &WhisperLanguageSelection,
        selected: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.primary_window(window)
            || !window.is_window_active()
            || self.next_whisper_language()
                != Some((session, &expected.model, expected.language.as_str()))
            || selected == expected.language
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        desktop.error = desktop
            .edit_settings_checked(|settings| set_whisper_language(settings, expected, selected))
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    fn settings_answer_language(&self, settings: &settings_window::SettingsWindow) -> Option<&str> {
        if settings.section != settings_window::Section::Answers || !self.can_open_settings() {
            return None;
        }
        let desktop = self.desktop.as_ref()?;
        Some(desktop.settings.preferences.ai.answer_language.as_str())
    }

    fn choose_answer_language(
        &mut self,
        owner: AnswerLanguageOwner,
        expected: &str,
        selected: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let current = match owner {
            AnswerLanguageOwner::Meeting(session) if self.primary_window(window) => self
                .next_answer_language()
                .filter(|(current, _)| *current == session)
                .map(|(_, language)| language),
            AnswerLanguageOwner::Settings(id) if window.is_window_active() => self
                .settings_for_window(window)
                .filter(|settings| settings.handle.window_id() == id)
                .and_then(|settings| self.settings_answer_language(settings)),
            _ => None,
        };
        if current != Some(expected) || selected == expected {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        desktop.error = desktop
            .edit_settings_checked(|settings| {
                set_next_answer_language(settings, expected, selected)
            })
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    fn toggle_chooser(&mut self, chooser: SourceChooser, cx: &mut Context<Self>) {
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.chooser = (desktop.chooser != Some(chooser)).then_some(chooser);
            cx.notify();
        }
    }

    fn choose_microphone(&mut self, enabled: bool, id: Option<String>, cx: &mut Context<Self>) {
        self.edit_settings(cx, |settings| {
            settings.preferences.audio.microphone_enabled = enabled;
            settings.preferences.audio.microphone_device_uid = id;
        });
    }

    fn choose_system(&mut self, app: Option<String>, all_audio: bool, cx: &mut Context<Self>) {
        self.edit_settings(cx, |settings| {
            let audio = &mut settings.preferences.audio;
            audio.system_audio_enabled = all_audio || app.is_some();
            audio.system_scope = if all_audio {
                SystemAudioScope::AllSystemAudio
            } else {
                SystemAudioScope::Application
            };
            audio.application_bundle_id = app;
        });
    }

    fn toggle_transcription_only(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.primary_window(window)
            && self.can_open_settings()
            && self.settings_window.is_none()
            && self.actions.is_none()
            && (self.transcription_only
                || self
                    .desktop
                    .as_ref()
                    .is_some_and(Desktop::has_answer_provider))
        {
            self.transcription_only = !self.transcription_only;
            cx.notify();
        }
    }

    fn start_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.settings_window.is_some()
            || self.speech_consent.is_some()
            || self.native_dialog_open()
        {
            return;
        }
        let Some(context) = self.meeting_context_draft.as_ref().map_or_else(
            || Some(MeetingContext::default()),
            |draft| draft.snapshot(cx),
        ) else {
            if let Some(desktop) = self.desktop.as_mut() {
                let message = match desktop.settings.interface_language {
                    InterfaceLanguage::English => {
                        "Finish entering the meeting context before starting."
                    }
                    InterfaceLanguage::Russian => {
                        "Завершите ввод контекста встречи перед запуском."
                    }
                };
                desktop.error = Some(message.into());
                cx.notify();
            }
            return;
        };
        self.start_confirmed_meeting(None, None, context, window, cx);
    }

    fn cancel_speech_consent(&mut self, cx: &mut Context<Self>) {
        self.speech_consent = None;
        cx.notify();
    }

    fn confirm_speech_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_dialog_open() {
            return;
        }
        if let Some(PendingSpeechStart {
            consent, context, ..
        }) = self.speech_consent.take()
        {
            self.start_confirmed_meeting(Some(consent), None, context, window, cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_pending_plan_start(&mut self, cx: &mut Context<Self>) {
        if self.pending_plan_start.take().is_some() {
            cx.notify();
        }
    }

    fn begin_plan_start(
        &mut self,
        runtime: &Handle,
        directory: PathBuf,
        expected: DesktopSettings,
        consent: Option<SpeechConsent>,
        context: MeetingContext,
        cx: &mut Context<Self>,
    ) {
        // A ChatGPT renewal may be updating durable credentials. Grok's start
        // only checks the installed client's catalog and can be aborted.
        let abortable = expected.grok_build_answer.is_some();
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let admission = match freely_desktop::windows_session::Meeting::prepare_capture() {
            Ok(admission) => admission,
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let pending_settings = desktop.pending_settings.clone();
        let durable_work = (!abortable).then(|| pending_settings.track());
        let pending = Arc::new(());
        let job = runtime.spawn(async move {
            let _durable_work = durable_work;
            let budget = Arc::<SharedRequestBudget>::default();
            let answers = if let Some(selection) = expected.grok_build_answer.as_ref() {
                let client = DesktopGrokBuild::installed(directory)?;
                let provider = client
                    .bind_selected_provider_with_preferences(
                        selection,
                        &expected.preferences.ai,
                        budget.clone(),
                    )
                    .await?;
                MeetingAnswers::GrokBuild {
                    provider: Arc::new(provider),
                    budget,
                }
            } else {
                let selection = expected
                    .chatgpt_answer
                    .as_ref()
                    .context("Missing ChatGPT plan selection")?;
                let store = DesktopSettingsStore::new(directory.clone());
                let vault = Arc::new(move |account| {
                    WindowsChatGptPlanVault::open(&directory, account)
                        .map(|vault| Box::new(vault) as Box<dyn ChatGptPlanVault>)
                });
                let actor = DesktopChatGptPlan::new(store, vault)?;
                let session = actor
                    .bind_selected_session(selection, budget.clone())
                    .await?
                    .with_pending_settings(pending_settings);
                MeetingAnswers::ChatGpt { session, budget }
            };
            Ok::<_, anyhow::Error>(PreparedPlanStart { expected, answers })
        });
        self.pending_plan_start = Some(PendingPlanStart {
            token: pending.clone(),
            abort: abortable.then(|| job.abort_handle()),
            context,
            admission,
        });
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .context("The answer connection check stopped unexpectedly.")
                .and_then(|result| result);
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let Some(mut active) = this
                        .pending_plan_start
                        .take_if(|active| Arc::ptr_eq(&active.token, &pending))
                    else {
                        return;
                    };
                    match result.and_then(|prepared| {
                        active.admission.check()?;
                        Ok(prepared)
                    }) {
                        Ok(prepared) => this.start_confirmed_meeting(
                            consent,
                            Some(prepared),
                            std::mem::take(&mut active.context),
                            window,
                            cx,
                        ),
                        Err(error) => {
                            if let Some(desktop) = this.desktop.as_mut() {
                                desktop.error = Some(error.to_string());
                            }
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn start_confirmed_meeting(
        &mut self,
        consent: Option<SpeechConsent>,
        prepared_plan: Option<PreparedPlanStart>,
        context: MeetingContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden()
            || self.hint_shortcut_editor.is_some()
            || self.native_dialog_open()
        {
            return;
        }
        if self.answer_setup.is_some()
            || self.speech_setup.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.pending_plan_start.is_some()
            || self.context_settings.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop.welcome_language.is_some() || desktop.meeting.is_some() || desktop.stopping {
            return;
        }
        // Hold the settings owner lock while comparing the displayed scope and loading
        // the exact credential. A concurrent key rotation cannot replace this choice.
        let settings_lock = match desktop.settings_store.open_writer() {
            Ok(lock) => lock,
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let isolated_requested = session::isolated::requested();
        let (selected, settings_revision) = match desktop.settings_store.read_with_revision() {
            Ok((settings, Some(revision))) => (settings, revision),
            Ok((defaults, None)) => {
                drop(settings_lock);
                let language = desktop.settings.interface_language;
                desktop.settings = defaults;
                desktop.welcome_language = Some(language);
                desktop.chooser = None;
                desktop.sync_local_model();
                desktop.error = Some(
                    match language {
                        InterfaceLanguage::English => {
                            "Saved meeting settings are missing. Set up Freely again before starting."
                        }
                        InterfaceLanguage::Russian => {
                            "Сохранённые настройки встречи не найдены. Настройте Freely заново перед запуском."
                        }
                    }
                    .into(),
                );
                cx.notify();
                return;
            }
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let expected = prepared_plan
            .as_ref()
            .map_or(&desktop.settings, |prepared| &prepared.expected);
        let transcription_only = self.transcription_only;
        if transcription_only && prepared_plan.is_some() {
            // A deferred plan result must never restore an answer connection
            // after the meeting has opted out.
            return;
        }
        let unchanged_plan = transcription_only || same_chatgpt_selection(expected, &selected);
        let unchanged_grok = transcription_only || same_grok_build_selection(expected, &selected);
        let unchanged_custom =
            transcription_only || expected.custom_answer == selected.custom_answer;
        let unchanged_answers =
            transcription_only || same_answer_start_selection(expected, &selected);
        let unchanged = same_speech_selection(expected, &selected)
            && consent
                .as_ref()
                .is_none_or(|consent| consent.matches(&selected));
        let needs_local_model_check = selected.cloud_speech.is_none()
            && desktop.local_model.selection != selected.local_speech;
        desktop.settings = selected;
        if needs_local_model_check {
            desktop.error =
                Some("The local speech model changed. Verify it and start again.".into());
            drop(settings_lock);
            self.prepare_model(false, cx);
            return;
        }
        if !unchanged_plan {
            desktop.error =
                Some("The ChatGPT plan selection changed. Review it and start again.".into());
            cx.notify();
            return;
        }
        if !unchanged_grok {
            desktop.error =
                Some("The Grok Build selection changed. Review it and start again.".into());
            cx.notify();
            return;
        }
        if !unchanged_custom {
            desktop.error =
                Some("The custom answer connection changed. Review it and start again.".into());
            cx.notify();
            return;
        }
        if !unchanged_answers {
            desktop.error = Some(
                match desktop.settings.interface_language {
                    InterfaceLanguage::English => {
                        "The answer settings changed. Review them and start again."
                    }
                    InterfaceLanguage::Russian => {
                        "Настройки ответов изменились. Проверьте их и запустите встречу снова."
                    }
                }
                .into(),
            );
            cx.notify();
            return;
        }
        if !unchanged {
            desktop.error =
                Some("Speech settings changed. Review the sources and start again.".into());
            cx.notify();
            return;
        }
        if !desktop.can_start() {
            if prepared_plan.is_some() {
                desktop.error =
                    Some("Audio sources are not ready. Review the sources before starting.".into());
                cx.notify();
            }
            return;
        }
        desktop.error = None;
        desktop.chooser = None;
        let audio = &desktop.settings.preferences.audio;
        if consent.is_none() {
            if let Some(settings) = desktop.settings.cloud_speech.as_ref() {
                self.speech_consent = Some(PendingSpeechStart {
                    id: uuid::Uuid::new_v4(),
                    consent: SpeechConsent {
                        settings: settings.clone(),
                        audio: audio.clone(),
                    },
                    context,
                });
                cx.notify();
                return;
            }
        }
        // Keep the persisted settings and revision intact. Only the meeting
        // snapshot can lose its answer routes, independently of speech consent.
        let meeting_settings =
            session::meeting_settings(desktop.settings.clone(), transcription_only);
        if isolated_requested && !session::isolated::eligible(&meeting_settings) {
            desktop.error = Some(
                match desktop.settings.interface_language {
                    InterfaceLanguage::English => {
                        "The saved meeting configuration is unavailable. Review the audio and answer settings."
                    }
                    InterfaceLanguage::Russian => {
                        "Сохранённая конфигурация встречи недоступна. Проверьте настройки звука и ответов."
                    }
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let isolated_revision = isolated_requested.then_some(settings_revision);
        let chatgpt_selected = meeting_settings.chatgpt_answer.is_some();
        let answers = match (isolated_revision, prepared_plan) {
            (Some(_), _) if !chatgpt_selected => None,
            (_, Some(prepared)) => Some(prepared.answers),
            (_, None) if chatgpt_selected || meeting_settings.grok_build_answer.is_some() => {
                let Some(directory) = desktop.settings_store.file_path().parent() else {
                    desktop.error =
                        Some("The answer connection settings location is unavailable.".into());
                    cx.notify();
                    return;
                };
                let directory = directory.to_owned();
                let expected = desktop.settings.clone();
                let runtime = desktop.runtime.clone();
                // The actor reads and verifies settings without holding the UI writer lock.
                drop(settings_lock);
                self.begin_plan_start(&runtime, directory, expected, consent, context, cx);
                return;
            }
            (None, None) if meeting_settings.custom_answer.is_some() => {
                let Some(settings) = meeting_settings.custom_answer.as_ref() else {
                    return;
                };
                match MeetingAnswers::custom(settings, &desktop.settings.preferences.ai) {
                    Ok(answers) => Some(answers),
                    Err(error) => {
                        desktop.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            }
            (_, None) => Some(MeetingAnswers::Desktop {
                local: meeting_settings.local_answer.clone(),
                api: meeting_settings.api_answer.clone(),
            }),
        };
        let (grant, isolated_speech) = match (
            desktop.settings.cloud_speech.as_ref(),
            consent,
            isolated_revision.as_ref(),
        ) {
            (Some(_), Some(approved), Some(revision)) => {
                match SpeechStart::approve(&approved, revision) {
                    Ok(proof) => (None, Some(proof)),
                    Err(error) => {
                        desktop.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            }
            (Some(settings), Some(approved), None) => {
                let vault = cloud_speech_credential_store(settings);
                match open_route(settings, &audio.speech_language, vault.as_ref()) {
                    Ok(route) => (Some(route.confirm(approved.audio)), None),
                    Err(error) => {
                        desktop.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            }
            (None, None, Some(_)) => (None, Some(SpeechStart::Local)),
            (None, None, None) => (None, None),
            _ => return,
        };
        let has_answers = !transcription_only
            && answers.as_ref().map_or_else(
                || desktop.has_answer_provider(),
                MeetingAnswers::has_answers,
            );
        let system_audio_name = audio
            .application_bundle_id
            .as_deref()
            .filter(|_| {
                audio.system_audio_enabled && audio.system_scope == SystemAudioScope::Application
            })
            .and_then(|id| desktop.applications.iter().find(|app| app.id == id))
            .map(|app| app.name.clone());
        let cloud_speech_active = desktop.settings.cloud_speech.is_some();
        let capture = Arc::new(NativeCapture::default());
        let mut preferences = meeting_settings.preferences.clone();
        if meeting_settings.grok_build_answer.is_some() || meeting_settings.custom_answer.is_some()
        {
            preferences.ai.automatic_answers = false;
        }
        let mut settings_lock = Some(settings_lock);
        let meeting = match (isolated_revision.zip(isolated_speech), answers, grant) {
            (Some((revision, speech)), answers, None) => {
                if !cloud_speech_active
                    && !desktop
                        .local_model
                        .is_ready_for(&desktop.settings.local_speech)
                {
                    desktop.error = Some("Verify the selected local speech model.".into());
                    cx.notify();
                    return;
                }
                let plan = match answers {
                    Some(MeetingAnswers::ChatGpt { session, budget }) if chatgpt_selected => {
                        budget.configure(preferences.ai.requests_per_minute);
                        Some(session)
                    }
                    None if !chatgpt_selected => None,
                    _ => {
                        desktop.error =
                            Some("The selected ChatGPT plan is not ready for this meeting.".into());
                        cx.notify();
                        return;
                    }
                };
                // The child acquires the same writer for its exact settings and
                // scoped credential read. Release it before scheduling spawn.
                drop(settings_lock.take());
                Meeting::start_isolated(
                    revision,
                    speech,
                    context,
                    transcription_only,
                    &meeting_settings,
                    plan,
                    &desktop.runtime,
                )
            }
            (None, Some(answers), Some(grant)) => Meeting::start_cloud(
                capture,
                preferences,
                answers,
                grant,
                context,
                &desktop.runtime,
            ),
            (None, Some(answers), None) => {
                let executable = match std::env::current_exe() {
                    Ok(path) => path,
                    Err(error) => {
                        desktop.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                };
                let engine = match desktop.local_model.speech_engine(
                    &desktop.settings.local_speech,
                    &desktop.model_root,
                    &executable,
                    &preferences.audio.speech_language,
                ) {
                    Ok(engine) => engine,
                    Err(error) => {
                        desktop.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                };
                Meeting::start(
                    capture,
                    engine,
                    preferences,
                    answers,
                    context,
                    &desktop.runtime,
                )
            }
            _ => return,
        };
        let meeting = match meeting {
            Ok(meeting) => meeting,
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        drop(settings_lock);
        desktop.owned_session_diagnostics = meeting.owned_diagnostics();
        self.local_model_options_open = false;
        let mut status = meeting.slices().subscribe_session_status();
        let mut transcript = meeting.slices().subscribe_transcript();
        let mut answer = meeting.slices().subscribe_answer();
        let initial_status = status.borrow_and_update().clone();
        let defer_plan_controls = chatgpt_selected && meeting.is_isolated();
        let initial_has_answers =
            has_answers && (!defer_plan_controls || initial_status.session_id.is_some());
        if initial_status.capture_started {
            self.meeting_context_draft = None;
            self.transcription_only = false;
        }
        let initial_answer = answer.borrow_and_update().clone();
        let answer_text = has_answers.then(|| {
            let text = initial_answer
                .presentation
                .displayed()
                .map_or("", |state| state.text.as_str());
            cx.new(|cx| TextField::answer(text, cx))
        });
        let hotkey_chord = hotkey::configured_hint(&desktop.settings);
        let register_hint = |chord: Option<_>| match chord.map(hotkey::HintHotkey::register) {
            Some(Ok((hotkey, receiver))) => (Some(hotkey), Some(receiver), None),
            Some(Err(issue)) => (None, None, Some(issue)),
            None => (None, None, None),
        };
        let (hotkey, receiver, hotkey_issue) =
            register_hint(hotkey_chord.filter(|_| initial_has_answers));
        let owner = Arc::downgrade(&meeting);
        let question = has_answers.then(|| {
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
                _submit: submit,
            }
        });
        desktop.meeting = Some(LiveMeeting {
            meeting,
            local_speech_model: selected_local_speech_model(&desktop.settings).cloned(),
            cloud_speech_active,
            cloud_speech_revoked: false,
            cloud_speech_revocation_pending: false,
            status: initial_status,
            system_audio_name,
            transcript: transcript.borrow_and_update().clone(),
            transcript_selection: None,
            answer: initial_answer,
            answer_text,
            presentation: presentation::Presentation::default(),
            screen_control: screen_context::ScreenControls::default(),
            has_answers: initial_has_answers,
            transcription_only,
            hotkey,
            hotkey_chord,
            hotkey_issue,
            question,
            expanded: false,
            compact_text_scale_before_show: None,
            panel_scroll: ScrollHandle::new(),
            confirm_end: false,
            end_dialog_generation: 0,
            saving: false,
        });
        if desktop
            .meeting
            .as_ref()
            .is_some_and(|live| live.isolated_start_failed(&live.status))
        {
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
        let window = self.window;
        cx.spawn(async move |this, cx| loop {
            let changed = tokio::select! {
                result = status.changed() => result,
                result = transcript.changed() => result,
                result = answer.changed() => result,
            };
            if changed.is_err() {
                break;
            }
            let status = status.borrow_and_update().clone();
            let transcript = transcript.borrow_and_update().clone();
            let answer = answer.borrow_and_update().clone();
            let mut hint_receiver = None;
            let updated = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let Some(desktop) = this.desktop.as_mut() else {
                        return false;
                    };
                    let Some(live) = desktop.meeting.as_mut() else {
                        return false;
                    };
                    if !std::sync::Weak::ptr_eq(&owner, &Arc::downgrade(&live.meeting)) {
                        return false;
                    }
                    if live.isolated_start_failed(&status) {
                        if !this.display_ui_hidden() {
                            window.resize(this.expanded_size);
                            compact_position::restore(window, cx);
                        }
                        this.end_meeting(cx);
                        return false;
                    }
                    if status.capture_started {
                        this.meeting_context_draft = None;
                        this.transcription_only = false;
                    }
                    if defer_plan_controls && !live.has_answers && status.session_id.is_some() {
                        // The child only creates a meeting after the exact
                        // plan endpoint was authenticated and admitted.
                        live.has_answers = true;
                        let (hotkey, receiver, issue) = register_hint(live.hotkey_chord);
                        live.hotkey = hotkey;
                        live.hotkey_issue = issue;
                        hint_receiver = receiver;
                    }
                    if status.cloud_speech_revoked {
                        live.cloud_speech_active = false;
                        live.cloud_speech_revocation_pending = false;
                        live.cloud_speech_revoked = true;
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
                    live.screen_control.check_live(
                        &live.meeting,
                        live.status.phase,
                        &desktop.runtime,
                        window,
                    );
                    if live.can_jump_to_latest()
                        && live.transcript_selection.is_none()
                        && live.panel_scroll.max_offset().height > px(0.)
                        && live.panel_scroll.max_offset().height + live.panel_scroll.offset().y
                            <= px(1.)
                        && (!Arc::ptr_eq(&live.transcript.segments, &transcript.segments)
                            || live.transcript.gaps != transcript.gaps)
                    {
                        // Only follow if the user was reading at the bottom before this update.
                        live.panel_scroll.scroll_to_bottom();
                    }
                    live.transcript = transcript;
                    live.update_answer(answer, cx);
                    cx.notify();
                    true
                })
            });
            if !matches!(updated, Ok(Ok(true))) {
                break;
            }
            if let Some(receiver) = hint_receiver {
                let _ = this.update(cx, |this, cx| this.listen_hint_registration(receiver, cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn remember_expanded_size(&mut self, window: &Window) {
        let normal_size = window.window_bounds().get_bounds().size;
        self.expanded_size = size(
            normal_size.width.max(MIN_WIDTH),
            normal_size.height.max(MIN_PANEL_HEIGHT),
        );
    }

    fn expand_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.is_compact())
        {
            active.expanded = true;
            window.resize(self.expanded_size);
            compact_position::restore(window, cx);
            cx.notify();
        }
    }

    fn select_transcript(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let Some(live) = desktop
            .meeting
            .as_mut()
            .filter(|live| live.can_jump_to_latest() && live.transcript_selection.is_none())
        else {
            return;
        };
        // Freeze the selected excerpt while the live session keeps transcribing.
        let text = format_transcript(&live.transcript, false, desktop.settings.interface_language);
        live.transcript_selection = Some(cx.new(|cx| TextField::answer(&text, cx)));
        live.panel_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.native_dialog_open()
            || self.hint_shortcut_editor.is_some()
        {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.can_jump_to_latest())
        {
            active.transcript_selection = None;
            active.panel_scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    fn collapse_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|active| active.expanded && !active.confirm_end && !active.saving)
        {
            active.expanded = false;
            active.transcript_selection = None;
            if let Some(question) = &active.question {
                question.input.update(cx, TextField::deactivate_tsf);
            }
            self.remember_expanded_size(window);
            resize_to_compact(window, cx);
            cx.notify();
        }
    }

    fn show_hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || self.hint_shortcut_editor.is_some() {
            return;
        }
        let Some(active) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .filter(|active| active.has_answers && !active.confirm_end)
        else {
            return;
        };
        active.panel_scroll.set_offset(point(px(0.0), px(0.0)));
        self.expand_meeting(window, cx);
        self.request_quick_action(QuickAction::Hint, cx);
    }

    fn end_meeting(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop
            .meeting
            .as_ref()
            .is_some_and(|meeting| meeting.saving || meeting.screen_control.picking())
        {
            return;
        }
        let Some(mut active) = desktop.meeting.take() else {
            return;
        };
        let status = active.meeting.slices().subscribe_session_status();
        let failed_start_model = active
            .local_speech_model
            .as_ref()
            .filter(|_| failed_start_before_capture(&status.borrow()))
            .cloned();
        let deadline = active.meeting.begin_end(&desktop.runtime);
        self.context_settings = None;
        self.hint_shortcut_editor = None;
        // A queued status update can lose its view owner when End removes the
        // meeting. Read the source's sticky acknowledgment after stop as well.
        if status.borrow().capture_started {
            self.meeting_context_draft = None;
        }
        let presentation_workers = active.presentation.close_for_end(cx);
        let image = active.screen_control.retire();
        let window = self.window;
        desktop.stopping = true;
        let screen = Arc::clone(&active.meeting.screen);
        let mut stop = desktop.runtime.spawn(async move {
            let (meeting, presentation, screen_on_time) = tokio::join!(
                active.meeting.stop(),
                presentation::drain_workers(presentation_workers, deadline),
                screen.drain_capture_workers(deadline)
            );
            let presentation_on_time = presentation?;
            meeting?;
            anyhow::ensure!(
                presentation_on_time,
                "The Windows Presentation capture took longer than two seconds to stop."
            );
            anyhow::ensure!(
                screen_on_time,
                "The Windows screen capture took longer than two seconds to stop."
            );
            Ok(())
        });
        cx.spawn(async move |this, cx| {
            if let Some(image) = image {
                let _ = window.update(cx, |_, window, _| window.drop_image(image));
            }
            let result = tokio::select! {
                biased;
                completed = &mut stop => completed,
                () = cx.background_executor().timer(deadline.saturating_duration_since(Instant::now())) => {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(desktop) = &mut this.desktop {
                            desktop.error = Some("Waiting for the previous meeting to exit.".into());
                            cx.notify();
                        }
                    });
                    stop.await
                }
            }
                .map_err(|_| anyhow::Error::from(session::isolated::UnconfirmedRetirement))
                .and_then(|result| result);
            let close = this.update(cx, |this, cx| {
                let desktop = this.desktop.as_mut()?;
                let capture_started = status.borrow().capture_started;
                if capture_started {
                    this.meeting_context_draft = None;
                    this.transcription_only = false;
                }
                if capture_started && result.is_ok() && desktop.close_after_stop.is_none() {
                    if let Some(owner) = &mut this.display_share {
                        owner.note_meeting_ended();
                    }
                }
                // A failed audio start does not identify the cause. Verify the
                // exact local installation after clean retirement to classify it.
                let recheck_model = result.is_ok()
                    && !capture_started
                    && desktop.meeting.is_none()
                    && desktop.close_after_stop.is_none()
                    && failed_start_model.as_ref().is_some_and(|model| {
                        is_current_ready_local_model(
                            model,
                            &desktop.local_model,
                            &desktop.settings,
                            &desktop.settings_store,
                        )
                    });
                desktop.stopping = result
                    .as_ref()
                    .is_err_and(|error| error.is::<session::isolated::UnconfirmedRetirement>());
                desktop.error = result.err().map(|error| error.to_string());
                let close = if desktop.stopping {
                    None
                } else {
                    desktop.close_after_stop.take()
                };
                if recheck_model {
                    this.prepare_model(false, cx);
                } else {
                    cx.notify();
                }
                close
            });
            if let Ok(Some(handle)) = close {
                let _ = this.update(cx, |this, cx| {
                    this.retire_settings(cx);
                    if let Some(tray) = this.tray() {
                        tray.block();
                    }
                });
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
        cx.notify();
    }

    fn pause_or_resume(&mut self, expected: SessionPhase, interruption_revision: u64) {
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

    fn control_source(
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

    fn revoke_cloud_speech(&mut self, cx: &mut Context<Self>) {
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
            active.cloud_speech_revocation_pending = true;
            cx.notify();
        }
    }

    fn request_quick_action(&mut self, action: QuickAction, cx: &mut Context<Self>) {
        self.request_answer(AnswerRequest::Quick(action), cx);
    }

    fn submit_question(&mut self, cx: &mut Context<Self>) {
        let question = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .filter(|meeting| meeting.expanded && !meeting.confirm_end)
            .and_then(|meeting| meeting.question.as_ref())
            .and_then(|question| question.input.read(cx).question_to_send())
            .map(str::to_owned);
        if let Some(question) = question {
            self.request_answer(AnswerRequest::Question(question), cx);
        }
    }

    fn request_answer(&mut self, request: AnswerRequest, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(desktop) = self.desktop.as_mut() {
            if let Some(active) = desktop.meeting.as_mut().filter(|meeting| {
                meeting.has_answers
                    && !meeting.confirm_end
                    && !meeting.cloud_speech_revocation_pending
                    && !meeting.screen_control.blocks_questions()
            }) {
                match &request {
                    AnswerRequest::Quick(action) => {
                        active.meeting.quick_action(*action, &desktop.runtime)
                    }
                    AnswerRequest::Question(question) => {
                        if !matches!(
                            active.status.phase,
                            SessionPhase::Running | SessionPhase::Recovering
                        ) {
                            return;
                        }
                        active.meeting.ask_question(question, &desktop.runtime);
                    }
                }
                cx.notify();
            }
        }
    }

    fn repeat_answer(&mut self, retry: AnswerRetry, window: &mut Window, cx: &mut Context<Self>) {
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

    fn stop_answer(&mut self, generation: GenerationId, _: &mut Context<Self>) {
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

    fn perform_answer_action(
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

    fn save_transcript(&mut self, cx: &mut Context<Self>) {
        self.save_meeting_file(MeetingFile::Transcript, false, false, cx);
    }

    fn offer_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        {
            if active.is_compact() {
                window.resize(self.expanded_size);
                compact_position::restore(window, cx);
            }
            if !active.confirm_end {
                active.end_dialog_generation += 1;
                active.confirm_end = true;
            }
            cx.notify();
        }
    }

    fn continue_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(desktop) = self.desktop.as_mut() {
            if let Some(active) = desktop.meeting.as_mut().filter(|meeting| !meeting.saving) {
                active.confirm_end = false;
                desktop.close_after_stop = None;
                if active.is_compact() {
                    resize_to_compact(window, cx);
                }
                cx.notify();
            }
        }
    }

    fn save_meeting_file(
        &mut self,
        kind: MeetingFile,
        markdown: bool,
        end_after: bool,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let (meeting_unavailable, summary_missing, summary_changed, save_failed) =
            match desktop.settings.interface_language {
                InterfaceLanguage::English => (
                    "The meeting is no longer available.",
                    "Run Summary again before saving.",
                    "The selected summary changed. Choose it again.",
                    "Could not save the meeting file. Check the destination and try again.",
                ),
                InterfaceLanguage::Russian => (
                    "Встреча больше недоступна.",
                    "Сформируйте итоги ещё раз перед сохранением.",
                    "Выбранные итоги изменились. Выберите их ещё раз.",
                    "Не удалось сохранить файл встречи. Проверьте папку и повторите попытку.",
                ),
            };
        let Some(active) = desktop.meeting.as_mut().filter(|active| !active.saving) else {
            return;
        };
        let Some(session_id) = active.status.session_id else {
            return;
        };
        let summary_id = match kind {
            MeetingFile::Transcript => None,
            MeetingFile::Summary => {
                let answer = active.meeting.slices().answer.borrow();
                let Some(summary) = answer
                    .presentation
                    .displayed()
                    .filter(|_| answer.completed_summary().is_some())
                else {
                    desktop.error = Some(summary_missing.into());
                    cx.notify();
                    return;
                };
                Some(summary.id())
            }
        };
        active.saving = true;
        let stem = match kind {
            MeetingFile::Transcript => "Freely transcript",
            MeetingFile::Summary => "Freely summary",
        };
        let extension = if markdown { "md" } else { "txt" };
        let name = format!("{stem}.{extension}");
        let selection = cx.prompt_for_new_path(Path::new(""), Some(&name));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = selection.await.context(save_failed)?.context(save_failed)? else {
                    return Ok(false);
                };
                let markdown = path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
                let (runtime, text, language) = this.update(cx, |this, _| {
                    let desktop = this.desktop.as_ref().context(meeting_unavailable)?;
                    let active = desktop
                        .meeting
                        .as_ref()
                        .filter(|active| active.status.session_id == Some(session_id))
                        .context(meeting_unavailable)?;
                    let slices = active.meeting.slices();
                    let text = match kind {
                        MeetingFile::Transcript => {
                            let transcript = slices.transcript.borrow();
                            if transcript.segments.is_empty() && transcript.gaps.is_empty() {
                                bail!(meeting_unavailable);
                            }
                            format_transcript(&transcript, markdown, desktop.settings.interface_language)
                        }
                        MeetingFile::Summary => {
                            let answer = slices.answer.borrow();
                            if answer
                                .presentation
                                .displayed()
                                .map(freely_core::AnswerState::id)
                                != summary_id
                            {
                                bail!(summary_changed);
                            }
                            let (period, text) = answer
                                .completed_summary()
                                .context(summary_missing)?;
                            format_summary(period, text, markdown, desktop.settings.interface_language)
                        }
                    };
                    Ok::<_, anyhow::Error>((
                        desktop.runtime.clone(),
                        text,
                        desktop.settings.interface_language,
                    ))
                })??;
                runtime
                    .spawn_blocking(move || {
                        let directory = DesktopSettingsStore::default_directory().context(save_failed)?;
                        if freely_storage::export_destination_is_managed(&directory, &path)
                            .context(save_failed)?
                        {
                            match language {
                                InterfaceLanguage::English => {
                                    bail!("Choose a folder outside Freely's model and temporary files.")
                                }
                                InterfaceLanguage::Russian => {
                                    bail!("Выберите папку вне каталогов моделей и временных файлов Freely.")
                                }
                            }
                        }
                        freely_desktop::export_file::publish_new_file(&path, text.as_bytes())
                            .context(save_failed)?;
                        Ok::<_, anyhow::Error>(())
                    })
                    .await
                    .context(save_failed)??;
                Ok::<_, anyhow::Error>(true)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(desktop) = this.desktop.as_mut() else {
                    return;
                };
                let Some(active) = desktop
                    .meeting
                    .as_mut()
                    .filter(|active| active.status.session_id == Some(session_id))
                else {
                    return;
                };
                active.saving = false;
                match result {
                    Ok(true) if end_after => this.end_meeting(cx),
                    Err(error) => desktop.error = Some(error.to_string()),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn resize_to_compact(window: &mut Window, cx: &Context<SetupWindow>) {
    if window.is_maximized() {
        // GPUI's Windows zoom API only maximizes. Queue restore before the resize.
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                // The handle is borrowed from the live GPUI window for this call.
                let _ = unsafe { ShowWindowAsync(HWND(handle.hwnd.get() as *mut _), SW_RESTORE) };
            }
        }
    }
    window.resize(size(
        COMPACT_SIZE.width,
        COMPACT_SIZE.height * text_scale::factor(cx),
    ));
    compact_position::restore(window, cx);
}
