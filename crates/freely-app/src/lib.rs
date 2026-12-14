//! Meeting orchestration shared by the macOS and Windows desktop hosts.
//!
//! 1. The host creates a [`SessionCoordinator`] with capture, transcription,
//!    screen and answer adapters. Start and stop it on a Tokio runtime.
//! 2. Audio callbacks feed [`freely_audio::AudioIngress`]. Per-source workers
//!    pass transcript changes to [`freely_core::ConversationEngine`].
//! 3. A detected question or an explicit command can ask the meeting's
//!    [`GenerationCoordinator`] for an answer. Transcription-only meetings
//!    have no generation coordinator.
//! 4. UI and process bridges subscribe to [`AppStateSlices`]. Commands return
//!    through the coordinator so session, source and answer identities are
//!    checked again before the action takes effect.
//!
//! Keep native APIs and rendering in the hosts. The coordinator tests use
//! controlled adapters to exercise the shared code without devices or credentials.

mod desktop_answers;
pub mod generation;
mod input_meter;
pub mod session;
pub mod slices;

pub use desktop_answers::desktop_answer_factory;
pub use generation::*;
pub use input_meter::AudioInputLevel;
pub use session::*;
pub use slices::*;
