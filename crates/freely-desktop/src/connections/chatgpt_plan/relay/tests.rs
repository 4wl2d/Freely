use super::frames::{Reply, Request, REQUEST_BYTES, RESPONSE_BYTES};
use super::{owner, PlanAdmission, PlanProxy};
use crate::session_wire::{read_frame, write_frame};
use freely_llm::{LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, UploadAdmission};
use parking_lot::Mutex;
use std::future::{pending, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::timeout;
use uuid::Uuid;

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

#[tokio::test]
async fn ready_keeps_the_original_named_pipe_frame() {
    let expected = b"FWS\x01\x07\0\0\0\"ready\"";
    let mut bytes = Vec::new();
    super::write_ready(&mut bytes).await.unwrap();
    assert_eq!(bytes.as_slice(), expected);
    assert!(super::read_ready(&mut expected.as_slice()).await.unwrap());
}

fn text(session_id: Uuid) -> LlmRequest {
    LlmRequest::new(
        "Summarize the fixture",
        "The review was approved",
        12,
        session_id.to_string(),
    )
}

#[derive(Default)]
struct ParkedProvider {
    started: Notify,
    drains: AtomicUsize,
    upload: Mutex<Option<UploadAdmission>>,
}

impl owner::RelayPlanProvider for ParkedProvider {
    fn stream_admitted(
        &self,
        request: LlmRequest,
        upload: UploadAdmission,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        *self.upload.lock() = Some(upload);
        self.stream(request)
    }
}

impl LlmProviding for ParkedProvider {
    fn stream(
        &self,
        _: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async {
            self.started.notify_one();
            pending().await
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            self.drains.fetch_add(1, Ordering::Relaxed);
        })
    }
}

#[tokio::test]
async fn an_unadmitted_plan_cannot_start_inference() {
    timeout(TEST_TIMEOUT, async {
        let (server, client) = tokio::io::duplex(1024);
        let admission = Arc::new(PlanAdmission::default());
        let fake = Arc::new(ParkedProvider::default());
        let owner = {
            let fake = Arc::clone(&fake);
            tokio::spawn(async move { owner::serve(server, &admission, fake.as_ref()).await })
        };
        let proxy = PlanProxy::start(client);
        let mut events = proxy.stream(text(Uuid::new_v4())).await.unwrap();
        assert!(events.recv().await.is_none());
        assert!(owner.await.unwrap().is_err());
        assert!(timeout(Duration::ZERO, fake.started.notified())
            .await
            .is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn owner_stop_is_ordered_before_provider_admission_and_drain() {
    timeout(TEST_TIMEOUT, async {
        let (server, client) = tokio::io::duplex(1024);
        let admission = Arc::new(PlanAdmission::default());
        assert!(admission.authorize().unwrap());
        let fake = Arc::new(ParkedProvider::default());
        let owner = {
            let admission = Arc::clone(&admission);
            let fake = Arc::clone(&fake);
            tokio::spawn(async move { owner::serve(server, &admission, fake.as_ref()).await })
        };
        let proxy = PlanProxy::start(client);
        let session_id = Uuid::new_v4();

        let request = text(session_id);
        // A Stop for the exact incoming generation can beat the large text
        // frame. Even the first call to the provider must be withheld.
        admission.stop(request.diagnostic_request_id);
        let mut first = proxy.stream(request).await.unwrap();
        assert_eq!(first.recv().await, Some(Err(LlmError::Cancelled)));
        assert!(timeout(Duration::ZERO, fake.started.notified())
            .await
            .is_err());
        proxy.cancel_all().await;

        let request = text(session_id);
        let mut second = proxy.stream(request.clone()).await.unwrap();
        fake.started.notified().await;
        let retired_upload = fake.upload.lock().clone().unwrap();
        assert!(retired_upload());
        admission.stop(request.diagnostic_request_id);
        // The HTTP body guard already denied this generation before any
        // asynchronous transport drain or child pipe message completed.
        assert!(!retired_upload());
        assert_eq!(second.recv().await, Some(Err(LlmError::Cancelled)));
        proxy.cancel_all().await;
        assert!(fake.drains.load(Ordering::Relaxed) >= 2);

        let _third = proxy.stream(text(session_id)).await.unwrap();
        fake.started.notified().await;
        let current_upload = fake.upload.lock().clone().unwrap();
        assert!(current_upload());
        assert!(!retired_upload());
        admission.close();
        assert!(!current_upload());
        owner.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancellation_before_the_first_write_does_not_consume_the_next_epoch() {
    let (mut server, client) = tokio::io::duplex(1024);
    let proxy = PlanProxy::start(client);
    let session = Uuid::new_v4();
    let mut obsolete = proxy.stream(text(session)).await.unwrap();
    let ((), ()) = tokio::join!(
        biased;
        proxy.cancel_all(),
        async {
            assert!(matches!(
                read_frame::<Request>(&mut server, REQUEST_BYTES).await.unwrap(),
                Some(Request::Drain { epoch: 0 })
            ));
            write_frame(&mut server, &Reply::Drained { epoch: 0 }, RESPONSE_BYTES).await.unwrap();
        }
    );
    assert!(obsolete.recv().await.is_none());
    let _next = proxy.stream(text(session)).await.unwrap();
    assert!(matches!(
        read_frame::<Request>(&mut server, REQUEST_BYTES)
            .await
            .unwrap(),
        Some(Request::Start { epoch: 1, .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn a_silent_peer_cannot_block_cancellation_or_keep_a_reusable_pipe() {
    let (mut server, client) = tokio::io::duplex(1024);
    let proxy = PlanProxy::start(client);
    // The owner is alive and accepts the bytes but never sends Drained.
    timeout(Duration::from_secs(10), proxy.cancel_all())
        .await
        .expect("a lost cancellation receipt must retire the pipe");
    assert!(matches!(
        read_frame::<Request>(&mut server, REQUEST_BYTES)
            .await
            .unwrap(),
        Some(Request::Drain { epoch: 0 })
    ));
    assert!(read_frame::<Request>(&mut server, REQUEST_BYTES)
        .await
        .unwrap()
        .is_none());
    assert!(proxy.stream(text(Uuid::new_v4())).await.is_err());
}

#[tokio::test]
async fn client_waits_for_exact_drain_receipt_and_rejects_a_stale_reply() {
    timeout(TEST_TIMEOUT, async {
        let (mut server, client) = tokio::io::duplex(1024);
        let proxy = Arc::new(PlanProxy::start(client));
        let session_id = Uuid::new_v4();
        let first = text(session_id);
        let old_id = first.diagnostic_request_id;
        let mut events = proxy.stream(first).await.unwrap();
        assert!(matches!(
            read_frame::<Request>(&mut server, REQUEST_BYTES).await.unwrap(),
            Some(Request::Start { epoch: 0, request }) if request.id == old_id
        ));
        let drain = {
            let plan = Arc::clone(&proxy);
            tokio::spawn(async move { plan.cancel_all().await })
        };
        assert!(matches!(
            read_frame::<Request>(&mut server, REQUEST_BYTES)
                .await
                .unwrap(),
            Some(Request::Drain { epoch: 0 })
        ));
        assert!(events.recv().await.is_none());
        assert!(!drain.is_finished());
        assert!(proxy.stream(text(session_id)).await.is_err());
        write_frame(&mut server, &Reply::Drained { epoch: 0 }, RESPONSE_BYTES)
            .await
            .unwrap();
        drain.await.unwrap();

        let second = text(session_id);
        let second_id = second.diagnostic_request_id;
        let mut next = proxy.stream(second).await.unwrap();
        assert!(matches!(
            read_frame::<Request>(&mut server, REQUEST_BYTES).await.unwrap(),
            Some(Request::Start { epoch: 1, request }) if request.id == second_id
        ));
        let stale = Reply::Event {
            epoch: 0,
            id: old_id,
            event: super::frames::Event::from_event(LlmEvent::TextDelta("obsolete".into()))
                .unwrap(),
        };
        write_frame(&mut server, &stale, RESPONSE_BYTES)
            .await
            .unwrap();
        assert!(next.recv().await.is_none());
        assert!(proxy.stream(text(session_id)).await.is_err());
    })
    .await
    .unwrap();
}
