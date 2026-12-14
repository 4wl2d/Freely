//! Bounded diagnostics for a single Freely process.
//!
//! Use [record] with a [DiagnosticName] and typed [DiagnosticValue] fields.
//! Never record meeting content, provider responses, paths or credentials.
//! [DiagnosticReport] is the explicit user export. [AutomaticHelpTrace] is a
//! separate projection of timing evidence for one session.
//!
//! ```
//! use freely_diag::{DiagnosticField, DiagnosticLevel, DiagnosticName, DiagnosticRecorder,
//!                   DiagnosticScope, DiagnosticValue};
//!
//! let recorder = DiagnosticRecorder::default();
//! recorder.record(
//!     DiagnosticName::AppReady,
//!     DiagnosticLevel::Info,
//!     DiagnosticScope::default(),
//!     &[(DiagnosticField::Ready, DiagnosticValue::flag(true))],
//!     Some(0.25),
//! );
//! let snapshot = recorder.snapshot();
//! assert_eq!(snapshot.events[0].fields["ready"], "true");
//! assert_eq!(snapshot.timings[0].p50, Some(0.25));
//! ```

mod automatic_help;
mod event;
mod failure;
mod memory;
mod names;
mod recorder;
mod report;

pub use automatic_help::AutomaticHelpTrace;
pub use event::{DiagnosticEvent, DiagnosticLevel, DiagnosticScope, DiagnosticValue};
pub use failure::ClassifiedFailure;
pub use memory::resident_memory_bytes;
pub use names::{DiagnosticField, DiagnosticName};
pub use recorder::{record, DiagnosticRecorder, DiagnosticSnapshot, DiagnosticTiming, FREELY_LOG};
pub use report::DiagnosticReport;
