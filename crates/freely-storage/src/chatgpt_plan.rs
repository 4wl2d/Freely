use crate::preferences::PreferencesError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

/// Non-secret registration returned by the browser before code exchange.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatGptPendingRegistration {
    /// Fresh local ID for a new registration. Keep this ID when resuming it.
    pub account_id: Uuid,
    pub issued_client_id: String,
}

/// A persisted locator for an identity verified by the account flow.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatGptAccountRegistration {
    pub account_id: Uuid,
    pub issued_client_id: String,
    pub subject: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatGptPlanMetadata {
    host_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_registration: Option<ChatGptPendingRegistration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accounts: Vec<ChatGptAccountRegistration>,
}

impl ChatGptPlanMetadata {
    /// The installation ID should be persisted before opening OAuth in the browser.
    pub fn new(host_id: Uuid) -> Result<Self, PreferencesError> {
        if !valid_chatgpt_host_id(host_id) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(Self {
            host_id,
            pending_registration: None,
            accounts: Vec::new(),
        })
    }

    pub fn host_id(&self) -> Uuid {
        self.host_id
    }

    pub fn pending_registration(&self) -> Option<&ChatGptPendingRegistration> {
        self.pending_registration.as_ref()
    }

    pub fn accounts(&self) -> &[ChatGptAccountRegistration] {
        &self.accounts
    }

    pub fn account(&self, account_id: Uuid) -> Option<&ChatGptAccountRegistration> {
        self.accounts
            .iter()
            .find(|account| account.account_id == account_id)
    }

    /// Prepare the issued client for durable publication before exchanging its code.
    /// A different pending registration requires an explicit cancellation first.
    pub fn set_pending_registration(
        &mut self,
        pending: ChatGptPendingRegistration,
    ) -> Result<(), PreferencesError> {
        self.validate()?;
        if !self.valid_pending(&pending)
            || self
                .pending_registration
                .as_ref()
                .is_some_and(|current| current != &pending)
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        self.pending_registration = Some(pending);
        Ok(())
    }

    /// Promote exactly the pending registration whose identity the OAuth flow verified.
    pub fn finish_pending_registration(
        &mut self,
        expected: &ChatGptPendingRegistration,
        verified_subject: String,
    ) -> Result<ChatGptAccountRegistration, PreferencesError> {
        self.check_pending(expected)?;
        if !valid_chatgpt_subject(&verified_subject) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let account = ChatGptAccountRegistration {
            account_id: expected.account_id,
            issued_client_id: expected.issued_client_id.clone(),
            subject: verified_subject,
        };
        self.accounts.push(account.clone());
        self.pending_registration = None;
        Ok(account)
    }

    pub fn cancel_pending_registration(
        &mut self,
        expected: &ChatGptPendingRegistration,
    ) -> Result<(), PreferencesError> {
        self.check_pending(expected)?;
        self.pending_registration = None;
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<(), PreferencesError> {
        let mut account_ids = HashSet::new();
        let mut issued_clients = HashSet::new();
        if !valid_chatgpt_host_id(self.host_id)
            || self.accounts.iter().any(|account| {
                !valid_chatgpt_host_id(account.account_id)
                    || !valid_chatgpt_issued_client_id(&account.issued_client_id)
                    || !valid_chatgpt_subject(&account.subject)
                    || !account_ids.insert(account.account_id)
                    || !issued_clients.insert(account.issued_client_id.as_str())
            })
            || self
                .pending_registration
                .as_ref()
                .is_some_and(|pending| !self.valid_pending(pending))
        {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(())
    }

    fn valid_pending(&self, pending: &ChatGptPendingRegistration) -> bool {
        valid_chatgpt_host_id(pending.account_id)
            && valid_chatgpt_issued_client_id(&pending.issued_client_id)
            && !self.accounts.iter().any(|account| {
                account.account_id == pending.account_id
                    || account.issued_client_id == pending.issued_client_id
            })
    }

    fn check_pending(&self, expected: &ChatGptPendingRegistration) -> Result<(), PreferencesError> {
        self.validate()?;
        if self.pending_registration.as_ref() != Some(expected) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        Ok(())
    }
}

/// Selected plan billing route and byte-exact model slug. The session still has
/// to prove live consent and membership in the selected account's catalog.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatGptPlanAnswerSettings {
    pub account_id: Uuid,
    pub model_slug: String,
}

impl ChatGptPlanAnswerSettings {
    pub(super) fn valid_for(&self, registrations: &ChatGptPlanMetadata) -> bool {
        registrations.account(self.account_id).is_some()
            && !self.model_slug.trim().is_empty()
            && self.model_slug.len() <= 256
            && !self.model_slug.chars().any(char::is_control)
    }
}

pub fn valid_chatgpt_host_id(value: Uuid) -> bool {
    value.get_version_num() == 4 && value.get_variant() == uuid::Variant::RFC4122
}

pub fn valid_chatgpt_issued_client_id(value: &str) -> bool {
    value != "dynamic_agent_client" && valid_chatgpt_identifier(value)
}

pub fn valid_chatgpt_subject(value: &str) -> bool {
    valid_chatgpt_identifier(value)
}

fn valid_chatgpt_identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1_024 && value.bytes().all(|byte| byte.is_ascii_graphic())
}
