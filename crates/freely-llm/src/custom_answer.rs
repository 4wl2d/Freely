use crate::compatible_chat::{CompatibleChatConnection, CompatibleChatError};
use crate::credentials::{validate_credential, CredentialStoreError, InMemoryCredentialStore};
use crate::desktop_api_answer::verify_text;
use crate::{CredentialStoring, LlmError, LlmProviding, SharedRequestBudget};
use freely_storage::{CustomAnswerEndpoint, CustomAnswerSettings};
use std::sync::Arc;

/// A key store bound to the entire canonical API base and the saved credential ID.
#[derive(Clone)]
pub struct CustomAnswerCredentialStore {
    endpoint: CustomAnswerEndpoint,
    store: Arc<dyn CredentialStoring>,
}

impl CredentialStoring for CustomAnswerCredentialStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        self.store.load()
    }

    fn save(&self, credential: &str) -> Result<(), CredentialStoreError> {
        self.store.save(credential)
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        self.store.delete()
    }
}

#[cfg(target_os = "macos")]
pub fn desktop_custom_answer_keychain(
    endpoint: &CustomAnswerEndpoint,
    interaction: Option<Arc<crate::macos_keychain::KeychainInteraction>>,
) -> Option<CustomAnswerCredentialStore> {
    use crate::credential_scope_digest;
    use crate::macos_keychain::KeychainCredentialStore;

    endpoint.parsed_base()?;
    let id = endpoint.auth.credential_id()?;
    let recipient = credential_scope_digest(&endpoint.base_url);
    let store = KeychainCredentialStore::new(
        format!("local.freely.desktop.answer.custom.{recipient}"),
        id.to_string(),
    );
    let store = match interaction {
        Some(interaction) => store.with_interaction(interaction),
        None => store,
    };
    Some(CustomAnswerCredentialStore {
        endpoint: endpoint.clone(),
        store: Arc::new(store),
    })
}

#[cfg(target_os = "macos")]
pub fn desktop_custom_answer_credential_store(
    endpoint: &CustomAnswerEndpoint,
) -> Option<CustomAnswerCredentialStore> {
    desktop_custom_answer_keychain(endpoint, None)
}

#[cfg(target_os = "windows")]
pub fn desktop_custom_answer_credential_store(
    endpoint: &CustomAnswerEndpoint,
) -> Option<CustomAnswerCredentialStore> {
    use crate::credential_scope_digest;
    use crate::windows_credman::WindowsCredentialStore;

    endpoint.parsed_base()?;
    let id = endpoint.auth.credential_id()?;
    let recipient = credential_scope_digest(&endpoint.base_url);
    let store =
        WindowsCredentialStore::new(format!("Freely/Desktop/answer/custom/{recipient}/{id}"));
    Some(CustomAnswerCredentialStore {
        endpoint: endpoint.clone(),
        store: Arc::new(store),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomAnswerBilling {
    EndpointManaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomAnswerDisclosure<'a> {
    pub base_url: &'a str,
    pub sends_api_key: bool,
    pub sends_meeting_text: bool,
    pub billing: CustomAnswerBilling,
}

#[derive(Clone)]
pub struct CustomAnswerConnection {
    endpoint: CustomAnswerEndpoint,
    connection: CompatibleChatConnection,
}

impl CustomAnswerConnection {
    pub fn new(
        endpoint: &CustomAnswerEndpoint,
        credentials: Option<CustomAnswerCredentialStore>,
    ) -> Result<Self, LlmError> {
        let base = endpoint.parsed_base().ok_or_else(invalid_endpoint)?;
        match (endpoint.auth.credential_id(), credentials.as_ref()) {
            (Some(_), Some(credentials)) if &credentials.endpoint == endpoint => {}
            (Some(_), None) => {
                return Err(LlmError::CustomAnswer(
                    CompatibleChatError::MissingCredential,
                ))
            }
            (None, None) => {}
            _ => return Err(invalid_endpoint()),
        }
        Ok(Self {
            endpoint: endpoint.clone(),
            connection: CompatibleChatConnection::custom(
                base,
                credentials.map(|scoped| scoped.store),
            ),
        })
    }

    /// Use the newly entered key for catalogue and synthetic probe before saving it.
    pub fn with_api_key(endpoint: &CustomAnswerEndpoint, key: &str) -> Result<Self, LlmError> {
        let key = validate_credential(key)
            .map_err(|_| LlmError::CustomAnswer(CompatibleChatError::MissingCredential))?;
        Self::new(
            endpoint,
            Some(CustomAnswerCredentialStore {
                endpoint: endpoint.clone(),
                store: Arc::new(InMemoryCredentialStore::new(Some(key.to_owned()))),
            }),
        )
    }

    /// Used before any test or meeting submission to show the selected recipient.
    pub fn disclosure(&self) -> CustomAnswerDisclosure<'_> {
        CustomAnswerDisclosure {
            base_url: &self.endpoint.base_url,
            sends_api_key: self.endpoint.auth.credential_id().is_some(),
            sends_meeting_text: true,
            billing: CustomAnswerBilling::EndpointManaged,
        }
    }

    pub async fn models(&self) -> Result<Vec<String>, LlmError> {
        self.connection
            .provider("", Arc::default(), None)
            .models()
            .await
    }

    /// Tests only the exact model offered by this endpoint using synthetic text.
    pub async fn verify(&self, exact_model: &str) -> Result<CustomAnswerSettings, LlmError> {
        let verified = CustomAnswerSettings::new(self.endpoint.clone(), exact_model.to_owned())
            .map_err(|_| LlmError::CustomAnswer(CompatibleChatError::InvalidConfiguration))?;
        if !self
            .models()
            .await?
            .iter()
            .any(|model| model == exact_model)
        {
            return Err(LlmError::CustomAnswer(
                CompatibleChatError::ModelUnavailable,
            ));
        }
        let provider = self
            .connection
            .provider(exact_model, Arc::default(), Some(128));
        verify_text(&provider, "custom-answer-test").await?;
        Ok(verified)
    }

    pub fn answer_provider(
        &self,
        saved: &CustomAnswerSettings,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<Arc<dyn LlmProviding>, LlmError> {
        self.meeting_provider(saved, budget, &freely_storage::AiPreferences::default())
    }

    pub fn meeting_provider(
        &self,
        saved: &CustomAnswerSettings,
        budget: Arc<SharedRequestBudget>,
        ai: &freely_storage::AiPreferences,
    ) -> Result<Arc<dyn LlmProviding>, LlmError> {
        if saved.endpoint != self.endpoint || !saved.valid() {
            return Err(invalid_endpoint());
        }
        Ok(Arc::new(
            self.connection
                .provider(&saved.model, budget, None)
                .with_output_caps(ai),
        ))
    }
}

fn invalid_endpoint() -> LlmError {
    LlmError::CustomAnswer(CompatibleChatError::InvalidEndpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::CustomAnswerAuth;

    #[test]
    fn a_key_scope_cannot_be_reused_on_another_prefix_or_authentication_mode() {
        let auth = CustomAnswerAuth::new_api_key();
        let endpoint =
            CustomAnswerEndpoint::new("https://fixture.invalid/prefix/v1", auth.clone()).unwrap();
        let another = CustomAnswerEndpoint::new("https://fixture.invalid/other/v1", auth).unwrap();
        let no_auth =
            CustomAnswerEndpoint::new(&endpoint.base_url, CustomAnswerAuth::None).unwrap();
        let credentials = CustomAnswerCredentialStore {
            endpoint: endpoint.clone(),
            store: Arc::new(InMemoryCredentialStore::new(Some("fixture-key".into()))),
        };
        for invalid in [&another, &no_auth] {
            assert!(matches!(
                CustomAnswerConnection::new(invalid, Some(credentials.clone())),
                Err(LlmError::CustomAnswer(CompatibleChatError::InvalidEndpoint))
            ));
        }
        assert!(matches!(
            CustomAnswerConnection::new(&endpoint, None),
            Err(LlmError::CustomAnswer(
                CompatibleChatError::MissingCredential
            ))
        ));
        let connection = CustomAnswerConnection::new(&endpoint, Some(credentials)).unwrap();
        let saved = CustomAnswerSettings::new(another, "fixture-model".into()).unwrap();
        assert!(matches!(
            connection.answer_provider(&saved, Arc::default()),
            Err(LlmError::CustomAnswer(CompatibleChatError::InvalidEndpoint))
        ));
    }
}
