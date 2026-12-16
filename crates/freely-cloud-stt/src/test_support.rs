//! Drive the real source supervisor with synthetic PCM. Each provider test
//! supplies its own loopback recognizer and validates the actual wire traffic.

pub(super) mod rpc;

use freely_audio::{
    monotonic_uptime_seconds, AudioIngress, SourcePipeline, StreamingSpeechTranscribing,
};
use freely_core::{AudioSource, SourceEpoch, TranscriptEvent};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

pub(super) struct Fixture {
    pub pipeline: Arc<SourcePipeline>,
    pub audio: Arc<AudioIngress>,
    pub origin: f64,
    pub events: mpsc::UnboundedReceiver<TranscriptEvent>,
    pub worker: JoinHandle<()>,
}

impl Fixture {
    pub(super) fn start(
        recognizer: impl StreamingSpeechTranscribing + 'static,
        epoch: SourceEpoch,
    ) -> Self {
        Self::start_prepared(recognizer, epoch, |_, _, _| {})
    }

    pub(super) fn start_prepared(
        recognizer: impl StreamingSpeechTranscribing + 'static,
        epoch: SourceEpoch,
        prepare: impl FnOnce(&SourcePipeline, &AudioIngress, f64),
    ) -> Self {
        let audio = Arc::new(AudioIngress::default());
        let origin = monotonic_uptime_seconds() - 0.5;
        let pipeline = Arc::new(SourcePipeline::new_streaming(
            AudioSource::SystemAudio,
            epoch,
            audio.clone(),
            Arc::new(recognizer),
            origin,
            None,
        ));
        // Tests can revoke consent with audio already queued, deterministically
        // before the supervisor or the provider has been polled even once.
        prepare(&pipeline, &audio, origin);
        let (send, events) = mpsc::unbounded_channel();
        let running = pipeline.clone();
        let worker = tokio::spawn(async move {
            running.run(|event| send.send(event).unwrap()).await;
        });
        Self {
            pipeline,
            audio,
            origin,
            events,
            worker,
        }
    }

    pub(super) fn offer_100ms(&self, sample: f32, offset: f64) {
        self.audio
            .offer(&[sample; 1600], 16_000.0, self.origin + offset);
    }

    pub(super) async fn stop(self) {
        self.pipeline.stop();
        within(self.worker).await.unwrap();
        assert!(!self.audio.is_accepting());
        assert!(self.pipeline.snapshot().cloud_failure.is_none());
    }
}

pub(super) async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(5), future)
        .await
        .expect("loopback transcription fixture stalled")
}

/// Start a successful reconnection test with one denied upgrade. No implicit
/// retries and no provider-supplied body text are allowed through this boundary.
pub(super) async fn deny_upgrade(
    listener: &tokio::net::TcpListener,
    probe: impl Future<Output = Result<(), freely_stt::CloudSpeechError>>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let reject = async {
        let mut reader = BufReader::new(listener.accept().await.unwrap().0);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).await.unwrap() > 0);
            assert!(headers.len() <= 8192);
        }
        assert!(headers.starts_with("GET "));
        assert!(reader.buffer().is_empty());
        reader.get_mut().write_all(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 7\r\nConnection: close\r\n\r\nprivate",
        ).await.unwrap();
    };
    let (result, ()) = within(async { tokio::join!(probe, reject) }).await;
    assert_eq!(result, Err(freely_stt::CloudSpeechError::Authentication));
}
