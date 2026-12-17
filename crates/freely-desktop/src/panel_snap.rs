//! Magnetic guides for one panel drag. Both platforms supply the *unsnapped*
//! top-left corner in native screen units, so a held guide cannot eat motion.

#[derive(Debug, Default, Clone, Copy)]
pub struct PanelSnap {
    horizontal: Option<Target>,
    vertical: Option<Target>,
}

/// Screen coordinates use the same top-left, downward-positive axes as `align`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct SnapGuides {
    pub x: Option<Guide>,
    pub y: Option<Guide>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Guide {
    pub position: f64,
    pub snapped: bool,
}

#[derive(Debug, Clone, Copy)]
struct Target {
    origin: f64,
    // Fraction of the panel extent that touches this line (near, middle, far).
    anchor: f64,
    snapped: bool,
}

impl Target {
    fn line(self, extent: f64) -> Guide {
        Guide {
            position: self.origin + self.anchor * extent,
            snapped: self.snapped,
        }
    }
}

impl PanelSnap {
    /// The two limits are the top-left origins that would align the panel
    /// with the opposite corners of the usable screen. Leave the path between
    /// monitors unobstructed. Native code fits the frame on release.
    pub fn align(
        &mut self,
        desired: [f64; 2],
        start: [f64; 2],
        end: [f64; 2],
        units_per_point: f64,
    ) -> [f64; 2] {
        let [left, top] = start;
        let [right, bottom] = end;
        [
            align_axis(
                &mut self.horizontal,
                desired[0],
                [left, right],
                None,
                units_per_point,
            ),
            // A quarter of the available travel keeps the upper guide
            // reachable even when a tall panel fills most of the display.
            align_axis(
                &mut self.vertical,
                desired[1],
                [top, bottom],
                Some(top + (bottom - top) / 4.),
                units_per_point,
            ),
        ]
    }

    /// Keep the preview and the actual snap on the same target, including
    /// when moving between displays with different origins and scales.
    pub fn guides(&self, [width, height]: [f64; 2]) -> SnapGuides {
        SnapGuides {
            x: self.horizontal.map(|target| target.line(width)),
            y: self.vertical.map(|target| target.line(height)),
        }
    }
}

fn align_axis(
    target: &mut Option<Target>,
    desired: f64,
    [start, end]: [f64; 2],
    upper: Option<f64>,
    scale: f64,
) -> f64 {
    // Leave room to pass between magnets on a nearly full display. A panel
    // larger than the work area can still pass through to the next display.
    let center = (start + end) / 2.;
    let gap = upper.unwrap_or(center) - start;
    if gap <= 0. || scale <= 0. {
        *target = None;
        return desired;
    }
    // Show the centerline during free movement. Only replace it with an
    // edge or upper guide as the corresponding panel edge approaches.
    let preview = (28. * scale).min(gap * 0.45);
    let near = |origin: f64| (desired - origin).abs() <= preview;
    let (origin, anchor) = if near(start) {
        (start, 0.)
    } else if near(end) {
        (end, 1.)
    } else if let Some(upper) = upper.filter(|&y| near(y)) {
        (upper, 0.)
    } else {
        (center, 0.5)
    };
    let held =
        target.is_some_and(|last| last.snapped && last.origin == origin && last.anchor == anchor);
    let radius = if held { 10. * scale } else { 7. * scale };
    let snapped = (desired - origin).abs() <= radius.min(gap / 4.);
    *target = Some(Target {
        origin,
        anchor,
        snapped,
    });
    if snapped {
        origin
    } else {
        desired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_engage_independently_and_can_meet_in_the_upper_center() {
        let mut snap = PanelSnap::default();
        let mut at = |point| snap.align(point, [0., 24.], [600., 424.], 1.);
        assert_eq!(at([306., 174.]), [300., 174.]);
        assert_eq!(at([202., 219.]), [202., 224.]);
        assert_eq!(at([297., 228.]), [300., 224.]);
        assert_eq!(at([301., 121.]), [300., 124.]);
    }

    #[test]
    fn attraction_releases_outside_the_hold_radius_without_an_immediate_recapture() {
        let mut snap = PanelSnap::default();
        let mut x = |x| snap.align([x, 70.], [0., 0.], [600., 400.], 1.)[0];
        assert_eq!(x(292.), 292.);
        assert_eq!(x(293.), 300.);
        assert_eq!(x(310.), 300.);
        assert_eq!(x(311.), 311.);
        assert_eq!(x(308.), 308.);
        assert_eq!(x(307.), 300.);
    }

    #[test]
    fn preview_tracks_screen_lines_not_window_origins_or_pointer_motion() {
        let mut snap = PanelSnap::default();
        let size = [400., 300.];
        assert_eq!(snap.guides(size), SnapGuides::default());
        let mut at = |point| {
            snap.align(point, [-1000., 24.], [-400., 424.], 1.);
            let guides = snap.guides(size);
            let x = guides.x.unwrap();
            let y = guides.y.unwrap();
            ((x.position, x.snapped), (y.position, y.snapped))
        };
        assert_eq!(at([-840., 170.]), ((-500., false), (374., false)));
        assert_eq!(at([-695., 229.]), ((-500., true), (374., true)));
        assert_eq!(at([-690., 108.]), ((-500., true), (124., false)));
        assert_eq!(at([-689., 122.]), ((-500., false), (124., true)));
        assert_eq!(at([-998., 20.]), ((-1000., true), (24., true)));
        assert_eq!(at([-420., 412.]), ((0., false), (724., false)));
        assert_eq!(at([-400., 420.]), ((0., true), (724., true)));
    }

    #[test]
    fn negative_and_scaled_work_areas_use_their_own_guides() {
        let mut snap = PanelSnap::default();
        assert_eq!(
            snap.align([-1906., -44.], [-1920., -32.], [-800., 608.], 2.),
            [-1920., -32.]
        );
        assert_eq!(
            snap.align([-796., 614.], [-1920., -32.], [-800., 608.], 2.),
            [-800., 608.]
        );
        // A panel in transit may straddle two displays.
        assert_eq!(
            snap.align([-592., 607.], [0., 0.], [960., 720.], 1.),
            [-592., 607.]
        );
    }

    #[test]
    fn small_work_areas_still_allow_unsnapped_positions() {
        let mut snap = PanelSnap::default();
        assert_eq!(snap.align([4., 2.], [0., 0.], [16., 16.], 1.), [4., 2.]);
        assert_eq!(snap.align([8., 4.], [0., 0.], [16., 16.], 1.), [8., 4.]);
        assert_eq!(snap.align([2., 1.], [0., 0.], [-5., 0.], 1.), [2., 1.]);
        assert_eq!(snap.guides([500., 500.]), SnapGuides::default());
    }
}
