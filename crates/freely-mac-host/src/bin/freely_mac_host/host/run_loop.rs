use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext,
};
use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct RunLoopWake(Arc<Source>);

struct Source {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// Core Foundation allows signaling a version-0 source and waking its loop
// from other threads. The callback owns no user data and does no work.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}

unsafe extern "C-unwind" fn ready(_: *mut c_void) {}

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

pub fn wait(timeout: Option<Duration>) {
    // The Quartz tap and the IPC wake source both run in this mode.
    let seconds = timeout.map_or(f64::MAX, |duration| duration.as_secs_f64());
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, seconds, true);
}
