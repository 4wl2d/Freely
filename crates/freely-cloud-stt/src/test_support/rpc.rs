//! One loopback HTTP/2 exchange. Run the real tonic client, verify its metadata
//! and protobuf frames, then return a transcript or an explicit gRPC status.
use h2::SendStream;
use prost::{bytes::Bytes, Message};
use std::{future::poll_fn, net::SocketAddr};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_tungstenite::tungstenite::http::{HeaderMap, Response};
use tonic::transport::Endpoint;

pub(crate) fn url(address: SocketAddr) -> String {
    assert!(address.ip().is_loopback());
    format!("http://{address}")
}

pub(crate) fn endpoint(override_address: Option<SocketAddr>, original: Endpoint) -> Endpoint {
    override_address.map_or(original, |addr| Endpoint::from_shared(url(addr)).unwrap())
}

fn frame(message: impl Message) -> Vec<u8> {
    let mut bytes = vec![0];
    bytes.extend_from_slice(&(message.encoded_len() as u32).to_be_bytes());
    message.encode(&mut bytes).unwrap();
    bytes
}

pub(crate) struct Exchange {
    response: SendStream<Bytes>,
    driver: JoinHandle<()>,
}

impl Exchange {
    pub(crate) async fn accept<T: Message>(
        listener: &TcpListener,
        method: &str,
        authorization: &str,
        project: Option<&str>,
        options: T,
        audio: Option<T>,
    ) -> Self {
        let (socket, _) = listener.accept().await.unwrap();
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let (request, mut reply) = connection.accept().await.unwrap().unwrap();
        assert_eq!(request.method(), "POST");
        assert_eq!(request.uri().path(), method);
        assert_eq!(request.headers()["authorization"], authorization);
        assert_eq!(
            request
                .headers()
                .get("x-goog-user-project")
                .map(|h| h.to_str().unwrap()),
            project
        );
        let driver = tokio::spawn(async move {
            let _ = poll_fn(|cx| connection.poll_closed(cx)).await;
        });
        let mut expected = frame(options);
        let probe = audio.is_none();
        if let Some(audio) = audio {
            expected.extend(frame(audio));
        }
        let mut body = request.into_body();
        let mut received = Vec::new();
        while let Some(data) = body.data().await {
            received.extend_from_slice(&data.unwrap());
            assert!(received.len() <= expected.len());
            if !probe && received.len() == expected.len() {
                break;
            }
        }
        assert_eq!(received, expected);
        let headers = Response::builder()
            .header("content-type", "application/grpc")
            .body(())
            .unwrap();
        let response = reply.send_response(headers, false).unwrap();
        Self { response, driver }
    }

    pub(crate) fn send(&mut self, message: impl Message) {
        self.response
            .send_data(frame(message).into(), false)
            .unwrap();
    }

    pub(crate) fn finish(&mut self, code: tonic::Code) {
        let mut trailers = HeaderMap::new();
        trailers.insert("grpc-status", (code as i32).into());
        self.response.send_trailers(trailers).unwrap();
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.driver.abort();
    }
}
