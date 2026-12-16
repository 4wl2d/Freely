//! Register just the panel toggle. Unlike an active Quartz tap this receives
//! only our shortcut and does not require access to other applications' input.
//! All registration, dispatch and teardown run on the host's main thread.

use super::{
    Event, EventSender, HotkeyAction, ShortcutChord, ShortcutModifiers, UNAVAILABLE_BINDING,
};
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::rc::Rc;
use std::time::{Duration, Instant};

// HIToolbox/CarbonEvents.h and Events.h. ItemCount and ByteCount are
// unsigned long on macOS. EventHotKeyID is passed by value.
type Handle = *mut c_void;
const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const PRESSED: u32 = 5;
const RELEASED: u32 = 6;
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");
const EXCLUSIVE: u32 = 1;
const NOT_HANDLED: i32 = -9874;
const SIGNATURE: u32 = u32::from_be_bytes(*b"Frly");

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> Handle;
    fn InstallEventHandler(
        target: Handle,
        callback: unsafe extern "C" fn(Handle, Handle, Handle) -> i32,
        count: usize,
        types: *const EventType,
        data: Handle,
        handler: *mut Handle,
    ) -> i32;
    fn RemoveEventHandler(handler: Handle) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: Handle,
        options: u32,
        key: *mut Handle,
    ) -> i32;
    fn UnregisterEventHotKey(key: Handle) -> i32;
    fn GetEventKind(event: Handle) -> u32;
    fn GetEventParameter(
        event: Handle,
        name: u32,
        kind: u32,
        actual_type: *mut u32,
        size: usize,
        actual_size: *mut usize,
        output: Handle,
    ) -> i32;
}

fn modifiers(flags: ShortcutModifiers) -> u32 {
    [
        (ShortcutModifiers::COMMAND, 1 << 8),
        (ShortcutModifiers::SHIFT, 1 << 9),
        (ShortcutModifiers::OPTION, 1 << 11),
        (ShortcutModifiers::CONTROL, 1 << 12),
    ]
    .into_iter()
    .filter_map(|(flag, bit)| flags.contains(flag).then_some(bit))
    .sum()
}

struct Callback {
    id: HotKeyId,
    held: Cell<bool>,
    events: EventSender,
}

impl Callback {
    fn handle(&self, id: HotKeyId, kind: u32) -> i32 {
        if self.id != id {
            return NOT_HANDLED;
        }
        match kind {
            PRESSED => {
                if !self.held.replace(true) {
                    let _ = self.events.send(Event::Hotkey(HotkeyAction::ToggleOverlay));
                }
            }
            RELEASED => self.held.set(false),
            _ => return NOT_HANDLED,
        }
        0
    }
}

unsafe extern "C" fn receive(_: Handle, event: Handle, data: Handle) -> i32 {
    let mut id = HotKeyId::default();
    let mut size = 0;
    // The application handler owns a stable reference until RemoveEventHandler.
    // Ignore events intended for other handlers and stale registrations.
    unsafe {
        if GetEventParameter(
            event,
            DIRECT_OBJECT,
            HOT_KEY_ID,
            null_mut(),
            size_of::<HotKeyId>(),
            &mut size,
            (&raw mut id).cast(),
        ) != 0
            || size != size_of::<HotKeyId>()
        {
            return NOT_HANDLED;
        }
        (&*data.cast::<Callback>()).handle(id, GetEventKind(event))
    }
}

struct Registration {
    chord: ShortcutChord,
    callback: Rc<Callback>,
    handler: Handle,
    key: Handle,
}

impl Registration {
    fn install(chord: ShortcutChord, id: u32, events: &EventSender) -> Result<Self, i32> {
        let mut registration = Self {
            chord,
            callback: Rc::new(Callback {
                id: HotKeyId {
                    signature: SIGNATURE,
                    id,
                },
                held: Cell::new(false),
                events: events.clone(),
            }),
            handler: null_mut(),
            key: null_mut(),
        };
        let types = [PRESSED, RELEASED].map(|kind| EventType {
            class: KEYBOARD,
            kind,
        });
        // Install the receiver before requesting the chord. The OS owns the
        // application target. We own both returned references on success.
        unsafe {
            let target = GetApplicationEventTarget();
            if target.is_null() {
                return Err(UNAVAILABLE_BINDING);
            }
            let mut handler = null_mut();
            let status = InstallEventHandler(
                target,
                receive,
                types.len(),
                types.as_ptr(),
                Rc::as_ptr(&registration.callback).cast_mut().cast(),
                &mut handler,
            );
            if status != 0 {
                return Err(status);
            }
            if handler.is_null() {
                // Carbon reported success but did not return a removal token.
                std::mem::forget(registration.callback.clone());
                return Err(UNAVAILABLE_BINDING);
            }
            registration.handler = handler;
            let mut key = null_mut();
            let status = RegisterEventHotKey(
                chord.key_code,
                modifiers(chord.modifiers),
                registration.callback.id,
                target,
                EXCLUSIVE,
                &mut key,
            );
            if status != 0 {
                return Err(status);
            }
            if key.is_null() {
                return Err(UNAVAILABLE_BINDING);
            }
            registration.key = key;
        }
        Ok(registration)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // Also runs for a partial installation (e.g. another app owns the key).
        unsafe {
            if !self.key.is_null() {
                UnregisterEventHotKey(self.key);
            }
            if !self.handler.is_null() && RemoveEventHandler(self.handler) != 0 {
                // A still-installed callback must not dereference freed memory.
                std::mem::forget(self.callback.clone());
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Toggle {
    pub enabled: bool,
    active: Option<Registration>,
    failed: Option<Failure>,
    generation: u32,
}

struct Failure {
    chord: ShortcutChord,
    status: i32,
    retry_at: Instant,
}

impl Toggle {
    pub fn update(&mut self, chord: Option<ShortcutChord>, events: &EventSender) {
        self.update_with(chord, Instant::now(), |chord, id| {
            Registration::install(chord, id, events)
        });
    }

    fn update_with(
        &mut self,
        chord: Option<ShortcutChord>,
        now: Instant,
        register: impl FnOnce(ShortcutChord, u32) -> Result<Registration, i32>,
    ) {
        let Some(chord) = chord.filter(|_| self.enabled) else {
            self.active = None;
            self.failed = None;
            return;
        };
        if self.active.as_ref().is_some_and(|key| key.chord == chord)
            || self
                .failed
                .as_ref()
                .is_some_and(|error| error.chord == chord && now < error.retry_at)
        {
            return;
        }
        self.failed = None;
        self.active = None;
        self.generation = self.generation.wrapping_add(1);
        match register(chord, self.generation) {
            Ok(key) => self.active = Some(key),
            Err(status) => {
                // Pick up a chord released by another app without polling on
                // every host iteration or requiring a restart.
                self.failed = Some(Failure {
                    chord,
                    status,
                    retry_at: now + Duration::from_secs(10),
                });
            }
        }
    }

    pub fn status(&self) -> i32 {
        if self.active.is_some() {
            0
        } else {
            self.failed
                .as_ref()
                .map_or(UNAVAILABLE_BINDING, |error| error.status)
        }
    }

    pub fn retry_at(&self) -> Option<Instant> {
        self.failed.as_ref().map(|error| error.retry_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::RunLoopWake;
    use std::sync::mpsc;

    fn sender() -> (EventSender, mpsc::Receiver<Event>) {
        let (events, receiver) = mpsc::channel();
        (
            EventSender {
                events,
                wake: RunLoopWake::install().unwrap(),
            },
            receiver,
        )
    }

    #[test]
    fn retries_an_os_conflict_and_keeps_a_successful_registration_until_disabled() {
        let now = Instant::now();
        let chord = ShortcutChord::new(49, ShortcutModifiers::new(6));
        let mut toggle = Toggle {
            enabled: true,
            ..Default::default()
        };
        toggle.update_with(Some(chord), now, |_, _| Err(-9878));
        assert_eq!(toggle.status(), -9878);
        let retry = toggle.retry_at().unwrap();
        assert!(retry > now);
        toggle.update_with(Some(chord), now, |_, _| panic!("retried before deadline"));
        toggle.update_with(Some(chord), retry, |chord, id| {
            assert_eq!(id, 2);
            Ok(Registration {
                chord,
                callback: Rc::new(Callback {
                    id: HotKeyId {
                        signature: SIGNATURE,
                        id,
                    },
                    held: Cell::new(false),
                    events: sender().0,
                }),
                handler: null_mut(),
                key: null_mut(),
            })
        });
        assert_eq!(toggle.status(), 0);
        assert!(toggle.retry_at().is_none());
        toggle.update_with(Some(chord), retry, |_, _| panic!("duplicate registration"));
        toggle.enabled = false;
        toggle.update_with(Some(chord), retry, |_, _| {
            panic!("registered after opt-out")
        });
        assert_eq!(toggle.status(), UNAVAILABLE_BINDING);
        assert!(toggle.retry_at().is_none());
    }

    #[test]
    fn maps_physical_modifiers_to_carbon_bits() {
        assert_eq!(
            modifiers(ShortcutModifiers::CONTROL.union(ShortcutModifiers::OPTION)),
            0x1800
        );
        assert_eq!(modifiers(ShortcutModifiers::COMMAND), 0x100);
        assert_eq!(modifiers(ShortcutModifiers::SHIFT), 0x200);
    }

    #[test]
    fn only_the_current_id_toggles_once_per_press() {
        let (events, receiver) = sender();
        let id = HotKeyId {
            signature: SIGNATURE,
            id: 2,
        };
        let callback = Callback {
            id,
            held: Cell::new(false),
            events,
        };
        assert_eq!(
            callback.handle(HotKeyId { id: 1, ..id }, PRESSED),
            NOT_HANDLED
        );
        assert_eq!(
            callback.handle(HotKeyId { signature: 1, ..id }, PRESSED),
            NOT_HANDLED
        );
        assert_eq!(callback.handle(id, 1), NOT_HANDLED);
        for _ in 0..10 {
            for _ in 0..3 {
                assert_eq!(callback.handle(id, PRESSED), 0);
            }
            assert!(matches!(
                receiver.try_recv(),
                Ok(Event::Hotkey(HotkeyAction::ToggleOverlay))
            ));
            assert_eq!(callback.handle(id, RELEASED), 0);
            assert!(receiver.try_recv().is_err());
        }
    }

    #[test]
    fn decodes_a_native_carbon_event_without_registering_or_posting_any_keys() {
        // A private in-memory event exercises the actual GetEventParameter ABI.
        // It never enters the application or system event queue.
        unsafe extern "C" {
            fn CreateEvent(
                allocator: Handle,
                class: u32,
                kind: u32,
                time: f64,
                attributes: u32,
                event: *mut Handle,
            ) -> i32;
            fn SetEventParameter(
                event: Handle,
                name: u32,
                kind: u32,
                size: usize,
                data: *const c_void,
            ) -> i32;
            fn ReleaseEvent(event: Handle);
        }
        let (events, receiver) = sender();
        let id = HotKeyId {
            signature: SIGNATURE,
            id: 1,
        };
        let callback = Callback {
            id,
            held: Cell::new(false),
            events,
        };
        let data = (&raw const callback).cast_mut().cast();
        let mut event = null_mut();
        unsafe {
            assert_eq!(
                CreateEvent(null_mut(), KEYBOARD, PRESSED, 0., 0, &mut event),
                0
            );
            assert_eq!(receive(null_mut(), event, data), NOT_HANDLED);
            assert_eq!(
                SetEventParameter(
                    event,
                    DIRECT_OBJECT,
                    HOT_KEY_ID,
                    size_of::<HotKeyId>(),
                    (&raw const id).cast()
                ),
                0
            );
            assert_eq!(receive(null_mut(), event, data), 0);
            ReleaseEvent(event);
        }
        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::Hotkey(HotkeyAction::ToggleOverlay))
        ));
        assert!(receiver.try_recv().is_err());
    }
}
