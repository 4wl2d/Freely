//! The active session owns this stream. The main thread retains native handles.
//! Capture callbacks publish only owned, packed BGRA pixels and loss events.

mod configuration;
mod frame;
mod mailbox;

pub use mailbox::{PresentationFrame, PresentationStreamEvent};

use crate::screen_capture::{
    request_shareable_content, screen_capture_authorized, ScreenCaptureError,
    ScreenCaptureSelection, ScreenSourceId,
};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained, MainThreadBound};
use mailbox::Mailbox;
use objc2::{
    define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
    sel, AnyThread, DefinedClass, MainThreadMarker,
};
use objc2_core_graphics::CGDisplayIsOnline;
use objc2_core_media::CMSampleBuffer;
use objc2_foundation::{NSError, NSObject, NSObjectNSThreadPerformAdditions};
use objc2_screen_capture_kit::{
    SCFrameStatus, SCShareableContent, SCStream, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType,
};
use parking_lot::Mutex;
use std::{
    cell::RefCell,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

const STOP_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Resolving,
    Starting,
    Live,
    Stopping,
    StopFailed {
        retry_at: Instant,
    },
    Draining,
}

#[derive(Default)]
struct State {
    generation: u64,
    phase: Phase,
    wanted: bool,
    native_stopped: bool,
    source: Option<ScreenSourceId>,
    capture: Option<NativeCapture>,
}

struct Owner {
    state: MainThreadBound<RefCell<State>>,
    mailbox: Arc<Mailbox>,
}

struct NativeCapture {
    stream: Retained<SCStream>,
    output: Retained<StreamOutput>,
    queue: DispatchRetained<DispatchQueue>,
}

/// One local, explicitly started stream. `stop` retires the frame generation
/// synchronously. Keep pumping AppKit until `is_drained` before acknowledging a
/// full-display lock or starting another source.
pub struct PresentationStream {
    mtm: MainThreadMarker,
    owner: Arc<Owner>,
}

impl PresentationStream {
    pub fn new(mtm: MainThreadMarker) -> Self {
        Self {
            mtm,
            owner: Arc::new(Owner {
                state: MainThreadBound::new(RefCell::new(State::default()), mtm),
                mailbox: Arc::default(),
            }),
        }
    }

    /// Begins native resolution. The first `Frame` is evidence of startup.
    pub fn start(&mut self, selection: ScreenCaptureSelection) -> Result<u64, ScreenCaptureError> {
        if !self.is_drained() {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        if !screen_capture_authorized() {
            return Err(ScreenCaptureError::PermissionRequired);
        }
        let generation = self.owner.mailbox.start();
        *self.owner.state.get(self.mtm).borrow_mut() = State {
            generation,
            phase: Phase::Resolving,
            wanted: true,
            source: Some(selection.id),
            ..Default::default()
        };

        let receiver = ContentReceiver::new(Resolution {
            owner: self.owner.clone(),
            generation,
            selection,
            error: Mutex::new(None),
        });
        if let Err(error) = request_shareable_content(move |result| receiver.deliver(result)) {
            self.owner.mailbox.stop();
            *self.owner.state.get(self.mtm).borrow_mut() = State::default();
            return Err(error);
        }
        Ok(generation)
    }

    pub fn take_event(&mut self) -> Option<PresentationStreamEvent> {
        let (source, generation, wanted) = {
            let state = self.owner.state.get(self.mtm).borrow();
            (state.source, state.generation, state.wanted)
        };
        // A disconnected display can stop producing callbacks while its last
        // frame is still visible. Check its identity even with an empty mailbox.
        if wanted {
            if let Some(ScreenSourceId::Display { display_id }) = source {
                if !CGDisplayIsOnline(display_id)
                    && self
                        .owner
                        .mailbox
                        .lose(generation, ScreenCaptureError::SourceUnavailable)
                {
                    retire_capture(&self.owner, self.mtm, generation, false);
                }
            }
        }
        self.owner.mailbox.take_event()
    }

    pub fn stop(&mut self) {
        self.owner.mailbox.stop();
        let generation = self.owner.state.get(self.mtm).borrow().generation;
        retire_capture(&self.owner, self.mtm, generation, false);
    }

    /// Retry a failed stop of the retained stream while AppKit is being pumped.
    pub fn retry_failed_stop(&mut self) {
        let generation = {
            let state = self.owner.state.get(self.mtm).borrow();
            let Phase::StopFailed { retry_at } = state.phase else {
                return;
            };
            if Instant::now() < retry_at {
                return;
            }
            state.generation
        };
        retire_capture(&self.owner, self.mtm, generation, false);
    }

    /// A failed stop still owns the native capture until its stop is confirmed.
    pub fn is_drained(&self) -> bool {
        self.owner.state.get(self.mtm).borrow().phase == Phase::Idle
    }
}

impl Drop for PresentationStream {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Resolution {
    owner: Arc<Owner>,
    generation: u64,
    selection: ScreenCaptureSelection,
    error: Mutex<Option<ScreenCaptureError>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[ivars = Resolution]
    struct ContentReceiver;

    unsafe impl NSObjectProtocol for ContentReceiver {}

    impl ContentReceiver {
        #[unsafe(method(freelyPresentationDidResolve:))]
        fn resolved(&self, content: Option<&SCShareableContent>) {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let resolution = self.ivars();
            resolve_on_main(resolution, mtm, content);
        }
    }
);

impl ContentReceiver {
    fn new(resolution: Resolution) -> Retained<Self> {
        let allocated = Self::alloc().set_ivars(resolution);
        unsafe { msg_send![super(allocated), init] }
    }

    fn deliver(&self, result: Result<&SCShareableContent, ScreenCaptureError>) {
        let content = match result {
            Ok(content) => Some(content.as_ref()),
            Err(error) => {
                *self.ivars().error.lock() = Some(error);
                None
            }
        };
        // Foundation owns the argument until it invokes the selector on the main
        // run loop. No Retained<SCShareableContent> is sent through Rust.
        unsafe {
            self.performSelectorOnMainThread_withObject_waitUntilDone(
                sel!(freelyPresentationDidResolve:),
                content,
                false,
            )
        };
    }
}

fn resolve_on_main(
    resolution: &Resolution,
    mtm: MainThreadMarker,
    content: Option<&SCShareableContent>,
) {
    let Resolution {
        owner,
        generation,
        selection,
        ..
    } = resolution;
    let generation = *generation;
    if !owner.state.get(mtm).borrow().wanted {
        finish_without_capture(owner, mtm, generation, None);
        return;
    }
    if !matches_phase(owner, mtm, generation, Phase::Resolving) {
        return;
    }
    let result = content
        .ok_or_else(|| {
            resolution
                .error
                .lock()
                .take()
                .unwrap_or(ScreenCaptureError::SourceUnavailable)
        })
        .and_then(|content| {
            if !screen_capture_authorized() {
                return Err(ScreenCaptureError::PermissionRequired);
            }
            let (filter, config) = configuration::configure(content, *selection, mtm)?;
            let queue = DispatchQueue::new(
                "local.freely.presentation.capture",
                DispatchQueueAttr::SERIAL,
            );
            let output = StreamOutput::new(Sink {
                owner: Arc::downgrade(owner),
                mailbox: owner.mailbox.clone(),
                generation,
            });
            let stream = unsafe {
                SCStream::initWithFilter_configuration_delegate(
                    SCStream::alloc(),
                    &filter,
                    &config,
                    Some(ProtocolObject::from_ref(&*output)),
                )
            };
            unsafe {
                stream.addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
            }
            .map_err(|error| ScreenCaptureError::Platform(error.code()))?;
            Ok(NativeCapture {
                stream,
                output,
                queue,
            })
        });
    let capture = match result {
        Ok(capture) => capture,
        Err(error) => {
            finish_without_capture(owner, mtm, generation, Some(error));
            return;
        }
    };
    let stream = capture.stream.clone();
    {
        let mut state = owner.state.get(mtm).borrow_mut();
        state.phase = Phase::Starting;
        state.capture = Some(capture);
    }
    let owner = Arc::clone(owner);
    let completed = RcBlock::new(move |error: *mut NSError| {
        let error = native_error(error);
        on_main(&owner, move |owner, mtm| {
            complete_start(owner, mtm, generation, error)
        });
    });
    unsafe { stream.startCaptureWithCompletionHandler(Some(&completed)) };
}

fn finish_without_capture(
    owner: &Owner,
    mtm: MainThreadMarker,
    generation: u64,
    error: Option<ScreenCaptureError>,
) {
    if matches_phase(owner, mtm, generation, Phase::Resolving) {
        if let Some(error) = error {
            owner.mailbox.lose(generation, error);
        }
        *owner.state.get(mtm).borrow_mut() = State::default();
    }
}

fn complete_start(
    owner: &Arc<Owner>,
    mtm: MainThreadMarker,
    generation: u64,
    error: Option<ScreenCaptureError>,
) {
    if !matches_phase(owner, mtm, generation, Phase::Starting) {
        return;
    }
    if let Some(error) = error {
        owner.mailbox.lose(generation, error);
    }
    let (native_stopped, wanted) = {
        let mut state = owner.state.get(mtm).borrow_mut();
        state.phase = Phase::Live;
        state.native_stopped |= error.is_some();
        (state.native_stopped, state.wanted)
    };
    if native_stopped || !wanted || !owner.mailbox.accepts(generation) {
        retire_capture(owner, mtm, generation, native_stopped);
    }
}

fn retire_capture(
    owner: &Arc<Owner>,
    mtm: MainThreadMarker,
    generation: u64,
    already_stopped: bool,
) {
    let (native_stopped, stream) = {
        let mut state = owner.state.get(mtm).borrow_mut();
        if state.generation != generation {
            return;
        }
        state.wanted = false;
        state.native_stopped |= already_stopped;
        if state.phase == Phase::Resolving {
            // An enumerating source owns no stream. Its generation cannot start one.
            *state = State::default();
            return;
        }
        if !matches!(state.phase, Phase::Live | Phase::StopFailed { .. }) {
            return;
        }
        state.phase = Phase::Stopping;
        (
            state.native_stopped,
            state.capture.as_ref().map(|capture| capture.stream.clone()),
        )
    };
    if native_stopped {
        drain_capture(owner, mtm, generation);
    } else if let Some(stream) = stream {
        let owner = Arc::clone(owner);
        let completed = RcBlock::new(move |error: *mut NSError| {
            let stopped = error.is_null();
            on_main(&owner, move |owner, mtm| {
                if !matches_phase(owner, mtm, generation, Phase::Stopping) {
                    return;
                }
                if stopped || owner.state.get(mtm).borrow().native_stopped {
                    drain_capture(owner, mtm, generation);
                } else {
                    owner.state.get(mtm).borrow_mut().phase = Phase::StopFailed {
                        retry_at: Instant::now() + STOP_RETRY_DELAY,
                    };
                }
            });
        });
        unsafe { stream.stopCaptureWithCompletionHandler(Some(&completed)) };
    }
}

fn drain_capture(owner: &Arc<Owner>, mtm: MainThreadMarker, generation: u64) {
    let (stream, output, queue) = {
        let mut state = owner.state.get(mtm).borrow_mut();
        let Some(capture) = &state.capture else {
            return;
        };
        let held = (
            capture.stream.clone(),
            capture.output.clone(),
            capture.queue.clone(),
        );
        state.phase = Phase::Draining;
        held
    };
    // The stream is already stopped. Detach and keep the native handles through
    // a barrier behind pending callbacks on the registered serial queue.
    let _ = unsafe {
        stream.removeStreamOutput_type_error(
            ProtocolObject::from_ref(&*output),
            SCStreamOutputType::Screen,
        )
    };
    let owner = Arc::clone(owner);
    queue.exec_async(move || {
        on_main(&owner, move |owner, mtm| {
            if matches_phase(owner, mtm, generation, Phase::Draining) {
                let capture = {
                    let mut state = owner.state.get(mtm).borrow_mut();
                    let capture = state.capture.take();
                    *state = State::default();
                    capture
                };
                drop(capture);
            }
        })
    });
}

fn matches_phase(owner: &Owner, mtm: MainThreadMarker, generation: u64, phase: Phase) -> bool {
    let state = owner.state.get(mtm).borrow();
    state.generation == generation && state.phase == phase
}

fn on_main(
    owner: &Arc<Owner>,
    callback: impl FnOnce(&Arc<Owner>, MainThreadMarker) + Send + 'static,
) {
    let owner = Arc::clone(owner);
    DispatchQueue::main().exec_async(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            callback(&owner, mtm);
        }
    });
}

fn native_error(error: *mut NSError) -> Option<ScreenCaptureError> {
    // ScreenCaptureKit's block owns the error for the duration of the callback.
    unsafe { error.as_ref() }.map(|error| ScreenCaptureError::Platform(error.code()))
}

struct Sink {
    owner: Weak<Owner>,
    mailbox: Arc<Mailbox>,
    generation: u64,
}

impl Sink {
    fn lose(&self, error: ScreenCaptureError, native_stopped: bool) {
        if !self.mailbox.lose(self.generation, error) && !native_stopped {
            return;
        }
        if let Some(owner) = self.owner.upgrade() {
            let generation = self.generation;
            on_main(&owner, move |owner, mtm| {
                retire_capture(owner, mtm, generation, native_stopped)
            });
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[ivars = Sink]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn stream_did_output_sample_buffer(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            let sink = self.ivars();
            if kind != SCStreamOutputType::Screen {
                return;
            }
            let status = unsafe { sample.is_valid() }
                .then(|| frame::status(sample))
                .flatten();
            if status == Some(SCFrameStatus::Stopped) {
                sink.lose(ScreenCaptureError::SourceUnavailable, true);
                return;
            }
            if !sink.mailbox.accepts(sink.generation) {
                return;
            }
            match status {
                Some(SCFrameStatus::Idle | SCFrameStatus::Started) => {}
                Some(SCFrameStatus::Complete) => match frame::copy_frame(sample, sink.generation) {
                    Ok(frame) => sink.mailbox.offer(frame),
                    Err(error) => sink.lose(error, false),
                },
                _ => sink.lose(ScreenCaptureError::SourceUnavailable, false),
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn stream_did_stop_with_error(&self, _stream: &SCStream, error: &NSError) {
            self.ivars()
                .lose(ScreenCaptureError::Platform(error.code()), true);
        }
    }
);

impl StreamOutput {
    fn new(sink: Sink) -> Retained<Self> {
        let allocated = Self::alloc().set_ivars(sink);
        unsafe { msg_send![super(allocated), init] }
    }
}

#[test]
fn stream_output_registers_the_native_frame_and_loss_selectors() {
    use objc2::ClassType;
    for selector in [
        sel!(stream:didOutputSampleBuffer:ofType:),
        sel!(stream:didStopWithError:),
    ] {
        assert!(StreamOutput::class().instance_method(selector).is_some());
    }
}
