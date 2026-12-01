/// Windows extended window style flags for Freely's non-activating floating panel.
pub const FREELY_EX_STYLE_NOACTIVATE: u32 = 0x0800_0000; // WS_EX_NOACTIVATE
pub const FREELY_EX_STYLE_TOPMOST: u32 = 0x0000_0008; // WS_EX_TOPMOST
pub const FREELY_EX_STYLE_TOOLWINDOW: u32 = 0x0000_0080; // WS_EX_TOOLWINDOW

/// Hardware PS/2 Set-1 scan codes (layout-independent across Russian/English/etc. Windows layouts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinPhysicalKey {
    K,           // scan 0x25
    Comma,       // scan 0x33
    LeftBracket, // scan 0x1A
    W,           // scan 0x11
    C,           // scan 0x2E
    Space,       // scan 0x39
    Return,      // scan 0x1C
    Escape,      // scan 0x01
}

impl WinPhysicalKey {
    pub fn from_scancode(scancode: u16) -> Option<Self> {
        match scancode {
            0x25 => Some(Self::K),
            0x33 => Some(Self::Comma),
            0x1A => Some(Self::LeftBracket),
            0x11 => Some(Self::W),
            0x2E => Some(Self::C),
            0x39 => Some(Self::Space),
            0x1C => Some(Self::Return),
            0x01 => Some(Self::Escape),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinPanelStyle {
    pub ex_style: u32,
    pub translucent: bool,
    pub animations_enabled: bool,
}

impl WinPanelStyle {
    pub fn compute(
        user_translucent: bool,
        transparency_effects_on: bool,
        animations_on: bool,
    ) -> Self {
        Self {
            ex_style: FREELY_EX_STYLE_NOACTIVATE
                | FREELY_EX_STYLE_TOPMOST
                | FREELY_EX_STYLE_TOOLWINDOW,
            translucent: user_translucent && transparency_effects_on,
            animations_enabled: animations_on,
        }
    }
}

#[cfg(target_os = "windows")]
pub mod native {
    use super::*;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
        DWMWA_SYSTEMBACKDROP_TYPE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, SetForegroundWindow, SetWindowLongPtrW,
        SetWindowPos, SystemParametersInfoW, GWL_EXSTYLE, HWND_TOPMOST, SPI_GETCLIENTAREAANIMATION,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    pub fn save_foreground_hwnd() -> isize {
        unsafe { GetForegroundWindow().0 as isize }
    }

    pub fn restore_foreground_hwnd(raw: isize) -> bool {
        if raw == 0 {
            return false;
        }
        unsafe { SetForegroundWindow(HWND(raw as *mut _)).as_bool() }
    }

    pub fn query_client_area_animations() -> bool {
        let mut enabled: i32 = 1;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut enabled as *mut i32).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        ok.is_ok() && enabled != 0
    }

    pub fn configure_floating_hwnd(hwnd: HWND, style: WinPanelStyle) {
        unsafe {
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (current | style.ex_style) as isize);
            let backdrop = if style.translucent {
                DWMSBT_TRANSIENTWINDOW.0
            } else {
                DWMSBT_NONE.0
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&backdrop as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = DWMSBT_MAINWINDOW;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_scancodes_and_ex_styles_match_contract() {
        assert_eq!(WinPhysicalKey::from_scancode(0x25), Some(WinPhysicalKey::K));
        assert_eq!(WinPhysicalKey::from_scancode(0x11), Some(WinPhysicalKey::W));
        assert_eq!(WinPhysicalKey::from_scancode(0x2E), Some(WinPhysicalKey::C));

        let s = WinPanelStyle::compute(true, false, false);
        assert!(!s.translucent);
        assert!(!s.animations_enabled);
        assert_ne!(s.ex_style & FREELY_EX_STYLE_NOACTIVATE, 0);
        assert_ne!(s.ex_style & FREELY_EX_STYLE_TOPMOST, 0);
    }
}
