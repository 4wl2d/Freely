//! Freeze the answer provider and optional screen destination for one meeting.
//! The child takes a credential snapshot while the settings writer is held.
//! A plan relay delegates inference to the panel and never receives a vault key.

use super::WindowsScreenContext;
use crate::chatgpt_plan::DesktopChatGptSession;
use anyhow::{Context as _, Result};
use freely_app::{desktop_answer_factory, ProviderFactory};
use freely_llm::{
    desktop_api_credential_store, desktop_custom_answer_credential_store, CredentialStoreError,
    CredentialStoring, CustomAnswerConnection, DesktopApiAnswerConnection, GrokBuildProvider,
    LlmProviding, SharedRequestBudget,
};
use freely_storage::{ApiAnswerSettings, CustomAnswerSettings, LocalAnswerSettings};
use std::sync::Arc;

pub enum MeetingAnswers {
    Desktop {
        local: Option<LocalAnswerSettings>,
        api: Option<ApiAnswerSettings>,
    },
    PinnedApi {
        connection: DesktopApiAnswerConnection,
        settings: ApiAnswerSettings,
    },
    ChatGpt {
        session: DesktopChatGptSession,
        budget: Arc<SharedRequestBudget>,
    },
    ChatGptRelay(Arc<dyn LlmProviding>),
    GrokBuild {
        provider: Arc<GrokBuildProvider>,
        budget: Arc<SharedRequestBudget>,
    },
    Custom {
        provider: Arc<dyn LlmProviding>,
        budget: Arc<SharedRequestBudget>,
    },
}

impl MeetingAnswers {
    /// Snapshot the selected credential while the session owns the settings writer.
    pub fn pinned_api(settings: &ApiAnswerSettings) -> Self {
        let vault = desktop_api_credential_store(settings);
        Self::pinned_api_from(settings, vault.as_ref())
    }

    pub(super) fn pinned_api_from(
        settings: &ApiAnswerSettings,
        vault: &dyn CredentialStoring,
    ) -> Self {
        let key = MeetingApiKey::load_from(vault);
        Self::PinnedApi {
            connection: DesktopApiAnswerConnection::for_saved(settings, Arc::new(key)),
            settings: settings.clone(),
        }
    }

    pub fn custom(
        settings: &CustomAnswerSettings,
        ai: &freely_storage::AiPreferences,
    ) -> Result<Self> {
        let credential = desktop_custom_answer_credential_store(&settings.endpoint);
        let connection = if settings.endpoint.auth.credential_id().is_some() {
            let key = credential
                .as_ref()
                .context("The custom answer key is missing.")?
                .load()?
                .map(zeroize::Zeroizing::new)
                .context("The custom answer key is missing.")?;
            CustomAnswerConnection::with_api_key(&settings.endpoint, &key)?
        } else {
            CustomAnswerConnection::new(&settings.endpoint, None)?
        };
        let budget = Arc::default();
        let provider = connection.meeting_provider(settings, Arc::clone(&budget), ai)?;
        Ok(Self::Custom { provider, budget })
    }

    pub fn has_answers(&self) -> bool {
        match self {
            Self::Desktop { local, api } => local.is_some() || api.is_some(),
            Self::PinnedApi { .. }
            | Self::ChatGpt { .. }
            | Self::ChatGptRelay(_)
            | Self::GrokBuild { .. }
            | Self::Custom { .. } => true,
        }
    }

    pub(super) fn into_route(
        self,
    ) -> (
        ProviderFactory,
        WindowsScreenContext,
        Arc<SharedRequestBudget>,
    ) {
        let (provider, budget): (Arc<dyn LlmProviding>, _) = match self {
            Self::Desktop { local, api } => {
                let screen = WindowsScreenContext::new(api.as_ref().filter(|_| local.is_none()));
                let api = api.map(|settings| {
                    let store = desktop_api_credential_store(&settings);
                    (
                        DesktopApiAnswerConnection::for_saved(&settings, store),
                        settings.model,
                    )
                });
                return (desktop_answer_factory(local, api), screen, Arc::default());
            }
            Self::PinnedApi {
                connection,
                settings,
            } => {
                let screen = WindowsScreenContext::new(Some(&settings));
                let provider = desktop_answer_factory(None, Some((connection, settings.model)));
                return (provider, screen, Arc::default());
            }
            Self::ChatGpt { session, budget } => (Arc::new(session), budget),
            Self::ChatGptRelay(relay) => (relay, Arc::default()),
            Self::GrokBuild { provider, budget } => (provider, budget),
            Self::Custom { provider, budget } => (provider, budget),
        };
        // Only the verified API route above is allowed to receive images.
        let factory: ProviderFactory = Arc::new(move |_, _, _| provider.clone());
        (factory, WindowsScreenContext::new(None), budget)
    }
}

struct MeetingApiKey(Result<Option<zeroize::Zeroizing<String>>, CredentialStoreError>);

impl MeetingApiKey {
    fn load_from(vault: &dyn CredentialStoring) -> Self {
        Self(vault.load().map(|key| key.map(zeroize::Zeroizing::new)))
    }
}

impl CredentialStoring for MeetingApiKey {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        match &self.0 {
            Ok(key) => Ok(key.as_ref().map(|key| key.to_string())),
            Err(error) => Err(error.clone()),
        }
    }

    fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::InvalidCredential)
    }

    fn delete(&self) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::InvalidCredential)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_api_key_does_not_reread_or_write_the_vault() {
        let vault = freely_llm::InMemoryCredentialStore::default();
        let missing = MeetingApiKey::load_from(&vault);
        vault.save("fixture-original").unwrap();
        assert_eq!(missing.load().unwrap(), None);
        let snapshot = MeetingApiKey::load_from(&vault);
        vault.save("fixture-replacement").unwrap();
        assert!(snapshot.save("fixture-unexpected").is_err());
        assert!(snapshot.delete().is_err());
        assert_eq!(
            snapshot.load().unwrap().as_deref(),
            Some("fixture-original")
        );
        assert_eq!(
            vault.load().unwrap().as_deref(),
            Some("fixture-replacement")
        );
    }
}
