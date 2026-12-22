use super::picture::{display_point, fitted_image, layout, rows_beside, REGION_STEP_LARGE};
use super::steps::Step;
use super::*;
use gpui::{size, Bounds};

#[test]
fn hide_retires_active_or_pending_approval_without_waiting_for_a_late_reply() {
    let route = ScreenContextRoute {
        session_id: "meeting".into(),
        provider: "fixture".into(),
        model: "model".into(),
    };
    for pending in [false, true] {
        let mut state = ScreenPicker {
            next_request: 11,
            automatic: (!pending).then(|| Automatic {
                route: route.clone(),
                disabling: Some(11),
                failed: false,
            }),
            picker: pending.then(|| Picker {
                route: route.clone(),
                retry: None,
                sources: Vec::new(),
                pending: Some(Pending {
                    request_id: 11,
                    expected: Expected::Automatic,
                }),
                preview: None,
                region: None,
                review_automatic: false,
                error: None,
                asked: None,
            }),
            ..Default::default()
        };
        assert!(state.blocks_questions());
        assert!(state.retire_visibility().is_none());
        assert!(!state.blocks_questions() && !state.has_automatic());
        assert_eq!(state.increment_request(), 12);
    }
}

#[test]
fn a_stale_id_or_route_cannot_consume_the_pending_reply() {
    let route = ScreenContextRoute {
        session_id: "current".into(),
        provider: "local".into(),
        model: "vision".into(),
    };
    let mut picker = Picker {
        route: route.clone(),
        retry: None,
        sources: Vec::new(),
        pending: Some(Pending {
            request_id: 9,
            expected: Expected::Sources,
        }),
        preview: None,
        region: None,
        review_automatic: false,
        error: None,
        asked: None,
    };
    let mut reply = ScreenContextReply {
        request_id: 8,
        route: route.clone(),
        result: Ok(ScreenContextData::Sources(Vec::new())),
    };

    assert!(picker.take_expected(&reply).is_none());
    reply.request_id = 9;
    reply.route.model = "retired".into();
    assert!(picker.take_expected(&reply).is_none());
    reply.route = route;
    assert!(matches!(
        picker.take_expected(&reply),
        Some(Expected::Sources)
    ));
    assert!(picker.take_expected(&reply).is_none());
}

#[test]
fn png_header_must_match_the_bounded_declared_extent() {
    let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x08\0\0\0\x04\0\x08".to_vec();
    assert_eq!(check_png_header(&header, 2048, 1024), Ok(()));
    assert_eq!(
        check_png_header(&header, 2047, 1024),
        Err(ScreenContextFailure::Unavailable)
    );
    header[19] = 1;
    assert_eq!(
        check_png_header(&header, 2049, 1024),
        Err(ScreenContextFailure::PreviewTooLarge)
    );
}

#[test]
fn selection_uses_display_points_inside_the_letterboxed_preview() {
    let viewport = Bounds::new(point(px(40.0), px(20.0)), size(px(400.0), px(200.0)));
    let fitted = fitted_image(viewport, 200, 200);
    assert_eq!(fitted.origin, point(px(140.0), px(20.0)));
    assert_eq!(
        display_point(fitted, point(px(240.0), px(120.0)), [1000, 600]),
        [500, 300]
    );
    assert_eq!(
        display_point(fitted, point(px(135.0), px(240.0)), [1000, 600]),
        [0, 600]
    );
    let mut region = Region::new([1000, 600]).unwrap();
    region.anchor = [500, 300];
    region.edge = [200, 100];
    region.dragging = true;
    assert!(region.accepted_crop().is_none());
    region.dragging = false;
    assert_eq!(region.accepted_crop(), Some([200, 100, 300, 200]));
    region.move_or_resize([2_000, 0], false);
    assert_eq!(region.accepted_crop(), Some([700, 100, 300, 200]));
}

#[test]
fn turning_automatic_off_shows_progress_and_offers_retry_only_after_a_failure() {
    let route = ScreenContextRoute {
        session_id: "meeting".into(),
        provider: "fixture".into(),
        model: "model".into(),
    };
    let mut state = ScreenPicker {
        automatic: Some(Automatic {
            route: route.clone(),
            disabling: None,
            failed: false,
        }),
        ..Default::default()
    };
    assert_eq!(state.automatic_state(), Some(AutomaticState::On));
    state.automatic.as_mut().unwrap().disabling = Some(4);
    assert_eq!(state.automatic_state(), Some(AutomaticState::TurningOff));
    let mut other = route.clone();
    other.model = "retired".into();
    assert!(!state.revoke_answered(&other, 4, false));
    assert!(!state.revoke_answered(&route, 3, false));
    assert!(state.revoke_answered(&route, 4, false));
    assert_eq!(state.automatic_state(), Some(AutomaticState::Failed));
    assert!(state.revoke_answered(&route, 4, true));
    assert_eq!(state.automatic_state(), None);
}

#[test]
fn hide_leaves_a_one_time_notice_for_the_meeting_that_had_automatic_context() {
    let route = ScreenContextRoute {
        session_id: "meeting".into(),
        provider: "fixture".into(),
        model: "model".into(),
    };
    let mut state = ScreenPicker {
        automatic: Some(Automatic {
            route: route.clone(),
            disabling: None,
            failed: false,
        }),
        ..Default::default()
    };
    assert!(state.retire_visibility().is_none());
    assert_eq!(state.hidden_notice.as_ref(), Some(&route));
    // A revoke that was already on its way needs no notice.
    let mut turning_off = ScreenPicker {
        automatic: Some(Automatic {
            route: route.clone(),
            disabling: Some(2),
            failed: false,
        }),
        ..Default::default()
    };
    turning_off.retire_visibility();
    assert!(turning_off.hidden_notice.is_none());
}

#[test]
fn shift_steps_and_the_region_description_use_display_points() {
    let mut region = Region::new([1920, 1080]).unwrap();
    let [x, y, width, height] = region.accepted_crop().unwrap();
    region.move_or_resize([REGION_STEP_LARGE, 0], false);
    assert_eq!(region.accepted_crop(), Some([x + 10, y, width, height]));
    region.move_or_resize([0, 1], true);
    assert_eq!(region.accepted_crop(), Some([x + 10, y, width, height + 1]));
    assert_eq!(
        region.describe(MeetingLanguage::English),
        format!(
            "Region {width} × {} points, {} from the left and {y} from the top of a 1920 × 1080 display",
            height + 1,
            x + 10
        )
    );
    assert!(region
        .describe(MeetingLanguage::Russian)
        .starts_with(&format!("Область {width} × {}", height + 1)));
}

fn picker(expected: Option<Expected>, with_picture: bool) -> Picker {
    let preview = with_picture.then(|| Preview {
        id: "preview".into(),
        source: "display".into(),
        crop: None,
        width: 8,
        height: 8,
        image: Arc::new(RenderImage::new(Vec::new())),
    });
    Picker {
        route: ScreenContextRoute {
            session_id: "meeting".into(),
            provider: "fixture".into(),
            model: "model".into(),
        },
        retry: None,
        sources: Vec::new(),
        pending: expected.map(|expected| Pending {
            request_id: 1,
            expected,
        }),
        preview,
        region: None,
        review_automatic: false,
        error: None,
        asked: None,
    }
}

#[test]
fn back_goes_one_step_at_a_time_and_revokes_what_is_on_its_way() {
    let back = |picker| {
        ScreenPicker {
            picker: Some(picker),
            ..Default::default()
        }
        .back_action()
    };
    let part = Picker {
        region: Region::new([800, 600]),
        ..picker(None, true)
    };
    assert!(back(part) == Action::CancelRegion("preview".into()));
    let review = Picker {
        review_automatic: true,
        ..picker(None, true)
    };
    assert!(back(review) == Action::CancelAutomaticReview);
    assert!(back(picker(None, true)) == Action::ChooseAnother);
    let retake = Expected::Preview {
        source: "display".into(),
        crop: Some([0, 0, 8, 8]),
    };
    assert!(back(picker(Some(retake), false)) == Action::ChooseAnother);
    assert!(back(picker(None, false)) == Action::Close);
    assert!(back(picker(Some(Expected::Sent), true)) == Action::Close);
    let review = Picker {
        review_automatic: true,
        ..picker(Some(Expected::Automatic), true)
    };
    assert!(back(review) == Action::Close);
}

#[test]
fn the_picture_stays_on_screen_while_it_is_sent() {
    let sending = picker(Some(Expected::Sent), true);
    assert!(matches!(sending.step(), Step::Check(_)));
    assert!(!sending.can_send("preview"));
    let on = Picker {
        review_automatic: true,
        ..picker(Some(Expected::Automatic), true)
    };
    assert!(matches!(on.step(), Step::Automatic(_)));
    let blocked = Picker {
        error: Some(ScreenContextFailure::PermissionRequired),
        ..picker(None, false)
    };
    assert!(matches!(blocked.step(), Step::Blocked));
    assert!(matches!(picker(None, false).step(), Step::Choose));
}

#[test]
fn a_picture_and_its_words_share_the_page() {
    for (aspect, width, high, scale) in [
        (1.54, 680., 260., 1.),
        (0.58, 680., 260., 1.),
        (3.2, 480., 100., 1.),
        (1.54, 680., 165., 2.),
        (1.54, 480., 60., 2.),
    ] {
        let fit = layout(aspect, 2000., width, high, scale);
        let [wide, tall] = fit.picture;
        assert!((wide / tall - aspect).abs() < 0.01);
        assert!(tall <= high.max(72. * scale) + 0.01);
        match fit.words {
            Some(words) => assert!(words >= 190. * scale && wide + words < width),
            None => assert!(wide <= width),
        }
    }
    // At twice the text size the default panel still shows a whole picture
    // and, beside it, who gets it.
    let large = layout(1.54, 2000., 680., 165., 2.);
    assert!(large.words.is_some() && large.picture[1] <= 165.01);
    // The rows that lead further come after the whole picture there, and
    // beside it as soon as they fit.
    assert_eq!(rows_beside(165., 2.), 0);
    assert_eq!(rows_beside(94., 1.), 1);
    assert_eq!(rows_beside(260., 1.), usize::MAX);
    // A small picture is not blown up.
    assert_eq!(layout(1., 90., 680., 260., 1.).picture, [90., 90.]);
}
