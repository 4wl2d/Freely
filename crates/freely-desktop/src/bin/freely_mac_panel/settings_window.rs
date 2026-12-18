use crate::appearance::DEFAULT_REM;
use crate::native::meeting_accessibility::MeetingAccessibility;
use crate::native::meeting_context_editor::{InstructionsKeyMonitor, MeetingContextEditor};
use crate::native::InstructionsHost;
use crate::view::answer_models_settings::AnswerLanguageControl;
use crate::view::api_answers;
use crate::view::local_answers;
use crate::view::text;
use crate::view::whisper_language::WhisperLanguageControl;
use crate::view::{
    chatgpt_settings, custom_answers, grok_build_settings,
    meeting_context::Action as ContextAction, PanelView, SettingsSurface,
};
use crate::Message;
use anyhow::{bail, ensure, Context as _};
use freely_mac_host::protocol::PanelEvent;
use freely_platform_mac::panel::{frontmost_app_pid, restore_frontmost_app};
use freely_storage::{PreferencesError, ProfileTextImporter};
use gpui::{
    px, size, AnyWindowHandle, AsyncApp, Bounds, TitlebarOptions, WindowBounds, WindowHandle,
    WindowId, WindowKind, WindowOptions,
};
use objc2::rc::{Retained, Weak};
use objc2::MainThreadOnly;
use objc2_app_kit::{NSColor, NSFont, NSView, NSWindow, NSWindowAnimationBehavior};
use objc2_foundation::{MainThreadMarker, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsSection {
    Interface,
    SoundAndSpeech,
    AnswerModels,
    ContextAndInstructions,
    Privacy,
    Diagnostics,
}

#[derive(Clone, Copy)]
pub(super) enum SettingsScope {
    Preparation,
    MeetingPrivacy,
    MeetingAnswerLanguage,
}

impl SettingsScope {
    pub(super) fn is_meeting_only(self) -> bool {
        match self {
            Self::Preparation => false,
            Self::MeetingPrivacy | Self::MeetingAnswerLanguage => true,
        }
    }

    fn initial_section(self) -> SettingsSection {
        match self {
            Self::Preparation => SettingsSection::Interface,
            Self::MeetingPrivacy => SettingsSection::Privacy,
            Self::MeetingAnswerLanguage => SettingsSection::AnswerModels,
        }
    }

    pub(super) fn allows(self, section: SettingsSection) -> bool {
        matches!(self, Self::Preparation) || section == self.initial_section()
    }

    pub(super) fn allows_answer_language(self, session_running: bool) -> bool {
        matches!(
            (self, session_running),
            (Self::Preparation, false) | (Self::MeetingAnswerLanguage, true)
        )
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum AnswerSettingsEditor {
    Local,
    Api,
    Custom,
    ChatGpt,
    GrokBuild,
}

impl AnswerSettingsEditor {
    pub(super) fn open(self) -> Message {
        match self {
            Self::Local => Message::LocalAnswer(local_answers::Action::Open),
            Self::Api => Message::ApiAnswer(api_answers::Action::Open),
            Self::Custom => Message::CustomAnswer(custom_answers::Action::Open),
            Self::ChatGpt => Message::ChatGptSettings(chatgpt_settings::Action::Open),
            Self::GrokBuild => Message::GrokBuildSettings(grok_build_settings::Action::Open),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SharingPreparation {
    Available,
    Pending,
    Failed,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SettingsControl {
    Select(WindowId, SettingsSection),
    HideForSharing(WindowId),
    TestPrivacyRecovery(WindowId),
    EnablePrivacyRecovery(WindowId),
    RefreshSpeechSources(WindowId),
    ConfigureCloudSpeech(WindowId),
    ChooseSpeechLanguage(WindowId, freely_mac_host::protocol::WhisperLanguage),
    OpenAnswerEditor(WindowId, AnswerSettingsEditor),
    EditAnswerOption(WindowId, Uuid, freely_desktop::answer_preferences::Action),
    ChooseAnswerLanguage(AnswerLanguageControl),
    ChooseNextWhisperLanguage(WhisperLanguageControl),
    Interface(WindowId, InterfaceChange),
    Done(WindowId),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum InterfaceChange {
    TextSize {
        expected: u8,
        selected: u8,
    },
    HintShortcut {
        expected: Option<freely_storage::ShortcutChord>,
        selected: Option<freely_storage::ShortcutChord>,
    },
    Opacity {
        expected: f64,
        selected: f64,
    },
}

impl SettingsControl {
    // Mouse and accessibility callbacks may arrive after a window is replaced.
    pub(super) fn window_id(self) -> WindowId {
        match self {
            Self::Select(id, _)
            | Self::HideForSharing(id)
            | Self::TestPrivacyRecovery(id)
            | Self::EnablePrivacyRecovery(id)
            | Self::RefreshSpeechSources(id)
            | Self::ConfigureCloudSpeech(id)
            | Self::ChooseSpeechLanguage(id, _)
            | Self::OpenAnswerEditor(id, _)
            | Self::EditAnswerOption(id, _, _)
            | Self::Interface(id, _)
            | Self::Done(id) => id,
            Self::ChooseAnswerLanguage(control) => control.window,
            Self::ChooseNextWhisperLanguage(control) => control.window,
        }
    }
}

pub(super) struct SettingsWindow {
    handle: WindowHandle<PanelView>,
    native: Retained<NSWindow>,
    scope: SettingsScope,
    accessibility: Retained<MeetingAccessibility>,
    instructions: MeetingContextEditor,
    profile_dialog: crate::export_dialog::ExportDialog,
    _instructions_keys: InstructionsKeyMonitor,
    previous_frontmost: Option<i32>,
}

impl SettingsWindow {
    pub(super) fn open(
        primary: WindowHandle<PanelView>,
        scope: SettingsScope,
        cx: &mut AsyncApp,
        mtm: MainThreadMarker,
        send: &UnboundedSender<Message>,
    ) -> anyhow::Result<Option<Self>> {
        let Some((owner, language, percent)) = primary.update(cx, |view, _, cx| {
            let allowed = match scope {
                SettingsScope::Preparation => view.can_open_settings(),
                SettingsScope::MeetingPrivacy => view.can_open_meeting_privacy(),
                SettingsScope::MeetingAnswerLanguage => view.can_open_meeting_answer_language(),
            };
            allowed.then(|| (cx.entity(), view.settings_language(), view.text_size.saved))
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
                    window_background: gpui::WindowBackgroundAppearance::Transparent,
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
                        view.renew_model_controls();
                        view.settings = Some(SettingsSurface {
                            id,
                            answer_options: None,
                            accessibility: None,
                            instructions_slot: None,
                            scope,
                            section: scope.initial_section(),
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
            crate::appearance::apply_backdrop(&native, mtm);
            freely_platform_mac::capture_privacy::protect(&native);
            let content = native
                .contentView()
                .context("settings window has no content view")?;
            let accessibility =
                MeetingAccessibility::install(&content, native_view, mtm, send.clone());
            let mut instructions =
                MeetingContextEditor::install(&content, native_view, mtm, NSSize::new(0.0, 0.0));
            let instructions_slot = instructions.measured_slot(&content, native_view);
            instructions.text.setFont(Some(&NSFont::systemFontOfSize(
                14.0 * f64::from(percent) / 100.0,
            )));
            let id = gpui::Window::window_handle(window).window_id();
            let context_send = send.clone();
            let instructions_keys = InstructionsKeyMonitor::install(
                &native,
                native_view,
                &instructions.text,
                mtm,
                move |backwards| {
                    let _ = context_send.send(Message::SettingsMeetingContext(
                        id,
                        ContextAction::EditorTab { backwards },
                    ));
                },
            )
            .context("could not install the settings editor input monitor")?;
            if let Some(settings) = &mut view.settings {
                settings.accessibility = Some(Weak::from_retained(&accessibility));
                settings.instructions_slot = Some(instructions_slot);
            }
            cx.notify();
            Ok((native, accessibility, instructions, instructions_keys))
        });
        let (native, accessibility, instructions, instructions_keys) =
            match result.and_then(|result| result) {
                Ok(result) => result,
                Err(error) => {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                    return Err(error);
                }
            };
        let mut settings = Self {
            handle,
            native,
            scope,
            accessibility,
            instructions,
            profile_dialog: Default::default(),
            _instructions_keys: instructions_keys,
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
        // Settings opens only on an explicit request, including an AX press
        // from the passive panel. Its first control must accept that interaction.
        cx.update(|cx| cx.activate(true))?;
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

    /// Keep the editor and unsaved text while the entire frontend is hidden.
    pub(super) fn conceal(&self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        ensure!(
            self.profile_dialog.cancel(),
            "profile import remained visible"
        );
        // Cancelling a sheet fences its completion. Settle the editor too,
        // including any file read that was still in flight when Hide arrived.
        self.handle.update(cx, |view, _, cx| {
            if view.meeting_context.cancel_profile_import() {
                let language = view.settings_language();
                view.meeting_context.show_profile_field(self, language);
                cx.notify();
            }
        })?;
        let was_key = self.native.isKeyWindow();
        self.native
            .setAnimationBehavior(NSWindowAnimationBehavior::None);
        self.native.orderOut(None);
        ensure!(!self.native.isVisible(), "settings remained visible");
        if let Some(previous) = self.previous_frontmost {
            if was_key && frontmost_app_pid() == Some(std::process::id() as i32) {
                restore_frontmost_app(previous);
            }
        }
        Ok(())
    }

    pub(super) fn restore(&self) -> anyhow::Result<()> {
        self.native.orderFrontRegardless();
        ensure!(self.native.isVisible(), "settings did not reappear");
        Ok(())
    }

    pub(super) fn scope(&self) -> SettingsScope {
        self.scope
    }

    pub(super) fn previous_frontmost(&self) -> Option<i32> {
        self.previous_frontmost
    }

    pub(super) fn native_window(&self) -> &NSWindow {
        &self.native
    }

    pub(super) fn context_composing(&self) -> bool {
        self.instructions.composing()
    }

    pub(super) fn context_action(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        action: ContextAction,
    ) -> anyhow::Result<Option<PanelEvent>> {
        if id != self.id() || !self.is_visible() {
            return Ok(None);
        }
        self.handle.update(cx, |view, window, cx| {
            if view.session_running
                || !view.settings.as_ref().is_some_and(|settings| {
                    settings.id == id && settings.section == SettingsSection::ContextAndInstructions
                })
                || matches!(
                    action,
                    ContextAction::OpenNotes
                        | ContextAction::SelectNote(_)
                        | ContextAction::UseNotes
                )
            {
                return None;
            }
            if let ContextAction::EditorTab { backwards } = action {
                if view.meeting_context.is_open() {
                    if backwards {
                        window.focus_prev();
                    } else {
                        window.focus_next();
                    }
                }
                return None;
            }
            if self.context_composing()
                && matches!(
                    action,
                    ContextAction::Close
                        | ContextAction::RestoreDefault
                        | ContextAction::Profile(..)
                )
            {
                view.meeting_context.finish_composition_before_editing();
                cx.notify();
                return None;
            }
            let language = view.settings_language();
            if matches!(
                action,
                ContextAction::OpenProfiles | ContextAction::Profile(..)
            ) {
                if let Some(revision) = view.meeting_context.profile_action(action, self, language)
                {
                    let send = view.send.clone();
                    let opened = self.profile_dialog.import_profile(
                        &self.native,
                        self.native.mtm(),
                        language,
                        move |path| {
                            let sender = send.clone();
                            if std::thread::Builder::new()
                                .name("profile-import".into())
                                .spawn(move || {
                                    let result = path
                                        .map_err(|_| PreferencesError::StorageUnavailable)
                                        .and_then(|path| {
                                            path.map(|path| {
                                                ProfileTextImporter::read(std::path::Path::new(
                                                    &path,
                                                ))
                                            })
                                            .transpose()
                                        });
                                    let _ =
                                        sender.send(Message::ProfileImported(id, revision, result));
                                })
                                .is_err()
                            {
                                let _ = send.send(Message::ProfileImported(
                                    id,
                                    revision,
                                    Err(PreferencesError::StorageUnavailable),
                                ));
                            }
                        },
                    );
                    if !opened {
                        view.meeting_context.profile_imported(
                            revision,
                            Err(PreferencesError::StorageUnavailable),
                            self,
                            language,
                        );
                    }
                }
                cx.notify();
                return None;
            }
            let event = view.meeting_context.action(action, self, language);
            cx.notify();
            event
        })
    }

    pub(super) fn profile_imported(
        &self,
        cx: &mut AsyncApp,
        revision: Uuid,
        result: Result<Option<String>, PreferencesError>,
    ) -> anyhow::Result<()> {
        self.handle.update(cx, |view, _, cx| {
            if self.is_visible()
                && view.settings.as_ref().is_some_and(|settings| {
                    settings.id == self.id()
                        && settings.section == SettingsSection::ContextAndInstructions
                })
            {
                let language = view.settings_language();
                view.meeting_context
                    .profile_imported(revision, result, self, language);
                cx.notify();
            }
        })
    }

    pub(super) fn id(&self) -> WindowId {
        AnyWindowHandle::from(self.handle).window_id()
    }

    pub(super) fn set_text_size(&self, cx: &mut AsyncApp, percent: u8) -> anyhow::Result<()> {
        self.instructions
            .text
            .setFont(Some(&NSFont::systemFontOfSize(
                14.0 * f64::from(percent) / 100.0,
            )));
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
            self.profile_dialog.cancel(),
            "profile import remained visible"
        );
        ensure!(
            !self
                .native
                .attachedSheet()
                .is_some_and(|sheet| sheet.isVisible()),
            "the settings window still owns a visible sheet"
        );
        self.accessibility.clear();
        self.instructions.hide();
        self.native
            .setAnimationBehavior(NSWindowAnimationBehavior::None);
        self.native.orderOut(None);
        ensure!(
            !self.native.isVisible(),
            "the settings window remained visible after close"
        );
        self.handle.update(cx, |view, window, cx| {
            if view
                .settings
                .as_ref()
                .is_some_and(|settings| settings.section == SettingsSection::ContextAndInstructions)
            {
                view.meeting_context.close(&self);
            }
            view.cancel_settings_diagnostics(id);
            view.settings = None;
            view.renew_model_controls();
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

impl InstructionsHost for SettingsWindow {
    fn show_meeting_instructions(&self, instructions: &str, label: &str) {
        let color = NSColor::labelColor();
        self.instructions.text.setTextColor(Some(&color));
        self.instructions.text.setInsertionPointColor(Some(&color));
        self.instructions.show(instructions, label);
    }

    fn hide_meeting_instructions(&self) {
        self.instructions.hide();
    }

    fn meeting_instructions(&self) -> Option<String> {
        self.instructions.committed_text()
    }

    fn set_meeting_instructions_editable(&self, editable: bool) {
        self.instructions.text.setEditable(editable);
    }

    fn focus_meeting_instructions(&self) {
        self.instructions.focus(&self.native);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_settings_allow_only_privacy() {
        let scope = SettingsScope::MeetingPrivacy;
        assert!(scope.initial_section() == SettingsSection::Privacy);
        assert!(scope.allows(SettingsSection::Privacy));
        for section in [
            SettingsSection::Interface,
            SettingsSection::SoundAndSpeech,
            SettingsSection::AnswerModels,
            SettingsSection::ContextAndInstructions,
            SettingsSection::Diagnostics,
        ] {
            assert!(!scope.allows(section));
            assert!(SettingsScope::Preparation.allows(section));
        }
    }

    #[test]
    fn next_meeting_language_window_allows_only_its_section_during_a_meeting() {
        let scope = SettingsScope::MeetingAnswerLanguage;
        assert!(scope.initial_section() == SettingsSection::AnswerModels);
        assert!(scope.allows(SettingsSection::AnswerModels));
        for section in [
            SettingsSection::Interface,
            SettingsSection::SoundAndSpeech,
            SettingsSection::ContextAndInstructions,
            SettingsSection::Privacy,
            SettingsSection::Diagnostics,
        ] {
            assert!(!scope.allows(section));
        }
        assert!(scope.allows_answer_language(true));
        assert!(!scope.allows_answer_language(false));
        assert!(SettingsScope::Preparation.allows_answer_language(false));
        assert!(!SettingsScope::Preparation.allows_answer_language(true));
        assert!(!SettingsScope::MeetingPrivacy.allows_answer_language(true));
    }
}
