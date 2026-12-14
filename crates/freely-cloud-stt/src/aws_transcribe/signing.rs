use super::{AwsTranscribeCredentials, SAMPLE_RATE};
use aws_lc_rs::{digest, hmac};
use chrono::{DateTime, Utc};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use zeroize::Zeroizing;

pub(super) const PATH: &str = "/stream-transcription-websocket";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const PRESIGN_SECONDS: &str = "60";
const URI_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(super) fn presign(
    host: &str,
    region: &str,
    language_code: &str,
    language_model: Option<&str>,
    credentials: &AwsTranscribeCredentials,
    now: DateTime<Utc>,
) -> Zeroizing<String> {
    let day = now.format("%Y%m%d").to_string();
    let timestamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let scope = format!("{day}/{region}/transcribe/aws4_request");
    let credential = Zeroizing::new(format!("{}/{scope}", credentials.access_key_id.as_str()));
    let sample_rate = SAMPLE_RATE.to_string();
    let mut parameters = vec![
        ("X-Amz-Algorithm", ALGORITHM),
        ("X-Amz-Credential", credential.as_str()),
        ("X-Amz-Date", timestamp.as_str()),
        ("X-Amz-Expires", PRESIGN_SECONDS),
        ("X-Amz-SignedHeaders", "host"),
        ("language-code", language_code),
        ("media-encoding", "pcm"),
        ("sample-rate", sample_rate.as_str()),
    ];
    if let Some(token) = &credentials.session_token {
        parameters.push(("X-Amz-Security-Token", token.as_str()));
    }
    if let Some(model) = language_model {
        parameters.push(("language-model-name", model));
    }
    parameters.sort_unstable_by_key(|&(name, _)| name);
    let mut query = Zeroizing::new(String::new());
    for (index, (name, value)) in parameters.into_iter().enumerate() {
        if index != 0 {
            query.push('&');
        }
        query.push_str(name);
        query.push('=');
        let escaped = Zeroizing::new(utf8_percent_encode(value, URI_ENCODE_SET).to_string());
        query.push_str(&escaped);
    }

    // AWS Transcribe's WebSocket signer hashes the empty GET payload and
    // signs the Host header including the service's explicit :8443 port.
    let canonical = Zeroizing::new(format!(
        "GET\n{PATH}\n{}\nhost:{host}\n\nhost\n{}",
        query.as_str(),
        digest_hex(b""),
    ));
    let to_sign = format!(
        "{ALGORITHM}\n{timestamp}\n{scope}\n{}",
        digest_hex(canonical.as_bytes())
    );
    let key = Zeroizing::new(format!("AWS4{}", credentials.secret_access_key.as_str()));
    let dated = derive(key.as_bytes(), day.as_bytes());
    let regional = derive(&dated[..], region.as_bytes());
    let service = derive(&regional[..], b"transcribe");
    let signing = derive(&service[..], b"aws4_request");
    let signature = Zeroizing::new(hex(&derive(&signing[..], to_sign.as_bytes())[..]));
    Zeroizing::new(format!(
        "wss://{host}{PATH}?{}&X-Amz-Signature={}",
        query.as_str(),
        signature.as_str()
    ))
}

fn digest_hex(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

fn derive(key: &[u8], value: &[u8]) -> Zeroizing<[u8; 32]> {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), value);
    let mut result = Zeroizing::new([0; 32]);
    result.copy_from_slice(tag.as_ref());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_host_port_and_ordered_query_with_temporary_credentials() {
        let auth = AwsTranscribeCredentials::new("EXAMPLEACCESS", "test-secret+base", Some("F+/="))
            .unwrap();
        let now = "2025-01-02T03:04:05Z".parse().unwrap();
        let url = presign(
            "transcribestreaming.us-west-2.amazonaws.com:8443",
            "us-west-2",
            "en-US",
            Some("work-room"),
            &auth,
            now,
        );
        assert!(url.contains(
            "X-Amz-Credential=EXAMPLEACCESS%2F20250102%2Fus-west-2%2Ftranscribe%2Faws4_request"
        ));
        assert!(url.contains("X-Amz-Security-Token=F%2B%2F%3D&X-Amz-SignedHeaders=host"));
        assert!(url.contains("language-code=en-US&language-model-name=work-room&media-encoding=pcm&sample-rate=16000"));
        // Independent HMAC/SHA256 fixture computed with Python's stdlib.
        assert!(url.ends_with(
            "X-Amz-Signature=705c7175cc958fe3dd58ce92f9cedd9ed8efb95c981c79ed3580ee976b326a21"
        ));
        assert!(!url.contains("test-secret+base"));
    }
}
