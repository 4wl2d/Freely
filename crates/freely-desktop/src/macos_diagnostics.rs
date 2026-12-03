use crate::macos_export::ExportDestination;
use freely_diag::{DiagnosticReport, DiagnosticValue, FREELY_LOG};
use freely_mac_host::protocol::TranscriptExportError;
use std::collections::BTreeMap;

/// Exports the typed diagnostics ring of the current owner process.
pub fn save_report(
    destination: &str,
    state: BTreeMap<&'static str, DiagnosticValue>,
) -> Result<(), TranscriptExportError> {
    let destination = ExportDestination::new(destination, "json")?;
    let report = DiagnosticReport::new(&FREELY_LOG, state);
    let json = report
        .to_json_bytes()
        .map_err(|_| TranscriptExportError::WriteFailed)?;
    let text = std::str::from_utf8(&json).map_err(|_| TranscriptExportError::WriteFailed)?;
    destination.write_utf8(text)
}
