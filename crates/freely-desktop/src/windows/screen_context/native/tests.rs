use super::source::CaptureFuture;
use super::*;
use crate::windows_screen_context::automatic::AutomaticCaptureCredit;
use freely_app::{CapturedVisualFrame, ScreenCapture, ScreenCaptureRequest, ScreenCapturing};
use freely_core::{GenerationIdentity, SessionEpoch};
use freely_platform_win::screen_capture::ScreenFrame;
use freely_storage::ApiAnswerProvider;
use std::future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::time::Instant as TokioInstant;

#[derive(Default)]
struct FixtureSource {
    calls: AtomicUsize,
    closed: AtomicBool,
    stalled: AtomicBool,
    worker_admission: Mutex<Option<ImageAdmission>>,
}

impl ScreenSource for FixtureSource {
    fn is_available(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
    }

    fn capture(&self, crop: Option<ScreenCrop>, admitted: ImageAdmission) -> CaptureFuture<'_> {
        Box::pin(async move {
            if !admitted() {
                return Err(ScreenCaptureError::Cancelled);
            }
            let marker = self.calls.fetch_add(1, Ordering::AcqRel) as u8;
            if self.stalled.load(Ordering::Acquire) {
                *self.worker_admission.lock() = Some(admitted);
                return future::pending().await;
            }
            let size = crop.map_or(
                ScreenSize {
                    width: 2,
                    height: 1,
                },
                |crop| ScreenSize {
                    width: crop.width,
                    height: crop.height,
                },
            );
            let bgra = [marker, 32, 64, 255].repeat((size.width * size.height) as usize);
            Ok(ScreenFrame { size, bgra })
        })
    }
}

fn verified_settings() -> ApiAnswerSettings {
    let mut settings = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "fixture-model".into());
    assert!(settings.record_image_input_verification());
    settings
}

fn select_fixture(
    context: &WindowsScreenContext,
    crop: Option<ScreenCrop>,
) -> (Arc<FixtureSource>, ScreenSelection) {
    let source = Arc::<FixtureSource>::default();
    let scope = context.stage_source(source.clone(), crop).unwrap();
    context.configure(ScreenContextMode::Off, Some(scope.clone()));
    (source, scope)
}

#[tokio::test]
async fn end_waits_for_native_preview_after_the_foreground_wait_is_cancelled() {
    let settings = verified_settings();
    let context = WindowsScreenContext::new(Some(&settings));
    let (source, _) = select_fixture(&context, None);
    source.stalled.store(true, Ordering::Release);
    let preview = context.preview();
    tokio::pin!(preview);
    tokio::select! {
        biased;
        _ = &mut preview => panic!("fixture should wait for revocation"),
        _ = future::ready(()) => {}
    }
    let worker = source.worker_admission.lock().take().unwrap();
    assert!(worker());

    let deadline = TokioInstant::now() - Duration::from_millis(1);
    context.close_capture_workers();
    assert!(!worker());
    assert!(matches!(
        context.reserve_still_capture(0),
        Err(ScreenContextError::Stale)
    ));
    context.clear();
    assert_eq!(preview.await.err(), Some(ScreenContextError::Stale));
    let drained = context.drain_capture_workers(deadline);
    tokio::pin!(drained);
    tokio::select! {
        biased;
        _ = &mut drained => panic!("native preview should still be owned"),
        _ = future::ready(()) => {}
    }
    drop(worker);
    assert!(!drained.await);

    let next = WindowsScreenContext::new(Some(&settings));
    select_fixture(&next, None);
    assert!(next.preview().await.is_ok());
}

#[tokio::test]
async fn end_waits_for_a_running_png_worker_after_its_caller_is_cancelled() {
    let context = WindowsScreenContext::new(None);
    let admission = context.reserve_still_capture(0).unwrap();
    let (entered, worker_started) = tokio::sync::oneshot::channel();
    let (release, worker_release) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered));
    let worker_release = Mutex::new(worker_release);
    let admitted: ImageAdmission = Arc::new(move || {
        let _ = entered.lock().take().unwrap().send(());
        let _ = worker_release.lock().recv();
        admission()
    });
    let frame = ScreenFrame {
        size: ScreenSize {
            width: 1,
            height: 1,
        },
        bgra: vec![0, 0, 0, 255],
    };
    let mut encode = Box::pin(png::encode(frame, admitted));
    tokio::select! {
        _ = &mut encode => panic!("PNG worker should still be running"),
        started = worker_started => started.unwrap(),
    }

    let deadline = TokioInstant::now() - Duration::from_millis(1);
    context.close_capture_workers();
    drop(encode);
    let drained = context.drain_capture_workers(deadline);
    tokio::pin!(drained);
    tokio::select! {
        biased;
        _ = &mut drained => panic!("PNG worker should still be owned"),
        _ = future::ready(()) => {}
    }
    release.send(()).unwrap();
    assert!(!drained.await);
}

#[test]
fn only_the_exact_verified_responses_route_can_receive_screen_frames() {
    let mut settings = verified_settings();
    assert!(WindowsScreenContext::new(None).recipient().is_none());
    let context = WindowsScreenContext::new(Some(&settings));
    assert_eq!(context.recipient().unwrap().model_id, "fixture-model");
    settings.credential_id = verified_settings().credential_id;
    assert!(WindowsScreenContext::new(Some(&settings))
        .recipient()
        .is_none());
    let mut settings = verified_settings();
    settings.set_model("other-model".into());
    assert!(WindowsScreenContext::new(Some(&settings))
        .recipient()
        .is_none());
    let mut settings = verified_settings();
    settings.provider = ApiAnswerProvider::Xai;
    assert!(WindowsScreenContext::new(Some(&settings))
        .recipient()
        .is_none());
    assert!(settings.record_image_input_verification());
    let xai = WindowsScreenContext::new(Some(&settings));
    let recipient = xai.recipient().unwrap();
    assert_eq!(recipient.provider_label, ApiAnswerProvider::Xai.label());
    assert_eq!(recipient.connection_id, settings.credential_id.to_string());
    assert_eq!(recipient.model_id, settings.model);
    settings.provider = ApiAnswerProvider::Anthropic;
    assert!(WindowsScreenContext::new(Some(&settings))
        .recipient()
        .is_none());
}

#[tokio::test]
async fn owned_automatic_requires_committed_scope_and_fences_returned_upload() {
    let settings = verified_settings();
    let panel = WindowsScreenContext::new(Some(&settings));
    let (_, approved) = select_fixture(&panel, None);
    let preview = panel.preview().await.unwrap();
    let child = WindowsScreenContext::new(Some(&settings));
    let epoch = SessionEpoch::new(1);
    let grant = VisualSnapshotId::new();
    let (broker, mut requests) = OwnedAutomaticCapture::new(
        grant,
        epoch,
        Arc::new(|| true),
        AutomaticCaptureCredit::new(1, Arc::new(|| true), Arc::new(|| {})),
    );
    let scope = child
        .stage_owned_automatic(&preview.recipient, approved, Arc::clone(&broker))
        .unwrap();
    assert_eq!(scope.source_id, grant.raw_value().to_string());
    let request = ScreenCaptureRequest {
        identity: GenerationIdentity::new(epoch, QuestionId::new(), 1),
        manual: false,
        mode: ScreenContextMode::Automatic,
        consent_revision: 2,
    };
    assert!(child.capture_for_generation(request).await.is_err());
    child.configure(ScreenContextMode::Off, Some(scope.clone()));
    assert!(child.capture_for_generation(request).await.is_err());
    child.configure(ScreenContextMode::Automatic, Some(scope));
    assert!(child
        .capture_for_generation(ScreenCaptureRequest {
            mode: ScreenContextMode::Manual,
            ..request
        })
        .await
        .is_err());
    assert!(requests.try_recv().is_err());

    let captured = {
        let capture = child.capture_for_generation(request);
        tokio::pin!(capture);
        let issued = tokio::select! {
            request = requests.recv() => request.unwrap(),
            _ = &mut capture => panic!("owned Automatic must request its frame"),
        };
        assert_eq!(issued.identity, request.identity);
        assert_eq!(issued.consent_revision, request.consent_revision);
        assert_eq!(issued.grant, grant);
        assert!(broker.fulfill(
            issued,
            issued.requested_at,
            CapturedVisualFrame {
                png: preview.png.to_vec(),
                width: preview.width,
                height: preview.height,
                selection_revision: u64::MAX,
            }
        ));
        capture.await.unwrap()
    };
    assert_eq!(
        captured.frame.selection_revision,
        child.state.lock().revision
    );
    assert_eq!(captured.frame.png, preview.png.as_ref());
    assert!(child.is_current(captured.frame.selection_revision));
    let upload = captured.upload_admission.unwrap();
    assert!(upload());
    drop(child);
    assert!(!broker.is_available());
    assert!(!upload());
}

#[tokio::test]
async fn replacing_owned_automatic_scope_cancels_a_pending_request() {
    let settings = verified_settings();
    let child = WindowsScreenContext::new(Some(&settings));
    let recipient = child.recipient().unwrap().clone();
    let epoch = SessionEpoch::new(1);
    let aborted = Arc::new(AtomicBool::new(false));
    let (broker, mut requests) = OwnedAutomaticCapture::new(
        VisualSnapshotId::new(),
        epoch,
        Arc::new(|| true),
        AutomaticCaptureCredit::new(1, Arc::new(|| true), {
            let aborted = Arc::clone(&aborted);
            Arc::new(move || aborted.store(true, Ordering::Release))
        }),
    );
    let scope = child
        .stage_owned_automatic(
            &recipient,
            ScreenSelection {
                source_id: VisualSnapshotId::new().raw_value().to_string(),
                display_crop: None,
            },
            Arc::clone(&broker),
        )
        .unwrap();
    child.configure(ScreenContextMode::Off, Some(scope.clone()));
    child.configure(ScreenContextMode::Automatic, Some(scope));

    let capture = child.capture_for_generation(ScreenCaptureRequest {
        identity: GenerationIdentity::new(epoch, QuestionId::new(), 1),
        manual: false,
        mode: ScreenContextMode::Automatic,
        consent_revision: 1,
    });
    tokio::pin!(capture);
    let issued = tokio::select! {
        request = requests.recv() => request.unwrap(),
        _ = &mut capture => panic!("owned Automatic must request its frame"),
    };
    select_fixture(&child, None);
    assert!(capture.await.is_err());
    assert!(aborted.load(Ordering::Acquire));
    assert!(!broker.is_available());
    assert!(!broker.reject(issued));
}

#[tokio::test]
async fn transferred_review_authorizes_exactly_one_child_frame_and_fences_revocation() {
    let settings = verified_settings();
    let panel = WindowsScreenContext::new(Some(&settings));
    let child = WindowsScreenContext::new(Some(&settings));
    let (source, panel_scope) = select_fixture(&panel, None);
    let preview = panel.preview().await.unwrap();
    let wrong_route = WindowsScreenContext::new(Some(&verified_settings()));
    assert!(matches!(
        panel.take_reviewed_frame(preview.id, wrong_route.recipient().unwrap()),
        Err(ScreenContextError::RecipientChanged)
    ));
    let (reviewed, remaining) = panel
        .take_reviewed_frame(preview.id, &preview.recipient)
        .unwrap();
    assert!(Arc::ptr_eq(&reviewed.png, &preview.png));
    assert!(!panel.is_preview_current(preview.id));
    panel.configure(ScreenContextMode::Manual, Some(panel_scope.clone()));
    assert!(matches!(
        panel.capture_approved(true).await,
        Err(ScreenContextError::ConfirmationRequired)
    ));

    let admitted = Arc::new(AtomicBool::new(true));
    let child_gate = admitted.clone();
    let upload = Arc::new(AtomicBool::new(true));
    let upload_gate = upload.clone();
    let child_scope = child
        .stage_owned_frame(
            reviewed,
            remaining,
            Arc::new(move || child_gate.load(Ordering::Acquire)),
            Arc::new(move || upload_gate.load(Ordering::Acquire)),
        )
        .unwrap();
    assert_ne!(child_scope.source_id, panel_scope.source_id);
    child.configure(ScreenContextMode::Off, Some(child_scope.clone()));
    child.configure(ScreenContextMode::Manual, Some(child_scope));
    assert!(matches!(
        child.capture_approved(false).await,
        Err(ScreenContextError::ConfirmationRequired)
    ));
    assert!(matches!(
        child.capture_approved(true).await,
        Err(ScreenContextError::ConfirmationRequired)
    ));
    let request = ScreenCaptureRequest {
        identity: freely_core::GenerationIdentity::new(
            freely_core::SessionEpoch::new(1),
            QuestionId::from_uuid(preview.id.raw_value()),
            1,
        ),
        manual: true,
        mode: ScreenContextMode::Manual,
        consent_revision: 1,
    };
    assert!(child
        .capture_for_generation(ScreenCaptureRequest {
            identity: freely_core::GenerationIdentity::new(
                request.identity.session_epoch,
                QuestionId::new(),
                1,
            ),
            ..request
        })
        .await
        .is_err());
    let ScreenCapture {
        frame: captured,
        upload_admission,
    } = child.capture_for_generation(request).await.unwrap();
    assert_eq!(captured.png, preview.png.as_ref());
    assert_eq!(source.calls.load(Ordering::Acquire), 1);
    assert!(child.is_current(captured.selection_revision));
    let body_gate = upload_admission.unwrap();
    assert!(body_gate());
    upload.store(false, Ordering::Release);
    assert!(!body_gate());
    // Losing permission to send bytes does not invalidate a displayed reply.
    assert!(child.is_current(captured.selection_revision));
    assert!(child.capture_for_generation(request).await.is_err());
    admitted.store(false, Ordering::Release);
    assert!(!child.is_current(captured.selection_revision));
}

#[tokio::test]
async fn manual_consent_uses_the_reviewed_crop_bytes_exactly_once() {
    let context = WindowsScreenContext::new(Some(&verified_settings()));
    let source_size = ScreenSize {
        width: 10,
        height: 3,
    };
    let (source, scope) = select_fixture(
        &context,
        Some(ScreenCrop {
            preview_size: source_size,
            x: 5,
            y: 2,
            width: 2,
            height: 1,
        }),
    );
    let preview = context.preview().await.unwrap();
    assert_eq!(preview.source_size, source_size);
    assert_eq!(preview.selection.display_crop, Some([5, 2, 2, 1]));
    assert!(context.is_preview_current(preview.id));
    let other_account = WindowsScreenContext::new(Some(&verified_settings()));
    assert_eq!(
        context.confirm_one_frame(preview.id, other_account.recipient().unwrap()),
        Err(ScreenContextError::RecipientChanged),
    );
    context
        .confirm_one_frame(preview.id, &preview.recipient)
        .unwrap();
    assert!(!context.is_preview_current(preview.id));
    context.configure(ScreenContextMode::Manual, Some(scope));
    assert!(matches!(
        context.capture_approved(false).await,
        Err(ScreenContextError::ConfirmationRequired)
    ));
    let frame = context.capture_approved(true).await.unwrap();
    assert_eq!(frame.png, preview.png.as_ref());
    assert_eq!(source.calls.load(Ordering::Acquire), 1);
    assert!(context.is_current(frame.selection_revision));
    let admission = context.image_admission(&frame).unwrap();
    assert!(admission());
    assert!(matches!(
        context.capture_approved(true).await,
        Err(ScreenContextError::ConfirmationRequired)
    ));
    source.closed.store(true, Ordering::Release);
    assert!(!context.is_current(frame.selection_revision));
    assert!(!admission());
    assert_eq!(
        context.refresh_source_availability(),
        Err(ScreenCaptureError::SourceUnavailable.into())
    );
    assert_eq!(
        context.refresh_source_availability(),
        Err(ScreenCaptureError::SourceUnavailable.into())
    );
    context.configure(ScreenContextMode::Off, None);
    assert_eq!(context.refresh_source_availability(), Ok(()));
}

#[tokio::test]
async fn automatic_captures_need_their_own_confirmation_and_revoke_in_flight() {
    let context = WindowsScreenContext::new(Some(&verified_settings()));
    let (source, scope) = select_fixture(&context, None);
    let preview = context.preview().await.unwrap();
    context
        .confirm_one_frame(preview.id, &preview.recipient)
        .unwrap();
    context.configure(ScreenContextMode::Automatic, Some(scope.clone()));
    assert!(matches!(
        context.capture_approved(false).await,
        Err(ScreenContextError::ConfirmationRequired)
    ));
    context.configure(ScreenContextMode::Off, Some(scope.clone()));
    let preview = context.preview().await.unwrap();
    context
        .confirm_automatic(preview.id, &preview.recipient)
        .unwrap();
    context.configure(ScreenContextMode::Automatic, Some(scope));
    let fresh = context.capture_approved(false).await.unwrap();
    assert_ne!(fresh.png, preview.png.as_ref());

    source.stalled.store(true, Ordering::Release);
    let pending = context.capture_approved(false);
    tokio::pin!(pending);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("fixture should wait for revocation"),
        _ = future::ready(()) => {}
    }
    let worker_admission = source.worker_admission.lock().take().unwrap();
    assert!(worker_admission());
    context.clear();
    // The native worker sees revocation even before the outer future
    // has been polled again and dropped its cancellation guard.
    assert!(!worker_admission());
    assert_eq!(pending.await.unwrap_err(), ScreenContextError::Stale);
    assert!(!context.is_current(fresh.selection_revision));
}

#[tokio::test]
async fn dropping_the_meeting_invalidates_a_transferred_upload_permit() {
    let settings = verified_settings();
    let panel = WindowsScreenContext::new(Some(&settings));
    select_fixture(&panel, None);
    let preview = panel.preview().await.unwrap();
    let (frame, remaining) = panel
        .take_reviewed_frame(preview.id, &preview.recipient)
        .unwrap();
    let child = WindowsScreenContext::new(Some(&settings));
    let scope = child
        .stage_owned_frame(frame, remaining, Arc::new(|| true), Arc::new(|| true))
        .unwrap();
    child.configure(ScreenContextMode::Off, Some(scope.clone()));
    child.configure(ScreenContextMode::Manual, Some(scope));
    let request = ScreenCaptureRequest {
        identity: GenerationIdentity::new(
            SessionEpoch::new(1),
            QuestionId::from_uuid(preview.id.raw_value()),
            1,
        ),
        manual: true,
        mode: ScreenContextMode::Manual,
        consent_revision: 1,
    };
    let capture = child.capture_for_generation(request).await.unwrap();
    let permitted = capture.upload_admission.unwrap();
    assert!(permitted());
    drop(child);
    assert!(!permitted());
}
