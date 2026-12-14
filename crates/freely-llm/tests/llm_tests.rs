//! Public API checks. Keep the isolated vault probe at the crate root because
//! native CI selects this integration target and the exact test name.

use freely_llm::*;

mod grok_build;
mod responses;
mod xai_transport;

#[test]
fn oauth_pkce_generates_s256_and_validates_callback_state() {
    let mut cfg = SubscriptionClientConfiguration::default();
    assert_eq!(cfg.validate(), Err(OAuthError::RegistrationRequired));
    cfg.client_id = "freely-test-client".into();
    cfg.validate().unwrap();

    let pkce = PkceChallenge::generate();
    let auth_url = pkce
        .build_authorize_url("https://auth.x.ai/oauth2/authorize", &cfg)
        .unwrap();
    assert!(auth_url.as_str().contains("code_challenge_method=S256"));
    assert_eq!(
        pkce.validate_callback(&format!(
            "freely://oauth/callback?code=abc123&state={}",
            pkce.state
        )),
        Ok("abc123".into())
    );
    assert_eq!(
        pkce.validate_callback("freely://oauth/callback?code=abc123&state=wrong"),
        Err(OAuthError::InvalidCallback)
    );
    assert_eq!(
        pkce.validate_callback(&format!(
            "freely://oauth/callback?error=access_denied&state={}",
            pkce.state
        )),
        Err(OAuthError::Denied)
    );
    for query in [
        "code=one&code=two",
        "code=one&error=access_denied",
        "code=one&iss=https://issuer.invalid",
        "code=%0Abad",
    ] {
        let callback = format!("freely://oauth/callback?{query}&state={}", pkce.state);
        assert_eq!(
            pkce.validate_callback(&callback),
            Err(OAuthError::InvalidCallback)
        );
    }
    let callback = format!(
        "freely://oauth/callback?code=one&state={0}&state={0}",
        pkce.state
    );
    assert_eq!(
        pkce.validate_callback(&callback),
        Err(OAuthError::InvalidCallback)
    );
}

#[test]
fn credential_store_validates_and_roundtrips() {
    let mem = InMemoryCredentialStore::default();
    assert_eq!(mem.load().unwrap(), None);
    assert_eq!(
        mem.save("bad key with spaces"),
        Err(CredentialStoreError::InvalidCredential)
    );
    mem.save("xai-valid-key-0123").unwrap();
    assert_eq!(mem.load().unwrap().as_deref(), Some("xai-valid-key-0123"));
    mem.delete().unwrap();
    assert_eq!(mem.load().unwrap(), None);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
#[ignore = "writes one UUID-scoped synthetic item to the current user vault"]
fn isolated_native_api_key_vault_roundtrip() {
    let scope = uuid::Uuid::new_v4();
    #[cfg(target_os = "macos")]
    let store = macos_keychain::KeychainCredentialStore::new(
        format!("com.freely.roundtrip-test.{scope}"),
        "default",
    );
    #[cfg(target_os = "windows")]
    let store =
        windows_credman::WindowsCredentialStore::new(format!("Freely/roundtrip-test/{scope}"));
    struct Cleanup<'a>(&'a dyn CredentialStoring);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.delete();
        }
    }

    let _cleanup = Cleanup(&store);
    assert_eq!(store.load().unwrap(), None);
    store.save("synthetic-roundtrip-only").unwrap();
    assert_eq!(
        store.load().unwrap().as_deref(),
        Some("synthetic-roundtrip-only")
    );
    store.save("synthetic-updated").unwrap();
    assert_eq!(store.load().unwrap().as_deref(), Some("synthetic-updated"));
    store.delete().unwrap();
    assert_eq!(store.load().unwrap(), None);
    store.delete().unwrap();
}
