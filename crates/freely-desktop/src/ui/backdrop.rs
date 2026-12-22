//! The panel's material: tinted glass that shows a softened desktop.
//!
//! On the Mac AppKit draws the material behind GPUI's content: a blur of the
//! desktop, the tint, and the light of the landscape. GPUI then leaves its
//! root unfilled. Its renderer adds the alpha of every layer instead of
//! compositing it, so a see-through fill is only drawn correctly over nothing
//! at all. Windows has no such layer. There GPUI paints the root itself, and
//! every surface on it must be opaque.
use crate::theme::over;
use freely_storage::DEFAULT_PANEL_OPACITY;
use gpui::{rgb, Rgba};

/// A colour with its strength.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shade {
    pub color: u32,
    pub alpha: f32,
}

impl Shade {
    pub const fn new(color: u32, alpha: f32) -> Self {
        Self { color, alpha }
    }

    /// The same colour at part of its strength.
    pub fn at(self, strength: f32) -> Self {
        Self {
            alpha: self.alpha * strength,
            ..self
        }
    }

    pub fn rgba(self) -> Rgba {
        Rgba {
            a: self.alpha,
            ..rgb(self.color)
        }
    }

    /// What a person sees when the shade lies over an opaque colour.
    pub fn over(self, under: u32) -> u32 {
        over(self.color, f64::from(self.alpha), under)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Backdrop {
    pub fill: Rgba,
    /// The platform draws the material, and GPUI paints no root fill.
    pub native: bool,
}

impl Backdrop {
    /// A backdrop that GPUI paints. An opacity below the lightest choice,
    /// saved by an older version, stays saved but draws as the lightest
    /// choice, so words keep their contrast.
    pub fn new(color: u32, opacity: f64) -> Self {
        Self {
            fill: Rgba {
                a: opacity.max(DEFAULT_PANEL_OPACITY) as f32,
                ..rgb(color)
            },
            native: false,
        }
    }

    /// A backdrop that the platform draws behind the content.
    pub fn native(color: u32, opacity: f64) -> Self {
        Self {
            native: true,
            ..Self::new(color, opacity)
        }
    }

    /// Whether a see-through layer drawn on this backdrop keeps its colour.
    pub fn takes_layers(self) -> bool {
        self.native || self.fill.a >= 1.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_solid_painted_backdrop_or_native_glass_takes_layers() {
        for opacity in [DEFAULT_PANEL_OPACITY, 0.85, 1.] {
            let painted = Backdrop::new(0x222222, opacity);
            assert_eq!(painted.fill.a, opacity as f32);
            assert_eq!(painted.takes_layers(), opacity == 1.);
            assert!(Backdrop::native(0x222222, opacity).takes_layers());
        }
    }

    #[test]
    fn glass_never_draws_thinner_than_the_lightest_choice() {
        for backdrop in [
            Backdrop::new(0x222222, 0.35),
            Backdrop::native(0x222222, 0.35),
        ] {
            assert_eq!(backdrop.fill.a, DEFAULT_PANEL_OPACITY as f32);
        }
    }

    #[test]
    fn a_shade_reports_the_colour_a_person_sees() {
        let shade = Shade::new(0xffffff, 0.5);
        assert_eq!(shade.over(0x000000), 0x808080);
        assert_eq!(shade.at(0.5).alpha, 0.25);
        assert_eq!(shade.rgba().a, 0.5);
    }
}
