//! Sensitive API-key headers and bounded HTTP responses.
//! Adapters choose the authentication scheme and recipient before connecting.

use freely_stt::CloudSpeechError;
use reqwest::{header::HeaderValue, Response};
use zeroize::Zeroizing;

pub(super) fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && value.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn valid_bearer_token(token: &[u8]) -> bool {
    !token.is_empty()
        && token.iter().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
        })
}

pub(super) fn api_key_header(prefix: &str, key: &str) -> Result<HeaderValue, CloudSpeechError> {
    if !valid_identifier(key, 4_096) {
        return Err(CloudSpeechError::Authentication);
    }
    let value = Zeroizing::new(format!("{prefix}{key}"));
    let mut header = HeaderValue::from_str(&value).map_err(|_| CloudSpeechError::Authentication)?;
    header.set_sensitive(true);
    Ok(header)
}

pub(super) fn status_error(status: u16) -> CloudSpeechError {
    match status {
        300..=399 => CloudSpeechError::RedirectDenied,
        401 | 403 => CloudSpeechError::Authentication,
        408 | 504 => CloudSpeechError::TimedOut,
        429 => CloudSpeechError::RateLimited,
        500..=599 => CloudSpeechError::Unavailable,
        _ => CloudSpeechError::Rejected,
    }
}

pub(super) async fn bounded_response(
    mut response: Response,
    limit: usize,
    classify: fn(reqwest::Error) -> CloudSpeechError,
) -> Result<Vec<u8>, CloudSpeechError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(CloudSpeechError::Protocol);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(classify)? {
        if chunk.len() > limit - body.len() {
            return Err(CloudSpeechError::Protocol);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scheme_keeps_the_key_out_of_debug_output() {
        for prefix in ["", "Bearer ", "Token "] {
            let header = api_key_header(prefix, "synthetic-credential").unwrap();
            assert!(header.is_sensitive());
            assert!(!format!("{header:?}").contains("synthetic-credential"));
            assert_eq!(
                header.to_str().unwrap(),
                format!("{prefix}synthetic-credential")
            );
            for invalid in ["", " ", "a\r\nb", "leading space", &"a".repeat(4097)] {
                assert_eq!(
                    api_key_header(prefix, invalid),
                    Err(CloudSpeechError::Authentication)
                );
            }
        }
    }
}
