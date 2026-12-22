use freely_storage::CustomAnswerSettings;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const CHATGPT_PLAN_FINISHING: &str = "ChatGPT Plan is still finishing the previous meeting.";

/// Older helpers transmit an English string in the `failed.message` field.
/// These spellings are wire identifiers. Keep UI copy in the panel and classify
/// errors in the producer, before any human-readable formatting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatGptSettingsFailure {
    #[serde(rename = "Sign in to the selected ChatGPT account.")]
    SignInRequired,
    #[serde(rename = "The ChatGPT session expired. Sign in again.")]
    SessionExpired,
    #[serde(
        rename = "The ChatGPT authorization code has expired or was already used. Sign in again."
    )]
    InvalidGrant,
    #[serde(rename = "Sign in to this ChatGPT registration again.")]
    ReauthorizationRequired,
    #[serde(rename = "ChatGPT authorization was declined.")]
    Denied,
    #[serde(rename = "ChatGPT rejected the issued client registration.")]
    ClientRejected,
    #[serde(rename = "The ChatGPT sign-in operation timed out.")]
    TimedOut,
    #[serde(rename = "The ChatGPT identity could not be verified for the selected account.")]
    InvalidIdentity,
    #[serde(rename = "Finish signing out of this ChatGPT registration before connecting again.")]
    SignOutPending,
    #[serde(
        rename = "ChatGPT denied the request. Check the selected account's plan permission and model."
    )]
    AccessDenied,
    #[serde(rename = "Choose a model from this ChatGPT account's current catalog.")]
    ModelUnavailable,
    #[serde(rename = "The selected ChatGPT model did not complete a sample with visible text.")]
    VerificationFailed,
    #[serde(rename = "ChatGPT rejected the sample request.")]
    RequestRejected,
    #[serde(rename = "ChatGPT returned an invalid answer stream.")]
    MalformedStream,
    #[serde(
        rename = "ChatGPT reported a failed generation. Any partial answer has been preserved."
    )]
    GenerationFailed,
    #[serde(rename = "Freely could not read or save ChatGPT settings.")]
    Settings,
    #[serde(rename = "This ChatGPT account did not grant plan usage to Freely.")]
    PermissionMissing,
    #[serde(rename = "Approve use of the selected ChatGPT plan in Freely.")]
    ApprovalRequired,
    #[serde(rename = "The selected ChatGPT plan connection is rate limited. Try again shortly.")]
    RateLimited,
    #[serde(rename = "Freely could not reach the ChatGPT identity service.")]
    Connection,
    #[serde(rename = "Freely could not start the local ChatGPT callback listener.")]
    CallbackUnavailable,
    #[serde(rename = "Unable to read or replace the protected ChatGPT plan record.")]
    Vault,
    #[serde(
        rename = "The selected account or answer route changed. Reload the settings and try again."
    )]
    SelectionChanged,
    #[serde(rename = "ChatGPT Plan is still finishing the previous meeting.")]
    PlanFinishing,
    #[serde(rename = "ChatGPT settings are unavailable. Reopen the settings page and try again.")]
    HostUnavailable,
    #[serde(rename = "ChatGPT settings require Freely Desktop.")]
    DesktopRequired,
    #[serde(
        rename = "Freely could not verify the installed ChatGPT helpers.",
        alias = "ChatGPT meetings require an installed Developer ID signed copy of Freely."
    )]
    SignedBuildRequired,
    #[serde(rename = "Unable to configure protected ChatGPT credential storage.")]
    VaultInteraction,
    #[serde(rename = "Choose a valid ChatGPT account.")]
    InvalidAccount,
    #[serde(rename = "A ChatGPT settings operation is already in progress.")]
    Busy,
    #[serde(rename = "Invalid ChatGPT settings command.")]
    InvalidCommand,
    #[serde(rename = "The ChatGPT model catalog is too large.")]
    CatalogTooLarge,
    /// Preserve unrecognized messages through the host, but never display or log them.
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatGptSettingsCommand {
    Inspect,
    BeginNewAccount,
    ResumePending,
    Reauthorize {
        account_id: String,
    },
    Profile {
        account_id: String,
    },
    RequestKeychainAccess {
        account_id: String,
    },
    ApprovePlanUse {
        account_id: String,
    },
    Catalog {
        account_id: String,
    },
    VerifyAndSelect {
        account_id: String,
        model_slug: String,
    },
    Disconnect {
        account_id: String,
    },
    CancelPending,
    Close,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatGptSettingsEvent {
    State {
        account_ids: Vec<String>,
        registration_pending: bool,
        selected: Option<ChatGptSettingsSelection>,
        #[serde(default)]
        signed_build_required: bool,
    },
    BrowserAuthorization {
        url: String,
    },
    Account {
        account_id: String,
        display_name: Option<String>,
        email: Option<String>,
        plan_permission_granted: bool,
        plan_use_approved: bool,
    },
    Catalog {
        account_id: String,
        models: Vec<ChatGptSettingsModel>,
    },
    Selected {
        saved: ChatGptSettingsSelection,
        #[serde(default)]
        cleanup_failed: bool,
        // Older helpers delegated custom credential cleanup to the panel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retired_custom_answer: Option<CustomAnswerSettings>,
    },
    Disconnected {
        account_id: String,
        remote_revoked: bool,
    },
    Cancelled,
    Failed {
        #[serde(deserialize_with = "failure_message")]
        message: ChatGptSettingsFailure,
    },
}

// Serde also accepts tagged objects for enum variants. The original IPC
// field admitted only a JSON string, even when it is a known failure.
fn failure_message<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<ChatGptSettingsFailure, D::Error> {
    let message = String::deserialize(input)?;
    ChatGptSettingsFailure::deserialize(serde::de::value::StringDeserializer::new(message))
}

impl fmt::Debug for ChatGptSettingsEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatGptSettingsEvent")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptSettingsSelection {
    pub account_id: String,
    pub model_slug: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatGptSettingsModel {
    pub slug: String,
    pub display_name: String,
}

#[cfg(test)]
mod tests {
    use super::{
        ChatGptSettingsEvent as Event, ChatGptSettingsFailure as Failure, CHATGPT_PLAN_FINISHING,
    };

    #[test]
    fn original_and_unknown_failure_frames_round_trip_without_changing_the_payload() {
        for (message, expected) in [
            (CHATGPT_PLAN_FINISHING, Failure::PlanFinishing),
            (
                "The ChatGPT session expired. Sign in again.",
                Failure::SessionExpired,
            ),
            (
                "The ChatGPT model catalog is too large.",
                Failure::CatalogTooLarge,
            ),
            (
                "Unknown helper message",
                Failure::Other("Unknown helper message".into()),
            ),
        ] {
            let fixture = format!(r#"{{"failed":{{"message":"{message}"}}}}"#);
            let event: Event = serde_json::from_str(&fixture).unwrap();
            assert!(matches!(&event, Event::Failed {message} if *message == expected));
            assert_eq!(serde_json::to_string(&event).unwrap(), fixture);
            assert!(!format!("{event:?}").contains(message));
        }
        assert!(serde_json::from_str::<Event>(r#"{"failed":{"message":null}}"#).is_err());
        assert!(serde_json::from_str::<Event>(r#"{"failed":{"message":{}}}"#).is_err());
        assert!(serde_json::from_str::<Event>(
            r#"{"failed":{"message":{"The ChatGPT session expired. Sign in again.":null}}}"#
        )
        .is_err());
    }
}
