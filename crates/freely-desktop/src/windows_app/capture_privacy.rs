//! Capture exclusion is a window policy. It must never call the full-display
//! Hide path, change a screen source, or take ownership of a meeting.
use super::{display_share, SetupWindow};
use gpui::Context;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use tokio::sync::mpsc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, GetWindowDisplayAffinity, IsWindowVisible,
    SetWindowDisplayAffinity, SetWindowsHookExW, UnhookWindowsHookEx, CWPSTRUCT,
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW, GA_ROOT, HC_ACTION, HHOOK, OBJID_WINDOW,
    SWP_SHOWWINDOW, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WDA_NONE, WH_CALLWNDPROC, WINDOWPOS,
    WINDOW_DISPLAY_AFFINITY, WINEVENT_OUTOFCONTEXT, WM_DISPLAYCHANGE, WM_DWMCOMPOSITIONCHANGED,
    WM_INITDIALOG, WM_NCDESTROY, WM_SHOWWINDOW, WM_WINDOWPOSCHANGING,
};

/// `enabled` describes the user's request, never a promise about a recorder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Status {
    pub enabled: bool,
    pub failed: bool,
}

/// One root entity owns the policy across compact/expanded mode, settings
/// and meeting lifetimes. The headless owner passes the request back to a
/// replacement panel when full-display Hide retires the original process.
pub(super) struct Controller {
    state: Rc<State>,
    hooks: Option<Hooks>,
    primary: Option<HWND>,
}

struct State {
    status: Cell<Status>,
    // Include windows hidden since enabling, so turning privacy off restores
    // them too. Retain failures for explicit retry even after disabling.
    windows: RefCell<Vec<HWND>>,
    applying: Cell<Option<HWND>>,
    changed: mpsc::Sender<()>,
}

thread_local! {
    // Both hook callbacks execute on the installing GPUI thread. Keep the
    // entity out of native callbacks, including nested dialog message loops.
    static CURRENT: RefCell<Weak<State>> = const { RefCell::new(Weak::new()) };
}

impl SetupWindow {
    pub(super) fn privacy_status(&self) -> Status {
        self.capture_privacy.state.status.get()
    }

    pub(super) fn toggle_privacy(&mut self, cx: &mut Context<Self>) {
        if !self.display_ui_hidden() {
            let enabled = !self.privacy_status().enabled;
            self.capture_privacy.request(enabled);
            let desktop = self.desktop.as_mut().filter(|_| enabled);
            if let Some(live) = desktop.and_then(|desktop| desktop.meeting.as_mut()) {
                live.view.capture_note_read = false;
            }
            cx.notify();
        }
    }

    pub(super) fn retry_privacy(&mut self, cx: &mut Context<Self>) {
        let status = self.privacy_status();
        if status.failed && !self.display_ui_hidden() {
            self.capture_privacy.request(status.enabled);
            cx.notify();
        }
    }
}

impl Controller {
    pub(super) fn new(cx: &mut Context<SetupWindow>) -> Self {
        let (changed, mut events) = mpsc::channel(1);
        cx.spawn(async move |view, cx| {
            while events.recv().await.is_some() {
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self::with_notifications(changed)
    }

    fn with_notifications(changed: mpsc::Sender<()>) -> Self {
        Self {
            state: Rc::new(State {
                status: Cell::default(),
                windows: RefCell::default(),
                applying: Cell::default(),
                changed,
            }),
            hooks: None,
            primary: None,
        }
    }

    pub(super) fn attach(&mut self, primary: Option<HWND>, enabled: bool) {
        self.primary = primary;
        if enabled {
            self.request(true);
        }
    }

    fn request(&mut self, enabled: bool) {
        let state = &self.state;
        state.status.set(Status {
            enabled,
            failed: false,
        });
        self.hooks = None;
        CURRENT.replace(Weak::new());
        if !enabled {
            state.restore(|hwnd| !owned(hwnd) || set(hwnd, WDA_NONE));
            return;
        }
        let mut windows = state.windows.take();
        CURRENT.replace(Rc::downgrade(state));
        let hooks = Hooks::install();
        if hooks.messages.is_none() || hooks.events.is_invalid() {
            state.warn();
        }
        self.hooks = Some(hooks);
        // A cold replacement must stay invisible until the owner authorizes
        // Show. Setting affinity on a hidden window can make DWM compose it,
        // so wait for before_show on that path.
        if let Some(hwnd) = self.primary.filter(|&hwnd| owned(hwnd)) {
            if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                state.exclude(hwnd);
            }
        } else {
            state.warn();
        }
        match display_share::visible_owned_windows() {
            Ok(visible) => windows.extend(visible),
            Err(_) => state.warn(),
        }
        for hwnd in windows {
            state.exclude(hwnd);
        }
    }
}

fn owned(hwnd: HWND) -> bool {
    display_share::owned_window_thread(hwnd, std::process::id()).is_some()
        && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
}

impl State {
    fn restore(&self, mut reset: impl FnMut(HWND) -> bool) {
        for hwnd in self.windows.take() {
            if !reset(hwnd) {
                self.windows.borrow_mut().push(hwnd);
                self.warn();
            }
        }
    }

    fn warn(&self) {
        let current = self.status.get();
        if !current.failed {
            self.status.set(Status {
                failed: true,
                ..current
            });
            let _ = self.changed.try_send(());
        }
    }

    fn exclude(&self, hwnd: HWND) {
        if !self.status.get().enabled || self.applying.get() == Some(hwnd) || !owned(hwnd) {
            return;
        }
        if !self.windows.borrow().contains(&hwnd) {
            self.windows.borrow_mut().push(hwnd);
        }
        // A dialog may fail early in its construction. Try again on Show
        // without holding any borrows across a reentrant Win32 call.
        let previous = self.applying.replace(Some(hwnd));
        if !exclude_or_blank(|affinity| set(hwnd, affinity)) && owned(hwnd) {
            self.warn();
        }
        self.applying.set(previous);
    }
}

fn read_affinity(hwnd: HWND) -> Option<WINDOW_DISPLAY_AFFINITY> {
    let mut actual = 0;
    unsafe { GetWindowDisplayAffinity(hwnd, &mut actual) }
        .ok()
        .map(|()| WINDOW_DISPLAY_AFFINITY(actual))
}

fn set(hwnd: HWND, affinity: WINDOW_DISPLAY_AFFINITY) -> bool {
    // The setter only accepts our own top-level windows. Read-back can be
    // unavailable on non-layered windows even when the setter succeeded.
    if read_affinity(hwnd) == Some(affinity) {
        return true;
    }
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) }.is_ok()
        && read_affinity(hwnd).is_none_or(|value| value == affinity)
}

fn exclude_or_blank(mut apply: impl FnMut(WINDOW_DISPLAY_AFFINITY) -> bool) -> bool {
    if apply(WDA_EXCLUDEFROMCAPTURE) {
        return true;
    }
    // A blank rectangle can still reveal where a panel is. Report limited
    // protection even if this older fallback succeeds.
    let _ = apply(WDA_MONITOR);
    false
}

/// Explicitly prepare our windows before their first visible frame, even
/// if the OS was unable to install a notification hook.
pub(super) fn before_show(hwnd: HWND) {
    if let Some(state) = CURRENT.with_borrow(Weak::upgrade) {
        state.exclude(hwnd);
    }
}

fn destroyed(hwnd: HWND) {
    if let Some(state) = CURRENT.with_borrow(Weak::upgrade) {
        state.windows.borrow_mut().retain(|&known| known != hwnd);
    }
}

struct Hooks {
    messages: Option<HHOOK>,
    events: HWINEVENTHOOK,
}

impl Hooks {
    fn install() -> Self {
        // Only Freely's UI thread for pre-show notifications (including
        // native popup menus and file dialogs). The async process-scoped
        // listener covers additional threads and unusual show paths.
        unsafe {
            Self {
                messages: SetWindowsHookExW(
                    WH_CALLWNDPROC,
                    Some(on_message),
                    None,
                    GetCurrentThreadId(),
                )
                .ok(),
                events: SetWinEventHook(
                    EVENT_OBJECT_DESTROY,
                    EVENT_OBJECT_SHOW,
                    None,
                    Some(on_window_event),
                    std::process::id(),
                    0,
                    WINEVENT_OUTOFCONTEXT,
                ),
            }
        }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        if let Some(messages) = self.messages {
            let _ = unsafe { UnhookWindowsHookEx(messages) };
        }
        if !self.events.is_invalid() {
            let _ = unsafe { UnhookWinEvent(self.events) };
        }
    }
}

unsafe extern "system" fn on_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // Win32 supplies a CWPSTRUCT for the duration of this hook call.
        let message = unsafe { *(lparam.0 as *const CWPSTRUCT) };
        match message.message {
            WM_NCDESTROY => destroyed(message.hwnd),
            WM_INITDIALOG => before_show(message.hwnd),
            WM_SHOWWINDOW if message.wParam.0 != 0 => before_show(message.hwnd),
            WM_DISPLAYCHANGE | WM_DWMCOMPOSITIONCHANGED
                if unsafe { IsWindowVisible(message.hwnd) }.as_bool() =>
            {
                before_show(message.hwnd);
            }
            WM_WINDOWPOSCHANGING if message.lParam.0 != 0 => {
                // SetWindowPos need not send WM_SHOWWINDOW.
                let flags = unsafe { (*(message.lParam.0 as *const WINDOWPOS)).flags };
                if flags.contains(SWP_SHOWWINDOW) {
                    before_show(message.hwnd);
                }
            }
            _ => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn on_window_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object == OBJID_WINDOW.0 && child == 0 {
        match event {
            EVENT_OBJECT_SHOW => before_show(hwnd),
            EVENT_OBJECT_DESTROY if !owned(hwnd) => destroyed(hwnd),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
