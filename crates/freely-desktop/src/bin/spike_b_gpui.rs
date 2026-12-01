#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This GPUI spike exercises the macOS AppKit backend.");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    macos::run()
}

#[cfg(target_os = "macos")]
#[path = "spike_b_gpui/question_input.rs"]
mod question_input;

#[cfg(target_os = "macos")]
mod macos {
    use super::question_input;
    use anyhow::{bail, ensure, Context as _};
    use freely_platform_mac::memory::{current_process_memory, ProcessMemorySnapshot};
    use freely_platform_mac::panel::{
        configure_floating_panel, frontmost_app_pid, is_current_app_active,
        query_accessibility_display_prefs, set_accessory_activation_policy, show_passive,
        PassiveFocusWatch,
    };
    use gpui::{
        div, point, prelude::*, px, rgb, rgba, size, App, Application, AsyncApp, Bounds, Context,
        Render, SharedString, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
        WindowOptions,
    };
    use objc2::rc::{autoreleasepool, Weak};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSView, NSWindow, NSWindowAnimationBehavior};
    use objc2_foundation::MainThreadMarker;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::time::{Duration, Instant};

    const UPDATE_COUNT: usize = 100;
    const UPDATE_CADENCE: Duration = Duration::from_millis(40);
    const RELEASE_TIMEOUT: Duration = Duration::from_secs(2);
    const MAX_HIDDEN_RSS_MIB: u64 = 30;
    const WIDTH: f32 = 720.0;
    const HEIGHT: f32 = 520.0;

    struct SpikePanelView {
        tick: usize,
        streamed_text: SharedString,
        native_input: bool,
    }

    impl Render for SpikePanelView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let draft = div().w_full().p_2().rounded(px(8.0)).bg(rgba(0x282a2eff));
            let draft = if self.native_input {
                draft.h(px(question_input::EDITOR_HEIGHT as f32))
            } else {
                draft.child("Question draft: How does cancellation fence stale turns?")
            };
            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(rgba(0x1c1d20bf))
                .border_1()
                .border_color(rgba(0xffffff26))
                .rounded(px(12.0))
                .p_4()
                .gap_3()
                .text_color(rgb(0xf2f4f8))
                .child(draft)
                .child(div().flex_1().w_full().p_2().child(format!(
                    "Streaming tick #{}: {}",
                    self.tick, self.streamed_text
                )))
        }
    }

    struct NativePanel {
        window: Weak<NSWindow>,
        content: Weak<NSView>,
        render_layer: Weak<AnyObject>,
    }

    #[derive(serde::Serialize)]
    struct NativeRelease {
        window_released: bool,
        content_released: bool,
        render_layer_released: bool,
        window_visible: Option<bool>,
    }

    impl NativeRelease {
        fn all_released(&self) -> bool {
            self.window_released && self.content_released && self.render_layer_released
        }
    }

    impl NativePanel {
        fn configure_and_show(
            window: &Window,
            mtm: MainThreadMarker,
            native_input: bool,
        ) -> anyhow::Result<Self> {
            let handle = HasWindowHandle::window_handle(window)
                .map_err(|error| anyhow::anyhow!("cannot obtain the GPUI window: {error}"))?;
            let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                bail!("GPUI did not supply an AppKit window handle");
            };
            // GPUI owns the NSView for as long as the window handle is borrowed.
            let view = unsafe { &*handle.ns_view.cast::<NSView>().as_ptr() };
            let ns_window = view.window().context("GPUI view has no NSWindow")?;
            let layer = view.layer().context("GPUI view has no render layer")?;
            configure_floating_panel(&ns_window, true, mtm);
            if native_input {
                let content = ns_window
                    .contentView()
                    .context("GPUI panel has no content view")?;
                question_input::install(&content, view, mtm);
            }
            show_passive(&ns_window);
            ensure!(
                ns_window.isVisible(),
                "the passive GPUI panel is not visible"
            );
            Ok(Self {
                window: Weak::new(&ns_window),
                content: Weak::new(view),
                render_layer: Weak::new(&layer),
            })
        }

        fn release_status(&self) -> NativeRelease {
            let window = self.window.load();
            NativeRelease {
                window_released: window.is_none(),
                content_released: self.content.load().is_none(),
                render_layer_released: self.render_layer.load().is_none(),
                window_visible: window.map(|window| window.isVisible()),
            }
        }

        fn order_out(&self) -> anyhow::Result<()> {
            let window = self
                .window
                .load()
                .context("GPUI panel was released before Hide")?;
            window.setAnimationBehavior(NSWindowAnimationBehavior::None);
            window.orderOut(None);
            ensure!(
                !window.isVisible(),
                "AppKit panel remained visible after Hide"
            );
            Ok(())
        }
    }

    pub fn run() -> anyhow::Result<()> {
        let argument = std::env::args_os().nth(1);
        let native_input = match argument.as_ref().map(|argument| argument.to_str()) {
            None => false,
            Some(Some("--input-smoke")) => return question_input::run_windowless_smoke(),
            Some(Some("--input-panel")) => true,
            Some(_) => bail!("Expected --input-smoke, --input-panel, or no argument"),
        };
        let before_gpui = current_process_memory();
        let initial_frontmost = frontmost_app_pid();
        let focus_watch = PassiveFocusWatch::start();
        Application::new().run(move |cx: &mut App| {
            cx.spawn(async move |cx| {
                match run_probe(
                    cx,
                    before_gpui,
                    initial_frontmost,
                    focus_watch,
                    native_input,
                )
                .await
                {
                    Ok(passed) => std::process::exit(i32::from(!native_input && !passed)),
                    Err(error) => {
                        eprintln!("GPUI spike failed: {error:#}");
                        std::process::exit(1);
                    }
                }
            })
            .detach();
        });
        bail!("the GPUI event loop exited before the probe completed")
    }

    async fn run_probe(
        cx: &mut AsyncApp,
        before_gpui: ProcessMemorySnapshot,
        initial_frontmost: Option<i32>,
        focus_watch: PassiveFocusWatch,
        native_input: bool,
    ) -> anyhow::Result<bool> {
        let mtm = MainThreadMarker::new().context("GPUI probe must run on the main thread")?;
        set_accessory_activation_policy(mtm);
        let idle_before_window = current_process_memory();
        let prefs = query_accessibility_display_prefs();
        // Drain AppKit's temporary window references before returning to the GPUI event loop.
        let (window, panel) = autoreleasepool(|_| -> anyhow::Result<_> {
            let window = cx.update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: point(px(160.0), px(160.0)),
                            size: size(px(WIDTH), px(HEIGHT)),
                        })),
                        titlebar: None,
                        focus: false,
                        show: false,
                        kind: WindowKind::PopUp,
                        is_minimizable: false,
                        // AppKit supplies one backdrop and handles Reduce Transparency.
                        window_background: WindowBackgroundAppearance::Transparent,
                        ..Default::default()
                    },
                    |_, cx| {
                        cx.new(|_| SpikePanelView {
                            tick: 0,
                            streamed_text: "Ready for passive updates.".into(),
                            native_input,
                        })
                    },
                )
            })??;
            let panel = window.update(cx, |_, window, _| {
                NativePanel::configure_and_show(window, mtm, native_input)
            })??;
            Ok((window, panel))
        })?;

        let own_pid = std::process::id() as i32;
        let mut app_active_sample = is_current_app_active(mtm);
        let mut frontmost_is_self = initial_frontmost == Some(own_pid);
        let mut all_focus_samples_available = initial_frontmost.is_some();
        for tick in 1..=UPDATE_COUNT {
            cx.background_executor().timer(UPDATE_CADENCE).await;
            window.update(cx, |view, _, cx| {
                view.tick = tick;
                view.streamed_text = format!(
                    "Chunk {tick}/{UPDATE_COUNT}: Bounded state and revision fencing prevent stale output."
                )
                .into();
                cx.notify();
            })?;
            app_active_sample |= is_current_app_active(mtm);
            let frontmost = frontmost_app_pid();
            frontmost_is_self |= frontmost == Some(own_pid);
            all_focus_samples_available &= frontmost.is_some();
        }
        cx.background_executor().timer(UPDATE_CADENCE).await;
        if native_input {
            eprintln!("The input panel stays open for another 30 seconds.");
            cx.background_executor()
                .timer(Duration::from_secs(30))
                .await;
        }
        let visible = current_process_memory();
        let teardown_start = Instant::now();
        autoreleasepool(|_| -> anyhow::Result<()> {
            panel.order_out()?;
            window.update(cx, |_, window, _| window.remove_window())?;
            Ok(())
        })?;
        let gpui_window_removed = cx.update(|cx| cx.windows().is_empty())?;
        let native_release = loop {
            let release = panel.release_status();
            if release.all_released() || teardown_start.elapsed() >= RELEASE_TIMEOUT {
                break release;
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        };
        let release_elapsed = teardown_start.elapsed();
        let after_release = current_process_memory();
        // Keep the idle memory sample at a fixed time after Hide. Core Animation
        // and the WindowServer can still be reclaiming backing storage after deallocation.
        let remaining_idle_time = RELEASE_TIMEOUT.saturating_sub(release_elapsed);
        if !remaining_idle_time.is_zero() {
            cx.background_executor().timer(remaining_idle_time).await;
        }
        let hidden = current_process_memory();
        let final_frontmost = frontmost_app_pid();
        all_focus_samples_available &= final_frontmost.is_some();
        frontmost_is_self |= final_frontmost == Some(own_pid);
        let passive_focus = all_focus_samples_available
            && !app_active_sample
            && !frontmost_is_self
            && !focus_watch.app_became_active()
            && !focus_watch.window_became_key();
        let teardown_complete = gpui_window_removed && native_release.all_released();
        let hidden_rss_within_budget =
            hidden.resident_bytes > 0 && hidden.resident_bytes <= MAX_HIDDEN_RSS_MIB * 1024 * 1024;
        let passed = passive_focus && teardown_complete && hidden_rss_within_budget;
        let report = serde_json::json!({
            "phase": "phase0-spike-b-gpui",
            "backend": "AppKit",
            "panel_size_points": [WIDTH, HEIGHT],
            "passive_updates_applied": UPDATE_COUNT,
            "cadence_ms": UPDATE_CADENCE.as_millis(),
            "accessibility_prefs": prefs,
            "focus": {
                "all_frontmost_samples_available": all_focus_samples_available,
                "app_active_sample": app_active_sample,
                "frontmost_is_self_sample": frontmost_is_self,
                "app_became_active_notification": focus_watch.app_became_active(),
                "window_became_key_notification": focus_watch.window_became_key(),
            },
            "teardown": {
                "gpui_window_removed": gpui_window_removed,
                "native_release": native_release,
                "observed_at_ms": release_elapsed.as_millis(),
            },
            "memory": {
                "before_gpui": before_gpui,
                "idle_before_window": idle_before_window,
                "visible": visible,
                "after_teardown_observation": after_release,
                "hidden": hidden,
                "hidden_sample_at_ms": teardown_start.elapsed().as_millis(),
            },
            "gate_checks": {
                "passive_focus_zero_activation": passive_focus,
                "window_and_layer_released": teardown_complete,
                "hidden_rss_le_30_mib": hidden_rss_within_budget,
            },
            "interactive_checks": if native_input { "manual_mode" } else { "not_run" },
            "automated_checks_passed": (!native_input).then_some(passed),
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
        Ok(passed)
    }
}
