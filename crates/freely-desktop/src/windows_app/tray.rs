use super::{capture_privacy::Status, settings_window::Section, SetupWindow, UpdateCheck};
use freely_storage::{DesktopSettingsStore, InterfaceLanguage};
use gpui::{AnyWindowHandle, Context};
use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::rc::Rc;
use tokio::sync::mpsc;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP,
    NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NINF_KEY, NIN_SELECT, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, EndMenu, GetCursorPos,
    GetSystemMetrics, GetWindowLongPtrW, IsWindowVisible, LoadIconW, LoadImageW, PostMessageW,
    RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenuEx, GWLP_HINSTANCE, HICON, HMENU,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MF_GRAYED, MF_STRING, SM_CXSMICON, SM_CYSMICON,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WM_SHOWWINDOW,
};

const CALLBACK: u32 = WM_APP + 0x4f2;
// The Shell identity is shared by replacement panels for this installation.
const ICON_GUID: GUID = GUID::from_u128(0x5ffa7450_d5bb_44d4_99c5_ba3a163a6940);
const MARKER_FILE: &str = "tray-icon-presence";
const SHOW: usize = 1;
const HIDE: usize = 2;
const UPDATES: usize = 3;
const ENABLE_PRIVACY: usize = 4;
const DISABLE_PRIVACY: usize = 5;
const RETRY_PRIVACY: usize = 6;
// GPUI loads the same executable icon resource for its windows.
const APPLICATION_ICON_RESOURCE: usize = 1;

pub(super) enum Event {
    Add(u64),
    Menu(u64),
    Show(u64),
}

#[derive(Default)]
struct Admission {
    enabled: Cell<bool>,
    generation: Cell<u64>,
}

impl Admission {
    fn set_enabled(&self, enabled: bool) -> bool {
        if self.enabled.replace(enabled) == enabled {
            return false;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        true
    }

    fn accepts(&self, generation: u64) -> bool {
        self.enabled.get() && self.generation.get() == generation
    }
}

pub(super) struct Tray {
    hwnd: HWND,
    icon: HICON,
    /// A branded icon loaded at the notification area size is ours to free.
    owns_icon: bool,
    taskbar_created: u32,
    events: mpsc::Sender<Event>,
    admission: Admission,
    marker: Option<PathBuf>,
    marker_present: Cell<bool>,
    needs_delete: Cell<bool>,
    registered: Cell<bool>,
    version_four: Cell<bool>,
    shell_busy: Cell<bool>,
    menu_open: Cell<bool>,
}

impl Tray {
    pub(super) fn attach(hwnd: HWND) -> (Rc<Self>, mpsc::Receiver<Event>) {
        let (events, receiver) = mpsc::channel(8);
        let marker = DesktopSettingsStore::default_directory()
            .ok()
            .map(|directory| directory.join(MARKER_FILE));
        let branded = application_icon(hwnd);
        let marker_present = marker.as_ref().is_some_and(|path| {
            !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
        });
        (
            Rc::new(Self {
                hwnd,
                icon: branded
                    .or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION) }.ok())
                    .unwrap_or_default(),
                owns_icon: branded.is_some(),
                taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
                events,
                admission: Admission::default(),
                marker,
                marker_present: Cell::new(marker_present),
                needs_delete: Cell::new(marker_present),
                registered: Cell::new(false),
                version_four: Cell::new(false),
                shell_busy: Cell::new(false),
                menu_open: Cell::new(false),
            }),
            receiver,
        )
    }

    pub(super) fn enable(&self) {
        if self.admission.set_enabled(true) {
            self.queue_add();
        }
    }

    fn queue_add(&self) {
        let _ = self
            .events
            .try_send(Event::Add(self.admission.generation.get()));
    }

    pub(super) fn block(&self) {
        self.admission.set_enabled(false);
    }

    pub(super) fn menu_open(&self) -> bool {
        self.menu_open.get()
    }

    pub(super) fn dismiss_menu(&self) {
        if self.menu_open.get() {
            let _ = unsafe { EndMenu() };
        }
    }

    pub(super) fn withdrawn(&self) -> bool {
        !self.admission.enabled.get()
            && !self.menu_open.get()
            && !self.shell_busy.get()
            && !self.needs_delete.get()
            && !self.marker_present.get()
    }

    // Called on the HWND thread without a GPUI App borrow. Only a successful
    // NIM_DELETE can clear the obligation carried by a previously armed tray.
    pub(super) fn withdraw(&self) -> bool {
        if self.admission.enabled.get() || self.shell_busy.get() {
            return false;
        }
        if self.menu_open.get() {
            self.dismiss_menu();
            return false;
        }
        self.delete_icon();
        self.withdrawn()
    }

    pub(super) fn destroy(&self) {
        self.block();
        self.dismiss_menu();
        self.delete_icon();
    }

    fn delete_icon(&self) {
        if self.shell_busy.replace(true) {
            return;
        }
        let generation = self.admission.generation.get();
        if !self.needs_delete.get()
            || unsafe { Shell_NotifyIconW(NIM_DELETE, &self.notification()) }.as_bool()
        {
            self.note_icon_removed();
        }
        self.shell_busy.set(false);
        if self.admission.enabled.get() && generation != self.admission.generation.get() {
            self.queue_add();
        }
    }

    fn note_icon_removed(&self) {
        self.needs_delete.set(false);
        self.registered.set(false);
        if !self.marker_present.get() {
            return;
        }
        if let Some(path) = &self.marker {
            let result = match fs::symlink_metadata(path) {
                Ok(metadata) if marker_is_owned(&metadata) => fs::remove_file(path),
                Ok(_) => return,
                Err(error) => Err(error),
            };
            if result.is_ok()
                || matches!(result, Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                self.marker_present.set(false);
            }
        }
    }

    /// Returns whether this attempt created a marker for a previously
    /// unregistered identity. An inherited marker must be confirmed removed.
    fn record_possible_icon(&self) -> Option<bool> {
        let path = self.marker.as_ref()?;
        let file = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return if fs::symlink_metadata(path)
                    .is_ok_and(|metadata| marker_is_owned(&metadata))
                {
                    Some(false)
                } else {
                    self.marker_present.set(true);
                    self.needs_delete.set(true);
                    None
                };
            }
            Err(_) => return None,
        };
        self.marker_present.set(true);
        file.sync_all().is_ok().then_some(true)
    }

    fn notification(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uFlags: NIF_GUID,
            guidItem: ICON_GUID,
            ..NOTIFYICONDATAW::default()
        }
    }

    fn add(&self, generation: u64) {
        if !self.admission.accepts(generation)
            || !unsafe { IsWindowVisible(self.hwnd) }.as_bool()
            || self.shell_busy.replace(true)
        {
            return;
        }
        let mut icon = self.notification();
        icon.uFlags |= NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        icon.uCallbackMessage = CALLBACK;
        icon.hIcon = self.icon;
        for (slot, unit) in icon.szTip.iter_mut().zip("Freely".encode_utf16()) {
            *slot = unit;
        }
        let known_marker = self.marker_present.get();
        let Some(created) = self.record_possible_icon() else {
            self.shell_busy.set(false);
            return;
        };
        let mut previously_clear = !self.needs_delete.get() && (created || known_marker);
        self.marker_present.set(true);
        self.needs_delete.set(true);
        let mut added = unsafe { Shell_NotifyIconW(NIM_ADD, &icon) }.as_bool();
        if !added
            && !self.registered.get()
            && !previously_clear
            && self.admission.accepts(generation)
            && unsafe { Shell_NotifyIconW(NIM_DELETE, &self.notification()) }.as_bool()
        {
            // The GUID may still refer to the preceding panel's HWND.
            previously_clear = true;
            if self.admission.accepts(generation) {
                added = unsafe { Shell_NotifyIconW(NIM_ADD, &icon) }.as_bool();
            }
        }
        if added {
            self.registered.set(true);
            self.needs_delete.set(true);
            let mut version = self.notification();
            version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            self.version_four
                .set(unsafe { Shell_NotifyIconW(NIM_SETVERSION, &version) }.as_bool());
        } else if previously_clear {
            // A rejection on this fresh shell transaction did not register an icon.
            self.note_icon_removed();
        }
        self.shell_busy.set(false);
        if !self.admission.enabled.get() {
            self.delete_icon();
        } else if !self.admission.accepts(generation) {
            self.queue_add();
        }
    }

    /// Returns true for the private Shell callback message.
    pub(super) fn on_message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        let generation = self.admission.generation.get();
        if !self.admission.accepts(generation) {
            return message == CALLBACK;
        }
        if (self.taskbar_created != 0 && message == self.taskbar_created)
            || (message == WM_SHOWWINDOW && wparam.0 != 0)
        {
            let _ = self.events.try_send(Event::Add(generation));
        }
        if message != CALLBACK {
            return false;
        }
        if !self.registered.get() {
            return true;
        }
        let notification = if self.version_four.get() {
            lparam.0 as u32 & 0xffff
        } else {
            lparam.0 as u32
        };
        match notification {
            _ if self.version_four.get() && notification == WM_CONTEXTMENU
                || !self.version_four.get() && notification == WM_RBUTTONUP =>
            {
                let _ = self.events.try_send(Event::Menu(generation));
            }
            _ if notification == NIN_SELECT
                || notification == (NIN_SELECT | NINF_KEY)
                || (!self.version_four.get() && notification == WM_LBUTTONUP) =>
            {
                let _ = self.events.try_send(Event::Show(generation));
            }
            _ => {}
        }
        true
    }

    fn open_menu(&self, generation: u64, options: MenuOptions) -> Option<usize> {
        if !self.admission.accepts(generation) || !self.registered.get() || self.menu_open.get() {
            return None;
        }
        let menu = Menu(unsafe { CreatePopupMenu() }.ok()?);
        let (show, hide, updates) = match options.language {
            InterfaceLanguage::English => (
                w!("Show Freely"),
                w!("Hide Freely for full-display sharing"),
                w!("Check for updates"),
            ),
            InterfaceLanguage::Russian => (
                w!("Показать Freely"),
                w!("Скрыть Freely для показа всего экрана"),
                w!("Проверить обновления"),
            ),
        };
        menu.append(SHOW, show, true)?;
        let privacy = match (options.language, options.privacy.enabled) {
            (InterfaceLanguage::English, false) => w!("Privacy off · Turn on"),
            (InterfaceLanguage::English, true) => w!("Privacy on · Turn off"),
            (InterfaceLanguage::Russian, false) => w!("Защита выкл. · Включить"),
            (InterfaceLanguage::Russian, true) => w!("Защита вкл. · Выключить"),
        };
        let action = if options.privacy.enabled {
            DISABLE_PRIVACY
        } else {
            ENABLE_PRIVACY
        };
        menu.append(action, privacy, true)?;
        if options.privacy.failed {
            let retry = match options.language {
                InterfaceLanguage::English => w!("Privacy needs attention · Retry"),
                InterfaceLanguage::Russian => w!("Защита сработала не везде · Повторить"),
            };
            menu.append(RETRY_PRIVACY, retry, true)?;
        }
        menu.append(HIDE, hide, options.can_hide)?;
        menu.append(UPDATES, updates, options.can_check_updates)?;

        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            guidItem: ICON_GUID,
            ..NOTIFYICONIDENTIFIER::default()
        };
        let point = if let Ok(bounds) = unsafe { Shell_NotifyIconGetRect(&id) } {
            POINT {
                x: bounds.left,
                y: bounds.top,
            }
        } else {
            let mut cursor = POINT::default();
            unsafe { GetCursorPos(&mut cursor) }.ok()?;
            cursor
        };
        if !self.admission.accepts(generation) {
            return None;
        }
        self.menu_open.set(true);
        let selection = unsafe {
            if SetForegroundWindow(self.hwnd).as_bool() && self.admission.accepts(generation) {
                TrackPopupMenuEx(
                    menu.0,
                    (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0,
                    point.x,
                    point.y,
                    self.hwnd,
                    None,
                )
                .0 as usize
            } else {
                0
            }
        };
        drop(menu);
        self.menu_open.set(false);
        if !self.admission.accepts(generation) {
            return None;
        }
        let _ = unsafe { PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
        (selection != 0).then_some(selection)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // The shell keeps its own copy of a registered notification icon.
        if self.owns_icon {
            let _ = unsafe { DestroyIcon(self.icon) };
        }
    }
}

/// The executable's own icon at the notification area size. GPUI registers
/// its windows with the executable module, so the panel window leads to it
/// without another module lookup. Builds without an icon resource fall back to
/// the generic application icon.
fn application_icon(hwnd: HWND) -> Option<HICON> {
    let module = unsafe { GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) };
    if module == 0 {
        return None;
    }
    let handle = unsafe {
        LoadImageW(
            Some(HINSTANCE(module as *mut core::ffi::c_void)),
            PCWSTR(APPLICATION_ICON_RESOURCE as *const u16),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    (!handle.is_invalid()).then_some(HICON(handle.0))
}

fn marker_is_owned(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && metadata.len() == 0 && metadata.file_attributes() & 0x400 == 0
}

struct Menu(HMENU);

impl Menu {
    fn append(&self, id: usize, label: PCWSTR, enabled: bool) -> Option<()> {
        let flags = if enabled {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        unsafe { AppendMenuW(self.0, flags, id, label) }.ok()
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

struct MenuOptions {
    language: InterfaceLanguage,
    privacy: Status,
    can_hide: bool,
    can_check_updates: bool,
}

impl SetupWindow {
    fn tray_options(&self) -> Option<MenuOptions> {
        let desktop = self.desktop.as_ref()?;
        Some(MenuOptions {
            language: desktop.settings.interface_language,
            privacy: self.privacy_status(),
            can_hide: self.primary_privacy_control_visible() && !self.native_dialog_open(),
            can_check_updates: self.can_open_settings()
                && !matches!(desktop.update_check, UpdateCheck::Checking),
        })
    }

    fn tray_action(&mut self, selection: usize, cx: &mut Context<Self>) -> Option<AnyWindowHandle> {
        if self.display_ui_hidden() {
            return None;
        }
        match selection {
            SHOW => Some(
                self.settings_window
                    .as_ref()
                    .map_or(self.window, |settings| settings.handle),
            ),
            ENABLE_PRIVACY | DISABLE_PRIVACY => {
                // The modal menu can dispatch other events before it returns.
                if self.privacy_status().enabled != (selection == ENABLE_PRIVACY) {
                    self.toggle_privacy(cx);
                }
                None
            }
            RETRY_PRIVACY => {
                self.retry_privacy(cx);
                None
            }
            HIDE if self.primary_privacy_control_visible() && !self.native_dialog_open() => {
                self.confirm_display_privacy(cx);
                Some(self.window)
            }
            UPDATES if self.can_open_settings() => {
                let settings = self
                    .settings_window
                    .as_ref()
                    .map(|settings| settings.handle);
                if settings.is_some() {
                    self.choose_settings_section(Section::About, cx);
                } else {
                    self.open_settings_at(Section::About, cx);
                }
                self.check_updates(cx);
                settings
            }
            _ => None,
        }
    }
}

pub(super) fn listen(mut events: mpsc::Receiver<Event>, cx: &Context<SetupWindow>) {
    cx.spawn(async move |view, cx| {
        while let Some(event) = events.recv().await {
            let Ok(Some(tray)) = view.update(cx, |view, _| view.tray()) else {
                return;
            };
            let (generation, selection) = match event {
                Event::Add(generation) => {
                    tray.add(generation);
                    continue;
                }
                Event::Show(generation) => (generation, Some(SHOW)),
                Event::Menu(generation) => (
                    generation,
                    view.update(cx, |view, _| view.tray_options())
                        .ok()
                        .flatten()
                        .and_then(|options| tray.open_menu(generation, options)),
                ),
            };
            if !tray.admission.accepts(generation) {
                continue;
            }
            let Some(selection) = selection else {
                continue;
            };
            if let Ok(Some(target)) = view.update(cx, |view, cx| view.tray_action(selection, cx)) {
                let _ = target.update(cx, |_, window, _| window.activate_window());
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{Admission, Tray};
    use std::cell::Cell;
    use tokio::sync::mpsc;

    #[test]
    fn tray_events_do_not_survive_hide_and_explicit_reveal() {
        let admission = Admission::default();
        assert!(!admission.accepts(0));
        assert!(admission.set_enabled(true));
        let previous = admission.generation.get();
        assert!(admission.accepts(previous));
        assert!(admission.set_enabled(false));
        assert!(!admission.accepts(previous));
        assert!(admission.set_enabled(true));
        assert!(!admission.accepts(previous));
        assert!(admission.accepts(admission.generation.get()));
    }

    #[test]
    fn blocked_tray_remains_unready_until_shell_and_popup_are_drained() {
        let (events, _receiver) = mpsc::channel(1);
        let tray = Tray {
            hwnd: Default::default(),
            icon: Default::default(),
            owns_icon: false,
            taskbar_created: 0,
            events,
            admission: Default::default(),
            marker: None,
            marker_present: Cell::new(false),
            needs_delete: Cell::new(true),
            registered: Cell::new(false),
            version_four: Cell::new(false),
            shell_busy: Cell::new(false),
            menu_open: Cell::new(true),
        };
        assert!(!tray.withdrawn());
        tray.menu_open.set(false);
        assert!(!tray.withdrawn());
        tray.needs_delete.set(false);
        tray.shell_busy.set(true);
        assert!(!tray.withdrawn());
        tray.shell_busy.set(false);
        tray.marker_present.set(true);
        assert!(!tray.withdrawn());
        tray.marker_present.set(false);
        assert!(tray.withdrawn());
    }
}
