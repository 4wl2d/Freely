use crate::appearance::DEFAULT_REM;
use crate::native::meeting_accessibility::{MeetingAccessibility, Target};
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
use freely_desktop::icons::Icon;
use freely_mac_host::protocol::{MeetingLanguage, PanelEvent};
use freely_platform_mac::panel::{frontmost_app_pid, restore_frontmost_app};
use freely_storage::{PreferencesError, ProfileTextImporter};
use gpui::{
    px, size, AnyWindowHandle, AsyncApp, Bounds, TitlebarOptions, WindowBounds, WindowHandle,
    WindowId, WindowKind, WindowOptions,
};
use objc2::rc::{Retained, Weak};
use objc2::MainThreadOnly;
use objc2_app_kit::{NSView, NSWindow, NSWindowAnimationBehavior};
use objc2_foundation::{MainThreadMarker, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

/// A Settings page. The variant names predate the 1.2.0 names; read the
/// visible names from [`SettingsSection::name`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsSection {
    /// General: interface language, text size, panel background and shortcuts.
    Interface,
    /// Sound and transcription.
    SoundAndSpeech,
    /// AI answers.
    AnswerModels,
    ContextAndInstructions,
    Privacy,
    Diagnostics,
    /// About and updates.
    About,
}

impl SettingsSection {
    /// The single ordered list of Settings sections. The tab row, keyboard
    /// navigation and other surfaces such as the Actions palette read the
    /// order and names from here.
    pub(crate) const ALL: [Self; 7] = [
        Self::Interface,
        Self::SoundAndSpeech,
        Self::AnswerModels,
        Self::ContextAndInstructions,
        Self::Privacy,
        Self::Diagnostics,
        Self::About,
    ];

    /// The full section name, used for the page title, the window menu,
    /// VoiceOver and the Actions palette.
    pub(crate) fn name(self, language: MeetingLanguage) -> &'static str {
        let (english, russian) = match self {
            Self::Interface => ("General", "Основные"),
            Self::SoundAndSpeech => ("Sound and transcription", "Звук и расшифровка"),
            Self::AnswerModels => ("AI answers", "Ответы ИИ"),
            Self::ContextAndInstructions => ("Context and instructions", "Контекст и инструкции"),
            Self::Privacy => ("Privacy", "Защита"),
            Self::Diagnostics => ("Diagnostics", "Диагностика"),
            Self::About => ("About and updates", "О Freely и обновления"),
        };
        crate::view::text(language, english, russian)
    }

    /// The tab caption. It stays on one line at the minimum window width.
    pub(crate) fn short_name(self, language: MeetingLanguage) -> &'static str {
        let (english, russian) = match self {
            Self::Interface => ("General", "Основные"),
            Self::SoundAndSpeech => ("Sound", "Звук"),
            Self::AnswerModels => ("AI answers", "Ответы ИИ"),
            Self::ContextAndInstructions => ("Context", "Контекст"),
            Self::Privacy => ("Privacy", "Защита"),
            Self::Diagnostics => ("Diagnostics", "Диагностика"),
            Self::About => ("About", "О Freely"),
        };
        crate::view::text(language, english, russian)
    }

    /// The same glyphs as the Actions palette and the Windows Settings tabs.
    pub(crate) fn icon(self) -> Icon {
        match self {
            Self::Interface => Icon::Settings,
            Self::SoundAndSpeech => Icon::Waveform,
            Self::AnswerModels => Icon::Hint,
            Self::ContextAndInstructions => Icon::Document,
            Self::Privacy => Icon::Shield,
            Self::Diagnostics => Icon::Pulse,
            Self::About => Icon::Info,
        }
    }

    /// The stable GPUI element id of the section's tab.
    pub(crate) fn element_id(self) -> &'static str {
        match self {
            Self::Interface => "settings-interface",
            Self::SoundAndSpeech => "settings-sound-and-speech",
            Self::AnswerModels => "settings-answer-models",
            Self::ContextAndInstructions => "settings-context-and-instructions",
            Self::Privacy => "settings-privacy",
            Self::Diagnostics => "settings-diagnostics",
            Self::About => "settings-about",
        }
    }

    /// The stable accessibility node of the section's tab.
    pub(crate) fn target(self) -> Target {
        match self {
            Self::Interface => Target::SettingsInterface,
            Self::SoundAndSpeech => Target::SettingsSoundAndSpeech,
            Self::AnswerModels => Target::SettingsAnswerModels,
            Self::ContextAndInstructions => Target::SettingsContextAndInstructions,
            Self::Privacy => Target::SettingsPrivacy,
            Self::Diagnostics => Target::SettingsDiagnostics,
            Self::About => Target::SettingsAbout,
        }
    }

    /// The position in [`Self::ALL`], which is also the Cmd+number shortcut
    /// minus one.
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|section| *section == self)
            .unwrap_or_default()
    }

    /// The section a Cmd+number shortcut opens: Cmd+1 is General.
    pub(crate) fn numbered(digit: &str) -> Option<Self> {
        let number = digit.parse::<usize>().ok()?;
        number
            .checked_sub(1)
            .and_then(|index| Self::ALL.get(index).copied())
    }

    /// The previous or next section the scope allows, without wrapping.
    pub(crate) fn neighbour(self, scope: SettingsScope, forward: bool) -> Option<Self> {
        let allowed = Self::ALL
            .into_iter()
            .filter(|section| scope.allows(*section));
        if forward {
            allowed.skip_while(|section| *section != self).nth(1)
        } else {
            allowed.take_while(|section| *section != self).last()
        }
    }
}

/// The Settings sections in order with their visible names. Other surfaces,
/// such as the Actions palette, list Settings from this function.
pub(crate) fn settings_sections(
    language: MeetingLanguage,
) -> impl Iterator<Item = (SettingsSection, &'static str)> {
    SettingsSection::ALL
        .into_iter()
        .map(move |section| (section, section.name(language)))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsScope {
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

    /// Whether a request of this scope brings an already open Settings
    /// window forward. A request from Prepare does, whatever the window's
    /// own scope: a meeting's window can outlive the meeting while its Hide
    /// for display sharing is pending, and Prepare's header tool then
    /// brings it back as Show Settings does. A request from a meeting
    /// leaves an open window where it is.
    pub(super) fn fronts_open_window(self) -> bool {
        !self.is_meeting_only()
    }

    pub(crate) fn initial_section(self) -> SettingsSection {
        match self {
            Self::Preparation => SettingsSection::Interface,
            Self::MeetingPrivacy => SettingsSection::Privacy,
            Self::MeetingAnswerLanguage => SettingsSection::AnswerModels,
        }
    }

    pub(super) fn allows(self, section: SettingsSection) -> bool {
        matches!(self, Self::Preparation) || section == self.initial_section()
    }

    /// The position of a section's tab in this scope's tab row.
    pub(crate) fn tab_position(self, section: SettingsSection) -> Option<usize> {
        SettingsSection::ALL
            .into_iter()
            .filter(|candidate| self.allows(*candidate))
            .position(|candidate| candidate == section)
    }

    pub(super) fn allows_answer_language(self, session_running: bool) -> bool {
        matches!(
            (self, session_running),
            (Self::Preparation, false) | (Self::MeetingAnswerLanguage, true)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    /// Switch the interface language. It is saved with the next meeting,
    /// like the language choice in meeting preparation.
    ChooseLanguage(WindowId, MeetingLanguage),
    /// Ask macOS for the extra global shortcuts.
    EnableShortcuts(WindowId),
    /// Pick a value for one answer option, bound to the shown saved values.
    ChooseAnswerOption(WindowId, Uuid, freely_desktop::answer_preferences::Choice),
    /// Show or fold the other ways to connect an AI.
    ToggleConnections(WindowId),
    /// Show or dismiss the inline Disconnect confirmation of a connection.
    ConfirmDisconnect(WindowId, Option<AnswerSettingsEditor>),
    /// Stop the running display-sharing recovery test.
    CancelPrivacyTest(WindowId),
    /// Read the saved meeting context again after it could not be loaded.
    ReloadContext(WindowId),
    CheckUpdates(WindowId),
    OpenReleases(WindowId),
    /// Answer the unsaved-editor question that a close or section switch raised.
    ResolveGuard(WindowId, GuardChoice),
    /// Bring this open window forward. Prepare offers it while Settings
    /// holds the choices the two share.
    Show(WindowId),
}

/// Why Settings has not closed or switched pages yet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PendingLeave {
    /// Close as soon as the running save finishes.
    CloseAfterSave,
    /// The context editor has unsaved edits. Ask before closing.
    Close,
    /// The context editor has unsaved edits. Ask before opening another
    /// section.
    Section(SettingsSection),
    /// Save was chosen. Close once the context save succeeds.
    SaveThenClose,
    /// Save was chosen. Open this section once the context save succeeds.
    SaveThenSection(SettingsSection),
}

impl PendingLeave {
    /// A question Settings is asking about the open editor.
    pub(crate) fn asks(self) -> bool {
        matches!(self, Self::Close | Self::Section(_))
    }

    /// A close or switch that waits for a save to finish.
    pub(crate) fn waits_for_save(self) -> bool {
        matches!(
            self,
            Self::CloseAfterSave | Self::SaveThenClose | Self::SaveThenSection(_)
        )
    }
}

/// What the user chose when Settings asked about an open editor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GuardChoice {
    Save,
    Discard,
    KeepEditing,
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
    /// Keep the panel where it is, or let it be moved again.
    PositionLock {
        locked: bool,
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
            | Self::Done(id)
            | Self::ChooseLanguage(id, _)
            | Self::EnableShortcuts(id)
            | Self::ChooseAnswerOption(id, _, _)
            | Self::ToggleConnections(id)
            | Self::ConfirmDisconnect(id, _)
            | Self::CancelPrivacyTest(id)
            | Self::ReloadContext(id)
            | Self::CheckUpdates(id)
            | Self::OpenReleases(id)
            | Self::ResolveGuard(id, _)
            | Self::Show(id) => id,
            Self::ChooseAnswerLanguage(control) => control.window,
            Self::ChooseNextWhisperLanguage(control) => control.window,
        }
    }
}

/// The narrowest the Settings window gets, in points. Every section tab
/// still fits at 200% text.
pub(crate) const MIN_WIDTH: f32 = 460.0;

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
                    window_min_size: Some(size(px(MIN_WIDTH), px(360.0))),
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
                        let mut surface = SettingsSurface::new(id, scope);
                        surface.tabs = SettingsSection::ALL
                            .iter()
                            .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                            .collect();
                        view.settings = Some(surface);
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
            // The title bar shows the page's own canvas instead of a grey strip.
            native.setTitlebarAppearsTransparent(true);
            crate::appearance::apply_page(&native, mtm);
            freely_platform_mac::capture_privacy::protect(&native);
            let content = native
                .contentView()
                .context("settings window has no content view")?;
            let accessibility =
                MeetingAccessibility::install(&content, native_view, mtm, send.clone());
            let changed = send.clone();
            let instructions =
                MeetingContextEditor::install(&content, native_view, mtm, move || {
                    let _ = changed.send(Message::ContextText);
                });
            let instructions_slot = instructions.slot();
            instructions.set_font_size(14.0 * f64::from(percent) / 100.0);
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
                settings.instructions_slot = Some((
                    instructions_slot,
                    cx.focus_handle().tab_index(0).tab_stop(true),
                ));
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
                        | ContextAction::FocusNote(_)
                        | ContextAction::UseNotes
                        | ContextAction::StartWithNotes
                        | ContextAction::DiscardNotes
                )
            {
                return None;
            }
            if let ContextAction::EditorTab { backwards } = action {
                let slot = view
                    .settings
                    .as_ref()
                    .and_then(|settings| settings.instructions_slot.as_ref());
                if let Some((_, field)) = slot.filter(|_| view.meeting_context.is_open()) {
                    window.focus(field);
                    crate::view::move_keyboard(backwards, window, cx);
                }
                return None;
            }
            // While Settings asks about the unsaved edits, the question is
            // the only way out of the editor: Back, Restore default and the
            // profile actions would drop the edits it asks about.
            if view.settings_question_holds(action) {
                return None;
            }
            if self.context_composing()
                && matches!(
                    action,
                    ContextAction::Close
                        | ContextAction::RestoreDefault
                        | ContextAction::Profile(..)
                        | ContextAction::ChooseProfile(..)
                        | ContextAction::OpenField(..)
                )
            {
                view.meeting_context.finish_composition_before_editing();
                cx.notify();
                return None;
            }
            // Back asks first when it would drop edits.
            let current = match view.meeting_context.profile_revision() {
                Some(revision) => {
                    ContextAction::Profile(revision, freely_desktop::profiles::Action::Close)
                }
                None => ContextAction::Close,
            };
            if action == current {
                let here = PendingLeave::Section(SettingsSection::ContextAndInstructions);
                view.guard_leave(here, self);
                cx.notify();
                return None;
            }
            let language = view.settings_language();
            if matches!(
                action,
                ContextAction::OpenProfiles
                    | ContextAction::Profile(..)
                    | ContextAction::ChooseProfile(..)
                    | ContextAction::OpenField(..)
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
            view.forget_settings_question(matches!(action, ContextAction::Open));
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

    /// Keep the window title in the interface language after a switch.
    pub(super) fn set_language(&self, language: MeetingLanguage) {
        let title = text(language, "Freely Settings", "Настройки Freely");
        self.native.setTitle(&NSString::from_str(title));
    }

    pub(super) fn set_text_size(&self, cx: &mut AsyncApp, percent: u8) -> anyhow::Result<()> {
        self.instructions
            .set_font_size(14.0 * f64::from(percent) / 100.0);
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
    fn show_meeting_instructions(
        &self,
        instructions: &str,
        label: &str,
        limit: usize,
        one_line: bool,
    ) {
        self.instructions.show(instructions, label, limit, one_line);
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
        self.instructions.focus();
    }

    fn select_meeting_instructions(&self) {
        self.instructions.focus();
        // SAFETY: The text view is alive and used on the main thread.
        unsafe { self.instructions.text.selectAll(None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_icons_match_the_palette_and_windows() {
        use freely_desktop::icons::Icon;
        assert_eq!(SettingsSection::Interface.icon(), Icon::Settings);
        assert_eq!(SettingsSection::SoundAndSpeech.icon(), Icon::Waveform);
        // Every tab has its own glyph.
        for (index, section) in SettingsSection::ALL.iter().enumerate() {
            assert!(SettingsSection::ALL[index + 1..]
                .iter()
                .all(|other| other.icon() != section.icon()));
        }
    }

    #[test]
    fn prepare_brings_back_any_open_settings_window() {
        // The header Settings tool and Show Settings ask from Prepare. A
        // meeting's window left open after the meeting (a pending Hide for
        // display sharing) comes forward too, instead of nothing happening.
        assert!(SettingsScope::Preparation.fronts_open_window());
        // A meeting's own requests never move an open window.
        assert!(!SettingsScope::MeetingPrivacy.fronts_open_window());
        assert!(!SettingsScope::MeetingAnswerLanguage.fronts_open_window());
    }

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
            SettingsSection::About,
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
            SettingsSection::About,
        ] {
            assert!(!scope.allows(section));
        }
        assert!(scope.allows_answer_language(true));
        assert!(!scope.allows_answer_language(false));
        assert!(SettingsScope::Preparation.allows_answer_language(false));
        assert!(!SettingsScope::Preparation.allows_answer_language(true));
        assert!(!SettingsScope::MeetingPrivacy.allows_answer_language(true));
    }

    #[test]
    fn sections_have_one_order_with_distinct_names_ids_and_number_keys() {
        use std::collections::HashSet;
        assert_eq!(SettingsSection::ALL[0], SettingsSection::Interface);
        assert_eq!(SettingsSection::ALL[6], SettingsSection::About);
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            let names: Vec<_> = settings_sections(language).map(|(_, name)| name).collect();
            assert_eq!(names.len(), SettingsSection::ALL.len());
            assert_eq!(names.iter().collect::<HashSet<_>>().len(), names.len());
            for section in SettingsSection::ALL {
                assert!(section.short_name(language).chars().count() <= 12);
            }
        }
        assert_eq!(
            settings_sections(MeetingLanguage::English)
                .next()
                .unwrap()
                .1,
            "General"
        );
        let ids: HashSet<_> = SettingsSection::ALL.map(SettingsSection::element_id).into();
        assert_eq!(ids.len(), SettingsSection::ALL.len());
        let targets: HashSet<_> = SettingsSection::ALL
            .map(|section| section.target().identifier())
            .into();
        assert_eq!(targets.len(), SettingsSection::ALL.len());
        for (index, section) in SettingsSection::ALL.into_iter().enumerate() {
            assert_eq!(section.index(), index);
            assert_eq!(
                SettingsSection::numbered(&(index + 1).to_string()),
                Some(section)
            );
        }
        assert_eq!(SettingsSection::numbered("0"), None);
        assert_eq!(SettingsSection::numbered("8"), None);
    }

    #[test]
    fn arrow_navigation_stops_at_the_ends_and_skips_sections_outside_the_scope() {
        let full = SettingsScope::Preparation;
        assert_eq!(SettingsSection::Interface.neighbour(full, false), None);
        assert_eq!(
            SettingsSection::Interface.neighbour(full, true),
            Some(SettingsSection::SoundAndSpeech)
        );
        assert_eq!(
            SettingsSection::Diagnostics.neighbour(full, true),
            Some(SettingsSection::About)
        );
        assert_eq!(SettingsSection::About.neighbour(full, true), None);
        let privacy = SettingsScope::MeetingPrivacy;
        assert_eq!(SettingsSection::Privacy.neighbour(privacy, true), None);
        assert_eq!(SettingsSection::Privacy.neighbour(privacy, false), None);
    }

    #[test]
    fn a_tab_position_counts_only_the_tabs_its_scope_shows() {
        for section in SettingsSection::ALL {
            assert_eq!(
                SettingsScope::Preparation.tab_position(section),
                Some(section.index())
            );
        }
        let privacy = SettingsScope::MeetingPrivacy;
        assert_eq!(privacy.tab_position(SettingsSection::Privacy), Some(0));
        assert_eq!(privacy.tab_position(SettingsSection::About), None);
    }
}
