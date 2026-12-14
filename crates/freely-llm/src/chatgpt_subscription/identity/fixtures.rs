use std::sync::OnceLock;

use aws_lc_rs::{
    rand::SystemRandom,
    rsa::KeySize,
    signature::{KeyPair, RsaKeyPair, RSA_PKCS1_SHA256},
};
use serde_json::{json, Value};

use super::{unsigned_bytes, ISSUER, URL_SAFE_NO_PAD};
use base64::Engine as _;

pub(crate) const HEADER: &str = r#"{"alg":"RS256","kid":"synthetic-openai-key","typ":"JWT"}"#;

pub(crate) struct Signer(RsaKeyPair);

pub(crate) fn signer() -> &'static Signer {
    static FIXTURE: OnceLock<Signer> = OnceLock::new();
    FIXTURE.get_or_init(|| Signer(RsaKeyPair::generate(KeySize::Rsa2048).unwrap()))
}

impl Signer {
    pub(crate) fn jwks(&self) -> Vec<u8> {
        let public_key = self.0.public_key();
        let mut der = public_key.as_ref();
        let mut components = fixture_der_field(&mut der, 0x30);
        let modulus = unsigned_bytes(fixture_der_field(&mut components, 0x02));
        let exponent = unsigned_bytes(fixture_der_field(&mut components, 0x02));
        assert!(components.is_empty() && der.is_empty());
        serde_json::to_vec(&json!({
            "keys": [{
                "alg": "RS256",
                "kid": "synthetic-openai-key",
                "kty": "RSA",
                "use": "sig",
                "n": URL_SAFE_NO_PAD.encode(modulus),
                "e": URL_SAFE_NO_PAD.encode(exponent),
            }]
        }))
        .unwrap()
    }

    pub(crate) fn token(
        &self,
        client_id: &str,
        nonce: &str,
        subject: &str,
        now_unix: u64,
    ) -> String {
        self.sign(
            HEADER,
            &claims(client_id, nonce, subject, now_unix).to_string(),
        )
    }

    pub(crate) fn sign(&self, header: &str, claims: &str) -> String {
        let encoded_header = URL_SAFE_NO_PAD.encode(header);
        let encoded_claims = URL_SAFE_NO_PAD.encode(claims);
        let signing_input = format!("{encoded_header}.{encoded_claims}");
        let mut signature = vec![0; self.0.public_modulus_len()];
        self.0
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing_input.as_bytes(),
                &mut signature,
            )
            .unwrap();
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

// Decode only the sequence and integers emitted by the fixture key generator.
fn fixture_der_field<'a>(der: &mut &'a [u8], tag: u8) -> &'a [u8] {
    assert_eq!(der[0], tag);
    let marker = der[1];
    let (length, offset) = match marker {
        0..=127 => (usize::from(marker), 2),
        0x81 => (usize::from(der[2]), 3),
        0x82 => (usize::from(u16::from_be_bytes([der[2], der[3]])), 4),
        _ => panic!("unexpected fixture DER length"),
    };
    let (value, rest) = der[offset..].split_at(length);
    *der = rest;
    value
}

pub(crate) fn claims(client_id: &str, nonce: &str, subject: &str, now_unix: u64) -> Value {
    json!({
        "iss": ISSUER,
        "aud": client_id,
        "sub": subject,
        "nonce": nonce,
        "iat": now_unix,
        "exp": now_unix + 3_600,
        "name": "Тестовый аккаунт",
        "email": "test-account@example.invalid",
    })
}
