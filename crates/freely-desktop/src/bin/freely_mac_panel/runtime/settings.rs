//! Settings shares the primary PanelView. Only the runtime owns the native
//! SettingsWindow. Closing or replacing it invalidates its queued controls.

use super::{publish, publish_if_some, PanelRuntime};
use crate::appearance::DEFAULT_REM;
use crate::model::ModelPreparation;
use crate::native::{InstructionsHost, NativePanel};
use crate::settings_window::{
    GuardChoice, InterfaceChange, PendingLeave, SettingsControl, SettingsScope, SettingsSection,
    SettingsWindow, SharingPreparation,
};
use crate::view::answer_models_settings::{AnswerLanguageControl, SavedOptions};
use crate::view::cloud_speech_ui::Action as CloudSpeechAction;
use crate::view::meeting_context::{Action as MeetingContextAction, LeaveSave};
use crate::view::whisper_language::WhisperLanguageControl;
use crate::view::PanelView;
use crate::Message;
use anyhow::ensure;
use freely_mac_host::protocol::{
    DisplayShareRecovery, HintShortcutError, HintShortcutState, LanguageSaveError,
    MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage, PanelEvent,
    PanelOpacityError, ShellAction, TextSizeError, ToggleShortcutState, WhisperLanguage,
};
use freely_storage::{DesktopLocalSpeechModel, PreferencesError};
use gpui::{px, AsyncApp, WindowId};
use objc2_app_kit::NSTextInputClient;
use uuid::Uuid;

impl PanelRuntime {
    pub(super) fn visible_settings(&self, id: WindowId) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|window| window.id() == id && window.is_visible())
    }

    pub(super) fn open_settings(
        &mut self,
        cx: &mut AsyncApp,
        scope: SettingsScope,
        section: Option<SettingsSection>,
    ) -> anyhow::Result<()> {
        if !self.desktop || self.hidden || scope.is_meeting_only() != self.session_running(cx)? {
            return Ok(());
        }
        if self.settings.is_some() {
            // Also a meeting's window that outlived the meeting while its
            // Hide for display sharing is pending, as Show Settings does.
            if scope.fronts_open_window() {
                self.front_settings(cx)?;
            }
            return Ok(());
        }
        if !self.panel.window.isVisible()
            || (scope.is_meeting_only() && self.panel.question.editor.hasMarkedText())
        {
            return Ok(());
        }
        match SettingsWindow::open(self.window, scope, cx, self.mtm, &self.send) {
            Ok(Some(opened)) => {
                // A shortcut or the status item can open Settings before
                // mouse-up. Retire the guides and save the still-visible frame.
                self.panel.cancel_drag();
                self.end_drag()?;
                let id = opened.id();
                self.settings = Some(opened);
                self.make_room_for_settings(cx, scope)?;
                if let Some(section) =
                    section.filter(|section| *section != SettingsSection::Interface)
                {
                    self.select_section(cx, id, section)?;
                }
            }
            Ok(None) => {}
            Err(_) => self.window.update(cx, |view, _, cx| {
                view.settings = None;
                view.settings_error = true;
                cx.notify();
            })?,
        }
        Ok(())
    }

    /// A floating panel would cover a normal Settings window, so it leaves
    /// the screen until Settings closes. A call goes on meanwhile: its panel
    /// becomes the strip, with its state, its answers and Pause in reach.
    fn make_room_for_settings(
        &mut self,
        cx: &mut AsyncApp,
        scope: SettingsScope,
    ) -> anyhow::Result<()> {
        if scope.is_meeting_only() {
            let is_strip = |view: &PanelView, _: &gpui::App| view.compact_meeting;
            let before = self.window.read_with(cx, is_strip)?;
            self.set_compact(cx, true)?;
            if self.window.read_with(cx, is_strip)? {
                self.folded_for_settings = !before;
                return Ok(());
            }
        }
        self.panel.window.orderOut(None);
        Ok(())
    }

    /// Gives a call its full panel back once Settings is gone, unless the
    /// person chose another size meanwhile.
    pub(super) fn unfold_after_settings(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        if std::mem::take(&mut self.folded_for_settings) {
            self.set_compact(cx, false)?;
        }
        Ok(())
    }

    /// Closes the Settings window of a call, so the full panel can take its
    /// place, and says which app had the keyboard before. `None` while
    /// Settings waits for the host to hide both windows.
    pub(super) fn leave_meeting_settings(
        &mut self,
        cx: &mut AsyncApp,
    ) -> anyhow::Result<Option<Option<i32>>> {
        let Some(opened) = &self.settings else {
            return Ok(None);
        };
        if opened.scope() == SettingsScope::MeetingPrivacy && !self.can_close_settings(cx)? {
            return Ok(None);
        }
        // A pending answer-language save stays bound to its request.
        let previous = opened.previous_frontmost();
        self.close_settings(cx)?;
        Ok(Some(previous))
    }

    /// ⌘, opens Settings, and in a meeting the part that a meeting allows.
    /// The strip opens into the panel first, as it does for Actions.
    pub(super) fn settings_shortcut(
        &mut self,
        cx: &mut AsyncApp,
        running: bool,
    ) -> anyhow::Result<()> {
        if !running {
            let general = SettingsSection::Interface;
            self.window
                .update(cx, |view, _, _| view.settings_retry = Some(general))?;
            return self.open_settings(cx, SettingsScope::Preparation, Some(general));
        }
        if self.desktop && self.settings.is_none() && self.panel.window.isVisible() {
            self.set_compact(cx, false)?;
        }
        self.open_settings(cx, SettingsScope::MeetingPrivacy, None)
    }

    /// Brings the open Settings window forward and makes room for it, as when
    /// Settings opens.
    fn front_settings(&mut self, cx: &mut AsyncApp) -> anyhow::Result<()> {
        let Some(opened) = &mut self.settings else {
            return Ok(());
        };
        let scope = opened.scope();
        opened.focus(cx)?;
        self.panel.cancel_drag();
        self.end_drag()?;
        self.make_room_for_settings(cx, scope)
    }

    pub(super) fn dismiss_settings(
        &mut self,
        cx: &mut AsyncApp,
        id: WindowId,
    ) -> anyhow::Result<()> {
        if self.hidden
            || !self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.id() == id)
        {
            return Ok(());
        }
        // An open context editor with unsaved edits asks first. A close
        // during a save is remembered and finishes when the save does.
        let host = self.settings.as_ref();
        let waiting = self.window.update(cx, |view, _, cx| {
            // A save chosen from the leave question is running: close when
            // it succeeds instead of asking again.
            if let Some(settings) = view.settings.as_mut().filter(|settings| {
                matches!(
                    settings.leave,
                    Some(PendingLeave::SaveThenClose | PendingLeave::SaveThenSection(_))
                )
            }) {
                settings.leave = Some(PendingLeave::SaveThenClose);
                cx.notify();
                return true;
            }
            if host.is_some_and(|host| view.guard_leave(PendingLeave::Close, host)) {
                cx.notify();
                return true;
            }
            // Any earlier question is answered: the editor is closed. A
            // pending Hide for display sharing still refuses the close.
            let saving = view.settings_saving();
            if let Some(settings) = view.settings.as_mut() {
                let leave = (saving && settings.sharing != SharingPreparation::Pending)
                    .then_some(PendingLeave::CloseAfterSave);
                if settings.leave != leave {
                    settings.leave = leave;
                    cx.notify();
                }
            }
            saving
        })?;
        if !waiting && self.can_close_settings(cx)? && self.close_settings(cx)? {
            self.unfold_after_settings(cx)?;
            self.panel.show()?;
        }
        Ok(())
    }

    /// Finish a close that waited for a save. A failed save keeps Settings
    /// open so its error stays readable.
    fn close_after_save(&mut self, cx: &mut AsyncApp, saved: bool) -> anyhow::Result<()> {
        let Some(id) = self.settings.as_ref().map(SettingsWindow::id) else {
            return Ok(());
        };
        let close = self.window.update(cx, |view, _, cx| {
            let Some(settings) = view
                .settings
                .as_mut()
                .filter(|settings| settings.leave == Some(PendingLeave::CloseAfterSave))
            else {
                return false;
            };
            if !saved {
                settings.leave = None;
                cx.notify();
                return false;
            }
            if view.settings_saving() {
                return false;
            }
            if let Some(settings) = &mut view.settings {
                settings.leave = None;
            }
            true
        })?;
        if close {
            self.dismiss_settings(cx, id)?;
        }
        Ok(())
    }

    pub(super) fn can_close_settings(&self, cx: &mut AsyncApp) -> anyhow::Result<bool> {
        self.window.update(cx, |view, _, cx| {
            if self
                .settings
                .as_ref()
                .is_some_and(SettingsWindow::context_composing)
            {
                view.meeting_context.finish_composition_before_editing();
                cx.notify();
                return false;
            }
            view.can_close_settings()
        })
    }

    pub(super) fn retire_meeting_settings(&mut self, cx: &mut AsyncApp) -> anyhow::Result<bool> {
        let Some(opened) = self
            .settings
            .as_ref()
            .filter(|opened| opened.scope().is_meeting_only())
        else {
            return Ok(false);
        };
        let id = opened.id();
        // The host still owns a pending Hide for full-display sharing.
        // Its Hide command closes both windows, or its rejection lets us show the primary panel.
        let can_retire = self.window.read_with(cx, |view, _| {
            view.settings.as_ref().is_some_and(|surface| {
                surface.id == id && surface.sharing != SharingPreparation::Pending
            })
        })?;
        Ok(can_retire && self.close_settings(cx)?)
    }

    pub(super) fn close_settings(&mut self, cx: &mut AsyncApp) -> anyhow::Result<bool> {
        if let Some(settings) = self.settings.take() {
            ensure!(
                self.export_dialog.cancel(),
                "the settings save sheet remained visible"
            );
            settings.close(cx)?;
            // Settings asks people to close it and choose Refresh settings,
            // so the panel offers that again even if it was dismissed.
            self.window.update(cx, |view, _, cx| {
                if view.reload_dismissed {
                    view.reload_dismissed = false;
                    cx.notify();
                }
            })?;
            // ParentClosed can race cancellation. Always close the native window first.
            let _ = publish(&PanelEvent::TestDisplayShareRecovery {
                revision: self.revision,
                enabled: false,
            });
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn reveal(&mut self, cx: &mut AsyncApp, revision: u64) -> anyhow::Result<()> {
        if revision == self.revision && (self.settings.is_none() || self.can_close_settings(cx)?) {
            self.close_settings(cx)?;
            self.unfold_after_settings(cx)?;
            self.panel.show()?;
        }
        Ok(())
    }

    pub(super) fn settings_control(
        &mut self,
        cx: &mut AsyncApp,
        control: SettingsControl,
    ) -> anyhow::Result<()> {
        use SettingsControl::*;
        let id = control.window_id();
        if !self.visible_settings(id) {
            return Ok(());
        }
        match control {
            Select(_, section) => self.select_section(cx, id, section)?,
            ChooseLanguage(_, language) => {
                let changed = self.window.update(cx, |view, _, cx| {
                    let changed = view.choose_interface_language(id, language);
                    if changed {
                        cx.notify();
                    }
                    changed
                })?;
                if changed {
                    if let Some(settings) = &self.settings {
                        settings.set_language(language);
                    }
                    let _ = self.send.send(Message::IdleMenuLanguageChanged(language));
                }
            }
            EnableShortcuts(_) => {
                if self
                    .window
                    .read_with(cx, |view, _| view.interface_visible())?
                {
                    publish(&PanelEvent::Action(ShellAction::EnableShortcuts))?;
                }
            }
            ChooseAnswerOption(_, revision, choice) => self.window.update(cx, |view, _, cx| {
                if !view.can_edit_answer_models(id) {
                    return;
                }
                let Some(settings) = &mut view.settings else {
                    return;
                };
                if let Some(saved) = settings
                    .answer_options
                    .as_ref()
                    .filter(|saved| saved.revision == revision && saved.allows_choice(choice))
                {
                    settings.answer_options = saved.choose(choice);
                    settings.answer_options_failed = settings.answer_options.is_none();
                    cx.notify();
                }
            })?,
            ToggleConnections(_) => self.window.update(cx, |view, _, cx| {
                if let Some(settings) = &mut view.settings {
                    settings.more_connections = !settings.more_connections;
                    cx.notify();
                }
            })?,
            ConfirmDisconnect(_, editor) => self.window.update(cx, |view, _, cx| {
                // Cancel always works; asking again needs the same checks as
                // opening the editor, against the connection in use now.
                let allowed = match editor {
                    None => view.settings.as_ref().is_some_and(|settings| {
                        settings.section == SettingsSection::AnswerModels
                            && settings.disconnect.is_some()
                    }),
                    Some(editor) => {
                        view.can_edit_answer_models(id) && view.answer_route_is_active(editor)
                    }
                };
                if let Some(settings) = view.settings.as_mut().filter(|_| allowed) {
                    settings.disconnect = editor;
                    cx.notify();
                }
            })?,
            CancelPrivacyTest(_) => {
                let cancelled = self.window.update(cx, |view, _, cx| {
                    let visible = view.settings.as_ref().is_some_and(|settings| {
                        settings.section == SettingsSection::Privacy
                            && settings.sharing != SharingPreparation::Pending
                    });
                    if !visible || !view.display_share_recovery.checking {
                        return false;
                    }
                    view.display_share_recovery.checking = false;
                    view.display_share_recovery.unlock_tested = false;
                    view.display_share_recovery.show_tested = false;
                    cx.notify();
                    true
                })?;
                if cancelled {
                    publish(&PanelEvent::TestDisplayShareRecovery {
                        revision: self.revision,
                        enabled: false,
                    })?;
                }
            }
            ReloadContext(_) => {
                if let Some(host) = &self.settings {
                    self.window.update(cx, |view, _, cx| {
                        if !view.session_running
                            && view.settings.as_ref().is_some_and(|settings| {
                                settings.section == SettingsSection::ContextAndInstructions
                            })
                        {
                            view.reload_meeting_context(host);
                            cx.notify();
                        }
                    })?;
                }
            }
            CheckUpdates(_) => {
                if self.window.read_with(cx, |view, _| {
                    !view.session_running
                        && view
                            .settings
                            .as_ref()
                            .is_some_and(|settings| settings.section == SettingsSection::About)
                })? {
                    let _ = self.send.send(Message::CheckUpdates);
                }
            }
            OpenReleases(_) => {
                if self.window.read_with(cx, |view, _| {
                    view.settings
                        .as_ref()
                        .is_some_and(|settings| settings.section == SettingsSection::About)
                })? {
                    cx.update(|cx| cx.open_url(freely_desktop::updates::RELEASES_URL))?;
                }
            }
            ResolveGuard(_, choice) => self.resolve_guard(cx, id, choice)?,
            // Prepare's Show Settings, while this window holds its choices.
            Show(_) => {
                if self
                    .window
                    .read_with(cx, |view, _| view.settings_hold_setup())?
                {
                    self.front_settings(cx)?;
                }
            }
            // Done sits in the footer of every section. It closes the
            // window as its close button does, asking first about an
            // editor with unsaved edits.
            Done(_) => self.dismiss_settings(cx, id)?,
            Interface(_, InterfaceChange::PositionLock { locked }) => {
                let begun = self.window.update(cx, |view, _, cx| {
                    let begun = view.begin_position_lock(id, locked);
                    if begun {
                        cx.notify();
                    }
                    begun
                })?;
                if begun {
                    self.save_position_lock(locked)?;
                }
            }
            Interface(_, change) => {
                let event = self.window.update(cx, |view, _, cx| {
                    let event = view.edit_interface(id, change);
                    if event.is_some() {
                        cx.notify();
                    }
                    event
                })?;
                publish_if_some(event)?;
            }
            RefreshSpeechSources(_) => {
                self.window.update(cx, |view, _, cx| {
                    if view.settings.as_ref().is_some_and(|settings| {
                        settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                    }) {
                        if let Some(prep) = &mut view.preparation {
                            prep.refresh_sources();
                            cx.notify();
                        }
                    }
                })?;
            }
            ConfigureCloudSpeech(_) => {
                let previous = self.settings_frontmost();
                if self.window.read_with(cx, |view, _| {
                    view.can_close_settings()
                        && !view.session_running
                        && view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                        })
                })? && self.close_settings(cx)?
                {
                    self.open_editor_for_settings(
                        cx,
                        previous,
                        SettingsSection::SoundAndSpeech,
                        Message::CloudSpeech(CloudSpeechAction::Open),
                    )?;
                }
            }
            OpenAnswerEditor(_, editor) => {
                let previous = self.settings_frontmost();
                if self
                    .window
                    .read_with(cx, |view, _| view.can_edit_answer_models(id))?
                    && self.close_settings(cx)?
                {
                    self.open_editor_for_settings(
                        cx,
                        previous,
                        SettingsSection::AnswerModels,
                        editor.open(),
                    )?;
                }
            }
            EditAnswerOption(_, revision, action) => self.window.update(cx, |view, _, cx| {
                if !view.can_edit_answer_models(id) {
                    return;
                }
                let Some(settings) = &mut view.settings else {
                    return;
                };
                if let Some(saved) = settings
                    .answer_options
                    .as_ref()
                    .filter(|saved| saved.revision == revision)
                {
                    settings.answer_options = saved.edit(action);
                    settings.answer_options_failed = settings.answer_options.is_none();
                    cx.notify();
                }
            })?,
            ChooseAnswerLanguage(choice) => self.answer_language(cx, choice)?,
            ChooseNextWhisperLanguage(choice) => self.whisper_language(cx, choice)?,
            ChooseSpeechLanguage(_, language) => self.setup_language(cx, id, language)?,
            TestPrivacyRecovery(_) | EnablePrivacyRecovery(_) => {
                let enable = matches!(control, EnablePrivacyRecovery(_));
                let allowed = self.window.read_with(cx, |view, _| {
                    (!enable || view.display_share_recovery.checking)
                        && view.settings.as_ref().is_some_and(|settings| {
                            settings.id == id
                                && settings.section == SettingsSection::Privacy
                                && settings.sharing != SharingPreparation::Pending
                        })
                })?;
                if allowed {
                    publish(&if enable {
                        PanelEvent::EnableDisplayShareRecovery {
                            revision: self.revision,
                        }
                    } else {
                        PanelEvent::TestDisplayShareRecovery {
                            revision: self.revision,
                            enabled: true,
                        }
                    })?;
                }
            }
            HideForSharing(_) => self.prepare_sharing(cx, id)?,
        }
        Ok(())
    }

    /// The app that was in front before Settings, to return to later.
    fn settings_frontmost(&self) -> Option<i32> {
        self.settings
            .as_ref()
            .and_then(SettingsWindow::previous_frontmost)
    }

    /// Opens a setup editor in the panel for the Settings window, which has
    /// just closed, and records that Settings opened it: its Back reads
    /// Back to Settings and opens `section` again. The panel takes the
    /// keyboard from Settings, so Tab and Escape work in every editor. The
    /// editor opens through its usual message and checks; an editor that
    /// did not open records nothing.
    fn open_editor_for_settings(
        &mut self,
        cx: &mut AsyncApp,
        previous: Option<i32>,
        section: SettingsSection,
        open: Message,
    ) -> anyhow::Result<()> {
        self.panel.show()?;
        self.panel.focus_after_settings_handoff(previous);
        // An editor's message always lets the runtime continue.
        self.dispatch(cx, open)?;
        self.window.update(cx, |view, _, cx| {
            if view.opened_from_settings(section) {
                cx.notify();
            }
        })
    }

    fn resolve_guard(
        &mut self,
        cx: &mut AsyncApp,
        id: WindowId,
        choice: GuardChoice,
    ) -> anyhow::Result<()> {
        let Some(host) = self.settings.as_ref() else {
            return Ok(());
        };
        // An open import sheet keeps the editor until the sheet is answered.
        let sheet = host
            .native_window()
            .attachedSheet()
            .is_some_and(|sheet| sheet.isVisible());
        let (leave, event) = self
            .window
            .update(cx, |view, _, cx| {
                let settings = view
                    .settings
                    .as_mut()
                    .filter(|settings| settings.id == id)?;
                let leave = settings.leave.filter(|leave| leave.asks())?;
                if choice != GuardChoice::KeepEditing && sheet {
                    return None;
                }
                if choice == GuardChoice::KeepEditing {
                    settings.leave = None;
                    cx.notify();
                    return None;
                }
                if host.context_composing() {
                    // The question stays until the text is committed, so
                    // the next press carries out the choice.
                    view.meeting_context.finish_composition_before_editing();
                    cx.notify();
                    return None;
                }
                if let Some(settings) = view.settings.as_mut() {
                    settings.leave = None;
                }
                cx.notify();
                if choice == GuardChoice::Discard {
                    view.meeting_context.close(host);
                    return Some((Some(leave), None));
                }
                // Save: a profile saves at once, a preset save goes to the host
                // and the close or switch waits for its result.
                let language = view.settings_language();
                match view.meeting_context.save_before_leaving(host, language) {
                    LeaveSave::Done => Some((Some(leave), None)),
                    LeaveSave::Sent(event) => {
                        if let Some(settings) = view.settings.as_mut() {
                            settings.leave = Some(match leave {
                                PendingLeave::Section(section) => {
                                    PendingLeave::SaveThenSection(section)
                                }
                                _ => PendingLeave::SaveThenClose,
                            });
                        }
                        Some((None, Some(event)))
                    }
                    LeaveSave::Stay => None,
                }
            })?
            .unwrap_or_default();
        if let Some(event) = event {
            publish(&event)?;
        }
        self.leave_settings_page(cx, id, leave)
    }

    /// Carry out a close or section switch that an answered question or a
    /// finished save released.
    fn leave_settings_page(
        &mut self,
        cx: &mut AsyncApp,
        id: WindowId,
        leave: Option<PendingLeave>,
    ) -> anyhow::Result<()> {
        match leave {
            Some(PendingLeave::Close | PendingLeave::SaveThenClose) => {
                self.dismiss_settings(cx, id)
            }
            Some(PendingLeave::Section(section) | PendingLeave::SaveThenSection(section)) => {
                self.select_section(cx, id, section)
            }
            Some(PendingLeave::CloseAfterSave) | None => Ok(()),
        }
    }

    fn select_section(
        &mut self,
        cx: &mut AsyncApp,
        id: WindowId,
        section: SettingsSection,
    ) -> anyhow::Result<()> {
        let host = self.settings.as_ref();
        let (leave_privacy, check_model) = self.window.update(cx, |view, _, cx| {
            if !view.can_press_settings_tabs()
                || !view
                    .settings
                    .as_ref()
                    .is_some_and(|settings| settings.id == id && settings.scope.allows(section))
            {
                return (false, false);
            }
            if view
                .settings
                .as_ref()
                .is_some_and(|settings| settings.section != section)
                && host.is_some_and(|host| view.guard_leave(PendingLeave::Section(section), host))
            {
                cx.notify();
                return (false, false);
            }
            if !view.can_navigate_settings() {
                return (false, false);
            }
            let answer_options =
                if section == SettingsSection::AnswerModels && !view.session_running {
                    SavedOptions::load(&view.answer_route_selection())
                } else {
                    None
                };
            let Some(settings) = &mut view.settings else {
                return (false, false);
            };
            let leave_privacy =
                settings.section == SettingsSection::Privacy && section != SettingsSection::Privacy;
            let section_changed = settings.section != section;
            settings.section = section;
            if let Some(position) = settings.scope.tab_position(section) {
                settings.tabs_scroll.scroll_to_item(position);
            }
            settings.answer_options_failed =
                section == SettingsSection::AnswerModels && answer_options.is_none();
            settings.answer_options = answer_options;
            settings.disconnect = None;
            settings.leave = None;
            if section_changed {
                view.renew_model_controls();
                view.answer_language.renew_controls();
            }
            if leave_privacy {
                view.display_share_recovery.checking = false;
                view.display_share_recovery.unlock_tested = false;
                view.display_share_recovery.show_tested = false;
            }
            let check_model = if section == SettingsSection::SoundAndSpeech {
                let local = view.cloud_speech.saved.is_none();
                view.preparation.as_mut().is_some_and(|prep| {
                    prep.refresh_sources();
                    local
                        && ModelPreparation::needs_settings_check(
                            prep.model.as_ref(),
                            section_changed,
                        )
                })
            } else {
                false
            };
            cx.notify();
            (leave_privacy, check_model)
        })?;
        if leave_privacy {
            publish(&PanelEvent::TestDisplayShareRecovery {
                revision: self.revision,
                enabled: false,
            })?;
        }
        if check_model {
            self.reload_local_model(cx)?;
        }
        Ok(())
    }

    pub(super) fn answer_language(
        &self,
        cx: &mut AsyncApp,
        control: AnswerLanguageControl,
    ) -> anyhow::Result<()> {
        let request = self.window.update(cx, |view, _, cx| {
            if view.answer_language_control(control.window, control.selected) != Some(control) {
                return None;
            }
            let (request_id, expected) = view.answer_language.begin(control)?;
            let session_id = view
                .session
                .active_session_id()
                .filter(|_| view.session_running)
                .map(str::to_owned);
            cx.notify();
            Some((request_id, expected, session_id))
        })?;
        if let Some((request_id, expected, session_id)) = request {
            publish(&PanelEvent::SetAnswerLanguage {
                revision: self.revision,
                request_id,
                session_id,
                expected,
                selected: control.selected,
            })?;
        }
        Ok(())
    }

    pub(super) fn whisper_language(
        &self,
        cx: &mut AsyncApp,
        control: WhisperLanguageControl,
    ) -> anyhow::Result<()> {
        let event = self.window.update(cx, |view, _, cx| {
            if view.next_whisper_language_control(control.window, control.selected) != Some(control)
            {
                return None;
            }
            let session_id = view.session.active_session_id()?.to_owned();
            let prep = view.preparation.as_mut()?;
            let DesktopLocalSpeechModel::Whisper { model_id } = &prep.local_speech else {
                return None;
            };
            let expected_model = model_id.clone();
            let expected_language = prep.choices.speech_language.clone()?;
            let request_id = prep
                .next_whisper_language
                .begin(control, &expected_language)?;
            cx.notify();
            Some(PanelEvent::SetWhisperLanguage {
                revision: self.revision,
                request_id,
                session_id,
                expected_model,
                expected_language,
                selected: control.selected,
            })
        })?;
        publish_if_some(event)?;
        Ok(())
    }

    pub(super) fn setup_language(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        language: WhisperLanguage,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            if view.session_running
                || !view
                    .preparation
                    .as_ref()
                    .is_some_and(|prep| view.asks_speech_language(prep))
                || !view.settings.as_ref().is_some_and(|settings| {
                    settings.id == id && settings.section == SettingsSection::SoundAndSpeech
                })
            {
                return;
            }
            if let Some(prep) = view
                .preparation
                .as_mut()
                .filter(|prep| !prep.local_speech_busy())
            {
                prep.set_speech_language(language);
                cx.notify();
            }
        })?;
        Ok(())
    }

    pub(super) fn prepare_sharing(&self, cx: &mut AsyncApp, id: WindowId) -> anyhow::Result<()> {
        let accepted = self.window.update(cx, |view, _, cx| {
            if !view.can_prepare_display_share() {
                return false;
            }
            let Some(settings) = view.settings.as_mut().filter(|settings| {
                settings.id == id
                    && settings.section == SettingsSection::Privacy
                    && settings.sharing != SharingPreparation::Pending
            }) else {
                return false;
            };
            settings.sharing = SharingPreparation::Pending;
            cx.notify();
            true
        })?;
        if accepted {
            publish(&PanelEvent::PrepareDisplayShare {
                revision: self.revision,
            })?;
        }
        Ok(())
    }

    pub(super) fn recovery_status(
        &self,
        cx: &mut AsyncApp,
        revision: u64,
        status: DisplayShareRecovery,
    ) -> anyhow::Result<()> {
        if revision != self.revision {
            return Ok(());
        }
        self.window.update(cx, |view, _, cx| {
            view.display_share_recovery = status;
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn recovery_failed(
        &mut self,
        cx: &mut AsyncApp,
        revision: u64,
    ) -> anyhow::Result<()> {
        if revision != self.revision {
            return Ok(());
        }
        let rejected = self.window.update(cx, |view, _, cx| {
            if let Some(settings) = &mut view.settings {
                if settings.sharing == SharingPreparation::Pending {
                    settings.sharing = SharingPreparation::Failed;
                    cx.notify();
                    return true;
                }
            }
            false
        })?;
        if rejected && !self.session_running(cx)? && self.retire_meeting_settings(cx)? {
            self.panel.show()?;
        }
        Ok(())
    }

    pub(super) fn opacity_saved(
        &mut self,
        cx: &mut AsyncApp,
        result: Result<f64, PanelOpacityError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.panel_opacity.saving = false;
            view.panel_opacity.error = result.err();
            if let Ok(opacity) = result {
                view.panel_opacity.saved = Some(opacity);
            }
            cx.notify();
        })?;
        self.refresh_appearance(cx)?;
        // A close that waited for this save finishes now; a failure keeps
        // Settings open so its message stays readable.
        self.close_after_save(cx, result.is_ok())
    }

    pub(super) fn text_size_saved(
        &mut self,
        cx: &mut AsyncApp,
        result: Result<u8, TextSizeError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, window, cx| {
            view.text_size.saving = false;
            view.text_size.error = result.err();
            if let Ok(percent) = result {
                view.text_size.saved = percent;
                apply_text_size(window, &self.panel, percent);
            }
            cx.notify();
        })?;
        if let (Some(settings), Ok(percent)) = (&self.settings, result) {
            settings.set_text_size(cx, percent)?;
        }
        self.close_after_save(cx, result.is_ok())
    }

    pub(super) fn hint_status(
        &self,
        cx: &mut AsyncApp,
        status: HintShortcutState,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.hint_shortcut.state = Some(status);
            cx.notify();
        })?;
        Ok(())
    }

    /// The host registered, lost or rebound the show-or-hide shortcut. The
    /// menu bar, Welcome and Settings say what the keys do now.
    pub(super) fn toggle_status(
        &mut self,
        cx: &mut AsyncApp,
        status: ToggleShortcutState,
        running: bool,
    ) -> anyhow::Result<()> {
        if self.toggle_shortcut == Some(status) {
            return Ok(());
        }
        self.toggle_shortcut = Some(status);
        let language = self.window.update(cx, |view, _, cx| {
            view.hint_shortcut.toggle = Some(status);
            cx.notify();
            view.settings_language()
        })?;
        self.refresh_menu(language, running);
        Ok(())
    }

    pub(super) fn hint_saved(
        &mut self,
        cx: &mut AsyncApp,
        result: Result<(), HintShortcutError>,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.hint_shortcut.saving = false;
            view.hint_shortcut.error = result.err();
            cx.notify();
        })?;
        self.close_after_save(cx, result.is_ok())
    }

    pub(super) fn answer_language_saved(
        &mut self,
        cx: &mut AsyncApp,
        request_id: u64,
        result: Result<MeetingLanguage, LanguageSaveError>,
    ) -> anyhow::Result<()> {
        let finished = self.window.update(cx, |view, _, cx| {
            let finished = view.answer_language.finish(request_id, result);
            if finished {
                cx.notify();
            }
            finished
        })?;
        if finished {
            self.close_after_save(cx, result.is_ok())?;
        }
        Ok(())
    }

    pub(super) fn whisper_language_saved(
        &mut self,
        cx: &mut AsyncApp,
        request_id: u64,
        result: Result<WhisperLanguage, LanguageSaveError>,
    ) -> anyhow::Result<()> {
        let saved = result.is_ok();
        let finished = self.window.update(cx, |view, _, cx| {
            let finished = view.preparation.as_mut().is_some_and(|prep| {
                prep.next_whisper_language.finish(
                    request_id,
                    result,
                    &mut prep.choices.speech_language,
                )
            });
            if finished {
                cx.notify();
            }
            finished
        })?;
        if finished {
            self.close_after_save(cx, saved)?;
        }
        Ok(())
    }

    pub(super) fn settings_context(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        action: MeetingContextAction,
        running: bool,
    ) -> anyhow::Result<()> {
        if running {
            return Ok(());
        }
        if let Some(settings) = &self.settings {
            if let Some(event) = settings.context_action(cx, id, action)? {
                publish(&event)?;
            }
        }
        Ok(())
    }

    pub(super) fn profile_imported(
        &self,
        cx: &mut AsyncApp,
        id: WindowId,
        revision: Uuid,
        result: Result<Option<String>, PreferencesError>,
        running: bool,
    ) -> anyhow::Result<()> {
        if let Some(settings) = self
            .settings
            .as_ref()
            .filter(|settings| !running && settings.id() == id)
        {
            settings.profile_imported(cx, revision, result)?;
        }
        Ok(())
    }

    pub(super) fn meeting_context(
        &self,
        cx: &mut AsyncApp,
        action: MeetingContextAction,
        running: bool,
    ) -> anyhow::Result<()> {
        if running || self.settings.is_some() {
            return Ok(());
        }
        self.window.update(cx, |view, window, cx| {
            if matches!(action, MeetingContextAction::OpenNotes)
                && !(self.panel.window.isVisible() && view.can_open_setup_editor())
            {
                return;
            }
            let Some(prep) = &view.preparation else {
                return;
            };
            let language = prep.choices.interface_language;
            if let MeetingContextAction::EditorTab { backwards } = action {
                view.meeting_context.tab_from_field(backwards, window, cx);
                return;
            }
            view.meeting_context
                .notes_action(action, &self.panel, language);
            // Start checks everything once more, with the notes in place.
            if matches!(action, MeetingContextAction::StartWithNotes)
                && !view.meeting_context.notes_open()
            {
                let _ = self.send.send(Message::RequestStartPrepared);
            }
            cx.notify();
        })
    }

    pub(super) fn context_saved(
        &mut self,
        cx: &mut AsyncApp,
        result: Result<MeetingContextSettings, MeetingContextSaveFailure>,
    ) -> anyhow::Result<()> {
        let id = self.settings.as_ref().map(SettingsWindow::id);
        let leave = self.window.update(cx, |view, _, cx| {
            let owner = self
                .settings
                .as_ref()
                .map(|settings| settings as &dyn InstructionsHost);
            view.meeting_context.saved(result, owner);
            cx.notify();
            // A question about edits that are now saved no longer applies.
            if view.meeting_context.just_saved() {
                if let Some(settings) = view
                    .settings
                    .as_mut()
                    .filter(|settings| settings.leave.is_some_and(PendingLeave::asks))
                {
                    settings.leave = None;
                }
            }
            // Save was chosen when leaving: go on only if it succeeded. A
            // failure keeps the editor and its error on screen.
            let settings = view.settings.as_mut()?;
            let leave = settings
                .leave
                .filter(|leave| leave.waits_for_save() && *leave != PendingLeave::CloseAfterSave)?;
            settings.leave = None;
            if !view.meeting_context.just_saved() {
                return None;
            }
            view.meeting_context.close(owner?);
            Some(leave)
        })?;
        match id {
            Some(id) => self.leave_settings_page(cx, id, leave),
            None => Ok(()),
        }
    }
}

pub(super) fn apply_text_size(window: &mut gpui::Window, panel: &NativePanel, percent: u8) {
    let scale = f32::from(percent) / 100.0;
    window.set_rem_size(px(DEFAULT_REM * scale));
    panel.set_text_scale(f64::from(scale));
    window.refresh();
}
