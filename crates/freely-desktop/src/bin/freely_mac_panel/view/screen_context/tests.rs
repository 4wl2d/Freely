use super::controls::{display_point, fitted_image};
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
