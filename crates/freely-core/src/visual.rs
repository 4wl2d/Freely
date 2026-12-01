use crate::domain::{QuestionId, QuestionState, SelectionEpoch, SessionEpoch, VisualSnapshotId};
use crate::lifecycle::GenerationIdentity;
use crate::questions::IntentHeuristics;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct VisualSnapshot {
    pub id: VisualSnapshotId,
    pub source_selection: String,
    pub capture_time: f64,
    pub selection_epoch: SelectionEpoch,
    pub session_epoch: SessionEpoch,
    pub question_id: Option<QuestionId>,
    pub question_revision: Option<u64>,
    pub width: usize,
    pub height: usize,
    pub content_hash: String,
    pub image: Vec<u8>,
    pub mime_type: String,
    pub ocr: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenContextMode {
    #[default]
    Off,
    Manual,
    Automatic,
}

#[derive(Debug, Clone)]
pub struct VisualContextState {
    mode: ScreenContextMode,
    selection_epoch: SelectionEpoch,
    active: Option<VisualSnapshot>,
    selected_source: Option<String>,
}

impl Default for VisualContextState {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualContextState {
    pub fn new() -> Self {
        Self {
            mode: ScreenContextMode::Off,
            selection_epoch: SelectionEpoch::default(),
            active: None,
            selected_source: None,
        }
    }

    pub fn mode(&self) -> ScreenContextMode {
        self.mode
    }

    pub fn selection_epoch(&self) -> SelectionEpoch {
        self.selection_epoch
    }

    pub fn active(&self) -> Option<&VisualSnapshot> {
        self.active.as_ref()
    }

    pub fn selected_source(&self) -> Option<&str> {
        self.selected_source.as_deref()
    }

    pub fn configure(&mut self, mode: ScreenContextMode, selected_source: Option<String>) {
        if self.mode != mode || self.selected_source != selected_source {
            self.selection_epoch = self.selection_epoch.advanced();
            self.active = None;
        }
        self.mode = mode;
        self.selected_source = selected_source;
    }

    pub fn accept(
        &mut self,
        snapshot: VisualSnapshot,
        session_epoch: SessionEpoch,
        question: Option<&QuestionState>,
        now: f64,
    ) -> bool {
        if self.mode == ScreenContextMode::Off
            || snapshot.selection_epoch != self.selection_epoch
            || snapshot.session_epoch != session_epoch
            || self.selected_source.as_deref() != Some(snapshot.source_selection.as_str())
            || snapshot.width == 0
            || snapshot.height == 0
            || snapshot.width.max(snapshot.height) > 2_048
            || snapshot.image.len() > 4 * 1_024 * 1_024
            || snapshot.image.is_empty()
            || snapshot.content_hash.is_empty()
            || !matches!(snapshot.mime_type.as_str(), "image/png" | "image/jpeg")
            || now < snapshot.capture_time
            || now - snapshot.capture_time > 30.0
        {
            return false;
        }
        if let Some(q) = question {
            if snapshot.question_id != Some(q.id) || snapshot.question_revision != Some(q.revision)
            {
                return false;
            }
        }
        self.active = Some(snapshot);
        true
    }

    pub fn selected_image(
        &self,
        session_epoch: SessionEpoch,
        question: &QuestionState,
        now: f64,
    ) -> Option<&VisualSnapshot> {
        if self.mode == ScreenContextMode::Off {
            return None;
        }
        let active = self.active.as_ref()?;
        if active.selection_epoch != self.selection_epoch
            || active.session_epoch != session_epoch
            || active.question_id != Some(question.id)
            || active.question_revision != Some(question.revision)
            || now < active.capture_time
            || now - active.capture_time > 30.0
        {
            return None;
        }
        Some(active)
    }

    pub fn purge(&mut self) {
        self.active = None;
        self.selection_epoch = self.selection_epoch.advanced();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelCrop {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

pub struct CropGeometry;

impl CropGeometry {
    #[allow(clippy::too_many_arguments)]
    pub fn pixels(
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        logical_width: f64,
        logical_height: f64,
        pixel_width: usize,
        pixel_height: usize,
    ) -> Option<PixelCrop> {
        if ![x, y, width, height, logical_width, logical_height]
            .iter()
            .all(|v| v.is_finite())
            || logical_width <= 0.0
            || logical_height <= 0.0
            || pixel_width == 0
            || pixel_height == 0
            || width <= 0.0
            || height <= 0.0
        {
            return None;
        }
        let left = x.max(0.0);
        let top = y.max(0.0);
        let right = (x + width).min(logical_width);
        let bottom = (y + height).min(logical_height);
        if right <= left || bottom <= top {
            return None;
        }
        let sx = (pixel_width as f64) / logical_width;
        let sy = (pixel_height as f64) / logical_height;
        let px = (left * sx).floor() as usize;
        let py = (top * sy).floor() as usize;
        let right_px = ((right * sx).ceil() as usize).min(pixel_width);
        let bottom_px = ((bottom * sy).ceil() as usize).min(pixel_height);
        Some(PixelCrop {
            x: px,
            y: py,
            width: right_px.saturating_sub(px),
            height: bottom_px.saturating_sub(py),
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct SpeculationGate {
    pub enabled: bool,
    active_prefix: Option<String>,
    identity: Option<GenerationIdentity>,
}

impl SpeculationGate {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            active_prefix: None,
            identity: None,
        }
    }

    pub fn active_prefix(&self) -> Option<&str> {
        self.active_prefix.as_deref()
    }

    pub fn identity(&self) -> Option<GenerationIdentity> {
        self.identity
    }

    pub fn begin(
        &mut self,
        question: &QuestionState,
        session_epoch: SessionEpoch,
        high_confidence: bool,
    ) -> Option<GenerationIdentity> {
        if !self.enabled
            || !high_confidence
            || self.identity.is_some()
            || IntentHeuristics::classify(&question.text, question.antecedent.is_some()).is_none()
        {
            return None;
        }
        let value = GenerationIdentity::new(session_epoch, question.id, question.revision);
        self.identity = Some(value);
        self.active_prefix = Some(IntentHeuristics::material_text(&question.text));
        Some(value)
    }

    pub fn update(&mut self, question: &QuestionState, session_epoch: SessionEpoch) -> bool {
        let matches = self.identity.is_some_and(|id| {
            id.session_epoch == session_epoch
                && id.question_id == question.id
                && id.question_revision == question.revision
                && self.active_prefix.as_deref()
                    == Some(IntentHeuristics::material_text(&question.text).as_str())
        });
        if !matches {
            self.cancel();
            return false;
        }
        true
    }

    pub fn cancel(&mut self) {
        self.active_prefix = None;
        self.identity = None;
    }
}
