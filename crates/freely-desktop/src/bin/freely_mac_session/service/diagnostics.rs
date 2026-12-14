//! Export typed, non-content diagnostics for the current meeting only.

use freely_app::AppStateSlices;
use freely_core::SessionPhase;
use freely_desktop::macos_diagnostics;
use freely_diag::DiagnosticValue;
use freely_mac_host::protocol::{DiagnosticsExport, DiagnosticsOwner, TranscriptExportError};

pub(super) fn save(
    slices: &AppStateSlices,
    export: &DiagnosticsExport,
) -> Result<(), TranscriptExportError> {
    let DiagnosticsOwner::Session { session_id } = &export.owner else {
        return Err(TranscriptExportError::Unavailable);
    };
    let state = {
        let status = slices.session_status.borrow();
        if !status
            .session_id
            .is_some_and(|id| id.to_string() == *session_id)
        {
            return Err(TranscriptExportError::Unavailable);
        }
        let phase = match status.phase {
            SessionPhase::Preparing => "preparing",
            SessionPhase::Running => "running",
            SessionPhase::Paused => "paused",
            SessionPhase::Recovering => "recovering",
            SessionPhase::Idle | SessionPhase::Stopping => {
                return Err(TranscriptExportError::Unavailable);
            }
        };
        [
            ("scope", DiagnosticValue::state("meeting")),
            ("phase", DiagnosticValue::state(phase)),
            (
                "captureStarted",
                DiagnosticValue::flag(status.capture_started),
            ),
            ("sourceCount", DiagnosticValue::int(status.sources.len())),
            (
                "elapsedSeconds",
                DiagnosticValue::number(status.elapsed_seconds),
            ),
            ("hasError", DiagnosticValue::flag(status.error.is_some())),
        ]
        .into_iter()
        .collect()
    };
    macos_diagnostics::save_report(&export.destination, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::SessionId;

    #[test]
    fn diagnostics_require_the_current_session_and_export_only_typed_state() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("diagnostics.json");
        let session_id = SessionId::new().raw_value();
        let slices = AppStateSlices::new();
        let mut export = DiagnosticsExport {
            request_id: 1,
            owner: DiagnosticsOwner::Session {
                session_id: SessionId::new().raw_value().to_string(),
            },
            destination: destination.to_str().unwrap().into(),
        };
        slices.session_status.send_modify(|status| {
            status.phase = SessionPhase::Paused;
            status.session_id = Some(session_id);
            status.capture_started = true;
            status.error = Some("synthetic sensitive meeting error".into());
        });
        assert_eq!(
            save(&slices, &export),
            Err(TranscriptExportError::Unavailable)
        );
        assert!(!destination.exists());

        export.owner = DiagnosticsOwner::Session {
            session_id: session_id.to_string(),
        };
        save(&slices, &export).unwrap();
        let text = std::fs::read_to_string(destination).unwrap();
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["state"]["scope"].as_str(), Some("meeting"));
        assert_eq!(report["state"]["phase"].as_str(), Some("paused"));
        assert_eq!(report["state"]["hasError"].as_str(), Some("true"));
        assert!(!text.contains("synthetic sensitive meeting error"));
    }
}
