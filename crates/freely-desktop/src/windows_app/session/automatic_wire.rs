//! Private Auto messages for one authenticated owner/child pipe.

use super::vision::{approved_extent, checked_image};
use freely_app::{CapturedVisualFrame, ScreenSelection};
use freely_core::{GenerationId, GenerationIdentity, QuestionId, SessionEpoch, VisualSnapshotId};
use freely_desktop::windows_screen_context::{
    automatic::AutomaticCaptureRequest, ScreenContextRecipient,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AutomaticGrant {
    pub(super) session: Uuid,
    pub(super) grant: VisualSnapshotId,
    pub(super) source: VisualSnapshotId,
    pub(super) crop: Option<[i32; 4]>,
    pub(super) extent: [u32; 2],
    pub(super) recipient: ScreenContextRecipient,
    pub(super) expires_at: u64,
    pub(super) revoke: u64,
    pub(super) credit: WireCredit,
}

impl AutomaticGrant {
    pub(super) fn selection(&self) -> Option<ScreenSelection> {
        approved_extent(self.extent, self.crop)?;
        if self.session.is_nil()
            || self.grant.raw_value().is_nil()
            || self.source.raw_value().is_nil()
        {
            return None;
        }
        Some(ScreenSelection {
            source_id: self.source.raw_value().to_string(),
            display_crop: self.crop,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WireCredit {
    pub(super) serial: u64,
    pub(super) stop: u64,
    pub(super) abort: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct AutomaticDemand(
    #[serde(with = "WireAutomaticRequest")] pub(super) AutomaticCaptureRequest,
);

#[derive(Serialize, Deserialize)]
#[serde(remote = "AutomaticCaptureRequest", deny_unknown_fields)]
struct WireAutomaticRequest {
    grant: VisualSnapshotId,
    credit: u64,
    #[serde(with = "WireGenerationIdentity")]
    identity: GenerationIdentity,
    consent_revision: u64,
    requested_at: u64,
    deadline: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "GenerationIdentity", deny_unknown_fields)]
struct WireGenerationIdentity {
    session_epoch: SessionEpoch,
    generation_id: GenerationId,
    question_id: QuestionId,
    question_revision: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AutomaticResult {
    pub(super) request: AutomaticDemand,
    pub(super) frame: Option<AutomaticFrame>,
    pub(super) next: Option<WireCredit>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AutomaticFrame {
    pub(super) captured_at: u64,
    pub(super) image_bytes: usize,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl AutomaticFrame {
    pub(super) fn into_capture(
        self,
        png: Vec<u8>,
        extent: [u32; 2],
        crop: Option<[i32; 4]>,
    ) -> Option<CapturedVisualFrame> {
        checked_image(
            extent,
            crop,
            [self.width, self.height],
            self.image_bytes,
            &png,
        )?;
        Some(CapturedVisualFrame {
            png,
            width: self.width as usize,
            height: self.height as usize,
            // WindowsScreenContext assigns its current local selection revision.
            selection_revision: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_preserves_the_complete_automatic_request_identity() {
        let demand = AutomaticCaptureRequest {
            grant: VisualSnapshotId::new(),
            credit: 2,
            identity: GenerationIdentity::new(SessionEpoch::new(1), QuestionId::new(), 7),
            consent_revision: 16,
            requested_at: 50,
            deadline: 800,
        };
        let body = serde_json::to_vec(&AutomaticDemand(demand)).unwrap();
        let decoded = serde_json::from_slice::<AutomaticDemand>(&body).unwrap();
        assert_eq!(decoded.0, demand);
    }
}
