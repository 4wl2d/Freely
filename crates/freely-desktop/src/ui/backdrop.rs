//! Paint only the backdrop with alpha. Text, focus rings and controls stay solid.
use freely_storage::DEFAULT_PANEL_OPACITY;
use gpui::{rgb, Rgba};

#[derive(Clone, Copy)]
pub struct Backdrop {
    pub fill: Rgba,
    pub content_tint: Option<Rgba>,
}

impl Backdrop {
    pub fn new(color: u32, opacity: f64) -> Self {
        let mut fill = rgb(color);
        fill.a = opacity as f32;
        // Honor legacy low opacity around the margin. Inside it, composite
        // just enough tint to match the lightest standard backdrop.
        let content_tint = (opacity < DEFAULT_PANEL_OPACITY).then(|| Rgba {
            a: ((DEFAULT_PANEL_OPACITY - opacity) / (1. - opacity)) as f32,
            ..fill
        });
        Self { fill, content_tint }
    }

    pub fn card(self, color: u32) -> Rgba {
        let mut card = rgb(color);
        if self.fill.a < 1. {
            card.a = 0.48;
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_tint_keeps_the_saved_margin_and_translucent_content() {
        let backdrop = Backdrop::new(0x222222, 0.35);
        assert_eq!(backdrop.fill.a, 0.35);
        let tint = backdrop.content_tint.unwrap().a;
        assert!((0.35 + 0.65 * tint - DEFAULT_PANEL_OPACITY as f32).abs() < 0.001);
    }

    #[test]
    fn standard_presets_need_one_fill_and_solid_mode_disables_all_alpha() {
        for opacity in [DEFAULT_PANEL_OPACITY, 0.85, 1.] {
            let backdrop = Backdrop::new(0x222222, opacity);
            assert_eq!(backdrop.fill.a, opacity as f32);
            assert!(backdrop.content_tint.is_none());
            assert_eq!(backdrop.card(0x26282d).a == 1., opacity == 1.);
        }
    }
}
