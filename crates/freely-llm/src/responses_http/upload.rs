//! Request bodies that carry an image or a revocable permission are single-use.
//! The HTTP library can poll the body after an early response, so guard each
//! chunk with both source permission and the lifetime of its request.

use crate::{jobs::RequestOutput, LlmError, LlmRequest, UploadAdmission};
use futures_util::{stream, Stream};
use reqwest::RequestBuilder;
use std::sync::Arc;

pub(super) struct RequestBody {
    bytes: Vec<u8>,
    admission: Option<UploadAdmission>,
    pub(super) max_retries: usize,
}

impl RequestBody {
    pub(super) fn new(
        request: &LlmRequest,
        bytes: Vec<u8>,
        gate: Option<UploadAdmission>,
        max_retries: usize,
    ) -> Self {
        let image = request
            .image
            .as_ref()
            .and_then(|image| image.admission())
            .cloned();
        let admission = match (gate, image) {
            (Some(gate), Some(image)) => {
                Some(Arc::new(move || gate() && image()) as UploadAdmission)
            }
            (gate, image) => gate.or(image),
        };
        let single_use = request.image.is_some() || admission.is_some();
        Self {
            bytes,
            admission,
            max_retries: if single_use { 0 } else { max_retries },
        }
    }

    pub(super) fn attach(
        self,
        template: RequestBuilder,
        output: &RequestOutput,
    ) -> (RequestBuilder, Option<UploadAdmission>) {
        let Some(permit) = self.admission else {
            return (template.body(self.bytes), None);
        };
        let permit = output.guard_upload(permit);
        let request = template
            .header(
                reqwest::header::CONTENT_LENGTH,
                self.bytes.len().to_string(),
            )
            .body(reqwest::Body::wrap_stream(gated_upload_chunks(
                self.bytes,
                permit.clone(),
            )));
        (request, Some(permit))
    }
}

const UPLOAD_CHUNK_BYTES: usize = 16 * 1024;

fn gated_upload_chunks(
    body: Vec<u8>,
    admission: UploadAdmission,
) -> impl Stream<Item = Result<Vec<u8>, LlmError>> + Send + 'static {
    let mut offset: usize = 0;
    // Reqwest may poll the request body independently of the generation task.
    stream::iter(std::iter::from_fn(move || {
        if offset == body.len() {
            return None;
        }
        let end = offset.saturating_add(UPLOAD_CHUNK_BYTES).min(body.len());
        let chunk = admission().then(|| body[offset..end].to_vec());
        if let Some(chunk) = chunk.filter(|_| admission()) {
            offset = end;
            return Some(Ok(chunk));
        }
        offset = body.len();
        Some(Err(LlmError::Cancelled))
    }))
}

pub(super) fn check_upload_admission(admission: Option<&UploadAdmission>) -> Result<(), LlmError> {
    if admission.is_some_and(|admission| !admission()) {
        return Err(LlmError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        ResponsesHttp, ResponsesHttpConfiguration, ResponsesOutputGate, ResponsesProtocol,
    };
    use super::*;
    use crate::credentials::SecretString;
    use crate::LlmEvent;
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    #[test]
    fn a_request_needs_every_upload_permission_and_cannot_be_replayed() {
        let mut request = LlmRequest::new("fixture", "question", 10, "session");
        let plain = RequestBody::new(&request, vec![1], None, 2);
        assert_eq!(plain.max_retries, 2);
        assert!(plain.admission.is_none());

        for (allowed, image_allowed) in [(false, true), (true, false), (true, true)] {
            request.image = Some(
                crate::LlmImage::new(vec![2], crate::LlmImageFormat::Png)
                    .with_admission(Arc::new(move || image_allowed)),
            );
            let body = RequestBody::new(&request, vec![3], Some(Arc::new(move || allowed)), 2);
            assert_eq!(body.max_retries, 0);
            let admitted = body.admission.unwrap();
            assert_eq!(admitted(), allowed && image_allowed);
        }
    }

    #[derive(Clone)]
    struct TextUpload(UploadAdmission);

    impl ResponsesOutputGate for TextUpload {
        fn upload_admission(&self) -> Option<UploadAdmission> {
            Some(Arc::clone(&self.0))
        }

        fn emit(&self, output: &RequestOutput, event: LlmEvent) -> Result<(), LlmError> {
            output.emit(event)
        }

        fn report_failure(&self, output: &RequestOutput, error: LlmError) {
            output.report_failure(error);
        }
    }

    #[tokio::test]
    async fn text_revoked_after_enqueue_does_not_open_a_provider_socket() {
        timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http = ResponsesHttp::new(
                ResponsesHttpConfiguration {
                    endpoint: format!("http://{}/fixture", listener.local_addr().unwrap()),
                    first_output_timeout: Duration::from_secs(1),
                    inactivity_timeout: Duration::from_secs(1),
                    normal_deadline: Duration::from_secs(1),
                    detailed_deadline: Duration::from_secs(1),
                    max_retries: 0,
                    request_starts_per_minute: 12,
                },
                Arc::default(),
                ResponsesProtocol::ChatGptPlan,
            );
            let admitted = Arc::new(AtomicBool::new(true));
            let upload = Arc::clone(&admitted);
            let (started, started_receipt) = oneshot::channel();
            let (release, authorized) = oneshot::channel();
            let mut events = http
                .stream_until(
                    http.admission_epoch().unwrap(),
                    &LlmRequest::new("fixture instructions", "fixture context", 10, "fixture"),
                    b"{\"input\":\"fixture prompt\"}".to_vec(),
                    async move {
                        started.send(()).unwrap();
                        authorized.await.unwrap();
                        Ok(SecretString::new("fixture-bearer".to_owned()))
                    },
                    std::future::pending(),
                    TextUpload(Arc::new(move || upload.load(Ordering::Acquire))),
                )
                .unwrap();
            started_receipt.await.unwrap();
            admitted.store(false, Ordering::Release);
            release.send(()).unwrap();
            assert_eq!(events.recv().await, Some(Err(LlmError::Cancelled)));
            assert!(timeout(Duration::ZERO, listener.accept()).await.is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn upload_aborts_if_revoked_during_chunk_copy() {
        let checks = AtomicUsize::new(0);
        let upload = gated_upload_chunks(
            vec![7; UPLOAD_CHUNK_BYTES + 1],
            Arc::new(move || checks.fetch_add(1, Ordering::Relaxed) < 3),
        );
        tokio::pin!(upload);
        assert_eq!(upload.next().await, Some(Ok(vec![7; UPLOAD_CHUNK_BYTES])),);
        assert_eq!(upload.next().await, Some(Err(LlmError::Cancelled)));
        assert!(upload.next().await.is_none());
    }

    #[tokio::test]
    async fn admitted_upload_preserves_the_exact_body() {
        let mut body = vec![7; UPLOAD_CHUNK_BYTES];
        body.extend_from_slice(&[8, 9]);
        let upload = gated_upload_chunks(body.clone(), Arc::new(|| true));
        let chunks: Vec<_> = upload.collect().await;
        let streamed = chunks
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .concat();
        assert_eq!(streamed, body);
    }
}
