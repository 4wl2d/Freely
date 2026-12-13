use crate::api_answers::{Action as ApiAnswerAction, Finished as ApiAnswerFinished};
use crate::appearance::{self, DisplayOptionsWatch, DEFAULT_REM};
use crate::export_dialog::ExportDialog;
use crate::local_answers::{Action as LocalAnswerAction, Finished as LocalAnswerFinished};
use crate::model::{
    ModelAction, ModelControl, ModelControlOrigin, ModelController, ModelPreparation, ModelState,
};
use crate::native::meeting_accessibility::{
    AnswerControl, MeetingAudioControl, MeetingAudioRetryControl,
};
use crate::native::{InstructionsHost, NativePanel};
use crate::placement::{PanelPlacement, ScreenChangeWatch};
use crate::preparation::Preparation;
use crate::settings_window::{
    AnswerSettingsEditor, SettingsScope, SettingsSection, SettingsWindow, SharingPreparation,
};
use crate::view::answer_models_settings::{AnswerLanguageControl, AnswerLanguageSettings};
use crate::view::chatgpt_settings::{
    Action as ChatGptSettingsAction, Received as ChatGptSettingsReceived,
};
use crate::view::cloud_speech_ui::{Action as CloudSpeechAction, Finished as CloudSpeechFinished};
use crate::view::custom_answers::{Action as CustomAnswerAction, Finished as CustomAnswerFinished};
use crate::view::grok_build_settings::{
    Action as GrokBuildSettingsAction, Received as GrokBuildSettingsReceived,
};
use crate::view::meeting_context::Action as MeetingContextAction;
use crate::view::presentation::Action as PresentationPickerAction;
use crate::view::screen_context::Action as ScreenPickerAction;
use crate::view::whisper_language::WhisperLanguageControl;
use crate::view::{
    DiagnosticsOrigin, EndChoice, EndChoiceEffect, PanelView, SavedConnections, UpdateNotice,
};
use crate::welcome::{self, SetupPage};
use anyhow::{bail, ensure, Context as _};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::macos_diagnostics;
use freely_desktop::macos_status_item::StatusItem;
use freely_desktop::updates::{self, UpdateStatus};
use freely_diag::DiagnosticValue;
use freely_mac_host::protocol::{
    read_message, write_message, AnswerRetry, HintShortcutState, MeetingContextSettings,
    MeetingLanguage, MeetingPreparation, MeetingStart, PanelCommand, PanelEvent, PanelSnapshot,
    PassiveFocusReport, Route, ScreenContextRequest, SessionSnapshot, ShellAction,
    TranscriptExport, TranscriptExportError,
};
use freely_mac_host::protocol::{
    AnswerEdit, AnswerGenerationId, DiagnosticsReply, MeetingShortcut,
};
use freely_platform_mac::panel::{
    frontmost_app_pid, is_current_app_active, set_accessory_activation_policy, PassiveFocusWatch,
};
use freely_storage::{DesktopLocalSpeechModel, PanelGeometry, ShortcutChord};
use freely_stt::ModelInstallProgress;
use gpui::{
    px, size, App, AppContext, Application, AsyncApp, Bounds, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowId, WindowKind, WindowOptions,
};
use objc2::rc::{autoreleasepool, Weak};
use objc2_app_kit::{NSTextInputClient, NSWindow};
use objc2_foundation::MainThreadMarker;
use std::io::{self, BufReader};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{
    mpsc::{self, UnboundedReceiver, UnboundedSender},
    oneshot,
};
use uuid::Uuid;

const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 520.0;
pub const EDITOR_HEIGHT: f64 = 62.0;
const UPDATE_COUNT: usize = 100;
const UPDATE_CADENCE: Duration = Duration::from_millis(40);
#[derive(Clone)]
enum IdleMenuAction {
    Shell(ShellAction),
    Settings,
    CheckUpdates,
}

const IDLE_MENU: &[(&str, IdleMenuAction)] = &[
    (
        "Focus question",
        IdleMenuAction::Shell(ShellAction::FocusQuestion),
    ),
    ("Start session", IdleMenuAction::Shell(ShellAction::Start)),
    ("Hide Freely", IdleMenuAction::Shell(ShellAction::Hide)),
];
const DESKTOP_IDLE_MENU_EN: &[(&str, IdleMenuAction)] = &[
    ("Prepare meeting", IdleMenuAction::Shell(ShellAction::Show)),
    ("Settings…", IdleMenuAction::Settings),
    ("Check for Updates…", IdleMenuAction::CheckUpdates),
    ("Hide Freely", IdleMenuAction::Shell(ShellAction::Hide)),
];
const DESKTOP_IDLE_MENU_RU: &[(&str, IdleMenuAction)] = &[
    (
        "Подготовка к встрече",
        IdleMenuAction::Shell(ShellAction::Show),
    ),
    ("Настройки…", IdleMenuAction::Settings),
    ("Проверить обновления…", IdleMenuAction::CheckUpdates),
    ("Скрыть Freely", IdleMenuAction::Shell(ShellAction::Hide)),
];

pub enum Message {
    Actions(freely_desktop::action_menu::Input),
    CopyDisplayedAnswer,
    FocusReading,
    SelectAllReading,
    CopySelection(Option<Uuid>),
    SetPositionLock(bool),
    OpenSettingsSection(SettingsSection),
    Command(PanelCommand),
    RefreshAppearance,
    Action(ShellAction),
    DisplayedAnswer(AnswerAction, AnswerGenerationId),
    SelectRoute(Route),
    FocusPanelControl {
        backwards: bool,
    },
    FocusProviderField(crate::native::provider_fields::Field),
    JumpToLatest,
    SetCompactMeeting(bool),
    PanelDragStarted {
        origin: [f64; 2],
        compact: bool,
    },
    PollPanelDrag(u64),
    DisplaysChanged,
    ConfirmEnd,
    MeetingAudio(MeetingAudioControl),
    RetryMeetingAudio(MeetingAudioRetryControl),
    ScreenContext(ScreenPickerAction),
    Presentation(PresentationPickerAction),
    SubmitDraft(Option<Uuid>, Option<String>),
    Welcome(welcome::Action),
    RequestStartPrepared,
    StartPrepared(MeetingStart),
    SetupChoice(crate::preparation::SetupChoice),
    SetHintShortcut {
        expected: Option<ShortcutChord>,
        selected: Option<ShortcutChord>,
    },
    SetPanelOpacity {
        expected: f64,
        selected: f64,
    },
    SetAppearanceSettingsOpen(bool),
    OpenMeetingPrivacy,
    OpenNextMeetingAnswerLanguage,
    CloseSettingsWindow(WindowId),
    SelectSettingsSection(WindowId, SettingsSection),
    RefreshSettingsSpeechSources(WindowId),
    ConfigureSpeechFromSettings(WindowId),
    ChooseSettingsSpeechLanguage(WindowId, freely_mac_host::protocol::WhisperLanguage),
    OpenAnswerEditorFromSettings(WindowId, AnswerSettingsEditor),
    EditAnswerOption(WindowId, Uuid, freely_desktop::answer_preferences::Action),
    ChooseAnswerLanguage(AnswerLanguageControl),
    ChooseNextWhisperLanguage(WhisperLanguageControl),
    PrepareDisplayShare(WindowId),
    TestDisplayShareRecovery(WindowId),
    EnableDisplayShareRecovery(WindowId),
    ChooseTextSize(u8),
    MeetingContext(MeetingContextAction),
    SettingsMeetingContext(WindowId, MeetingContextAction),
    ProfileImported(
        WindowId,
        Uuid,
        Result<Option<String>, freely_storage::PreferencesError>,
    ),
    ModelControl(ModelControl),
    ModelProgress(Arc<()>, ModelInstallProgress),
    ModelFinished(Arc<()>, ModelState),
    LocalAnswer(LocalAnswerAction),
    LocalAnswerFinished(u64, LocalAnswerFinished),
    ApiAnswer(ApiAnswerAction),
    ApiAnswerFinished(u64, ApiAnswerFinished),
    CustomAnswer(CustomAnswerAction),
    CustomAnswerFinished(u64, CustomAnswerFinished),
    ChatGptSettings(ChatGptSettingsAction),
    GrokBuildSettings(GrokBuildSettingsAction),
    CloudSpeech(CloudSpeechAction),
    CloudSpeechFinished(u64, CloudSpeechFinished),
    EndChoice(Uuid, EndChoice),
    TranscriptDestination(
        Uuid,
        Result<Option<TranscriptExport>, TranscriptExportError>,
    ),
    ChooseDiagnostics(DiagnosticsOrigin),
    DiagnosticsDestination {
        request_id: u64,
        result: Result<Option<String>, TranscriptExportError>,
    },
    IdleMenuLanguageChanged(MeetingLanguage),
    CheckUpdates,
    UpdateChecked(u64, Option<UpdateStatus>),
    ProbeFinished,
    ParentClosed,
}

struct InitialPanel {
    revision: u64,
    snapshot: PanelSnapshot,
    session: SessionSnapshot,
    session_running: bool,
    preparation: Option<MeetingPreparation>,
    answer_language: Option<String>,
    local_speech: DesktopLocalSpeechModel,
    meeting_context: Option<MeetingContextSettings>,
    connections: SavedConnections,
    focus_question: bool,
    hint_shortcut: Option<HintShortcutState>,
    panel_opacity: Option<f64>,
    text_size_percent: u8,
    compact_placement: Option<PanelGeometry>,
    expanded_placement: Option<PanelGeometry>,
    position_locked: bool,
    passive_probe: Option<PassiveProbe>,
}

pub fn run() -> anyhow::Result<()> {
    let mut input = BufReader::new(io::stdin());
    let Some(PanelCommand::Show {
        revision,
        snapshot,
        session,
        session_running,
        focus_question,
        hint_shortcut,
        panel_opacity,
        text_size_percent,
        compact_placement,
        expanded_placement,
        position_locked,
        probe_passive,
        preparation,
        answer_language,
        local_answer,
        api_answer,
        custom_answer,
        chatgpt_answer,
        grok_build_answer,
        cloud_speech,
        local_speech,
        meeting_context,
    }) = read_message(&mut input)
        .map_err(|_| anyhow::anyhow!("Could not read the first panel command"))?
    else {
        bail!("panel helper expects Show as its first command");
    };
    let initial = InitialPanel {
        revision,
        snapshot,
        session,
        session_running,
        preparation,
        answer_language,
        local_speech,
        meeting_context,
        connections: SavedConnections {
            local_answer,
            api_answer,
            custom_answer,
            chatgpt_answer,
            grok_build_answer,
            cloud_speech,
        },
        focus_question,
        hint_shortcut,
        panel_opacity,
        text_size_percent,
        compact_placement,
        expanded_placement,
        position_locked,
        passive_probe: probe_passive.then(PassiveProbe::start),
    };
    let (send, messages) = mpsc::unbounded_channel();
    let commands = send.clone();
    std::thread::Builder::new()
        .name("panel-host-ipc".into())
        .spawn(move || {
            loop {
                match read_message(&mut input) {
                    Ok(Some(command)) => {
                        if commands.send(Message::Command(command)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        eprintln!("Panel IPC could not read a host command");
                        break;
                    }
                }
            }
            let _ = commands.send(Message::ParentClosed);
        })?;

    Application::new().run(move |cx: &mut App| {
        cx.spawn(async move |cx| {
            if let Err(error) = serve(cx, initial, send, messages).await {
                eprintln!("Freely panel failed: {error:#}");
                std::process::exit(1);
            }
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });
    Ok(())
}

async fn serve(
    cx: &mut AsyncApp,
    initial: InitialPanel,
    send: UnboundedSender<Message>,
    mut messages: UnboundedReceiver<Message>,
) -> anyhow::Result<()> {
    let mtm = MainThreadMarker::new().context("GPUI must run on the main thread")?;
    set_accessory_activation_policy(mtm);
    let desktop = initial.preparation.is_some();
    let initial_language = initial
        .preparation
        .as_ref()
        .map(|choices| choices.interface_language);
    // A user can save cloud speech settings before starting their first meeting.
    let setup_page = initial.preparation.as_ref().map(|choices| {
        SetupPage::initial(
            choices.onboarding_completed || initial.connections.cloud_speech.is_some(),
        )
    });
    let (mut model, model_view) = if setup_page == Some(SetupPage::Preparation)
        && !initial.session_running
        && initial.connections.cloud_speech.is_none()
    {
        let (model, view) = ModelController::open(&initial.local_speech, send.clone());
        (model, Some(view))
    } else {
        (None, None)
    };
    let mut preparation = initial
        .preparation
        .zip(setup_page)
        .map(|(choices, page)| Preparation::new(choices, initial.local_speech, page, model_view));
    let _display_options = DisplayOptionsWatch::start(send.clone());
    let _display_changes = desktop.then(|| ScreenChangeWatch::start(send.clone()));
    let mut placement =
        PanelPlacement::new(mtm, initial.compact_placement, initial.expanded_placement);
    let (window, panel, _window_appearance) = autoreleasepool(|_| -> anyhow::Result<_> {
        let window = cx.update(|cx| {
            let mut normal_size = size(px(WIDTH), px(HEIGHT));
            if let Some([width, height]) =
                initial.snapshot.expanded_size.filter(|[width, height]| {
                    width.is_finite() && height.is_finite() && *width >= 520.0 && *height >= 360.0
                })
            {
                if let Some(display) = cx.primary_display() {
                    let available = display.bounds().size;
                    normal_size = size(
                        px(width as f32).min(available.width),
                        px(height as f32).min(available.height),
                    );
                }
            }
            let frame = Bounds::centered(None, normal_size, cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(frame)),
                    titlebar: None,
                    focus: false,
                    show: false,
                    kind: WindowKind::PopUp,
                    is_minimizable: false,
                    window_background: WindowBackgroundAppearance::Transparent,
                    ..Default::default()
                },
                |window, cx| {
                    if let Some(prep) = preparation
                        .as_mut()
                        .filter(|prep| prep.page == SetupPage::Welcome && !initial.session_running)
                    {
                        // Give the first Tab a GPUI dispatch path without making the panel key.
                        let focus = cx.focus_handle().tab_index(0).tab_stop(false);
                        window.focus(&focus);
                        prep.welcome_focus = Some(focus);
                    }
                    cx.new(|_| {
                        let mut view = PanelView::new(
                            &initial.snapshot,
                            initial.session,
                            initial.session_running,
                            preparation,
                            initial.connections,
                            initial.hint_shortcut,
                            initial.meeting_context,
                            send.clone(),
                        );
                        view.answer_language = AnswerLanguageSettings::new(initial.answer_language);
                        view
                    })
                },
            )
        })??;
        let panel = window.update(cx, |_, window, _| {
            NativePanel::new(window, mtm, desktop, send.clone())
        })??;
        let watch_send = send.clone();
        let window_appearance = window.update(cx, |view, window, cx| {
            view.accessibility = panel.accessibility.as_ref().map(Weak::from_retained);
            view.provider_fields = panel.provider_fields.clone();
            panel.set_question_session(view.question_session(), view.session.transcription_only);
            view.panel_opacity.saved = initial.panel_opacity;
            view.position_locked = initial.position_locked;
            panel.set_position_locked(initial.position_locked);
            view.text_size.saved = initial.text_size_percent;
            apply_text_size(window, &panel, initial.text_size_percent);
            panel.question.restore(
                &initial.snapshot.draft,
                initial.snapshot.selection,
                initial.snapshot.draft_scroll,
            );
            appearance::refresh(&panel.window, mtm, initial.panel_opacity);
            cx.notify();
            window.observe_window_appearance(move |_, _| {
                let _ = watch_send.send(Message::RefreshAppearance);
            })
        })?;
        let compact = window.update(cx, |view, _, _| view.compact_meeting)?;
        if compact {
            panel.resize_meeting(true, initial.text_size_percent);
        } else {
            panel.set_editor_visible(!desktop || initial.session_running);
        }
        if desktop {
            placement.restore(&panel.window, compact);
        }
        panel.show()?;
        Ok((window, panel, window_appearance))
    })?;

    let mut session_running = initial.session_running;
    let mut settings: Option<SettingsWindow> = None;
    let export_dialog = ExportDialog::default();
    let mut update_revision = 0u64;
    let mut pending_update = None;
    let mut status_item =
        (!session_running).then(|| idle_status_item(mtm, send.clone(), initial_language));
    let mut hidden_pending_receipt = None;
    let mut probing = initial.passive_probe.is_some();
    if let Some(probe) = initial.passive_probe {
        run_probe(cx, window, &panel.window, probe, send.clone());
    }
    if initial.focus_question && (!desktop || session_running) {
        focus_question(cx, window, &panel, &mut placement)?;
    }
    publish(&PanelEvent::Shown {
        revision: initial.revision,
    })?;

    while let Some(message) = messages.recv().await {
        if hidden_pending_receipt.is_some()
            && !matches!(
                &message,
                Message::Command(PanelCommand::CustomAnswerSettingsResult(_))
                    | Message::ParentClosed
            )
        {
            continue;
        }
        let message = match message {
            Message::Command(PanelCommand::MeetingShortcut {
                revision,
                session_id,
                shortcut,
            }) => {
                if !desktop
                    || revision != initial.revision
                    || !session_running
                    || !panel.window.isVisible()
                    || settings.is_some()
                    || panel.actions_open()
                    || panel.question.editor.hasMarkedText()
                {
                    continue;
                }
                let Some(compact) = window.update(cx, |view, _, _| {
                    (view.session.active_session_id() == Some(session_id.as_str())
                        && view.can_collapse_meeting()
                        && match shortcut {
                            MeetingShortcut::ToggleCompact => true,
                            MeetingShortcut::ScreenContext => {
                                view.screen_context_route().is_some()
                                    && !view.screen_picker.has_automatic()
                            }
                            MeetingShortcut::Presentation => view.presentation_status().is_some(),
                        })
                    .then_some(view.compact_meeting)
                })?
                else {
                    continue;
                };
                if shortcut == MeetingShortcut::ToggleCompact {
                    Message::SetCompactMeeting(!compact)
                } else {
                    // Navigate through the same approval UI as the Actions menu.
                    set_meeting_compact(cx, window, &panel, &mut placement, false)?;
                    if shortcut == MeetingShortcut::ScreenContext {
                        Message::ScreenContext(ScreenPickerAction::Open)
                    } else {
                        Message::Presentation(PresentationPickerAction::Open)
                    }
                }
            }
            other => other,
        };
        if panel.actions_open()
            && !matches!(
                &message,
                Message::Actions(_)
                    | Message::ModelProgress(_, _)
                    | Message::ModelFinished(_, _)
                    | Message::UpdateChecked(_, _)
                    | Message::RefreshAppearance
                    | Message::DisplaysChanged
                    | Message::Command(PanelCommand::Session { .. })
                    | Message::Command(PanelCommand::HintShortcutStatus(_))
                    | Message::PollPanelDrag(_)
            )
        {
            window.update(cx, |view, _, cx| {
                view.dismiss_actions(&panel, false);
                cx.notify();
            })?;
        }
        match message {
            Message::Actions(input) => {
                if desktop && panel.window.isVisible() && settings.is_none() {
                    if matches!(input, freely_desktop::action_menu::Input::Toggle)
                        && session_running
                    {
                        set_meeting_compact(cx, window, &panel, &mut placement, false)?;
                    }
                    window.update(cx, |view, _, cx| {
                        view.handle_actions(input, &panel);
                        cx.notify();
                    })?;
                }
            }
            Message::SetPositionLock(locked) => {
                if desktop
                    && panel.window.isVisible()
                    && settings.is_none()
                    && window.update(cx, |view, _, cx| {
                        if !view.can_show_actions()
                            || view.position_saving
                            || view.position_locked == locked
                        {
                            return false;
                        }
                        view.position_saving = true;
                        view.position_error = false;
                        cx.notify();
                        true
                    })?
                {
                    if locked {
                        publish_placement(placement.finish_placement(&panel.window))?;
                    }
                    publish(&PanelEvent::SetPositionLock {
                        revision: initial.revision,
                        locked,
                    })?;
                }
            }
            Message::Command(PanelCommand::PositionLockResult(result)) => {
                window.update(cx, |view, _, cx| {
                    view.position_saving = false;
                    view.position_error = result.is_err();
                    if let Ok(locked) = result {
                        view.position_locked = locked;
                        panel.set_position_locked(locked);
                    }
                    cx.notify();
                })?;
            }
            Message::FocusReading => {
                if session_running && panel.window.isVisible() && settings.is_none() {
                    panel.focus_reading();
                }
            }
            Message::SelectAllReading => {
                window.update(cx, |view, _, cx| {
                    view.select_all_reading();
                    cx.notify();
                })?;
            }
            Message::CopySelection(expected) => {
                if session_running && panel.window.isVisible() && settings.is_none() {
                    window.update(cx, |view, _, cx| view.copy_selection(expected, cx))?;
                }
            }
            Message::CopyDisplayedAnswer => {
                if session_running && panel.window.isVisible() && settings.is_none() {
                    if let Some(control) =
                        window.update(cx, |view, _, _| view.answer_control(AnswerAction::Copy))?
                    {
                        let _ = send.send(control.message());
                    }
                }
            }
            Message::RefreshAppearance => {
                window.update(cx, |view, _, cx| {
                    if appearance::refresh(&panel.window, mtm, view.panel_opacity.saved) {
                        cx.notify();
                    }
                })?;
            }
            Message::SetPanelOpacity { expected, selected }
                if !session_running
                    && settings.as_ref().is_some_and(SettingsWindow::is_visible) =>
            {
                let accepted = window.update(cx, |view, _, cx| {
                    if !view.panel_opacity.begin_save(expected, selected) {
                        return false;
                    }
                    cx.notify();
                    true
                })?;
                if accepted {
                    publish(&PanelEvent::SetPanelOpacity { expected, selected })?;
                }
            }
            Message::SetPanelOpacity { .. } => {}
            Message::Command(PanelCommand::PanelOpacityResult(result)) => {
                window.update(cx, |view, _, cx| {
                    view.panel_opacity.saving = false;
                    view.panel_opacity.error = result.err();
                    if let Ok(opacity) = result {
                        view.panel_opacity.saved = Some(opacity);
                        appearance::refresh(&panel.window, mtm, Some(opacity));
                    }
                    cx.notify();
                })?;
            }
            message @ (Message::SetAppearanceSettingsOpen(true)
            | Message::OpenSettingsSection(_)
            | Message::OpenMeetingPrivacy
            | Message::OpenNextMeetingAnswerLanguage)
                if desktop
                    && match &message {
                        Message::OpenMeetingPrivacy | Message::OpenNextMeetingAnswerLanguage => {
                            session_running
                                && settings.is_none()
                                && panel.window.isVisible()
                                && !panel.question.editor.hasMarkedText()
                        }
                        _ => {
                            !session_running
                                && settings.as_ref().map_or_else(
                                    || panel.window.isVisible(),
                                    |opened| !opened.scope().is_meeting_only(),
                                )
                        }
                    } =>
            {
                if let Some(settings) = &mut settings {
                    settings.focus(cx)?;
                } else {
                    let scope = match message {
                        Message::OpenMeetingPrivacy => SettingsScope::MeetingPrivacy,
                        Message::OpenNextMeetingAnswerLanguage => {
                            SettingsScope::MeetingAnswerLanguage
                        }
                        _ => SettingsScope::Preparation,
                    };
                    match SettingsWindow::open(window, scope, cx, mtm, &send) {
                        Ok(Some(opened)) => {
                            // A floating panel would cover a normal Settings window.
                            panel.window.orderOut(None);
                            if let Message::OpenSettingsSection(section) = message {
                                let _ =
                                    send.send(Message::SelectSettingsSection(opened.id(), section));
                            }
                            settings = Some(opened);
                        }
                        Ok(None) => {}
                        Err(_) => {
                            window.update(cx, |view, _, cx| {
                                view.settings = None;
                                view.hint_shortcut.open = false;
                                view.settings_error = true;
                                cx.notify();
                            })?;
                        }
                    }
                }
            }
            Message::SetAppearanceSettingsOpen(false) => {
                if can_close_settings(settings.as_ref(), window, cx)?
                    && close_settings(&mut settings, cx, &export_dialog, initial.revision)?
                {
                    panel.show()?;
                }
            }
            Message::CloseSettingsWindow(id) => {
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id)
                    && can_close_settings(settings.as_ref(), window, cx)?
                    && close_settings(&mut settings, cx, &export_dialog, initial.revision)?
                {
                    panel.show()?;
                }
            }
            Message::SetAppearanceSettingsOpen(_)
            | Message::OpenSettingsSection(_)
            | Message::OpenMeetingPrivacy
            | Message::OpenNextMeetingAnswerLanguage => {}
            Message::SelectSettingsSection(id, section)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                let (leave_privacy, check_model) = window.update(cx, |view, _, cx| {
                    if view.diagnostics_in_progress()
                        || view.text_size.saving
                        || view.answer_language.is_saving()
                        || view.meeting_context.is_open()
                    {
                        return (false, false);
                    }
                    let answer_options = (section == SettingsSection::AnswerModels
                        && !session_running)
                        .then(|| {
                            crate::view::answer_models_settings::SavedOptions::load(
                                &view.answer_route_selection(),
                            )
                        })
                        .flatten();
                    if let Some(settings) = &mut view.settings {
                        if settings.id == id
                            && settings.scope.allows(section)
                            && settings.sharing != SharingPreparation::Pending
                        {
                            let leave_privacy = settings.section == SettingsSection::Privacy
                                && section != SettingsSection::Privacy;
                            let section_changed = settings.section != section;
                            settings.section = section;
                            settings.answer_options = answer_options;
                            if section_changed {
                                view.renew_model_controls();
                                view.answer_language.renew_controls();
                            }
                            if leave_privacy {
                                view.display_share_recovery.checking = false;
                                view.display_share_recovery.unlock_tested = false;
                                view.display_share_recovery.show_tested = false;
                            }
                            let check_model = if section == SettingsSection::SoundAndSpeech {
                                let local = view.cloud_speech.saved.is_none();
                                view.preparation.as_mut().is_some_and(|prep| {
                                    prep.refresh_sources();
                                    local
                                        && ModelPreparation::needs_settings_check(
                                            prep.model.as_ref(),
                                            section_changed,
                                        )
                                })
                            } else {
                                false
                            };
                            cx.notify();
                            return (leave_privacy, check_model);
                        }
                    }
                    (false, false)
                })?;
                if leave_privacy {
                    publish(&PanelEvent::TestDisplayShareRecovery {
                        revision: initial.revision,
                        enabled: false,
                    })?;
                }
                if check_model {
                    reload_local_model(window, cx, &mut model, &send)?;
                }
            }
            Message::SelectSettingsSection(_, _) => {}
            Message::RefreshSettingsSpeechSources(id)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                window.update(cx, |view, _, cx| {
                    if view.settings.as_ref().is_some_and(|settings| {
                        settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                    }) {
                        if let Some(prep) = &mut view.preparation {
                            prep.refresh_sources();
                            cx.notify();
                        }
                    }
                })?;
            }
            Message::RefreshSettingsSpeechSources(_) => {}
            Message::ConfigureSpeechFromSettings(id)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                if window.update(cx, |view, _, _| {
                    view.can_close_settings()
                        && !view.session_running
                        && view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                        })
                })? && close_settings(&mut settings, cx, &export_dialog, initial.revision)?
                {
                    panel.show()?;
                    let _ = send.send(Message::CloudSpeech(CloudSpeechAction::Open));
                }
            }
            Message::ConfigureSpeechFromSettings(_) => {}
            Message::OpenAnswerEditorFromSettings(id, editor)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                let previous = settings
                    .as_ref()
                    .and_then(SettingsWindow::previous_frontmost);
                if window.update(cx, |view, _, _| view.can_edit_answer_models(id))?
                    && close_settings(&mut settings, cx, &export_dialog, initial.revision)?
                {
                    panel.show()?;
                    panel.focus_after_settings_handoff(previous);
                    let _ = send.send(editor.open());
                }
            }
            Message::OpenAnswerEditorFromSettings(_, _) => {}
            Message::EditAnswerOption(id, revision, action) => {
                if !session_running
                    && settings
                        .as_ref()
                        .is_some_and(|settings| settings.id() == id && settings.is_visible())
                {
                    window.update(cx, |view, _, cx| {
                        if view.can_edit_answer_models(id) {
                            if let Some(settings) = &mut view.settings {
                                if let Some(saved) = &settings.answer_options {
                                    if saved.revision == revision {
                                        settings.answer_options = saved.edit(action);
                                        cx.notify();
                                    }
                                }
                            }
                        }
                    })?;
                }
            }
            Message::ChooseAnswerLanguage(control)
                if settings.as_ref().is_some_and(|settings| {
                    settings.id() == control.window && settings.is_visible()
                }) =>
            {
                let request = window.update(cx, |view, _, cx| {
                    if view.answer_language_control(control.window, control.selected)
                        != Some(control)
                    {
                        return None;
                    }
                    let (request_id, expected) = view.answer_language.begin(control)?;
                    let session_id = view
                        .session
                        .active_session_id()
                        .filter(|_| view.session_running)
                        .map(str::to_owned);
                    cx.notify();
                    Some((request_id, expected, session_id))
                })?;
                if let Some((request_id, expected, session_id)) = request {
                    publish(&PanelEvent::SetAnswerLanguage {
                        revision: initial.revision,
                        request_id,
                        session_id,
                        expected,
                        selected: control.selected,
                    })?;
                }
            }
            Message::ChooseAnswerLanguage(_) => {}
            Message::Command(PanelCommand::AnswerLanguageResult { request_id, result }) => {
                window.update(cx, |view, _, cx| {
                    if view.answer_language.finish(request_id, result) {
                        cx.notify();
                    }
                })?;
            }
            Message::ChooseNextWhisperLanguage(control)
                if settings.as_ref().is_some_and(|settings| {
                    settings.id() == control.window && settings.is_visible()
                }) =>
            {
                let event = window.update(cx, |view, _, cx| {
                    if view.next_whisper_language_control(control.window, control.selected)
                        != Some(control)
                    {
                        return None;
                    }
                    let session_id = view.session.active_session_id()?.to_owned();
                    let prep = view.preparation.as_mut()?;
                    let DesktopLocalSpeechModel::Whisper { model_id } = &prep.local_speech else {
                        return None;
                    };
                    let expected_model = model_id.clone();
                    let expected_language = prep.choices.speech_language.clone()?;
                    let request_id = prep
                        .next_whisper_language
                        .begin(control, &expected_language)?;
                    cx.notify();
                    Some(PanelEvent::SetWhisperLanguage {
                        revision: initial.revision,
                        request_id,
                        session_id,
                        expected_model,
                        expected_language,
                        selected: control.selected,
                    })
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::ChooseNextWhisperLanguage(_) => {}
            Message::Command(PanelCommand::WhisperLanguageResult { request_id, result }) => {
                window.update(cx, |view, _, cx| {
                    if view.preparation.as_mut().is_some_and(|prep| {
                        prep.next_whisper_language.finish(
                            request_id,
                            result,
                            &mut prep.choices.speech_language,
                        )
                    }) {
                        cx.notify();
                    }
                })?;
            }
            Message::ChooseSettingsSpeechLanguage(id, language)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                window.update(cx, |view, _, cx| {
                    if view.session_running
                        || view.cloud_speech.saved.is_some()
                        || !view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                        })
                    {
                        return;
                    }
                    if let Some(prep) = view.preparation.as_mut().filter(|prep| {
                        !prep.local_speech_busy()
                            && matches!(prep.local_speech, DesktopLocalSpeechModel::Whisper { .. })
                    }) {
                        prep.choices.speech_language = Some(language.preference().into());
                        cx.notify();
                    }
                })?;
            }
            Message::ChooseSettingsSpeechLanguage(_, _) => {}
            Message::TestDisplayShareRecovery(id)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                if window.update(cx, |view, _, _| {
                    view.settings.as_ref().is_some_and(|settings| {
                        settings.id == id
                            && settings.section == SettingsSection::Privacy
                            && settings.sharing != SharingPreparation::Pending
                    })
                })? {
                    publish(&PanelEvent::TestDisplayShareRecovery {
                        revision: initial.revision,
                        enabled: true,
                    })?;
                }
            }
            Message::TestDisplayShareRecovery(_) => {}
            Message::EnableDisplayShareRecovery(id)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                if window.update(cx, |view, _, _| {
                    view.display_share_recovery.checking
                        && view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id
                                && settings.section == SettingsSection::Privacy
                                && settings.sharing != SharingPreparation::Pending
                        })
                })? {
                    publish(&PanelEvent::EnableDisplayShareRecovery {
                        revision: initial.revision,
                    })?;
                }
            }
            Message::EnableDisplayShareRecovery(_) => {}
            Message::Command(PanelCommand::DisplayShareRecovery { revision, status })
                if revision == initial.revision =>
            {
                window.update(cx, |view, _, cx| {
                    view.display_share_recovery = status;
                    cx.notify();
                })?;
            }
            Message::PrepareDisplayShare(id)
                if settings
                    .as_ref()
                    .is_some_and(|settings| settings.id() == id && settings.is_visible()) =>
            {
                let accepted = window.update(cx, |view, _, cx| {
                    if !view.can_prepare_display_share() {
                        return false;
                    }
                    let Some(settings) = view.settings.as_mut().filter(|settings| {
                        settings.id == id
                            && settings.section == SettingsSection::Privacy
                            && settings.sharing != SharingPreparation::Pending
                    }) else {
                        return false;
                    };
                    settings.sharing = SharingPreparation::Pending;
                    cx.notify();
                    true
                })?;
                if accepted {
                    publish(&PanelEvent::PrepareDisplayShare {
                        revision: initial.revision,
                    })?;
                }
            }
            Message::PrepareDisplayShare(_) => {}
            Message::Command(PanelCommand::DisplaySharePreparationFailed { revision })
                if revision == initial.revision =>
            {
                let rejected = window.update(cx, |view, _, cx| {
                    if let Some(settings) = &mut view.settings {
                        if settings.sharing == SharingPreparation::Pending {
                            settings.sharing = SharingPreparation::Failed;
                            cx.notify();
                            return true;
                        }
                    }
                    false
                })?;
                if rejected
                    && !session_running
                    && retire_meeting_settings(&mut settings, window, cx, &export_dialog, revision)?
                {
                    panel.show()?;
                }
            }
            Message::ChooseTextSize(selected)
                if settings.as_ref().is_some_and(SettingsWindow::is_visible) =>
            {
                let expected = window.update(cx, |view, _, cx| {
                    let expected = view.choose_text_size(selected);
                    if expected.is_some() {
                        cx.notify();
                    }
                    expected
                })?;
                if let Some(expected) = expected {
                    publish(&PanelEvent::SetTextSize { expected, selected })?;
                }
            }
            Message::ChooseTextSize(_) => {}
            Message::Command(PanelCommand::TextSizeResult(result)) => {
                window.update(cx, |view, window, cx| {
                    view.text_size.saving = false;
                    view.text_size.error = result.err();
                    if let Ok(percent) = result {
                        view.text_size.saved = percent;
                        apply_text_size(window, &panel, percent);
                    }
                    cx.notify();
                })?;
                if let (Some(settings), Ok(percent)) = (&settings, result) {
                    settings.set_text_size(cx, percent)?;
                }
            }
            Message::Command(PanelCommand::RevealPrimary { revision })
                if revision == initial.revision =>
            {
                if settings.is_none() || can_close_settings(settings.as_ref(), window, cx)? {
                    close_settings(&mut settings, cx, &export_dialog, initial.revision)?;
                    panel.show()?;
                }
            }
            Message::Command(PanelCommand::Hide { revision }) if revision >= initial.revision => {
                close_settings(&mut settings, cx, &export_dialog, initial.revision)?;
                let completed_drag = placement.finish_placement(&panel.window);
                ensure!(
                    export_dialog.cancel(),
                    "the save sheet remained visible during Hide"
                );
                drop(pending_update.take());
                if let Some(model) = &model {
                    model.cancel();
                }
                let (snapshot, revoke, close_plans, awaiting_receipt) =
                    window.update(cx, |view, window, _| {
                        let close_plans = (
                            view.chatgpt_settings.close(),
                            view.grok_build_settings.close(),
                        );
                        view.cloud_speech.close(&panel);
                        view.meeting_context.close(&panel);
                        view.custom_answers.close(&panel);
                        view.presentation_picker.close();
                        let revoke = view.screen_picker.close(window);
                        if let Some(local) = view.local_answers.as_mut() {
                            local.close(&panel);
                        }
                        if let Some(api) = view.api_answers.as_mut() {
                            api.close(&panel);
                        }
                        let snapshot = PanelSnapshot {
                            route: view.route,
                            transcription_only: view
                                .preparation
                                .as_ref()
                                .is_some_and(|prep| prep.transcription_only),
                            scroll: view.scroll_offset(),
                            draft: panel.question.editor.string().to_string(),
                            selection: panel.question.selection(),
                            draft_scroll: panel.question.scroll_offset(),
                            compact: view.compact_meeting,
                            expanded_size: desktop
                                .then(|| panel.expanded_size(view.compact_meeting)),
                        };
                        (
                            snapshot,
                            revoke,
                            close_plans,
                            view.custom_answers.awaiting_save_receipt(),
                        )
                    })?;
                close_plan_settings(close_plans)?;
                publish_screen_request(revoke)?;
                panel.hide()?;
                drop(status_item.take());
                if awaiting_receipt {
                    // The exact receipt determines which credential can be removed.
                    hidden_pending_receipt = Some((revision, snapshot, completed_drag));
                } else {
                    return finish_hide(window, cx, panel, revision, snapshot, completed_drag);
                }
            }
            Message::Command(PanelCommand::FocusQuestion) if !desktop || session_running => {
                focus_question(cx, window, &panel, &mut placement)?;
            }
            Message::Command(PanelCommand::HintShortcutStatus(status)) => {
                window.update(cx, |view, _, cx| {
                    view.hint_shortcut.state = Some(status);
                    cx.notify();
                })?;
            }
            Message::Command(PanelCommand::HintShortcutResult(result)) => {
                window.update(cx, |view, _, cx| {
                    view.hint_shortcut.saving = false;
                    view.hint_shortcut.error = result.err();
                    cx.notify();
                })?;
            }
            Message::SetHintShortcut { expected, selected }
                if !session_running
                    && settings.as_ref().is_some_and(SettingsWindow::is_visible) =>
            {
                let accepted = window.update(cx, |view, _, cx| {
                    if !view.hint_shortcut.begin_save(expected, selected) {
                        return false;
                    }
                    cx.notify();
                    true
                })?;
                if accepted {
                    publish(&PanelEvent::SetHintShortcut { expected, selected })?;
                }
            }
            Message::SetHintShortcut { .. } => {}
            Message::Command(PanelCommand::ShowAnswer) => {
                set_meeting_compact(cx, window, &panel, &mut placement, false)?;
                change_route(cx, window, Route::Answer)?;
            }
            Message::SelectRoute(route) => change_route(cx, window, route)?,
            Message::FocusProviderField(row) => {
                if !session_running && panel.window.isKeyWindow() && settings.is_none() {
                    window.update(cx, |view, _, cx| {
                        if view.cloud_speech.open || view.custom_answers.open {
                            view.provider_fields.focus(row);
                            cx.notify();
                        }
                    })?;
                }
            }
            Message::FocusPanelControl { backwards } => {
                if panel.window.isVisible() && panel.window.isKeyWindow() && settings.is_none() {
                    window.update(cx, |_, window, _| {
                        if backwards {
                            window.focus_prev();
                        } else {
                            window.focus_next();
                        }
                    })?;
                }
            }
            Message::JumpToLatest => {
                window.update(cx, |view, _, cx| {
                    if view.jump_to_latest() {
                        cx.notify();
                    }
                })?;
            }
            Message::SetCompactMeeting(compact)
                if desktop && session_running && panel.window.isVisible() =>
            {
                set_meeting_compact(cx, window, &panel, &mut placement, compact)?;
            }
            Message::SetCompactMeeting(_) => {}
            Message::PanelDragStarted { origin, compact } => {
                if desktop
                    && panel.window.isVisible()
                    && window.update(cx, |view, _, _| {
                        view.compact_meeting == compact && !view.position_locked
                    })?
                {
                    placement.drag_started(origin, cx, &send);
                }
            }
            Message::PollPanelDrag(revision) => {
                publish_placement(placement.poll_drag(revision, &panel.window, cx, &send))?;
            }
            Message::DisplaysChanged => {
                placement.displays_changed(panel.window.isVisible().then_some(&*panel.window));
            }
            request @ (Message::Command(PanelCommand::ConfirmEnd) | Message::ConfirmEnd) => {
                if matches!(request, Message::ConfirmEnd)
                    && (!panel.window.isVisible()
                        || !window.update(cx, |view, _, _| view.can_confirm_end())?)
                {
                    continue;
                }
                let mut settings_focus_handoff = None;
                if let Some(opened) = settings.as_ref().filter(|_| session_running) {
                    let id = opened.id();
                    let scope = window.update(cx, |view, _, _| {
                        view.settings
                            .as_ref()
                            .filter(|settings| settings.id == id)
                            .map(|settings| settings.scope)
                    })?;
                    if scope.is_some_and(SettingsScope::is_meeting_only) {
                        if matches!(scope, Some(SettingsScope::MeetingPrivacy))
                            && !can_close_settings(settings.as_ref(), window, cx)?
                        {
                            continue;
                        }
                        // A pending answer-language save remains bound to its request when the window closes.
                        let previous = opened.previous_frontmost();
                        if close_settings(&mut settings, cx, &export_dialog, initial.revision)? {
                            settings_focus_handoff = Some(previous);
                        }
                    }
                }
                set_meeting_compact(cx, window, &panel, &mut placement, false)?;
                let revoke = window.update(cx, |view, window, cx| {
                    if view.cancel_diagnostics() {
                        export_dialog.cancel();
                    }
                    view.presentation_picker.close();
                    let revoke = view.screen_picker.close(window);
                    view.confirm_end();
                    cx.notify();
                    revoke
                })?;
                publish_screen_request(revoke)?;
                if let Some(previous) = settings_focus_handoff {
                    panel.show()?;
                    panel.focus_after_settings_handoff(previous);
                }
            }
            Message::Command(PanelCommand::MeetingStarted(request_id)) => {
                window.update(cx, |view, _, cx| {
                    view.meeting_context.capture_ready(request_id);
                    if let Some(preparation) = view.preparation.as_mut() {
                        preparation.capture_ready(request_id);
                    }
                    cx.notify();
                })?;
            }
            Message::Command(PanelCommand::Session { running, snapshot }) => {
                if running
                    && !session_running
                    && close_settings(&mut settings, cx, &export_dialog, initial.revision)?
                {
                    panel.show()?;
                }
                let meeting_ended = desktop && !running && session_running;
                let mut language = None;
                let (revoke, close_plans) = window.update(cx, |view, window, cx| {
                    let route = snapshot
                        .screen_context
                        .as_ref()
                        .filter(|_| running && !snapshot.transcription_only);
                    let revoke = view.screen_picker.update_route(route, window);
                    let transcript_expired = view.update_session(running, snapshot);
                    panel.set_question_session(
                        view.question_session(),
                        running && view.session.transcription_only,
                    );
                    if panel.actions_open() && !view.actions_current() {
                        view.dismiss_actions(&panel, false);
                    }
                    if view.cancel_stale_diagnostics()
                        || (transcript_expired && !view.diagnostics_in_progress())
                    {
                        export_dialog.cancel();
                    }
                    let close_plans = (
                        running && view.chatgpt_settings.close(),
                        running && view.grok_build_settings.close(),
                    );
                    if running && !session_running {
                        drop(pending_update.take());
                        view.update_notice = None;
                        view.cloud_speech.close(&panel);
                        view.meeting_context.close(&panel);
                        view.custom_answers.close(&panel);
                        if let Some(local) = view.local_answers.as_mut() {
                            local.close(&panel);
                        }
                        if let Some(api) = view.api_answers.as_mut() {
                            api.close(&panel);
                        }
                    }
                    if let Some(prep) = &view.preparation {
                        language = Some(prep.choices.interface_language);
                    }
                    cx.notify();
                    (revoke, close_plans)
                })?;
                close_plan_settings(close_plans)?;
                publish_screen_request(revoke)?;
                if meeting_ended {
                    panel.question.restore("", [0, 0], 0.0);
                    reload_local_model(window, cx, &mut model, &send)?;
                }
                if running != session_running {
                    if desktop {
                        set_meeting_compact(cx, window, &panel, &mut placement, running)?;
                    }
                    let compact = window.update(cx, |view, _, _| view.compact_meeting)?;
                    panel.set_editor_visible(!desktop || (running && !compact));
                    status_item = (!running).then(|| idle_status_item(mtm, send.clone(), language));
                    session_running = running;
                }
                if meeting_ended
                    && retire_meeting_settings(
                        &mut settings,
                        window,
                        cx,
                        &export_dialog,
                        initial.revision,
                    )?
                {
                    panel.show()?;
                }
            }
            Message::Command(PanelCommand::ProbePassive) if !probing => {
                probing = true;
                run_probe(
                    cx,
                    window,
                    &panel.window,
                    PassiveProbe::start(),
                    send.clone(),
                );
            }
            Message::Command(PanelCommand::LocalAnswerSettingsResult(result)) => {
                window.update(cx, |view, _, cx| {
                    if result.as_ref().is_ok_and(|update| update.saved.is_some()) {
                        view.chatgpt_settings.clear_selected();
                        view.grok_build_settings.clear_selected();
                    }
                    let retirement_failed = result
                        .as_ref()
                        .ok()
                        .filter(|update| update.saved.is_some())
                        .zip(view.api_answers.as_mut())
                        .is_some_and(|(update, api)| {
                            api.replaced_by_local(
                                update.retired_api_answer.as_ref(),
                                update.durability_warning,
                            )
                        });
                    let custom_cleanup_failed = result
                        .as_ref()
                        .ok()
                        .filter(|update| update.saved.is_some())
                        .is_some_and(|update| {
                            view.custom_answers.replaced(
                                update.retired_custom_answer.as_ref(),
                                update.durability_warning,
                            )
                        });
                    if let Some(local) = view.local_answers.as_mut() {
                        local.saved(result, &panel, retirement_failed || custom_cleanup_failed);
                        cx.notify();
                    }
                })?;
            }
            Message::Command(PanelCommand::ApiAnswerSettingsResult(result)) => {
                window.update(cx, |view, _, cx| {
                    let retired = result.as_ref().ok().map(|update| {
                        (
                            update.retired_custom_answer.clone(),
                            update.durability_warning,
                        )
                    });
                    let language = view
                        .preparation
                        .as_ref()
                        .map_or(MeetingLanguage::English, |prep| {
                            prep.choices.interface_language
                        });
                    if let Some(api) = view.api_answers.as_mut() {
                        if api.saved(result, &panel, language) {
                            if let Some((retired, durability_warning)) = retired {
                                if view
                                    .custom_answers
                                    .replaced(retired.as_ref(), durability_warning)
                                {
                                    api.warn_about_retired_key();
                                }
                            }
                            view.chatgpt_settings.clear_selected();
                            view.grok_build_settings.clear_selected();
                            if let Some(local) = view.local_answers.as_mut() {
                                local.saved = None;
                            }
                        }
                        cx.notify();
                    }
                })?;
            }
            Message::Command(PanelCommand::CustomAnswerSettingsResult(result)) => {
                window.update(cx, |view, _, cx| {
                    let api_cleanup_failed = result
                        .as_ref()
                        .ok()
                        .filter(|update| {
                            update.saved.is_some() && view.custom_answers.acknowledges(update)
                        })
                        .zip(view.api_answers.as_mut())
                        .is_some_and(|(update, api)| {
                            api.replaced_by_local(
                                update.retired_api_answer.as_ref(),
                                update.durability_warning,
                            )
                        });
                    if view
                        .custom_answers
                        .saved(result, &panel, api_cleanup_failed)
                    {
                        view.chatgpt_settings.clear_selected();
                        view.grok_build_settings.clear_selected();
                        if let Some(local) = &mut view.local_answers {
                            local.saved = None;
                        }
                    }
                    cx.notify();
                })?;
                if let Some((revision, snapshot, completed_drag)) = hidden_pending_receipt.take() {
                    return finish_hide(window, cx, panel, revision, snapshot, completed_drag);
                }
            }
            Message::Command(PanelCommand::CloudSpeechSettingsResult(result)) => {
                let changed_route = window.update(cx, |view, _, cx| {
                    let was_cloud = view.cloud_speech.saved.is_some();
                    let language = view
                        .preparation
                        .as_ref()
                        .map_or(MeetingLanguage::English, |prep| {
                            prep.choices.interface_language
                        });
                    view.cloud_speech.saved(result, &panel, language);
                    cx.notify();
                    was_cloud != view.cloud_speech.saved.is_some()
                })?;
                if changed_route && !session_running {
                    reload_local_model(window, cx, &mut model, &send)?;
                }
            }
            Message::Command(PanelCommand::LocalSpeechModelResult(result))
                if desktop && !session_running =>
            {
                let changed = window.update(cx, |view, _, cx| {
                    let changed = view
                        .preparation
                        .as_mut()
                        .is_some_and(|prep| prep.local_speech_saved(result));
                    cx.notify();
                    changed
                })?;
                if changed {
                    reload_local_model(window, cx, &mut model, &send)?;
                }
            }
            Message::Command(PanelCommand::ChatGptSettings { request_id, event })
                if desktop && !session_running =>
            {
                let response = window.update(cx, |view, _, cx| {
                    match view.chatgpt_settings.received(
                        request_id,
                        event,
                        panel.window.isVisible(),
                    ) {
                        ChatGptSettingsReceived::Ignored => return None,
                        ChatGptSettingsReceived::OpenBrowser(url) => cx.open_url(url.as_str()),
                        ChatGptSettingsReceived::Selected {
                            retired_custom_answer,
                        } => {
                            view.grok_build_settings.clear_selected();
                            if view
                                .custom_answers
                                .replaced(retired_custom_answer.as_ref(), false)
                            {
                                view.chatgpt_settings.warn_about_retired_key();
                            }
                            if let Some(local) = &mut view.local_answers {
                                local.saved = None;
                            }
                            if let Some(api) = &mut view.api_answers {
                                api.saved = None;
                            }
                        }
                        ChatGptSettingsReceived::Send(event) => {
                            cx.notify();
                            return Some(event);
                        }
                        ChatGptSettingsReceived::Updated => {}
                    }
                    cx.notify();
                    None
                })?;
                if let Some(response) = response {
                    publish(&response)?;
                }
            }
            Message::Command(PanelCommand::GrokBuildSettings { request_id, event })
                if desktop && !session_running =>
            {
                window.update(cx, |view, _, cx| {
                    match view.grok_build_settings.received(request_id, event) {
                        GrokBuildSettingsReceived::Ignored => return,
                        GrokBuildSettingsReceived::Updated => {}
                        GrokBuildSettingsReceived::Selected {
                            retired_api_answer,
                            retired_custom_answer,
                        } => {
                            view.chatgpt_settings.clear_selected();
                            let custom_cleanup_failed = view
                                .custom_answers
                                .replaced(retired_custom_answer.as_ref(), false);
                            if let Some(local) = &mut view.local_answers {
                                local.saved = None;
                            }
                            view.grok_build_settings.retirement_warning = view
                                .grok_build_settings
                                .selected()
                                .zip(view.api_answers.as_mut())
                                .is_some_and(|(selected, api)| {
                                    api.replaced_by_grok_build(
                                        selected,
                                        retired_api_answer.as_ref(),
                                    )
                                })
                                || custom_cleanup_failed;
                        }
                    }
                    cx.notify();
                })?;
            }
            Message::Command(PanelCommand::TranscriptExportFailed(error)) => {
                window.update(cx, |view, _, cx| {
                    view.export_failed(error);
                    cx.notify();
                })?;
            }
            Message::Command(PanelCommand::ScreenContext(reply)) => {
                let follow_up = window.update(cx, |view, window, cx| {
                    let route = view.screen_context_route().cloned();
                    let was_open = view.screen_picker.is_open();
                    let request = view
                        .screen_picker
                        .received(reply, route.as_ref(), window, cx);
                    if was_open && !view.screen_picker.is_open() {
                        view.reset_scroll();
                    }
                    cx.notify();
                    request
                })?;
                publish_screen_request(follow_up)?;
            }
            Message::Command(PanelCommand::Presentation(reply)) => {
                let follow_up = window.update(cx, |view, _, cx| {
                    let status = view.presentation_status().cloned();
                    let request = view.presentation_picker.received(reply, status.as_ref());
                    cx.notify();
                    request
                })?;
                if let Some(request) = follow_up {
                    publish(&PanelEvent::Presentation(request))?;
                }
            }
            Message::Command(PanelCommand::MeetingContextResult(result)) => {
                window.update(cx, |view, _, cx| {
                    let owner = settings
                        .as_ref()
                        .map_or(&panel as &dyn InstructionsHost, |settings| {
                            settings as &dyn InstructionsHost
                        });
                    view.meeting_context.saved(result, owner);
                    cx.notify();
                })?;
            }
            Message::IdleMenuLanguageChanged(language) if desktop && !session_running => {
                drop(status_item.take());
                status_item = Some(idle_status_item(mtm, send.clone(), Some(language)));
            }
            Message::IdleMenuLanguageChanged(_) => {}
            Message::CheckUpdates if desktop && !session_running && pending_update.is_none() => {
                update_revision = update_revision.wrapping_add(1);
                pending_update = start_update_check(update_revision, send.clone()).ok();
                window.update(cx, |view, _, cx| {
                    view.update_notice = Some(if pending_update.is_some() {
                        UpdateNotice::Checking
                    } else {
                        UpdateNotice::Failed
                    });
                    cx.notify();
                })?;
            }
            Message::CheckUpdates => {}
            Message::UpdateChecked(revision, status)
                if !session_running && revision == update_revision && pending_update.is_some() =>
            {
                drop(pending_update.take());
                window.update(cx, |view, _, cx| {
                    view.update_notice =
                        Some(status.map_or(UpdateNotice::Failed, UpdateNotice::Finished));
                    cx.notify();
                })?;
            }
            Message::UpdateChecked(_, _) => {}
            // Question submissions must carry the session that owned the editor.
            Message::Action(ShellAction::Ask { .. }) => {}
            Message::Action(action @ ShellAction::QuickAction { .. }) => {
                if window.update(cx, |view, _, _| view.can_quick_actions())? {
                    publish(&PanelEvent::Action(action))?;
                }
            }
            Message::Action(action @ ShellAction::StopAnswer { generation }) => {
                if window.update(cx, |view, _, _| view.can_stop_answer(generation))? {
                    publish(&PanelEvent::Action(action))?;
                }
            }
            Message::DisplayedAnswer(action, generation)
                if session_running
                    && settings.is_none()
                    && panel.window.isVisible()
                    && !panel
                        .window
                        .attachedSheet()
                        .is_some_and(|sheet| sheet.isVisible()) =>
            {
                let edit = window.update(cx, |view, _, cx| {
                    if view.answer_control(action)
                        != Some(AnswerControl::Displayed(action, generation))
                    {
                        return None;
                    }
                    Some(match action {
                        AnswerAction::Copy => {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                view.session.answer.clone(),
                            ));
                            return None;
                        }
                        AnswerAction::Freeze => AnswerEdit::Freeze,
                        AnswerAction::Unfreeze => AnswerEdit::Unfreeze,
                        AnswerAction::Clear => AnswerEdit::Clear,
                        AnswerAction::Detailed => AnswerEdit::Detailed,
                    })
                })?;
                if let Some(edit) = edit {
                    publish(&PanelEvent::EditAnswer {
                        revision: initial.revision,
                        generation,
                        edit,
                    })?;
                }
            }
            Message::DisplayedAnswer(_, _) => {}
            Message::Action(action @ ShellAction::RetryAnswer { generation }) => {
                if window.update(cx, |view, _, _| {
                    view.can_retry_answer(AnswerRetry::Text(generation))
                })? {
                    publish(&PanelEvent::Action(action))?;
                }
            }
            Message::Action(action @ (ShellAction::Hide | ShellAction::End)) => {
                publish_hide_or_end(cx, window, &panel, action)?;
            }
            Message::Action(action) => publish(&PanelEvent::Action(action))?,
            Message::Welcome(action) if !session_running && panel.window.isVisible() => {
                let (next, preparing) = window.update(cx, |view, _, cx| {
                    if !view.can_open_plan_settings() {
                        return (None, false);
                    }
                    let can_continue = view.has_answer_connection();
                    let Some(prep) = &mut view.preparation else {
                        return (None, false);
                    };
                    let previous_page = prep.page;
                    let next = prep.page.activate(
                        action,
                        &mut prep.choices.interface_language,
                        can_continue,
                    );
                    let preparing = previous_page != prep.page && prep.is_preparing();
                    if preparing {
                        prep.refresh_sources();
                    }
                    if previous_page != prep.page || next.is_some() {
                        cx.notify();
                    }
                    (next, preparing)
                })?;
                if preparing && model.is_none() {
                    reload_local_model(window, cx, &mut model, &send)?;
                }
                if let Some(next) = next {
                    let _ = send.send(next);
                }
            }
            Message::Welcome(_) => {}
            Message::RequestStartPrepared if !session_running && panel.window.isVisible() => {
                window.update(cx, |view, _, cx| {
                    view.start_prepared();
                    cx.notify();
                })?;
            }
            Message::RequestStartPrepared => {}
            Message::StartPrepared(start) if !session_running && panel.window.isVisible() => {
                let event = window.update(cx, |view, _, cx| {
                    if view.hint_shortcut.open
                        || view.plan_settings_open()
                        || (!start.transcription_only && view.answer_settings_require_reload())
                        || view.meeting_context.blocks_start()
                        || view.custom_answers.open
                    {
                        return None;
                    }
                    let prep = view.preparation.as_mut()?;
                    if !prep.is_preparing() || !prep.submitting {
                        return None;
                    }
                    if prep.local_speech_busy()
                        || prep.choices != start.preparation
                        || prep.transcription_only != start.transcription_only
                        || (!start.transcription_only
                            && view.meeting_context.start_context() != &start.context)
                    {
                        prep.submitting = false;
                        cx.notify();
                        return None;
                    }
                    let labels = prep.source_labels();
                    let request_id = start.request_id;
                    let persisted_fallback = view.cloud_speech.persisted_cloud_fallback();
                    let event = view
                        .cloud_speech
                        .prepare_start(start, labels, persisted_fallback);
                    if event.is_none() && !view.cloud_speech.awaiting_consent() {
                        prep.submitting = false;
                    }
                    if event.is_some() {
                        view.meeting_context.notes_submitted(request_id);
                    }
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::StartPrepared(_) => {}
            Message::SettingsMeetingContext(id, action) if !session_running => {
                if let Some(settings) = &settings {
                    if let Some(event) = settings.context_action(cx, id, action)? {
                        publish(&event)?;
                    }
                }
            }
            Message::SettingsMeetingContext(_, _) => {}
            Message::ProfileImported(id, revision, result) => {
                if let Some(settings) = settings
                    .as_ref()
                    .filter(|settings| !session_running && settings.id() == id)
                {
                    settings.profile_imported(cx, revision, result)?;
                }
            }
            Message::MeetingContext(action) if !session_running && settings.is_none() => {
                let event = window.update(cx, |view, window, cx| {
                    if matches!(
                        action,
                        MeetingContextAction::Open | MeetingContextAction::OpenNotes
                    ) && !(panel.window.isVisible() && view.can_open_plan_settings())
                    {
                        return None;
                    }
                    let language = view.preparation.as_ref()?.choices.interface_language;
                    if let MeetingContextAction::EditorTab { backwards } = action {
                        if view.meeting_context.is_open() {
                            if backwards {
                                window.focus_prev();
                            } else {
                                window.focus_next();
                            }
                        }
                        return None;
                    }
                    let event = view.meeting_context.action(action, &panel, language);
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::MeetingContext(_) => {}
            Message::CustomAnswer(action) if !session_running => {
                let event = window.update(cx, |view, _, cx| {
                    let language = view.preparation.as_ref()?.choices.interface_language;
                    if matches!(action, CustomAnswerAction::Open) {
                        if panel.window.isVisible() && view.can_open_plan_settings() {
                            let expected = view.answer_route_selection();
                            view.custom_answers.open(expected, &panel, language);
                        }
                        cx.notify();
                        return None;
                    }
                    let event = view
                        .custom_answers
                        .action(action, &panel, language, send.clone());
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::CustomAnswer(_) => {}
            Message::CustomAnswerFinished(revision, finished) => {
                let event = window.update(cx, |view, _, cx| {
                    let event = view.custom_answers.finished(revision, finished, &panel);
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::SetupChoice(choice)
                if !session_running
                    && match choice.origin {
                        ModelControlOrigin::Preparation => panel.window.isVisible(),
                        ModelControlOrigin::Settings(id) => settings
                            .as_ref()
                            .is_some_and(|settings| settings.id() == id && settings.is_visible()),
                    } =>
            {
                let selection = window.update(cx, |view, _, cx| {
                    let selection = view.apply_setup_choice(choice);
                    cx.notify();
                    selection
                })?;
                if let Some(selection) = selection {
                    publish(&PanelEvent::SetLocalSpeechModel(selection))?;
                }
            }
            Message::SetupChoice(_) => {}
            Message::ModelControl(control)
                if !session_running
                    && match control.origin {
                        ModelControlOrigin::Preparation => panel.window.isVisible(),
                        ModelControlOrigin::Settings(id) => settings
                            .as_ref()
                            .is_some_and(|settings| settings.id() == id && settings.is_visible()),
                    } =>
            {
                let Some(controller) = &mut model else {
                    continue;
                };
                window.update(cx, |view, _, cx| {
                    if view.model_control(control.origin) != Some(control) {
                        return;
                    }
                    let Some(view_model) = view
                        .preparation
                        .as_mut()
                        .and_then(|prep| prep.model.as_mut())
                    else {
                        return;
                    };
                    let state = match control.action {
                        ModelAction::Download | ModelAction::Repair | ModelAction::Resume => {
                            controller.download()
                        }
                        ModelAction::Cancel => {
                            controller.cancel();
                            ModelState::Cancelling
                        }
                    };
                    view_model.set_state(state);
                    cx.notify();
                })?;
            }
            Message::ModelControl(_) => {}
            Message::ModelProgress(identity, progress) => {
                if !model
                    .as_ref()
                    .is_some_and(|controller| controller.owns_event(&identity))
                {
                    continue;
                }
                window.update(cx, |view, _, cx| {
                    if let Some(model) = view
                        .preparation
                        .as_mut()
                        .and_then(|prep| prep.model.as_mut())
                    {
                        if matches!(
                            model.state,
                            ModelState::Downloading | ModelState::Progress(_)
                        ) {
                            model.set_state(ModelState::Progress(progress));
                            cx.notify();
                        }
                    }
                })?;
            }
            Message::ModelFinished(identity, state) => {
                let Some(controller) = model
                    .as_mut()
                    .filter(|controller| controller.owns_event(&identity))
                else {
                    continue;
                };
                controller.finished();
                window.update(cx, |view, _, cx| {
                    if let Some(model) = view
                        .preparation
                        .as_mut()
                        .and_then(|prep| prep.model.as_mut())
                    {
                        model.set_state(state);
                        cx.notify();
                    }
                })?;
            }
            Message::LocalAnswer(action) if !session_running => {
                let event = window.update(cx, |view, _, cx| {
                    if view.plan_settings_open()
                        || view.meeting_context.is_open()
                        || view.custom_answers.open
                        || view.custom_answers.busy()
                    {
                        return None;
                    }
                    if matches!(action, LocalAnswerAction::Open) {
                        if !panel.window.isVisible()
                            || view.settings.is_some()
                            || view.cloud_speech.awaiting_consent()
                            || view
                                .preparation
                                .as_ref()
                                .is_some_and(|prep| prep.submitting)
                        {
                            return None;
                        }
                        view.cloud_speech.close(&panel);
                        if let Some(api) = view.api_answers.as_mut() {
                            api.close(&panel);
                        }
                    }
                    let language = view
                        .preparation
                        .as_ref()
                        .map_or(MeetingLanguage::English, |prep| {
                            prep.choices.interface_language
                        });
                    let event = view
                        .local_answers
                        .as_mut()
                        .and_then(|local| local.action(action, &panel, language, send.clone()));
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::LocalAnswer(_) => {}
            Message::LocalAnswerFinished(revision, finished) => {
                let event = window.update(cx, |view, _, cx| {
                    let event = view
                        .local_answers
                        .as_mut()
                        .and_then(|local| local.finished(revision, finished, &panel));
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::ApiAnswer(action) if !session_running => {
                let event = window.update(cx, |view, _, cx| {
                    if view.plan_settings_open()
                        || view.meeting_context.is_open()
                        || view.custom_answers.open
                        || view.custom_answers.busy()
                    {
                        return None;
                    }
                    if matches!(action, ApiAnswerAction::Open) {
                        if !panel.window.isVisible()
                            || view.settings.is_some()
                            || view.cloud_speech.awaiting_consent()
                            || view
                                .preparation
                                .as_ref()
                                .is_some_and(|prep| prep.submitting)
                        {
                            return None;
                        }
                        view.cloud_speech.close(&panel);
                        if let Some(local) = view.local_answers.as_mut() {
                            local.close(&panel);
                        }
                    }
                    let language = view
                        .preparation
                        .as_ref()
                        .map_or(MeetingLanguage::English, |prep| {
                            prep.choices.interface_language
                        });
                    let event = view
                        .api_answers
                        .as_mut()
                        .and_then(|api| api.action(action, &panel, language, send.clone()));
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::ApiAnswer(_) => {}
            Message::ApiAnswerFinished(revision, finished) => {
                let event = window.update(cx, |view, _, cx| {
                    let language = view
                        .preparation
                        .as_ref()
                        .map_or(MeetingLanguage::English, |prep| {
                            prep.choices.interface_language
                        });
                    let event = view
                        .api_answers
                        .as_mut()
                        .and_then(|api| api.finished(revision, finished, &panel, language));
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::ChatGptSettings(action) if desktop && !session_running => {
                let event = window.update(cx, |view, _, cx| {
                    if matches!(action, ChatGptSettingsAction::Open)
                        && !(panel.window.isVisible() && view.can_open_plan_settings())
                    {
                        return None;
                    }
                    let event = view.chatgpt_settings.action(action);
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::ChatGptSettings(_) => {}
            Message::GrokBuildSettings(action) if desktop && !session_running => {
                let event = window.update(cx, |view, _, cx| {
                    if matches!(action, GrokBuildSettingsAction::Open)
                        && !(panel.window.isVisible() && view.can_open_plan_settings())
                    {
                        return None;
                    }
                    let event = view.grok_build_settings.action(action);
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::GrokBuildSettings(_) => {}
            Message::MeetingAudio(control)
                if session_running
                    && settings.is_none()
                    && panel.window.isVisible()
                    && !panel
                        .window
                        .attachedSheet()
                        .is_some_and(|sheet| sheet.isVisible()) =>
            {
                if window.update(cx, |view, _, _| {
                    view.meeting_audio_control(control.action) == Some(control)
                })? {
                    publish(&PanelEvent::MeetingAudio {
                        revision: initial.revision,
                        session_id: control.session.to_string(),
                        action: control.action,
                        power_revision: control.power_revision,
                    })?;
                }
            }
            Message::MeetingAudio(_) => {}
            Message::RetryMeetingAudio(control)
                if desktop
                    && session_running
                    && settings.is_none()
                    && panel.window.isVisible()
                    && !panel
                        .window
                        .attachedSheet()
                        .is_some_and(|sheet| sheet.isVisible()) =>
            {
                if window.update(cx, |view, _, _| {
                    view.meeting_audio_retry_control(control.source) == Some(control)
                })? {
                    publish(&PanelEvent::Action(ShellAction::RetryAudioSource(
                        control.request(),
                    )))?;
                }
            }
            Message::RetryMeetingAudio(_) => {}
            Message::CloudSpeech(action) if !session_running => {
                let event = window.update(cx, |view, _, cx| {
                    if view.plan_settings_open()
                        || view.meeting_context.is_open()
                        || view.custom_answers.open
                        || view.custom_answers.busy()
                    {
                        return None;
                    }
                    let prep = view.preparation.as_mut()?;
                    let language = prep.choices.interface_language;
                    let event = match action {
                        CloudSpeechAction::ConfirmStart => {
                            let empty = Default::default();
                            let context = if prep.transcription_only {
                                &empty
                            } else {
                                view.meeting_context.start_context()
                            };
                            let result = view.cloud_speech.confirm_start(
                                &prep.choices,
                                context,
                                prep.transcription_only,
                            );
                            prep.submitting = result.is_some();
                            if let Some(PanelEvent::StartWithCloudSpeech { start, .. }) = &result {
                                view.meeting_context.notes_submitted(start.request_id);
                            }
                            result
                        }
                        CloudSpeechAction::CancelStart => {
                            view.cloud_speech.cancel_start();
                            prep.submitting = false;
                            None
                        }
                        _ if view.cloud_speech.awaiting_consent() => return None,
                        CloudSpeechAction::Open if prep.submitting => return None,
                        _ => {
                            if matches!(action, CloudSpeechAction::Open) {
                                if let Some(local) = view.local_answers.as_mut() {
                                    local.close(&panel);
                                }
                                if let Some(api) = view.api_answers.as_mut() {
                                    api.close(&panel);
                                }
                            }
                            view.cloud_speech
                                .action(action, &panel, language, send.clone())
                        }
                    };
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::CloudSpeech(_) => {}
            Message::CloudSpeechFinished(revision, finished) => {
                let event = window.update(cx, |view, _, cx| {
                    let language = view
                        .preparation
                        .as_ref()
                        .map_or(MeetingLanguage::English, |prep| {
                            prep.choices.interface_language
                        });
                    let event = view
                        .cloud_speech
                        .finished(revision, finished, &panel, language);
                    cx.notify();
                    event
                })?;
                if let Some(event) = event {
                    publish(&event)?;
                }
            }
            Message::EndChoice(revision, choice) if panel.window.isVisible() => {
                let effect = window.update(cx, |view, _, cx| {
                    let effect = view.choose_end(revision, choice);
                    if effect.is_some() {
                        cx.notify();
                    }
                    effect
                })?;
                match effect {
                    Some(EndChoiceEffect::ChooseDestination(export)) => {
                        if !export_dialog.show(&panel.window, mtm, revision, export, send.clone()) {
                            let _ = send.send(Message::TranscriptDestination(
                                revision,
                                Err(TranscriptExportError::Unavailable),
                            ));
                        }
                    }
                    Some(EndChoiceEffect::End) => {
                        publish_hide_or_end(cx, window, &panel, ShellAction::End)?
                    }
                    Some(EndChoiceEffect::Cancelled) | None => {}
                }
            }
            Message::EndChoice(..) => {}
            Message::TranscriptDestination(revision, result) if panel.window.isVisible() => {
                let export = window.update(cx, |view, _, cx| {
                    let export = view.received_destination(revision, result);
                    cx.notify();
                    export
                })?;
                if let Some(export) = export {
                    publish(&PanelEvent::SaveTranscriptAndEnd(export))?;
                }
            }
            Message::TranscriptDestination(..) => {}
            Message::ChooseDiagnostics(origin) => {
                let Some(owner_window) =
                    diagnostics_window(origin, &panel.window, settings.as_ref())
                else {
                    continue;
                };
                let request = window.update(cx, |view, _, cx| {
                    let request = view.choose_diagnostics(origin);
                    if request.is_some() {
                        cx.notify();
                    }
                    request
                })?;
                if let Some((request_id, owner, language)) = request {
                    if !export_dialog.show_diagnostics(
                        owner_window,
                        mtm,
                        request_id,
                        &owner,
                        language,
                        send.clone(),
                    ) {
                        let _ = send.send(Message::DiagnosticsDestination {
                            request_id,
                            result: Err(TranscriptExportError::Unavailable),
                        });
                    }
                }
            }
            Message::DiagnosticsDestination { request_id, result } => {
                let export = window.update(cx, |view, _, cx| {
                    let origin = view.diagnostics_origin(request_id)?;
                    let export =
                        if diagnostics_window(origin, &panel.window, settings.as_ref()).is_some() {
                            view.diagnostics_destination(request_id, result)
                        } else {
                            view.cancel_diagnostics();
                            None
                        };
                    cx.notify();
                    export
                })?;
                if let Some(export) = export {
                    publish(&PanelEvent::SaveDiagnostics(export))?;
                }
            }
            Message::Command(PanelCommand::PreparationDiagnostics {
                request_id,
                host_error,
            }) => {
                let request = window.update(cx, |view, _, cx| {
                    if view.cancel_stale_diagnostics() {
                        cx.notify();
                    }
                    let origin = view.diagnostics_origin(request_id)?;
                    view.preparation_diagnostics_path(request_id)
                        .map(|path| (path.to_owned(), origin))
                })?;
                if let Some((path, origin)) = request {
                    let result =
                        if diagnostics_window(origin, &panel.window, settings.as_ref()).is_some() {
                            macos_diagnostics::save_report(
                                &path,
                                [
                                    ("scope", DiagnosticValue::state("meeting_preparation")),
                                    ("phase", DiagnosticValue::state("idle")),
                                    ("hostHasError", DiagnosticValue::flag(host_error)),
                                ]
                                .into_iter()
                                .collect(),
                            )
                        } else {
                            Err(TranscriptExportError::Unavailable)
                        };
                    window.update(cx, |view, _, cx| {
                        view.diagnostics_result(DiagnosticsReply { request_id, result });
                        cx.notify();
                    })?;
                }
            }
            Message::Command(PanelCommand::DiagnosticsResult(reply)) => {
                window.update(cx, |view, _, cx| {
                    view.diagnostics_result(reply);
                    cx.notify();
                })?;
            }
            Message::Command(_) => {}
            Message::ScreenContext(action) => {
                let request = window.update(cx, |view, window, cx| {
                    if let ScreenPickerAction::OpenForRetry(generation) = &action {
                        if !view.can_retry_answer(AnswerRetry::Screen(*generation)) {
                            return None;
                        }
                    }
                    let route = view.screen_context_route().cloned();
                    if matches!(
                        &action,
                        ScreenPickerAction::Open | ScreenPickerAction::OpenForRetry(_)
                    ) && route.is_some()
                    {
                        view.presentation_picker.close();
                        view.select_route(Route::Answer);
                    }
                    let question = match &action {
                        ScreenPickerAction::SendOnce(preview_id)
                            if view.screen_picker.can_send_question(preview_id)
                                && !panel.question.editor.hasMarkedText() =>
                        {
                            Some(panel.question.editor.string().to_string())
                        }
                        _ => None,
                    };
                    let request =
                        view.screen_picker
                            .action(action, route.as_ref(), question, window);
                    cx.notify();
                    request
                })?;
                publish_screen_request(request)?;
            }
            Message::Presentation(action) => {
                let (revoke, request) = window.update(cx, |view, window, cx| {
                    let status = view.presentation_status().cloned();
                    let revoke = if matches!(&action, PresentationPickerAction::Open)
                        && status.is_some()
                        && !view.presentation_picker.is_open()
                    {
                        view.select_route(Route::Answer);
                        view.reset_scroll();
                        view.screen_picker.close_picker(window)
                    } else {
                        None
                    };
                    let visible_answer = view.presentation_answer_id().map(str::to_owned);
                    let request = view.presentation_picker.action(
                        action,
                        status.as_ref(),
                        visible_answer.as_deref(),
                    );
                    cx.notify();
                    (revoke, request)
                })?;
                publish_screen_request(revoke)?;
                if let Some(request) = request {
                    publish(&PanelEvent::Presentation(request))?;
                }
            }
            Message::SubmitDraft(session, submitted)
                if session_running && panel.window.isVisible() =>
            {
                if !panel.question.editor.hasMarkedText()
                    && window.update(cx, |view, _, _| view.can_submit_draft(session))?
                {
                    ask(submitted.unwrap_or_else(|| panel.question.editor.string().to_string()))?;
                }
            }
            Message::SubmitDraft(..) => {}
            Message::ProbeFinished => probing = false,
            Message::ParentClosed => {
                close_settings(&mut settings, cx, &export_dialog, initial.revision)?;
                ensure!(
                    export_dialog.cancel(),
                    "the save sheet remained visible after the host closed"
                );
                drop(pending_update.take());
                // A lost host pipe leaves any staged key's publication uncertain.
                window.update(cx, |view, window, _| {
                    view.chatgpt_settings.close();
                    view.grok_build_settings.close();
                    view.cloud_speech.close(&panel);
                    view.meeting_context.close(&panel);
                    view.custom_answers.close(&panel);
                    view.presentation_picker.close();
                    let _ = view.screen_picker.close(window);
                    if let Some(api) = view.api_answers.as_mut() {
                        api.close(&panel);
                    }
                })?;
                if let Some(model) = &model {
                    model.cancel();
                }
                panel.hide()?;
                window.update(cx, |_, window, _| window.remove_window())?;
                return Ok(());
            }
        }
    }
    Ok(())
}

fn diagnostics_window<'a>(
    origin: DiagnosticsOrigin,
    primary: &'a NSWindow,
    settings: Option<&'a SettingsWindow>,
) -> Option<&'a NSWindow> {
    match origin {
        DiagnosticsOrigin::Primary if settings.is_none() && primary.isVisible() => Some(primary),
        DiagnosticsOrigin::Settings(id) => settings
            .filter(|settings| settings.id() == id && settings.is_visible())
            .map(SettingsWindow::native_window),
        DiagnosticsOrigin::Primary => None,
    }
}

fn can_close_settings(
    settings: Option<&SettingsWindow>,
    primary: WindowHandle<PanelView>,
    cx: &mut AsyncApp,
) -> anyhow::Result<bool> {
    primary.update(cx, |view, _, cx| {
        if settings.is_some_and(SettingsWindow::context_composing) {
            view.meeting_context.finish_composition_before_editing();
            cx.notify();
            return false;
        }
        view.can_close_settings()
    })
}

fn retire_meeting_settings(
    settings: &mut Option<SettingsWindow>,
    primary: WindowHandle<PanelView>,
    cx: &mut AsyncApp,
    export_dialog: &ExportDialog,
    revision: u64,
) -> anyhow::Result<bool> {
    let Some(opened) = settings
        .as_ref()
        .filter(|opened| opened.scope().is_meeting_only())
    else {
        return Ok(false);
    };
    let id = opened.id();
    // The host still owns a pending Hide for full-display sharing.
    // Its Hide command closes both windows, or its rejection lets us show the primary panel.
    let can_retire = primary.update(cx, |view, _, _| {
        view.settings.as_ref().is_some_and(|surface| {
            surface.id == id && surface.sharing != SharingPreparation::Pending
        })
    })?;
    Ok(can_retire && close_settings(settings, cx, export_dialog, revision)?)
}

fn close_settings(
    settings: &mut Option<SettingsWindow>,
    cx: &mut AsyncApp,
    export_dialog: &ExportDialog,
    revision: u64,
) -> anyhow::Result<bool> {
    if let Some(settings) = settings.take() {
        ensure!(
            export_dialog.cancel(),
            "the settings save sheet remained visible"
        );
        settings.close(cx)?;
        // ParentClosed can race cancellation. Always close the native window first.
        let _ = publish(&PanelEvent::TestDisplayShareRecovery {
            revision,
            enabled: false,
        });
        return Ok(true);
    }
    Ok(false)
}

fn publish_placement(placement: Option<PanelGeometry>) -> anyhow::Result<()> {
    if let Some(geometry) = placement {
        let event = if geometry.expanded {
            PanelEvent::MovedExpandedPanel(geometry)
        } else {
            PanelEvent::MovedCompactPanel(geometry)
        };
        publish(&event)?;
    }
    Ok(())
}

fn finish_hide(
    window: WindowHandle<PanelView>,
    cx: &mut AsyncApp,
    panel: NativePanel,
    revision: u64,
    snapshot: PanelSnapshot,
    completed_drag: Option<PanelGeometry>,
) -> anyhow::Result<()> {
    drop(panel);
    window.update(cx, |_, window, _| window.remove_window())?;
    let (completed_compact_drag, completed_expanded_drag) = if snapshot.compact {
        (completed_drag, None)
    } else {
        (None, completed_drag)
    };
    publish(&PanelEvent::Hidden {
        revision,
        snapshot,
        completed_compact_drag,
        completed_expanded_drag,
    })?;
    Ok(())
}

fn apply_text_size(window: &mut gpui::Window, panel: &NativePanel, percent: u8) {
    let scale = f32::from(percent) / 100.0;
    window.set_rem_size(px(DEFAULT_REM * scale));
    panel.set_text_scale(f64::from(scale));
    window.refresh();
}

fn set_meeting_compact(
    cx: &mut AsyncApp,
    window: WindowHandle<PanelView>,
    panel: &NativePanel,
    placement: &mut PanelPlacement,
    compact: bool,
) -> anyhow::Result<()> {
    if compact && panel.question.editor.hasMarkedText() {
        return Ok(());
    }
    let resize = window.update(cx, |view, _, cx| {
        if view.compact_meeting == compact || (compact && !view.can_collapse_meeting()) {
            return None;
        }
        view.compact_meeting = compact;
        cx.notify();
        Some((view.text_size.saved, view.session_running && !compact))
    })?;
    if let Some((percent, editor_visible)) = resize {
        publish_placement(placement.finish_placement(&panel.window))?;
        panel.resize_meeting(compact, percent);
        placement.restore(&panel.window, compact);
        panel.set_editor_visible(editor_visible);
    }
    Ok(())
}

fn reload_local_model(
    window: WindowHandle<PanelView>,
    cx: &mut AsyncApp,
    model: &mut Option<ModelController>,
    send: &UnboundedSender<Message>,
) -> anyhow::Result<()> {
    // Dropping the old controller cancels its work. Its identity cannot
    // match any later controller, including after switching back.
    *model = None;
    window.update(cx, |view, _, cx| {
        let local = view.cloud_speech.saved.is_none();
        let speech_settings = view
            .settings
            .as_ref()
            .is_some_and(|settings| settings.section == SettingsSection::SoundAndSpeech);
        if let Some(prep) = view
            .preparation
            .as_mut()
            .filter(|prep| prep.is_preparing() || speech_settings)
        {
            prep.model = if local {
                let (controller, preview) = ModelController::open(&prep.local_speech, send.clone());
                *model = controller;
                Some(preview)
            } else {
                None
            };
            cx.notify();
        }
    })?;
    Ok(())
}

fn idle_status_item(
    mtm: MainThreadMarker,
    send: UnboundedSender<Message>,
    language: Option<MeetingLanguage>,
) -> StatusItem {
    let menu = match language {
        Some(MeetingLanguage::English) => DESKTOP_IDLE_MENU_EN,
        Some(MeetingLanguage::Russian) => DESKTOP_IDLE_MENU_RU,
        None => IDLE_MENU,
    };
    StatusItem::new(mtm, "Freely", menu, move |action| {
        let _ = send.send(match action {
            IdleMenuAction::Shell(action) => Message::Action(action),
            IdleMenuAction::Settings => Message::SetAppearanceSettingsOpen(true),
            IdleMenuAction::CheckUpdates => Message::CheckUpdates,
        });
    })
}

fn start_update_check(
    revision: u64,
    send: UnboundedSender<Message>,
) -> io::Result<oneshot::Sender<()>> {
    let (cancel, cancelled) = oneshot::channel();
    std::thread::Builder::new()
        .name("freely-update-check".into())
        .spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = cancelled => None,
                        outcome = updates::check() => Some(outcome.ok()),
                    }
                }),
                Err(_) => Some(None),
            };
            if let Some(status) = result {
                let _ = send.send(Message::UpdateChecked(revision, status));
            }
        })?;
    Ok(cancel)
}

fn publish(event: &PanelEvent) -> io::Result<()> {
    write_message(&mut io::stdout().lock(), event)
}

fn close_plan_settings((chatgpt, grok_build): (bool, bool)) -> io::Result<()> {
    if chatgpt {
        publish(&PanelEvent::CloseChatGptSettings)?;
    }
    if grok_build {
        publish(&PanelEvent::CloseGrokBuildSettings)?;
    }
    Ok(())
}

fn publish_screen_request(request: Option<ScreenContextRequest>) -> io::Result<()> {
    if let Some(request) = request {
        publish(&PanelEvent::ScreenContext(request))?;
    }
    Ok(())
}

fn publish_hide_or_end(
    cx: &mut AsyncApp,
    window: WindowHandle<PanelView>,
    panel: &NativePanel,
    action: ShellAction,
) -> anyhow::Result<()> {
    let (revoke, close_plans) = window.update(cx, |view, window, cx| {
        let close_plans = (
            view.chatgpt_settings.close(),
            view.grok_build_settings.close(),
        );
        view.cloud_speech.close(panel);
        view.meeting_context.close(panel);
        view.custom_answers.close(panel);
        view.presentation_picker.close();
        let revoke = view.screen_picker.close(window);
        cx.notify();
        (revoke, close_plans)
    })?;
    close_plan_settings(close_plans)?;
    publish_screen_request(revoke)?;
    publish(&PanelEvent::Action(action))?;
    Ok(())
}

fn change_route(
    cx: &mut AsyncApp,
    window: WindowHandle<PanelView>,
    route: Route,
) -> anyhow::Result<()> {
    let revoke = window.update(cx, |view, window, cx| {
        view.presentation_picker.close();
        let revoke = view.screen_picker.close_picker(window);
        view.select_route(if view.session.transcription_only {
            Route::Transcript
        } else {
            route
        });
        cx.notify();
        revoke
    })?;
    publish_screen_request(revoke)?;
    Ok(())
}

fn ask(question: String) -> io::Result<()> {
    if !question.trim().is_empty() {
        publish(&PanelEvent::Action(ShellAction::Ask { question }))?;
    }
    Ok(())
}

fn focus_question(
    cx: &mut AsyncApp,
    window: WindowHandle<PanelView>,
    panel: &NativePanel,
    placement: &mut PanelPlacement,
) -> anyhow::Result<()> {
    if window.update(cx, |view, _, _| view.session.transcription_only)? {
        return Ok(());
    }
    set_meeting_compact(cx, window, panel, placement, false)?;
    let revoke = window.update(cx, |view, window, cx| {
        let revoke = if matches!(view.route, Route::Transcript) {
            view.screen_picker.close_picker(window)
        } else {
            None
        };
        view.select_route(Route::Answer);
        cx.notify();
        revoke
    })?;
    publish_screen_request(revoke)?;
    panel.focus_question();
    Ok(())
}

struct PassiveProbe {
    watch: PassiveFocusWatch,
    report: PassiveFocusReport,
}

impl PassiveProbe {
    fn start() -> Self {
        let before = frontmost_app_pid();
        Self {
            watch: PassiveFocusWatch::start(),
            report: PassiveFocusReport {
                updates: 0,
                cadence_ms: UPDATE_CADENCE.as_millis() as u64,
                frontmost_before: before,
                frontmost_after: before,
                frontmost_unchanged: before.is_some(),
                app_became_active: false,
                window_became_key: false,
            },
        }
    }

    fn sample(&mut self, mtm: MainThreadMarker, window: &NSWindow) {
        self.report.frontmost_after = frontmost_app_pid();
        self.report.frontmost_unchanged &=
            self.report.frontmost_after == self.report.frontmost_before;
        self.report.app_became_active |=
            self.watch.app_became_active() || is_current_app_active(mtm);
        self.report.window_became_key |= self.watch.window_became_key() || window.isKeyWindow();
    }
}

fn run_probe(
    cx: &AsyncApp,
    window: WindowHandle<PanelView>,
    native: &NSWindow,
    mut probe: PassiveProbe,
    send: UnboundedSender<Message>,
) {
    let native = Weak::new(native);
    cx.spawn(async move |cx| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if let Some(native) = native.load() {
            probe.sample(mtm, &native);
        }
        let start = Instant::now();
        for update in 1..=UPDATE_COUNT {
            let due = start + UPDATE_CADENCE * update as u32;
            cx.background_executor()
                .timer(due.saturating_duration_since(Instant::now()))
                .await;
            let Some(native) = native.load() else {
                return;
            };
            if window
                .update(cx, |view, _, cx| {
                    view.probe_tick = Some(update);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            probe.report.updates = update;
            probe.sample(mtm, &native);
        }
        cx.background_executor().timer(UPDATE_CADENCE).await;
        if let Some(native) = native.load().filter(|window| window.isVisible()) {
            probe.sample(mtm, &native);
            if let Err(error) = publish(&PanelEvent::PassiveResult(probe.report)) {
                eprintln!("Could not report passive focus: {error}");
            }
            let _ = window.update(cx, |view, _, cx| {
                view.probe_tick = None;
                cx.notify();
            });
            let _ = send.send(Message::ProbeFinished);
        }
    })
    .detach();
}
