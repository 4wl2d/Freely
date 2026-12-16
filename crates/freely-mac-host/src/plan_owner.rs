//! Private control frames for the independently owned macOS Plan process.

use freely_storage::{ChatGptPlanAnswerSettings, DesktopSettings};
use serde::{Deserialize, Serialize};

pub const INHERITED_FDS: &str = "FREELY_PRIVATE_PLAN_OWNER_FDS";
pub const SESSION_FD: &str = "FREELY_PRIVATE_PLAN_SESSION_FD";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub lease: [u8; 16],
    pub revision: [u8; 32],
    pub selected: ChatGptPlanAnswerSettings,
}

impl Scope {
    pub fn matches_settings(&self, settings: &DesktopSettings, revision: Option<[u8; 32]>) -> bool {
        self.lease != [0; 16]
            && revision == Some(self.revision)
            && settings.chatgpt_answer.as_ref() == Some(&self.selected)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Initialize { scope: Scope },
    Begin { lease: [u8; 16], revision: [u8; 32] },
}

/// No credential, provider response text or account profile crosses this pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingFailure {
    Reconnect,
    Vault,
    RateLimited,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "receipt", rename_all = "snake_case", deny_unknown_fields)]
pub enum Receipt {
    HeadlessReady {
        lease: [u8; 16],
    },
    BindingFailed {
        lease: [u8; 16],
        revision: [u8; 32],
        reason: BindingFailure,
    },
    Prepared {
        lease: [u8; 16],
        revision: [u8; 32],
    },
    Begun {
        lease: [u8; 16],
        revision: [u8; 32],
    },
    InferenceDrained {
        lease: [u8; 16],
    },
    AuthSettled {
        lease: [u8; 16],
    },
}
