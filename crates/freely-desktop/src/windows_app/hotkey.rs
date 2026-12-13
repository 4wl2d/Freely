use super::session::Meeting;
use super::{Desktop, SetupWindow};
use freely_core::SessionPhase;
use freely_storage::{
    DesktopSettings, HotkeyAction, ShortcutBinding, ShortcutChord, ShortcutKey, ShortcutModifiers,
};
use gpui::{Context, Window};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{mpsc, Arc, Weak};
use std::thread::{self, JoinHandle};
use tokio::sync::mpsc::{channel, Receiver};
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    VIRTUAL_KEY, VK_F1, VK_F10, VK_F11, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9,
    VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MsgWaitForMultipleObjectsEx, PeekMessageW, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_POSTMESSAGE,
    WM_HOTKEY, WM_QUIT,
};

const HINT_ID: i32 = 1;
const DEFAULT_HINT: ShortcutChord =
    ShortcutChord::from_key(ShortcutKey::Return, ShortcutModifiers::CONTROL);
const CTRL_SHIFT: ShortcutModifiers = ShortcutModifiers::CONTROL.union(ShortcutModifiers::SHIFT);
const ALTERNATES: [(ShortcutKey, VIRTUAL_KEY); 12] = [
    (ShortcutKey::Return, VK_RETURN),
    (ShortcutKey::F1, VK_F1),
    (ShortcutKey::F2, VK_F2),
    (ShortcutKey::F3, VK_F3),
    (ShortcutKey::F4, VK_F4),
    (ShortcutKey::F5, VK_F5),
    (ShortcutKey::F6, VK_F6),
    (ShortcutKey::F7, VK_F7),
    (ShortcutKey::F8, VK_F8),
    (ShortcutKey::F9, VK_F9),
    (ShortcutKey::F10, VK_F10),
    (ShortcutKey::F11, VK_F11),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HintShortcutIssue {
    Unsupported,
    InUse,
    Unavailable,
    AlreadyAssigned,
    SettingsChanged,
    SaveFailed,
}

pub(super) struct HintShortcutEditor {
    pub(super) id: uuid::Uuid,
    pub(super) choice: Option<ShortcutChord>,
    pub(super) issue: Option<HintShortcutIssue>,
    expected: Option<ShortcutChord>,
}

pub(super) fn choices() -> impl Iterator<Item = ShortcutChord> {
    std::iter::once(DEFAULT_HINT).chain(
        ALTERNATES
            .into_iter()
            .map(|(key, _)| ShortcutChord::from_key(key, CTRL_SHIFT)),
    )
}

pub(super) fn configured_hint(settings: &DesktopSettings) -> Option<ShortcutChord> {
    let chord = answer_binding(settings)?.chord?;
    let legacy = ShortcutBinding::defaults()
        .into_iter()
        .find(|binding| binding.action == HotkeyAction::AnswerNow)
        .and_then(|binding| binding.chord);
    // The original Desktop preferences share the Quartz defaults. Preserve
    // the Windows default for that untouched entry without rewriting old files.
    Some(if Some(chord) == legacy {
        DEFAULT_HINT
    } else {
        chord
    })
}

fn answer_binding(settings: &DesktopSettings) -> Option<&ShortcutBinding> {
    settings
        .preferences
        .shortcuts
        .iter()
        .find(|binding| binding.action == HotkeyAction::AnswerNow)
}

pub(super) fn label(chord: ShortcutChord) -> Option<String> {
    native_chord(chord)?;
    let modifiers = if chord.modifiers == CTRL_SHIFT {
        "Ctrl+Shift"
    } else {
        "Ctrl"
    };
    let key = ShortcutKey::from_raw(chord.key_code)?;
    let key = if key == ShortcutKey::Return {
        "Enter"
    } else {
        key.label()
    };
    Some(format!("{modifiers}+{key}"))
}

fn native_chord(chord: ShortcutChord) -> Option<(HOT_KEY_MODIFIERS, VIRTUAL_KEY)> {
    if chord == DEFAULT_HINT {
        return Some((MOD_CONTROL, VK_RETURN));
    }
    // A fixed subset avoids F12, Windows/Alt shortcuts, the display privacy
    // recovery chords, and ordinary global copy/paste and IME key bindings.
    if chord.modifiers != CTRL_SHIFT {
        return None;
    }
    ALTERNATES
        .into_iter()
        .find(|(key, _)| *key as u32 == chord.key_code)
        .map(|(_, virtual_key)| (MOD_CONTROL | MOD_SHIFT, virtual_key))
}

/// The worker owns the registration. An event can stop it even if its message queue
/// is saturated or the receiving UI has closed.
pub(super) struct HintHotkey {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
    arm_event: Arc<OwnedHandle>,
    token: Arc<()>,
}

impl HintHotkey {
    pub(super) fn register(
        chord: ShortcutChord,
    ) -> Result<(Self, Receiver<()>), HintShortcutIssue> {
        let (modifiers, key) = native_chord(chord).ok_or(HintShortcutIssue::Unsupported)?;
        let event = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|_| HintShortcutIssue::Unavailable)?;
        let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|_| HintShortcutIssue::Unavailable)?;
        let arm_event = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let worker_event = Arc::clone(&stop);
        let worker_arm = Arc::clone(&arm_event);
        let (ready, registered) = mpsc::sync_channel(1);
        let (hint, receiver) = channel(1);
        let thread = thread::Builder::new()
            .name("freely-hint-hotkey".into())
            .spawn(move || {
                let mut message = MSG::default();
                // Creating the message queue before registering a thread-wide key keeps
                // the first hotkey press deliverable as soon as registration succeeds.
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, Default::default()) };
                let result = unsafe {
                    RegisterHotKey(None, HINT_ID, modifiers | MOD_NOREPEAT, key.0.into())
                };
                let installed = result.is_ok();
                if ready.send(result).is_err() || !installed {
                    if installed {
                        let _ = unsafe { UnregisterHotKey(None, HINT_ID) };
                    }
                    return;
                }
                let events = [
                    HANDLE(worker_event.as_raw_handle()),
                    HANDLE(worker_arm.as_raw_handle()),
                ];
                let mut armed = false;
                'messages: loop {
                    let wake = unsafe {
                        MsgWaitForMultipleObjectsEx(
                            Some(&events),
                            INFINITE,
                            QS_POSTMESSAGE,
                            MWMO_INPUTAVAILABLE,
                        )
                    };
                    if wake.0 == WAIT_OBJECT_0.0 + 1 {
                        // The UI has committed the new chord. Discard any presses
                        // queued during the dry run before enabling delivery.
                        for _ in 0..32 {
                            if !unsafe {
                                PeekMessageW(&mut message, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE)
                            }
                            .as_bool()
                            {
                                break;
                            }
                        }
                        armed = true;
                        continue;
                    }
                    if wake.0 != WAIT_OBJECT_0.0 + 2 {
                        break;
                    }
                    // One bounded batch lets the stop event win even under a busy queue.
                    for _ in 0..32 {
                        if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                            break;
                        }
                        if message.message == WM_QUIT {
                            break 'messages;
                        }
                        if message.message == WM_HOTKEY
                            && message.wParam.0 == HINT_ID as usize
                            && armed
                        {
                            let _ = hint.try_send(());
                        }
                    }
                }
                let _ = unsafe { UnregisterHotKey(None, HINT_ID) };
            })
            .map_err(|_| HintShortcutIssue::Unavailable)?;
        let registration = Self {
            stop,
            thread: Some(thread),
            arm_event,
            token: Arc::new(()),
        };
        registered
            .recv()
            .map_err(|_| HintShortcutIssue::Unavailable)?
            .map_err(|error| {
                if error.code()
                    == windows::core::HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0)
                {
                    HintShortcutIssue::InUse
                } else {
                    HintShortcutIssue::Unavailable
                }
            })?;
        Ok((registration, receiver))
    }

    fn arm(&self) -> Result<Arc<()>, HintShortcutIssue> {
        unsafe { SetEvent(HANDLE(self.arm_event.as_raw_handle())) }
            .map_err(|_| HintShortcutIssue::Unavailable)?;
        Ok(self.token.clone())
    }

    fn owns(&self, token: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.token, token)
    }
}

impl Drop for HintHotkey {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(HANDLE(self.stop.as_raw_handle())) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl SetupWindow {
    pub(super) fn open_hint_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preparing_context = self.context_settings.is_some()
            && self
                .desktop
                .as_ref()
                .is_none_or(|desktop| desktop.meeting.is_none());
        if self.display_ui_hidden()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || self.hint_shortcut_editor.is_some()
            || preparing_context
            || self.pending_plan_start.is_some()
            || self.answer_setup.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.speech_setup.is_some()
            || self.speech_consent.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| {
            !desktop.stopping
                && desktop.meeting.as_ref().is_none_or(|live| {
                    live.has_answers
                        && !live.confirm_end
                        && !live.saving
                        && !live.screen_control.blocks_questions()
                        && !live
                            .question
                            .as_ref()
                            .is_some_and(|question| question.input.read(cx).composing())
                })
        }) else {
            return;
        };
        let (expected, issue) = match desktop.settings_store.read_existing() {
            Ok(settings) => {
                let expected = configured_hint(&settings);
                desktop.settings = settings;
                (expected, None)
            }
            Err(_) => (
                configured_hint(&desktop.settings),
                Some(HintShortcutIssue::SaveFailed),
            ),
        };
        self.hint_shortcut_editor = Some(HintShortcutEditor {
            id: uuid::Uuid::new_v4(),
            choice: expected,
            expected,
            issue,
        });
        self.expand_meeting(window, cx);
        cx.notify();
    }

    pub(super) fn close_hint_shortcuts(&mut self, cx: &mut Context<Self>) {
        if self.hint_shortcut_editor.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn choose_hint_shortcut(
        &mut self,
        choice: Option<ShortcutChord>,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.hint_shortcut_editor.as_mut() {
            editor.choice = choice;
            editor.issue = None;
            cx.notify();
        }
    }

    pub(super) fn save_hint_shortcut(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(editor) = self.hint_shortcut_editor.as_mut() else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| {
            !desktop.stopping
                && desktop.meeting.as_ref().is_none_or(|live| {
                    live.has_answers
                        && !live.confirm_end
                        && !live.saving
                        && !live.screen_control.blocks_questions()
                })
        }) else {
            return;
        };
        match save_shortcut(desktop, editor.expected, editor.choice) {
            Ok(replacement) => {
                self.hint_shortcut_editor = None;
                if let Some(receiver) = replacement {
                    self.listen_hint_registration(receiver, cx);
                }
            }
            Err(issue) => editor.issue = Some(issue),
        }
        cx.notify();
    }

    pub(super) fn listen_hint_registration(
        &mut self,
        mut receiver: Receiver<()>,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
        else {
            return;
        };
        let Some(registration) = active.hotkey.as_ref() else {
            return;
        };
        let token = match registration.arm() {
            Ok(token) => token,
            Err(issue) => {
                active.hotkey = None;
                active.hotkey_issue = Some(issue);
                cx.notify();
                return;
            }
        };
        let owner = Arc::downgrade(&active.meeting);
        let window = self.window;
        cx.spawn(async move |this, cx| {
            while receiver.recv().await.is_some() {
                let applied = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        let Some(active) = this
                            .desktop
                            .as_ref()
                            .and_then(|desktop| desktop.meeting.as_ref())
                        else {
                            return false;
                        };
                        if !is_current(active, &owner, &token) {
                            return false;
                        }
                        let blocked = this.display_ui_hidden()
                            || this.actions.is_some()
                            || this.native_dialog_open()
                            || active.status.system_paused
                            || active.cloud_speech_revocation_pending
                            || this
                                .display_share
                                .as_ref()
                                .is_some_and(|owner| owner.confirming)
                            || this.hint_shortcut_editor.is_some()
                            || active.confirm_end
                            || active.saving
                            || active.screen_control.blocks_questions()
                            || !matches!(
                                active.status.phase,
                                SessionPhase::Running | SessionPhase::Recovering
                            )
                            || active
                                .question
                                .as_ref()
                                .is_some_and(|question| question.input.read(cx).composing());
                        if !blocked {
                            this.show_hint(window, cx);
                            window.activate_window();
                        }
                        true
                    })
                });
                if !matches!(applied, Ok(Ok(true))) {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                let Some(active) = this
                    .desktop
                    .as_mut()
                    .and_then(|desktop| desktop.meeting.as_mut())
                else {
                    return;
                };
                if is_current(active, &owner, &token) {
                    active.hotkey = None;
                    active.hotkey_issue = Some(HintShortcutIssue::Unavailable);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn is_current(active: &super::LiveMeeting, owner: &Weak<Meeting>, token: &Arc<()>) -> bool {
    Weak::ptr_eq(owner, &Arc::downgrade(&active.meeting))
        && active
            .hotkey
            .as_ref()
            .is_some_and(|registration| registration.owns(token))
}

fn save_shortcut(
    desktop: &mut Desktop,
    expected: Option<ShortcutChord>,
    choice: Option<ShortcutChord>,
) -> Result<Option<Receiver<()>>, HintShortcutIssue> {
    if choice.is_some_and(|chord| native_chord(chord).is_none()) {
        return Err(HintShortcutIssue::Unsupported);
    }
    let mut writer = desktop
        .settings_store
        .open_writer()
        .map_err(|_| HintShortcutIssue::SaveFailed)?;
    let mut settings = desktop
        .settings_store
        .read_existing()
        .map_err(|_| HintShortcutIssue::SaveFailed)?;
    if configured_hint(&settings) != expected {
        desktop.settings = settings;
        return Err(HintShortcutIssue::SettingsChanged);
    }
    if choice.is_some()
        && settings
            .preferences
            .shortcuts
            .iter()
            .any(|binding| binding.action != HotkeyAction::AnswerNow && binding.chord == choice)
    {
        return Err(HintShortcutIssue::AlreadyAssigned);
    }
    let keep_registration = desktop
        .meeting
        .as_ref()
        .is_some_and(|meeting| meeting.hotkey_chord == choice && meeting.hotkey.is_some());
    // Reserve the candidate before saving. Until armed by the current meeting,
    // the worker discards hotkey presses. Failure leaves the old worker running.
    let proposed = if keep_registration {
        None
    } else {
        choice.map(HintHotkey::register).transpose()?
    };
    let binding = settings
        .preferences
        .shortcuts
        .iter_mut()
        .find(|binding| binding.action == HotkeyAction::AnswerNow)
        .ok_or(HintShortcutIssue::SaveFailed)?;
    if binding.chord != choice {
        binding.chord = choice;
        writer
            .save(&settings)
            .map_err(|_| HintShortcutIssue::SaveFailed)?;
        settings = desktop
            .settings_store
            .read_existing()
            .map_err(|_| HintShortcutIssue::SaveFailed)?;
        if answer_binding(&settings).map(|binding| binding.chord) != Some(choice) {
            return Err(HintShortcutIssue::SaveFailed);
        }
    }
    desktop.settings = settings;
    if let Some(active) = desktop.meeting.as_mut() {
        active.hotkey_chord = choice;
        active.hotkey_issue = None;
        if !keep_registration {
            active.hotkey = None;
            if let Some((registration, receiver)) = proposed {
                active.hotkey = Some(registration);
                return Ok(Some(receiver));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_defaults_still_show_and_register_windows_ctrl_enter() {
        let mut settings = DesktopSettings::default();
        settings.preferences.shortcuts = ShortcutBinding::defaults();

        let chord = configured_hint(&settings).unwrap();
        assert_eq!(chord.key_code, ShortcutKey::Return as u32);
        assert_eq!(native_chord(chord), Some((MOD_CONTROL, VK_RETURN)));
        assert_eq!(label(chord).as_deref(), Some("Ctrl+Enter"));
    }

    #[test]
    fn windows_choices_exclude_reserved_and_ordinary_editing_keys() {
        assert!(choices().all(|chord| chord.is_valid() && native_chord(chord).is_some()));
        let privacy_recovery = CTRL_SHIFT.union(ShortcutModifiers::OPTION);
        for chord in [
            ShortcutChord::from_key(ShortcutKey::F8, privacy_recovery),
            ShortcutChord::from_key(ShortcutKey::F9, privacy_recovery),
            ShortcutChord::from_key(ShortcutKey::F12, CTRL_SHIFT),
            ShortcutChord::from_key(ShortcutKey::Escape, CTRL_SHIFT),
            ShortcutChord::from_key(ShortcutKey::Return, ShortcutModifiers::SHIFT),
            ShortcutChord::from_key(ShortcutKey::C, ShortcutModifiers::CONTROL),
        ] {
            assert!(native_chord(chord).is_none());
        }
    }

    #[test]
    fn saved_supported_and_disabled_choices_survive_settings_readback() {
        let directory = tempfile::tempdir().unwrap();
        let store = freely_storage::DesktopSettingsStore::new(directory.path());
        let mut writer = store.open_writer().unwrap();
        let mut settings = DesktopSettings::default();
        let alternate = ShortcutChord::from_key(ShortcutKey::F7, CTRL_SHIFT);
        for choice in [Some(alternate), None] {
            settings
                .preferences
                .shortcuts
                .iter_mut()
                .find(|binding| binding.action == HotkeyAction::AnswerNow)
                .unwrap()
                .chord = choice;
            writer.save(&settings).unwrap();
            let committed = store.read_existing().unwrap();
            assert_eq!(configured_hint(&committed), choice);
        }
    }
}
