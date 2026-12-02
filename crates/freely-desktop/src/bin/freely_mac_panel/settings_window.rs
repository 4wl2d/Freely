use crate::appearance::DEFAULT_REM;
use crate::native::meeting_accessibility::MeetingAccessibility;
use crate::preparation::text;
use crate::view::{PanelView, SettingsSurface};
use crate::Message;
use anyhow::{bail, ensure, Context as _};
use freely_platform_mac::panel::{frontmost_app_pid, restore_frontmost_app};
use gpui::{
    px, size, AnyWindowHandle, AsyncApp, Bounds, TitlebarOptions, WindowBounds, WindowHandle,
    WindowId, WindowKind, WindowOptions,
};
use objc2::rc::{Retained, Weak};
use objc2_app_kit::{NSView, NSWindow, NSWindowAnimationBehavior};
use objc2_foundation::MainThreadMarker;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsSection {
    Interface,
    SoundAndSpeech,
    Privacy,
    Diagnostics,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SharingPreparation {
    Available,
    Pending,
    Failed,
}

#[derive(Clone, Copy)]
pub(super) enum SettingsControl {
    Select(WindowId, SettingsSection),
    HideForSharing(WindowId),
    TestPrivacyRecovery(WindowId),
    EnablePrivacyRecovery(WindowId),
    RefreshSpeechSources(WindowId),
    ConfigureCloudSpeech(WindowId),
    ChooseSpeechLanguage(WindowId, &'static str),
}

impl SettingsControl {
    pub(super) fn message(self) -> Message {
        match self {
            Self::Select(id, section) => Message::SelectSettingsSection(id, section),
            Self::HideForSharing(id) => Message::PrepareDisplayShare(id),
            Self::TestPrivacyRecovery(id) => Message::TestDisplayShareRecovery(id),
            Self::EnablePrivacyRecovery(id) => Message::EnableDisplayShareRecovery(id),
            Self::RefreshSpeechSources(id) => Message::RefreshSettingsSpeechSources(id),
            Self::ConfigureCloudSpeech(id) => Message::ConfigureSpeechFromSettings(id),
            Self::ChooseSpeechLanguage(id, language) => {
                Message::ChooseSettingsSpeechLanguage(id, language)
            }
        }
    }
}

pub(super) struct SettingsWindow {
    handle: WindowHandle<PanelView>,
    native: Retained<NSWindow>,
    accessibility: Retained<MeetingAccessibility>,
    previous_frontmost: Option<i32>,
}

impl SettingsWindow {
    pub(super) fn open(
        primary: WindowHandle<PanelView>,
        cx: &mut AsyncApp,
        mtm: MainThreadMarker,
        send: &UnboundedSender<Message>,
    ) -> anyhow::Result<Option<Self>> {
        let Some((owner, language, percent)) = primary.update(cx, |view, _, cx| {
            view.can_open_settings()
                .then(|| (cx.entity(), view.settings_language(), view.text_size.saved))
        })?
        else {
            return Ok(None);
        };
        let close_send = send.clone();
        let title = text(language, "Freely Settings", "Настройки Freely");
        let handle = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(620.0), px(580.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(460.0), px(360.0))),
                    titlebar: Some(TitlebarOptions {
                        title: Some(title.into()),
                        ..Default::default()
                    }),
                    focus: false,
                    show: false,
                    kind: WindowKind::Normal,
                    is_minimizable: false,
                    ..Default::default()
                },
                move |window, cx| {
                    let id = gpui::Window::window_handle(window).window_id();
                    window.set_rem_size(px(DEFAULT_REM * f32::from(percent) / 100.0));
                    window.on_window_should_close(cx, move |_, _| {
                        let _ = close_send.send(Message::CloseSettingsWindow(id));
                        false
                    });
                    owner.update(cx, |view, cx| {
                        view.hint_shortcut.open = true;
                        view.settings = Some(SettingsSurface {
                            id,
                            accessibility: None,
                            section: SettingsSection::Interface,
                            sharing: SharingPreparation::Available,
                        });
                        view.settings_error = false;
                        cx.notify();
                    });
                    owner
                },
            )
        })??;

        let result = handle.update(cx, |view, window, cx| -> anyhow::Result<_> {
            let raw = HasWindowHandle::window_handle(window)
                .map_err(|error| anyhow::anyhow!("cannot obtain the settings window: {error}"))?;
            let RawWindowHandle::AppKit(raw) = raw.as_raw() else {
                bail!("GPUI did not supply an AppKit settings window");
            };
            // The GPUI NSView remains alive while this window handle is borrowed.
            let native_view = unsafe { &*raw.ns_view.cast::<NSView>().as_ptr() };
            let native = native_view
                .window()
                .context("settings view has no AppKit window")?;
            let content = native
                .contentView()
                .context("settings window has no content view")?;
            let accessibility =
                MeetingAccessibility::install(&content, native_view, mtm, send.clone());
            if let Some(settings) = &mut view.settings {
                settings.accessibility = Some(Weak::from_retained(&accessibility));
            }
            cx.notify();
            Ok((native, accessibility))
        });
        let (native, accessibility) = match result.and_then(|result| result) {
            Ok(result) => result,
            Err(error) => {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
                return Err(error);
            }
        };
        let mut settings = Self {
            handle,
            native,
            accessibility,
            previous_frontmost: None,
        };
        if let Err(error) = settings.focus(cx) {
            let _ = settings.close(cx);
            return Err(error);
        }
        Ok(Some(settings))
    }

    pub(super) fn focus(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        // Only a direct Settings action calls this method.
        if let Some(previous) = frontmost_app_pid().filter(|pid| *pid != std::process::id() as i32)
        {
            self.previous_frontmost = Some(previous);
        }
        cx.update(|cx| cx.activate(false))?;
        self.native.makeKeyAndOrderFront(None);
        ensure!(
            self.native.isVisible(),
            "the settings window did not appear"
        );
        Ok(())
    }

    pub(super) fn is_visible(&self) -> bool {
        self.native.isVisible()
    }

    pub(super) fn native_window(&self) -> &NSWindow {
        &self.native
    }

    pub(super) fn id(&self) -> WindowId {
        AnyWindowHandle::from(self.handle).window_id()
    }

    pub(super) fn set_text_size(&self, cx: &mut AsyncApp, percent: u8) -> anyhow::Result<()> {
        self.handle.update(cx, |_, window, _| {
            window.set_rem_size(px(DEFAULT_REM * f32::from(percent) / 100.0));
            window.refresh();
        })
    }

    pub(super) fn close(self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        let own_pid = std::process::id() as i32;
        let was_key = self.native.isKeyWindow();
        let id = self.id();
        ensure!(
            !self
                .native
                .attachedSheet()
                .is_some_and(|sheet| sheet.isVisible()),
            "the settings window still owns a visible sheet"
        );
        self.accessibility.clear();
        self.native
            .setAnimationBehavior(NSWindowAnimationBehavior::None);
        self.native.orderOut(None);
        ensure!(
            !self.native.isVisible(),
            "the settings window remained visible after close"
        );
        self.handle.update(cx, |view, window, cx| {
            view.cancel_settings_diagnostics(id);
            view.settings = None;
            view.hint_shortcut.open = false;
            view.display_share_recovery.checking = false;
            view.display_share_recovery.unlock_tested = false;
            view.display_share_recovery.show_tested = false;
            window.remove_window();
            cx.notify();
        })?;
        if let Some(previous) = self.previous_frontmost {
            if was_key && frontmost_app_pid() == Some(own_pid) {
                restore_frontmost_app(previous);
            }
        }
        Ok(())
    }
}
