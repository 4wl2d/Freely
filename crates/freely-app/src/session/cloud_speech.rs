//! A cloud route cannot change recipients or audio sources after confirmation.
//! The same revocation flag guards queued audio as well as live callbacks.

use super::SessionCoordinator;
use freely_audio::{ingress::AudioAdmission, StreamingSpeechTranscribing};
use freely_storage::AudioPreferences;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The recipient and model shown to the user before they confirm audio sharing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudSpeechRecipient {
    pub provider: String,
    pub region: String,
    pub endpoint: String,
    pub model_id: String,
}

pub struct CloudSpeechRoute {
    recipient: CloudSpeechRecipient,
    pub(super) recognizer: Arc<dyn StreamingSpeechTranscribing>,
    audio_revoked: Arc<AtomicBool>,
    pub(super) audio_admission: AudioAdmission,
}

impl CloudSpeechRoute {
    pub fn new(
        recipient: CloudSpeechRecipient,
        recognizer: Arc<dyn StreamingSpeechTranscribing>,
    ) -> Self {
        let audio_revoked = Arc::new(AtomicBool::new(false));
        let revoked = Arc::clone(&audio_revoked);
        Self {
            recipient,
            recognizer,
            audio_revoked,
            audio_admission: Arc::new(move || !revoked.load(Ordering::Acquire)),
        }
    }

    pub fn recipient(&self) -> &CloudSpeechRecipient {
        &self.recipient
    }

    /// Add a nonblocking, irreversible consent check, such as a remote owner's signal.
    pub fn require_audio_admission(mut self, check: AudioAdmission) -> Self {
        let admission = self.audio_admission;
        self.audio_admission = Arc::new(move || admission() && check());
        self
    }

    fn admits_audio(&self) -> bool {
        (self.audio_admission)()
    }

    fn revoke_audio(&self) {
        self.audio_revoked.store(true, Ordering::Release);
    }

    /// Call only after the user confirms this recipient and the exact audio selection.
    /// The grant is consumed by starting one meeting.
    pub fn confirm(self, audio: AudioPreferences) -> CloudSpeechGrant {
        CloudSpeechGrant { route: self, audio }
    }
}

/// Permission for one meeting with an exact audio selection.
pub struct CloudSpeechGrant {
    route: CloudSpeechRoute,
    audio: AudioPreferences,
}

impl CloudSpeechGrant {
    pub(super) fn matches(&self, audio: &AudioPreferences) -> bool {
        &self.audio == audio && self.route.admits_audio()
    }

    pub(super) fn into_speech(self) -> SessionSpeech {
        SessionSpeech::Cloud(self.route)
    }
}

pub(super) enum SessionSpeech {
    Local,
    Cloud(CloudSpeechRoute),
    Revoked,
}

impl SessionSpeech {
    pub(super) fn admits_audio(&self) -> bool {
        match self {
            Self::Local => true,
            Self::Cloud(route) => route.admits_audio(),
            Self::Revoked => false,
        }
    }

    pub(super) fn revoke(&mut self) -> bool {
        let Self::Cloud(route) = self else {
            return false;
        };
        route.revoke_audio();
        *self = Self::Revoked;
        true
    }
}

impl SessionCoordinator {
    /// True while this meeting still owns a cloud route. Revocation removes
    /// the route immediately, before capture cleanup finishes.
    pub fn cloud_speech_active(&self) -> bool {
        matches!(self.inner.lock().speech, SessionSpeech::Cloud(_))
    }

    pub fn cloud_speech_recipient(&self) -> Option<CloudSpeechRecipient> {
        match &self.inner.lock().speech {
            SessionSpeech::Cloud(route) => Some(route.recipient.clone()),
            SessionSpeech::Local | SessionSpeech::Revoked => None,
        }
    }

    pub fn revoke_cloud_speech(self: &Arc<Self>) -> bool {
        let mut st = self.inner.lock();
        if !st.speech.revoke() {
            return false;
        }
        self.pause_all_locked(&mut st);
        self.publish_status_locked(&st);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_audio::{
        AudioIngress, SpeechStreamFuture, StreamingSpeechIo, StreamingSpeechSource,
    };

    struct UnusedRecognizer;

    impl StreamingSpeechTranscribing for UnusedRecognizer {
        fn open(&self, _: StreamingSpeechSource, _: StreamingSpeechIo) -> SpeechStreamFuture<'_> {
            panic!("the test uses queued PCM without a provider connection")
        }
    }

    #[test]
    fn direct_cloud_revocation_withholds_queued_pcm_before_ingress_close() {
        let route = || {
            CloudSpeechRoute::new(
                CloudSpeechRecipient {
                    provider: "Fixture".into(),
                    region: "Test".into(),
                    endpoint: "https://example.invalid".into(),
                    model_id: "fixture".into(),
                },
                Arc::new(UnusedRecognizer),
            )
        };
        let active = route();
        let ingress = AudioIngress::with_admission(Arc::clone(&active.audio_admission));
        ingress.offer(&[0.5], 16_000.0, 1.0);
        assert!(ingress.snapshot().queued_seconds > 0.0);

        active.revoke_audio();
        drop(active);
        ingress.offer(&[0.75], 16_000.0, 1.01);
        assert_eq!(ingress.snapshot().received_frames, 1);
        assert!(ingress.drain_batch().frames.is_empty());
        assert!(route().admits_audio());
    }
}
