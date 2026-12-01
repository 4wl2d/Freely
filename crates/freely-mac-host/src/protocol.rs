use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, BufRead, Write};

const MAX_MESSAGE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    #[default]
    Answer,
    Transcript,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PanelSnapshot {
    pub route: Route,
    pub draft: String,
    pub selection: [usize; 2],
    pub scroll: f32,
    #[serde(default)]
    pub draft_scroll: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub status: String,
    pub error: Option<String>,
    pub answer: String,
    pub transcript: Vec<TranscriptLine>,
    pub transcript_segments: usize,
    pub audio_seconds: f64,
    pub generation_status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptLine {
    pub source: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellAction {
    Show,
    Hide,
    Toggle,
    FocusQuestion,
    Start,
    End,
    ToggleSession,
    Ask { question: String },
    ToggleMicrophone,
    ToggleSystemAudio,
    ClearAnswer,
    TogglePin,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelCommand {
    Show {
        revision: u64,
        snapshot: PanelSnapshot,
        session: SessionSnapshot,
        session_running: bool,
        focus_question: bool,
        probe_passive: bool,
    },
    Hide {
        revision: u64,
    },
    FocusQuestion,
    Session {
        running: bool,
        snapshot: SessionSnapshot,
    },
    ProbePassive,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelEvent {
    Shown {
        revision: u64,
    },
    Hidden {
        revision: u64,
        snapshot: PanelSnapshot,
    },
    Action(ShellAction),
    PassiveResult(PassiveFocusReport),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassiveFocusReport {
    pub updates: usize,
    pub cadence_ms: u64,
    pub frontmost_before: Option<i32>,
    pub frontmost_after: Option<i32>,
    pub frontmost_unchanged: bool,
    pub app_became_active: bool,
    pub window_became_key: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCommand {
    SetDisplayShare { revision: u64, active: bool },
    End,
    Ask { question: String },
    ToggleMicrophone,
    ToggleSystemAudio,
    ClearAnswer,
    TogglePin,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEvent {
    Snapshot(SessionSnapshot),
    Action(ShellAction),
    DisplayShareApplied { revision: u64, active: bool },
}

pub fn read_message<T: DeserializeOwned>(reader: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    let mut bounded = io::Read::take(&mut *reader, (MAX_MESSAGE_BYTES + 1) as u64);
    let bytes = bounded.read_until(b'\n', &mut line)?;
    if bytes == 0 {
        return Ok(None);
    }
    if bytes > MAX_MESSAGE_BYTES || line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid IPC frame",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(io::Error::other)
}

pub fn write_message(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    if frame.len() >= MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC frame too large",
        ));
    }
    frame.push(b'\n');
    writer.write_all(&frame)?;
    writer.flush()
}
