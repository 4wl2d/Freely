//! The owned session has no GPUI window. Subscribe on its own message-only
//! window so hiding the panel cannot disable screen-lock notifications.

use super::EVENTS;
use anyhow::{ensure, Context as _, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::RemoteDesktop::{
    WTSActive, WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
    WTSSessionInfoEx, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION, WTSINFOEXW,
    WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW,
    HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_CLOSE, WM_QUIT,
    WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT,
    WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_SESSION_UNLOCK,
};

// No window message authorizes capture. Check Windows itself both at Start
// and when admitting a Resume, including a queued action from the panel.
pub(super) fn active() -> Result<bool> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0;
    unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
        .context("Could not verify the Windows session.")?;
        if buffer.is_null() {
            return Ok(false);
        }
        let active = bytes as usize >= size_of::<WTSINFOEXW>()
            && active_desktop(&*buffer.0.cast::<WTSINFOEXW>());
        WTSFreeMemory(buffer.0.cast());
        Ok(active)
    }
}

fn active_desktop(info: &WTSINFOEXW) -> bool {
    if info.Level != 1 {
        return false;
    }
    // The Level field identifies the active union arm.
    let status = unsafe { &info.Data.WTSInfoExLevel1 };
    status.SessionState == WTSActive && status.SessionFlags as u32 == WTS_SESSIONSTATE_UNLOCK
}

pub(super) struct Watch {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    pub(super) fn start() -> Result<Self> {
        let stop = unsafe { CreateEventW(None, true, false, None) }?;
        let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(stop.0) });
        let stopping = Arc::clone(&stop);
        let (send, ready) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("freely-session-lock".into())
            .spawn(move || {
                let window = match Notifications::register() {
                    Ok(window) => window,
                    Err(error) => {
                        let _ = send.send(Err(error));
                        return;
                    }
                };
                if send.send(Ok(())).is_ok() && !window.run(&stopping) {
                    // An unexpected message-loop exit must stop capture too.
                    EVENTS.session_changed();
                }
            })?;
        let watch = Self {
            stop,
            thread: Some(thread),
        };
        ready.recv()??;
        Ok(watch)
    }

    pub(super) fn running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(HANDLE(self.stop.as_raw_handle())) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Notifications(HWND);

impl Notifications {
    fn register() -> Result<Self> {
        unsafe {
            let window = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?;
            let installed = SetWindowSubclass(window, Some(on_message), 1, 0).as_bool();
            if !installed {
                let _ = DestroyWindow(window);
            }
            ensure!(installed, "Could not watch Windows session changes.");
            if let Err(error) = WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) {
                let _ = RemoveWindowSubclass(window, Some(on_message), 1);
                let _ = DestroyWindow(window);
                return Err(error).context("Could not register for Windows session changes.");
            }
            Ok(Self(window))
        }
    }

    fn run(&self, stop: &OwnedHandle) -> bool {
        let handles = [HANDLE(stop.as_raw_handle())];
        let mut message = MSG::default();
        unsafe {
            loop {
                let wake = MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if wake.0 != WAIT_OBJECT_0.0 + 1 {
                    return wake == WAIT_OBJECT_0;
                }
                if PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.message == WM_QUIT {
                        return false;
                    }
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.0);
            let _ = RemoveWindowSubclass(self.0, Some(on_message), 1);
            let _ = DestroyWindow(self.0);
        }
    }
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    reason: WPARAM,
    session: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_CLOSE => LRESULT(0), // Only the owner tears down this window.
        WM_WTSSESSION_CHANGE => {
            if matches!(
                reason.0 as u32,
                WTS_SESSION_LOCK
                    | WTS_SESSION_UNLOCK
                    | WTS_SESSION_LOGOFF
                    | WTS_CONSOLE_DISCONNECT
                    | WTS_CONSOLE_CONNECT
                    | WTS_REMOTE_DISCONNECT
                    | WTS_REMOTE_CONNECT
            ) {
                EVENTS.session_changed();
            }
            LRESULT(0)
        }
        _ => DefSubclassProc(window, message, reason, session),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::RemoteDesktop::{
        WTSDisconnected, WTSINFOEX_LEVEL1_W, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNKNOWN,
    };

    #[test]
    fn activation_requires_both_a_connected_session_and_an_unlocked_desktop() {
        let mut info = WTSINFOEXW {
            Level: 1,
            ..Default::default()
        };
        let mut status = WTSINFOEX_LEVEL1_W {
            SessionState: WTSActive,
            ..Default::default()
        };
        for flag in [WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNKNOWN] {
            status.SessionFlags = flag as i32;
            info.Data.WTSInfoExLevel1 = status;
            assert!(!active_desktop(&info));
        }
        status.SessionFlags = WTS_SESSIONSTATE_UNLOCK as i32;
        info.Data.WTSInfoExLevel1 = status;
        assert!(active_desktop(&info));
        status.SessionState = WTSDisconnected;
        info.Data.WTSInfoExLevel1 = status;
        assert!(!active_desktop(&info));
        status.SessionState = WTSActive;
        info.Data.WTSInfoExLevel1 = status;
        info.Level = 0;
        assert!(!active_desktop(&info));
    }
}
