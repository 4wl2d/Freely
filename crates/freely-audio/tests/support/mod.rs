use freely_audio::SourcePipeline;
use freely_core::TranscriptEvent;
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

pub async fn next<T>(receiver: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(Duration::from_secs(2), receiver.recv())
        .await
        .expect("stream stalled")
        .expect("stream closed")
}

pub fn spawn_pipeline(
    pipeline: &Arc<SourcePipeline>,
) -> (
    tokio::task::JoinHandle<()>,
    mpsc::UnboundedReceiver<TranscriptEvent>,
) {
    let (send, events) = mpsc::unbounded_channel();
    let pipeline = pipeline.clone();
    let handle = tokio::spawn(async move {
        pipeline.run(|event| send.send(event).unwrap()).await;
    });
    (handle, events)
}
