#[cfg(feature = "desktop-release")]
mod carbon;

use super::{Event, EventSender};
use freely_mac_host::local::{HotkeyStatus, HotkeyTapStatus};
use freely_mac_host::protocol::{
    HintShortcutAvailability, HintShortcutState, MeetingShortcut, ShellAction, ToggleShortcutState,
    DISPLAY_SHARE_SHOW_SHORTCUT, DISPLAY_SHARE_UNLOCK_SHORTCUT,
};
use freely_storage::{HotkeyAction, ShortcutBinding, ShortcutChord, ShortcutModifiers};
use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType, CGPreflightPostEventAccess,
    CGRequestPostEventAccess,
};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{null_mut, NonNull};
use std::rc::Rc;
use std::time::{Duration, Instant};

const HEALTH_INTERVAL: Duration = Duration::from_secs(2);
const KEYBOARD_EVENTS: u64 = (1 << CGEventType::KeyDown.0) | (1 << CGEventType::KeyUp.0);
const DUPLICATE_BINDING: i32 = -9878;
const UNAVAILABLE_BINDING: i32 = -9868;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryMode {
    Inactive,
    Checking(u64),
    Locked,
    AwaitingShow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryKey {
    Unlock,
    Show,
}

impl RecoveryMode {
    fn key(self, chord: ShortcutChord) -> Option<RecoveryKey> {
        if matches!(self, Self::Checking(_) | Self::Locked)
            && chord == DISPLAY_SHARE_UNLOCK_SHORTCUT
        {
            return Some(RecoveryKey::Unlock);
        }
        if matches!(self, Self::Checking(_) | Self::AwaitingShow)
            && chord == DISPLAY_SHARE_SHOW_SHORTCUT
        {
            return Some(RecoveryKey::Show);
        }
        None
    }
}

struct Binding {
    action: HotkeyAction,
    chord: ShortcutChord,
    duplicate: bool,
}

impl Binding {
    fn uses_tap(&self) -> bool {
        !self.duplicate
            && !(freely_mac_host::local::DESKTOP_RELEASE
                && self.action == HotkeyAction::ToggleOverlay)
    }
}

struct Keyboard {
    bindings: RefCell<Vec<Binding>>,
    consumed: [Cell<bool>; 128],
}

impl Keyboard {
    fn new(bindings: &[ShortcutBinding]) -> Self {
        Self {
            bindings: RefCell::new(Self::registrations(bindings)),
            consumed: [const { Cell::new(false) }; 128],
        }
    }

    fn registrations(bindings: &[ShortcutBinding]) -> Vec<Binding> {
        bindings
            .iter()
            .filter_map(|binding| {
                let chord = binding.chord?;
                if binding.action != HotkeyAction::AnswerNow
                    && meeting_shortcut(binding.action).is_none()
                    && shell_action(binding.action).is_none()
                {
                    return None;
                }
                // The new default must not take a custom action out of service.
                // Only the toggle yields. Other duplicates remain ambiguous.
                let duplicate = bindings.iter().any(|other| {
                    other.action != binding.action
                        && other.chord == Some(chord)
                        && !(freely_mac_host::local::DESKTOP_RELEASE
                            && other.action == HotkeyAction::ToggleOverlay
                            && chord == ShortcutChord::MACOS_TOGGLE)
                });
                Some(Binding {
                    action: binding.action,
                    chord,
                    duplicate,
                })
            })
            .collect()
    }

    fn replace_bindings(&self, bindings: &[ShortcutBinding]) {
        self.bindings.replace(Self::registrations(bindings));
    }

    #[cfg(feature = "desktop-release")]
    fn registered_toggle(&self, mode: RecoveryMode) -> Option<ShortcutChord> {
        if matches!(mode, RecoveryMode::Locked | RecoveryMode::AwaitingShow) {
            return None;
        }
        self.bindings
            .borrow()
            .iter()
            .find(|binding| binding.action == HotkeyAction::ToggleOverlay)
            .filter(|binding| !binding.duplicate && binding.chord.is_valid())
            .map(|binding| binding.chord)
            .filter(|chord| mode.key(*chord).is_none())
    }

    fn has_bindings(&self) -> bool {
        self.bindings.borrow().iter().any(Binding::uses_tap)
    }

    fn clear(&self) {
        for consumed in &self.consumed {
            consumed.set(false);
        }
    }

    fn has_consumed_key(&self) -> bool {
        self.consumed.iter().any(Cell::get)
    }

    fn key_down(
        &self,
        key_code: u32,
        modifiers: ShortcutModifiers,
        repeat: bool,
        dispatch: impl FnOnce(HotkeyAction) -> bool,
    ) -> bool {
        let Some(consumed) = self.consumed.get(key_code as usize) else {
            return false;
        };
        if repeat {
            return consumed.get();
        }
        let chord = ShortcutChord::new(key_code, modifiers);
        let matched = self
            .bindings
            .borrow()
            .iter()
            .find(|binding| binding.uses_tap() && binding.chord == chord)
            .is_some_and(|binding| dispatch(binding.action));
        consumed.set(matched);
        matched
    }

    fn key_up(&self, key_code: u32) -> bool {
        self.consumed
            .get(key_code as usize)
            .is_some_and(|consumed| consumed.replace(false))
    }

    fn recovery_key_down(
        &self,
        key_code: u32,
        repeat: bool,
        dispatch: impl FnOnce() -> bool,
    ) -> bool {
        let Some(consumed) = self.consumed.get(key_code as usize) else {
            return false;
        };
        if repeat {
            return consumed.get();
        }
        let accepted = dispatch();
        consumed.set(accepted);
        accepted
    }
}

struct Context {
    events: EventSender,
    keyboard: Keyboard,
    hint_available: Cell<bool>,
    visible_meeting: Cell<Option<(u64, u32)>>,
    recovery: Cell<RecoveryMode>,
    disabled: Cell<Option<CGEventType>>,
}

struct Tap {
    source: CFRetained<CFRunLoopSource>,
    port: CFRetained<CFMachPort>,
}

impl Tap {
    fn attach(context: &Rc<Context>) -> Result<Self, &'static str> {
        let run_loop = CFRunLoop::main().ok_or("event_tap_run_loop_unavailable")?;
        // The context outlasts the port and is only used on this run loop.
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                KEYBOARD_EVENTS,
                Some(input),
                Rc::as_ptr(context).cast_mut().cast(),
            )
        }
        .ok_or("event_tap_create_failed")?;
        let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
            port.invalidate();
            return Err("event_tap_source_failed");
        };
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        Ok(Self { source, port })
    }

    fn attached(&self) -> bool {
        self.source.is_valid() && self.port.is_valid()
    }

    fn enabled(&self) -> bool {
        self.attached() && CGEvent::tap_is_enabled(&self.port)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.source.invalidate();
        self.port.invalidate();
    }
}

unsafe extern "C-unwind" fn input(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    context: *mut c_void,
) -> *mut CGEvent {
    let context = unsafe { &*context.cast::<Context>() };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        context.keyboard.clear();
        context.disabled.set(Some(kind));
        context.events.wake.signal();
        return event.as_ptr();
    }
    let event_ref = Some(unsafe { event.as_ref() });
    let Ok(key_code) = u32::try_from(CGEvent::integer_value_field(
        event_ref,
        CGEventField::KeyboardEventKeycode,
    )) else {
        return event.as_ptr();
    };
    let consumed = match kind {
        CGEventType::KeyDown => {
            let modifiers = shortcut_modifiers(CGEvent::flags(event_ref));
            let repeat =
                CGEvent::integer_value_field(event_ref, CGEventField::KeyboardEventAutorepeat) != 0;
            let recovery = context.recovery.get();
            if let Some(key) = recovery.key(ShortcutChord::new(key_code, modifiers)) {
                context.keyboard.recovery_key_down(key_code, repeat, || {
                    context
                        .events
                        .send(Event::DisplayShareRecoveryKey(recovery, key))
                        .is_ok()
                })
            } else {
                context
                    .keyboard
                    .key_down(key_code, modifiers, repeat, |action| {
                        if let Some(shortcut) = meeting_shortcut(action) {
                            return context.visible_meeting.get().is_some_and(|target| {
                                context
                                    .events
                                    .send(Event::MeetingShortcut(target, shortcut))
                                    .is_ok()
                            });
                        }
                        (action != HotkeyAction::AnswerNow || context.hint_available.get())
                            && context.events.send(Event::Hotkey(action)).is_ok()
                    })
            }
        }
        CGEventType::KeyUp => context.keyboard.key_up(key_code),
        _ => false,
    };
    if consumed {
        null_mut()
    } else {
        event.as_ptr()
    }
}

fn shortcut_modifiers(flags: CGEventFlags) -> ShortcutModifiers {
    [
        (CGEventFlags::MaskCommand, ShortcutModifiers::COMMAND),
        (CGEventFlags::MaskControl, ShortcutModifiers::CONTROL),
        (CGEventFlags::MaskAlternate, ShortcutModifiers::OPTION),
        (CGEventFlags::MaskShift, ShortcutModifiers::SHIFT),
    ]
    .into_iter()
    .filter_map(|(flag, modifier)| flags.contains(flag).then_some(modifier))
    .fold(ShortcutModifiers::default(), ShortcutModifiers::union)
}

pub struct Hotkeys {
    #[cfg(feature = "desktop-release")]
    toggle: carbon::Toggle,
    // Drop the source and port before releasing the callback context.
    tap: Option<Tap>,
    context: Rc<Context>,
    requested: bool,
    was_enabled: bool,
    reason: Option<&'static str>,
    next_refresh: Option<Instant>,
}

impl Hotkeys {
    pub fn new(bindings: &[ShortcutBinding], enabled: bool, events: EventSender) -> Self {
        let mut hotkeys = Self {
            #[cfg(feature = "desktop-release")]
            toggle: carbon::Toggle::default(),
            tap: None,
            context: Rc::new(Context {
                events,
                keyboard: Keyboard::new(bindings),
                hint_available: Cell::new(!freely_mac_host::local::DESKTOP_RELEASE),
                visible_meeting: Cell::new(None),
                recovery: Cell::new(RecoveryMode::Inactive),
                disabled: Cell::new(None),
            }),
            requested: enabled,
            was_enabled: false,
            reason: Some("not_requested"),
            next_refresh: None,
        };
        if enabled {
            hotkeys.update_tap();
        }
        hotkeys
    }

    pub fn enable(&mut self) {
        #[cfg(feature = "desktop-release")]
        self.set_toggle_enabled(true);
        self.requested = true;
        self.context.disabled.set(None);
        // An active tap uses PostEvent authorization, listed under Accessibility
        // on macOS versions that group it with Accessibility. The callback never posts events.
        if self.needs_tap() && !CGPreflightPostEventAccess() {
            self.detach();
            CGRequestPostEventAccess();
        } else if !self.tap.as_ref().is_some_and(Tap::enabled) {
            self.detach();
        }
        self.update_tap();
    }

    pub fn disable(&mut self) {
        #[cfg(feature = "desktop-release")]
        self.set_toggle_enabled(false);
        self.requested = false;
        self.detach();
        self.context.disabled.set(None);
        self.reason = Some("not_requested");
        self.next_refresh = None;
    }

    pub fn refresh(&mut self) {
        #[cfg(feature = "desktop-release")]
        if self
            .toggle
            .retry_at()
            .is_some_and(|at| Instant::now() >= at)
        {
            self.refresh_toggle();
        }
        if self.context.disabled.get().is_some()
            || self.next_refresh.is_some_and(|at| Instant::now() >= at)
        {
            self.update_tap();
        }
    }

    pub fn next_wake(&self) -> Option<Instant> {
        #[cfg(feature = "desktop-release")]
        if let Some(retry) = self.toggle.retry_at() {
            return Some(self.next_refresh.map_or(retry, |at| at.min(retry)));
        }
        self.next_refresh
    }

    #[cfg(feature = "desktop-release")]
    pub fn set_toggle_enabled(&mut self, enabled: bool) {
        self.toggle.enabled = enabled;
        self.refresh_toggle();
    }

    #[cfg(feature = "desktop-release")]
    fn refresh_toggle(&mut self) {
        let mode = self.context.recovery.get();
        let chord = self.context.keyboard.registered_toggle(mode);
        self.toggle.update(chord, &self.context.events);
    }

    pub fn toggle_shortcut_status(&self) -> Option<ToggleShortcutState> {
        #[cfg(not(feature = "desktop-release"))]
        return None;
        #[cfg(feature = "desktop-release")]
        {
            let bindings = self.context.keyboard.bindings.borrow();
            let toggle = bindings
                .iter()
                .find(|binding| binding.action == HotkeyAction::ToggleOverlay);
            let availability = match toggle {
                None => HintShortcutAvailability::Disabled,
                Some(_) if !self.toggle.enabled => HintShortcutAvailability::Disabled,
                Some(binding) if binding.duplicate || self.toggle.status() == DUPLICATE_BINDING => {
                    HintShortcutAvailability::Conflict
                }
                Some(_) if self.toggle.status() == 0 => HintShortcutAvailability::Available,
                Some(_) => HintShortcutAvailability::Unavailable,
            };
            Some(ToggleShortcutState {
                chord: toggle.map(|binding| binding.chord),
                availability,
            })
        }
    }

    pub fn status(&self) -> Vec<HotkeyStatus> {
        let enabled = self.tap.as_ref().is_some_and(Tap::enabled);
        self.context
            .keyboard
            .bindings
            .borrow()
            .iter()
            .map(|binding| HotkeyStatus {
                action: binding.action,
                key_code: binding.chord.key_code,
                modifiers: binding.chord.modifiers.raw_value,
                status: match binding {
                    binding if binding.duplicate => DUPLICATE_BINDING,
                    #[cfg(feature = "desktop-release")]
                    binding if binding.action == HotkeyAction::ToggleOverlay => {
                        self.toggle.status()
                    }
                    _ if enabled => 0,
                    _ => UNAVAILABLE_BINDING,
                },
            })
            .collect()
    }

    pub fn hint_shortcut_status(&self) -> HintShortcutState {
        let bindings = self.context.keyboard.bindings.borrow();
        let hint = bindings
            .iter()
            .find(|binding| binding.action == HotkeyAction::AnswerNow);
        let availability = match hint {
            None => HintShortcutAvailability::Disabled,
            Some(binding) if binding.duplicate => HintShortcutAvailability::Conflict,
            Some(_) if self.tap.as_ref().is_some_and(Tap::enabled) => {
                HintShortcutAvailability::Available
            }
            Some(_) => HintShortcutAvailability::Unavailable,
        };
        HintShortcutState {
            chord: hint.map(|binding| binding.chord),
            availability,
        }
    }

    pub fn set_hint_available(&self, available: bool) {
        self.context.hint_available.set(available);
    }

    pub fn set_visible_meeting(&self, target: Option<(u64, u32)>) {
        self.context.visible_meeting.set(target);
    }

    pub(super) fn set_recovery_mode(&mut self, mode: RecoveryMode) {
        if self.context.recovery.replace(mode) != mode {
            #[cfg(feature = "desktop-release")]
            self.refresh_toggle();
            if self.requested {
                self.update_tap();
            }
        }
    }

    pub(super) fn recovery_available(&self) -> bool {
        self.requested && self.tap.as_ref().is_some_and(Tap::enabled)
    }

    pub(super) fn recovery_authorized_now(&self) -> bool {
        self.recovery_available() && CGPreflightPostEventAccess()
    }

    fn needs_tap(&self) -> bool {
        self.context.keyboard.has_bindings()
            || self.context.recovery.get() != RecoveryMode::Inactive
    }

    pub fn replace_bindings(&mut self, bindings: &[ShortcutBinding]) {
        // The callback and owner share the main run loop. Keep its key-up tracking
        // and installed tap when only the configured chords change.
        let had_bindings = self.context.keyboard.has_bindings();
        self.context.keyboard.replace_bindings(bindings);
        #[cfg(feature = "desktop-release")]
        self.refresh_toggle();
        if self.requested && !had_bindings {
            self.update_tap();
        }
    }

    pub fn tap_status(&self) -> HotkeyTapStatus {
        let attached = self.tap.as_ref().is_some_and(Tap::attached);
        let enabled = self.tap.as_ref().is_some_and(Tap::enabled);
        let reason = (!enabled).then_some(self.reason.unwrap_or("event_tap_disabled").to_owned());
        HotkeyTapStatus {
            requested: self.requested,
            attached,
            enabled,
            reason,
        }
    }

    fn detach(&mut self) {
        self.tap = None;
        self.context.keyboard.clear();
    }

    fn update_tap(&mut self) {
        if !self.needs_tap() {
            // Keep the last consumed key's release paired with its key-down,
            // even if Show just turned off the last configured chord.
            if self.tap.as_ref().is_some_and(Tap::enabled)
                && self.context.keyboard.has_consumed_key()
            {
                self.next_refresh = Some(Instant::now() + HEALTH_INTERVAL);
                return;
            }
            self.detach();
            self.reason = Some("no_available_shortcuts");
            self.next_refresh = None;
            return;
        }
        self.next_refresh = Some(Instant::now() + HEALTH_INTERVAL);
        let disabled = self.context.disabled.take();
        if !CGPreflightPostEventAccess() {
            self.detach();
            self.reason = Some(if self.was_enabled {
                "post_event_access_revoked"
            } else {
                "post_event_access_required"
            });
            return;
        }
        if disabled == Some(CGEventType::TapDisabledByUserInput) {
            self.detach();
            self.reason = Some("event_tap_disabled_by_user_input");
            if !matches!(
                self.context.recovery.get(),
                RecoveryMode::Locked | RecoveryMode::AwaitingShow
            ) {
                self.next_refresh = None;
            }
            return;
        }
        if let Some(tap) = &self.tap {
            if disabled == Some(CGEventType::TapDisabledByTimeout) && tap.attached() {
                CGEvent::tap_enable(&tap.port, true);
            }
            if tap.enabled() {
                self.was_enabled = true;
                return;
            }
            self.detach();
            self.reason = Some(if disabled == Some(CGEventType::TapDisabledByTimeout) {
                "event_tap_timeout"
            } else {
                "event_tap_disabled"
            });
            return;
        }
        match Tap::attach(&self.context) {
            Ok(tap) => {
                self.was_enabled |= tap.enabled();
                self.reason = None;
                self.tap = Some(tap);
            }
            Err(reason) => self.reason = Some(reason),
        }
    }
}

fn meeting_shortcut(action: HotkeyAction) -> Option<MeetingShortcut> {
    Some(match action {
        HotkeyAction::ExpandCollapse => MeetingShortcut::ToggleCompact,
        HotkeyAction::CaptureAnalyze => MeetingShortcut::ScreenContext,
        HotkeyAction::TogglePresentationUI => MeetingShortcut::Presentation,
        _ => return None,
    })
}

pub fn shell_action(action: HotkeyAction) -> Option<ShellAction> {
    Some(match action {
        HotkeyAction::ToggleOverlay => ShellAction::Toggle,
        HotkeyAction::FocusQuestion => ShellAction::FocusQuestion,
        HotkeyAction::StartStopSession => ShellAction::ToggleSession,
        HotkeyAction::EndSession => ShellAction::End,
        HotkeyAction::PauseResumeMicrophone => ShellAction::ToggleMicrophone,
        HotkeyAction::PauseResumeSystemAudio => ShellAction::ToggleSystemAudio,
        HotkeyAction::ClearAnswer => ShellAction::ClearAnswer,
        HotkeyAction::PinUnpin => ShellAction::TogglePin,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: u32 = 19; // Physical 2.
    const FLAGS: CGEventFlags = CGEventFlags::MaskCommand
        .union(CGEventFlags::MaskControl)
        .union(CGEventFlags::MaskAlternate);

    fn binding(action: HotkeyAction) -> ShortcutBinding {
        ShortcutBinding {
            action,
            chord: Some(ShortcutChord::new(CODE, shortcut_modifiers(FLAGS))),
        }
    }

    #[cfg(feature = "desktop-release")]
    #[test]
    fn desktop_toggle_is_independent_of_the_optional_keyboard_tap() {
        let toggle = freely_storage::DesktopSettings::default()
            .preferences
            .shortcuts
            .into_iter()
            .find(|binding| binding.action == HotkeyAction::ToggleOverlay)
            .unwrap();
        let chord = toggle.chord.unwrap();
        assert_eq!((chord.key_code, chord.modifiers.raw_value), (42, 1));
        assert_eq!(chord.label(), "⌘\\");
        let keyboard = Keyboard::new(&[toggle]);
        assert_eq!(
            keyboard.registered_toggle(RecoveryMode::Inactive),
            Some(chord)
        );
        assert_eq!(
            keyboard.registered_toggle(RecoveryMode::Checking(1)),
            Some(chord)
        );
        assert_eq!(keyboard.registered_toggle(RecoveryMode::Locked), None);
        assert_eq!(keyboard.registered_toggle(RecoveryMode::AwaitingShow), None);
        assert!(!keyboard.has_bindings());
        assert!(
            !keyboard.key_down(chord.key_code, chord.modifiers, false, |_| {
                panic!("the event tap must leave the toggle to the registered hotkey")
            })
        );
        assert!(!keyboard.key_up(chord.key_code));
    }

    #[cfg(feature = "desktop-release")]
    #[test]
    fn migrated_toggle_yields_to_an_existing_custom_binding() {
        let chord = ShortcutChord::new(42, ShortcutModifiers::COMMAND);
        let keyboard = Keyboard::new(
            &[HotkeyAction::FocusQuestion, HotkeyAction::ToggleOverlay].map(|action| {
                ShortcutBinding {
                    action,
                    chord: Some(chord),
                }
            }),
        );
        assert_eq!(keyboard.registered_toggle(RecoveryMode::Inactive), None);
        assert!(
            keyboard.key_down(chord.key_code, chord.modifiers, false, |action| {
                action == HotkeyAction::FocusQuestion
            })
        );
    }

    #[cfg(feature = "desktop-release")]
    #[test]
    fn custom_toggle_respects_disablement_duplicates_and_reserved_recovery_chords() {
        let keyboard = Keyboard::new(&[
            binding(HotkeyAction::ToggleOverlay),
            binding(HotkeyAction::FocusQuestion),
        ]);
        assert_eq!(keyboard.registered_toggle(RecoveryMode::Inactive), None);
        for chord in [
            None,
            Some(ShortcutChord::new(49, ShortcutModifiers::default())),
        ] {
            keyboard.replace_bindings(&[ShortcutBinding {
                action: HotkeyAction::ToggleOverlay,
                chord,
            }]);
            assert_eq!(keyboard.registered_toggle(RecoveryMode::Inactive), None);
        }
        for chord in [DISPLAY_SHARE_UNLOCK_SHORTCUT, DISPLAY_SHARE_SHOW_SHORTCUT] {
            keyboard.replace_bindings(&[ShortcutBinding {
                action: HotkeyAction::ToggleOverlay,
                chord: Some(chord),
            }]);
            assert_eq!(
                keyboard.registered_toggle(RecoveryMode::Inactive),
                Some(chord)
            );
            assert_eq!(keyboard.registered_toggle(RecoveryMode::Checking(1)), None);
        }
    }

    #[cfg(not(feature = "desktop-release"))]
    #[test]
    fn preview_toggle_still_uses_the_opt_in_tap() {
        let keyboard = Keyboard::new(&[binding(HotkeyAction::ToggleOverlay)]);
        assert!(keyboard.has_bindings());
        assert!(
            keyboard.key_down(CODE, shortcut_modifiers(FLAGS), false, |action| {
                action == HotkeyAction::ToggleOverlay
            })
        );
        assert!(keyboard.key_up(CODE));
    }

    #[test]
    fn recovery_routes_only_the_key_allowed_by_each_lock_stage() {
        let unlock = DISPLAY_SHARE_UNLOCK_SHORTCUT;
        let show = DISPLAY_SHARE_SHOW_SHORTCUT;
        assert_eq!(RecoveryMode::Inactive.key(unlock), None);
        assert_eq!(RecoveryMode::Inactive.key(show), None);
        assert_eq!(
            RecoveryMode::Checking(4).key(unlock),
            Some(RecoveryKey::Unlock)
        );
        assert_eq!(RecoveryMode::Checking(4).key(show), Some(RecoveryKey::Show));
        assert_eq!(RecoveryMode::Locked.key(unlock), Some(RecoveryKey::Unlock));
        assert_eq!(RecoveryMode::Locked.key(show), None);
        assert_eq!(RecoveryMode::AwaitingShow.key(unlock), None);
        assert_eq!(
            RecoveryMode::AwaitingShow.key(show),
            Some(RecoveryKey::Show)
        );
    }

    #[test]
    fn recovery_consumes_a_single_press_until_the_key_is_released() {
        let keyboard = Keyboard::new(&[]);
        let code = DISPLAY_SHARE_UNLOCK_SHORTCUT.key_code;
        assert!(keyboard.recovery_key_down(code, false, || true));
        assert!(keyboard.recovery_key_down(code, true, || panic!("repeat dispatched")));
        assert!(keyboard.key_up(code));
        assert!(!keyboard.key_up(code));
    }

    #[test]
    fn consumes_one_press_with_repeats_and_modifier_release_before_key_up() {
        let keyboard = Keyboard::new(&[binding(HotkeyAction::FocusQuestion)]);
        let modifiers = shortcut_modifiers(FLAGS.union(CGEventFlags::MaskAlphaShift));
        assert!(keyboard.key_down(CODE, modifiers, false, |action| {
            assert_eq!(action, HotkeyAction::FocusQuestion);
            true
        }));
        assert!(
            keyboard.key_down(CODE, ShortcutModifiers::default(), true, |_| {
                panic!("repeat dispatched");
            })
        );
        assert!(keyboard.key_up(CODE));
        assert!(!keyboard.key_up(CODE));
        assert!(keyboard.key_down(CODE, modifiers, false, |_| true));
    }

    #[test]
    fn leaves_unmatched_and_preexisting_repeating_input_unchanged() {
        let keyboard = Keyboard::new(&[binding(HotkeyAction::FocusQuestion)]);
        let modifiers = shortcut_modifiers(FLAGS);
        let extra = shortcut_modifiers(FLAGS.union(CGEventFlags::MaskShift));
        assert!(!keyboard.key_down(CODE, extra, false, |_| panic!("extra modifier matched")));
        assert!(!keyboard.key_down(CODE, modifiers, true, |_| panic!("repeat matched")));
        assert!(!keyboard.key_up(CODE));
        assert!(!keyboard.key_down(0, modifiers, false, |_| panic!("wrong key matched")));
        assert!(!keyboard.key_down(CODE, modifiers, false, |_| false));
        assert!(!keyboard.key_up(CODE));
    }

    #[test]
    fn meeting_shortcuts_deliver_one_navigation_request_for_a_held_key() {
        for action in [
            HotkeyAction::ExpandCollapse,
            HotkeyAction::CaptureAnalyze,
            HotkeyAction::TogglePresentationUI,
        ] {
            let keyboard = Keyboard::new(&[binding(action)]);
            let modifiers = shortcut_modifiers(FLAGS);
            assert!(!keyboard.key_down(CODE, modifiers, false, |_| false));
            assert!(!keyboard.key_up(CODE));
            assert!(keyboard.key_down(CODE, modifiers, false, |received| received == action));
            assert!(keyboard.key_down(CODE, modifiers, true, |_| panic!("key repeated")));
            assert!(keyboard.key_up(CODE));
        }
    }

    #[test]
    fn leaves_duplicate_bindings_unchanged() {
        let keyboard = Keyboard::new(&[
            binding(HotkeyAction::ToggleOverlay),
            binding(HotkeyAction::FocusQuestion),
        ]);
        assert!(!keyboard.has_bindings());
        assert!(
            !keyboard.key_down(CODE, shortcut_modifiers(FLAGS), false, |_| {
                panic!("conflicting shortcut dispatched");
            })
        );
        assert!(!keyboard.key_up(CODE));
    }

    #[test]
    fn remapping_preserves_in_flight_key_up_and_leaves_an_unavailable_hint_unconsumed() {
        let previous = binding(HotkeyAction::AnswerNow);
        let chord = previous.chord.unwrap();
        let keyboard = Keyboard::new(&[previous]);
        assert!(!keyboard.key_down(chord.key_code, chord.modifiers, false, |_| false));
        assert!(!keyboard.key_up(chord.key_code));
        assert!(keyboard.key_down(chord.key_code, chord.modifiers, false, |_| true));

        let selected = freely_mac_host::protocol::DEFAULT_HINT_SHORTCUT;
        keyboard.replace_bindings(&[ShortcutBinding {
            action: HotkeyAction::AnswerNow,
            chord: Some(selected),
        }]);
        assert!(
            keyboard.key_down(chord.key_code, chord.modifiers, true, |_| {
                panic!("held key dispatched a second action")
            })
        );
        assert!(keyboard.key_up(chord.key_code));
        assert!(!keyboard.key_down(chord.key_code, chord.modifiers, false, |_| true));
        assert!(
            keyboard.key_down(selected.key_code, selected.modifiers, false, |action| {
                action == HotkeyAction::AnswerNow
            })
        );
    }
}
