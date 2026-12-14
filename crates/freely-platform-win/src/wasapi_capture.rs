//! WASAPI stream lifetime and startup acknowledgement. Source discovery and
//! COM work run synchronously on blocking threads, never on the GPUI thread.

#[cfg(target_os = "windows")]
mod discovery;
#[cfg(target_os = "windows")]
mod native;
#[cfg(target_os = "windows")]
pub use discovery::{
    enumerate_applications, enumerate_microphones, process_image, validate_application_path,
    WinAudioApplication,
};

use crate::wasapi_loopback::LoopbackActivationConfig;
#[cfg(target_os = "windows")]
use crate::wasapi_loopback::ParentProcessExclusion;
use freely_audio::{AudioCaptureError, AudioIngress};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

#[cfg(target_os = "windows")]
mod microphone_endpoint;

#[cfg(any(target_os = "windows", test))]
type CaptureReady = Option<std::sync::mpsc::SyncSender<Result<(), AudioCaptureError>>>;

#[cfg(any(target_os = "windows", test))]
fn require_open_capture(
    ingress: &AudioIngress,
    stop: &AtomicBool,
) -> Result<(), AudioCaptureError> {
    if stop.load(Ordering::Acquire) || !ingress.is_accepting() {
        Err(AudioCaptureError::Configuration(
            "Audio capture was stopped during startup".into(),
        ))
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct WinAudioDevice {
    pub id: String,
    pub name: String,
}

/// Active Windows WASAPI capture handle (microphone OR process-tree loopback).
pub struct WasapiCaptureStream {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WasapiCaptureStream {
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    #[cfg(not(target_os = "windows"))]
    pub fn start_microphone(
        _device_id: Option<&str>,
        _ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Err(AudioCaptureError::Configuration(
            "WASAPI microphone capture is only available on Windows".to_string(),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    pub fn start_process_loopback(
        _config: LoopbackActivationConfig,
        _ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Err(AudioCaptureError::Configuration(
            "WASAPI process loopback is only available on Windows".to_string(),
        ))
    }

    #[cfg(target_os = "windows")]
    pub fn start_microphone(
        device_id: Option<&str>,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        let wanted = device_id.map(str::to_string);
        Self::start_worker("freely-wasapi-mic", ingress, move |ingress, stop, ready| {
            native::run_mic_capture(wanted.as_deref(), ingress, stop, ready)
        })
    }

    /// Resolve the exact selected executable. Keep its process handle alive
    /// until the capture thread pins and rechecks that same PID and image.
    #[cfg(target_os = "windows")]
    pub fn start_application(
        selected: &std::path::Path,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        let (config, _process) = discovery::pin_application(selected)?;
        Self::start_process_loopback(config, ingress)
    }

    #[cfg(target_os = "windows")]
    pub fn start_process_loopback(
        config: LoopbackActivationConfig,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Self::start_loopback_worker(config, None, ingress)
    }

    /// Captures explicitly authorized system audio outside the authenticated
    /// parent tree. This scope becomes invalid if the parent exits.
    #[cfg(target_os = "windows")]
    pub fn start_all_system_excluding_parent(
        parent: ParentProcessExclusion,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Self::start_loopback_worker(parent.activation_config(), Some(parent), ingress)
    }

    #[cfg(target_os = "windows")]
    fn start_loopback_worker(
        config: LoopbackActivationConfig,
        parent: Option<ParentProcessExclusion>,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Self::start_worker(
            "freely-wasapi-loopback",
            ingress,
            move |ingress, stop, ready| {
                native::run_loopback_capture(config, parent, ingress, stop, ready)
            },
        )
    }

    #[cfg(any(target_os = "windows", test))]
    fn start_worker(
        name: &str,
        ingress: Arc<AudioIngress>,
        run: impl FnOnce(&AudioIngress, &AtomicBool, &mut CaptureReady) -> Result<(), AudioCaptureError>
            + Send
            + 'static,
    ) -> Result<Self, AudioCaptureError> {
        let (notify, ready) = std::sync::mpsc::sync_channel(1);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stop_flag);
        let handle = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let mut startup = Some(notify);
                // A queued start may outlive Pause or a revoked capture grant.
                // Recheck on the worker before touching COM or a native endpoint.
                let result = require_open_capture(&ingress, &stop)
                    .and_then(|()| run(&ingress, &stop, &mut startup));
                if let Err(error) = result {
                    if let Some(sender) = startup {
                        let _ = sender.send(Err(error));
                    } else {
                        ingress.fail(&error.to_string());
                    }
                }
            })
            .map_err(|e| AudioCaptureError::Configuration(e.to_string()))?;
        let stream = Self {
            stop_flag,
            worker: Some(handle),
        };
        ready.recv().map_err(|_| {
            AudioCaptureError::Configuration("WASAPI worker exited during startup".into())
        })??;
        Ok(stream)
    }
}

impl Drop for WasapiCaptureStream {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revoked_capture_never_enters_the_native_worker() {
        let ingress = Arc::new(AudioIngress::default());
        ingress.close();
        let entered = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&entered);
        let result = WasapiCaptureStream::start_worker("test-revoked", ingress, move |_, _, _| {
            observed.store(true, Ordering::Release);
            Err(AudioCaptureError::NoDevice)
        });
        assert!(!entered.load(Ordering::Acquire));
        assert!(matches!(result, Err(AudioCaptureError::Configuration(_))));
    }

    #[test]
    fn native_failures_reach_the_start_caller_or_the_running_source() {
        let ingress = Arc::new(AudioIngress::default());
        let start = WasapiCaptureStream::start_worker("test-start", ingress.clone(), |_, _, _| {
            Err(AudioCaptureError::NoDevice)
        });
        assert!(matches!(start, Err(AudioCaptureError::NoDevice)));
        assert_eq!(ingress.snapshot().failure, None);
        let stream =
            WasapiCaptureStream::start_worker("test-running", ingress.clone(), |_, _, ready| {
                ready.take().unwrap().send(Ok(())).unwrap();
                Err(AudioCaptureError::NoDevice)
            })
            .unwrap();
        stream.stop();
        assert_eq!(
            ingress.snapshot().failure,
            Some(AudioCaptureError::NoDevice.to_string())
        );
    }
}
