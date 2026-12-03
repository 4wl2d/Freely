use super::{ChatGptAuthError, ISSUER};
use crate::oauth::is_opaque;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{timeout, timeout_at, Instant};
use url::{form_urlencoded, Url};

const CALLBACK_PATH: &str = "/auth/callback";
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 16;
const MAX_PARAMETERS: usize = 32;
const HEADER_TIMEOUT: Duration = Duration::from_secs(3);
const REPLY_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) struct Loopback {
    listener: TcpListener,
    redirect_uri: Url,
    bound_at: Instant,
}

pub(super) struct BrowserCallback {
    pub(super) code: String,
    pub(super) issued_client_id: Option<String>,
}

impl Loopback {
    pub(super) async fn bind() -> Result<Self, ChatGptAuthError> {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| ChatGptAuthError::CallbackUnavailable)?;
        let bound_at = Instant::now();
        let address = listener
            .local_addr()
            .map_err(|_| ChatGptAuthError::CallbackUnavailable)?;
        let redirect_uri = Url::parse(&format!("http://{address}{CALLBACK_PATH}"))
            .map_err(|_| ChatGptAuthError::CallbackUnavailable)?;
        Ok(Self {
            listener,
            redirect_uri,
            bound_at,
        })
    }

    pub(super) fn redirect_uri(&self) -> &Url {
        &self.redirect_uri
    }

    pub(super) async fn receive(
        self,
        expected_state: &str,
        lifetime: Duration,
    ) -> Result<BrowserCallback, ChatGptAuthError> {
        let deadline = self
            .bound_at
            .checked_add(lifetime)
            .filter(|deadline| *deadline > Instant::now())
            .ok_or(ChatGptAuthError::TimedOut)?;
        timeout_at(deadline, self.receive_until_callback(expected_state))
            .await
            .map_err(|_| ChatGptAuthError::TimedOut)?
    }

    async fn receive_until_callback(
        self,
        expected_state: &str,
    ) -> Result<BrowserCallback, ChatGptAuthError> {
        let host = format!(
            "127.0.0.1:{}",
            self.redirect_uri
                .port()
                .ok_or(ChatGptAuthError::CallbackUnavailable)?
        );
        for _ in 0..MAX_CONNECTIONS {
            let (mut socket, _) = self
                .listener
                .accept()
                .await
                .map_err(|_| ChatGptAuthError::CallbackUnavailable)?;
            let request = timeout(HEADER_TIMEOUT, request_head(&mut socket))
                .await
                .ok()
                .flatten();
            let callback = request
                .as_deref()
                .and_then(|head| parse_callback(head, &host, expected_state));
            if let Some(callback) = callback {
                // Stop accepting another callback before telling the browser to return.
                drop(self.listener);
                reply(
                    &mut socket,
                    "200 OK",
                    "Sign-in response received. You can return to Freely.",
                )
                .await;
                return callback;
            }
            reply(&mut socket, "400 Bad Request", "Invalid sign-in callback.").await;
        }
        Err(ChatGptAuthError::InvalidCallback)
    }
}

async fn request_head(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut head = Vec::with_capacity(2048);
    let mut buffer = [0; 2048];
    while head.len() < MAX_REQUEST_BYTES {
        let goal = buffer.len().min(MAX_REQUEST_BYTES - head.len());
        let count = socket.read(&mut buffer[..goal]).await.ok()?;
        if count == 0 {
            return None;
        }
        let search_start = head.len().saturating_sub(3);
        head.extend_from_slice(&buffer[..count]);
        if let Some(end) = head[search_start..]
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
        {
            let end = search_start + end;
            if end + 4 != head.len() {
                return None;
            }
            head.truncate(end);
            return Some(head);
        }
    }
    None
}

fn parse_callback(
    head: &[u8],
    expected_host: &str,
    expected_state: &str,
) -> Option<Result<BrowserCallback, ChatGptAuthError>> {
    let mut lines = std::str::from_utf8(head).ok()?.split("\r\n");
    let mut request = lines.next()?.split(' ');
    let target = match (
        request.next(),
        request.next(),
        request.next(),
        request.next(),
    ) {
        (Some("GET"), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) => target,
        _ => return None,
    };
    let query = target.strip_prefix(CALLBACK_PATH)?.strip_prefix('?')?;
    if !query.bytes().all(valid_query_byte) {
        return None;
    }
    let mut host = None;
    let mut length = None;
    for line in lines {
        let (key, value) = line.split_once(':')?;
        if key.is_empty()
            || !key.bytes().all(header_token)
            || value.chars().any(|ch| ch.is_control() && ch != '\t')
        {
            return None;
        }
        let value = value.trim_matches([' ', '\t']);
        if key.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() {
                return None;
            }
        } else if key.eq_ignore_ascii_case("transfer-encoding")
            || (key.eq_ignore_ascii_case("content-length")
                && (value != "0" || length.replace(value).is_some()))
        {
            return None;
        }
    }
    if host != Some(expected_host) {
        return None;
    }
    let mut fields = query_fields(query)?;
    if fields.get("state").map(|state| state.as_ref()) != Some(expected_state)
        || fields.get("iss").is_some_and(|value| value != ISSUER)
    {
        return None;
    }
    if let Some(error) = fields.get("error") {
        if fields.contains_key("code") || !is_opaque(error, 128) {
            return None;
        }
        return Some(Err(if error == "access_denied" {
            ChatGptAuthError::Denied
        } else {
            ChatGptAuthError::InvalidCallback
        }));
    }
    let code = fields.remove("code").filter(|code| is_opaque(code, 4096))?;
    let issued_client_id = fields.remove("client_id");
    if issued_client_id
        .as_deref()
        .is_some_and(|id| !is_opaque(id, 1024))
    {
        return None;
    }
    Some(Ok(BrowserCallback {
        code: code.into_owned(),
        issued_client_id: issued_client_id.map(|id| id.into_owned()),
    }))
}

fn header_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&byte)
}

fn valid_query_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?%".contains(&byte)
}

fn query_fields(
    query: &str,
) -> Option<HashMap<std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>>> {
    let mut fields = HashMap::new();
    for (index, pair) in query.split('&').enumerate() {
        let (raw_key, _) = pair.split_once('=')?;
        if index >= MAX_PARAMETERS || raw_key.is_empty() {
            return None;
        }
        let mut bytes = pair.as_bytes().iter().copied();
        while let Some(byte) = bytes.next() {
            if byte == b'%'
                && (!bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                    || !bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit()))
            {
                return None;
            }
        }
        let (key, value) = form_urlencoded::parse(pair.as_bytes()).next()?;
        if key
            .chars()
            .chain(value.chars())
            .any(|ch| ch.is_control() || ch == '\u{fffd}')
            || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    Some(fields)
}

async fn reply(socket: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = timeout(REPLY_TIMEOUT, socket.write_all(response.as_bytes())).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = "opaque-test-state";
    const CODE: &str = "synthetic-code";

    #[tokio::test]
    async fn consumes_a_single_valid_callback_after_invalid_requests() {
        let listener = Loopback::bind().await.unwrap();
        let host = host(&listener);
        assert_eq!(
            listener.redirect_uri().as_str(),
            format!("http://{host}{CALLBACK_PATH}")
        );
        let receive = tokio::spawn(listener.receive(STATE, Duration::from_secs(5)));
        for (method, target, header) in [
            ("GET", "/favicon.ico", host.as_str()),
            (
                "GET",
                "/auth/callback?state=wrong&code=ignored",
                host.as_str(),
            ),
            (
                "GET",
                "/auth/callback?state=opaque-test-state&%73tate=opaque-test-state&code=ignored",
                host.as_str(),
            ),
            (
                "GET",
                "/auth/callback?state=opaque-test-state&code=invalid-%",
                host.as_str(),
            ),
            (
                "GET",
                "/auth/callback?state=opaque-test-state&code=bad%FF",
                host.as_str(),
            ),
            (
                "GET",
                "/auth/callback?state=opaque-test-state&code=ignored&iss=https://example.com",
                host.as_str(),
            ),
            (
                "GET",
                "/auth/callback?state=opaque-test-state&code=ignored",
                "localhost",
            ),
            (
                "POST",
                "/auth/callback?state=opaque-test-state&code=ignored",
                host.as_str(),
            ),
        ] {
            let response = request(&host, method, target, header).await;
            assert!(response.starts_with("HTTP/1.1 400 Bad Request"));
            assert!(!response.contains(STATE) && !response.contains("ignored"));
        }
        let response = request(
            &host,
            "GET",
            "/auth/callback?state=%6Fpaque-test-state&code=synthetic-code&client_id=oaiapp_fixture&iss=https%3A%2F%2Fauth.openai.com",
            &host,
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.contains("Cache-Control: no-store"));
        assert!(!response.contains(STATE) && !response.contains(CODE));
        let callback = receive.await.unwrap().unwrap();
        assert_eq!(callback.code, CODE);
        assert_eq!(callback.issued_client_id.as_deref(), Some("oaiapp_fixture"));
        assert!(TcpStream::connect(&host).await.is_err());
    }

    #[tokio::test]
    async fn accepts_denial_only_for_the_pending_state_and_without_a_code() {
        let listener = Loopback::bind().await.unwrap();
        let host = host(&listener);
        let receive = tokio::spawn(listener.receive(STATE, Duration::from_secs(5)));
        for target in [
            "/auth/callback?state=wrong&error=access_denied",
            "/auth/callback?state=opaque-test-state&error=access_denied&code=ignored",
        ] {
            assert!(request(&host, "GET", target, &host)
                .await
                .starts_with("HTTP/1.1 400"));
        }
        let denied = request(
            &host,
            "GET",
            "/auth/callback?state=opaque-test-state&error=access_denied&error_description=untrusted",
            &host,
        )
        .await;
        assert!(denied.starts_with("HTTP/1.1 200"));
        assert!(!denied.contains("untrusted"));
        assert!(matches!(
            receive.await.unwrap(),
            Err(ChatGptAuthError::Denied)
        ));
        assert!(TcpStream::connect(&host).await.is_err());
    }

    #[tokio::test]
    async fn cancellation_drops_an_active_listener_and_partial_request() {
        let listener = Loopback::bind().await.unwrap();
        let host = host(&listener);
        let receive = tokio::spawn(listener.receive(STATE, Duration::from_secs(30)));
        let mut socket = TcpStream::connect(&host).await.unwrap();
        socket
            .write_all(b"GET /auth/callback?state=")
            .await
            .unwrap();
        receive.abort();
        assert!(matches!(receive.await, Err(error) if error.is_cancelled()));
        assert!(TcpStream::connect(&host).await.is_err());
        let mut bytes = Vec::new();
        let result = timeout(Duration::from_secs(2), socket.read_to_end(&mut bytes)).await;
        assert!(result.is_ok() && bytes.is_empty());
    }

    #[tokio::test]
    async fn deadline_includes_a_partial_request_and_closes_the_listener() {
        let listener = Loopback::bind().await.unwrap();
        let host = host(&listener);
        let mut socket = TcpStream::connect(&host).await.unwrap();
        socket
            .write_all(b"GET /auth/callback?state=")
            .await
            .unwrap();
        let result = timeout(
            Duration::from_secs(2),
            listener.receive(STATE, Duration::from_millis(75)),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(ChatGptAuthError::TimedOut)));
        assert!(TcpStream::connect(&host).await.is_err());
    }

    fn host(listener: &Loopback) -> String {
        format!("127.0.0.1:{}", listener.redirect_uri().port().unwrap())
    }

    async fn request(address: &str, method: &str, target: &str, host: &str) -> String {
        timeout(Duration::from_secs(2), async {
            let mut socket = TcpStream::connect(address).await.unwrap();
            let request = format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\n\r\n");
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).await.unwrap();
            response
        })
        .await
        .unwrap()
    }
}
