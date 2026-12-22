//! Own the GPUI loop and the order of native window setup and shutdown.
//! The resident process holds the profile lease and authorizes the first reveal.
//! Smoke tests use the same window wiring without any desktop state or capture.
use super::{
    accessibility, backdrop, close_trace, compact_position, contrast,
    display_share_control::ControlRequest,
    display_share_owner::{self, DisplayShareOwner, PanelPrivacy},
    panel_host::HostedSmokeControl,
    resident_panel::{PanelStartup, Retirement},
    smoke, text_scale, tray, Desktop, SetupWindow, COMPACT_SIZE, MIN_WIDTH, ONBOARDING_SIZE,
    PANEL_SIZE,
};
use anyhow::{bail, Context as _, Result};
use freely_desktop::pending_settings::PendingSettingsWork;
use freely_platform_win::screen_capture::set_screen_captures_blocked;
use gpui::{
    prelude::*, size, App, Application, Bounds, Entity, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowOptions,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::sync::mpsc;

struct Resident {
    desktop: Desktop,
    privacy: PanelPrivacy,
    capture_privacy: bool,
    requests: mpsc::Receiver<ControlRequest>,
}

pub(super) fn run_resident_panel(
    directory: PathBuf,
    startup: PanelStartup,
) -> Result<Option<Retirement>> {
    set_screen_captures_blocked(true);
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let pending_settings = PendingSettingsWork::default();
    let desktop = Desktop::load(
        directory,
        runtime.handle().clone(),
        pending_settings.clone(),
    )?;
    close_trace::mark("panel-desktop-loaded");
    let retired = Rc::new(Cell::new(None));
    let PanelStartup {
        state,
        shortcuts_available,
        capture_privacy,
        requests,
        ready,
        permit,
        owner_connected,
    } = startup;
    let visible = !state.mode().is_hidden();
    let initial_position = desktop.expanded_position;
    let privacy = PanelPrivacy {
        state,
        shortcuts_available,
        retired: Rc::clone(&retired),
        owner_connected,
    };
    let result = run_loop(Ok(()), move |cx, outcome| {
        let handle = open_window(
            Some(Resident {
                desktop,
                privacy,
                capture_privacy,
                requests,
            }),
            cx,
        )?;
        ready
            .send(())
            .map_err(|_| anyhow::anyhow!("The resident Windows owner closed before bootstrap"))?;
        close_trace::mark("panel-ui-ready");
        cx.spawn(async move |cx| {
            if permit.await.is_err() {
                *outcome.borrow_mut() = Err(anyhow::anyhow!(
                    "The resident Windows owner did not authorize the panel"
                ));
                let _ = cx.update(|cx| cx.quit());
                return;
            }
            // Restore while the guard still blocks visible activation. Moving
            // a native window can synchronously reenter GPUI.
            if let Some(position) = initial_position {
                let hwnd = handle.update(cx, |_, window, _| compact_position::panel_handle(window));
                if let Ok(Some(hwnd)) = hwnd {
                    let _ = compact_position::place_in_work_area(hwnd, Some(position), false);
                }
            }
            if visible {
                let _ = handle.update(cx, |view, window, _| {
                    if let Some(owner) = &view.display_share {
                        owner.enable_bootstrap_visibility();
                    }
                    set_screen_captures_blocked(false);
                    window.activate_window();
                    window.refresh();
                    close_trace::mark("panel-window-activation-requested");
                });
            }
        })
        .detach();
        Ok(())
    });
    // Account operations may outlive their editor. Keep the resident owner's
    // lease until all durable writes settle, even when opening the window fails.
    runtime.block_on(pending_settings.settle());
    runtime.shutdown_timeout(Duration::from_secs(2));
    result.map(|()| retired.get())
}

pub(super) fn run_smoke(output: PathBuf, host: Option<HostedSmokeControl>) -> Result<()> {
    set_screen_captures_blocked(false);
    let incomplete = Err(anyhow::anyhow!("window closed before smoke verification"));
    run_loop(incomplete, move |cx, outcome| {
        let handle = open_window(None, cx)?;
        cx.spawn(async move |cx| {
            let result = match smoke::run(handle, cx, &output).await {
                Ok(()) => match host {
                    Some(host) => host.authorize_retirement().await,
                    None => Ok(()),
                },
                Err(error) => Err(error),
            };
            *outcome.borrow_mut() = result;
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
        Ok(())
    })
}

// GPUI returns after shutdown, while the opening callback and any spawned
// tasks run on the window thread. Keep the eventual result on that thread.
fn run_loop(
    default_result: Result<()>,
    open: impl FnOnce(&mut App, Rc<RefCell<Result<()>>>) -> Result<()> + 'static,
) -> Result<()> {
    let outcome = Rc::new(RefCell::new(default_result));
    let result = Rc::clone(&outcome);
    Application::new()
        .with_assets(freely_desktop::icons::Assets)
        .run(move |cx| {
            if close_trace::is_active() {
                cx.on_app_quit(|_| {
                    close_trace::mark("gpui-app-quit");
                    std::future::ready(())
                })
                .detach();
            }
            if let Err(error) = open(cx, Rc::clone(&result)) {
                *result.borrow_mut() = Err(error);
                cx.quit();
            }
        });
    close_trace::mark("gpui-loop-returned");
    outcome.replace(Ok(()))
}

fn open_window(resident: Option<Resident>, cx: &mut App) -> Result<WindowHandle<SetupWindow>> {
    let require_guard = resident.is_some();
    let text_scale_changes = if require_guard {
        text_scale::initialize(cx)
    } else {
        None
    };
    let initial_size = if resident
        .as_ref()
        .is_some_and(|state| state.desktop.onboarding.is_some())
    {
        ONBOARDING_SIZE
    } else {
        PANEL_SIZE
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            initial_size,
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("Freely".into()),
            ..Default::default()
        }),
        window_min_size: Some(size(MIN_WIDTH, COMPACT_SIZE.height)),
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        show: false,
        focus: false,
        ..Default::default()
    };
    let handle = cx
        .open_window(options, |window, cx| {
            let capture_privacy = resident.as_ref().is_some_and(|owner| owner.capture_privacy);
            let (desktop, privacy, requests) = match resident {
                Some(resident) => (
                    Some(resident.desktop),
                    Some(resident.privacy),
                    Some(resident.requests),
                ),
                None => (None, None, None),
            };
            let handle = Window::window_handle(window);
            let (position_events, positions) = tokio::sync::mpsc::channel(8);
            let privacy =
                privacy.map(|privacy| DisplayShareOwner::attach(window, privacy, position_events));
            let view = cx.new(|cx| SetupWindow::new(desktop, handle, privacy, cx));
            view.update(cx, |view, cx| {
                view.capture_privacy
                    .attach(compact_position::panel_handle(window), capture_privacy);
                if close_trace::is_active() {
                    cx.on_release(|_, _| close_trace::mark("gpui-root-releasing"))
                        .detach();
                }
                display_share_owner::listen(requests, cx);
                contrast::observe(window, cx);
                SetupWindow::keep_keyboard(window, cx);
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
            register_close_handler(&view, window, cx);
            view
        })
        .context("opening the Freely window")?;
    close_trace::mark("panel-window-opened");
    if let Some(changes) = text_scale_changes {
        text_scale::observe(handle, changes, cx);
    }
    if !handle
        .read(cx)
        .is_ok_and(|view| view.accessibility.is_some())
    {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        bail!("Could not install Windows UI Automation");
    }
    if require_guard
        && !handle.read(cx).is_ok_and(|view| {
            view.display_share
                .as_ref()
                .is_some_and(DisplayShareOwner::has_guard)
        })
    {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        bail!("Could not install the hidden Windows reveal guard");
    }
    Ok(handle)
}

fn register_close_handler(view: &Entity<SetupWindow>, window: &mut Window, cx: &mut App) {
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
}
