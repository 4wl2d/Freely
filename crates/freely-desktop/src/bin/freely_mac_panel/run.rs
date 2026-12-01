use crate::native::NativePanel;
use crate::view::PanelView;
use anyhow::{bail, Context as _};
use freely_desktop::macos_status_item::StatusItem;
use freely_mac_host::protocol::{
    read_message, write_message, PanelCommand, PanelEvent, PanelSnapshot, PassiveFocusReport,
    Route, SessionSnapshot, ShellAction,
};
use freely_platform_mac::panel::{
    frontmost_app_pid, is_current_app_active, set_accessory_activation_policy, PassiveFocusWatch,
};
use gpui::{
    px, size, App, AppContext, Application, AsyncApp, Bounds, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions,
};
use objc2::rc::{autoreleasepool, Weak};
use objc2_app_kit::{NSTextInputClient, NSWindow};
use objc2_foundation::MainThreadMarker;
use std::io::{self, BufReader};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 520.0;
pub const EDITOR_HEIGHT: f64 = 62.0;
const UPDATE_COUNT: usize = 100;
const UPDATE_CADENCE: Duration = Duration::from_millis(40);
const IDLE_MENU: &[(&str, ShellAction)] = &[
    ("Focus question", ShellAction::FocusQuestion),
    ("Start session", ShellAction::Start),
    ("Hide Freely", ShellAction::Hide),
];

pub enum Message {
    Command(PanelCommand),
    Action(ShellAction),
    SubmitDraft,
    ProbeFinished,
    ParentClosed,
}

struct InitialPanel {
    revision: u64,
    snapshot: PanelSnapshot,
    session: SessionSnapshot,
    session_running: bool,
    focus_question: bool,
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
        probe_passive,
    }) = read_message(&mut input)?
    else {
        bail!("panel helper expects Show as its first command");
    };
    let initial = InitialPanel {
        revision,
        snapshot,
        session,
        session_running,
        focus_question,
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
                    Err(error) => {
                        eprintln!("Panel IPC failed: {error}");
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
    let (window, panel) = autoreleasepool(|_| -> anyhow::Result<_> {
        let window = cx.update(|cx| {
            let frame = Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx);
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
                |_, cx| {
                    cx.new(|_| {
                        PanelView::new(
                            &initial.snapshot,
                            initial.session,
                            initial.session_running,
                            send.clone(),
                        )
                    })
                },
            )
        })??;
        let panel = window.update(cx, |_, window, _| {
            NativePanel::new(window, mtm, &initial.snapshot, send.clone())
        })??;
        panel.show()?;
        Ok((window, panel))
    })?;

    let mut session_running = initial.session_running;
    let mut status_item = (!session_running).then(|| idle_status_item(mtm, send.clone()));
    let mut probing = initial.passive_probe.is_some();
    if let Some(probe) = initial.passive_probe {
        run_probe(cx, window, &panel.window, probe, send.clone());
    }
    if initial.focus_question {
        focus_question(cx, window, &panel)?;
    }
    publish(&PanelEvent::Shown {
        revision: initial.revision,
    })?;

    while let Some(message) = messages.recv().await {
        match message {
            Message::Command(PanelCommand::Hide { revision }) if revision >= initial.revision => {
                let snapshot = window.update(cx, |view, _, _| PanelSnapshot {
                    route: view.route,
                    scroll: view.scroll_offset(),
                    draft: panel.question.editor.string().to_string(),
                    selection: panel.question.selection(),
                    draft_scroll: panel.question.scroll_offset(),
                })?;
                panel.hide()?;
                drop(status_item);
                drop(panel);
                window.update(cx, |_, window, _| window.remove_window())?;
                publish(&PanelEvent::Hidden { revision, snapshot })?;
                return Ok(());
            }
            Message::Command(PanelCommand::FocusQuestion) => focus_question(cx, window, &panel)?,
            Message::Command(PanelCommand::Session { running, snapshot }) => {
                window.update(cx, |view, _, cx| {
                    view.session = snapshot;
                    view.session_running = running;
                    cx.notify();
                })?;
                if running != session_running {
                    status_item = (!running).then(|| idle_status_item(mtm, send.clone()));
                    session_running = running;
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
            Message::Command(_) => {}
            Message::Action(ShellAction::Ask { question }) if session_running => {
                ask(question)?;
            }
            Message::Action(ShellAction::Ask { .. }) => {}
            Message::Action(action) => publish(&PanelEvent::Action(action))?,
            Message::SubmitDraft if session_running => {
                if !panel.question.editor.hasMarkedText() {
                    ask(panel.question.editor.string().to_string())?;
                }
            }
            Message::SubmitDraft => {}
            Message::ProbeFinished => probing = false,
            Message::ParentClosed => {
                panel.hide()?;
                window.update(cx, |_, window, _| window.remove_window())?;
                return Ok(());
            }
        }
    }
    Ok(())
}

fn idle_status_item(mtm: MainThreadMarker, send: UnboundedSender<Message>) -> StatusItem {
    StatusItem::new(mtm, "Freely", IDLE_MENU, move |action| {
        let _ = send.send(Message::Action(action));
    })
}

fn publish(event: &PanelEvent) -> io::Result<()> {
    write_message(&mut io::stdout().lock(), event)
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
) -> anyhow::Result<()> {
    window.update(cx, |view, _, cx| {
        view.select_route(Route::Answer);
        cx.notify();
    })?;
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
