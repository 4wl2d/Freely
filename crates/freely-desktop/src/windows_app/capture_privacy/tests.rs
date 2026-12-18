use super::*;
use windows::core::w;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_POPUP,
};

#[test]
fn blanking_and_total_failure_both_report_incomplete_exclusion() {
    for accepted in [Some(WDA_EXCLUDEFROMCAPTURE), Some(WDA_MONITOR), None] {
        let mut requests = Vec::new();
        let complete = exclude_or_blank(|affinity| {
            requests.push(affinity);
            Some(affinity) == accepted
        });
        if accepted == Some(WDA_EXCLUDEFROMCAPTURE) {
            assert!(complete);
            assert_eq!(requests, [WDA_EXCLUDEFROMCAPTURE]);
        } else {
            assert!(!complete);
            assert_eq!(requests, [WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR]);
        }
    }
}

#[test]
fn missing_primary_reports_failure_once_and_disable_clears_the_warning() {
    let (tx, mut rx) = mpsc::channel(2);
    let mut controller = Controller::with_notifications(tx);
    assert_eq!(controller.state.status.get(), Status::default());
    controller.attach(None, true);
    let limited = Status {
        enabled: true,
        failed: true,
    };
    assert_eq!(controller.state.status.get(), limited);
    controller.state.warn();
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());
    controller.request(false);
    assert_eq!(controller.state.status.get(), Status::default());
    assert!(CURRENT.with_borrow(Weak::upgrade).is_none());
}

#[test]
fn a_failed_restore_keeps_the_request_off_and_only_retries_the_failed_window() {
    let (tx, mut rx) = mpsc::channel(1);
    let mut controller = Controller::with_notifications(tx);
    let first = TestWindow::new(WS_POPUP, None);
    let second = TestWindow::new(WS_POPUP, None);
    controller
        .state
        .windows
        .borrow_mut()
        .extend([first.0, second.0]);
    controller.state.restore(|hwnd| hwnd == second.0);
    assert_eq!(
        controller.state.status.get(),
        Status {
            enabled: false,
            failed: true
        }
    );
    assert!(rx.try_recv().is_ok());
    assert_eq!(*controller.state.windows.borrow(), [first.0]);
    // A closed window must no longer block restoration.
    drop(first);
    controller.request(false);
    assert!(controller.state.windows.borrow().is_empty());
    assert_eq!(controller.state.status.get(), Status::default());
}

/// Unshown, empty Win32 controls only. The hosted compositor smoke covers
/// actual pixels, while this checks enumeration scope and the pre-show hook.
struct TestWindow(HWND);

impl TestWindow {
    fn new(style: WINDOW_STYLE, owner: Option<HWND>) -> Self {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                style,
                0,
                0,
                1,
                1,
                owner,
                None,
                None,
                None,
            )
        }
        .unwrap();
        Self(hwnd)
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

#[test]
fn monitor_new_dialogs_skip_child_controls_and_restore_hidden_windows() {
    let (tx, _rx) = mpsc::channel(1);
    let primary = TestWindow::new(WS_POPUP, None);
    let child = TestWindow::new(WS_CHILD, Some(primary.0));
    let mut controller = Controller::with_notifications(tx);
    controller.attach(Some(primary.0), true);
    assert!(!controller.state.windows.borrow().contains(&primary.0));
    before_show(primary.0);
    before_show(child.0);
    assert!(controller.state.windows.borrow().contains(&primary.0));
    assert!(!controller.state.windows.borrow().contains(&child.0));

    let popup = TestWindow::new(WS_POPUP, Some(primary.0));
    unsafe { SendMessageW(popup.0, WM_INITDIALOG, None, None) };
    assert!(controller.state.windows.borrow().contains(&popup.0));
    assert!(controller.state.status.get().enabled);
    for hwnd in [primary.0, popup.0] {
        if let Some(value) = read_affinity(hwnd) {
            assert!(value == WDA_EXCLUDEFROMCAPTURE || controller.state.status.get().failed);
        }
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert!(unsafe { IsWindowEnabled(hwnd) }.as_bool());
    }

    controller.request(false);
    for hwnd in [primary.0, popup.0] {
        if let Some(value) = read_affinity(hwnd) {
            assert_eq!(value, WDA_NONE);
        }
        before_show(hwnd);
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert!(unsafe { IsWindowEnabled(hwnd) }.as_bool());
    }
    assert!(!controller.state.status.get().enabled);
    assert_eq!(
        controller.state.status.get().failed,
        !controller.state.windows.borrow().is_empty()
    );
}
