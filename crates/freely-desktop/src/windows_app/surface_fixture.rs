//! Synthetic state for capturing the actual GPUI panel in the native hosted test binary.
use super::{
    presentation, screen_context, smoke, Desktop, LiveMeeting, LocalModelPreparation, Meeting,
    ModelState, QuestionComposer, SetupWindow, SubmitQuestion, TextField, UpdateCheck,
    COMPACT_SIZE,
};
use anyhow::{bail, ensure, Context as _, Result};
use freely_app::{AnswerSlice, AudioInputLevel, SessionStatusSlice, TranscriptSlice};
use freely_core::{
    AnswerLifecycle, AudioSource, GenerationId, GenerationIdentity, QuestionId, QuestionState,
    QuestionTrigger, SegmentId, SessionEpoch, SessionPhase, SourceEpoch, SourceStatus,
    TranscriptFinality, TranscriptSegment,
};
use freely_llm::local_answer::LocalAnswerError;
use freely_platform_win::screen_capture::{ScreenFrame, ScreenSize};
use freely_storage::{DesktopSettings, DesktopSettingsStore};
use gpui::{
    px, size, AnyWindowHandle, App, AppContext, Application, AsyncApp, Bounds, Context, Pixels,
    ScrollHandle, Size, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use tokio::runtime::{Builder, Handle};
use uuid::Uuid;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_INVALIDATE, RDW_UPDATENOW};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SWP_SHOWWINDOW,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Meeting,
    Answer,
    ConnectionError,
    Presentation,
}

impl Surface {
    fn from_environment() -> Result<(Self, &'static str)> {
        match std::env::var("FREELY_HOSTED_SURFACE").as_deref() {
            Ok("meeting") => Ok((Self::Meeting, "Freely visual fixture · meeting")),
            Ok("answer") => Ok((Self::Answer, "Freely visual fixture · answer")),
            Ok("connection-error") => Ok((
                Self::ConnectionError,
                "Freely visual fixture · connection-error",
            )),
            Ok("presentation") => Ok((Self::Presentation, "Freely Presentation")),
            _ => bail!("Select a supported hosted visual fixture"),
        }
    }
}

#[test]
#[ignore = "opens a synthetic panel in the explicitly selected Windows hosted job"]
fn hosted_surface_fixture() -> Result<()> {
    ensure!(
        std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
            && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"),
        "Visual fixtures only run on GitHub-hosted Windows runners"
    );
    let (surface, title) = Surface::from_environment()?;
    let _deadline = smoke::start_deadline()?;
    if surface == Surface::Presentation {
        let (answer, _) = fixture_answer();
        let approved_identity = answer
            .presentation
            .displayed()
            .context("no completed synthetic answer to approve")?
            .identity;
        return run_fixture_window(presentation::surface_fixture_size(), move |cx| {
            presentation::open_surface_fixture(
                fixture_source_frame(),
                &answer,
                approved_identity,
                cx,
            )
        });
    }
    let scratch = tempfile::tempdir_in(std::env::current_dir()?)?;
    let runtime = Builder::new_current_thread().build()?;
    let desktop = fixture_desktop(scratch.path(), runtime.handle().clone());
    let size = if surface == Surface::Meeting {
        COMPACT_SIZE
    } else {
        size(px(680.0), px(670.0))
    };

    run_fixture_window(size, move |cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            show: false,
            focus: false,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let handle = Window::window_handle(window);
            window.on_window_should_close(cx, |window, cx| {
                window
                    .spawn(cx, async move |cx| {
                        let _ = cx.update(|window, _| window.remove_window());
                    })
                    .detach();
                false
            });
            cx.new(|cx| fixture_panel(surface, desktop, handle, cx))
        })
        .map(Into::into)
    })
}

fn run_fixture_window(
    size: Size<Pixels>,
    open: impl FnOnce(&mut App) -> Result<AnyWindowHandle> + 'static,
) -> Result<()> {
    let outcome = Rc::new(RefCell::new(None));
    let report = Rc::clone(&outcome);
    Application::new().run(move |cx| match open(cx) {
        Ok(window) => cx
            .spawn(async move |cx| {
                let result = show_without_input(window, size, cx);
                let failed = result.is_err();
                *report.borrow_mut() = Some(result);
                if failed {
                    let _ = cx.update(|cx| cx.quit());
                }
            })
            .detach(),
        Err(error) => {
            *report.borrow_mut() = Some(Err(error));
            cx.quit();
        }
    });
    let result = outcome.borrow_mut().take();
    result.context("The hosted visual fixture exited before revealing its window")?
}

fn fixture_desktop(root: &Path, runtime: Handle) -> Desktop {
    let settings = DesktopSettings::default();
    Desktop {
        settings_store: DesktopSettingsStore::new(root.to_path_buf()),
        local_model: LocalModelPreparation {
            selection: settings.local_speech.clone(),
            installation: None,
            state: ModelState::DownloadNeeded,
            cancel: None,
        },
        settings,
        compact_position: None,
        welcome_language: None,
        runtime,
        pending_settings: Default::default(),
        model_root: root.join("Models"),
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
    }
}

fn fixture_panel(
    surface: Surface,
    mut desktop: Desktop,
    window: gpui::AnyWindowHandle,
    cx: &mut Context<SetupWindow>,
) -> SetupWindow {
    // Attaching the fixture after construction avoids inventory and model preparation.
    let mut panel = SetupWindow::new(None, window, None, cx);
    panel.smoke_color = None;
    if surface != Surface::ConnectionError {
        desktop.meeting = Some(fixture_meeting(surface == Surface::Answer, cx));
    }
    panel.desktop = Some(desktop);
    if surface == Surface::ConnectionError {
        panel.open_answers(cx);
        panel
            .answer_setup
            .as_mut()
            .expect("the temporary settings allow the answer editor to open")
            .error = Some(LocalAnswerError::Network.to_string());
    }
    panel
}

fn fixture_meeting(expanded: bool, cx: &mut Context<SetupWindow>) -> LiveMeeting {
    let mut transcript = TranscriptSlice::default();
    let answer = if expanded {
        let (answer, question) = fixture_answer();
        transcript.segments = Arc::new(vec![TranscriptSegment {
            id: SegmentId::from_uuid(Uuid::from_u128(12)),
            source: AudioSource::SystemAudio,
            stream_epoch: SourceEpoch::new(1),
            sequence: 1,
            start_time: 722.0,
            end_time: 724.0,
            text: question.text.clone(),
            confidence: None,
            finality: TranscriptFinality::Final,
            revision: 1,
        }]);
        transcript.last_question = Some(question);
        answer
    } else {
        AnswerSlice::default()
    };
    let answer_text = answer
        .presentation
        .displayed()
        .map(|visible| cx.new(|cx| TextField::answer(&visible.text, cx)));
    let question = expanded.then(|| {
        let input = cx.new(TextField::question);
        let submit = cx.subscribe(&input, |_, _, _: &SubmitQuestion, _| {});
        QuestionComposer {
            input,
            _submit: submit,
        }
    });
    LiveMeeting {
        compact_text_scale_before_show: None,
        local_whisper_model: None,
        meeting: Meeting::surface_fixture(),
        status: SessionStatusSlice {
            session_id: Some(Uuid::from_u128(9)),
            phase: SessionPhase::Running,
            capture_started: true,
            sources: [
                (AudioSource::LocalUser, SourceStatus::Running),
                (AudioSource::SystemAudio, SourceStatus::Running),
            ]
            .into(),
            input_levels: [
                (AudioSource::LocalUser, AudioInputLevel::Medium),
                (AudioSource::SystemAudio, AudioInputLevel::Low),
            ]
            .into(),
            elapsed_seconds: 768.0,
            ..SessionStatusSlice::default()
        },
        system_audio_name: Some("Meeting app".into()),
        transcript,
        answer,
        answer_text,
        presentation: presentation::Presentation::default(),
        screen_control: screen_context::ScreenControls::default(),
        cloud_speech_active: false,
        cloud_speech_revoked: false,
        cloud_speech_revocation_pending: false,
        has_answers: true,
        hotkey: None,
        hotkey_chord: None,
        hotkey_issue: None,
        question,
        expanded,
        panel_scroll: ScrollHandle::new(),
        confirm_end: false,
        end_dialog_generation: 0,
        saving: false,
    }
}

fn fixture_answer() -> (AnswerSlice, QuestionState) {
    let question = QuestionState {
        id: QuestionId::from_uuid(Uuid::from_u128(10)),
        revision: 1,
        supporting_turn_ids: Vec::new(),
        text: "How will we tell if the change helped?".into(),
        trigger_reason: QuestionTrigger::Interrogative,
        related_prior_question: None,
        antecedent: None,
        source: Some(AudioSource::SystemAudio),
    };
    let identity = GenerationIdentity {
        session_epoch: SessionEpoch::new(1),
        generation_id: GenerationId::from_uuid(Uuid::from_u128(11)),
        question_id: question.id,
        question_revision: question.revision,
    };
    let mut answer = AnswerSlice::default();
    answer.presentation.begin(identity, question.clone());
    assert!(answer.presentation.append(
        "Measure the same call flow before and after the change. Compare p95 latency and check for any increase in missed audio.",
        identity,
    ));
    assert!(answer
        .presentation
        .finish(identity, AnswerLifecycle::Completed, None, None));
    (answer, question)
}

fn fixture_source_frame() -> ScreenFrame {
    let size = ScreenSize {
        width: 960,
        height: 540,
    };
    let bars = [124, 190, 168, 244, 212];
    let mut bgra = Vec::with_capacity((size.width * size.height * 4) as usize);
    for y in 0..size.height {
        for x in 0..size.width {
            let height = x.checked_sub(180).and_then(|offset| {
                bars.get((offset / 136) as usize)
                    .filter(|_| offset % 136 < 86)
            });
            let color = if y < 66 {
                [0x41, 0x32, 0x22, 0xff]
            } else if x < 122 {
                [0xe5, 0xdf, 0xd9, 0xff]
            } else if height.is_some_and(|height| (390 - *height..390).contains(&y)) {
                [0xa9, 0x76, 0x3a, 0xff]
            } else if (100..=390).contains(&y) && y % 48 < 2 {
                [0xe2, 0xdd, 0xd7, 0xff]
            } else {
                [0xf5, 0xf3, 0xef, 0xff]
            };
            bgra.extend_from_slice(&color);
        }
    }
    ScreenFrame { size, bgra }
}

fn show_without_input(
    window: AnyWindowHandle,
    size: Size<Pixels>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (hwnd, scale) = window.update(cx, |_, window, _| -> Result<(HWND, f32)> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|_| anyhow::anyhow!("The visual fixture has no native window handle"))?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            bail!("The visual fixture did not create a Win32 window");
        };
        Ok((HWND(handle.hwnd.get() as *mut _), window.scale_factor()))
    })??;
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER;
    unsafe {
        let _ = EnableWindow(hwnd, false);
        ensure!(
            !IsWindowEnabled(hwnd).as_bool(),
            "Could not disable fixture window input"
        );
        // Hidden GPUI windows defer their requested placement to activation.
        // Apply the intended client dimensions without activating. WM_SIZE
        // resizes the renderer, which otherwise starts with a 1×1 swap chain.
        let mut client = RECT::default();
        let mut outer = RECT::default();
        GetClientRect(hwnd, &mut client)?;
        GetWindowRect(hwnd, &mut outer)?;
        let client_width = client.right - client.left;
        let client_height = client.bottom - client.top;
        let width = (f32::from(size.width) * scale).round() as i32;
        let height = (f32::from(size.height) * scale).round() as i32;
        let outer_width = width + (outer.right - outer.left - client_width);
        let outer_height = height + (outer.bottom - outer.top - client_height);
        if (client_width, client_height) == (width, height) {
            SetWindowPos(hwnd, None, 0, 0, outer_width - 1, outer_height, flags)?;
        }
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            outer_width,
            outer_height,
            flags | SWP_SHOWWINDOW,
        )?;
    }
    window.update(cx, |_, window, _| window.refresh())?;
    // Deliver WM_PAINT after releasing the GPUI borrow, then allow DWM to
    // consume the frame before the separate process finishes its readback.
    unsafe {
        RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW).ok()?;
        DwmFlush()?;
    }
    Ok(())
}
