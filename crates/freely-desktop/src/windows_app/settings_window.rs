use super::{
    accessibility, compact_position, display_share::RevealGuard, DesktopSettings,
    InterfaceLanguage, LocalModelPreparation, SetupWindow,
};
use gpui::{
    px, size, AnyWindowHandle, App, Bounds, Context, Entity, TitlebarOptions, Window, WindowBounds,
    WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::rc::Rc;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SetForegroundWindow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Audio,
    Answers,
    Context,
    Interface,
    Privacy,
    Diagnostics,
}

pub(super) struct SettingsWindow {
    pub(super) handle: AnyWindowHandle,
    pub(super) focus: gpui::FocusHandle,
    pub(super) section: Section,
    pub(super) accessibility: Rc<accessibility::Bridge>,
    hwnd: HWND,
    guard: RevealGuard,
}

impl SetupWindow {
    pub(super) fn can_open_settings(&self) -> bool {
        !self.display_ui_hidden()
            && !self.native_dialog_open()
            && self
                .display_share
                .as_ref()
                .is_some_and(|owner| !owner.confirming && owner.has_guard())
            && self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.onboarding.is_none() && desktop.is_idle())
            && self.answer_setup.is_none()
            && self.chatgpt_settings.is_none()
            && self.grok_build_settings.is_none()
            && self.context_settings.is_none()
            && self.speech_setup.is_none()
            && self.speech_consent.is_none()
            && self.hint_shortcut_editor.is_none()
            && self.pending_plan_start.is_none()
    }

    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.open_settings_at(Section::Audio, cx);
    }

    pub(super) fn open_settings_at(&mut self, section: Section, cx: &mut Context<Self>) {
        if !self.can_open_settings() || self.settings_window.is_some() {
            return;
        }
        // GPUI draws the new root during open_window. Release the entity
        // borrow before opening another window over the same settings owner.
        cx.spawn(async move |owner, cx| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let result = cx.update(|cx| open(&owner, cx));
            let Ok(Some(handle)) = result else {
                return;
            };
            let hwnd = owner.update(cx, |view, cx| {
                if !view.can_open_settings() {
                    return None;
                }
                let settings = view.settings_window.as_mut()?;
                if settings.handle != handle {
                    return None;
                }
                settings.guard.set_blocked(false);
                settings.section = section;
                let hwnd = settings.hwnd;
                view.recheck_model_on_settings_entry(None, section, cx);
                cx.notify();
                Some(hwnd)
            });
            // Native position messages can reenter GPUI. Reveal outside the
            // App borrow, then activate only this explicit user action.
            if let Ok(Some(hwnd)) = hwnd {
                super::capture_privacy::before_show(hwnd);
                if compact_position::place_in_work_area(hwnd, None, true).is_some()
                    && unsafe { IsWindowVisible(hwnd) }.as_bool()
                {
                    let _ = unsafe { SetForegroundWindow(hwnd) };
                    return;
                }
            }
            let _ = owner.update(cx, |view, cx| {
                if view
                    .settings_window
                    .as_ref()
                    .is_some_and(|state| state.handle == handle)
                {
                    view.settings_window_error(cx);
                    view.retire_settings(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn settings_for_window(&self, window: &Window) -> Option<&SettingsWindow> {
        self.settings_window
            .as_ref()
            .filter(|state| state.handle.window_id() == Window::window_handle(window).window_id())
    }

    pub(super) fn primary_window(&self, window: &Window) -> bool {
        self.window.window_id() == Window::window_handle(window).window_id()
    }

    pub(super) fn settings_accepts_control(&self, window: &Window) -> bool {
        if self.primary_window(window) {
            self.settings_window.is_none()
        } else {
            self.settings_for_window(window).is_some() && !self.display_ui_hidden()
        }
    }

    pub(super) fn settings_chrome_visible(&self) -> bool {
        !self.native_dialog_open()
            && self.answer_setup.is_none()
            && self.chatgpt_settings.is_none()
            && self.grok_build_settings.is_none()
            && self.context_settings.is_none()
            && self.speech_setup.is_none()
            && self.hint_shortcut_editor.is_none()
    }

    pub(super) fn choose_settings_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.display_ui_hidden() || !self.settings_chrome_visible() {
            return;
        }
        if let Some(settings) = &mut self.settings_window {
            let previous = settings.section;
            settings.section = section;
            self.recheck_model_on_settings_entry(Some(previous), section, cx);
            cx.notify();
        }
    }

    fn recheck_model_on_settings_entry(
        &mut self,
        previous: Option<Section>,
        section: Section,
        cx: &mut Context<Self>,
    ) {
        if self.desktop.as_ref().is_some_and(|desktop| {
            should_recheck_model(previous, section, &desktop.settings, &desktop.local_model)
        }) {
            self.prepare_model(false, cx);
        }
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_window.is_none() || self.native_dialog_open() || self.display_ui_hidden() {
            return;
        }
        self.cancel_display_privacy(cx);
        self.discard_chatgpt_settings(cx);
        self.close_grok_build_settings(cx);
        self.close_context_settings(cx);
        self.close_speech_setup(cx);
        self.close_hint_shortcuts(cx);
        self.close_answers(cx);
        self.retire_settings(cx);
    }

    pub(super) fn retire_settings(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.settings_window.take() else {
            return;
        };
        settings.guard.retire();
        settings.accessibility.retire();
        let handle = settings.handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
        cx.notify();
    }

    fn settings_window_error(&mut self, cx: &mut Context<Self>) {
        if let Some(desktop) = &mut self.desktop {
            let message = match desktop.settings.interface_language {
                InterfaceLanguage::English => "Could not open Freely Settings.",
                InterfaceLanguage::Russian => "Не удалось открыть настройки Freely.",
            };
            desktop.error = Some(message.into());
            cx.notify();
        }
    }
}

fn should_recheck_model(
    previous: Option<Section>,
    section: Section,
    settings: &DesktopSettings,
    model: &LocalModelPreparation,
) -> bool {
    section == Section::Audio
        && previous != Some(Section::Audio)
        && settings.cloud_speech.is_none()
        && model.is_ready_for(&settings.local_speech)
}

fn open(owner: &Entity<SetupWindow>, cx: &mut App) -> Option<AnyWindowHandle> {
    let view = owner.read(cx);
    if !view.can_open_settings() || view.settings_window.is_some() {
        return None;
    }
    let title = match view
        .desktop
        .as_ref()
        .map(|desktop| desktop.settings.interface_language)
    {
        Some(InterfaceLanguage::Russian) => "Настройки Freely",
        _ => "Freely Settings",
    };
    let bounds = Bounds::centered(None, size(px(720.), px(600.)), cx);
    let result = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(460.), px(340.))),
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            show: false,
            focus: false,
            ..Default::default()
        },
        |window, cx| {
            owner.update(cx, |view, cx| {
                let handle = Window::window_handle(window);
                let Ok(raw) = HasWindowHandle::window_handle(window) else {
                    return;
                };
                let RawWindowHandle::Win32(raw) = raw.as_raw() else {
                    return;
                };
                let hwnd = HWND(raw.hwnd.get() as *mut _);
                let Ok(guard) = RevealGuard::attach(hwnd, true, None) else {
                    return;
                };
                let Some(accessibility) = accessibility::Bridge::attach(window, cx) else {
                    guard.retire();
                    return;
                };
                let native_accessibility = Rc::clone(&accessibility);
                let owner = cx.entity().downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    let _keep_accessibility = &native_accessibility;
                    let owner = owner.clone();
                    window
                        .spawn(cx, async move |cx| {
                            let _ = cx.update(|window, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    if view.settings_for_window(window).is_some() {
                                        view.close_settings(cx);
                                    }
                                });
                            });
                        })
                        .detach();
                    false
                });
                let focus = cx.focus_handle().tab_stop(false);
                window.focus(&focus);
                view.settings_window = Some(SettingsWindow {
                    handle,
                    focus,
                    section: Section::Audio,
                    accessibility,
                    hwnd,
                    guard,
                });
                cx.notify();
            });
            Entity::clone(owner)
        },
    );
    if let Ok(handle) = result {
        let handle: AnyWindowHandle = handle.into();
        if owner.read(cx).settings_window.is_some() {
            return Some(handle);
        }
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    owner.update(cx, |view, cx| view.settings_window_error(cx));
    None
}

#[cfg(test)]
mod tests {
    use super::super::{session::prepare_models, DesktopLocalSpeechModel, ModelState};
    use super::*;
    use freely_stt::ModelInstallError;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[tokio::test]
    async fn entering_audio_rechecks_a_cached_ready_model_missing_from_disk() {
        let cache = tempfile::tempdir().unwrap();
        let mut settings = DesktopSettings::default();
        let mut model = LocalModelPreparation::new(settings.local_speech.clone(), cache.path());
        let installation = model.installation.clone().unwrap();
        model.state = ModelState::Ready;

        for (previous, section, recheck) in [
            (None, Section::Audio, true),
            (Some(Section::Answers), Section::Audio, true),
            (Some(Section::Audio), Section::Audio, false),
            (None, Section::Answers, false),
        ] {
            assert_eq!(
                should_recheck_model(previous, section, &settings, &model),
                recheck
            );
        }
        assert!(matches!(
            prepare_models(installation, Arc::<AtomicBool>::default(), false).await,
            Err(ModelInstallError::NotInstalled)
        ));

        for state in [
            ModelState::Checking,
            ModelState::Downloading,
            ModelState::DownloadNeeded,
        ] {
            model.state = state;
            assert!(!should_recheck_model(
                None,
                Section::Audio,
                &settings,
                &model
            ));
        }
        model.state = ModelState::Ready;
        settings.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert!(!should_recheck_model(
            None,
            Section::Audio,
            &settings,
            &model
        ));
    }
}
