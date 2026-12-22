//! Recovery shortcuts belong to the resident host so they stay available
//! after the hidden GPUI panel retires. Registration and unregistration
//! must run on the same Windows message thread.

use super::DisplayShareError;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{mpsc as sync_mpsc, Arc};
use std::thread::{self, JoinHandle};
use tokio::sync::mpsc;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VIRTUAL_KEY,
    VK_F8, VK_F9,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MsgWaitForMultipleObjectsEx, PeekMessageW, MSG, MWMO_INPUTAVAILABLE, PM_NOREMOVE, PM_REMOVE,
    QS_POSTMESSAGE, WM_HOTKEY, WM_QUIT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::windows_app) enum RecoveryAction {
    Unlock,
    Show,
}

impl RecoveryAction {
    /// The keys as people read them. `register` below asks Windows for the
    /// same ones.
    pub(in crate::windows_app) fn keys(self) -> &'static str {
        match self {
            Self::Unlock => "Ctrl+Alt+Shift+F8",
            Self::Show => "Ctrl+Alt+Shift+F9",
        }
    }

    fn id(self) -> i32 {
        match self {
            Self::Unlock => 1,
            Self::Show => 2,
        }
    }

    fn from_id(id: usize) -> Option<Self> {
        [Self::Unlock, Self::Show]
            .into_iter()
            .find(|action| action.id() as usize == id)
    }
}

struct RegisteredHotkey(RecoveryAction);

impl RegisteredHotkey {
    fn register(action: RecoveryAction, key: VIRTUAL_KEY) -> Result<Self, DisplayShareError> {
        let modifiers = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        unsafe { RegisterHotKey(None, action.id(), modifiers, u32::from(key.0)) }
            .map_err(|error| DisplayShareError::RegisterRecoveryHotkey { action, error })?;
        Ok(Self(action))
    }

    fn register_pair() -> Result<[Self; 2], DisplayShareError> {
        Ok([
            Self::register(RecoveryAction::Unlock, VK_F8)?,
            Self::register(RecoveryAction::Show, VK_F9)?,
        ])
    }
}

impl Drop for RegisteredHotkey {
    fn drop(&mut self) {
        let _ = unsafe { UnregisterHotKey(None, self.0.id()) };
    }
}

/// Thread-wide shortcuts work without a visible or active HWND. Ctrl+Alt+Shift+F8
/// reports Unlock and F9 reports Show. The caller owns display-share transitions.
pub(in crate::windows_app) struct RecoveryHotkeys {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl RecoveryHotkeys {
    pub(in crate::windows_app) fn register(
    ) -> Result<(Self, mpsc::Receiver<RecoveryAction>), DisplayShareError> {
        let event = unsafe { CreateEventW(None, true, false, None) }
            .map_err(DisplayShareError::CreateRecoveryEvent)?;
        let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let worker_stop = Arc::clone(&stop);
        let (ready, registered) = sync_mpsc::sync_channel(1);
        let (actions, receiver) = mpsc::channel(8);
        let thread = thread::Builder::new()
            .name("freely-display-recovery".into())
            .spawn(move || recovery_worker(&worker_stop, ready, actions))
            .map_err(DisplayShareError::SpawnRecoveryWorker)?;
        let owner = Self {
            stop,
            thread: Some(thread),
        };
        registered
            .recv()
            .map_err(|_| DisplayShareError::RecoveryWorkerStopped)??;
        Ok((owner, receiver))
    }

    pub(in crate::windows_app) fn is_active(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for RecoveryHotkeys {
    fn drop(&mut self) {
        if unsafe { SetEvent(HANDLE(self.stop.as_raw_handle())) }.is_ok() {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

fn recovery_worker(
    stop: &OwnedHandle,
    ready: sync_mpsc::SyncSender<Result<(), DisplayShareError>>,
    actions: mpsc::Sender<RecoveryAction>,
) {
    let mut message = MSG::default();
    // Create the thread queue before registration so the first press is deliverable.
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
    let _hotkeys = match RegisteredHotkey::register_pair() {
        Ok(hotkeys) => hotkeys,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }

    let events = [HANDLE(stop.as_raw_handle())];
    loop {
        let wake = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&events),
                INFINITE,
                QS_POSTMESSAGE,
                MWMO_INPUTAVAILABLE,
            )
        };
        if wake.0 != WAIT_OBJECT_0.0 + 1 {
            return;
        }
        // Keep each batch bounded so the stop event wins under a busy queue.
        for _ in 0..32 {
            if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                break;
            }
            if message.message == WM_QUIT {
                return;
            }
            if message.message == WM_HOTKEY {
                if let Some(action) = RecoveryAction::from_id(message.wParam.0) {
                    if matches!(
                        actions.try_send(action),
                        Err(mpsc::error::TrySendError::Closed(_))
                    ) {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_shortcuts_deliver_distinct_explicit_actions() {
        assert_eq!(
            RecoveryAction::from_id(RecoveryAction::Unlock.id() as usize),
            Some(RecoveryAction::Unlock)
        );
        assert_eq!(
            RecoveryAction::from_id(RecoveryAction::Show.id() as usize),
            Some(RecoveryAction::Show)
        );
        assert_ne!(RecoveryAction::Unlock.id(), RecoveryAction::Show.id());
        assert_eq!(RecoveryAction::from_id(0), None);
    }
}
