//! A receipt belongs to the panel that requested the edit. The panel can
//! stage a credential before submitting it, so Hide must settle all pending
//! connection edits even after its windows have disappeared.

use crate::host::child::Delivery;
use crate::host::Helper;
use freely_mac_host::protocol::{
    ApiAnswerSettingsFailure, ApiAnswerSettingsUpdate, CloudSpeechSettingsUpdate,
    CustomAnswerSettingsUpdate, HintShortcutError, LanguageSaveError, LocalAnswerSettingsUpdate,
    MeetingContextSaveFailure, MeetingContextSettings, MeetingLanguage, PanelCommand, PanelEvent,
    PanelOpacityError, TextSizeError, WhisperLanguage,
};
use freely_storage::DesktopLocalSpeechModel;

#[derive(Default)]
pub(in crate::host) struct SettingsReplies {
    pub(in crate::host) local_answer: Option<Result<LocalAnswerSettingsUpdate, String>>,
    pub(in crate::host) api_answer:
        Option<Result<ApiAnswerSettingsUpdate, ApiAnswerSettingsFailure>>,
    pub(in crate::host) cloud_speech:
        Option<Result<CloudSpeechSettingsUpdate, ApiAnswerSettingsFailure>>,
    pub(in crate::host) local_speech:
        Option<Result<DesktopLocalSpeechModel, ApiAnswerSettingsFailure>>,
    pub(in crate::host) hint_shortcut: Option<Result<(), HintShortcutError>>,
    pub(in crate::host) panel_opacity: Option<Result<f64, PanelOpacityError>>,
    pub(in crate::host) position_lock: Option<Result<bool, ()>>,
    pub(in crate::host) text_size: Option<Result<u8, TextSizeError>>,
    pub(in crate::host) answer_language: Option<(u64, Result<MeetingLanguage, LanguageSaveError>)>,
    pub(in crate::host) whisper_language: Option<(u64, Result<WhisperLanguage, LanguageSaveError>)>,
    pub(in crate::host) meeting_context:
        Option<Result<MeetingContextSettings, MeetingContextSaveFailure>>,
    pub(in crate::host) custom_answer:
        Option<Result<CustomAnswerSettingsUpdate, ApiAnswerSettingsFailure>>,
}

impl SettingsReplies {
    pub(super) fn reject_while_closing(&mut self, event: PanelEvent) {
        const CLOSING: &str = "The settings panel is closing.";
        let rejected = || ApiAnswerSettingsFailure::Rejected(CLOSING.into());
        // A late request may arrive after a successful write but before the
        // receipt has left the queue. Never overwrite a previous decision.
        match event {
            PanelEvent::SetLocalAnswerSettings(_) | PanelEvent::PublishLocalAnswer { .. } => {
                let _ = self.local_answer.get_or_insert_with(|| Err(CLOSING.into()));
            }
            PanelEvent::PublishApiAnswer { .. }
            | PanelEvent::SetApiAnswerSettings(_)
            | PanelEvent::ReuseApiAnswerSettings(_)
            | PanelEvent::ConfirmApiImageInput(_) => {
                let _ = self.api_answer.get_or_insert_with(|| Err(rejected()));
            }
            PanelEvent::SetCloudSpeechSettings(_) | PanelEvent::PublishCloudSpeech(_) => {
                let _ = self.cloud_speech.get_or_insert_with(|| Err(rejected()));
            }
            PanelEvent::SetCustomAnswerSettings(_) => {
                let _ = self.custom_answer.get_or_insert_with(|| Err(rejected()));
            }
            _ => {}
        }
    }

    pub(super) fn send_connections(&mut self, panel: &Helper<PanelCommand>) {
        send_pending(
            panel,
            &mut self.custom_answer,
            PanelCommand::CustomAnswerSettingsResult,
        );
        send_pending(
            panel,
            &mut self.local_answer,
            PanelCommand::LocalAnswerSettingsResult,
        );
        send_pending(
            panel,
            &mut self.api_answer,
            PanelCommand::ApiAnswerSettingsResult,
        );
        send_pending(
            panel,
            &mut self.cloud_speech,
            PanelCommand::CloudSpeechSettingsResult,
        );
    }

    pub(super) fn send_preferences(&mut self, panel: &Helper<PanelCommand>) {
        send_pending(
            panel,
            &mut self.local_speech,
            PanelCommand::LocalSpeechModelResult,
        );
        send_pending(
            panel,
            &mut self.hint_shortcut,
            PanelCommand::HintShortcutResult,
        );
        send_pending(
            panel,
            &mut self.panel_opacity,
            PanelCommand::PanelOpacityResult,
        );
        send_pending(
            panel,
            &mut self.position_lock,
            PanelCommand::PositionLockResult,
        );
        send_pending(panel, &mut self.text_size, PanelCommand::TextSizeResult);
        send_pending(panel, &mut self.answer_language, |(request_id, result)| {
            PanelCommand::AnswerLanguageResult { request_id, result }
        });
        send_pending(panel, &mut self.whisper_language, |(request_id, result)| {
            PanelCommand::WhisperLanguageResult { request_id, result }
        });
        send_pending(
            panel,
            &mut self.meeting_context,
            PanelCommand::MeetingContextResult,
        );
    }
}

/// Retain the receipt only on backpressure. An exited helper cannot be
/// replaced as the recipient of a queued reply.
pub(super) fn send_pending<T: Clone>(
    panel: &Helper<PanelCommand>,
    pending: &mut Option<T>,
    command: impl FnOnce(T) -> PanelCommand,
) {
    let _ = pending.take_if(|value| panel.try_send(command(value.clone())) != Delivery::Full);
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_mac_host::protocol::{AnswerRouteSelection, CustomAnswerSettingsRequest};
    use freely_storage::{
        CustomAnswerAuth, CustomAnswerEndpoint, CustomAnswerSettings, DesktopSettings,
    };

    fn custom_request() -> PanelEvent {
        PanelEvent::SetCustomAnswerSettings(CustomAnswerSettingsRequest {
            expected: AnswerRouteSelection::from_settings(&DesktopSettings::default()),
            proposed: None,
        })
    }

    #[test]
    fn closing_rejects_a_late_save_and_preserves_existing_receipts() {
        let mut replies = SettingsReplies::default();
        replies.reject_while_closing(custom_request());
        assert!(matches!(
            replies.custom_answer,
            Some(Err(ApiAnswerSettingsFailure::Rejected(_)))
        ));

        let saved = CustomAnswerSettings::new(
            CustomAnswerEndpoint::new(
                "https://answers.example.test/v1",
                CustomAnswerAuth::new_api_key(),
            )
            .unwrap(),
            "exact-model".into(),
        )
        .unwrap();
        for receipt in [
            Ok(CustomAnswerSettingsUpdate {
                saved: Some(saved),
                retired_api_answer: None,
                retired_custom_answer: None,
                durability_warning: false,
            }),
            Err(ApiAnswerSettingsFailure::PublicationUnknown(
                "unconfirmed fixture".into(),
            )),
        ] {
            replies.custom_answer = Some(receipt.clone());
            replies.reject_while_closing(custom_request());
            assert_eq!(replies.custom_answer, Some(receipt));
        }
    }
}
