use freely_storage::CustomAnswerSettings;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const CHATGPT_PLAN_FINISHING: &str = "ChatGPT Plan is still finishing the previous meeting.";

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
        message: String,
    },
}

impl fmt::Debug for ChatGptSettingsEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatGptSettingsEvent")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatGptSettingsSelection {
    pub account_id: String,
    pub model_slug: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatGptSettingsModel {
    pub slug: String,
    pub display_name: String,
}
