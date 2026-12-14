//! Shared conversation logic for the macOS and Windows coordinators.
//!
//! This crate owns values and synchronous transitions. The application owns
//! native capture, provider calls, timers, and delivery to GPUI.
//!
//! 1. [`SessionLifecycle`] starts a meeting and issues its [`SessionEpoch`].
//! 2. [`ConversationEngine::apply`] reconciles [`TranscriptEvent`]s in
//!    [`TranscriptStore`]. [`TurnBuilder`] groups speech in capture order and
//!    [`QuestionDetector`] reports new questions and invalidated dependencies.
//!    Call [`ConversationEngine::tick`] as the meeting clock advances, even
//!    during silence, so the final turn can become stable.
//! 3. [`ConversationEngine::context_for_generation`] selects provider evidence
//!    and returns a watch ID. Check it before sending or accepting an answer.
//!    A correction can invalidate the evidence independently of the question.
//! 4. [`AnswerPresentation`] accepts deltas for the active [`GenerationIdentity`]
//!    and buffers a replacement while the displayed answer is frozen.
//!
//! A manual request can be prepared without a microphone or provider.
//!
//! ```
//! use freely_core::{ContextConfiguration, ConversationEngine, QuestionState, SessionLifecycle};
//!
//! let mut lifecycle = SessionLifecycle::new();
//! let epoch = lifecycle.start().unwrap();
//! let mut engine = ConversationEngine::default();
//! engine.begin(lifecycle.session_id().unwrap(), epoch, false);
//! assert!(lifecycle.ready(epoch));
//! let (request, watch) = engine.context_for_generation(
//!     QuestionState::manual("What questions should I ask?"),
//!     &ContextConfiguration::default(),
//! )?;
//! assert_eq!(request.session_epoch, epoch);
//! assert!(engine.generation_context_is_current(watch));
//!
//! let stopped = lifecycle.stop().unwrap();
//! engine.stop(stopped);
//! assert!(!engine.generation_context_is_current(watch));
//! lifecycle.did_stop(stopped);
//! # Ok::<(), freely_core::AppError>(())
//! ```

pub mod context;
pub mod diagnostics;
pub mod domain;
pub mod engine;
pub mod lifecycle;
pub mod questions;
pub mod transcript;
pub mod visual;

pub use context::*;
pub use diagnostics::*;
pub use domain::*;
pub use engine::*;
pub use lifecycle::*;
pub use questions::*;
pub use transcript::*;
pub use visual::*;
