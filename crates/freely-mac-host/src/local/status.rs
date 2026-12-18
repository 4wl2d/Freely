//! The launcher receives compact status and process receipts. Draft text,
//! transcript contents and credentials stay out of this interface.

use crate::protocol::{PassiveFocusReport, Route, SessionStatus, ShellAction};
use freely_storage::HotkeyAction;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Action(ShellAction),
    Status,
    EnableHotkeys,
    DisableHotkeys,
    BeginDisplayShare,
    EndDisplayShare,
    ProbePassive,
    Quit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HotkeyStatus {
    pub action: HotkeyAction,
    pub key_code: u32,
    pub modifiers: u8,
    pub status: i32,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct HotkeyTapStatus {
    pub requested: bool,
    pub attached: bool,
    pub enabled: bool,
    pub reason: Option<String>,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct DisplayShareStatus {
    pub active: bool,
    pub ready: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessExit {
    pub pid: u32,
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelExit {
    #[serde(flatten)]
    pub process: ProcessExit,
    pub revision: u64,
    pub forced: bool,
    pub acknowledged: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct HiddenIdleProof {
    pub end_generation: u64,
    pub session_pid: u32,
    pub panel_pid: u32,
    pub hide_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_monotonic_ns: Option<u64>,
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct HostStatus {
    pub host_pid: u32,
    pub revision: u64,
    pub desired_visible: bool,
    pub visible: bool,
    pub panel_pid: Option<u32>,
    pub panel_exit: Option<PanelExit>,
    pub session_pid: Option<u32>,
    pub session_exit: Option<ProcessExit>,
    #[cfg(not(feature = "desktop-release"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_evidence: Option<PreviewEvidenceStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_idle: Option<HiddenIdleProof>,
    pub hotkeys: Vec<HotkeyStatus>,
    #[serde(default)]
    pub hotkey_tap: HotkeyTapStatus,
    #[serde(default)]
    pub display_share: DisplayShareStatus,
    /// Requested by the user. Capture tools decide which protections they honor.
    #[serde(default)]
    pub capture_privacy: bool,
    pub draft_utf16_len: usize,
    pub selection: [usize; 2],
    pub route: Route,
    pub scroll: f32,
    pub draft_scroll: f64,
    pub session_status: SessionStatus,
    pub session_error: Option<String>,
    pub transcript_segments: usize,
    /// Meeting-relative start of the latest finalized line in the current
    /// excerpt. The retained segment count can stay flat as old lines expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_final_start_seconds: Option<u64>,
    pub audio_seconds: f64,
    pub generation_status: String,
    pub passive: Option<PassiveFocusReport>,
    pub error: Option<String>,
}

#[cfg(not(feature = "desktop-release"))]
#[derive(Debug, Serialize, Deserialize)]
pub struct PreviewEvidenceStatus {
    pub run_id: String,
    pub capture_ready: bool,
    pub interim_segments: usize,
}
