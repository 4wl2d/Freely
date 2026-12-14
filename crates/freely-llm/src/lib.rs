//! Answer providers expose [`LlmProviding`] to the meeting coordinator.
//!
//! # Request lifecycle
//!
//! 1. [`DesktopApiAnswerConnection`] binds a selected API route to its credentials.
//!    [`OutputTokenLimits`] supplies the ceilings shown in Settings. The coordinator
//!    asks for the text or visual input budget before selecting meeting context.
//! 2. Each adapter validates a [`LlmRequest`] and builds its protocol's payload.
//!    [`LlmProviding::stream`] can fail before enqueueing. After enqueueing, the
//!    caller receives [`LlmEvent`] values or a terminal error on the bounded queue.
//! 3. `jobs` owns admission and cancellation. Dropping the receiver stops work for
//!    one request. [`LlmProviding::cancel_all`] waits for all admitted jobs to retire.
//!
//! # Choosing the integration point
//!
//! OpenAI, xAI and [`chatgpt_subscription`] share `responses_http`. Revocable
//! uploads and images are single-use. Anthropic, Gemini and Chat Completions
//! use `http::events` and retain separate event decoders. [`grok_build`] owns a
//! CLI process group or Windows job and waits for a clean exit before completion.
//! New HTTP adapters can exercise their exact wire format with the loopback
//! helpers in `http/fixture.rs` and synthetic credentials.

pub mod anthropic;
mod chat_completions;
#[cfg(any(target_os = "macos", target_os = "windows", all(test, unix)))]
mod chatgpt_plan_vault;
pub mod chatgpt_subscription;
mod compatible_chat;
pub mod credentials;
mod custom_answer;
mod desktop_api_answer;
pub mod gemini;
pub mod grok_build;
mod http;
mod image_probe;
mod jobs;
mod limits;
pub mod local_answer;
#[cfg(test)]
mod local_answer_tests;
#[cfg(target_os = "macos")]
pub mod macos_plan_admission;
pub mod oauth;
pub mod openai;
#[cfg(test)]
mod openai_tests;
pub mod request;
mod responses_http;
pub mod sse;
pub mod types;
pub mod xai;

pub use anthropic::*;
#[cfg(target_os = "macos")]
pub use chatgpt_plan_vault::MacChatGptPlanVault;
#[cfg(target_os = "windows")]
pub use chatgpt_plan_vault::WindowsChatGptPlanVault;
pub use chatgpt_subscription::*;
pub use compatible_chat::CompatibleChatError;
pub use credentials::*;
pub use custom_answer::*;
pub use desktop_api_answer::*;
pub use gemini::*;
pub use grok_build::*;
pub use limits::OutputTokenLimits;
pub use local_answer::*;
pub use oauth::*;
pub use openai::*;
pub use request::*;
pub use sse::*;
pub use types::*;
pub use xai::*;
