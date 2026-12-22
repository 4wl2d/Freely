//! A process-local AppKit request, separate from the display-sharing lock.
//! Apple describes sharingType = .none as legacy. Some capture paths still
//! respect it. Never infer what a recorder actually received from this value.

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSApplication, NSWindow, NSWindowDidBecomeKeyNotification,
    NSWindowDidChangeOcclusionStateNotification, NSWindowDidUpdateNotification,
    NSWindowSharingType,
};
use objc2_foundation::{MainThreadMarker, NSNotification, NSNotificationCenter};
use std::cell::RefCell;
use std::ptr::NonNull;
thread_local! {
    // Freely's panel and session each own a main thread and a set of windows.
    static POLICY: RefCell<Option<Policy>> = const { RefCell::new(None) };
    static WINDOWS: RefCell<Vec<TrackedWindow>> = const { RefCell::new(Vec::new()) };
}

struct TrackedWindow {
    window: Weak<NSWindow>,
    original: NSWindowSharingType,
    applied: bool,
}

struct Policy {
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl Policy {
    fn observe() -> Self {
        // AppKit may create separate transient windows for menus, popovers,
        // editors and sheets. Watch those as well as our explicit show sites.
        let center = NSNotificationCenter::defaultCenter();
        let callback = RcBlock::new(|notification: NonNull<NSNotification>| {
            let Some(_mtm) = MainThreadMarker::new() else {
                return;
            };
            // NotificationCenter keeps the notification alive during the block.
            let notification = unsafe { notification.as_ref() };
            if let Some(window) = notification
                .object()
                .and_then(|obj| obj.downcast::<NSWindow>().ok())
            {
                protect(&window);
            }
        });
        // The observer is removed on disable. No timer, polling or permissions.
        let observers = unsafe {
            [
                NSWindowDidBecomeKeyNotification,
                NSWindowDidChangeOcclusionStateNotification,
                NSWindowDidUpdateNotification,
            ]
            .into_iter()
            .map(|name| {
                center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &callback)
            })
            .collect()
        };
        Self { observers }
    }

    fn restore(self) {
        let center = NSNotificationCenter::defaultCenter();
        for observer in self.observers {
            unsafe { center.removeObserver(observer.as_ref()) };
        }
        // Keep the original on the *weak* entry. On macOS 26 the getter
        // can still say .none after WindowServer has restored normal sharing.
        // It must not prevent the next enable or become the new default.
        let restore = WINDOWS.with_borrow_mut(|entries| {
            entries
                .iter_mut()
                .filter_map(|entry| {
                    if !std::mem::take(&mut entry.applied) {
                        return None;
                    }
                    Some((entry.window.load()?, entry.original))
                })
                .collect::<Vec<_>>()
        });
        for (window, original) in restore {
            window.setSharingType(original);
        }
    }
}

/// Call before ordering a Freely-owned window on screen. Each activation
/// explicitly re-applies the request, even when AppKit's getter is stale.
pub fn protect(window: &NSWindow) {
    if POLICY.with_borrow(Option::is_none) {
        return;
    }
    let apply = WINDOWS.with_borrow_mut(|entries| {
        // Never keep a dismissed menu, draft or file dialog alive.
        let mut known = None;
        entries.retain_mut(|entry| {
            let Some(current) = entry.window.load() else {
                return false;
            };
            if std::ptr::eq(window, &*current) {
                known = Some(!std::mem::replace(&mut entry.applied, true));
            }
            true
        });
        if let Some(apply) = known {
            return apply;
        }
        entries.push(TrackedWindow {
            window: Weak::new(window),
            original: window.sharingType(),
            applied: true,
        });
        true
    });
    if apply {
        // AppKit can synchronously post window notifications. Release the
        // RefCell borrow before calling back into the framework.
        window.setSharingType(NSWindowSharingType::None);
    }
}

pub fn enabled(_mtm: MainThreadMarker) -> bool {
    POLICY.with_borrow(Option::is_some)
}

pub fn set_enabled(mtm: MainThreadMarker, enabled: bool) {
    if !enabled {
        if let Some(policy) = POLICY.take() {
            policy.restore();
        }
        return;
    }
    if POLICY.with_borrow(Option::is_none) {
        POLICY.set(Some(Policy::observe()));
    }
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        protect(&window);
    }
}
