use anyhow::{anyhow, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use tokio::sync::mpsc::{channel, Receiver};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MsgWaitForMultipleObjectsEx, PeekMessageW, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_POSTMESSAGE,
    WM_HOTKEY, WM_QUIT,
};

const HINT_ID: i32 = 1;

/// The worker owns the registration. An event can stop it even if its message queue
/// is saturated or the receiving UI has closed.
pub(super) struct HintHotkey {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl HintHotkey {
    pub(super) fn register() -> Result<(Self, Receiver<()>)> {
        let event = unsafe { CreateEventW(None, true, false, None) }?;
        let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let worker_event = Arc::clone(&stop);
        let (ready, registered) = mpsc::sync_channel(1);
        let (hint, receiver) = channel(1);
        let thread = thread::Builder::new()
            .name("freely-hint-hotkey".into())
            .spawn(move || {
                let mut message = MSG::default();
                // Creating the message queue before registering a thread-wide key keeps
                // the first hotkey press deliverable as soon as registration succeeds.
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, Default::default()) };
                let result = unsafe {
                    RegisterHotKey(
                        None,
                        HINT_ID,
                        MOD_CONTROL | MOD_NOREPEAT,
                        VK_RETURN.0.into(),
                    )
                };
                let installed = result.is_ok();
                if ready.send(result).is_err() || !installed {
                    if installed {
                        let _ = unsafe { UnregisterHotKey(None, HINT_ID) };
                    }
                    return;
                }
                let events = [HANDLE(worker_event.as_raw_handle())];
                'messages: loop {
                    let wake = unsafe {
                        MsgWaitForMultipleObjectsEx(
                            Some(&events),
                            INFINITE,
                            QS_POSTMESSAGE,
                            MWMO_INPUTAVAILABLE,
                        )
                    };
                    if wake.0 != WAIT_OBJECT_0.0 + 1 {
                        break;
                    }
                    // One bounded batch lets the stop event win even under a busy queue.
                    for _ in 0..32 {
                        if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                            break;
                        }
                        if message.message == WM_QUIT {
                            break 'messages;
                        }
                        if message.message == WM_HOTKEY && message.wParam.0 == HINT_ID as usize {
                            let _ = hint.try_send(());
                        }
                    }
                }
                let _ = unsafe { UnregisterHotKey(None, HINT_ID) };
            })?;
        let registration = Self {
            stop,
            thread: Some(thread),
        };
        registered
            .recv()
            .map_err(|_| anyhow!("Windows shortcut registration stopped"))??;
        Ok((registration, receiver))
    }
}

impl Drop for HintHotkey {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(HANDLE(self.stop.as_raw_handle())) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
