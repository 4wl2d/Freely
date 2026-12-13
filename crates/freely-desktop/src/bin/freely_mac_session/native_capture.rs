use block2::RcBlock;
use freely_app::{AudioCaptureBackend, SystemAudioSelection};
use freely_audio::{ingress::AudioAdmission, AudioCaptureError, AudioIngress};
use freely_platform_mac::audio_capture::{
    list_audio_applications, microphone_authorization_status, CoreAudioInputStream,
};
use freely_platform_mac::audio_tap::CaptureScope;
use objc2::{rc::autoreleasepool, runtime::Bool};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use parking_lot::Mutex;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

type CaptureResult = Result<(), AudioCaptureError>;

pub(super) struct NativeCapture {
    microphone: Mutex<Option<CoreAudioInputStream>>,
    system: Mutex<Option<CoreAudioInputStream>>,
    stopping: watch::Receiver<bool>,
    authorization: Arc<AudioAuthorization>,
}

impl NativeCapture {
    pub(super) fn new(
        stopping: watch::Receiver<bool>,
        authorization: Arc<AudioAuthorization>,
    ) -> Self {
        Self {
            microphone: Mutex::new(None),
            system: Mutex::new(None),
            stopping,
            authorization,
        }
    }
}

impl AudioCaptureBackend for NativeCapture {
    fn start_microphone(
        &self,
        device_uid: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = CaptureResult> + Send + '_>> {
        Box::pin(async move {
            if !ingress.is_accepting() {
                return Err(AudioCaptureError::Configuration(
                    "Capture was stopped.".into(),
                ));
            }
            let operation = Arc::new(self.authorization.begin()?);
            authorize_microphone(self.stopping.clone(), operation.clone()).await?;
            let stream = tokio::task::spawn_blocking(move || {
                let _operation = operation;
                autoreleasepool(|_| {
                    CoreAudioInputStream::start_microphone(device_uid.as_deref(), ingress)
                })
            })
            .await
            .map_err(capture_task_error)??;
            *self.microphone.lock() = Some(stream);
            Ok(())
        })
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(stop_stream(&self.microphone))
    }

    fn start_system(
        &self,
        selection: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = CaptureResult> + Send + '_>> {
        Box::pin(async move {
            let authorization = self.authorization.clone();
            let stream = tokio::task::spawn_blocking(move || {
                // Starting a process tap for the first time may show a system permission dialog.
                let _operation = authorization.begin()?;
                autoreleasepool(|_| {
                    let scope = match selection {
                        SystemAudioSelection::AllSystemAudio => CaptureScope::AllSystemAudio,
                        SystemAudioSelection::Application { bundle_id } => {
                            let mut matches = list_audio_applications()
                                .into_iter()
                                .filter(|app| app.bundle_id == bundle_id);
                            let target = matches.next().ok_or(AudioCaptureError::NoApplication)?;
                            if matches.next().is_some() {
                                return Err(AudioCaptureError::NoApplication);
                            }
                            CaptureScope::Application {
                                pid: target.pid,
                                bundle_id,
                            }
                        }
                    };
                    CoreAudioInputStream::start_process_tap(scope, ingress)
                })
            })
            .await
            .map_err(capture_task_error)??;
            *self.system.lock() = Some(stream);
            Ok(())
        })
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(stop_stream(&self.system))
    }
}

fn capture_task_error(error: tokio::task::JoinError) -> AudioCaptureError {
    AudioCaptureError::Configuration(format!("The native audio operation failed: {error}"))
}

async fn stop_stream(slot: &Mutex<Option<CoreAudioInputStream>>) {
    let stream = slot.lock().take();
    if let Some(stream) = stream {
        let _ = tokio::task::spawn_blocking(move || autoreleasepool(|_| stream.stop())).await;
    }
}

#[derive(Default)]
pub(super) struct AudioAuthorization {
    state: Mutex<AuthorizationState>,
    cloud_speech_revoked: AtomicBool,
}

#[derive(Default)]
struct AuthorizationState {
    suppressed: bool,
    disconnected: bool,
    pending: usize,
}

impl AudioAuthorization {
    pub(super) fn cloud_speech_admission(self: &Arc<Self>) -> AudioAdmission {
        let authorization = self.clone();
        Arc::new(move || !authorization.cloud_speech_revoked.load(Ordering::Acquire))
    }

    pub(super) fn revoke_cloud_speech(&self) {
        self.cloud_speech_revoked.store(true, Ordering::Release);
    }

    pub(super) fn set_suppressed(&self, suppressed: bool) {
        self.state.lock().suppressed = suppressed;
    }

    pub(super) fn is_idle(&self) -> bool {
        self.state.lock().pending == 0
    }

    pub(super) fn disconnect(&self) {
        self.revoke_cloud_speech();
        self.state.lock().disconnected = true;
    }

    pub(super) fn wait_before_exit(&self) -> bool {
        let state = self.state.lock();
        state.pending != 0 && (state.suppressed || state.disconnected)
    }

    fn begin(self: &Arc<Self>) -> Result<AuthorizationOperation, AudioCaptureError> {
        let mut state = self.state.lock();
        if state.suppressed || state.disconnected {
            return Err(AudioCaptureError::Configuration(
                "Audio authorization is unavailable while Freely is hidden for display sharing."
                    .into(),
            ));
        }
        state.pending += 1;
        Ok(AuthorizationOperation(self.clone()))
    }
}

struct AuthorizationOperation(Arc<AudioAuthorization>);

impl Drop for AuthorizationOperation {
    fn drop(&mut self) {
        self.0.state.lock().pending -= 1;
    }
}

async fn authorize_microphone(
    mut stopping: watch::Receiver<bool>,
    operation: Arc<AuthorizationOperation>,
) -> CaptureResult {
    if *stopping.borrow() {
        return Err(AudioCaptureError::Denied);
    }
    match autoreleasepool(|_| microphone_authorization_status()) {
        AVAuthorizationStatus::Authorized => return Ok(()),
        AVAuthorizationStatus::NotDetermined => {}
        _ => return Err(AudioCaptureError::Denied),
    }

    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        return Err(AudioCaptureError::Denied);
    };
    let (send, receive) = oneshot::channel();
    autoreleasepool(|_| {
        // The permission request survives cancellation of the awaiting audio task.
        let completion = Mutex::new(Some((send, operation)));
        let complete = RcBlock::new(move |granted: Bool| {
            if let Some((send, _operation)) = completion.lock().take() {
                let _ = send.send(granted.as_bool());
            }
        });
        // AVFoundation retains the completion block and can call it on a background queue.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &complete) };
    });
    let granted = tokio::select! {
        biased;
        _ = stopping.wait_for(|stopping| *stopping) => false,
        result = receive => result.unwrap_or(false),
    };
    if granted {
        Ok(())
    } else {
        Err(AudioCaptureError::Denied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppressing_permission_waits_for_an_admitted_operation() {
        let authorization = Arc::new(AudioAuthorization::default());
        let in_progress = authorization.begin().unwrap();
        authorization.set_suppressed(true);
        assert!(!authorization.is_idle());
        assert!(authorization.begin().is_err());
        drop(in_progress);
        assert!(authorization.is_idle());
        assert!(authorization.begin().is_err());

        authorization.set_suppressed(false);
        assert!(authorization.begin().is_ok());
    }
}
