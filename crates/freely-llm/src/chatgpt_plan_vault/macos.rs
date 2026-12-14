use super::{validate_record, OwnerLease};
use crate::macos_keychain::{KeychainCredentialStore, KeychainInteraction};
use crate::{ChatGptPlanVault, ChatGptPlanVaultError, ChatGptStoredPlan};
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

/// Per-account ChatGPT plan storage for the Freely session helper.
/// Native operations follow the caller's shared Keychain interaction policy.
pub struct MacChatGptPlanVault {
    store: KeychainCredentialStore,
    _lease: OwnerLease,
}

impl MacChatGptPlanVault {
    pub fn open(
        app_data_dir: &Path,
        account_id: Uuid,
        interaction: Arc<KeychainInteraction>,
    ) -> Result<Self, ChatGptPlanVaultError> {
        let lease = OwnerLease::acquire(app_data_dir, account_id)?;
        Ok(Self {
            store: KeychainCredentialStore::desktop_chatgpt_plan(
                account_id.to_string(),
                interaction,
            ),
            _lease: lease,
        })
    }
}

impl ChatGptPlanVault for MacChatGptPlanVault {
    fn load(&self) -> Result<Option<Vec<u8>>, ChatGptPlanVaultError> {
        let record = self
            .store
            .load_data(ChatGptStoredPlan::MAXIMUM_RECORD_BYTES)
            .map_err(|_| ChatGptPlanVaultError)?;
        if let Some(bytes) = record.as_deref() {
            validate_record(bytes)?;
        }
        Ok(record)
    }

    fn replace(&mut self, record: &[u8]) -> Result<(), ChatGptPlanVaultError> {
        validate_record(record)?;
        self.store
            .save_data(record)
            .map_err(|_| ChatGptPlanVaultError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "writes a disposable UUID-scoped item to the macOS Keychain; run alone"]
    fn isolated_chatgpt_plan_keychain_roundtrip() {
        struct RestoreInteraction<'a>(&'a KeychainInteraction);
        impl Drop for RestoreInteraction<'_> {
            fn drop(&mut self) {
                let _ = self.0.set_suppressed(false);
            }
        }

        struct Cleanup(MacChatGptPlanVault);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.store.delete_data();
            }
        }

        let data = tempfile::tempdir().unwrap();
        let account_id = Uuid::new_v4();
        let interaction = Arc::new(KeychainInteraction::default());
        assert!(interaction.set_suppressed(true).unwrap());
        let _restore = RestoreInteraction(&interaction);
        let mut cleanup = Cleanup(
            MacChatGptPlanVault::open(data.path(), account_id, interaction.clone()).unwrap(),
        );
        let vault = &mut cleanup.0;

        assert!(vault.load().unwrap().is_none());
        assert!(MacChatGptPlanVault::open(data.path(), account_id, interaction.clone()).is_err());

        let initial = br#"{"fixture":"initial"}"#;
        let replacement = br#"{"fixture":"replacement"}"#;
        vault.replace(initial).unwrap();
        assert_eq!(vault.load().unwrap().as_deref(), Some(initial.as_slice()));
        vault.replace(replacement).unwrap();
        assert_eq!(
            vault.load().unwrap().as_deref(),
            Some(replacement.as_slice())
        );
        vault.store.delete_data().unwrap();
        assert!(vault.load().unwrap().is_none());
    }
}
