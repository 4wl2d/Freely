use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext,
};
use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "desktop-release")]
use objc2::rc::autoreleasepool;
#[cfg(feature = "desktop-release")]
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType,
};
#[cfg(feature = "desktop-release")]
use objc2_foundation::{MainThreadMarker, NSDate, NSDefaultRunLoopMode, NSPoint};

#[cfg(feature = "desktop-release")]
const HOST_WAKE: i16 = i16::from_be_bytes(*b"Fr");

#[derive(Clone)]
pub struct RunLoopWake(Arc<Source>);

struct Source {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// Core Foundation allows signaling a version-0 source and waking its loop
// from other threads. The callback owns no user data and runs on the main thread.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}

unsafe extern "C-unwind" fn ready(_: *mut c_void) {
    // nextEvent continues waiting after handling a CF source. Wake it with
    // a private application event, never an input event on the user's desktop.
    #[cfg(feature = "desktop-release")]
    if let Some(event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined, NSPoint::ZERO, NSEventModifierFlags::empty(),
        0., 0, None, HOST_WAKE, 0, 0,
    ) {
        NSApplication::sharedApplication(MainThreadMarker::new().unwrap())
            .postEvent_atStart(&event, false);
    }
}

impl RunLoopWake {
    pub fn install() -> io::Result<Self> {
        let run_loop =
            CFRunLoop::main().ok_or_else(|| io::Error::other("missing main run loop"))?;
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: null_mut(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(ready),
        };
        let source = unsafe { CFRunLoopSource::new(None, 0, &mut context) }
            .ok_or_else(|| io::Error::other("could not create main run loop source"))?;
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        Ok(Self(Arc::new(Source { run_loop, source })))
    }

    pub fn signal(&self) {
        self.0.source.signal();
        self.0.run_loop.wake_up();
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.source.invalidate();
    }
}

#[cfg(not(feature = "desktop-release"))]
pub fn wait(timeout: Option<Duration>) {
    // The Quartz tap and the IPC wake source both run in this mode.
    let seconds = timeout.map_or(f64::MAX, |duration| duration.as_secs_f64());
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, seconds, true);
}

#[cfg(feature = "desktop-release")]
pub fn initialize() -> io::Result<()> {
    let mtm = MainThreadMarker::new().ok_or_else(|| io::Error::other("missing main thread"))?;
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        if app.activationPolicy() != NSApplicationActivationPolicy::Prohibited
            && !app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited)
        {
            return Err(io::Error::other("Freely Host must stay in the background"));
        }
        app.finishLaunching();
        Ok(())
    })
}

#[cfg(feature = "desktop-release")]
pub fn wait(timeout: Option<Duration>) {
    // Carbon hotkeys need application event dispatch, in addition to the CF
    // sources used by Quartz and IPC. Preserve the host's deadline-driven idle.
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
        let deadline = timeout.map_or_else(NSDate::distantFuture, |duration| {
            NSDate::dateWithTimeIntervalSinceNow(duration.as_secs_f64())
        });
        if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&deadline),
            unsafe { NSDefaultRunLoopMode },
            true,
        ) {
            if event.r#type() != NSEventType::ApplicationDefined || event.subtype().0 != HOST_WAKE {
                app.sendEvent(&event);
            }
        }
    });
}
