//! Teardown keeps the desktop unavailable until the session child and all
//! capture workers retire. An unconfirmed retirement must block a new start.
use super::{
    meeting_updates::selected_local_speech_model, presentation, session,
    session::LocalModelPreparation, SetupWindow,
};
use freely_app::SessionStatusSlice;
use freely_core::{AudioSource, SessionPhase, SourceStatus};
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, DesktopSettingsStore};
use gpui::{Context, Window};
use std::sync::Arc;
use tokio::time::Instant;

impl SetupWindow {
    pub(super) fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.display_ui_hidden() || self.diagnostic_export.busy() {
            return false;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return true;
        };
        if desktop
            .meeting
            .as_ref()
            .is_some_and(|meeting| meeting.screen_control.picking())
        {
            return false;
        }
        if !desktop.is_idle() {
            desktop.close_after_stop = Some(Window::window_handle(window));
            self.offer_end(window, cx);
            return false;
        }
        self.close_speech_setup(cx);
        // Cancel browser waiting before draining any in-flight durable save.
        self.discard_chatgpt_settings(cx);
        self.close_settings(cx);
        if let Some(tray) = self.tray() {
            tray.block();
        }
        true
    }

    pub(super) fn end_meeting(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        if desktop
            .meeting
            .as_ref()
            .is_some_and(|meeting| meeting.saving || meeting.screen_control.picking())
        {
            return;
        }
        let Some(mut active) = desktop.meeting.take() else {
            return;
        };
        let status = active.meeting.slices().subscribe_session_status();
        let saved = active.view.saved.is_some() || desktop.last_saved.is_some();
        let failed_start_model = active
            .local_speech_model
            .as_ref()
            .filter(|_| failed_start_before_capture(&status.borrow()))
            .cloned();
        let deadline = active.meeting.begin_end(&desktop.runtime);
        self.context_settings = None;
        self.hint_shortcut_editor = None;
        // A queued status update can lose its view owner when End removes the
        // meeting. Read the source's sticky acknowledgment after stop as well.
        if status.borrow().capture_started {
            self.meeting_context_draft = None;
        }
        let presentation_workers = active.presentation.close_for_end(cx);
        let image = active.screen_control.retire();
        let window = self.window;
        let broke_off = active.broke_off();
        desktop.stopping = true;
        desktop.last_voices = std::mem::take(&mut active.view.trace);
        let screen = Arc::clone(&active.meeting.screen);
        let mut stop = desktop.runtime.spawn(async move {
            let (meeting, presentation, screen_on_time) = tokio::join!(
                active.meeting.stop(),
                presentation::drain_workers(presentation_workers, deadline),
                screen.drain_capture_workers(deadline)
            );
            let presentation_on_time = presentation?;
            meeting?;
            anyhow::ensure!(
                presentation_on_time,
                "The Windows Presentation capture took longer than two seconds to stop."
            );
            anyhow::ensure!(
                screen_on_time,
                "The Windows screen capture took longer than two seconds to stop."
            );
            Ok(())
        });
        cx.spawn(async move |this, cx| {
            if let Some(image) = image {
                let _ = window.update(cx, |_, window, _| window.drop_image(image));
            }
            let result = tokio::select! {
                biased;
                completed = &mut stop => completed,
                () = cx.background_executor().timer(deadline.saturating_duration_since(Instant::now())) => {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(desktop) = &mut this.desktop {
                            desktop.error = Some("Waiting for the previous meeting to exit.".into());
                            cx.notify();
                        }
                    });
                    stop.await
                }
            }
                .map_err(|_| anyhow::Error::from(session::isolated::UnconfirmedRetirement))
                .and_then(|result| result);
            let close = this.update(cx, |this, cx| {
                let desktop = this.desktop.as_mut()?;
                let capture_started = status.borrow().capture_started;
                if capture_started {
                    desktop.onboarding = None;
                    this.meeting_context_draft = None;
                    this.transcription_only = false;
                }
                if capture_started && result.is_ok() && desktop.close_after_stop.is_none() {
                    if let Some(owner) = &mut this.display_share {
                        owner.note_meeting_ended();
                    }
                }
                // A failed audio start does not identify the cause. Verify the
                // exact local installation after clean retirement to classify it.
                let recheck_model = result.is_ok()
                    && !capture_started
                    && desktop.meeting.is_none()
                    && desktop.close_after_stop.is_none()
                    && failed_start_model.as_ref().is_some_and(|model| {
                        is_current_ready_local_model(
                            model,
                            &desktop.local_model,
                            &desktop.settings,
                            &desktop.settings_store,
                        )
                    });
                desktop.stopping = result
                    .as_ref()
                    .is_err_and(|error| error.is::<session::isolated::UnconfirmedRetirement>());
                desktop.ended_unsaved = capture_started && result.is_ok() && !saved;
                desktop.last_voices.clear();
                desktop.error = None;
                if let Err(error) = result {
                    if capture_started {
                        // The meeting itself already said that it broke off.
                        desktop.error =
                            (!broke_off || desktop.stopping).then(|| error.to_string());
                    } else {
                        desktop.note_start_failure(&error);
                        desktop.fail_start(error.to_string());
                    }
                }
                let close = if desktop.stopping {
                    None
                } else {
                    desktop.close_after_stop.take()
                };
                if recheck_model {
                    this.prepare_model(false, cx);
                } else {
                    cx.notify();
                }
                close
            });
            if let Ok(Some(handle)) = close {
                let _ = this.update(cx, |this, cx| {
                    this.retire_settings(cx);
                    if let Some(tray) = this.tray() {
                        tray.block();
                    }
                });
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
        cx.notify();
    }
}

fn failed_start_before_capture(status: &SessionStatusSlice) -> bool {
    status.session_id.is_some()
        && status.phase == SessionPhase::Recovering
        && !status.capture_started
        && !status.system_paused
        && AudioSource::ALL.iter().all(|source| {
            matches!(
                status.sources.get(source),
                Some(SourceStatus::Stopped | SourceStatus::Failed(_))
            )
        })
        && status
            .sources
            .values()
            .any(|status| matches!(status, SourceStatus::Failed(_)))
}

fn is_current_ready_local_model(
    started_model: &DesktopLocalSpeechModel,
    model: &LocalModelPreparation,
    settings: &DesktopSettings,
    store: &DesktopSettingsStore,
) -> bool {
    selected_local_speech_model(settings) == Some(started_model)
        && model.is_ready_for(started_model)
        && store.read_with_revision().is_ok_and(|(saved, revision)| {
            revision.is_some() && selected_local_speech_model(&saved) == Some(started_model)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::ModelState;
    use freely_core::{AppError, AppErrorCategory, AppErrorDomain};
    use freely_storage::{CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings};
    use uuid::Uuid;

    #[test]
    fn recovery_requires_a_settled_failed_start_without_acknowledged_capture() {
        let failure = SourceStatus::Failed(AppError::new(
            AppErrorDomain::Audio,
            AppErrorCategory::Unavailable,
            "Audio could not start.",
            "source_unavailable",
        ));
        let status = SessionStatusSlice {
            session_id: Some(Uuid::new_v4()),
            phase: SessionPhase::Recovering,
            sources: [
                (AudioSource::LocalUser, failure.clone()),
                (AudioSource::SystemAudio, SourceStatus::Stopped),
            ]
            .into(),
            ..Default::default()
        };
        assert!(failed_start_before_capture(&status));
        assert!(!failed_start_before_capture(&SessionStatusSlice {
            capture_started: true,
            ..status.clone()
        }));
        assert!(!failed_start_before_capture(&SessionStatusSlice {
            session_id: None,
            ..status.clone()
        }));
        assert!(!failed_start_before_capture(&SessionStatusSlice {
            phase: SessionPhase::Stopping,
            ..status.clone()
        }));
        let mut unsettled = status;
        unsettled
            .sources
            .insert(AudioSource::SystemAudio, SourceStatus::Preparing);
        assert!(!failed_start_before_capture(&unsettled));
        unsettled.sources.insert(AudioSource::SystemAudio, failure);
        assert!(failed_start_before_capture(&unsettled));
        unsettled.system_paused = true;
        assert!(!failed_start_before_capture(&unsettled));
        unsettled.system_paused = false;
        unsettled.sources.remove(&AudioSource::SystemAudio);
        assert!(!failed_start_before_capture(&unsettled));
    }

    #[test]
    fn recovery_rechecks_only_the_ready_local_model_still_committed_after_end() {
        let root = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(root.path());
        let settings = DesktopSettings::default();
        let started = &settings.local_speech;
        let mut model = LocalModelPreparation::new(started.clone(), root.path());
        model.state = ModelState::Ready;
        let is_current = |model: &LocalModelPreparation, settings: &DesktopSettings| {
            is_current_ready_local_model(started, model, settings, &store)
        };

        assert!(!is_current(&model, &settings));
        store.open_writer().unwrap().save(&settings).unwrap();
        assert!(is_current(&model, &settings));

        let mut changed = settings.clone();
        changed.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        assert!(!is_current(&model, &changed));
        store.open_writer().unwrap().save(&changed).unwrap();
        assert!(!is_current(&model, &settings));

        let mut cloud = settings.clone();
        cloud.cloud_speech = Some(CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        ));
        store.open_writer().unwrap().save(&cloud).unwrap();
        assert!(!is_current(&model, &settings));

        store.open_writer().unwrap().save(&settings).unwrap();
        model.state = ModelState::Checking;
        assert!(!is_current(&model, &settings));
    }
}
