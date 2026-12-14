use freely_core::*;

fn visual_snap(
    selection: SelectionEpoch,
    source: &str,
    epoch: SessionEpoch,
    question: &QuestionState,
    time: f64,
    bytes: usize,
) -> VisualSnapshot {
    VisualSnapshot {
        id: VisualSnapshotId::new(),
        source_selection: source.to_string(),
        capture_time: time,
        selection_epoch: selection,
        session_epoch: epoch,
        question_id: Some(question.id),
        question_revision: Some(question.revision),
        width: 1_024,
        height: 768,
        content_hash: "fixture-content-hash".to_string(),
        image: vec![0u8; bytes],
        mime_type: "image/png".to_string(),
        ocr: None,
    }
}

#[test]
fn screenshot_completing_after_selection_changed_cannot_commit() {
    let mut state = VisualContextState::new();
    state.configure(ScreenContextMode::Manual, Some("window-42".into()));
    let question = QuestionState::manual("Explain the selected diagram");
    let pending = visual_snap(
        state.selection_epoch(),
        "window-42",
        SessionEpoch::new(1),
        &question,
        5.0,
        32,
    );
    state.configure(ScreenContextMode::Manual, Some("window-84".into()));
    assert!(!state.accept(pending, SessionEpoch::new(1), Some(&question), 6.0));
    assert!(state.active().is_none());
    let next = visual_snap(
        state.selection_epoch(),
        "window-84",
        SessionEpoch::new(1),
        &question,
        5.0,
        32,
    );
    assert!(state.accept(next, SessionEpoch::new(1), Some(&question), 6.0));
    assert!(state
        .selected_image(SessionEpoch::new(1), &question, 36.0)
        .is_none());
}

#[test]
fn disabled_screen_consent_purges_and_fences_everything() {
    let mut state = VisualContextState::new();
    let question = QuestionState::manual("Explain code on screen");
    state.configure(ScreenContextMode::Automatic, Some("window-42".into()));
    let snapshot = visual_snap(
        state.selection_epoch(),
        "window-42",
        SessionEpoch::new(1),
        &question,
        5.0,
        32,
    );
    assert!(state.accept(snapshot.clone(), SessionEpoch::new(1), Some(&question), 6.0));
    state.configure(ScreenContextMode::Off, Some("window-42".into()));
    assert!(state.active().is_none());
    assert!(!state.accept(snapshot.clone(), SessionEpoch::new(1), Some(&question), 7.0));
    assert!(state
        .selected_image(SessionEpoch::new(1), &question, 7.0)
        .is_none());
    state.configure(ScreenContextMode::Manual, Some("window-42".into()));
    assert!(!state.accept(snapshot, SessionEpoch::new(1), Some(&question), 7.0));
}

#[test]
fn visual_question_session_bytes_and_source_disappear_fences() {
    let mut state = VisualContextState::new();
    state.configure(ScreenContextMode::Manual, Some("window-42".into()));
    let question = QuestionState::manual("Explain this diagram");
    let snapshot = visual_snap(
        state.selection_epoch(),
        "window-42",
        SessionEpoch::new(1),
        &question,
        5.0,
        32,
    );
    assert!(!state.accept(snapshot.clone(), SessionEpoch::new(2), Some(&question), 6.0));
    let mut corrected = question.clone();
    corrected.revision = 2;
    corrected.text = "Explain only the red arrow".into();
    assert!(!state.accept(
        snapshot.clone(),
        SessionEpoch::new(1),
        Some(&corrected),
        6.0
    ));
    let huge = visual_snap(
        state.selection_epoch(),
        "window-42",
        SessionEpoch::new(1),
        &question,
        5.0,
        4 * 1_024 * 1_024 + 1,
    );
    assert!(!state.accept(huge, SessionEpoch::new(1), Some(&question), 6.0));
    state.configure(ScreenContextMode::Manual, None);
    assert!(!state.accept(snapshot, SessionEpoch::new(1), Some(&question), 6.0));
}

#[test]
fn crop_geometry_handles_backing_scales_rotations_and_bounds() {
    let retina =
        CropGeometry::pixels(10.0, 20.0, 200.0, 100.0, 1_000.0, 800.0, 2_000, 1_600).unwrap();
    assert_eq!(
        retina,
        PixelCrop {
            x: 20,
            y: 40,
            width: 400,
            height: 200
        }
    );
    let normal =
        CropGeometry::pixels(10.0, 20.0, 200.0, 100.0, 1_000.0, 800.0, 1_000, 800).unwrap();
    assert_eq!(normal.width, 200);
    let clipped = CropGeometry::pixels(-10.0, 10.0, 40.0, 50.0, 80.0, 100.0, 160, 200).unwrap();
    assert_eq!(clipped.x, 0);
    assert_eq!(clipped.width, 60);
    assert!(CropGeometry::pixels(200.0, 10.0, 40.0, 50.0, 80.0, 100.0, 160, 200).is_none());
    assert!(CropGeometry::pixels(f64::NAN, 10.0, 40.0, 50.0, 80.0, 100.0, 160, 200).is_none());
}

#[test]
fn non_finite_clocks_do_not_bypass_image_expiry() {
    let mut state = VisualContextState::new();
    state.configure(ScreenContextMode::Manual, Some("window".into()));
    let epoch = SessionEpoch::new(1);
    let question = QuestionState::manual("Explain this diagram");
    let snapshot = visual_snap(state.selection_epoch(), "window", epoch, &question, 1.0, 32);
    let mut invalid = snapshot.clone();
    invalid.capture_time = f64::NAN;
    assert!(!state.accept(invalid, epoch, Some(&question), 2.0));
    assert!(!state.accept(snapshot.clone(), epoch, Some(&question), f64::NAN));
    assert!(state.accept(snapshot, epoch, Some(&question), 2.0));
    assert!(state.selected_image(epoch, &question, f64::NAN).is_none());
}
