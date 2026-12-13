#[path = "fixture.rs"]
mod fixture;
#[path = "native_capture.rs"]
mod native_capture;
#[path = "plan_relay.rs"]
mod plan_relay;
#[path = "power.rs"]
mod power;
#[path = "presentation.rs"]
mod presentation;
#[path = "screen_context.rs"]
mod screen_context;
#[path = "transcript_export.rs"]
mod transcript_export;

use anyhow::{Context, Result};
use freely_app::{
    desktop_answer_factory, AppStateSlices, AudioCaptureBackend, AudioInputLevel, CloudSpeechGrant,
    ProviderFactory, QuickAction, SessionCoordinator, SessionStatusSlice, TranscriberFactory,
};
use freely_audio::{SpeechTranscribing, WorkerTranscriberAdapter};
use freely_core::{
    AnswerLifecycle, AudioSource, GenerationId, SessionEpoch, SessionPhase, SourceStatus,
};
use freely_desktop::cloud_speech::{cloud_speech_keychain, open_route};
use freely_desktop::grok_build::DesktopGrokBuild;
use freely_desktop::local_speech::ResolvedLocalSpeech;
use freely_desktop::macos_diagnostics;
use freely_desktop::macos_model::bundled_speech_model;
use freely_desktop::macos_screen_context::{MacScreenContext, ScreenContextRecipient};
use freely_desktop::macos_status_item::StatusItem;
use freely_desktop::scene_trace;
use freely_diag::DiagnosticValue;
use freely_llm::macos_keychain::{KeychainCredentialStore, KeychainInteraction};
use freely_llm::{
    desktop_api_keychain, desktop_custom_answer_keychain, mac_grok_receipts_clear,
    CredentialStoreError, CustomAnswerConnection, DesktopApiAnswerConnection, GrokBuildError,
    GrokBuildRuntime, GrokMacRetirement, LlmError, LlmEventStream, LlmProviding, LlmRequest,
    OAuthTokenClient, SelectedLlmProvider, SharedRequestBudget, SubscriptionClientConfiguration,
    XaiConfiguration,
};
use freely_mac_host::local::{
    application_directory, protect_session_lock, read_application_preferences,
    require_grok_session_role, DESKTOP_RELEASE,
};
use freely_mac_host::plan_owner::Scope as PlanScope;
use freely_mac_host::protocol::{
    read_message, write_message, AnswerControls, AnswerRetry, AnswerSceneIdentity,
    AudioSourceActivity, CloudSpeechStart, MeetingQuickAction, MeetingStartContext, SessionCommand,
    SessionEvent, SessionSnapshot, ShellAction, TranscriptExportError, GROK_RETIREMENT_UNCONFIRMED,
};
use freely_mac_host::protocol::{
    AudioSourceRetry, DiagnosticsExport, DiagnosticsOwner, DiagnosticsReply, MeetingAudioSource,
};
use freely_platform_mac::panel::set_accessory_activation_policy;
use freely_platform_mac::screen_capture::{
    request_screen_capture_access, screen_capture_authorized,
};
use freely_platform_mac::CoreMlProcessEngine;
use freely_storage::{AppPreferences, ConnectionMethod, DesktopSettingsStore, SystemAudioScope};
use freely_stt::{ModelInstaller, SingleModelWorker, SpeechEngine, SttError};
use native_capture::{AudioAuthorization, NativeCapture};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplication, NSEventMask};
use objc2_foundation::{MainThreadMarker, NSBundle, NSDate, NSDefaultRunLoopMode, NSString};
use parking_lot::Mutex;
use plan_relay::PlanEndpoint;
use power::{PowerEvent, PowerPause, PowerWatch};
use presentation::{PresentationBridge, PresentationDriver, PresentationSession};
use screen_context::ScreenContextSession;
use std::ffi::OsStr;
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch, OnceCell};
use uuid::Uuid;

const TRAY_ITEMS: &[(&str, ShellAction)] = &[
    ("Show Freely", ShellAction::Show),
    ("End session", ShellAction::End),
];
const DESKTOP_TRAY_ITEMS: &[(&str, ShellAction)] = &[
    ("Show Freely", ShellAction::Show),
    ("End meeting…", ShellAction::ConfirmEnd),
];
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);

enum Input {
    Command(SessionCommand),
    Tray(ShellAction),
    Disconnected(io::Result<()>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DisplayShare {
    revision: u64,
    active: bool,
}

struct SessionUi {
    audio_authorization: Arc<AudioAuthorization>,
    keychain_interaction: Arc<KeychainInteraction>,
    requested: watch::Sender<Option<DisplayShare>>,
    applied: watch::Sender<Option<DisplayShare>>,
    screen_permission: Mutex<Option<oneshot::Sender<bool>>>,
    presentation: PresentationBridge,
}

impl SessionUi {
    fn new() -> Self {
        Self {
            audio_authorization: Arc::default(),
            keychain_interaction: Arc::default(),
            requested: watch::Sender::new(None),
            applied: watch::Sender::new(None),
            screen_permission: Mutex::default(),
            presentation: PresentationBridge::new(),
        }
    }

    fn request(&self, revision: u64, active: bool) {
        self.audio_authorization.set_suppressed(active);
        self.requested
            .send_replace(Some(DisplayShare { revision, active }));
    }

    fn hidden_for_display_share(&self) -> bool {
        self.requested.borrow().is_some_and(|mode| mode.active)
    }

    fn presentation_revision(&self) -> Option<u64> {
        if !DESKTOP_RELEASE {
            return None;
        }
        self.visible_revision()
    }

    fn visible_revision(&self) -> Option<u64> {
        let requested = (*self.requested.borrow())?;
        (!requested.active && Some(requested) == *self.applied.borrow())
            .then_some(requested.revision)
    }

    fn request_screen_permission(&self) -> oneshot::Receiver<bool> {
        let (reply, received) = oneshot::channel();
        *self.screen_permission.lock() = Some(reply);
        received
    }

    fn apply_screen_permission(&self, mtm: MainThreadMarker) {
        let reply = self.screen_permission.lock().take();
        if let Some(reply) = reply.filter(|reply| !reply.is_closed()) {
            let allowed = !self.hidden_for_display_share()
                && (screen_capture_authorized() || request_screen_capture_access(mtm));
            let _ = reply.send(allowed);
        }
    }

    fn apply(
        &self,
        mode: DisplayShare,
        mtm: MainThreadMarker,
        send: &mpsc::Sender<Input>,
        tray: &mut Option<StatusItem>,
        presentation_drained: bool,
    ) -> Result<(), CredentialStoreError> {
        if mode.active && tray.take().is_some() {
            // Let AppKit process the removal before acknowledging the transition.
            return Ok(());
        }
        if !self.keychain_interaction.set_suppressed(mode.active)? {
            return Ok(());
        }
        if mode.active {
            if !self.audio_authorization.is_idle() || !presentation_drained {
                return Ok(());
            }
        } else if tray.is_none() {
            let send = send.clone();
            let actions = if DESKTOP_RELEASE {
                DESKTOP_TRAY_ITEMS
            } else {
                TRAY_ITEMS
            };
            *tray = Some(StatusItem::new(mtm, "Freely", actions, move |action| {
                let _ = send.try_send(Input::Tray(action));
            }));
        }
        self.applied.send_replace(Some(mode));
        Ok(())
    }
}

pub(super) fn run(plan_fd: Option<&OsStr>) -> Result<()> {
    if DESKTOP_RELEASE {
        protect_session_lock().context("Could not protect the Freely session lease")?;
    }
    let plan_endpoint = plan_fd.map(PlanEndpoint::adopt).transpose()?;
    let mtm = MainThreadMarker::new().context("Session status item requires the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    set_accessory_activation_policy(mtm);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (send, receive) = mpsc::channel(32);
    let (notify_power, power_events) = mpsc::unbounded_channel();
    let _power_watch = PowerWatch::start(notify_power);
    let (did_finish_launching, launch_ready) = oneshot::channel();
    let ui = Arc::new(SessionUi::new());
    let commands = send.clone();
    let authorization = ui.audio_authorization.clone();
    std::thread::Builder::new()
        .name("freely-session-control".into())
        .spawn(move || read_commands(io::stdin().lock(), commands, authorization))?;
    let retirement = Arc::new(SessionGrokRetirement::default());
    let session = runtime.spawn(serve(
        receive,
        power_events,
        launch_ready,
        ui.clone(),
        retirement.clone(),
        plan_endpoint,
    ));
    let mut tray = None;
    let mut output = PresentationDriver::new(mtm);
    let mut fixture_output = fixture::FixturePresentation::new();
    let mut failed = None;

    app.finishLaunching();
    // Workspace may report an initially inactive session during AppKit launch.
    // Let the service handle power events before it starts capture.
    let _ = did_finish_launching.send(());
    // An AVFoundation prompt belongs to the system until the completion callback runs.
    // Keep the service's UI lease until that dialog settles if teardown races
    // the share request or the host dies before it can send its saved lock.
    while !session.is_finished()
        || ui.audio_authorization.wait_before_exit()
        || !output.is_drained()
        || fixture_output
            .as_ref()
            .is_some_and(|output| !output.is_drained())
    {
        // Status items need AppKit events even when the GPUI helper is gone.
        autoreleasepool(|_| {
            let finished = session.is_finished();
            output.tick(
                mtm,
                &ui.presentation,
                (!finished).then(|| ui.presentation_revision()).flatten(),
            );
            if let Some(fixture_output) = fixture_output.as_mut() {
                fixture_output.tick(mtm, (!finished).then(|| ui.visible_revision()).flatten());
            }
            if finished {
                drop(tray.take());
            } else {
                let requested = *ui.requested.borrow();
                if let Some(mode) = requested
                    .filter(|mode| Some(*mode) != *ui.applied.borrow() && Some(*mode) != failed)
                {
                    let drained = output.is_drained()
                        && fixture_output
                            .as_ref()
                            .is_none_or(fixture::FixturePresentation::is_drained);
                    if let Err(error) = ui.apply(mode, mtm, &send, &mut tray, drained) {
                        eprintln!("Freely display sharing Keychain mode: {error}");
                        failed = Some(mode);
                    }
                }
                ui.apply_screen_permission(mtm);
            }
            let deadline = NSDate::dateWithTimeIntervalSinceNow(0.05);
            if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&deadline),
                unsafe { NSDefaultRunLoopMode },
                true,
            ) {
                app.sendEvent(&event);
            }
        });
    }
    drop(tray);
    // The worker can finish before ScreenCaptureKit and the AppKit callbacks drain.
    let session = runtime.block_on(session)?;
    let confirmation = retirement.confirm();
    if let Some(mut exit) = session? {
        if confirmation.is_err() {
            exit.terminal.status = "Failed".into();
            exit.terminal.error = Some(GROK_RETIREMENT_UNCONFIRMED.into());
            exit.hidden_idle_end = false;
        }
        let mut output = io::stdout();
        let write = publish(&mut output, exit.terminal);
        if write.as_ref().is_err_and(is_broken_pipe) {
            ui.audio_authorization.disconnect();
        }
        if exit.hidden_idle_end && exit.command_result.is_ok() && write.is_ok() {
            pipe_closed(write_message(
                &mut output,
                &SessionEvent::HiddenIdleCaptureEnded,
            ))?;
        }
        pipe_closed(exit.command_result)?;
        pipe_closed(write)?;
    }
    confirmation
}

fn read_commands(
    mut reader: impl io::BufRead,
    send: mpsc::Sender<Input>,
    authorization: Arc<AudioAuthorization>,
) {
    let result = loop {
        let command = match read_message(&mut reader) {
            Ok(Some(command)) => command,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        // Stop admitting cloud PCM before waiting for service queue capacity.
        // The coordinator still owns teardown and the acknowledged pause.
        if matches!(
            command,
            SessionCommand::RevokeCloudSpeech | SessionCommand::End
        ) {
            authorization.revoke_cloud_speech();
        }
        if send.blocking_send(Input::Command(command)).is_err() {
            authorization.revoke_cloud_speech();
            return;
        }
    };
    authorization.disconnect();
    let _ = send.blocking_send(Input::Disconnected(result));
}

struct PreparedSession {
    coordinator: Arc<SessionCoordinator>,
    preferences: AppPreferences,
    speech: Option<Arc<Speech>>,
    stopping: watch::Sender<bool>,
    use_grok_build: bool,
    transcription_only: bool,
    screen_capture: Arc<MacScreenContext>,
    cloud_speech: Option<CloudSpeechGrant>,
}

#[derive(Default)]
struct SessionGrokRetirement {
    groups: GrokMacRetirement,
    announced: AtomicBool,
}

impl SessionGrokRetirement {
    fn announce(&self) -> io::Result<GrokMacRetirement> {
        write_message(&mut io::stdout(), &SessionEvent::GrokRetirementPending)?;
        self.announced.store(true, Ordering::Release);
        Ok(self.groups.clone())
    }

    async fn cancel_preparation(&self, opening: impl Future) {
        if self.announced.load(Ordering::Acquire) {
            // The selected Grok catalog owns its native group until it retires.
            // Keep polling it after cancellation so it can confirm that exit.
            self.groups.cancel_preparation();
            let _ = opening.await;
        }
    }

    fn confirm(&self) -> Result<()> {
        if self.announced.load(Ordering::Acquire) {
            anyhow::ensure!(self.groups.seal(), GROK_RETIREMENT_UNCONFIRMED);
            pipe_closed(write_message(
                &mut io::stdout(),
                &SessionEvent::GrokRetirementConfirmed,
            ))?;
        }
        Ok(())
    }
}

fn committed_meeting_settings(
    store: &DesktopSettingsStore,
    expected: Option<[u8; 32]>,
    transcription_only: bool,
) -> Result<freely_storage::DesktopSettings> {
    let (mut settings, revision) = store
        .read_with_revision()
        .context("Could not load Freely settings")?;
    anyhow::ensure!(
        expected.is_some() && revision == expected,
        "Meeting settings changed. Review the sources and start again."
    );
    if transcription_only {
        // Apply this meeting's opt-out before any answer credentials, catalog,
        // relay or image capability can be opened. Never save this projection.
        settings.local_answer = None;
        settings.api_answer = None;
        settings.custom_answer = None;
        settings.chatgpt_answer = None;
        settings.grok_build_answer = None;
        settings.disable_automatic_answers();
        settings.preferences.profiles.clear();
        settings.preferences.selected_profile_id = None;
    }
    Ok(settings)
}

impl PreparedSession {
    async fn open(
        ui: &SessionUi,
        approved_speech: Option<CloudSpeechStart>,
        retirement: &SessionGrokRetirement,
        plan_endpoint: Option<PlanEndpoint>,
        plan_scope: Option<PlanScope>,
        settings_revision: Option<[u8; 32]>,
        transcription_only: bool,
    ) -> Result<Self> {
        anyhow::ensure!(
            DESKTOP_RELEASE || approved_speech.is_none(),
            "Cloud speech requires Freely Desktop"
        );
        let plan = match (plan_endpoint, plan_scope) {
            (None, None) => None,
            (Some(endpoint), Some(scope)) if DESKTOP_RELEASE && !transcription_only => {
                Some((endpoint, scope))
            }
            _ => anyhow::bail!("The meeting is missing a matching ChatGPT Plan relay"),
        };
        let executable = std::env::current_exe()?;
        let directory = application_directory()?;
        let (stopping, stopped) = watch::channel(false);
        let request_budget = Arc::<SharedRequestBudget>::default();
        let mut screen_recipient = None;
        let mut cloud_speech = None;
        let speech;
        let (preferences, capture, provider, use_grok_build, transcription_only) =
            if let Some(fixture) = (!DESKTOP_RELEASE)
                .then(|| std::env::var_os("FREELY_PREVIEW_FIXTURE"))
                .flatten()
            {
                let mut preferences = AppPreferences::default();
                preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
                preferences.ai.automatic_answers = false;
                preferences.ai.experimental_speculation = false;
                let (_, installer) = bundled_speech_model(&executable)?;
                speech = Some(Arc::new(Speech::parakeet(installer, &executable)));
                (
                    preferences,
                    Arc::new(fixture::FixtureCapture::open(Path::new(&fixture))?)
                        as Arc<dyn AudioCaptureBackend>,
                    Arc::new(fixture_provider) as ProviderFactory,
                    false,
                    false,
                )
            } else {
                let (preferences, provider, use_grok_build, transcription_only) = if DESKTOP_RELEASE
                {
                    let settings_store = DesktopSettingsStore::new(&directory);
                    let settings = committed_meeting_settings(
                        &settings_store,
                        settings_revision,
                        transcription_only,
                    )?;
                    let plan = match plan {
                        Some((endpoint, scope)) => Some(
                            endpoint
                                .connect(scope, &settings_store, &settings, settings_revision)
                                .await?,
                        ),
                        None => {
                            anyhow::ensure!(
                                settings.chatgpt_answer.is_none(),
                                "The selected ChatGPT Plan requires an authenticated meeting relay"
                            );
                            None
                        }
                    };
                    anyhow::ensure!(
                        settings.cloud_speech.as_ref()
                            == approved_speech.as_ref().map(|grant| &grant.connection),
                        "Confirm audio sharing for the current speech connection"
                    );
                    if let Some(grant) = approved_speech {
                        anyhow::ensure!(
                            grant.audio == settings.preferences.audio,
                            "Confirm audio sharing for the current audio sources"
                        );
                        let keychain = cloud_speech_keychain(&grant.connection)
                            .with_interaction(ui.keychain_interaction.clone());
                        let route =
                            open_route(&grant.connection, &grant.audio.speech_language, &keychain)?;
                        cloud_speech = Some(
                            route
                                .require_audio_admission(
                                    ui.audio_authorization.cloud_speech_admission(),
                                )
                                .confirm(grant.audio),
                        );
                    }
                    speech = if cloud_speech.is_some() {
                        None
                    } else {
                        let (_, model) = ResolvedLocalSpeech::resolve_macos(
                            &settings.local_speech,
                            &executable,
                        )?;
                        Some(Arc::new(Speech::resolve(
                            model,
                            &executable,
                            &settings.preferences.audio.speech_language,
                        )?))
                    };
                    let api = settings.api_answer.as_ref().map(|answer| {
                        if answer.image_input_verified() {
                            screen_recipient = Some(ScreenContextRecipient {
                                connection_id: answer.credential_id.to_string(),
                                provider_label: answer.provider.label().into(),
                                model_id: answer.model.clone(),
                            });
                        }
                        let store = desktop_api_keychain(answer)
                            .with_interaction(ui.keychain_interaction.clone());
                        (
                            DesktopApiAnswerConnection::for_saved(answer, Arc::new(store)),
                            answer.model.clone(),
                        )
                    });
                    let transcription_only = settings.local_answer.is_none()
                        && api.is_none()
                        && settings.chatgpt_answer.is_none()
                        && settings.grok_build_answer.is_none()
                        && settings.custom_answer.is_none();
                    let provider = if let Some(plan) = plan {
                        let provider: ProviderFactory = Arc::new(move |_, _, _| plan.clone());
                        provider
                    } else if let Some(selected) = &settings.grok_build_answer {
                        let role =
                            require_grok_session_role().context(GROK_RETIREMENT_UNCONFIRMED)?;
                        // The session role lock is already held. Delay this
                        // route until previous Grok groups are known to be gone.
                        anyhow::ensure!(
                            mac_grok_receipts_clear(&directory)
                                .context(GROK_RETIREMENT_UNCONFIRMED)?,
                            GROK_RETIREMENT_UNCONFIRMED
                        );
                        let grok = DesktopGrokBuild::installed(directory.clone())?
                            .with_mac_meeting_ownership(
                                retirement.announce()?,
                                executable.clone(),
                                directory.clone(),
                                role,
                            );
                        let plan: Arc<dyn LlmProviding> = Arc::new(
                            grok.bind_selected_provider_with_preferences(
                                selected,
                                &settings.preferences.ai,
                                request_budget.clone(),
                            )
                            .await?,
                        );
                        let provider: ProviderFactory = Arc::new(move |_, _, _| plan.clone());
                        provider
                    } else if let Some(selected) = &settings.custom_answer {
                        let credentials = desktop_custom_answer_keychain(
                            &selected.endpoint,
                            Some(ui.keychain_interaction.clone()),
                        );
                        let connection =
                            CustomAnswerConnection::new(&selected.endpoint, credentials)?;
                        let answer = connection.meeting_provider(
                            selected,
                            request_budget.clone(),
                            &settings.preferences.ai,
                        )?;
                        let provider: ProviderFactory = Arc::new(move |_, _, _| answer.clone());
                        provider
                    } else {
                        desktop_answer_factory(settings.local_answer, api)
                    };
                    // Account binding or a Keychain prompt may outlive the
                    // approved settings. Recheck before starting acquisition.
                    committed_meeting_settings(&settings_store, settings_revision, false)?;
                    (settings.preferences, provider, false, transcription_only)
                } else {
                    let (bundle, installer) = bundled_speech_model(&executable)?;
                    speech = Some(Arc::new(Speech::parakeet(installer, &executable)));
                    let preferences = read_application_preferences(&directory)
                        .context("Could not load Freely preferences")?;
                    let (provider, use_grok_build) = live_provider(
                        &preferences,
                        &bundle,
                        &directory,
                        ui.keychain_interaction.clone(),
                        retirement,
                    )?;
                    (preferences, provider, use_grok_build, false)
                };
                (
                    preferences,
                    Arc::new(NativeCapture::new(stopped, ui.audio_authorization.clone()))
                        as Arc<dyn AudioCaptureBackend>,
                    provider,
                    use_grok_build,
                    transcription_only,
                )
            };

        let screen_capture = Arc::new(MacScreenContext::new(screen_recipient));
        let transcriber: TranscriberFactory = match &speech {
            Some(speech) => speech.factory(),
            None => Arc::new(|_, _, _| {
                Box::pin(async { Err("Local speech is unavailable in this cloud meeting.".into()) })
            }),
        };
        scene_trace::enable_session_diagnostics();
        let coordinator = SessionCoordinator::new(
            Arc::new(AppStateSlices::new()),
            capture,
            screen_capture.clone(),
            request_budget,
            transcriber,
            provider,
        );
        Ok(Self {
            coordinator,
            preferences,
            speech,
            stopping,
            use_grok_build,
            transcription_only,
            screen_capture,
            cloud_speech,
        })
    }
}

struct Speech {
    parakeet_installer: Option<ModelInstaller>,
    worker: Arc<SingleModelWorker>,
    warmed: OnceCell<()>,
    cancelled: AtomicBool,
}

impl Speech {
    fn parakeet(installer: ModelInstaller, executable: &Path) -> Self {
        let engine = Arc::new(CoreMlProcessEngine::new(
            installer.installation_path(),
            executable,
        ));
        Self::new(engine, Some(installer))
    }

    fn resolve(model: ResolvedLocalSpeech, executable: &Path, language: &str) -> Result<Self> {
        match model {
            ResolvedLocalSpeech::Parakeet(installer) => Ok(Self::parakeet(installer, executable)),
            #[cfg(feature = "whisper-local")]
            whisper @ ResolvedLocalSpeech::Whisper { .. } => {
                let engine = Arc::new(whisper.new_whisper_process(executable, Some(language))?);
                Ok(Self::new(engine, None))
            }
            #[cfg(not(feature = "whisper-local"))]
            ResolvedLocalSpeech::Whisper { model, .. } => {
                let _ = language;
                anyhow::bail!(
                    "Whisper model {} needs a Freely build with Whisper support. Use that build or select Parakeet in Speech settings.",
                    model.manifest().id
                )
            }
        }
    }

    fn new(engine: Arc<dyn SpeechEngine>, parakeet_installer: Option<ModelInstaller>) -> Self {
        Self {
            parakeet_installer,
            worker: Arc::new(SingleModelWorker::new(engine)),
            warmed: OnceCell::new(),
            cancelled: AtomicBool::new(false),
        }
    }

    fn factory(self: &Arc<Self>) -> TranscriberFactory {
        let speech = self.clone();
        Arc::new(move |source, _, epoch| {
            let speech = speech.clone();
            Box::pin(async move {
                speech
                    .warmed
                    .get_or_try_init(|| async {
                        let startup = speech.clone();
                        tokio::task::spawn_blocking(move || {
                            let engine = startup.worker.engine();
                            if let Some(installer) = &startup.parakeet_installer {
                                installer.verified_installation(&startup.cancelled)?;
                                engine.ensure_loaded_with_cancel(&startup.cancelled)?;
                            } else {
                                // Whisper verifies the exact manifest when loading. Do not hash the
                                // weights twice before admitting either audio source.
                                engine.ensure_loaded_with_cancel(&startup.cancelled)
                                    .map_err(|error| match error {
                                        SttError::Cancelled => anyhow::Error::from(error),
                                        _ => anyhow::anyhow!(
                                            "Could not load the selected Whisper model. Check or reinstall it in Speech settings."
                                        ),
                                    })?;
                            }
                            Ok::<_, anyhow::Error>(())
                        })
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|error| error.to_string())
                    })
                    .await?;
                Ok(Arc::new(WorkerTranscriberAdapter::new(
                    speech.worker.clone(),
                    source,
                    epoch.raw_value(),
                )) as Arc<dyn SpeechTranscribing>)
            })
        })
    }
}

fn fixture_provider(
    _: &freely_storage::AiPreferences,
    _: Arc<SharedRequestBudget>,
    _: bool,
) -> Arc<dyn LlmProviding> {
    Arc::new(fixture::FixtureProvider::new(fixture::evidence_marker(
        "network-error",
    )))
}

fn live_provider(
    preferences: &AppPreferences,
    bundle: &Path,
    directory: &Path,
    keychain_interaction: Arc<KeychainInteraction>,
    retirement: &SessionGrokRetirement,
) -> Result<(ProviderFactory, bool)> {
    let method = preferences.connection_method;
    let grok_build_connected = preferences.grok_build_connected;
    let client_id = if !DESKTOP_RELEASE && method == ConnectionMethod::Subscription {
        if preferences.subscription_client_id.is_empty() {
            bundled_client_id(bundle)
        } else {
            preferences.subscription_client_id.clone()
        }
    } else {
        String::new()
    };
    let use_grok_build = method == ConnectionMethod::Subscription && client_id.is_empty();
    let grok_retirement = if use_grok_build && grok_build_connected {
        Some(retirement.announce()?)
    } else {
        None
    };
    let credentials = if DESKTOP_RELEASE {
        KeychainCredentialStore::desktop_xai()
    } else {
        KeychainCredentialStore::default_xai()
    };
    let credentials = Arc::new(credentials.with_interaction(keychain_interaction.clone()));
    let grok_workspace = directory.join("GrokRuns");
    let factory: ProviderFactory = Arc::new(move |ai, budget, grok_build| {
        let configuration = XaiConfiguration::from(ai);
        let provider = match (method, DESKTOP_RELEASE || grok_build, &grok_retirement) {
            (ConnectionMethod::ApiKey, _, _) => {
                SelectedLlmProvider::build(credentials.clone(), false, configuration, budget)
            }
            (ConnectionMethod::Subscription, true, None) => {
                Err(GrokBuildError::SignInRequired.into())
            }
            (ConnectionMethod::Subscription, true, Some(retirement)) => {
                GrokBuildRuntime::installed_in(grok_workspace.clone())
                    .map(|runtime| {
                        SelectedLlmProvider::with_grok_runtime(
                            runtime.with_mac_retirement(retirement.clone()),
                            configuration,
                            budget,
                        )
                    })
                    .map_err(LlmError::from)
            }
            (ConnectionMethod::Subscription, false, _) => {
                OAuthTokenClient::with_keychain_interaction(
                    SubscriptionClientConfiguration {
                        client_id: client_id.clone(),
                        ..Default::default()
                    },
                    keychain_interaction.clone(),
                )
                .map(|client| {
                    SelectedLlmProvider::build_subscription(Arc::new(client), configuration, budget)
                })
                .map_err(LlmError::from)
            }
        };
        match provider {
            Ok(provider) => Arc::new(provider),
            Err(error) => Arc::new(UnavailableProvider(error)),
        }
    });
    Ok((factory, use_grok_build))
}

fn bundled_client_id(bundle: &Path) -> String {
    autoreleasepool(|_| {
        NSBundle::bundleWithPath(&NSString::from_str(&bundle.to_string_lossy()))
            .and_then(|bundle| {
                bundle.objectForInfoDictionaryKey(&NSString::from_str("FreelyOAuthClientID"))
            })
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|value| value.to_string())
            .unwrap_or_default()
    })
}

struct UnavailableProvider(LlmError);

impl LlmProviding for UnavailableProvider {
    fn stream(
        &self,
        _request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async { Err(self.0.clone()) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

struct SessionExit {
    terminal: SessionSnapshot,
    hidden_idle_end: bool,
    command_result: io::Result<()>,
}

async fn serve(
    mut receive: mpsc::Receiver<Input>,
    mut power_events: mpsc::UnboundedReceiver<PowerEvent>,
    launch_ready: oneshot::Receiver<()>,
    ui: Arc<SessionUi>,
    retirement: Arc<SessionGrokRetirement>,
    plan_endpoint: Option<PlanEndpoint>,
) -> Result<Option<SessionExit>> {
    let mut output = io::stdout();
    let mut applied = ui.applied.subscribe();
    let initial = tokio::select! {
        biased;
        power = power::next_interruption(&mut power_events) => {
            interrupted_preparation(&mut output, power)?;
            return Ok(None);
        }
        initial = async {
            launch_ready.await.ok()?;
            receive.recv().await
        } => initial,
    };
    let (
        revision,
        active,
        cloud_speech,
        context,
        plan_scope,
        settings_revision,
        transcription_only,
    ) = match initial {
        Some(Input::Command(SessionCommand::Initialize {
            revision,
            display_share_active,
            transcription_only,
            settings_revision,
            cloud_speech,
            context,
            plan,
        })) => (
            revision,
            display_share_active,
            cloud_speech,
            context,
            plan,
            settings_revision,
            transcription_only,
        ),
        Some(Input::Command(SessionCommand::SetDisplayShare { revision, active })) => (
            revision,
            active,
            None,
            MeetingStartContext::default(),
            None,
            None,
            false,
        ),
        Some(Input::Command(SessionCommand::End)) => return Ok(None),
        Some(Input::Disconnected(result)) => {
            result?;
            return Ok(None);
        }
        None => return Ok(None),
        _ => anyhow::bail!("Freely host omitted session initialization"),
    };
    anyhow::ensure!(context.is_valid(), "Invalid meeting context");
    // A new headless session may start after the host has already reported readiness.
    if active {
        anyhow::ensure!(
            ui.keychain_interaction.set_suppressed(true)?,
            "Freely could not apply the initial display-sharing Keychain mode"
        );
    }
    ui.request(revision, active);
    let opening = PreparedSession::open(
        &ui,
        cloud_speech,
        &retirement,
        plan_endpoint,
        plan_scope,
        settings_revision,
        transcription_only,
    );
    tokio::pin!(opening);
    let prepared = loop {
        let interrupted = tokio::select! {
            biased;
            power = power::next_interruption(&mut power_events) => Some(interrupted_preparation(&mut output, power)),
            input = receive.recv() => match input {
                Some(Input::Command(SessionCommand::End)) => Some(Ok(())),
                Some(Input::Disconnected(result)) => Some(result.map_err(anyhow::Error::from)),
                None => Some(Ok(())),
                Some(Input::Command(SessionCommand::SetDisplayShare { revision, active })) => {
                    ui.request(revision, active);
                    None
                }
                Some(Input::Tray(action)) if !ui.hidden_for_display_share() => {
                    write_message(&mut output, &SessionEvent::Action(action))
                        .err()
                        .map(|error| Err(error.into()))
                }
                _ => None,
            },
            result = &mut opening => break result,
        };
        if let Some(result) = interrupted {
            retirement.cancel_preparation(opening.as_mut()).await;
            result?;
            return Ok(None);
        }
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            publish(
                &mut output,
                SessionSnapshot {
                    status: "Stopped".into(),
                    error: Some(limited(&format!("{error:#}"), 2 * 1024).into()),
                    ..Default::default()
                },
            )?;
            return Ok(None);
        }
    };
    let PreparedSession {
        coordinator,
        preferences,
        speech,
        stopping,
        use_grok_build,
        transcription_only,
        screen_capture,
        cloud_speech,
    } = prepared;
    if let Some(power) = power::pending_interruption(&mut power_events) {
        interrupted_preparation(&mut output, Some(power))?;
        return Ok(None);
    }
    let hidden_idle_eligible = DESKTOP_RELEASE && speech.is_some() && transcription_only;
    let context = if transcription_only {
        MeetingStartContext::default()
    } else {
        context
    };
    if let Some(grant) = cloud_speech {
        coordinator.start_with_cloud_speech(
            preferences,
            context.notes,
            context.pinned_facts,
            transcription_only,
            use_grok_build,
            grant,
        );
    } else {
        coordinator.start(
            preferences,
            context.notes,
            context.pinned_facts,
            transcription_only,
            use_grok_build,
        );
    }
    let mut visuals = SessionVisuals {
        screen: ScreenContextSession::new(screen_capture),
        presentation: PresentationSession::new(&ui.presentation),
    };
    let mut latest = snapshot(
        &coordinator.slices,
        ui.presentation_revision()
            .map(|_| (&visuals.presentation, coordinator.active_epoch())),
        DESKTOP_RELEASE && !ui.hidden_for_display_share(),
    );
    latest.screen_context = visuals
        .screen
        .route(&coordinator, ui.hidden_for_display_share());
    latest.cloud_speech_active = coordinator.cloud_speech_recipient().is_some();
    latest.transcription_only = transcription_only;
    let mut explicit_end = false;
    let process = if coordinator.is_active() {
        let result = drive(
            &coordinator,
            &mut receive,
            &mut power_events,
            &mut output,
            &mut latest,
            &ui,
            &mut applied,
            &mut visuals,
        )
        .await;
        ui.audio_authorization.revoke_cloud_speech();
        visuals.screen.revoke(&coordinator);
        visuals.presentation.revoke();
        match result {
            Ok(ended_by_user) => {
                explicit_end = ended_by_user;
                latest.status = "Stopping".into();
                latest.screen_context = None;
                latest.presentation = None;
                latest.cloud_speech_active = false;
                latest.audio_source_retries.clear();
                publish(&mut output, latest)
            }
            Err(error) => Err(error),
        }
    } else {
        Ok(())
    };
    if process.as_ref().is_err_and(is_broken_pipe) {
        ui.audio_authorization.disconnect();
    }

    // End invalidates native/model acquisition before waiting for coordinator teardown.
    if let Some(speech) = &speech {
        speech.cancelled.store(true, Ordering::Release);
    }
    stopping.send_replace(true);
    let benchmark_session = scene_trace::enabled()
        .then(|| coordinator.slices.session_status.borrow().session_id)
        .flatten();
    coordinator.stop().await;
    if let Some(speech) = speech {
        speech.worker.shutdown();
    }
    scene_trace::export_automatic_help(benchmark_session).await;
    let terminal = snapshot(&coordinator.slices, None, false);
    let hidden_idle_end = hidden_idle_eligible
        && explicit_end
        && terminal.capture_ready
        && terminal.status == "Stopped"
        && terminal.error.is_none();
    Ok(Some(SessionExit {
        terminal,
        hidden_idle_end,
        command_result: process,
    }))
}

fn interrupted_preparation(output: &mut impl Write, event: Option<PowerEvent>) -> Result<()> {
    let error = if matches!(
        &event,
        Some(PowerEvent::DisplaySleep | PowerEvent::SessionInactive | PowerEvent::ScreenLocked)
    ) {
        "A system event interrupted meeting preparation. Start the meeting again."
    } else {
        "Sleep interrupted meeting preparation. Start the meeting again."
    };
    if let Some(PowerEvent::Sleep(acknowledge)) = event {
        let _ = acknowledge.try_send(());
    }
    publish(
        output,
        SessionSnapshot {
            status: "Stopped".into(),
            error: Some(error.into()),
            ..Default::default()
        },
    )?;
    Ok(())
}

fn pipe_closed(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if is_broken_pipe(&error) => Ok(()),
        result => result,
    }
}

fn is_broken_pipe(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
}

struct SessionVisuals<'a> {
    screen: ScreenContextSession,
    presentation: PresentationSession<'a>,
}

async fn drive(
    coordinator: &Arc<SessionCoordinator>,
    receive: &mut mpsc::Receiver<Input>,
    power_events: &mut mpsc::UnboundedReceiver<PowerEvent>,
    output: &mut (impl Write + Send),
    latest: &mut SessionSnapshot,
    ui: &SessionUi,
    applied: &mut watch::Receiver<Option<DisplayShare>>,
    visuals: &mut SessionVisuals<'_>,
) -> io::Result<bool> {
    let SessionVisuals {
        screen,
        presentation,
    } = visuals;
    publish(output, latest.clone())?;
    presentation.record_snapshot(latest.presentation.is_some());
    let cloud_meeting = latest.cloud_speech_active;
    let mut source_losses = screen.capture.source_losses();
    let mut ticks = tokio::time::interval(SNAPSHOT_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut power_pause = PowerPause::default();
    let mut pausing = None;
    let mut sleep_acknowledgement = None;
    loop {
        tokio::select! {
            biased;
            power = power_events.recv() => {
                let Some(power) = power else { return Ok(false) };
                if !power_pause.apply(&power) {
                    continue;
                }
                if let PowerEvent::Sleep(acknowledge) = power {
                    sleep_acknowledgement = Some(acknowledge);
                }
                screen.revoke(coordinator);
                presentation.revoke();
                if pausing.is_none() {
                    pausing = Some(Box::pin(coordinator.pause_for_system_event()));
                }
            }
            _ = async {
                if let Some(pause) = &mut pausing {
                    pause.await;
                }
            }, if pausing.is_some() => {
                pausing = None;
                if let Some(acknowledge) = sleep_acknowledgement.take() {
                    let _ = acknowledge.try_send(());
                }
            }
            input = receive.recv() => match input {
                Some(Input::Command(SessionCommand::End)) => return Ok(true),
                None => return Ok(false),
                Some(Input::Disconnected(result)) => return result.map(|()| false),
                Some(Input::Tray(action)) => {
                    if !ui.hidden_for_display_share() {
                        write_message(output, &SessionEvent::Action(action))?;
                    }
                }
                Some(Input::Command(SessionCommand::SetDisplayShare { revision, active })) => {
                    if active {
                        screen.revoke(coordinator);
                        presentation.revoke();
                    }
                    ui.request(revision, active);
                }
                Some(Input::Command(SessionCommand::ScreenContext { panel_revision, request })) => {
                    if let Some(event) = screen.request(
                        coordinator,
                        panel_revision,
                        request,
                        ui.hidden_for_display_share() || power_pause.interrupted() || latest.transcription_only,
                        || {
                            if !screen_capture_authorized() {
                                presentation.revoke();
                            }
                            ui.request_screen_permission()
                        },
                    ) {
                        write_message(output, &event)?;
                    }
                }
                Some(Input::Command(SessionCommand::RevokeScreenContext { panel_revision, retire_panel })) => {
                    screen.revoke_from_host(coordinator, panel_revision, retire_panel);
                }
                Some(Input::Command(SessionCommand::Presentation { panel_revision, request })) => {
                    if let Some(event) = presentation.request(
                        coordinator,
                        latest,
                        panel_revision,
                        request,
                        ui.presentation_revision().filter(|_| !power_pause.interrupted()),
                        || ui.request_screen_permission(),
                    ) {
                        write_message(output, &event)?;
                    }
                }
                Some(Input::Command(SessionCommand::SaveTranscriptAndEnd(export))) => {
                    let result = if DESKTOP_RELEASE && !ui.hidden_for_display_share() {
                        transcript_export::save(&coordinator.slices, &export)
                    } else {
                        Err(TranscriptExportError::Unavailable)
                    };
                    if result.is_ok() {
                        ui.audio_authorization.revoke_cloud_speech();
                    }
                    write_message(output, &SessionEvent::TranscriptExportResult(result))?;
                    if result.is_ok() {
                        return Ok(true);
                    }
                }
                Some(Input::Command(SessionCommand::SaveDiagnostics { panel_revision, export })) => {
                    let result = if DESKTOP_RELEASE && !ui.hidden_for_display_share() {
                        save_diagnostics(&coordinator.slices, &export)
                    } else {
                        Err(TranscriptExportError::Unavailable)
                    };
                    write_message(output, &SessionEvent::DiagnosticsSaved {
                        panel_revision,
                        reply: DiagnosticsReply { request_id: export.request_id, result },
                    })?;
                }
                Some(Input::Command(command)) if power_pause.stale_toggle(&command) => {}
                Some(Input::Command(command @ (SessionCommand::TogglePause { .. }
                    | SessionCommand::TogglePauseIf { .. }))) if power_pause.interrupted() => {
                    let resume = matches!(&command, SessionCommand::TogglePause { .. })
                        || (matches!(&command, SessionCommand::TogglePauseIf { was_paused: true, .. })
                            && coordinator.phase() == SessionPhase::Paused);
                    if resume && power_pause.can_resume(pausing.is_none()) {
                        // The coordinator preserves individual source pauses
                        // and can retry failed inputs even if none were running.
                        handle(coordinator, command);
                        if coordinator.phase() != SessionPhase::Paused {
                            power_pause.resumed();
                        }
                    }
                }
                Some(Input::Command(command @ (SessionCommand::ToggleMicrophone { .. }
                    | SessionCommand::ToggleSystemAudio { .. }))) if power_pause.interrupted() => {
                    if power_pause.can_resume(pausing.is_none()) {
                        handle(coordinator, command);
                        if coordinator.phase() != SessionPhase::Paused {
                            power_pause.resumed();
                        }
                    }
                }
                Some(Input::Command(SessionCommand::ToggleSourceIf { source, was_paused, .. })) => {
                    if DESKTOP_RELEASE && !ui.hidden_for_display_share() && !power_pause.interrupted() {
                        coordinator.toggle_source_if(match source {
                            MeetingAudioSource::Microphone => AudioSource::LocalUser,
                            MeetingAudioSource::SystemAudio => AudioSource::SystemAudio,
                        }, was_paused);
                    }
                }
                Some(Input::Command(SessionCommand::RetryAudioSource(retry))) => {
                    let current = audio_source_retries(
                        &coordinator.slices.session_status.borrow(),
                        DESKTOP_RELEASE && !ui.hidden_for_display_share() && !power_pause.interrupted(),
                    );
                    if current.contains(&retry) {
                        coordinator.resume_failed_source(match retry.source {
                            MeetingAudioSource::Microphone => AudioSource::LocalUser,
                            MeetingAudioSource::SystemAudio => AudioSource::SystemAudio,
                        });
                    }
                }
                Some(Input::Command(SessionCommand::Ask { .. } | SessionCommand::QuickAction { .. }
                    | SessionCommand::RetryAnswer { .. })) if power_pause.interrupted() || latest.transcription_only => {}
                Some(Input::Command(SessionCommand::EditAnswer { .. }))
                    if ui.hidden_for_display_share() || power_pause.interrupted() => {}
                Some(Input::Command(command)) => handle(coordinator, command),
            },
            result = screen.next_work() => {
                if let Some(event) = screen.finish_work(coordinator, result,
                    ui.hidden_for_display_share() || power_pause.interrupted()) {
                    write_message(output, &event)?;
                }
            }
            result = presentation.next_work() => {
                let revision = ui.presentation_revision().filter(|_| !power_pause.interrupted());
                if let Some(event) = presentation.finish_work(coordinator, result, revision) {
                    write_message(output, &event)?;
                }
            }
            changed = source_losses.changed() => {
                if changed.is_ok() {
                    let loss = source_losses.borrow_and_update().clone();
                    if let Some(loss) = loss.filter(|loss| screen.capture.is_current_loss(loss)) {
                        if let Some(route) = screen.route(coordinator,
                            ui.hidden_for_display_share() || power_pause.interrupted()) {
                            if let Some(event) = screen.invalidate(coordinator, &route, screen_context::native_failure(loss.error)) {
                                write_message(output, &event)?;
                            }
                        } else {
                            screen.revoke(coordinator);
                        }
                    }
                }
            }
            _ = applied.changed() => {
                if let Some(DisplayShare { revision, active }) = *applied.borrow_and_update() {
                    write_message(output, &SessionEvent::DisplayShareApplied { revision, active })?;
                }
            }
            _ = ticks.tick() => {
                let presentation_revision =
                    ui.presentation_revision().filter(|_| !power_pause.interrupted());
                presentation.recheck_source(presentation_revision);
                let mut current = snapshot(
                    &coordinator.slices,
                    presentation_revision
                        .map(|_| (&*presentation, coordinator.active_epoch())),
                    DESKTOP_RELEASE && !ui.hidden_for_display_share() && !power_pause.interrupted(),
                );
                current.screen_context =
                    screen.route(coordinator, ui.hidden_for_display_share() || power_pause.interrupted());
                current.cloud_speech_active = coordinator.cloud_speech_recipient().is_some();
                current.cloud_speech_revoked = cloud_meeting && !current.cloud_speech_active;
                current.transcription_only = latest.transcription_only;
                current.power_revision =
                    power_pause.visible_revision(latest.power_revision, pausing.is_none());
                if let Some(event) = screen.tick(coordinator, current.screen_context.as_ref()) {
                    write_message(output, &event)?;
                }
                let presentation_available = current.presentation.is_some();
                if *latest != current || presentation.snapshot_revision_changed(presentation_available) {
                    *latest = current;
                    publish(output, latest.clone())?;
                    presentation.record_snapshot(presentation_available);
                }
            }
        }
    }
}

fn handle(coordinator: &Arc<SessionCoordinator>, command: SessionCommand) {
    match command {
        SessionCommand::End
        | SessionCommand::Initialize { .. }
        | SessionCommand::SetDisplayShare { .. }
        | SessionCommand::ScreenContext { .. }
        | SessionCommand::RevokeScreenContext { .. }
        | SessionCommand::Presentation { .. }
        | SessionCommand::SaveTranscriptAndEnd(_)
        | SessionCommand::SaveDiagnostics { .. }
        | SessionCommand::ToggleSourceIf { .. }
        | SessionCommand::RetryAudioSource(_) => {}
        SessionCommand::RevokeCloudSpeech => {
            coordinator.revoke_cloud_speech();
        }
        SessionCommand::Ask { question } => coordinator.answer_now(&question, false, false),
        SessionCommand::QuickAction { action } => coordinator.quick_action(match action {
            MeetingQuickAction::Hint => QuickAction::Hint,
            MeetingQuickAction::Say => QuickAction::Say,
            MeetingQuickAction::Clarify => QuickAction::Clarify,
            MeetingQuickAction::Summary => QuickAction::Summary,
        }),
        SessionCommand::StopAnswer { generation } => {
            coordinator.stop_answer(GenerationId::from_uuid(Uuid::from_bytes(generation)));
        }
        SessionCommand::RetryAnswer { generation } => {
            coordinator.retry_answer(GenerationId::from_uuid(Uuid::from_bytes(generation)), None);
        }
        SessionCommand::EditAnswer { generation, edit } => {
            use freely_mac_host::protocol::AnswerEdit;
            let edit = match edit {
                AnswerEdit::Freeze => freely_app::AnswerEdit::Freeze,
                AnswerEdit::Unfreeze => freely_app::AnswerEdit::Unfreeze,
                AnswerEdit::Clear => freely_app::AnswerEdit::Clear,
                AnswerEdit::Detailed => freely_app::AnswerEdit::Detailed,
            };
            coordinator
                .edit_displayed_answer(GenerationId::from_uuid(Uuid::from_bytes(generation)), edit);
        }
        SessionCommand::TogglePause { .. } => coordinator.pause_or_resume(),
        SessionCommand::TogglePauseIf { was_paused, .. } => {
            coordinator.pause_or_resume_if(was_paused)
        }
        SessionCommand::ToggleMicrophone { .. } => {
            coordinator.toggle_source(AudioSource::LocalUser)
        }
        SessionCommand::ToggleSystemAudio { .. } => {
            coordinator.toggle_source(AudioSource::SystemAudio)
        }
    }
}

fn publish(output: &mut impl Write, snapshot: SessionSnapshot) -> io::Result<()> {
    write_message(output, &SessionEvent::Snapshot(snapshot))
}

fn audio_activity(session: &SessionStatusSlice, source: AudioSource) -> AudioSourceActivity {
    match session.sources.get(&source) {
        Some(SourceStatus::Preparing) => AudioSourceActivity::Starting,
        Some(SourceStatus::Paused) => AudioSourceActivity::Paused,
        Some(SourceStatus::Failed(_)) => AudioSourceActivity::Unavailable,
        Some(SourceStatus::Running) => match session.input_levels.get(&source) {
            Some(AudioInputLevel::NoAudio) => AudioSourceActivity::NoAudio,
            Some(AudioInputLevel::Quiet) => AudioSourceActivity::Quiet,
            Some(AudioInputLevel::Low) => AudioSourceActivity::Low,
            Some(AudioInputLevel::Medium) => AudioSourceActivity::Medium,
            Some(AudioInputLevel::High) => AudioSourceActivity::High,
            None | Some(AudioInputLevel::Waiting) => AudioSourceActivity::Waiting,
        },
        None | Some(SourceStatus::Stopped) => AudioSourceActivity::Off,
    }
}

fn audio_source_retries(session: &SessionStatusSlice, allowed: bool) -> Vec<AudioSourceRetry> {
    let Some(session_id) = session.session_id.filter(|_| {
        allowed
            && matches!(
                session.phase,
                SessionPhase::Running | SessionPhase::Recovering
            )
    }) else {
        return Vec::new();
    };
    AudioSource::ALL
        .into_iter()
        .filter(|source| matches!(session.sources.get(source), Some(SourceStatus::Failed(_))))
        .map(|source| AudioSourceRetry {
            session_id: session_id.to_string(),
            source: match source {
                AudioSource::LocalUser => MeetingAudioSource::Microphone,
                AudioSource::SystemAudio => MeetingAudioSource::SystemAudio,
            },
        })
        .collect()
}

fn save_diagnostics(
    slices: &AppStateSlices,
    export: &DiagnosticsExport,
) -> Result<(), TranscriptExportError> {
    let DiagnosticsOwner::Session { session_id } = &export.owner else {
        return Err(TranscriptExportError::Unavailable);
    };
    let state = {
        let status = slices.session_status.borrow();
        if !status
            .session_id
            .is_some_and(|id| id.to_string() == *session_id)
        {
            return Err(TranscriptExportError::Unavailable);
        }
        let phase = match status.phase {
            SessionPhase::Preparing => "preparing",
            SessionPhase::Running => "running",
            SessionPhase::Paused => "paused",
            SessionPhase::Recovering => "recovering",
            SessionPhase::Idle | SessionPhase::Stopping => {
                return Err(TranscriptExportError::Unavailable);
            }
        };
        [
            ("scope", DiagnosticValue::state("meeting")),
            ("phase", DiagnosticValue::state(phase)),
            (
                "captureStarted",
                DiagnosticValue::flag(status.capture_started),
            ),
            ("sourceCount", DiagnosticValue::int(status.sources.len())),
            (
                "elapsedSeconds",
                DiagnosticValue::number(status.elapsed_seconds),
            ),
            ("hasError", DiagnosticValue::flag(status.error.is_some())),
        ]
        .into_iter()
        .collect()
    };
    macos_diagnostics::save_report(&export.destination, state)
}

fn snapshot(
    slices: &AppStateSlices,
    presentation: Option<(&PresentationSession<'_>, SessionEpoch)>,
    allow_audio_retry: bool,
) -> SessionSnapshot {
    let (
        status,
        session_error,
        elapsed_seconds,
        session_id,
        diagnostics_session_id,
        capture_ready,
        system_paused,
        microphone_activity,
        system_audio_activity,
        audio_source_retries,
    ) = {
        let session = slices.session_status.borrow();
        let status = match session.phase {
            SessionPhase::Idle => "Stopped",
            SessionPhase::Preparing => "Preparing",
            SessionPhase::Running => "Running",
            SessionPhase::Paused => "Paused",
            SessionPhase::Recovering => "Recovering",
            SessionPhase::Stopping => "Stopping",
        };
        (
            status.to_string(),
            session
                .error
                .as_deref()
                .map(|error| limited(error, 2048).into()),
            session.elapsed_seconds as u64,
            session.session_id,
            session
                .session_id
                .filter(|_| {
                    DESKTOP_RELEASE
                        && !matches!(session.phase, SessionPhase::Idle | SessionPhase::Stopping)
                })
                .map(|id| id.to_string()),
            session.capture_started,
            session.system_paused,
            audio_activity(&session, AudioSource::LocalUser),
            audio_activity(&session, AudioSource::SystemAudio),
            audio_source_retries(&session, allow_audio_retry),
        )
    };
    let export_id = session_id
        .filter(|_| {
            DESKTOP_RELEASE && matches!(status.as_str(), "Running" | "Paused" | "Recovering")
        })
        .map(|id| id.to_string());
    let trace_scene = scene_trace::enabled();
    let (
        answer,
        answer_controls,
        answer_scene,
        generation_status,
        answer_error,
        summary_export,
        presentation_status,
    ) = {
        let slice = slices.answer.borrow();
        let displayed = slice.presentation.displayed();
        (
            displayed
                .map(|answer| panel_answer(&answer.text))
                .unwrap_or_default(),
            AnswerControls {
                displayed: displayed.map(|answer| *answer.id().raw_value().as_bytes()),
                frozen: slice.presentation.is_pinned(),
                new_answer_available: slice.controls.new_answer_available,
                can_detail: slice.can_detail(),
                stop: slice
                    .controls
                    .stop
                    .map(|generation| *generation.raw_value().as_bytes()),
                retry: slice.controls.retry.map(|retry| match retry {
                    freely_app::AnswerRetry::Text(generation) => {
                        AnswerRetry::Text(*generation.raw_value().as_bytes())
                    }
                    freely_app::AnswerRetry::Screen(generation) => {
                        AnswerRetry::Screen(*generation.raw_value().as_bytes())
                    }
                }),
            },
            displayed
                .filter(|_| trace_scene)
                .map(|answer| AnswerSceneIdentity {
                    generation_id: answer.id().raw_value().to_string(),
                    completed: answer.lifecycle == AnswerLifecycle::Completed,
                }),
            limited(&slice.diagnostics.status, 2048).into(),
            displayed
                .and_then(|answer| answer.error.as_ref())
                .map(|error| limited(&error.user_action, 2048).into()),
            export_id
                .as_deref()
                .and_then(|id| transcript_export::summary_target(&slice, id)),
            presentation
                .zip(export_id.as_ref())
                .map(|((output, epoch), session_id)| {
                    output.status(
                        session_id.clone(),
                        presentation::eligible_answer(&slice, epoch),
                    )
                }),
        )
    };
    let (transcript, transcript_segments) = {
        let retained = slices.transcript.borrow();
        (
            transcript_export::panel_excerpt(&retained, trace_scene),
            retained.segments.len(),
        )
    };
    let transcript_export_id = export_id.filter(|_| !transcript.is_empty());
    let audio_seconds: f64 = slices
        .source_metrics
        .borrow()
        .metrics
        .values()
        .map(|metrics| metrics.analysis_seconds)
        .sum();
    SessionSnapshot {
        status,
        transcription_only: false,
        capture_ready,
        system_paused,
        microphone_activity,
        system_audio_activity,
        audio_source_retries,
        error: session_error.or(answer_error),
        answer,
        answer_controls,
        answer_scene,
        transcript,
        transcript_segments,
        transcript_export_id,
        diagnostics_session_id,
        summary_export,
        audio_seconds: (audio_seconds * 10.0).floor() / 10.0,
        elapsed_seconds,
        generation_status,
        screen_context: None,
        presentation: presentation_status,
        power_revision: 0,
        cloud_speech_active: false,
        cloud_speech_revoked: false,
    }
}

fn limited(text: &str, maximum_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(maximum_bytes)]
}

fn panel_answer(text: &str) -> String {
    // Keep the original worst-case JSON budget, while letting Copy include
    // complete answers up to the coordinator's 128 KiB limit. Only control
    // bytes can cost more than two bytes per input byte when escaped.
    let guaranteed = presentation::PUBLISHED_ANSWER_BYTES;
    if text.len() <= guaranteed {
        return text.to_owned();
    }
    let mut remaining = 6 * guaranteed;
    for (offset, byte) in text.bytes().enumerate() {
        let bytes = match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
            0..=31 => 6,
            _ => 1,
        };
        if remaining < bytes {
            return format!("{}…", limited(text, offset.saturating_sub(3)));
        }
        remaining -= bytes;
    }
    text.to_owned()
}

#[cfg(test)]
mod audio_source_retry_tests {
    use super::*;
    use freely_core::{AppError, AppErrorCategory, AppErrorDomain, SessionId};

    #[test]
    fn desktop_start_rejects_missing_or_replaced_settings_even_without_a_plan() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        assert!(committed_meeting_settings(&store, None, false).is_err());
        let mut selected = freely_storage::DesktopSettings::default();
        store.open_writer().unwrap().save(&selected).unwrap();
        let revision = store.read_with_revision().unwrap().1;
        assert_eq!(
            committed_meeting_settings(&store, revision, false).unwrap(),
            selected
        );
        assert!(committed_meeting_settings(&store, None, false).is_err());
        selected.preferences.audio.system_audio_enabled = true;
        selected.preferences.audio.system_scope = SystemAudioScope::AllSystemAudio;
        store.open_writer().unwrap().save(&selected).unwrap();
        assert!(committed_meeting_settings(&store, revision, false).is_err());
        let next = store.read_with_revision().unwrap().1;
        assert_eq!(
            committed_meeting_settings(&store, next, false).unwrap(),
            selected
        );
        selected.api_answer = Some(freely_storage::ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::OpenAi,
            "fixture".into(),
        ));
        store.open_writer().unwrap().save(&selected).unwrap();
        assert!(committed_meeting_settings(&store, next, false).is_err());
    }

    #[test]
    fn one_meeting_can_skip_answers_without_disconnecting_or_changing_speech() {
        use freely_storage::{
            ApiAnswerProvider, ApiAnswerSettings, CloudSpeechProvider, CloudSpeechRegion,
            CloudSpeechSettings, DesktopSettings,
        };
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut saved = DesktopSettings::default();
        saved.api_answer = Some(ApiAnswerSettings::new(
            ApiAnswerProvider::OpenAi,
            "fixture".into(),
        ));
        saved.approve_automatic_answers(true).unwrap();
        saved.set_speculative_answers(true).unwrap();
        saved.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "exact-model".into(),
        ));
        store.open_writer().unwrap().save(&saved).unwrap();
        let revision = store.read_with_revision().unwrap().1;
        let one = committed_meeting_settings(&store, revision, true).unwrap();
        assert!(one.same_answer_routes(&DesktopSettings::default()));
        assert!(!one.preferences.ai.automatic_answers);
        assert!(!one.preferences.ai.local_speech_triggers_answers);
        assert!(!one.preferences.ai.experimental_speculation);
        assert_eq!(one.preferences.audio, saved.preferences.audio);
        assert_eq!(one.cloud_speech, saved.cloud_speech);
        assert_eq!(
            committed_meeting_settings(&store, revision, false).unwrap(),
            saved
        );
    }

    #[test]
    fn panel_keeps_long_answers_for_copy_without_growing_the_ipc_budget() {
        let normal = "Ответ\n\"quoted\" \\ ".repeat(6_000);
        assert!(normal.len() > presentation::PUBLISHED_ANSWER_BYTES);
        assert_eq!(panel_answer(&normal), normal);
        let escaped = "\u{01}".repeat(128 * 1024);
        let excerpt = panel_answer(&escaped);
        assert!(excerpt.ends_with('…'));
        assert!(
            serde_json::to_vec(&excerpt).unwrap().len()
                <= 6 * presentation::PUBLISHED_ANSWER_BYTES + 2
        );
    }

    #[test]
    fn control_reader_cuts_off_cloud_pcm_before_session_handles_stop_or_disconnect() {
        use freely_audio::AudioIngress;
        use std::os::unix::net::UnixStream;

        for stop in [
            Some(SessionCommand::RevokeCloudSpeech),
            Some(SessionCommand::End),
            None,
        ] {
            let authorization = Arc::new(AudioAuthorization::default());
            let ingress = AudioIngress::with_admission(authorization.cloud_speech_admission());
            let (send, mut events) = mpsc::channel(4);
            let (mut host, session) = UnixStream::pair().unwrap();
            let reader = std::thread::spawn(move || {
                read_commands(io::BufReader::new(session), send, authorization);
            });
            write_message(
                &mut host,
                &SessionCommand::TogglePause { power_revision: 0 },
            )
            .unwrap();
            assert!(matches!(
                events.blocking_recv(),
                Some(Input::Command(SessionCommand::TogglePause { .. }))
            ));
            ingress.offer(&[0.5], 16_000.0, 1.0);
            assert!(ingress.snapshot().queued_seconds > 0.0);
            if let Some(command) = stop {
                write_message(&mut host, &command).unwrap();
                assert!(matches!(events.blocking_recv(), Some(Input::Command(_))));
            } else {
                host.shutdown(std::net::Shutdown::Write).unwrap();
                assert!(matches!(
                    events.blocking_recv(),
                    Some(Input::Disconnected(Ok(())))
                ));
            }
            assert!(ingress.drain_batch().frames.is_empty());
            assert!(!ingress.is_accepting());
            drop(host);
            reader.join().unwrap();
        }
    }

    #[test]
    fn retry_scope_offers_only_the_failed_source_in_the_current_meeting() {
        let session_id = SessionId::new().raw_value();
        let failed = SourceStatus::Failed(AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            "Selected microphone disconnected",
            "source_unavailable",
        ));
        let mut status = SessionStatusSlice {
            session_id: Some(session_id),
            phase: SessionPhase::Running,
            sources: [
                (AudioSource::LocalUser, failed.clone()),
                (AudioSource::SystemAudio, SourceStatus::Running),
            ]
            .into_iter()
            .collect(),
            ..SessionStatusSlice::default()
        };
        let microphone = AudioSourceRetry {
            session_id: session_id.to_string(),
            source: MeetingAudioSource::Microphone,
        };
        assert_eq!(audio_source_retries(&status, true), [microphone.clone()]);
        assert!(audio_source_retries(&status, false).is_empty());
        status.phase = SessionPhase::Paused;
        assert!(audio_source_retries(&status, true).is_empty());

        status.phase = SessionPhase::Recovering;
        status.session_id = Some(SessionId::new().raw_value());
        assert!(!audio_source_retries(&status, true).contains(&microphone));
        status
            .sources
            .insert(AudioSource::LocalUser, SourceStatus::Paused);
        status.sources.insert(AudioSource::SystemAudio, failed);
        assert_eq!(
            audio_source_retries(&status, true),
            [AudioSourceRetry {
                session_id: status.session_id.unwrap().to_string(),
                source: MeetingAudioSource::SystemAudio,
            }]
        );
    }
}

#[cfg(test)]
mod diagnostics_tests {
    use super::*;
    use freely_core::SessionId;

    #[test]
    fn diagnostics_require_the_current_session_and_export_only_typed_state() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("diagnostics.json");
        let session_id = SessionId::new().raw_value();
        let slices = AppStateSlices::new();
        let mut export = DiagnosticsExport {
            request_id: 1,
            owner: DiagnosticsOwner::Session {
                session_id: SessionId::new().raw_value().to_string(),
            },
            destination: destination.to_str().unwrap().into(),
        };
        slices.session_status.send_modify(|status| {
            status.phase = SessionPhase::Paused;
            status.session_id = Some(session_id);
            status.capture_started = true;
            status.error = Some("synthetic sensitive meeting error".into());
        });
        assert_eq!(
            save_diagnostics(&slices, &export),
            Err(TranscriptExportError::Unavailable)
        );
        assert!(!destination.exists());

        export.owner = DiagnosticsOwner::Session {
            session_id: session_id.to_string(),
        };
        save_diagnostics(&slices, &export).unwrap();
        let text = std::fs::read_to_string(destination).unwrap();
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["state"]["scope"].as_str(), Some("meeting"));
        assert_eq!(report["state"]["phase"].as_str(), Some("paused"));
        assert_eq!(report["state"]["hasError"].as_str(), Some("true"));
        assert!(!text.contains("synthetic sensitive meeting error"));
    }
}

#[cfg(all(test, not(feature = "whisper-local")))]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_whisper_selection_requires_a_whisper_build() {
        let root = tempfile::tempdir().unwrap();
        let id = "whisper-base-q5_1";
        let selection = ResolvedLocalSpeech::resolve_whisper(id, root.path()).unwrap();
        let error = Speech::resolve(selection, Path::new("FreelySession"), "ru")
            .err()
            .unwrap();
        assert!(error.to_string().contains(&format!(
            "Whisper model {id} needs a Freely build with Whisper support"
        )));
    }
}
