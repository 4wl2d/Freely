mod smoke;

use anyhow::{bail, Context as _, Result};
use freely_platform_win::ort_tdt::verify_runtime;
use gpui::{
    div, prelude::*, px, rgb, size, Application, Bounds, Context, FocusHandle, TitlebarOptions,
    Window, WindowAppearance, WindowBounds, WindowOptions,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use windows::core::{w, PCWSTR};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

pub fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let result = match args.next() {
        None => run(None).inspect_err(show_startup_error),
        Some(flag) if flag == "--smoke-test" => (|| {
            let output = PathBuf::from(args.next().context("missing smoke result path")?);
            if args.next().is_some() || !output.is_absolute() || output.file_name().is_none() {
                bail!("--smoke-test requires exactly one absolute result path");
            }
            let _deadline = smoke::start_deadline()?;
            run(Some(output))
        })(),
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

fn run(smoke_output: Option<PathBuf>) -> Result<()> {
    let is_smoke = smoke_output.is_some();
    let outcome = Rc::new(RefCell::new(None));
    let launch_outcome = Rc::clone(&outcome);
    Application::new().run(move |cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(520.0), px(360.0)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Freely".into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(360.0), px(280.0))),
            ..Default::default()
        };
        let handle =
            match cx.open_window(options, |_, cx| cx.new(|cx| SetupWindow::new(is_smoke, cx))) {
                Ok(handle) => handle,
                Err(error) => {
                    *launch_outcome.borrow_mut() =
                        Some(Err(error.context("opening the Freely window")));
                    cx.quit();
                    return;
                }
            };
        if let Some(output) = smoke_output {
            cx.spawn(async move |cx| {
                let result = smoke::run(handle, cx, &output).await;
                *launch_outcome.borrow_mut() = Some(result);
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });

    match outcome.take() {
        Some(result) => result,
        None if is_smoke => Err(anyhow::anyhow!("window closed before smoke verification")),
        None => Ok(()),
    }
}

#[derive(Clone, Copy)]
enum RuntimeStatus {
    Checking,
    Available,
    Unavailable,
}

struct SetupWindow {
    runtime: RuntimeStatus,
    retry_focus: FocusHandle,
    smoke_color: Option<u32>,
}

impl SetupWindow {
    fn new(smoke_mode: bool, cx: &mut Context<Self>) -> Self {
        let mut setup = Self {
            runtime: RuntimeStatus::Checking,
            retry_focus: cx.focus_handle().tab_stop(true),
            smoke_color: smoke_mode.then_some(smoke::INITIAL_COLOR),
        };
        if !smoke_mode {
            setup.check_runtime(cx);
        }
        setup
    }

    fn check_runtime(&mut self, cx: &mut Context<Self>) {
        self.runtime = RuntimeStatus::Checking;
        cx.notify();
        let check = cx
            .background_executor()
            .spawn(async { verify_runtime().is_ok() });
        cx.spawn(async move |this, cx| {
            let status = if check.await {
                RuntimeStatus::Available
            } else {
                RuntimeStatus::Unavailable
            };
            let _ = this.update(cx, |this, cx| {
                this.runtime = status;
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SetupWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (canvas, surface, ink, muted, outline, accent) = match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => {
                (0x181a1e, 0x22252b, 0xf0f3f8, 0xb6bfcc, 0x383e48, 0x91bdff)
            }
            _ => (0xf4f6fa, 0xffffff, 0x171e2b, 0x4b576b, 0xd5dde9, 0x1a55a9),
        };
        let runtime = match self.runtime {
            RuntimeStatus::Checking => "Checking local speech runtime…",
            RuntimeStatus::Available => "Local speech runtime available",
            RuntimeStatus::Unavailable => "Local speech runtime unavailable",
        };

        div()
            .relative()
            .size_full()
            .bg(rgb(canvas))
            .text_color(rgb(ink))
            .child(
                div()
                    .id("setup")
                    .size_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Prepare a meeting"),
                            )
                            .child(div().text_sm().text_color(rgb(muted)).child(
                                "Speech is local by default. Freely is idle and capture is off.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .rounded_lg()
                            .border_1()
                            .border_color(rgb(outline))
                            .bg(rgb(surface))
                            .p_4()
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child("Microphone")
                                    .child("Off"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child("Meeting application audio")
                                    .child("Off"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().text_sm().text_color(rgb(muted)).child(runtime))
                            .when(matches!(self.runtime, RuntimeStatus::Unavailable), |row| {
                                row.child(
                                    div()
                                        .id("check-local-runtime")
                                        .track_focus(&self.retry_focus)
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(gpui::transparent_black())
                                        .focus(move |style| style.border_color(rgb(accent)))
                                        .cursor_pointer()
                                        .text_color(rgb(accent))
                                        .child("Check again")
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.check_runtime(cx)),
                                        )
                                        .on_key_down(cx.listener(
                                            |this, event: &gpui::KeyDownEvent, _, cx| {
                                                if matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                ) {
                                                    this.check_runtime(cx);
                                                }
                                            },
                                        )),
                                )
                            }),
                    ),
            )
            .when_some(self.smoke_color, |root, color| {
                root.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h_10()
                        .bg(rgb(color)),
                )
            })
    }
}
