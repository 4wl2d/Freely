//! Passive-focus instrumentation is requested explicitly by the native QA harness.
use super::{publish, PanelRuntime};
use crate::Message;
use freely_mac_host::protocol::{PanelEvent, PassiveFocusReport};
use freely_platform_mac::panel::{frontmost_app_pid, is_current_app_active, PassiveFocusWatch};
use gpui::AsyncApp;
use objc2::rc::Weak;
use objc2_app_kit::NSWindow;
use objc2_foundation::MainThreadMarker;
use std::time::{Duration, Instant};

const UPDATE_COUNT: usize = 100;
const UPDATE_CADENCE: Duration = Duration::from_millis(40);

pub(super) struct PassiveProbe {
    watch: PassiveFocusWatch,
    report: PassiveFocusReport,
}

impl PassiveProbe {
    pub(super) fn start() -> Self {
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

impl PanelRuntime {
    pub(super) fn request_probe(&mut self, cx: &AsyncApp) {
        if !self.probing {
            self.start_probe(cx, PassiveProbe::start());
        }
    }

    pub(super) fn start_probe(&mut self, cx: &AsyncApp, mut probe: PassiveProbe) {
        self.probing = true;
        let window = self.window;
        let native = Weak::new(&*self.panel.window);
        let send = self.send.clone();
        let mtm = self.mtm;
        cx.spawn(async move |cx| {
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
                    break;
                };
                if window
                    .update(cx, |view, _, cx| {
                        view.probe_tick = Some(update);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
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
            }
            // An open Settings window can hide the panel while the probe runs.
            // Always retire the overlay and release the in-flight guard.
            let _ = window.update(cx, |view, _, cx| {
                view.probe_tick = None;
                cx.notify();
            });
            let _ = send.send(Message::ProbeFinished);
        })
        .detach();
    }
}
