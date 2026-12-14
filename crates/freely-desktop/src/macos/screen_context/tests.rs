use super::*;
use std::future;

fn recipient() -> ScreenContextRecipient {
    ScreenContextRecipient {
        connection_id: "model-route-and-account".into(),
        provider_label: "Fixture endpoint".into(),
        model_id: "vision-model".into(),
    }
}

fn selection(source_id: &str) -> Option<ScreenSelection> {
    Some(ScreenSelection {
        source_id: source_id.into(),
        display_crop: None,
    })
}

fn frame(marker: u8) -> ScreenFrame {
    ScreenFrame {
        source_geometry: ScreenGeometry {
            width_points: 1440.,
            height_points: 900.,
            point_pixel_scale: 2.,
        },
        width: 1,
        height: 1,
        png: vec![marker],
    }
}

async fn fixture_preview(context: &MacScreenContext) -> ScreenPreview {
    context
        .preview_with(|_| future::ready(Ok(frame(10))))
        .await
        .unwrap()
}

async fn no_native_capture(_: ScreenCaptureSelection) -> Result<ScreenFrame, ScreenCaptureError> {
    panic!("one-frame confirmation must use the preview's pixels")
}

#[tokio::test]
async fn upload_permission_follows_the_exact_selection_after_the_provider_takes_the_frame() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    let source = selection("display:11");
    context.configure(ScreenContextMode::Off, source.clone());
    let preview = fixture_preview(&context).await;
    context.confirm_one_frame(preview.id, &recipient).unwrap();
    context.configure(ScreenContextMode::Manual, source.clone());
    let frame = context
        .capture_with(true, no_native_capture, |_| future::ready(Ok(())))
        .await
        .unwrap();
    let still_allowed = context.image_admission(&frame).expect("guard the upload");
    drop(frame);
    assert!(still_allowed());
    context.configure(ScreenContextMode::Off, source.clone());
    assert!(!still_allowed());
    context.configure(ScreenContextMode::Manual, source);
    assert!(!still_allowed(), "same source, different approval");
}

#[tokio::test]
async fn cancelled_preview_releases_only_its_own_pending_slot() {
    let context = MacScreenContext::new(Some(recipient()));
    context.configure(ScreenContextMode::Off, selection("display:1"));
    let mut pending = Box::pin(context.preview_with(|_| future::pending()));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(pending.as_mut().poll(cx).is_pending()))
            .await
    );
    assert!(matches!(
        context.preview_with(no_native_capture).await,
        Err(ScreenContextError::PreviewInProgress)
    ));
    context.discard_preview();
    let fresh = fixture_preview(&context).await;
    drop(pending);
    context.confirm_one_frame(fresh.id, &recipient()).unwrap();
}

#[tokio::test]
async fn manual_consent_consumes_only_the_bytes_previewed_for_the_confirmed_route() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    let selection = selection("window:113:123");
    context.configure(ScreenContextMode::Off, selection.clone());
    let preview = fixture_preview(&context).await;
    let wrong_recipient = ScreenContextRecipient {
        connection_id: "another-account".into(),
        ..recipient.clone()
    };
    assert_eq!(
        context.confirm_one_frame(preview.id, &wrong_recipient),
        Err(ScreenContextError::RecipientChanged)
    );
    context.confirm_one_frame(preview.id, &recipient).unwrap();
    assert_eq!(
        context.confirm_one_frame(preview.id, &recipient),
        Err(ScreenContextError::ConfirmationRequired)
    );
    context.configure(ScreenContextMode::Manual, selection);
    let captured = context
        .capture_with(true, no_native_capture, |selection| {
            assert_eq!(selection.reviewed_geometry, Some(frame(10).source_geometry));
            future::ready(Ok(()))
        })
        .await
        .unwrap();
    assert_eq!(captured.png, &*preview.png);
    assert!(context.is_current(captured.selection_revision));
    let replay = context
        .capture_with(true, no_native_capture, |_| future::ready(Ok(())))
        .await;
    assert!(matches!(
        replay,
        Err(ScreenContextError::ConfirmationRequired)
    ));
    context.clear();
    assert!(!context.is_current(captured.selection_revision));
}

#[tokio::test]
async fn automatic_capture_requires_its_own_consent_and_uses_a_fresh_frame() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    let selection = selection("display:11");
    context.configure(ScreenContextMode::Off, selection.clone());
    let preview = fixture_preview(&context).await;
    context.confirm_one_frame(preview.id, &recipient).unwrap();
    context.configure(ScreenContextMode::Automatic, selection.clone());
    let denied = context
        .capture_with(false, no_native_capture, |_| future::ready(Ok(())))
        .await;
    assert!(matches!(
        denied,
        Err(ScreenContextError::ConfirmationRequired)
    ));

    context.configure(ScreenContextMode::Off, selection.clone());
    let preview = fixture_preview(&context).await;
    context.confirm_automatic(preview.id, &recipient).unwrap();
    context.configure(ScreenContextMode::Automatic, selection);
    let captured = context
        .capture_with(
            false,
            |_| future::ready(Ok(frame(20))),
            |_| async { panic!("automatic capture performs its own native selection check") },
        )
        .await
        .unwrap();
    assert_eq!(captured.png, vec![20]);
    assert!(context.is_current(captured.selection_revision));
}

#[tokio::test]
async fn automatic_capture_retires_a_changed_source_until_a_new_review() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    let source = selection("window:31:95");
    context.configure(ScreenContextMode::Off, source.clone());
    let preview = fixture_preview(&context).await;
    context.confirm_automatic(preview.id, &recipient).unwrap();
    context.configure(ScreenContextMode::Automatic, source);
    let lost = context
        .capture_with(
            false,
            |selection| {
                // The user's 1x1 encoded preview came from a much larger native source.
                assert_eq!(selection.reviewed_geometry, Some(frame(10).source_geometry));
                future::ready(Err(ScreenCaptureError::SourceUnavailable))
            },
            |_| future::ready(Ok(())),
        )
        .await;
    assert!(matches!(
        lost,
        Err(ScreenContextError::Native(
            ScreenCaptureError::SourceUnavailable
        ))
    ));
    assert!(matches!(
        context
            .capture_with(false, no_native_capture, |_| future::ready(Ok(())))
            .await,
        Err(ScreenContextError::ContextOff)
    ));
}

#[tokio::test]
async fn changing_the_selection_revokes_the_preview_and_its_in_flight_capture() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    context.configure(ScreenContextMode::Off, selection("display:1"));
    let old_preview = fixture_preview(&context).await;
    let (started, loading) = tokio::sync::oneshot::channel();
    let pending = context.preview_with(|_| async {
        started.send(()).unwrap();
        future::pending().await
    });
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => assert!(matches!(result, Err(ScreenContextError::Stale))),
        result = loading => {
            result.unwrap();
            context.configure(ScreenContextMode::Off, selection("display:2"));
        }
    }
    assert!(matches!(pending.await, Err(ScreenContextError::Stale)));
    assert_eq!(
        context.confirm_one_frame(old_preview.id, &recipient),
        Err(ScreenContextError::ConfirmationRequired)
    );
    assert_eq!(
        fixture_preview(&context).await.selection.source_id,
        "display:2"
    );
}

#[tokio::test]
async fn source_loss_prevents_sending_a_preview_and_cannot_clear_a_later_selection() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    let mut losses = context.source_losses();
    let source = selection("display:1");
    context.configure(ScreenContextMode::Off, source.clone());
    let preview = fixture_preview(&context).await;
    context.confirm_one_frame(preview.id, &recipient).unwrap();
    context.configure(ScreenContextMode::Manual, source);
    let result = context
        .capture_with(true, no_native_capture, |_| {
            future::ready(Err(ScreenCaptureError::SourceUnavailable))
        })
        .await;
    assert!(matches!(
        result,
        Err(ScreenContextError::Native(
            ScreenCaptureError::SourceUnavailable
        ))
    ));
    losses.changed().await.unwrap();
    let loss = losses.borrow_and_update().clone().unwrap();
    assert!(context.is_current_loss(&loss));
    context.configure(ScreenContextMode::Off, selection("display:2"));
    assert!(!context.is_current_loss(&loss));
}

#[tokio::test]
async fn unverified_recipient_never_attempts_preview_capture() {
    let context = MacScreenContext::new(None);
    context.configure(ScreenContextMode::Off, selection("display:1"));
    assert!(matches!(
        context.preview_with(no_native_capture).await,
        Err(ScreenContextError::RecipientUnavailable),
    ));
}

#[tokio::test]
async fn an_expired_or_discarded_preview_does_not_leave_an_approval() {
    let recipient = recipient();
    let context = MacScreenContext::new(Some(recipient.clone()));
    let source = selection("display:1");
    context.configure(ScreenContextMode::Off, source.clone());
    let expired = fixture_preview(&context).await;
    {
        let mut state = context.state.lock();
        let Review::Ready(preview) = &mut state.review else {
            panic!("missing preview")
        };
        preview.expires_at = Instant::now();
    }
    assert_eq!(
        context.confirm_one_frame(expired.id, &recipient),
        Err(ScreenContextError::ConfirmationRequired)
    );
    let pending = fixture_preview(&context).await;
    context.confirm_one_frame(pending.id, &recipient).unwrap();
    context.discard_preview();
    context.configure(ScreenContextMode::Manual, source);
    let captured = context
        .capture_with(true, no_native_capture, |_| future::ready(Ok(())))
        .await;
    assert!(matches!(
        captured,
        Err(ScreenContextError::ConfirmationRequired)
    ));
}
