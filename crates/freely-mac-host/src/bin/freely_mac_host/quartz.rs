use super::{Event, EventSender};
use freely_mac_host::local::{HotkeyStatus, HotkeyTapStatus};
use freely_mac_host::protocol::{HintShortcutAvailability, HintShortcutState, ShellAction};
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

struct Binding {
    action: HotkeyAction,
    chord: ShortcutChord,
    duplicate: bool,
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
                    && shell_action(binding.action).is_none()
                {
                    return None;
                }
                let duplicate = bindings
                    .iter()
                    .filter(|entry| entry.chord == Some(chord))
                    .count()
                    > 1;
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

    fn has_bindings(&self) -> bool {
        self.bindings
            .borrow()
            .iter()
            .any(|binding| !binding.duplicate)
    }

    fn clear(&self) {
        for consumed in &self.consumed {
            consumed.set(false);
        }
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
            .find(|binding| !binding.duplicate && binding.chord == chord)
            .is_some_and(|binding| dispatch(binding.action));
        consumed.set(matched);
        matched
    }

    fn key_up(&self, key_code: u32) -> bool {
        self.consumed
            .get(key_code as usize)
            .is_some_and(|consumed| consumed.replace(false))
    }
}

struct Context {
    events: EventSender,
    keyboard: Keyboard,
    hint_available: Cell<bool>,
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
            context
                .keyboard
                .key_down(key_code, modifiers, repeat, |action| {
                    (action != HotkeyAction::AnswerNow || context.hint_available.get())
                        && context.events.send(Event::Hotkey(action)).is_ok()
                })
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
            tap: None,
            context: Rc::new(Context {
                events,
                keyboard: Keyboard::new(bindings),
                hint_available: Cell::new(!freely_mac_host::local::DESKTOP_RELEASE),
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
        self.requested = true;
        self.context.disabled.set(None);
        // An active tap uses PostEvent authorization, listed under Accessibility
        // on macOS versions that group it with Accessibility. The callback never posts events.
        if self.context.keyboard.has_bindings() && !CGPreflightPostEventAccess() {
            self.detach();
            CGRequestPostEventAccess();
        } else if !self.tap.as_ref().is_some_and(Tap::enabled) {
            self.detach();
        }
        self.update_tap();
    }

    pub fn disable(&mut self) {
        self.requested = false;
        self.detach();
        self.context.disabled.set(None);
        self.reason = Some("not_requested");
        self.next_refresh = None;
    }

    pub fn refresh(&mut self) {
        if self.context.disabled.get().is_some()
            || self.next_refresh.is_some_and(|at| Instant::now() >= at)
        {
            self.update_tap();
        }
    }

    pub fn next_wake(&self) -> Option<Instant> {
        self.next_refresh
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
                status: if binding.duplicate {
                    DUPLICATE_BINDING
                } else if enabled {
                    0
                } else {
                    UNAVAILABLE_BINDING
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

    pub fn replace_bindings(&mut self, bindings: &[ShortcutBinding]) {
        // The callback and owner share the main run loop. Keep its key-up tracking
        // and installed tap when only the configured chords change.
        let had_bindings = self.context.keyboard.has_bindings();
        self.context.keyboard.replace_bindings(bindings);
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
        if !self.context.keyboard.has_bindings() {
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
            self.next_refresh = None;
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

    #[test]
    fn consumes_one_press_with_repeats_and_modifier_release_before_key_up() {
        let keyboard = Keyboard::new(&[binding(HotkeyAction::ToggleOverlay)]);
        let modifiers = shortcut_modifiers(FLAGS.union(CGEventFlags::MaskAlphaShift));
        assert!(keyboard.key_down(CODE, modifiers, false, |action| {
            assert_eq!(action, HotkeyAction::ToggleOverlay);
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
        let keyboard = Keyboard::new(&[binding(HotkeyAction::ToggleOverlay)]);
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
