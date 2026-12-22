//! Freely's visual language, shared by the Mac and Windows panels.
//!
//! The panel is a window onto a quiet landscape: tinted glass over a
//! waterline, with the sky above it and the controls in the water below. The
//! light always comes from the waterline, so every filled surface is a little
//! brighter at its foot. Mint belongs to the live meeting and to the action
//! that moves it forward. Sunrise belongs to AI answers. See [`crate::horizon`].
//!
//! Roles, not raw colours, are the contract: views ask for `ink`, `muted`,
//! `accent` or a [`Tone`], and for fills such as [`Theme::card_fill`].
//!
//! Two kinds of fill exist, because GPUI adds the alpha of stacked layers
//! instead of compositing it:
//! - a pane, a field and a live turn lie directly on the glass and are
//!   see-through;
//! - everything that can lie on a pane (controls, selections, tones, tracks)
//!   is opaque.
//!
//! The tests at the bottom pin the contrast of every text role on every
//! surface it can sit on, over black, white and grey desktops.
use crate::backdrop::{Backdrop, Shade};
use gpui::{
    linear_color_stop, linear_gradient, point, px, rems, rgb, Background, BoxShadow, Hsla, Rems,
    Rgba,
};

/// Semantic colours. Text roles keep at least 4.5:1 against every surface
/// they are drawn on (7:1 in the high-contrast palettes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// The panel's glass, drawn with the saved opacity.
    pub canvas: u32,
    /// Grouped content: cards, sheets, popovers. Cards on glass draw
    /// [`Theme::card_fill`]; this is the same surface as an opaque colour.
    pub card: u32,
    /// The foot of a secondary control, where it catches the light.
    pub control: u32,
    /// Hover fill of secondary and quiet controls.
    pub control_hover: u32,
    /// Decorative hairlines and dividers.
    pub outline: u32,
    /// Control boundaries that must be seen (3:1 on solid surfaces).
    pub outline_strong: u32,
    /// Primary text.
    pub ink: u32,
    /// Secondary text, labels and metadata.
    pub muted: u32,
    /// Accent text and icons: links, selected labels, live state.
    pub accent: u32,
    /// The fill of the one primary action on a surface.
    pub accent_fill: u32,
    /// The lit foot of a primary action.
    pub accent_light: u32,
    /// Text and icons on `accent_fill` and `accent_light`.
    pub on_accent: u32,
    /// Tonal background for selected rows and info banners.
    pub accent_soft: u32,
    pub danger: u32,
    /// The fill of a confirmed destructive action, such as End meeting.
    pub danger_fill: u32,
    pub danger_light: u32,
    pub on_danger: u32,
    pub danger_soft: u32,
    pub warning: u32,
    pub warning_soft: u32,
    pub success: u32,
    pub success_soft: u32,
    /// AI answers and quick actions: the sunrise tone.
    pub insight: u32,
    pub insight_soft: u32,
    /// The fill of the one AI request a surface puts first, such as Hint.
    pub insight_fill: u32,
    pub insight_light: u32,
    pub on_insight: u32,
    /// The other side of the call: their name and their voice.
    pub voice: u32,
    /// Keyboard focus ring.
    pub focus: u32,
    /// Selected text background. Ink stays readable on it.
    pub selection: u32,
    /// Text, borders and tracks of controls that cannot be used now. Still
    /// readable, but clearly weaker than `ink`.
    pub disabled: u32,
}

impl Palette {
    pub const DARK: Self = Self {
        canvas: 0x071d27,
        card: 0x143641,
        control: 0x214f5b,
        control_hover: 0x265c69,
        outline: 0x2f5a66,
        outline_strong: 0x8fb3bd,
        ink: 0xf1f8f7,
        muted: 0xc5d7db,
        accent: 0x79ecd9,
        accent_fill: 0x5cdcc8,
        accent_light: 0x8ff3e2,
        on_accent: 0x03231f,
        accent_soft: 0x0f5b5b,
        danger: 0xffc0c2,
        danger_fill: 0xf27d85,
        danger_light: 0xffa7a6,
        on_danger: 0x33060c,
        danger_soft: 0x532a38,
        warning: 0xf7d083,
        warning_soft: 0x443c2b,
        success: 0x98e8b8,
        success_soft: 0x1a4c3c,
        insight: 0xffc7a3,
        insight_soft: 0x4a3740,
        insight_fill: 0xff9568,
        insight_light: 0xffc48f,
        on_insight: 0x35100a,
        voice: 0xbdd9e4,
        focus: 0xffffff,
        selection: 0x24766f,
        disabled: 0xa9bcc2,
    };

    pub const LIGHT: Self = Self {
        canvas: 0xeff7f5,
        card: 0xfbfdfc,
        control: 0xffffff,
        control_hover: 0xdff0ec,
        outline: 0xc9dcdb,
        outline_strong: 0x4c666f,
        ink: 0x0a222b,
        muted: 0x2f4852,
        accent: 0x044f4b,
        accent_fill: 0x07635e,
        accent_light: 0x0b7f77,
        on_accent: 0xffffff,
        accent_soft: 0xaee5db,
        danger: 0x86132b,
        danger_fill: 0xa51d38,
        danger_light: 0xbd2a47,
        on_danger: 0xffffff,
        danger_soft: 0xffdade,
        warning: 0x5c3b00,
        warning_soft: 0xfdeecb,
        success: 0x0f5029,
        success_soft: 0xd3f1df,
        insight: 0x7a2c0a,
        insight_soft: 0xffe6d6,
        insight_fill: 0xff8f62,
        insight_light: 0xffbd8a,
        on_insight: 0x35100a,
        voice: 0x234a59,
        focus: 0x0a222b,
        selection: 0xa9e3da,
        disabled: 0x4c5e66,
    };

    pub const DARK_CONTRAST: Self = Self {
        canvas: 0x0a0d0f,
        card: 0x141a1d,
        control: 0x141a1d,
        control_hover: 0x22404a,
        outline: 0x8a9ba3,
        outline_strong: 0xdce5e9,
        ink: 0xffffff,
        muted: 0xe3ebef,
        accent: 0x8ff5e6,
        accent_fill: 0x8ff5e6,
        accent_light: 0x8ff5e6,
        on_accent: 0x000000,
        accent_soft: 0x0e3632,
        danger: 0xffc4ba,
        danger_fill: 0xffb0a3,
        danger_light: 0xffb0a3,
        on_danger: 0x000000,
        danger_soft: 0x3a1714,
        warning: 0xffe08a,
        warning_soft: 0x332910,
        success: 0xa8f5c4,
        success_soft: 0x0f3019,
        insight: 0xffd0a6,
        insight_soft: 0x36230f,
        insight_fill: 0xffd0a6,
        insight_light: 0xffd0a6,
        on_insight: 0x000000,
        voice: 0xd3e2ff,
        // A blue that no tone uses, so focus never reads as a warning or
        // an error.
        focus: 0x9cc8ff,
        selection: 0x1f5e58,
        disabled: 0xa9b6bc,
    };

    pub const LIGHT_CONTRAST: Self = Self {
        canvas: 0xffffff,
        card: 0xffffff,
        control: 0xffffff,
        control_hover: 0xddebea,
        outline: 0x4a5960,
        outline_strong: 0x1c262b,
        ink: 0x000000,
        muted: 0x1c272d,
        accent: 0x00403d,
        accent_fill: 0x004a46,
        accent_light: 0x004a46,
        on_accent: 0xffffff,
        accent_soft: 0xd2eeea,
        danger: 0x6e0d05,
        danger_fill: 0x8a1409,
        danger_light: 0x8a1409,
        on_danger: 0xffffff,
        danger_soft: 0xfbe1dd,
        warning: 0x473000,
        warning_soft: 0xf8edcf,
        success: 0x0a4421,
        success_soft: 0xd9f1e1,
        insight: 0x5f2106,
        insight_soft: 0xfbe5d7,
        insight_fill: 0x5f2106,
        insight_light: 0x5f2106,
        on_insight: 0xffffff,
        voice: 0x12305e,
        // A blue that no tone uses, so focus never reads as a warning or
        // an error.
        focus: 0x0040c0,
        selection: 0xa8dcd5,
        disabled: 0x4f5b61,
    };

    pub const fn for_appearance(dark: bool, contrast: bool) -> Self {
        match (dark, contrast) {
            (true, false) => Self::DARK,
            (true, true) => Self::DARK_CONTRAST,
            (false, false) => Self::LIGHT,
            (false, true) => Self::LIGHT_CONTRAST,
        }
    }

    /// Windows high-contrast themes own every colour. Map each role to one
    /// of the four system colours so the user's theme is honoured exactly.
    /// Disabled controls use the text colour; [`Self::system_with_gray`]
    /// gives them the theme's own GrayText instead.
    pub const fn system(background: u32, text: u32, highlight: u32, highlight_text: u32) -> Self {
        Self::system_with_gray(background, text, highlight, highlight_text, text)
    }

    /// As [`Self::system`], with the theme's GrayText for disabled controls.
    pub const fn system_with_gray(
        background: u32,
        text: u32,
        highlight: u32,
        highlight_text: u32,
        gray_text: u32,
    ) -> Self {
        Self {
            canvas: background,
            card: background,
            control: background,
            control_hover: highlight,
            outline: text,
            outline_strong: text,
            ink: text,
            muted: text,
            accent: text,
            accent_fill: highlight,
            accent_light: highlight,
            on_accent: highlight_text,
            accent_soft: background,
            danger: text,
            danger_fill: highlight,
            danger_light: highlight,
            on_danger: highlight_text,
            danger_soft: background,
            warning: text,
            warning_soft: background,
            success: text,
            success_soft: background,
            insight: text,
            insight_soft: background,
            insight_fill: highlight,
            insight_light: highlight,
            on_insight: highlight_text,
            voice: text,
            focus: highlight,
            selection: highlight,
            disabled: gray_text,
        }
    }

    /// The text and icon colour of a tone.
    pub const fn tone(&self, tone: Tone) -> u32 {
        match tone {
            Tone::Neutral => self.muted,
            Tone::Accent => self.accent,
            Tone::Success => self.success,
            Tone::Warning => self.warning,
            Tone::Danger => self.danger,
            Tone::Insight => self.insight,
        }
    }

    /// The tinted background of a tone, for banners and chips.
    pub const fn tone_soft(&self, tone: Tone) -> u32 {
        match tone {
            Tone::Neutral => self.control,
            Tone::Accent => self.accent_soft,
            Tone::Success => self.success_soft,
            Tone::Warning => self.warning_soft,
            Tone::Danger => self.danger_soft,
            Tone::Insight => self.insight_soft,
        }
    }
}

/// The meaning of a coloured element. Colour is never the only cue: every
/// tone is drawn with an icon, a dot or a word as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Insight,
}

/// How much of an unavailable control is left.
pub(crate) const FADED: f64 = 0.55;

/// Everything a view needs to draw: the palette for the current appearance,
/// the backdrop material and the user's motion preference.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub backdrop: Backdrop,
    pub dark: bool,
    /// Increase Contrast on the Mac or a Windows high-contrast theme.
    pub contrast: bool,
    /// A Windows high-contrast theme supplied every colour. Avoid tints and
    /// shadows, which the theme cannot describe.
    pub system_colors: bool,
    /// Reduce Motion: animations settle immediately.
    pub reduce_motion: bool,
}

impl Theme {
    pub fn new(
        dark: bool,
        contrast: bool,
        opacity: f64,
        force_solid: bool,
        reduce_motion: bool,
    ) -> Self {
        let palette = Palette::for_appearance(dark, contrast);
        let opacity = if force_solid || contrast {
            1.0
        } else {
            opacity
        };
        Self {
            palette,
            backdrop: Backdrop::new(palette.canvas, opacity),
            dark,
            contrast,
            system_colors: false,
            reduce_motion,
        }
    }

    /// A Windows high-contrast theme. The panel is always opaque.
    pub fn system_contrast(palette: Palette, reduce_motion: bool) -> Self {
        Self {
            palette,
            backdrop: Backdrop::new(palette.canvas, 1.0),
            dark: luminance(palette.canvas) < 0.5,
            contrast: true,
            system_colors: true,
            reduce_motion,
        }
    }

    /// Whether an unavailable control fades as a whole. On a see-through page
    /// that GPUI paints itself, the alpha of its fill would add up with the
    /// page's into a dark plate, so there every colour is mixed with the page
    /// by [`Self::faint`]. System colours have GrayText for it.
    pub fn fades(&self) -> bool {
        !self.system_colors && self.backdrop.takes_layers()
    }

    /// The colour of a part of an unavailable control that cannot fade.
    pub fn faint(&self, color: u32) -> u32 {
        if self.system_colors || self.fades() {
            color
        } else {
            over(color, FADED, self.palette.canvas)
        }
    }

    pub fn translucent(&self) -> bool {
        self.backdrop.fill.a < 1.
    }

    /// The same theme on glass that the platform draws behind the content.
    pub fn on_native_glass(mut self) -> Self {
        if !self.contrast && !self.backdrop.native {
            self.backdrop = Backdrop::native(self.palette.canvas, f64::from(self.backdrop.fill.a));
        }
        self
    }

    fn material(&self) -> &'static Material {
        if self.dark {
            &Material::DARK
        } else {
            &Material::LIGHT
        }
    }

    /// The colours of the landscape behind the panel's content.
    pub fn scene(&self) -> &'static Scene {
        &self.material().scene
    }

    /// Lit from below: `foot` is the brighter end.
    fn lit(&self, top: Rgba, foot: Rgba) -> Background {
        linear_gradient(
            180.,
            linear_color_stop(top, 0.),
            linear_color_stop(foot, 1.),
        )
    }

    /// A see-through surface directly on the glass, and the same colours made
    /// opaque where GPUI paints a see-through backdrop itself.
    fn on_glass(&self, [top, foot]: [Shade; 2]) -> Background {
        if self.contrast {
            return rgb(self.palette.card).into();
        }
        let shade = |shade: Shade| {
            if self.backdrop.takes_layers() {
                shade.rgba()
            } else {
                rgb(shade.over(self.palette.canvas))
            }
        };
        self.lit(shade(top), shade(foot))
    }

    /// An opaque fill, a little deeper at the top.
    fn solid(&self, top: u32, foot: u32) -> Background {
        if self.contrast {
            rgb(foot).into()
        } else {
            self.lit(rgb(top), rgb(foot))
        }
    }

    /// The fill of a card. Put it directly on the glass or on an opaque
    /// surface, never on another card.
    pub fn card_fill(&self) -> Background {
        self.on_glass(self.material().pane)
    }

    /// The fill of a text field that lies on the glass.
    pub fn field_fill(&self) -> Background {
        self.on_glass(self.material().field)
    }

    /// The edge of a field at rest.
    pub fn field_edge(&self) -> Rgba {
        if self.contrast {
            rgb(self.palette.outline_strong)
        } else {
            rgb(self.material().field_edge)
        }
    }

    /// The tint of the turn being spoken now.
    pub fn live_fill(&self) -> Background {
        if self.contrast {
            return rgb(self.palette.accent_soft).into();
        }
        self.on_glass(self.material().live)
    }

    /// The resting fill of a secondary control.
    pub fn control_fill(&self) -> Background {
        let p = self.palette;
        self.solid(over(p.card, 0.25, p.control), p.control)
    }

    pub fn control_hover_fill(&self) -> Rgba {
        rgb(self.palette.control_hover)
    }

    /// A row of a list under the pointer. Quieter than the row that is
    /// chosen, so the two are never mistaken for each other. On light glass
    /// a hovered control is that quiet already.
    pub fn row_hover_fill(&self) -> Rgba {
        let p = self.palette;
        if self.dark && !self.contrast {
            rgb(over(p.card, 0.5, p.control_hover))
        } else {
            self.control_hover_fill()
        }
    }

    pub fn control_pressed_fill(&self) -> Rgba {
        let p = self.palette;
        rgb(over(p.ink, 0.08, p.control_hover))
    }

    /// The trough of a segmented control, a switch or a progress bar.
    pub fn track_fill(&self) -> Rgba {
        rgb(self.track())
    }

    pub(crate) fn track(&self) -> u32 {
        let p = self.palette;
        if self.contrast {
            p.control
        } else if self.dark {
            over(0x03121a, 0.55, p.card)
        } else {
            over(0x0b4a50, 0.07, p.card)
        }
    }

    /// Dividers inside a card.
    pub fn hairline(&self) -> Rgba {
        if self.contrast {
            rgb(self.palette.outline)
        } else {
            let edge = self.material().hairline;
            edge.rgba()
        }
    }

    /// The tinted background of a tone. Accent is also the look of anything
    /// selected.
    pub fn soft_fill(&self, tone: Tone) -> Background {
        if tone == Tone::Neutral {
            return self.control_fill();
        }
        let p = self.palette;
        // Barely graded: the strong light from below belongs to the one
        // primary action.
        let foot = p.tone_soft(tone);
        self.solid(over(p.card, 0.18, foot), foot)
    }

    pub fn primary_fill(&self) -> Background {
        self.solid(self.palette.accent_fill, self.palette.accent_light)
    }

    pub fn destructive_fill(&self) -> Background {
        self.solid(self.palette.danger_fill, self.palette.danger_light)
    }

    pub fn insight_fill(&self) -> Background {
        self.solid(self.palette.insight_fill, self.palette.insight_light)
    }

    /// The body of a sheet, menu or tooltip: always opaque.
    pub fn sheet_fill(&self) -> Background {
        let p = self.palette;
        if self.dark {
            self.solid(over(p.card, 0.45, p.canvas), self.sheet_foot())
        } else {
            self.solid(p.card, self.sheet_foot())
        }
    }

    /// The colour of a sheet at its foot, for rows that go on under it.
    pub fn sheet_foot(&self) -> u32 {
        let p = self.palette;
        if self.system_colors {
            p.card
        } else if self.dark {
            over(p.card, 0.85, p.canvas)
        } else {
            0xffffff
        }
    }

    /// The soft light a filled action throws on the glass around it. Only for
    /// elements with an opaque fill: GPUI draws a shadow under the element.
    pub fn halo(&self, color: u32) -> Vec<BoxShadow> {
        if self.contrast {
            return Vec::new();
        }
        vec![BoxShadow {
            color: self
                .alpha(color, if self.dark { 0.30 } else { 0.24 })
                .into(),
            offset: point(px(0.), px(3.)),
            blur_radius: px(12.),
            spread_radius: px(0.),
        }]
    }

    pub fn focus_ring(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: rgb(self.palette.focus).into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
        }]
    }

    /// A soft lift for popovers and the selected segment. Flat in
    /// high-contrast themes, where outlines carry the shape instead.
    pub fn raised(&self) -> Vec<BoxShadow> {
        if self.contrast {
            return Vec::new();
        }
        let alpha = if self.dark { 0.45 } else { 0.14 };
        vec![BoxShadow {
            color: Hsla {
                h: 0.,
                s: 0.,
                l: 0.,
                a: alpha,
            },
            offset: point(px(0.), px(1.)),
            blur_radius: px(3.),
            spread_radius: px(0.),
        }]
    }

    /// The deep shadow of a sheet or menu that floats over the panel.
    pub fn floating(&self) -> Vec<BoxShadow> {
        if self.contrast {
            return Vec::new();
        }
        vec![BoxShadow {
            color: Hsla {
                h: 0.55,
                s: 0.5,
                l: 0.04,
                a: if self.dark { 0.5 } else { 0.22 },
            },
            offset: point(px(0.), px(12.)),
            blur_radius: px(36.),
            spread_radius: px(0.),
        }]
    }

    /// The dimming layer behind a modal sheet or the Actions palette.
    pub fn scrim(&self) -> Rgba {
        Rgba {
            r: 0.,
            g: 0.,
            b: 0.,
            a: if self.contrast {
                0.
            } else if self.dark {
                0.5
            } else {
                0.24
            },
        }
    }

    pub fn color(&self, value: u32) -> Rgba {
        rgb(value)
    }

    /// A colour at reduced strength, for decorative fills only.
    pub fn alpha(&self, value: u32, alpha: f32) -> Rgba {
        let mut color = rgb(value);
        color.a = alpha;
        color
    }
}

/// The colours of the sky, the light and the water. Each shade is at full
/// strength at the waterline; [`crate::horizon::Phase`] says how much of it
/// shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scene {
    /// Mint light over the water while nothing else happens.
    pub sky: Shade,
    /// The violet, the coral and the narrow apricot of a sunrise, from the
    /// highest to the lowest.
    pub dusk: Shade,
    pub dawn: Shade,
    pub first_light: Shade,
    /// The water, from the waterline to the panel's foot.
    pub water: [Shade; 2],
    /// The waterline, and the light gathered along it.
    pub line: Shade,
    pub line_lit: u32,
    pub line_sun: u32,
    /// The sun, from its top to its foot, and the light around it.
    pub sun: [u32; 2],
    pub glow: Shade,
    /// The two voices along the waterline.
    pub you: u32,
    pub others: u32,
}

struct Material {
    pane: [Shade; 2],
    field: [Shade; 2],
    field_edge: u32,
    live: [Shade; 2],
    hairline: Shade,
    scene: Scene,
}

impl Material {
    const DARK: Self = Self {
        pane: [Shade::new(0x24535f, 0.30), Shade::new(0x24535f, 0.46)],
        field: [Shade::new(0x03121a, 0.50), Shade::new(0x0a2c37, 0.62)],
        field_edge: 0x3a616c,
        live: [Shade::new(0x0f706a, 0.10), Shade::new(0x0f706a, 0.46)],
        hairline: Shade::new(0xa6dfe3, 0.13),
        scene: Scene {
            sky: Shade::new(0x146a70, 0.44),
            dusk: Shade::new(0x4f3a6e, 0.50),
            dawn: Shade::new(0xb8485f, 0.46),
            first_light: Shade::new(0xf0966a, 0.34),
            water: [Shade::new(0x116069, 0.62), Shade::new(0x0a3540, 0.20)],
            line: Shade::new(0x8ff3e2, 0.30),
            line_lit: 0xa8fff0,
            line_sun: 0xffd3a8,
            sun: [0xffb27d, 0xff7f5c],
            glow: Shade::new(0xff9468, 0.50),
            you: 0x6ff0db,
            others: 0xcfe6ee,
        },
    };
    const LIGHT: Self = Self {
        pane: [Shade::new(0xffffff, 0.42), Shade::new(0xffffff, 0.72)],
        field: [Shade::new(0xffffff, 0.72), Shade::new(0xffffff, 0.94)],
        field_edge: 0xb0c8c9,
        live: [Shade::new(0x8fdcd0, 0.16), Shade::new(0x8fdcd0, 0.50)],
        hairline: Shade::new(0x0b4a50, 0.12),
        scene: Scene {
            sky: Shade::new(0xa8e2d8, 0.60),
            dusk: Shade::new(0xf3d6dc, 0.62),
            dawn: Shade::new(0xffc59b, 0.72),
            first_light: Shade::new(0xffb184, 0.60),
            water: [Shade::new(0xa5ddd6, 0.75), Shade::new(0xd3efea, 0.35)],
            line: Shade::new(0x0b7f77, 0.34),
            line_lit: 0x0b7f77,
            line_sun: 0xf0784c,
            sun: [0xffb27d, 0xff7f5c],
            glow: Shade::new(0xff9a6b, 0.50),
            you: 0x067067,
            others: 0x40697a,
        },
    };
}

/// Spacing steps in points. Layouts use these and nothing in between.
pub mod space {
    pub const XXS: f32 = 2.;
    pub const XS: f32 = 4.;
    pub const S: f32 = 6.;
    pub const M: f32 = 8.;
    pub const L: f32 = 12.;
    pub const XL: f32 = 16.;
    pub const XXL: f32 = 24.;
    pub const XXXL: f32 = 32.;
}

/// Corner radii in points.
pub mod radius {
    /// Keycaps, meters and small badges.
    pub const SMALL: f32 = 4.;
    /// Fields, list rows and other rectangles inside a card.
    pub const CONTROL: f32 = 10.;
    /// Cards and banners.
    pub const CARD: f32 = 14.;
    /// Sheets, menus and the question field.
    pub const SHEET: f32 = 16.;
    /// The panel itself.
    pub const PANEL: f32 = 18.;
}

/// The type scale. Sizes are in rems, so the Mac text-size setting and the
/// Windows text scale both enlarge everything together.
pub mod text {
    use super::*;

    /// The welcome title.
    pub fn display() -> Rems {
        rems(2.25)
    }
    /// The one line a whole page says, such as "Ready when you are".
    pub fn headline() -> Rems {
        rems(1.75)
    }
    /// Page and sheet titles.
    pub fn title() -> Rems {
        rems(1.25)
    }
    /// Section headings and card titles.
    pub fn heading() -> Rems {
        rems(0.9375)
    }
    /// Controls, rows and most copy.
    pub fn body() -> Rems {
        rems(0.875)
    }
    /// Answers and the transcript: the text people read during a call.
    pub fn reading() -> Rems {
        rems(1.)
    }
    /// A short first paragraph of an answer: the words to say now.
    pub fn lead() -> Rems {
        rems(1.125)
    }
    /// Metadata, badges and keycaps. Never used for anything essential.
    pub fn caption() -> Rems {
        rems(0.75)
    }
    /// Line height of reading text.
    pub fn reading_line() -> Rems {
        rems(1.5)
    }
}

/// The weights of short words. The system font of a Mac comes in Regular and
/// Semibold here: GPUI finds no Medium face in it and draws Regular instead.
/// So each role names a weight that its system has.
pub mod weight {
    use gpui::FontWeight;
    /// A name that stands over other words, and the row that is selected.
    pub const NAME: FontWeight = if cfg!(target_os = "macos") {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    };
    /// The words on a control and the names in a list.
    pub const CONTROL: FontWeight = if cfg!(target_os = "macos") {
        FontWeight::NORMAL
    } else {
        FontWeight::MEDIUM
    };
}

/// Motion durations in milliseconds. Every animation is decorative and
/// collapses to its end state under Reduce Motion.
pub mod motion {
    /// The sun and the sky following the meeting.
    pub const DAWN: u64 = 700;
}

fn channel(value: u32, shift: u32) -> f64 {
    let c = f64::from((value >> shift) & 0xff) / 255.;
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance of an sRGB colour.
pub fn luminance(value: u32) -> f64 {
    0.2126 * channel(value, 16) + 0.7152 * channel(value, 8) + 0.0722 * channel(value, 0)
}

/// WCAG contrast ratio between two opaque colours.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `top` drawn with `alpha` over `bottom`, in sRGB as compositors blend it.
pub fn over(top: u32, alpha: f64, bottom: u32) -> u32 {
    [16, 8, 0].into_iter().fold(0, |mixed, shift| {
        let t = f64::from((top >> shift) & 0xff);
        let b = f64::from((bottom >> shift) & 0xff);
        mixed | (((alpha * t + (1. - alpha) * b).round() as u32) << shift)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::horizon::{self, Phase};
    use freely_storage::DEFAULT_PANEL_OPACITY;

    const DESKTOPS: [u32; 3] = [0x000000, 0xffffff, 0x7f7f7f];
    /// Name, palette, whether it is a high-contrast one, whether it is dark.
    const PALETTES: [(&str, Palette, bool, bool); 4] = [
        ("dark", Palette::DARK, false, true),
        ("light", Palette::LIGHT, false, false),
        ("dark contrast", Palette::DARK_CONTRAST, true, true),
        ("light contrast", Palette::LIGHT_CONTRAST, true, false),
    ];

    fn text_roles(p: &Palette) -> [(&'static str, u32); 8] {
        [
            ("ink", p.ink),
            ("muted", p.muted),
            ("accent", p.accent),
            ("danger", p.danger),
            ("warning", p.warning),
            ("success", p.success),
            ("insight", p.insight),
            ("voice", p.voice),
        ]
    }

    /// What the system blur makes of a desktop. The dark material never goes
    /// lighter than a mid grey over a white page, and the light one never
    /// goes darker than one over a black page. Measured on macOS 26 at 0x8a
    /// and 0x7d; the bounds here leave room.
    fn blurred(desktop: u32, dark: bool) -> u32 {
        if dark {
            over(desktop, 0.6, 0x101010)
        } else {
            over(desktop, 0.55, 0xffffff)
        }
    }

    /// The panel at a height above the waterline.
    fn glass(theme: &Theme, desktop: u32, phase: Phase, height: f32) -> u32 {
        let opacity = f64::from(theme.backdrop.fill.a);
        let pane = over(theme.palette.canvas, opacity, blurred(desktop, theme.dark));
        horizon::lit(theme, phase, height, pane)
    }

    const PHASES: [Phase; 5] = [
        Phase::Calm,
        Phase::Ready,
        Phase::Rising,
        Phase::Up,
        Phase::Dark,
    ];

    #[test]
    fn a_hovered_row_is_quieter_than_the_chosen_one() {
        for dark in [true, false] {
            let theme = Theme::new(dark, false, DEFAULT_PANEL_OPACITY, false, false);
            let p = theme.palette;
            let far = |fill: u32| {
                let part = |color: u32, shift: u32| f64::from(color >> shift & 0xff);
                [16, 8, 0]
                    .map(|shift| (part(fill, shift) - part(p.card, shift)).powi(2))
                    .iter()
                    .sum::<f64>()
                    .sqrt()
            };
            let hovered = u32::from(theme.row_hover_fill()) >> 8;
            assert!(
                far(hovered) * 1.5 < far(p.accent_soft),
                "{dark}: {hovered:06x} beside {:06x}",
                p.accent_soft
            );
        }
    }

    /// Every surface words can sit on, with the colour a person really sees.
    fn surfaces(p: &Palette, contrast: bool, dark: bool) -> Vec<(String, u32)> {
        let mut seen = vec![
            ("control".to_owned(), p.control),
            ("control hover".to_owned(), p.control_hover),
            ("card".to_owned(), p.card),
        ];
        if contrast {
            // High contrast hovers pair with ink alone.
            seen.remove(1);
            seen.push(("canvas".to_owned(), p.canvas));
            return seen;
        }
        for desktop in DESKTOPS {
            for opacity in [DEFAULT_PANEL_OPACITY, 0.85, 1.] {
                // Windows: GPUI paints the pane straight over the desktop.
                let pane = over(p.canvas, opacity, desktop);
                seen.push((format!("painted {opacity} over {desktop:06x}"), pane));
                let theme = Theme::new(dark, false, opacity, false, false).on_native_glass();
                for phase in PHASES {
                    // In the water, at the lowest line of text above it, and
                    // up the page.
                    for height in [-1., horizon::clearance(1.), 60., 120., 260.] {
                        let place = format!("{opacity} over {desktop:06x} at {height} {phase:?}");
                        let glass = glass(&theme, desktop, phase, height);
                        seen.push((format!("glass {place}"), glass));
                        if height > 0. {
                            for (name, [top, foot]) in [
                                ("pane", theme.material().pane),
                                ("field", theme.material().field),
                                ("live turn", theme.material().live),
                            ] {
                                seen.push((format!("{name} {place}"), top.over(glass)));
                                seen.push((format!("{name} foot {place}"), foot.over(glass)));
                            }
                        }
                    }
                }
            }
        }
        seen
    }

    /// Reports every pair that falls short, worst first, so a palette change
    /// shows its whole effect at once.
    fn check(minimum_failures: Vec<(f64, String)>) {
        let mut failures = minimum_failures;
        failures.sort_by(|a, b| a.0.total_cmp(&b.0));
        failures.truncate(12);
        assert!(failures.is_empty(), "too little contrast: {failures:#?}");
    }

    #[test]
    fn text_roles_stay_readable_on_every_surface() {
        let mut short = Vec::new();
        for (name, palette, contrast, dark) in PALETTES {
            let minimum = if contrast { 7. } else { 4.5 };
            for (surface, background) in surfaces(&palette, contrast, dark) {
                for (role, color) in text_roles(&palette) {
                    let ratio = super::contrast(color, background);
                    if ratio < minimum {
                        short.push((ratio, format!("{name}: {role} on {surface}")));
                    }
                }
            }
        }
        check(short);
    }

    #[test]
    fn tinted_backgrounds_keep_their_text_readable() {
        let mut short = Vec::new();
        for (name, palette, contrast, dark) in PALETTES {
            let minimum = if contrast { 7. } else { 4.5 };
            let mut pair = |label: String, ink: u32, fill: u32| {
                let ratio = super::contrast(ink, fill);
                if ratio < minimum {
                    short.push((ratio, format!("{name}: {label}")));
                }
            };
            for tone in [
                Tone::Accent,
                Tone::Success,
                Tone::Warning,
                Tone::Danger,
                Tone::Insight,
            ] {
                let fill = palette.tone_soft(tone);
                pair(format!("ink on {tone:?}"), palette.ink, fill);
                pair(format!("muted on {tone:?}"), palette.muted, fill);
                pair(format!("tone on {tone:?}"), palette.tone(tone), fill);
            }
            for fill in [palette.accent_fill, palette.accent_light] {
                pair("on_accent".into(), palette.on_accent, fill);
            }
            for fill in [palette.danger_fill, palette.danger_light] {
                pair("on_danger".into(), palette.on_danger, fill);
            }
            for fill in [palette.insight_fill, palette.insight_light] {
                pair("on_insight".into(), palette.on_insight, fill);
            }
            let theme = Theme::new(dark, contrast, 1., false, false);
            pair("ink on a track".into(), palette.ink, theme.track());
            pair("muted on a track".into(), palette.muted, theme.track());
            pair("selection".into(), palette.ink, palette.selection);
        }
        check(short);
    }

    #[test]
    fn focus_boundaries_and_primary_fills_are_visible() {
        let mut short = Vec::new();
        for (name, palette, contrast, dark) in PALETTES {
            for (surface, background) in surfaces(&palette, contrast, dark) {
                for (role, color) in [("focus", palette.focus), ("primary", palette.accent_fill)] {
                    let ratio = super::contrast(color, background);
                    if ratio < 3. {
                        short.push((ratio, format!("{name}: {role} on {surface}")));
                    }
                }
            }
            for background in [palette.canvas, palette.card] {
                let ratio = super::contrast(palette.outline_strong, background);
                if ratio < 3. {
                    short.push((ratio, format!("{name}: outline on {background:06x}")));
                }
            }
        }
        check(short);
    }

    #[test]
    fn a_painted_backdrop_gets_opaque_cards_and_native_glass_gets_panes() {
        for dark in [true, false] {
            let painted = Theme::new(dark, false, DEFAULT_PANEL_OPACITY, false, false);
            let [top, foot] = painted.material().pane;
            let canvas = painted.palette.canvas;
            let opaque = painted.lit(rgb(top.over(canvas)), rgb(foot.over(canvas)));
            assert!(painted.card_fill() == opaque);
            let native = painted.on_native_glass();
            assert!(native.card_fill() == native.lit(top.rgba(), foot.rgba()));
            // High contrast keeps one opaque colour.
            let contrast = Theme::new(dark, true, 1., true, false).on_native_glass();
            assert!(!contrast.backdrop.native);
            assert!(contrast.card_fill() == Background::from(rgb(contrast.palette.card)));
            assert_eq!(contrast.hairline().a, 1.);
        }
    }

    #[test]
    fn focus_never_shares_a_colour_with_a_warning_tone() {
        for (name, palette, ..) in PALETTES {
            for (tone, color) in [
                ("danger", palette.danger),
                ("warning", palette.warning),
                ("insight", palette.insight),
            ] {
                assert_ne!(palette.focus, color, "{name}: focus matches {tone}");
            }
        }
    }

    #[test]
    fn disabled_ink_is_readable_but_weaker_than_ink() {
        for (name, palette, ..) in PALETTES {
            assert_ne!(palette.disabled, palette.ink, "{name}");
            for background in [palette.canvas, palette.card] {
                let ratio = super::contrast(palette.disabled, background);
                assert!(ratio >= 4.5, "{name}: disabled is {ratio:.2}:1");
            }
        }
        let gray = Palette::system_with_gray(0x000000, 0xffffff, 0x1aebff, 0x000000, 0x3ff23f);
        assert_eq!(gray.disabled, 0x3ff23f);
        assert_eq!(
            Palette::system(0x000000, 0xffffff, 0x1aebff, 0x000000).disabled,
            0xffffff
        );
    }

    #[test]
    fn contrast_and_solid_modes_draw_an_opaque_backdrop() {
        assert_eq!(
            Theme::new(true, true, 0.76, false, false).backdrop.fill.a,
            1.
        );
        assert_eq!(
            Theme::new(false, false, 0.76, true, false).backdrop.fill.a,
            1.
        );
        let translucent = Theme::new(true, false, 0.76, false, false);
        assert!(translucent.translucent());
    }

    #[test]
    fn system_contrast_uses_only_the_four_system_colours() {
        let palette = Palette::system(0x000000, 0xffffff, 0x1aebff, 0x000000);
        let theme = Theme::system_contrast(palette, false);
        assert!(theme.dark && theme.contrast && theme.system_colors);
        assert!(theme.raised().is_empty());
        assert_eq!(theme.scrim().a, 0.);
        let allowed = [0x000000, 0xffffff, 0x1aebff];
        for tone in [Tone::Accent, Tone::Danger, Tone::Insight] {
            assert!(allowed.contains(&palette.tone(tone)));
            assert!(allowed.contains(&palette.tone_soft(tone)));
        }
        // A light contrast theme has no white of its own to lay a sheet on.
        let desert = Palette::system(0xfffaef, 0x3d3d3d, 0x903909, 0xfff5e3);
        for palette in [palette, desert] {
            let theme = Theme::system_contrast(palette, false);
            assert_eq!(theme.sheet_foot(), palette.canvas);
            assert!(theme.sheet_fill() == rgb(palette.canvas).into());
        }
    }

    #[test]
    fn an_unavailable_control_never_darkens_a_painted_page() {
        // Its fill lies between the page and the control as it is drawn when
        // it can be pressed. An alpha of its own would add up with the page's.
        let painted = Theme::new(false, false, 0.76, false, false);
        assert!(!painted.fades());
        let p = painted.palette;
        let fill = painted.faint(p.control);
        assert_eq!(fill, over(p.control, FADED, p.canvas));
        let light = |color| super::luminance(color);
        assert!(light(fill) >= light(p.canvas).min(light(p.control)) - 0.01);
        assert!(contrast(p.disabled, p.canvas) > contrast(painted.faint(p.disabled), p.canvas));
        // Glass of the platform and a solid page take the fade as it is.
        for theme in [
            painted.on_native_glass(),
            Theme::new(false, false, 1., false, false),
        ] {
            assert!(theme.fades());
            assert_eq!(theme.faint(p.control), p.control);
        }
        // System colours are never mixed.
        let system = Palette::system(0x000000, 0xffffff, 0x1aebff, 0x000000);
        let system = Theme::system_contrast(system, false);
        assert!(!system.fades());
        assert_eq!(system.faint(0xffffff), 0xffffff);
    }

    #[test]
    fn contrast_helpers_match_the_wcag_reference_values() {
        assert!((super::contrast(0x000000, 0xffffff) - 21.).abs() < 0.01);
        assert!((super::contrast(0x767676, 0xffffff) - 4.54).abs() < 0.01);
        assert_eq!(over(0xffffff, 0.5, 0x000000), 0x808080);
    }
}
