use super::SetupWindow;
use freely_storage::{InterfaceLanguage, PreferencesError};
use gpui::{Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOREDIRECTIONBITMAP,
};

pub(super) use freely_storage::PANEL_OPACITY_PERCENT_CHOICES as OPACITIES;

pub(super) fn supports_translucency(window: &Window) -> bool {
    let Some(RawWindowHandle::Win32(raw)) = HasWindowHandle::window_handle(window)
        .ok()
        .map(|handle| handle.as_raw())
    else {
        return false;
    };
    let hwnd = HWND(raw.hwnd.get() as *mut _);
    // GPUI 0.2.2 sets this flag when using its premultiplied DirectComposition
    // swap chain. Its fallback HWND swap chain ignores per-pixel alpha.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    style & WS_EX_NOREDIRECTIONBITMAP.0 != 0
}

impl SetupWindow {
    pub(super) fn set_backdrop_opacity(
        &mut self,
        percent: u8,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let interface_visible = self.settings_chrome_visible()
            && self.settings_for_window(window).is_some_and(|settings| {
                settings.section == super::settings_window::Section::Interface
            });
        if !OPACITIES.contains(&percent)
            || !self.translucent_backdrop
            || self.display_ui_hidden()
            || !self.settings_accepts_control(window)
            || self.native_dialog_open()
            || (!interface_visible && self.hint_shortcut_editor.is_none())
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| !desktop.stopping) else {
            return;
        };
        let opacity = f64::from(percent) / 100.0;
        let saved = (|| -> Result<(), PreferencesError> {
            let mut writer = desktop.settings_store.open_writer()?;
            let mut settings = desktop.settings_store.read_existing()?;
            settings.preferences.overlay.opacity = opacity;
            writer.save(&settings)
        })();
        desktop.error = match saved {
            Ok(()) => {
                // The active meeting keeps its other in-memory settings.
                desktop.settings.preferences.overlay.opacity = opacity;
                None
            }
            Err(_) => Some(
                match desktop.settings.interface_language {
                    InterfaceLanguage::English => "Could not save the panel background opacity.",
                    InterfaceLanguage::Russian => "Не удалось сохранить прозрачность фона панели.",
                }
                .into(),
            ),
        };
        cx.notify();
    }
}
