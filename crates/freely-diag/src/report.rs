//! User-requested JSON reports are built from the typed recorder and a
//! fixed set of environment values. The recorder performs no file I/O.

use crate::{resident_memory_bytes, DiagnosticRecorder, DiagnosticSnapshot, DiagnosticValue};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    schema_version: u32,
    generated_at: DateTime<Utc>,
    privacy: &'static str,
    environment: BTreeMap<String, String>,
    state: BTreeMap<String, String>,
    recording: DiagnosticSnapshot,
}

impl DiagnosticReport {
    pub fn new(
        recorder: &DiagnosticRecorder,
        state: BTreeMap<&'static str, DiagnosticValue>,
    ) -> Self {
        let mut env = BTreeMap::new();
        env.insert("version".to_string(), env!("CARGO_PKG_VERSION").to_string());
        env.insert(
            "configuration".to_string(),
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
            .to_string(),
        );
        env.insert("os".to_string(), std::env::consts::OS.to_string());
        env.insert("arch".to_string(), std::env::consts::ARCH.to_string());
        env.insert("processID".to_string(), std::process::id().to_string());
        env.insert(
            "processorCount".to_string(),
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .to_string(),
        );
        env.insert(
            "residentMemoryBytes".to_string(),
            resident_memory_bytes()
                .map(|b| b.to_string())
                .unwrap_or_else(|| "unavailable".to_string()),
        );

        let safe_state = state
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.into_string()))
            .collect();

        Self {
            schema_version: 1,
            generated_at: Utc::now(),
            privacy: "Contains app states, counts, timings, opaque correlation IDs and classified errors. Excludes audio, text, images, credentials, device names, application/window titles and file paths.",
            environment: env,
            state: safe_state,
            recording: recorder.snapshot(),
        }
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec_pretty(self)
    }
}
