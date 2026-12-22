//! Exercise native privacy, the menu and both panel layouts on the same
//! synthetic session. No key injection, live devices or profile writes.
use super::{show_without_input, Meeting, SetupWindow, COMPACT_SIZE};
use crate::windows_app::{accessibility::Choice, MIN_PANEL_HEIGHT, MIN_WIDTH};
use anyhow::{ensure, Context as _, Result};
use gpui::{size, AnyWindowHandle, AsyncApp, KeyUpEvent, Keystroke, WindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

type Panel = WindowHandle<SetupWindow>;

// Dispatch inside this GPUI window only. Enter runs the command on key-up.
fn keys(handle: AnyWindowHandle, sequence: &str, cx: &mut AsyncApp) -> Result<()> {
    for name in sequence.split_whitespace() {
        let keystroke = Keystroke::parse(name)?;
        handle.update(cx, |_, window, cx| {
            window.dispatch_keystroke(keystroke.clone(), cx)
        })?;
        if name == "enter" {
            // GPUI's public keystroke helper sends only the press.
            handle
                .downcast::<SetupWindow>()
                .context("Missing panel")?
                .update(cx, |view, window, cx| {
                    view.actions_key_up(&KeyUpEvent { keystroke }, window, cx)
                })?;
        }
    }
    Ok(())
}

async fn visible(panel: Panel, expected: &[&str], cx: &mut AsyncApp) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let buttons = panel
            .update(cx, |view, _, _| {
                view.accessibility
                    .as_ref()
                    .map(|bridge| bridge.painted_buttons())
            })?
            .context("Missing fixture accessibility bridge")?;
        if expected
            .iter()
            .all(|label| buttons.iter().any(|button| button == label))
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Expected {expected:?} in visible controls {buttons:?}"
        );
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
    }
}

pub(super) async fn enable_privacy(
    panel: Panel,
    hwnd: HWND,
    cx: &mut AsyncApp,
) -> Result<Arc<Meeting>> {
    visible(
        panel,
        &[
            "Privacy off",
            "Pause",
            // The composer's one button. Ask takes its place for typed words.
            "Hint",
            "Actions · Ctrl+K",
            "Meeting preferences",
            "Collapse",
            "End meeting…",
        ],
        cx,
    )
    .await?;
    let (meeting, status) = panel.update(cx, |view, window, cx| -> Result<_> {
        let active = view
            .desktop
            .as_ref()
            .and_then(|d| d.meeting.as_ref())
            .context("No active meeting")?;
        let meeting = Arc::clone(&active.meeting);
        view.capture_privacy.attach(Some(hwnd), false);
        let off = Choice::Privacy(view.privacy_status());
        off.clone().invoke(view, window, cx);
        // A second invocation of the old control must not expose the panel.
        off.invoke(view, window, cx);
        ensure!(view.privacy_status().enabled, "Privacy was not requested");
        Ok((meeting, view.privacy_status()))
    })??;
    let title = if status.failed {
        "Privacy on · Check capture"
    } else {
        "Privacy on"
    };
    visible(panel, &[title, "Hint"], cx).await?;
    Ok(meeting)
}

pub(super) async fn restore_and_exercise_panel(
    panel: Panel,
    window: AnyWindowHandle,
    meeting: &Arc<Meeting>,
    cx: &mut AsyncApp,
) -> Result<()> {
    panel.update(cx, |view, window, cx| -> Result<()> {
        Choice::Privacy(view.privacy_status()).invoke(view, window, cx);
        ensure!(!view.privacy_status().enabled, "Privacy stayed enabled");
        let active = view
            .desktop
            .as_ref()
            .and_then(|d| d.meeting.as_ref())
            .context("Meeting ended")?;
        ensure!(
            Arc::ptr_eq(meeting, &active.meeting) && active.status.capture_started,
            "Privacy replaced or interrupted the synthetic meeting"
        );
        Ok(())
    })??;
    show_without_input(window, size(MIN_WIDTH, MIN_PANEL_HEIGHT), cx)?;
    // The smallest panel leaves Meeting preferences to Actions.
    visible(
        panel,
        &[
            "Privacy off",
            "Actions · Ctrl+K",
            "Collapse",
            "End meeting…",
        ],
        cx,
    )
    .await?;
    panel.update(cx, |view, window, cx| view.collapse_meeting(window, cx))?;
    show_without_input(window, COMPACT_SIZE, cx)?;
    visible(
        panel,
        &[
            "Privacy off",
            "Pause",
            "Hint",
            "Actions · Ctrl+K",
            "Expand",
            "End meeting…",
        ],
        cx,
    )
    .await?;
    keys(window, "ctrl-k c l a r i f y", cx)?;
    visible(panel, &["Clarify"], cx).await?;
    keys(
        window,
        "escape ctrl-k m e e t i n g space p r e f e r e n c e s enter",
        cx,
    )?;
    visible(panel, &["Back to the meeting"], cx).await?;
    // The way back has the keyboard and leaves with the page. The panel
    // takes it over, or Ctrl+K would reach nothing.
    keys(
        window,
        "shift-tab escape ctrl-k e n d space m e e t i n g enter",
        cx,
    )?;
    // The synthetic meeting has a transcript, so the primary keeps it, as on
    // the Mac. Don't save turns the primary into End without saving.
    visible(panel, &["Keep meeting running", "Save and end"], cx).await?;
    panel.update(cx, |view, _, cx| {
        view.choose_end_copy(crate::windows_app::meeting_layout::EndCopy::Nothing, cx)
    })?;
    visible(panel, &["Keep meeting running", "End without saving"], cx).await?;
    keys(window, "escape", cx)?;
    show_without_input(window, size(gpui::px(680.), gpui::px(670.)), cx)?;
    panel.update(cx, |view, _, cx| {
        view.desktop.as_mut().unwrap().settings.interface_language =
            freely_storage::InterfaceLanguage::Russian;
        cx.notify();
    })?;
    visible(
        panel,
        &["Защита выкл.", "Пауза", "Параметры встречи", "Свернуть"],
        cx,
    )
    .await?;
    panel.update(cx, |view, _, cx| {
        view.desktop.as_mut().unwrap().settings.interface_language =
            freely_storage::InterfaceLanguage::English;
        cx.notify();
    })?;
    visible(panel, &["Privacy off", "Hint"], cx).await?;
    Ok(())
}
