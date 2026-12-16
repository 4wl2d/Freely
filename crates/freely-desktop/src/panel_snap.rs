//! Magnetic guides for one panel drag. Both platforms supply the *unsnapped*
//! top-left corner in native screen units, so a held guide cannot eat motion.

#[derive(Debug, Default, Clone, Copy)]
pub struct PanelSnap {
    horizontal: Option<f64>,
    vertical: Option<f64>,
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
        let center = (top + bottom) / 2.0;
        [
            align_axis(
                &mut self.horizontal,
                desired[0],
                [left, (left + right) / 2.0, right],
                units_per_point,
            ),
            // A quarter of the available travel keeps the upper guide
            // reachable even when a tall panel fills most of the display.
            align_axis(
                &mut self.vertical,
                desired[1],
                [top, (top + center) / 2.0, center, bottom],
                units_per_point,
            ),
        ]
    }
}

fn align_axis<const N: usize>(
    held: &mut Option<f64>,
    desired: f64,
    guides: [f64; N],
    scale: f64,
) -> f64 {
    // Narrow the magnets where there is little room to move freely.
    let radius = (8.0 * scale).min((guides[1] - guides[0]) / 4.0);
    *held = guides.into_iter().find(|guide| {
        let range = if *held == Some(*guide) { 1.5 } else { 1.0 };
        (desired - guide).abs() <= range * radius
    });
    held.unwrap_or(desired)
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
        assert_eq!(x(289.), 289.);
        assert_eq!(x(292.), 300.);
        assert_eq!(x(311.), 300.);
        assert_eq!(x(313.), 313.);
        assert_eq!(x(311.), 311.);
        assert_eq!(x(308.), 300.);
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
    }
}
