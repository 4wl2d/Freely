//! Synthetic state for capturing the actual GPUI panel in the native hosted test binary.
mod controls;

use super::{
    accessibility, presentation, screen_context, smoke, text_field::SubmitQuestion, Desktop,
    LiveMeeting, LocalModelPreparation, Meeting, ModelState, QuestionComposer, SetupWindow, Step,
    TextField, UpdateCheck, COMPACT_SIZE, ONBOARDING_SIZE,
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
use std::time::{Duration, Instant};
use tokio::runtime::{Builder, Handle};
use uuid::Uuid;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_INVALIDATE, RDW_UPDATENOW};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ControlTypePropertyId,
    UIA_NamePropertyId, UIA_TextControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, GetWindowThreadProcessId, SetWindowPos, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW,
};

const PARTIAL_ANSWER: &str = "Measure the same call flow before and after the change.";
const ANSWER_SUFFIX: &str = " Compare p95 latency and check for any increase in missed audio.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Guide(Step),
    Meeting,
    Answer,
    ConnectionError,
    Presentation,
}

impl Surface {
    fn from_environment() -> Result<(Self, &'static str)> {
        match std::env::var("FREELY_HOSTED_SURFACE").as_deref() {
            Ok("guide-welcome") => Ok((
                Self::Guide(Step::Welcome),
                "Freely visual fixture · guide-welcome",
            )),
            Ok("guide-audio") => Ok((
                Self::Guide(Step::Audio),
                "Freely visual fixture · guide-audio",
            )),
            Ok("guide-speech") => Ok((
                Self::Guide(Step::Speech),
                "Freely visual fixture · guide-speech",
            )),
            Ok("guide-answers") => Ok((
                Self::Guide(Step::Answers),
                "Freely visual fixture · guide-answers",
            )),
            Ok("guide-ready") => Ok((
                Self::Guide(Step::Ready),
                "Freely visual fixture · guide-ready",
            )),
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
        let (answer, _) = fixture_answer(true);
        let approved_identity = answer
            .presentation
            .displayed()
            .context("no completed synthetic answer to approve")?
            .identity;
        return run_fixture_window(presentation::surface_fixture_size(), None, move |cx| {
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
    let size = match surface {
        Surface::Meeting => COMPACT_SIZE,
        Surface::Guide(_) => ONBOARDING_SIZE,
        _ => size(px(680.0), px(670.0)),
    };

    let answer_check = (surface == Surface::Answer).then_some(title);
    run_fixture_window(size, answer_check, move |cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
            titlebar: Some(TitlebarOptions {
                // The host captures only the exact final title, after the
                // synthetic UI Automation observations and repaint finish.
                title: Some(
                    if answer_check.is_some() {
                        "Freely visual fixture · checking answer"
                    } else {
                        title
                    }
                    .into(),
                ),
                ..Default::default()
            }),
            show: false,
            focus: false,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let handle = Window::window_handle(window);
            let view = cx.new(|cx| {
                SetupWindow::keep_keyboard(window, cx);
                fixture_panel(surface, desktop, handle, cx)
            });
            let native_accessibility = if answer_check.is_some() {
                view.update(cx, |view, cx| {
                    view.accessibility = accessibility::Bridge::attach(window, cx);
                    view.accessibility.clone()
                })
            } else {
                None
            };
            window.on_window_should_close(cx, move |window, cx| {
                // Keep the adapter through the native window destruction.
                let _keep_accessibility = &native_accessibility;
                window
                    .spawn(cx, async move |cx| {
                        let _ = cx.update(|window, _| window.remove_window());
                    })
                    .detach();
                false
            });
            view
        })
        .map(Into::into)
    })
}

fn run_fixture_window(
    size: Size<Pixels>,
    answer_check: Option<&'static str>,
    open: impl FnOnce(&mut App) -> Result<AnyWindowHandle> + 'static,
) -> Result<()> {
    let outcome = Rc::new(RefCell::new(None));
    let report = Rc::clone(&outcome);
    Application::new()
        .with_assets(freely_desktop::icons::Assets)
        .run(move |cx| match open(cx) {
            Ok(window) => cx
                .spawn(async move |cx| {
                    let result = async {
                        let hwnd = show_without_input(window, size, cx)?;
                        if let Some(title) = answer_check {
                            verify_answer_names(window, hwnd, size, title, cx).await?;
                        }
                        Ok(())
                    }
                    .await;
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

async fn verify_answer_names(
    window: AnyWindowHandle,
    hwnd: HWND,
    size: Size<Pixels>,
    capture_title: &str,
    cx: &mut AsyncApp,
) -> Result<()> {
    let panel = window
        .downcast::<SetupWindow>()
        .context("Expected the synthetic answer panel")?;
    panel.update(cx, |view, _, _| {
        ensure!(
            view.accessibility.is_some(),
            "Could not attach the synthetic UIA bridge"
        );
        Ok(())
    })??;
    panel.update(cx, accessibility::verify_shortcut_end_dialog)??;
    wait_for_answer_name(hwnd, PARTIAL_ANSWER, cx)
        .await
        .context("Streaming answer UIA observation failed")?;
    let meeting = controls::enable_privacy(panel, hwnd, cx).await?;
    panel.update(cx, |view, _, cx| -> Result<()> {
        let live = view
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .context("Synthetic answer meeting is unavailable")?;
        let mut answer = live.answer.clone();
        let identity = answer
            .presentation
            .displayed()
            .context("No synthetic partial answer")?
            .identity;
        // A different expected Name rules out reading the stale streaming node.
        ensure!(
            answer.presentation.append(ANSWER_SUFFIX, identity),
            "Could not extend the synthetic answer"
        );
        ensure!(
            answer
                .presentation
                .finish(identity, AnswerLifecycle::Cancelled, None, None),
            "Could not cancel the synthetic answer"
        );
        live.update_answer(answer, cx);
        cx.notify();
        Ok(())
    })??;
    let stopped_name = format!("{PARTIAL_ANSWER}{ANSWER_SUFFIX}");
    wait_for_answer_name(hwnd, &stopped_name, cx)
        .await
        .context("Cancelled answer UIA observation failed")?;
    controls::restore_and_exercise_panel(panel, window, &meeting, cx).await?;
    panel.update(cx, |view, _, cx| -> Result<()> {
        let live = view
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .context("Synthetic answer meeting is unavailable")?;
        live.update_answer(fixture_answer(true).0, cx);
        cx.notify();
        Ok(())
    })??;
    show_without_input(window, size, cx)?;
    window.update(cx, |_, window, _| window.set_window_title(capture_title))?;
    Ok(())
}

async fn wait_for_answer_name(hwnd: HWND, expected: &str, cx: &AsyncApp) -> Result<()> {
    let raw_handle = hwnd.0 as usize;
    let expected = expected.to_owned();
    let (send, result) = tokio::sync::oneshot::channel();
    // COM may synchronously ask the panel thread for its accessibility object.
    std::thread::Builder::new()
        .name("freely-fixture-uia".into())
        .spawn(move || {
            let _ = send.send(inspect_answer_name(HWND(raw_handle as *mut _), &expected));
        })?;
    tokio::select! {
        observed = result => observed.context("Synthetic UIA probe exited")?,
        _ = cx.background_executor().timer(Duration::from_secs(5)) => {
            bail!("Synthetic UIA probe exceeded its deadline")
        }
    }
}

fn inspect_answer_name(hwnd: HWND, expected: &str) -> Result<()> {
    unsafe {
        let mut pid = 0;
        ensure!(
            GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0 && pid == std::process::id(),
            "Synthetic UIA probe lost its own window"
        );
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let result = (|| -> Result<()> {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let name =
                automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(expected))?;
            let role = automation.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_TextControlTypeId.0),
            )?;
            let condition = automation.CreateAndCondition(&name, &role)?;
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(root) = automation.ElementFromHandle(hwnd) {
                    ensure!(
                        root.CurrentProcessId()? as u32 == pid,
                        "Synthetic UIA root belongs to another process"
                    );
                    if let Ok(node) = root.FindFirst(TreeScope_Descendants, &condition) {
                        ensure!(
                            node.CurrentProcessId()? as u32 == pid
                                && node.CurrentName()? == expected,
                            "Synthetic UIA text node failed its identity check"
                        );
                        return Ok(());
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            bail!("The displayed answer was absent from the synthetic UIA tree");
        })();
        CoUninitialize();
        result
    }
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
            waiting: None,
        },
        settings,
        compact_position: None,
        expanded_position: None,
        onboarding: None,
        rejected_speech: None,
        rejected_answers: None,
        runtime,
        pending_settings: Default::default(),
        model_root: root.join("Models"),
        update_check: UpdateCheck::Idle,
        sources: Default::default(),
        error: None,
        start_error: None,
        last_saved: None,
        ended_unsaved: false,
        last_voices: Default::default(),
        chooser: None,
        more_connections: Default::default(),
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
    if let Surface::Guide(step) = surface {
        fixture_guide(&mut desktop, step);
        panel.transcription_only = step == Step::Ready;
    } else if surface != Surface::ConnectionError {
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

fn fixture_guide(desktop: &mut Desktop, step: Step) {
    use freely_platform_win::wasapi_capture::{WinAudioApplication, WinAudioDevice};
    desktop.onboarding = Some(step);
    // Inventory and model state are synthetic. Resolve the bundled manifest
    // for the displayed size without downloading weights or opening a device.
    let microphone = WinAudioDevice {
        id: "fixture-mic".into(),
        name: "USB microphone".into(),
    };
    let app = WinAudioApplication {
        id: r"C:\Example\Meeting.exe".into(),
        name: "Meeting app".into(),
    };
    let audio = &mut desktop.settings.preferences.audio;
    audio.microphone_device_uid = Some(microphone.id.clone());
    audio.system_audio_enabled = true;
    audio.application_bundle_id = Some(app.id.clone());
    desktop.sources.microphones.push(microphone);
    desktop.sources.applications.push(app);
    desktop.local_model =
        LocalModelPreparation::new(desktop.settings.local_speech.clone(), &desktop.model_root);
    desktop.local_model.state = if matches!(step, Step::Answers | Step::Ready) {
        ModelState::Ready
    } else {
        ModelState::DownloadNeeded
    };
    assert_eq!(desktop.guide().map(|guide| guide.step), Some(step));
}

fn fixture_meeting(expanded: bool, cx: &mut Context<SetupWindow>) -> LiveMeeting {
    let mut live = meeting_state(expanded);
    live.question = expanded.then(|| {
        let input = cx.new(TextField::question);
        let submit = cx.subscribe(&input, |_, _, _: &SubmitQuestion, _| {});
        QuestionComposer {
            input,
            _submit: submit,
        }
    });
    live
}

// No native window, device, or model is needed to check the control routes.
pub(super) fn meeting_state(expanded: bool) -> LiveMeeting {
    let mut transcript = TranscriptSlice::default();
    let answer = if expanded {
        let (answer, question) = fixture_answer(false);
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
    LiveMeeting {
        compact_text_scale_before_show: None,
        local_speech_model: None,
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
        transcript_selection: None,
        answer,
        presentation: presentation::Presentation::default(),
        screen_control: screen_context::ScreenControls::default(),
        cloud_audio: super::CloudAudio::Local,
        has_answers: true,
        transcription_only: false,
        hotkey: None,
        hotkey_chord: None,
        hotkey_issue: None,
        question: None,
        expanded,
        preferences_open: false,
        panel_scroll: ScrollHandle::new(),
        confirm_end: false,
        end_dialog_generation: 0,
        saving: false,
        view: Default::default(),
    }
}

fn fixture_answer(completed: bool) -> (AnswerSlice, QuestionState) {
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
    assert!(answer.presentation.append(PARTIAL_ANSWER, identity));
    if completed {
        assert!(answer.presentation.append(ANSWER_SUFFIX, identity));
        assert!(answer
            .presentation
            .finish(identity, AnswerLifecycle::Completed, None, None));
    }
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
) -> Result<HWND> {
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
    Ok(hwnd)
}
