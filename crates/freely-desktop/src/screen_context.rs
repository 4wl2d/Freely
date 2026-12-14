//! Consent belongs to the exact verified account, model and reviewed source.
//! Both screen capture implementations use these identities and expiry rules.
//! A native selection alone grants no permission to send an image.

#[cfg(target_os = "macos")]
use freely_platform_mac::screen_capture::ScreenCaptureError;
#[cfg(target_os = "windows")]
use freely_platform_win::screen_capture::ScreenCaptureError;
use freely_storage::ApiAnswerSettings;

pub const PREVIEW_LIFETIME: std::time::Duration = std::time::Duration::from_secs(30);

/// The provider can be waiting for authentication or polling the HTTP body
/// after capture has finished. Check both the revision and the owner's lifetime
/// on each poll. A watch receiver alone keeps the final value after shutdown.
pub(crate) fn admit_revision(
    revisions: &tokio::sync::watch::Sender<u64>,
    expected: u64,
) -> freely_llm::ImageAdmission {
    let updates = revisions.subscribe();
    std::sync::Arc::new(move || updates.has_changed().is_ok() && *updates.borrow() == expected)
}

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(
    target_os = "windows",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct ScreenContextRecipient {
    pub(crate) connection_id: String,
    pub provider_label: String,
    pub model_id: String,
}

impl ScreenContextRecipient {
    pub fn verified(answer: &ApiAnswerSettings) -> Option<Self> {
        answer.image_input_verified().then(|| Self {
            connection_id: answer.credential_id.to_string(),
            provider_label: answer.provider.label().into(),
            model_id: answer.model.clone(),
        })
    }

    pub(crate) fn require(
        current: Option<&Self>,
        expected: &Self,
    ) -> Result<(), ScreenContextError> {
        match current {
            None => Err(ScreenContextError::RecipientUnavailable),
            Some(recipient) if recipient != expected => Err(ScreenContextError::RecipientChanged),
            Some(_) => Ok(()),
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScreenContextError {
    #[error("Select an answer connection with confirmed image support.")]
    RecipientUnavailable,
    #[error("The answer recipient has changed. Review a new preview.")]
    RecipientChanged,
    #[error("Choose a screen source to preview.")]
    SelectionRequired,
    #[error("Turn off Screen Context before preparing a new preview.")]
    ContextStillEnabled,
    #[error("Screen Context is off.")]
    ContextOff,
    #[error("The screen selection or consent has changed.")]
    Stale,
    #[error("A preview is already being prepared.")]
    PreviewInProgress,
    #[error("Review a current preview and confirm sharing with the selected model.")]
    ConfirmationRequired,
    #[cfg(target_os = "windows")]
    #[error("Could not prepare a bounded screen image.")]
    Encoding,
    #[error("{0}")]
    Native(#[from] ScreenCaptureError),
}

/// The platform owns native handles, pixels and upload permission. This state
/// owns the transition from a pending capture to a single reviewed decision.
/// The coordinator activates a decision separately, after committing its intent.
#[derive(Default)]
pub(crate) enum Review<Preview, Approval> {
    #[default]
    Idle,
    Preparing(freely_core::VisualSnapshotId),
    Ready(Preview),
    Approved(Approval),
}

impl<P, A> Review<P, A> {
    pub fn ready(&self) -> Option<&P> {
        match self {
            Self::Ready(preview) => Some(preview),
            _ => None,
        }
    }

    pub fn take_ready(&mut self) -> Result<P, ScreenContextError> {
        match std::mem::take(self) {
            Self::Ready(preview) => Ok(preview),
            other => {
                *self = other;
                Err(ScreenContextError::ConfirmationRequired)
            }
        }
    }

    pub fn approval(&self) -> Option<&A> {
        match self {
            Self::Approved(approval) => Some(approval),
            _ => None,
        }
    }

    /// A mode change can carry an approved grant through the new revision.
    /// In-flight work and unconfirmed pixels always belong to the old one.
    pub fn discard_pending(&mut self) {
        if !matches!(self, Self::Approved(_)) {
            *self = Self::Idle;
        }
    }

    pub fn cancel_if_preparing(&mut self, id: freely_core::VisualSnapshotId) {
        if matches!(self, Self::Preparing(current) if *current == id) {
            *self = Self::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::ApiAnswerProvider;

    #[test]
    fn losing_the_owner_invalidates_the_last_revision() {
        let (revisions, _) = tokio::sync::watch::channel(7);
        let permission = admit_revision(&revisions, 7);
        assert!(permission());
        drop(revisions);
        assert!(!permission());
    }

    #[test]
    fn proof_does_not_transfer_to_another_model_or_another_account() {
        let mut first = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture".into());
        assert!(ScreenContextRecipient::verified(&first).is_none());
        assert!(first.record_image_input_verification());
        let reviewed = ScreenContextRecipient::verified(&first).unwrap();

        let mut replacement = ApiAnswerSettings::new(first.provider, first.model.clone());
        assert!(replacement.record_image_input_verification());
        let other = ScreenContextRecipient::verified(&replacement);
        assert_eq!(
            ScreenContextRecipient::require(other.as_ref(), &reviewed),
            Err(ScreenContextError::RecipientChanged)
        );
        first.set_model("changed".into());
        assert!(ScreenContextRecipient::verified(&first).is_none());
    }
}
