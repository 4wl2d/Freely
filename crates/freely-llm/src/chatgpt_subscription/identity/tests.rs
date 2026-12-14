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
    let initial_identity = verify_id_token(&initial_token, &jwks, CLIENT_ID, NONCE, NOW).unwrap();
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
    let initial_identity = verify_id_token(&initial_token, &jwks, CLIENT_ID, NONCE, NOW).unwrap();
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
