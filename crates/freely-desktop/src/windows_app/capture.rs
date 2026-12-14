//! Session ownership and async dispatch for Windows audio sources.
//! The platform crate owns device discovery, COM and process identity checks.

use freely_app::{AudioCaptureBackend, SystemAudioSelection};
use freely_audio::{AudioCaptureError, AudioIngress};
pub(super) use freely_platform_win::wasapi_capture::WinAudioApplication;
use freely_platform_win::wasapi_capture::{
    enumerate_applications, enumerate_microphones, validate_application_path, WasapiCaptureStream,
    WinAudioDevice,
};
use freely_platform_win::wasapi_loopback::{all_system_excluding_self, ParentProcessExclusion};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::task::{spawn_blocking, JoinError};

type CaptureResult = Result<(), AudioCaptureError>;

#[derive(Default)]
pub(super) struct NativeCapture {
    microphone: Mutex<Option<WasapiCaptureStream>>,
    system: Mutex<Option<WasapiCaptureStream>>,
    system_authority: SystemCaptureAuthority,
}

#[derive(Default)]
enum SystemCaptureAuthority {
    #[default]
    Direct,
    MicrophoneOnly,
    Application(Option<String>),
    ExcludingParent(ParentProcessExclusion),
}

impl NativeCapture {
    pub(super) fn microphone_only() -> Self {
        Self {
            system_authority: SystemCaptureAuthority::MicrophoneOnly,
            ..Self::default()
        }
    }

    pub(super) fn selected_application_only(application_path: Option<String>) -> Self {
        Self {
            system_authority: SystemCaptureAuthority::Application(application_path),
            ..Self::default()
        }
    }

    pub(super) fn all_system_excluding_parent(parent: ParentProcessExclusion) -> Self {
        Self {
            system_authority: SystemCaptureAuthority::ExcludingParent(parent),
            ..Self::default()
        }
    }

    fn validate_system_selection(&self, selection: &SystemAudioSelection) -> CaptureResult {
        match (&self.system_authority, selection) {
            (SystemCaptureAuthority::Direct, _)
            | (SystemCaptureAuthority::ExcludingParent(_), SystemAudioSelection::AllSystemAudio) => {
                Ok(())
            }
            (
                SystemCaptureAuthority::Application(Some(expected)),
                SystemAudioSelection::Application { bundle_id },
            ) if expected == bundle_id => validate_application_path(Path::new(bundle_id)),
            _ => Err(AudioCaptureError::NoApplication),
        }
    }
}

impl AudioCaptureBackend for NativeCapture {
    fn start_microphone(
        &self,
        device_uid: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = CaptureResult> + Send + '_>> {
        Box::pin(start_stream(&self.microphone, move || {
            WasapiCaptureStream::start_microphone(device_uid.as_deref(), ingress)
        }))
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(stop_stream(&self.microphone))
    }

    fn start_system(
        &self,
        selection: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = CaptureResult> + Send + '_>> {
        if let Err(error) = self.validate_system_selection(&selection) {
            return Box::pin(std::future::ready(Err(error)));
        }
        if let SystemCaptureAuthority::ExcludingParent(parent) = &self.system_authority {
            let parent = parent.clone();
            return Box::pin(start_stream(&self.system, move || {
                WasapiCaptureStream::start_all_system_excluding_parent(parent, ingress)
            }));
        }
        Box::pin(start_stream(&self.system, move || {
            let own_pid = std::process::id();
            match selection {
                SystemAudioSelection::AllSystemAudio => {
                    WasapiCaptureStream::start_process_loopback(
                        all_system_excluding_self(own_pid),
                        ingress,
                    )
                }
                SystemAudioSelection::Application { bundle_id } => {
                    // The shared settings field carries the selected Windows executable path.
                    WasapiCaptureStream::start_application(Path::new(&bundle_id), ingress)
                }
            }
        }))
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(stop_stream(&self.system))
    }
}

async fn start_stream(
    slot: &Mutex<Option<WasapiCaptureStream>>,
    open: impl FnOnce() -> Result<WasapiCaptureStream, AudioCaptureError> + Send + 'static,
) -> CaptureResult {
    let mut slot = slot.lock().await;
    if slot.is_some() {
        return Err(AudioCaptureError::Configuration(
            "This Windows audio source is already running.".into(),
        ));
    }
    *slot = Some(spawn_blocking(open).await.map_err(blocking_error)??);
    Ok(())
}

async fn stop_stream(slot: &Mutex<Option<WasapiCaptureStream>>) {
    let mut slot = slot.lock().await;
    if let Some(stream) = slot.take() {
        // Preserve the source owner until the native capture thread has stopped.
        let _ = spawn_blocking(move || stream.stop()).await;
    }
}

fn blocking_error(error: JoinError) -> AudioCaptureError {
    AudioCaptureError::Configuration(format!("Windows audio task failed: {error}"))
}

pub(super) async fn list_applications() -> Result<Vec<WinAudioApplication>, AudioCaptureError> {
    spawn_blocking(enumerate_applications)
        .await
        .map_err(blocking_error)?
}

pub(super) async fn list_microphones() -> Result<Vec<WinAudioDevice>, AudioCaptureError> {
    spawn_blocking(enumerate_microphones)
        .await
        .map_err(blocking_error)?
}

#[cfg(test)]
mod application_loopback_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_only_session_rejects_either_system_audio_scope() {
        let capture = NativeCapture::microphone_only();
        for selection in [
            SystemAudioSelection::Application {
                bundle_id: r"C:\Test\video-meeting-fixture.exe".into(),
            },
            SystemAudioSelection::AllSystemAudio,
        ] {
            assert_eq!(
                capture.validate_system_selection(&selection),
                Err(AudioCaptureError::NoApplication)
            );
        }
    }

    #[test]
    fn session_capture_cannot_widen_or_replace_selected_application() {
        let application_path = r"C:\Test\video-meeting-fixture.exe";
        let expected = SystemAudioSelection::Application {
            bundle_id: application_path.to_owned(),
        };
        let capture = NativeCapture::selected_application_only(Some(application_path.to_owned()));
        assert!(capture.validate_system_selection(&expected).is_ok());
        assert_eq!(
            capture.validate_system_selection(&SystemAudioSelection::Application {
                bundle_id: r"C:\Other\video-meeting-fixture.exe".to_owned(),
            }),
            Err(AudioCaptureError::NoApplication)
        );
        assert_eq!(
            capture.validate_system_selection(&SystemAudioSelection::AllSystemAudio),
            Err(AudioCaptureError::NoApplication)
        );
        assert!(NativeCapture::default()
            .validate_system_selection(&SystemAudioSelection::AllSystemAudio)
            .is_ok());
    }

    #[tokio::test]
    async fn invalid_owned_application_fails_when_system_capture_starts() {
        let own_image = std::env::current_exe()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap();
        for (configured, requested) in [
            (Some(own_image.clone()), own_image),
            (Some("meeting.exe".to_owned()), "meeting.exe".to_owned()),
            (None, r"C:\Apps\meeting.exe".to_owned()),
        ] {
            let capture = NativeCapture::selected_application_only(configured);
            let result = capture
                .start_system(
                    SystemAudioSelection::Application {
                        bundle_id: requested,
                    },
                    Arc::new(AudioIngress::default()),
                )
                .await;
            assert_eq!(result, Err(AudioCaptureError::NoApplication));
        }
    }
}
