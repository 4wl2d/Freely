//! The IPC reader is the only blocking part of startup. After Show, all input
//! goes through a single queue on GPUI's main thread. Individual handlers own
//! neither the queue nor the event loop, so they cannot reorder host messages.

mod dispatch;
mod exports;
mod idle;
mod lifecycle;
mod meeting;
mod navigation;
mod preparation;
mod probe;
mod providers;
mod settings;
mod sharing;

use crate::appearance::{self, DisplayOptionsWatch};
use crate::export_dialog::ExportDialog;
use crate::model::ModelController;
use crate::native::NativePanel;
use crate::placement::{PanelPlacement, ScreenChangeWatch};
use crate::preparation::Preparation;
use crate::settings_window::SettingsWindow;
use crate::view::welcome::SetupPage;
use crate::view::{PanelView, SavedSettings};
use crate::Message;
use anyhow::{bail, Context as _};
use freely_desktop::macos_status_item::StatusItem;
use freely_mac_host::protocol::{
    read_message, write_message, PanelCommand, PanelEvent, PanelLaunch,
};
use freely_platform_mac::panel::set_accessory_activation_policy;
use gpui::{
    px, size, App, AppContext, Application, AsyncApp, Bounds, Subscription,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};
use objc2::rc::{autoreleasepool, Weak};
use objc2_foundation::MainThreadMarker;
use probe::PassiveProbe;
use std::io::{self, BufReader};
use tokio::sync::{
    mpsc::{self, UnboundedReceiver, UnboundedSender},
    oneshot,
};

const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 520.0;

pub(crate) fn run() -> anyhow::Result<()> {
    let mut input = BufReader::new(io::stdin());
    let Some(PanelCommand::Show(launch)) = read_message(&mut input)
        .map_err(|_| anyhow::anyhow!("Could not read the first panel command"))?
    else {
        bail!("panel helper expects Show as its first command");
    };
    // Capture the frontmost application before GPUI creates a window.
    let probe = launch.probe_passive.then(PassiveProbe::start);
    let (send, messages) = mpsc::unbounded_channel();
    read_host_commands(input, send.clone())?;

    Application::new()
        .with_assets(freely_desktop::icons::Assets)
        .run(move |cx: &mut App| {
            cx.spawn(async move |cx| {
                let result = match PanelRuntime::open(cx, *launch, send, probe) {
                    Ok(runtime) => runtime.serve(cx, messages).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    eprintln!("Freely panel failed: {error:#}");
                    std::process::exit(1);
                }
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        });
    Ok(())
}

fn read_host_commands(
    mut input: BufReader<io::Stdin>,
    commands: UnboundedSender<Message>,
) -> io::Result<()> {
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
    Ok(())
}

fn publish(event: &PanelEvent) -> io::Result<()> {
    write_message(&mut io::stdout().lock(), event)
}

fn publish_if_some(event: Option<PanelEvent>) -> io::Result<()> {
    if let Some(event) = event {
        publish(&event)?;
    }
    Ok(())
}

/// One lifetime across repeated Show and Hide requests.
/// The runtime owns the native resources that must outlive individual renders.
struct PanelRuntime {
    mtm: MainThreadMarker,
    revision: u64,
    desktop: bool,
    hidden: bool,
    deferred_verifications: Vec<Message>,
    toggle_shortcut: Option<freely_mac_host::protocol::ToggleShortcutState>,
    window: WindowHandle<PanelView>,
    panel: NativePanel,
    settings: Option<SettingsWindow>,
    /// The full panel became the strip only to make room for Settings.
    folded_for_settings: bool,
    placement: PanelPlacement,
    export_dialog: ExportDialog,
    model: Option<ModelController>,
    status_item: Option<StatusItem>,
    update_revision: u64,
    pending_update: Option<oneshot::Sender<()>>,
    probing: bool,
    send: UnboundedSender<Message>,
    _display_options: DisplayOptionsWatch,
    _display_changes: Option<ScreenChangeWatch>,
    _window_appearance: Subscription,
}

/// Opens a web page in the browser, or a page of System Settings. GPUI's own
/// `open_url` does not say whether that worked.
fn open_url(url: &str) -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    NSURL::URLWithString(&NSString::from_str(url))
        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
}

enum Flow {
    Continue,
    Shutdown(u64),
    ParentClosed,
}

impl PanelRuntime {
    async fn serve(
        mut self,
        cx: &mut AsyncApp,
        mut messages: UnboundedReceiver<Message>,
    ) -> anyhow::Result<()> {
        while let Some(message) = messages.recv().await {
            match self.dispatch(cx, message)? {
                Flow::Continue => {
                    let search = self.window.read_with(cx, |view, _| view.model_search())?;
                    self.panel.show_model_search(search);
                    self.panel.return_keyboard_to_page();
                    self.refresh_landscape(cx)?
                }
                Flow::Shutdown(revision) => return self.shutdown(cx, revision, messages).await,
                Flow::ParentClosed => break,
            }
        }
        self.disconnect(cx)
    }

    fn open(
        cx: &mut AsyncApp,
        initial: PanelLaunch,
        send: UnboundedSender<Message>,
        probe: Option<PassiveProbe>,
    ) -> anyhow::Result<Self> {
        let mtm = MainThreadMarker::new().context("GPUI must run on the main thread")?;
        set_accessory_activation_policy(mtm);
        freely_platform_mac::capture_privacy::set_enabled(mtm, initial.capture_privacy);
        let desktop = initial.preparation.is_some();
        let initial_language = initial
            .preparation
            .as_ref()
            .map(|choices| choices.interface_language);
        // Saving a speech connection is only one part of the first meeting.
        let setup_page = initial.preparation.as_ref().map(|choices| {
            SetupPage::initial(choices.onboarding_completed || initial.session_running)
        });
        let (model, model_view) = if setup_page == Some(SetupPage::Preparation)
            && !initial.session_running
            && initial.cloud_speech.is_none()
        {
            let (model, view) = ModelController::open(&initial.local_speech, send.clone());
            (model, Some(view))
        } else {
            (None, None)
        };
        let mut preparation = initial.preparation.zip(setup_page).map(|(choices, page)| {
            Preparation::new(choices, initial.local_speech, page, model_view)
                .with_system_audio_reset(initial.system_audio_reset)
        });
        let _display_options = DisplayOptionsWatch::start(send.clone());
        let _display_changes = desktop.then(|| ScreenChangeWatch::start(send.clone()));
        let mut placement =
            PanelPlacement::new(mtm, initial.compact_placement, initial.expanded_placement);
        let (window, panel, _window_appearance) = autoreleasepool(|_| -> anyhow::Result<_> {
            let window = cx.update(|cx| {
                let frame = initial_bounds(initial.snapshot.expanded_size, cx);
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
                        if let Some(prep) = preparation.as_mut() {
                            // Give the first Tab a GPUI dispatch path without making the panel key.
                            let focus = cx.focus_handle().tab_index(0).tab_stop(false);
                            window.focus(&focus);
                            prep.setup_focus = Some(focus);
                        }
                        cx.new(|cx| {
                            // The control that had the keyboard left with its
                            // page. The new page takes over.
                            cx.on_focus_lost(window, |view: &mut PanelView, window, _| {
                                view.focus_setup(window);
                            })
                            .detach();
                            PanelView::new(
                                &initial.snapshot,
                                initial.session,
                                initial.session_running,
                                preparation,
                                SavedSettings {
                                    hint_shortcut: initial.hint_shortcut,
                                    meeting_context: initial.meeting_context,
                                    answer_language: initial.answer_language,
                                    local_answer: initial.local_answer,
                                    api_answer: initial.api_answer,
                                    custom_answer: initial.custom_answer,
                                    chatgpt_answer: initial.chatgpt_answer,
                                    grok_build_answer: initial.grok_build_answer,
                                    cloud_speech: initial.cloud_speech,
                                },
                                send.clone(),
                            )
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
                view.meeting_context.fields = panel.note_slots().map(|slots| {
                    slots.map(|slot| (slot, cx.focus_handle().tab_index(0).tab_stop(true)))
                });
                view.drag_header = panel.drag_header();
                panel.set_question_session(
                    view.question_session(),
                    view.session.transcription_only,
                    view.settings_language(),
                );
                panel.set_question_prompt(&view.question_prompt());
                view.panel_opacity.saved = initial.panel_opacity;
                view.hint_shortcut.toggle = initial.toggle_shortcut;
                view.position_locked = initial.position_locked;
                view.capture_privacy = initial.capture_privacy;
                panel.set_position_locked(initial.position_locked);
                view.text_size.saved = initial.text_size_percent;
                settings::apply_text_size(window, &panel, initial.text_size_percent);
                panel.question.restore(
                    &initial.snapshot.draft,
                    initial.snapshot.selection,
                    initial.snapshot.draft_scroll,
                );
                appearance::refresh(&panel.window, initial.panel_opacity);
                appearance::show_landscape(&panel.window, view.landscape(), mtm);
                cx.notify();
                window.observe_window_appearance(move |_, _| {
                    let _ = watch_send.send(Message::RefreshAppearance);
                })
            })?;
            let compact = window.read_with(cx, |view, _| view.compact_meeting)?;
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
        let status_item = (!initial.session_running).then(|| {
            idle::status_item(
                mtm,
                send.clone(),
                initial_language,
                false,
                initial.toggle_shortcut,
                None,
            )
        });
        let mut runtime = Self {
            mtm,
            revision: initial.revision,
            desktop,
            hidden: false,
            deferred_verifications: Vec::new(),
            toggle_shortcut: initial.toggle_shortcut,
            window,
            panel,
            settings: None,
            folded_for_settings: false,
            placement,
            export_dialog: ExportDialog::default(),
            model,
            status_item,
            update_revision: 0,
            pending_update: None,
            probing: false,
            send,
            _display_options,
            _display_changes,
            _window_appearance,
        };
        if let Some(probe) = probe {
            runtime.start_probe(cx, probe);
        }
        if initial.focus_question && (!desktop || initial.session_running) {
            runtime.focus_question(cx)?;
        }
        publish(&PanelEvent::Shown {
            revision: initial.revision,
        })?;
        Ok(runtime)
    }

    fn session_running(&self, cx: &AsyncApp) -> anyhow::Result<bool> {
        self.window.read_with(cx, |view, _| view.session_running)
    }
}

fn initial_bounds(expanded_size: Option<[f64; 2]>, cx: &mut App) -> Bounds<gpui::Pixels> {
    let mut normal_size = size(px(WIDTH), px(HEIGHT));
    if let Some([width, height]) = expanded_size.filter(|[width, height]| {
        width.is_finite() && height.is_finite() && *width >= 520.0 && *height >= 360.0
    }) {
        if let Some(display) = cx.primary_display() {
            let available = display.bounds().size;
            normal_size = size(
                px(width as f32).min(available.width),
                px(height as f32).min(available.height),
            );
        }
    }
    Bounds::centered(None, normal_size, cx)
}
