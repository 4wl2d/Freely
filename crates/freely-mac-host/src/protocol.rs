//! Messages shared by the launcher, host, GPUI panel and meeting helper.
//!
//! Commands flow from the host to a helper. Events flow back over that same
//! helper's private pipes. All endpoints use the bounded JSON framing below.
//! Keep field names and serde defaults compatible with existing fixtures.

mod chatgpt_settings;
mod connections;
mod custom_answer_settings;
mod diagnostics;
mod framing;
mod grok_build_settings;
mod hint_shortcut;
mod meeting;
mod meeting_context_settings;
mod panel;
mod presentation;
mod screen_context;
mod session;
mod snapshot;

pub use chatgpt_settings::*;
pub use connections::*;
pub use custom_answer_settings::*;
pub use diagnostics::*;
pub use framing::*;
pub use grok_build_settings::*;
pub use hint_shortcut::*;
pub use meeting::*;
pub use meeting_context_settings::*;
pub use panel::*;
pub use presentation::*;
pub use screen_context::*;
pub use session::*;
pub use snapshot::*;

#[cfg(test)]
mod tests;
