//! Loopback-only helpers for provider tests. Limit the entire request and
//! keep the exact request line, headers and body available to each adapter.

use serde_json::Value;
use std::collections::HashMap;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::Url;

pub(crate) async fn listen() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

/// A refused catalog must not look like an empty or malformed model list.
pub(crate) async fn assert_catalog_denial<T, E: Into<crate::LlmError>>(
    listener: &TcpListener,
    path: &str,
    models: impl std::future::Future<Output = Result<T, E>>,
) {
    let server = async {
        let mut request = Request::read(listener, 16_384).await;
        request.url("GET", path);
        let key = request
            .headers
            .get("authorization")
            .and_then(|auth| auth.strip_prefix("Bearer "))
            .or_else(|| request.headers.get("x-goog-api-key").map(String::as_str))
            .expect("the catalog must include the fixture credential");
        assert!(!request.line.contains(key));
        respond(&mut request.socket, 401, "", key, key.len()).await;
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let ((), result) = tokio::join!(server, models);
        let Err(error) = result else {
            panic!("a refused request returned a model list")
        };
        assert_eq!(
            crate::AnswerConnectionIssue::from_error(&error.into()),
            Some(crate::AnswerConnectionIssue::Authentication)
        );
    })
    .await
    .expect("catalog denial fixture stalled");
}

/// Exercise the same adapter and key store through rejection, an explicit
/// retry, a normal answer and disconnect. No environment or vault lookup.
pub(crate) async fn verify_reconnection(
    listener: &TcpListener,
    provider: &dyn crate::LlmProviding,
    vault: &crate::InMemoryCredentialStore,
    path: &str,
    header: &str,
    denial: crate::LlmError,
    reply: &[u8],
) {
    use crate::{desktop_api_answer::verify_text, CredentialStoring, LlmEvent, LlmRequest};
    const OLD: &str = "fixture-expired-key";
    const NEW: &str = "fixture-replacement-key";
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    let server = async {
        for (step, key) in [OLD, NEW, NEW].into_iter().enumerate() {
            let mut request = Request::read(listener, 16_384).await;
            request.url("POST", path);
            let expected = if header == "authorization" {
                format!("Bearer {key}")
            } else {
                assert!(!request.headers.contains_key("authorization"));
                key.to_owned()
            };
            assert_eq!(request.headers[header], expected);
            let body = request.json_body().to_string();
            assert!(!body.contains(key) && !request.line.contains(key));
            assert_eq!(body.contains("Say hello."), step < 2);
            assert_eq!(body.contains("meeting-fixture-question"), step == 2);
            if step == 0 {
                respond(&mut request.socket, 401, "", OLD, OLD.len()).await;
            } else {
                send_sse(&mut request.socket, reply, reply.len()).await;
            }
        }
    };
    let client = async {
        vault.save(OLD).unwrap();
        let error = verify_text(provider, "api-connection-test")
            .await
            .unwrap_err();
        assert_eq!(error, denial);
        assert!(!error.to_string().contains(OLD));
        vault.save(NEW).unwrap();
        verify_text(provider, "api-connection-test").await.unwrap();
        let mut stream = provider
            .stream(LlmRequest::new(
                "Fixture",
                "meeting-fixture-question",
                30,
                "meeting",
            ))
            .await
            .unwrap();
        let mut visible = false;
        let mut completed = false;
        while let Some(event) = stream.recv().await {
            match event.unwrap() {
                LlmEvent::TextDelta(text) => visible |= !text.trim().is_empty(),
                LlmEvent::Completed => completed = true,
                _ => {}
            }
        }
        assert!(visible && completed);
        vault.delete().unwrap();
        assert!(verify_text(provider, "api-connection-test").await.is_err());
    };
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        tokio::join!(server, client);
    })
    .await
    .expect("key rotation fixture stalled");
}

pub(crate) struct Request {
    pub socket: TcpStream,
    pub line: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    pub(crate) async fn read(listener: &TcpListener, limit: usize) -> Self {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 1024];
        let end = loop {
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0 && bytes.len() + count <= limit);
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|chunk| chunk == b"\r\n\r\n") {
                break end;
            }
        };
        let mut lines = std::str::from_utf8(&bytes[..end]).unwrap().lines();
        let line = lines.next().unwrap().to_owned();
        let mut headers = HashMap::new();
        for field in lines {
            let (key, value) = field.split_once(':').unwrap();
            let previous = headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
            assert!(previous.is_none(), "duplicate request header {key}");
        }
        let length = headers
            .get("content-length")
            .map_or(0, |value| value.parse::<usize>().unwrap());
        let offset = end + 4;
        assert!(length <= limit - offset);
        let mut body = bytes.split_off(offset);
        let received = body.len();
        assert!(received <= length, "unexpected trailing request bytes");
        body.resize(length, 0);
        socket.read_exact(&mut body[received..]).await.unwrap();
        Self {
            socket,
            line,
            headers,
            body,
        }
    }

    pub(crate) fn url(&self, method: &str, expected_path: &str) -> Url {
        let fields: Vec<_> = self.line.split(' ').collect();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0], method);
        assert!(fields[1].starts_with('/'));
        assert_eq!(fields[2], "HTTP/1.1");
        let url = Url::parse(&format!("http://fixture.invalid{}", fields[1])).unwrap();
        assert_eq!(url.path(), expected_path);
        url
    }

    pub(crate) fn json_body(&self) -> Value {
        if self.body.is_empty() {
            assert!(self.line.starts_with("GET "), "missing JSON body");
            return Value::Null;
        }
        assert_eq!(self.headers["content-type"], "application/json");
        serde_json::from_slice(&self.body).expect("provider request body is JSON")
    }
}

pub(crate) async fn accept_json(
    listener: &TcpListener,
    line: &str,
    authorization: Option<&str>,
) -> (TcpStream, Value) {
    let request = Request::read(listener, 8_192).await;
    assert_eq!(request.line, line);
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        authorization
    );
    let body = request.json_body();
    (request.socket, body)
}

/// An intentionally longer declared length keeps the socket open for tests
/// which interrupt a stream before its final event.
pub(crate) async fn respond(
    socket: &mut TcpStream,
    status: u16,
    headers: &str,
    body: impl AsRef<[u8]>,
    length: usize,
) {
    let head = format!("HTTP/1.1 {status} fixture\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n");
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(body.as_ref()).await.unwrap();
}

pub(crate) async fn send_json(socket: &mut TcpStream, data: Value) {
    let body = data.to_string();
    respond(
        socket,
        200,
        "Content-Type: application/json\r\n",
        &body,
        body.len(),
    )
    .await;
}

pub(crate) async fn send_sse(socket: &mut TcpStream, body: impl AsRef<[u8]>, length: usize) {
    respond(
        socket,
        200,
        "Content-Type: text/event-stream\r\n",
        body,
        length,
    )
    .await;
}
