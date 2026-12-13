use super::{close_trace, compact_position, tray::Tray};
use std::cell::{Cell, OnceCell};
use std::fmt;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::rc::Rc;
use std::sync::{mpsc as sync_mpsc, Arc};
use std::thread::{self, JoinHandle};
use tokio::sync::mpsc;
use windows::core::{Error as WinError, BOOL};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThreadId, SetEvent, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, IsWindowEnabled, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, VIRTUAL_KEY, VK_F8, VK_F9,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
    MsgWaitForMultipleObjectsEx, PeekMessageW, SetWindowPos, MSG, MWMO_INPUTAVAILABLE, PM_NOREMOVE,
    PM_REMOVE, QS_POSTMESSAGE, SC_MAXIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SET_WINDOW_POS_FLAGS,
    SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, WINDOWPOS, WM_DISPLAYCHANGE, WM_HOTKEY, WM_NCDESTROY, WM_QUIT, WM_SYSCOMMAND,
    WM_WINDOWPOSCHANGING,
};

#[derive(Debug)]
pub(super) enum DisplayShareError {
    EnumerateWindows(WinError),
    InventoryAllocation,
    HideWindow(WinError),
    FlushCompositor(WinError),
    WindowsStillVisible {
        count: usize,
    },
    ForeignOrInvalidWindow,
    WrongWindowThread,
    InstallRevealGuard,
    CreateRecoveryEvent(WinError),
    SpawnRecoveryWorker(io::Error),
    RegisterRecoveryHotkey {
        action: RecoveryAction,
        error: WinError,
    },
    RecoveryWorkerStopped,
}

impl fmt::Display for DisplayShareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnumerateWindows(error) => {
                write!(f, "Cannot enumerate desktop windows ({error})")
            }
            Self::InventoryAllocation => {
                f.write_str("Cannot allocate the desktop window inventory")
            }
            Self::HideWindow(error) => write!(f, "Cannot hide a Freely window ({error})"),
            Self::FlushCompositor(error) => {
                write!(f, "Cannot flush the Windows compositor ({error})")
            }
            Self::WindowsStillVisible { count } => {
                write!(f, "{count} Freely windows remain visible")
            }
            Self::ForeignOrInvalidWindow => {
                f.write_str("The window is unavailable or belongs to another process")
            }
            Self::WrongWindowThread => {
                f.write_str("Install the reveal guard on the window's owner thread")
            }
            Self::InstallRevealGuard => f.write_str("Cannot install the Windows reveal guard"),
            Self::CreateRecoveryEvent(error) => {
                write!(f, "Cannot create the shortcut stop event ({error})")
            }
            Self::SpawnRecoveryWorker(error) => write!(
                f,
                "Cannot start the display-share shortcut worker ({error})"
            ),
            Self::RegisterRecoveryHotkey { action, error } => {
                write!(f, "Cannot register the {action:?} shortcut ({error})")
            }
            Self::RecoveryWorkerStopped => {
                f.write_str("The display-share shortcut worker stopped during registration")
            }
        }
    }
}

impl std::error::Error for DisplayShareError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EnumerateWindows(error)
            | Self::HideWindow(error)
            | Self::FlushCompositor(error)
            | Self::CreateRecoveryEvent(error)
            | Self::RegisterRecoveryHotkey { error, .. } => Some(error),
            Self::SpawnRecoveryWorker(error) => Some(error),
            _ => None,
        }
    }
}

fn owned_window_thread(hwnd: HWND, own_pid: u32) -> Option<u32> {
    let mut pid = 0;
    // Win32 writes the owner PID to this valid stack location.
    let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (thread_id != 0 && pid == own_pid).then_some(thread_id)
}

fn visible_owned_windows() -> Result<Vec<HWND>, DisplayShareError> {
    struct Inventory {
        pid: u32,
        windows: Vec<HWND>,
        allocation_failed: bool,
    }

    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        // EnumWindows calls this synchronously with the unique inventory pointer.
        let inventory = unsafe { &mut *(data.0 as *mut Inventory) };
        if owned_window_thread(hwnd, inventory.pid).is_some()
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            if inventory.windows.try_reserve(1).is_err() {
                inventory.allocation_failed = true;
                return BOOL(0);
            }
            inventory.windows.push(hwnd);
        }
        BOOL(1)
    }

    let mut inventory = Inventory {
        pid: std::process::id(),
        windows: Vec::new(),
        allocation_failed: false,
    };
    let result = unsafe {
        EnumWindows(
            Some(collect),
            LPARAM(&mut inventory as *mut Inventory as isize),
        )
    };
    if inventory.allocation_failed {
        return Err(DisplayShareError::InventoryAllocation);
    }
    result.map_err(DisplayShareError::EnumerateWindows)?;
    Ok(inventory.windows)
}

/// A fresh count of visible top-level windows owned by this process on its desktop.
pub(super) fn visible_owned_window_count() -> Result<usize, DisplayShareError> {
    visible_owned_windows().map(|windows| windows.len())
}

/// Hide every visible top-level window belonging to this process. Call outside
/// a GPUI App borrow because a native window operation can deliver messages.
pub(super) fn hide_owned_windows() -> Result<(), DisplayShareError> {
    let own_pid = std::process::id();
    let own_thread = unsafe { GetCurrentThreadId() };
    let mut first_failure = None;
    for hwnd in visible_owned_windows()? {
        // A window may have been closed while we hid another. Revalidate ownership.
        let Some(thread) = owned_window_thread(hwnd, own_pid) else {
            continue;
        };
        let mut flags = SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        if thread != own_thread {
            flags |= SWP_ASYNCWINDOWPOS;
        }
        let hidden = unsafe { SetWindowPos(hwnd, None, 0, 0, 0, 0, flags) };
        if let Err(error) = hidden {
            if owned_window_thread(hwnd, own_pid).is_none() {
                continue;
            }
            first_failure.get_or_insert(DisplayShareError::HideWindow(error));
        }
    }
    first_failure.map_or(Ok(()), Err)
}

/// Flush local compositor work and verify zero visible owned windows. Native
/// capture shutdown and any tray registration are separate readiness checks.
pub(super) fn verify_hidden() -> Result<(), DisplayShareError> {
    unsafe { DwmFlush() }.map_err(DisplayShareError::FlushCompositor)?;
    let count = visible_owned_window_count()?;
    if count != 0 {
        return Err(DisplayShareError::WindowsStillVisible { count });
    }
    Ok(())
}

struct RevealState {
    blocked: Cell<bool>,
    position_locked: Cell<bool>,
    installed: Cell<bool>,
    position_events: Option<compact_position::NativeEvents>,
    tray: OnceCell<Rc<Tray>>,
}

/// A guard installed and retained on the native window's owner thread. Blocks
/// ordinary shell restore and window-position reveal while the app is hidden.
pub(super) struct RevealGuard {
    hwnd: HWND,
    state: Rc<RevealState>,
    detach_on_drop: bool,
}

impl RevealGuard {
    pub(super) fn attach(
        hwnd: HWND,
        blocked: bool,
        position_events: Option<mpsc::Sender<compact_position::Event>>,
    ) -> Result<Self, DisplayShareError> {
        let thread = owned_window_thread(hwnd, std::process::id())
            .ok_or(DisplayShareError::ForeignOrInvalidWindow)?;
        if thread != unsafe { GetCurrentThreadId() } {
            return Err(DisplayShareError::WrongWindowThread);
        }

        let state = Rc::new(RevealState {
            blocked: Cell::new(blocked),
            position_locked: Cell::new(false),
            installed: Cell::new(true),
            position_events: position_events.map(compact_position::NativeEvents::new),
            tray: OnceCell::new(),
        });
        // The subclass retains an independent reference until it is detached
        // or receives WM_NCDESTROY. A unique ID avoids replacing another guard.
        let native_ref = Rc::into_raw(state.clone());
        let id = native_ref as usize;
        let installed = unsafe { SetWindowSubclass(hwnd, Some(guard_reveal), id, id) }.as_bool();
        if !installed || !state.installed.get() {
            if state.installed.replace(false) {
                unsafe { drop(Rc::from_raw(native_ref)) };
            }
            return Err(DisplayShareError::InstallRevealGuard);
        }
        Ok(Self {
            hwnd,
            state,
            detach_on_drop: true,
        })
    }

    pub(super) fn set_position_locked(&self, locked: bool) {
        self.state.position_locked.set(locked);
        if locked {
            if let Some(events) = &self.state.position_events {
                events.cancel_drag();
            }
        }
    }

    pub(super) fn set_blocked(&self, blocked: bool) {
        self.state.blocked.set(blocked);
        if blocked {
            if let Some(events) = &self.state.position_events {
                events.cancel_drag();
            }
            if let Some(tray) = self.state.tray.get() {
                tray.block();
            }
        }
    }

    pub(super) fn attach_tray(&self) -> Option<mpsc::Receiver<super::tray::Event>> {
        let (tray, events) = Tray::attach(self.hwnd);
        self.state.tray.set(tray).ok()?;
        Some(events)
    }

    pub(super) fn tray(&self) -> Option<Rc<Tray>> {
        self.state.tray.get().cloned()
    }

    pub(super) fn is_installed(&self) -> bool {
        self.state.installed.get()
    }

    /// A retired window may await destruction on the GPUI foreground queue.
    /// Leave its native subclass blocked until it receives WM_NCDESTROY.
    pub(super) fn retire(mut self) {
        self.set_blocked(true);
        self.detach_on_drop = false;
    }
}

impl Drop for RevealGuard {
    fn drop(&mut self) {
        if !self.detach_on_drop || !self.state.installed.get() {
            return;
        }
        if self.state.tray.get().is_some() {
            // Explorer still identifies this icon by its old HWND until shell
            // cleanup. Keep the native reference through WM_NCDESTROY.
            self.set_blocked(true);
            return;
        }
        let native_ref = Rc::as_ptr(&self.state);
        // On failed removal the live callback stays blocked until WM_NCDESTROY.
        self.state.blocked.set(true);
        close_trace::mark("reveal-guard-removing");
        let removed =
            unsafe { RemoveWindowSubclass(self.hwnd, Some(guard_reveal), native_ref as usize) }
                .as_bool();
        close_trace::mark(if removed {
            "reveal-guard-removed"
        } else {
            "reveal-guard-removal-failed"
        });
        if removed && self.state.installed.replace(false) {
            unsafe { drop(Rc::from_raw(native_ref)) };
        }
    }
}

fn hidden_window_position(flags: SET_WINDOW_POS_FLAGS) -> SET_WINDOW_POS_FLAGS {
    (flags & !SWP_SHOWWINDOW) | SWP_NOACTIVATE
}

fn forward_passive_display_change(
    hwnd: HWND,
    state: &RevealState,
    forward: impl FnOnce() -> LRESULT,
) -> LRESULT {
    let current_window = || {
        state.installed.get()
            && owned_window_thread(hwnd, std::process::id())
                == Some(unsafe { GetCurrentThreadId() })
    };
    if !current_window() {
        return LRESULT(0);
    }

    // GPUI restores the window synchronously before updating its monitor.
    // A disabled HWND cannot activate, but still receives position and DPI messages.
    let restore_enabled =
        unsafe { IsWindowEnabled(hwnd).as_bool() && !EnableWindow(hwnd, false).as_bool() };
    // EnableWindow dispatches messages on this thread. Recheck the guard before
    // forwarding, and leave windows disabled if they entered the call that way.
    let result = if current_window() && !state.blocked.get() {
        if unsafe { IsWindowEnabled(hwnd) }.as_bool() {
            tracing::warn!("Could not suppress activation during Windows display recovery");
            LRESULT(0)
        } else {
            forward()
        }
    } else {
        LRESULT(0)
    };
    if restore_enabled && current_window() {
        let _ = unsafe { EnableWindow(hwnd, true) };
    }
    result
}

// Only block interactive geometry commands. Programmatic layout and monitor
// recovery still need to resize the compact panel and keep it on-screen.
fn changes_position(message: u32, wparam: WPARAM) -> bool {
    message == WM_SYSCOMMAND
        && matches!((wparam.0 & 0xfff0) as u32, SC_MOVE | SC_SIZE | SC_MAXIMIZE)
}

unsafe extern "system" fn guard_reveal(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    close_trace::subclass("reveal", message, "entered");
    let native_ref = data as *const RevealState;
    // Refdata owns a reference on this thread. Forwarding can reentrantly
    // destroy the HWND or drop the guard, so retain an independent call reference.
    let state = unsafe {
        Rc::increment_strong_count(native_ref);
        Rc::from_raw(native_ref)
    };
    if message == WM_NCDESTROY && state.installed.replace(false) {
        let retained = unsafe { Rc::from_raw(native_ref) };
        if let Some(tray) = state.tray.get() {
            tray.destroy();
        }
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(guard_reveal), id) };
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        drop(retained);
        close_trace::subclass("reveal", message, "returned");
        return result;
    }
    if state
        .tray
        .get()
        .is_some_and(|tray| tray.on_message(message, wparam, lparam))
    {
        return LRESULT(0);
    }
    if state.position_locked.get() && changes_position(message, wparam) {
        return LRESULT(0);
    }
    if state.blocked.get() {
        // GPUI's Windows monitor-disconnect handler can call ShowWindow directly.
        if message == WM_DISPLAYCHANGE {
            return LRESULT(0);
        }
        if message == WM_SYSCOMMAND
            && matches!((wparam.0 & 0xfff0) as u32, SC_RESTORE | SC_MAXIMIZE)
        {
            return LRESULT(0);
        }
        if message == WM_WINDOWPOSCHANGING && lparam.0 != 0 {
            // Win32 passes a mutable WINDOWPOS for the lifetime of this message.
            let position = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            position.flags = hidden_window_position(position.flags);
        }
    }
    let forward = || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    let result = if message == WM_DISPLAYCHANGE
        && state.position_events.is_some()
        && unsafe { IsWindowVisible(hwnd) }.as_bool()
        && unsafe { GetForegroundWindow() } != hwnd
    {
        forward_passive_display_change(hwnd, &state, forward)
    } else {
        forward()
    };
    if state.installed.get() && !state.blocked.get() {
        if let Some(events) = &state.position_events {
            events.on_message(hwnd, message);
        }
    }
    close_trace::subclass("reveal", message, "returned");
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoveryAction {
    Unlock,
    Show,
}

impl RecoveryAction {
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
pub(super) struct RecoveryHotkeys {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl RecoveryHotkeys {
    pub(super) fn register() -> Result<(Self, mpsc::Receiver<RecoveryAction>), DisplayShareError> {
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

    pub(super) fn is_active(&self) -> bool {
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
    fn position_lock_allows_monitor_recovery_and_minimized_window_restore() {
        let command = |value: u32| changes_position(WM_SYSCOMMAND, WPARAM(value as usize));
        assert!(command(SC_MOVE | 2));
        assert!(command(SC_SIZE | 7));
        assert!(command(SC_MAXIMIZE));
        assert!(!command(SC_RESTORE));
        assert!(!changes_position(
            WM_DISPLAYCHANGE,
            WPARAM(SC_MOVE as usize)
        ));
        assert!(!changes_position(WM_WINDOWPOSCHANGING, WPARAM(0)));
    }

    #[test]
    fn reveal_guard_preserves_hide_and_disallows_activation() {
        let initial = SWP_HIDEWINDOW | SWP_SHOWWINDOW | SWP_NOSIZE;
        let hidden = hidden_window_position(initial);
        assert_eq!(hidden, SWP_HIDEWINDOW | SWP_NOSIZE | SWP_NOACTIVATE);
    }

    #[test]
    fn passive_display_change_preserves_the_exact_windows_enabled_state() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
        };

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let guard = RevealGuard::attach(hwnd, false, None).unwrap();
        assert!(unsafe { IsWindowEnabled(hwnd) }.as_bool());
        let forward = || {
            assert!(!unsafe { IsWindowEnabled(hwnd) }.as_bool());
            LRESULT(17)
        };
        assert_eq!(
            forward_passive_display_change(hwnd, &guard.state, forward).0,
            17
        );
        assert!(unsafe { IsWindowEnabled(hwnd) }.as_bool());

        let _ = unsafe { EnableWindow(hwnd, false) };
        assert_eq!(
            forward_passive_display_change(hwnd, &guard.state, forward).0,
            17
        );
        assert!(!unsafe { IsWindowEnabled(hwnd) }.as_bool());

        let _ = unsafe { EnableWindow(hwnd, true) };
        forward_passive_display_change(hwnd, &guard.state, || {
            unsafe { DestroyWindow(hwnd) }.unwrap();
            LRESULT(0)
        });
        assert!(!guard.is_installed());
    }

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
