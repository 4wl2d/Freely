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
        let binding = original_binding.cloned().unwrap_or(IdentityBinding {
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
mod tests;

#[cfg(test)]
pub(super) mod fixtures;
