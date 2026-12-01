use std::collections::HashSet;

use aws_lc_rs::{
    constant_time::verify_slices_are_equal,
    signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Deserializer, Serialize};

use super::{ChatGptAuthError, ISSUER};

const TOKEN_BYTES: usize = 32_768;
const HEADER_BYTES: usize = 4_096;
const CLAIMS_BYTES: usize = 24_576;
const SIGNATURE_BYTES: usize = 512;
const JWKS_BYTES: usize = 1_048_576;
const MAX_KEYS: usize = 32;
const MAX_AUDIENCES: usize = 8;
const MAX_UNIX_SECOND: u64 = 253_402_300_799;

pub(super) struct VerifiedIdentity {
    pub(super) subject: String,
    pub(super) display_name: Option<String>,
    pub(super) email: Option<String>,
    pub(super) binding: IdentityBinding,
}

/// The account's original signed audience and authentication event.
#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdentityBinding {
    audience: Audience,
    authorized_party: Option<String>,
    auth_time: Option<u64>,
}

impl IdentityBinding {
    pub(super) fn valid_for(&self, client_id: &str, now_unix: u64) -> bool {
        valid_identifier(client_id, 1_024)
            && self
                .audience
                .includes(client_id, self.authorized_party.as_deref())
            && self
                .auth_time
                .is_none_or(|time| time <= now_unix.min(MAX_UNIX_SECOND))
    }
}

pub(super) fn verify_id_token(
    jwt: &str,
    jwks: &[u8],
    client_id: &str,
    nonce: &str,
    now_unix: u64,
) -> Result<VerifiedIdentity, ChatGptAuthError> {
    let claims =
        checked_claims(jwt, jwks, client_id, now_unix).ok_or(ChatGptAuthError::InvalidIdentity)?;
    if !matches_nonce(claims.nonce.as_deref(), nonce, false) {
        return Err(ChatGptAuthError::InvalidIdentity);
    }
    claims
        .into_verified(None)
        .ok_or(ChatGptAuthError::InvalidIdentity)
}

pub(super) fn verify_refreshed_id_token(
    jwt: &str,
    jwks: &[u8],
    client_id: &str,
    expected_subject: &str,
    original_nonce: &str,
    original_binding: &IdentityBinding,
    now_unix: u64,
) -> Result<VerifiedIdentity, ChatGptAuthError> {
    if !original_binding.valid_for(client_id, now_unix) {
        return Err(ChatGptAuthError::InvalidIdentity);
    }
    let claims =
        checked_claims(jwt, jwks, client_id, now_unix).ok_or(ChatGptAuthError::InvalidIdentity)?;
    if claims.sub != expected_subject
        || claims.iat.is_none()
        || !matches_nonce(claims.nonce.as_deref(), original_nonce, true)
        || claims.aud != original_binding.audience
        || claims.azp != original_binding.authorized_party
        || claims
            .auth_time
            .is_some_and(|time| original_binding.auth_time != Some(time))
    {
        return Err(ChatGptAuthError::InvalidIdentity);
    }
    // Optional refresh claims never replace the binding from the interactive sign-in.
    claims
        .into_verified(Some(original_binding))
        .ok_or(ChatGptAuthError::InvalidIdentity)
}

fn checked_claims(jwt: &str, jwks: &[u8], client_id: &str, now_unix: u64) -> Option<Claims> {
    if jwt.len() > TOKEN_BYTES || jwks.len() > JWKS_BYTES || !valid_identifier(client_id, 1_024) {
        return None;
    }

    let (signing_input, encoded_signature) = jwt.rsplit_once('.')?;
    let (encoded_header, encoded_claims) = signing_input.split_once('.')?;
    let header: Header = serde_json::from_slice(&decode(encoded_header, HEADER_BYTES)?).ok()?;
    if header.alg != "RS256"
        || header.typ.as_deref().is_some_and(|kind| kind != "JWT")
        || !valid_identifier(&header.kid, 256)
    {
        return None;
    }

    let signature = decode(encoded_signature, SIGNATURE_BYTES)?;
    let keys: Jwks = serde_json::from_slice(jwks).ok()?;
    let key = keys.key_for(&header.kid)?;
    if key.kty != "RSA"
        || key.alg.as_deref().is_some_and(|alg| alg != "RS256")
        || key.use_.as_deref().is_some_and(|use_| use_ != "sig")
        || key
            .key_ops
            .as_ref()
            .is_some_and(|ops| !ops.iter().any(|op| op == "verify"))
    {
        return None;
    }
    let modulus = decode(key.n.as_deref()?, 520)?;
    let exponent = decode(key.e.as_deref()?, 16)?;
    let modulus = unsigned_bytes(&modulus);
    let exponent = unsigned_bytes(&exponent);
    if !matches!(modulus.len(), 256 | 384 | 512)
        || modulus[0] & 0x80 == 0
        || exponent != [1, 0, 1]
        || signature.len() != modulus.len()
    {
        return None;
    }
    RsaPublicKeyComponents {
        n: modulus,
        e: exponent,
    }
    .verify(
        &RSA_PKCS1_2048_8192_SHA256,
        signing_input.as_bytes(),
        &signature,
    )
    .ok()?;

    let claims: Claims = serde_json::from_slice(&decode(encoded_claims, CLAIMS_BYTES)?).ok()?;
    if claims.iss != ISSUER
        || !claims.aud.includes(client_id, claims.azp.as_deref())
        || !(now_unix < claims.exp && claims.exp <= MAX_UNIX_SECOND)
        || claims.nbf.is_some_and(|timestamp| timestamp > now_unix)
        || claims.iat.is_some_and(|time| time > now_unix)
        || claims
            .auth_time
            .is_some_and(|time| time > claims.iat.unwrap_or(now_unix))
        || !valid_identifier(&claims.sub, 1_024)
    {
        return None;
    }
    Some(claims)
}

fn matches_nonce(claim: Option<&str>, expected: &str, allow_missing: bool) -> bool {
    valid_identifier(expected, 256)
        && match claim {
            None => allow_missing,
            Some(nonce) => {
                valid_identifier(nonce, 256)
                    && verify_slices_are_equal(nonce.as_bytes(), expected.as_bytes()).is_ok()
            }
        }
}

fn decode(encoded: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if encoded.is_empty() || encoded.len() > max_bytes.div_ceil(3) * 4 {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    (decoded.len() <= max_bytes).then_some(decoded)
}

fn unsigned_bytes(bytes: &[u8]) -> &[u8] {
    let leading_zeroes = bytes.iter().take_while(|&&byte| byte == 0).count();
    &bytes[leading_zeroes..]
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn valid_display(value: &str) -> bool {
    value.len() <= 1_024 && !value.chars().any(char::is_control)
}

fn checked_display(value: Option<String>) -> Option<Option<String>> {
    let value = value.filter(|text| !text.is_empty());
    value.as_deref().is_none_or(valid_display).then_some(value)
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    alg: String,
    kid: String,
    #[serde(default, deserialize_with = "present")]
    typ: Option<String>,
}

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

impl Jwks {
    fn key_for(&self, kid: &str) -> Option<&Jwk> {
        if self.keys.len() > MAX_KEYS {
            return None;
        }
        let mut seen = HashSet::with_capacity(self.keys.len());
        let mut selected = None;
        for key in &self.keys {
            if !valid_identifier(&key.kid, 256) || !seen.insert(key.kid.as_str()) {
                return None;
            }
            if key.kid == kid {
                selected = Some(key);
            }
        }
        selected
    }
}

#[derive(Deserialize)]
struct Jwk {
    kid: String,
    kty: String,
    #[serde(default, deserialize_with = "present")]
    alg: Option<String>,
    #[serde(rename = "use", default, deserialize_with = "present")]
    use_: Option<String>,
    #[serde(default, deserialize_with = "present")]
    key_ops: Option<Vec<String>>,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    #[serde(default, deserialize_with = "present")]
    azp: Option<String>,
    sub: String,
    exp: u64,
    #[serde(default, deserialize_with = "present")]
    nbf: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    iat: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    auth_time: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    nonce: Option<String>,
    name: Option<String>,
    email: Option<String>,
}

impl Claims {
    fn into_verified(self, original_binding: Option<&IdentityBinding>) -> Option<VerifiedIdentity> {
        let binding = original_binding
            .cloned()
            .unwrap_or_else(|| IdentityBinding {
                audience: self.aud,
                authorized_party: self.azp,
                auth_time: self.auth_time,
            });
        Some(VerifiedIdentity {
            subject: self.sub,
            display_name: checked_display(self.name)?,
            email: checked_display(self.email)?,
            binding,
        })
    }
}

#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn includes(&self, client_id: &str, authorized_party: Option<&str>) -> bool {
        if authorized_party.is_some_and(|party| party != client_id) {
            return false;
        }
        match self {
            Self::One(value) => value == client_id,
            Self::Many(values) => {
                let mut seen = HashSet::with_capacity(values.len().min(MAX_AUDIENCES));
                values.len() <= MAX_AUDIENCES
                    && (values.len() == 1 || authorized_party.is_some())
                    && values.iter().all(|value| {
                        !value.is_empty() && valid_display(value) && seen.insert(value.as_str())
                    })
                    && seen.contains(client_id)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{
        fixtures::{claims, signer, HEADER},
        verify_id_token, verify_refreshed_id_token, ChatGptAuthError, IdentityBinding, JWKS_BYTES,
        MAX_UNIX_SECOND, TOKEN_BYTES,
    };

    const CLIENT_ID: &str = "oaiapp_fixture";
    const SUBJECT: &str = "synthetic-subject";
    const NONCE: &str = "synthetic-nonce";
    const NOW: u64 = 1_780_000_000;

    #[test]
    fn validates_signed_identity_and_keeps_display_claims_separate() {
        let token = signer().token(CLIENT_ID, NONCE, SUBJECT, NOW);
        let identity = verify_id_token(&token, &signer().jwks(), CLIENT_ID, NONCE, NOW).unwrap();
        assert_eq!(identity.subject, SUBJECT);
        assert_eq!(identity.display_name.as_deref(), Some("Тестовый аккаунт"));
        assert_eq!(
            identity.email.as_deref(),
            Some("test-account@example.invalid")
        );

        let mut payload = claims(CLIENT_ID, NONCE, SUBJECT, NOW);
        payload["aud"] = json!([CLIENT_ID, "another-audience"]);
        payload["azp"] = json!(CLIENT_ID);
        let token = signer().sign(HEADER, &payload.to_string());
        assert!(verify_id_token(&token, &signer().jwks(), CLIENT_ID, NONCE, NOW).is_ok());
    }

    #[test]
    fn rejects_mismatched_claims_even_with_a_valid_signature() {
        let original = claims(CLIENT_ID, NONCE, SUBJECT, NOW);
        let jwks = signer().jwks();
        for (claim, value) in [
            ("iss", json!("https://example.invalid")),
            ("aud", json!("unrelated-client")),
            ("aud", json!([CLIENT_ID, "another-audience"])),
            ("aud", json!([CLIENT_ID, CLIENT_ID])),
            ("azp", json!("unrelated-client")),
            ("azp", Value::Null),
            ("sub", json!("")),
            ("sub", json!("not\u{0000}eligible")),
            ("exp", json!(NOW)),
            ("exp", json!(MAX_UNIX_SECOND + 1)),
            ("nbf", json!(NOW + 1)),
            ("nonce", json!("previous-attempt")),
            ("email", json!("synthetic\r\nmetadata")),
        ] {
            let mut payload = original.clone();
            payload[claim] = value;
            let token = signer().sign(HEADER, &payload.to_string());
            assert!(
                matches!(
                    verify_id_token(&token, &jwks, CLIENT_ID, NONCE, NOW),
                    Err(ChatGptAuthError::InvalidIdentity)
                ),
                "accepted {claim}"
            );
        }
        let mut payload = original.clone();
        payload.as_object_mut().unwrap().remove("nonce");
        assert_invalid(&signer().sign(HEADER, &payload.to_string()), &jwks);
        let mut duplicate = original.to_string();
        duplicate.pop();
        duplicate.push_str(r#","sub":"duplicate"}"#);
        assert_invalid(&signer().sign(HEADER, &duplicate), &jwks);
    }

    #[test]
    fn rejects_untrusted_key_material_ambiguous_keys_and_invalid_signatures() {
        let payload = claims(CLIENT_ID, NONCE, SUBJECT, NOW).to_string();
        let jwks = signer().jwks();
        for header in [
            r#"{"alg":"HS256","kid":"synthetic-openai-key"}"#,
            r#"{"alg":"RS256","kid":"synthetic-openai-key","jku":"https://example.invalid"}"#,
            r#"{"alg":"RS256","kid":"synthetic-openai-key","jwk":{}}"#,
            r#"{"alg":"RS256","kid":"synthetic-openai-key","crit":["b64"],"b64":false}"#,
            r#"{"alg":"RS256","kid":"synthetic-openai-key","typ":null}"#,
            r#"{"alg":"RS256","kid":"unknown-key"}"#,
        ] {
            assert_invalid(&signer().sign(header, &payload), &jwks);
        }

        let token = signer().token(CLIENT_ID, NONCE, SUBJECT, NOW);
        let mut different_signature = token.into_bytes();
        let signature_start = different_signature
            .iter()
            .rposition(|&byte| byte == b'.')
            .unwrap()
            + 1;
        let first = &mut different_signature[signature_start];
        *first = if *first == b'A' { b'B' } else { b'A' };
        assert_invalid(std::str::from_utf8(&different_signature).unwrap(), &jwks);

        let mut keys: Value = serde_json::from_slice(&jwks).unwrap();
        let duplicate = keys["keys"][0].clone();
        keys["keys"].as_array_mut().unwrap().push(duplicate);
        assert_invalid(
            &signer().sign(HEADER, &payload),
            &serde_json::to_vec(&keys).unwrap(),
        );
    }

    #[test]
    fn rejects_oversized_tokens_and_key_sets() {
        let token = signer().token(CLIENT_ID, NONCE, SUBJECT, NOW);
        assert_invalid(&"x".repeat(TOKEN_BYTES + 1), &signer().jwks());
        assert_invalid(&token, &vec![b' '; JWKS_BYTES + 1]);
    }

    #[test]
    fn refreshed_id_token_reuses_the_original_binding_despite_optional_claims() {
        let jwks = signer().jwks();
        let mut initial = claims(CLIENT_ID, NONCE, SUBJECT, NOW);
        initial["auth_time"] = json!(NOW - 5);
        initial["aud"] = json!([CLIENT_ID, "original-audience"]);
        initial["azp"] = json!(CLIENT_ID);
        let initial_token = signer().sign(HEADER, &initial.to_string());
        let initial_identity =
            verify_id_token(&initial_token, &jwks, CLIENT_ID, NONCE, NOW).unwrap();
        let saved_binding = serde_json::to_vec(&initial_identity.binding).unwrap();
        let saved_binding: IdentityBinding = serde_json::from_slice(&saved_binding).unwrap();
        assert!(saved_binding.valid_for(CLIENT_ID, NOW));
        assert!(!saved_binding.valid_for("oaiapp_another", NOW));
        assert!(!saved_binding.valid_for(CLIENT_ID, NOW - 6));

        let refresh_time = NOW + 3_600;
        let mut renewed = initial;
        renewed["iat"] = json!(refresh_time);
        renewed["exp"] = json!(refresh_time + 3_600);
        for omit_optional_claims in [false, true] {
            if omit_optional_claims {
                let object = renewed.as_object_mut().unwrap();
                object.remove("nonce");
                object.remove("auth_time");
            }
            let renewed_token = signer().sign(HEADER, &renewed.to_string());
            let identity = verify_refreshed_id_token(
                &renewed_token,
                &jwks,
                CLIENT_ID,
                SUBJECT,
                NONCE,
                &saved_binding,
                refresh_time,
            )
            .unwrap();
            assert_eq!(identity.subject, SUBJECT);
            assert!(identity.binding == initial_identity.binding);
        }
    }

    #[test]
    fn refreshed_id_token_rejects_changed_identity_and_invalid_times() {
        let jwks = signer().jwks();
        let mut initial = claims(CLIENT_ID, NONCE, SUBJECT, NOW);
        initial["auth_time"] = json!(NOW - 5);
        initial["aud"] = json!([CLIENT_ID, "original-audience"]);
        initial["azp"] = json!(CLIENT_ID);
        let initial_token = signer().sign(HEADER, &initial.to_string());
        let initial_identity =
            verify_id_token(&initial_token, &jwks, CLIENT_ID, NONCE, NOW).unwrap();
        let refresh_time = NOW + 3_600;
        let mut renewed = initial;
        renewed["iat"] = json!(refresh_time);
        renewed["exp"] = json!(refresh_time + 3_600);

        let verify = |claims: &Value| {
            let token = signer().sign(HEADER, &claims.to_string());
            verify_refreshed_id_token(
                &token,
                &jwks,
                CLIENT_ID,
                SUBJECT,
                NONCE,
                &initial_identity.binding,
                refresh_time,
            )
        };
        for (claim, value) in [
            ("iss", json!("https://example.invalid")),
            ("sub", json!("another-subject")),
            ("aud", json!(CLIENT_ID)),
            ("aud", json!([CLIENT_ID, "another-audience"])),
            ("aud", json!(["original-audience", CLIENT_ID])),
            ("azp", json!("oaiapp_another")),
            ("iat", Value::Null),
            ("iat", json!(refresh_time + 1)),
            ("exp", json!(refresh_time)),
            ("nbf", json!(refresh_time + 1)),
            ("auth_time", json!(NOW - 1)),
            ("nonce", json!("another-nonce")),
            ("nonce", Value::Null),
        ] {
            let mut payload = renewed.clone();
            payload[claim] = value;
            assert!(
                matches!(verify(&payload), Err(ChatGptAuthError::InvalidIdentity)),
                "accepted {claim}"
            );
        }
        let mut no_iat = renewed;
        no_iat.as_object_mut().unwrap().remove("iat");
        assert!(matches!(
            verify(&no_iat),
            Err(ChatGptAuthError::InvalidIdentity)
        ));
    }

    #[test]
    fn refreshed_id_token_cannot_add_unbound_authentication_time_or_authorized_party() {
        let jwks = signer().jwks();
        let initial_token = signer().token(CLIENT_ID, NONCE, SUBJECT, NOW);
        let initial = verify_id_token(&initial_token, &jwks, CLIENT_ID, NONCE, NOW).unwrap();
        for (claim, value) in [("auth_time", json!(NOW)), ("azp", json!(CLIENT_ID))] {
            let mut payload = claims(CLIENT_ID, NONCE, SUBJECT, NOW);
            payload[claim] = value;
            let token = signer().sign(HEADER, &payload.to_string());
            assert!(matches!(
                verify_refreshed_id_token(
                    &token,
                    &jwks,
                    CLIENT_ID,
                    SUBJECT,
                    NONCE,
                    &initial.binding,
                    NOW
                ),
                Err(ChatGptAuthError::InvalidIdentity)
            ));
        }
    }

    fn assert_invalid(token: &str, keys: &[u8]) {
        assert!(matches!(
            verify_id_token(token, keys, CLIENT_ID, NONCE, NOW),
            Err(ChatGptAuthError::InvalidIdentity)
        ));
    }
}

#[cfg(test)]
pub(super) mod fixtures {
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
}
