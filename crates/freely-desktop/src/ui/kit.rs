//! Freely's building blocks. Every surface on both platforms draws its
//! controls with these, so a role looks and behaves the same everywhere.
//!
//! The builders return plain GPUI elements and stay view-agnostic: callers
//! add click handlers and accessibility markers. A control that carries a
//! marker must be `.relative()`, and its marker sizes itself to the control.
//!
//! Rules the kit encodes:
//! - One `Primary` per surface, and it names the outcome ("Start meeting").
//!   `InsightPrimary` is its counterpart for AI: the one request that comes
//!   first. A surface shows at most one of each.
//! - `Secondary` for alternatives, `Quiet` for tools and navigation.
//! - Surfaces are panes of glass, not outlined boxes, and light falls on
//!   them from below. Only high contrast draws outlines around them.
//! - A card lies on the page or on a sheet, never on another card. What lies
//!   on a card is opaque.
//! - Destructive actions say what they destroy and are filled only inside a
//!   confirmation.
//! - Selection is never shown by colour alone: rows get a check or radio
//!   mark, segments get weight and lift, switches move their knob.
//! - Disabled controls stay visible, lose their hover, and leave the tab
//!   order. Pair them with the reason next to them.
use crate::icons::{icon, icon_sized, Icon};
use crate::page::words_width;
use crate::prose::{name, prose};
use crate::theme::{over, radius, space, text, weight, Theme, Tone};
use gpui::{
    canvas, div, percentage, prelude::*, px, quad, relative, rems, rgb, Animation, AnimationExt,
    AnyElement, AnyView, App, Background, BorderStyle, BoxShadow, Context, Div, ElementId,
    FontWeight, Hsla, Pixels, Rems, Rgba, SharedString, Stateful, StyleRefinement,
    TextStyleRefinement, Transformation, Window,
};
use std::time::Duration;

/// What a button does, which decides how loudly it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The one action that moves the user forward.
    Primary,
    /// An alternative path.
    Secondary,
    /// Tools, navigation and dismissals.
    Quiet,
    /// A confirmed destructive action, filled with the danger colour.
    Destructive,
    /// An entry point to something destructive, before confirmation.
    DestructiveQuiet,
    /// An AI quick action: a pill with a sunrise icon.
    Insight,
    /// The AI request that comes first, such as Hint, filled with sunrise.
    InsightPrimary,
}

impl Role {
    /// Filled with an opaque colour of its own.
    fn filled(self) -> bool {
        matches!(
            self,
            Role::Primary | Role::Destructive | Role::InsightPrimary
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// Dense toolbars and inline actions: 26 points at 100%.
    Small,
    /// Most controls: 30 points.
    Regular,
    /// The footer's main action, such as Start meeting: 40 points.
    Large,
}

impl Size {
    pub fn height(self) -> Rems {
        match self {
            Size::Small => rems(1.625),
            Size::Regular => rems(1.875),
            Size::Large => rems(2.5),
        }
    }

    /// How far a quiet button without a fill hangs out to the left, so that
    /// its words line up with those over it. Larger text must not push its
    /// focus ring over the edge of the window.
    const HANG: f32 = 0.5;

    fn padding(self) -> Rems {
        match self {
            Size::Small => rems(0.625),
            Size::Regular => rems(0.8125),
            Size::Large => rems(1.125),
        }
    }

    fn icon(self) -> Rems {
        match self {
            Size::Small => rems(0.875),
            Size::Regular => rems(1.),
            Size::Large => rems(1.125),
        }
    }

    fn text(self) -> Rems {
        match self {
            Size::Large => text::heading(),
            _ => text::body(),
        }
    }

    fn corner(self) -> Pixels {
        match self {
            Size::Small => px(radius::CONTROL - 1.),
            Size::Regular => px(radius::CONTROL),
            Size::Large => px(radius::CONTROL + 2.),
        }
    }
}

/// A button description. Call [`Button::build`] to get a styled element,
/// then attach the click handler and accessibility marker.
#[must_use]
pub struct Button {
    id: ElementId,
    role: Role,
    size: Size,
    label: Option<SharedString>,
    leading: Option<Icon>,
    trailing: Option<Icon>,
    shortcut: Option<SharedString>,
    disabled: bool,
    pressed: bool,
    truncate: bool,
    raised: bool,
    hangs: bool,
    icon_ink: Option<u32>,
}

/// A labelled button.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button {
        id: id.into(),
        role: Role::Secondary,
        size: Size::Regular,
        label: Some(label.into()),
        leading: None,
        trailing: None,
        shortcut: None,
        disabled: false,
        pressed: false,
        truncate: false,
        raised: false,
        hangs: false,
        icon_ink: None,
    }
}

/// A square icon-only button. Give it an accessible name through its marker
/// and a tooltip with the same words.
pub fn icon_button(id: impl Into<ElementId>, glyph: Icon) -> Button {
    Button {
        label: None,
        leading: Some(glyph),
        role: Role::Quiet,
        ..button(id, "")
    }
}

impl Button {
    pub fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn icon(mut self, glyph: Icon) -> Self {
        self.leading = Some(glyph);
        self
    }

    pub fn trailing(mut self, glyph: Icon) -> Self {
        self.trailing = Some(glyph);
        self
    }

    /// Shows the keyboard shortcut as a keycap after the label.
    pub fn shortcut(mut self, keys: impl Into<SharedString>) -> Self {
        self.shortcut = Some(keys.into());
        self
    }

    pub fn shortcut_when(self, keys: Option<impl Into<SharedString>>) -> Self {
        match keys {
            Some(keys) => self.shortcut(keys),
            None => self,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A toggle that is currently on, such as a pinned answer.
    pub fn pressed(mut self, pressed: bool) -> Self {
        self.pressed = pressed;
        self
    }

    /// For a quiet button under a column of words. Nothing shows its edge, so
    /// its word starts where the words above it do.
    pub fn hangs(mut self) -> Self {
        self.hangs = true;
        self
    }

    /// Keeps the label on one line and lets the button shrink, ending the
    /// label with an ellipsis. Give the same words to the accessible name.
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    /// The first button of a message. A pane has the fill of a control, so
    /// there a secondary button takes the next step and a clear edge.
    pub fn raised(mut self) -> Self {
        self.raised = true;
        self
    }

    /// A colour of its own for the icon, beside plain words.
    pub fn icon_ink(mut self, ink: u32) -> Self {
        self.icon_ink = Some(ink);
        self
    }

    /// The button's colours at rest, under the pointer and pressed.
    fn paint(&self, theme: Theme) -> Paint {
        let p = theme.palette;
        let edge = Some(if theme.contrast || self.raised {
            p.outline_strong
        } else {
            p.outline
        });
        let control = Some(if self.raised && !theme.system_colors {
            theme.control_hover_fill().into()
        } else {
            theme.control_fill()
        });
        // A disabled control keeps its role's resting shape and dims its ink,
        // so a disabled primary never takes the secondary look and a quiet
        // button never gains a box. System colours draw it in GrayText.
        let (fill, ink, border) = if self.disabled {
            match self.role {
                _ if theme.system_colors => (None, p.disabled, Some(p.disabled)),
                Role::Quiet | Role::DestructiveQuiet => (None, theme.faint(p.disabled), None),
                _ if theme.fades() => (control, p.disabled, edge),
                _ => (
                    Some(rgb(theme.faint(p.control)).into()),
                    theme.faint(p.disabled),
                    edge.map(|edge| theme.faint(edge)),
                ),
            }
        } else {
            match self.role {
                Role::Primary => (Some(theme.primary_fill()), p.on_accent, None),
                Role::Destructive => (Some(theme.destructive_fill()), p.on_danger, None),
                Role::InsightPrimary => (Some(theme.insight_fill()), p.on_insight, None),
                Role::Secondary | Role::Insight => (control, p.ink, edge),
                Role::DestructiveQuiet => (None, p.danger, theme.contrast.then_some(p.danger)),
                // System colours have no soft fill, so the outline says "on",
                // as it does on a selected row.
                Role::Quiet if self.pressed => (
                    Some(theme.soft_fill(Tone::Accent)),
                    p.accent,
                    theme.system_colors.then_some(p.accent_fill),
                ),
                Role::Quiet => (None, p.ink, theme.system_colors.then_some(p.outline)),
            }
        };
        let tinted = |on: u32, strength: f64, fill: u32| over(on, strength, fill);
        let (hover, pressed, hover_ink) = match self.role {
            _ if theme.system_colors => (
                rgb(p.accent_fill),
                rgb(over(p.ink, 0.10, p.accent_fill)),
                p.on_accent,
            ),
            Role::Primary => (
                rgb(tinted(p.on_accent, 0.10, p.accent_fill)),
                rgb(tinted(p.on_accent, 0.20, p.accent_fill)),
                p.on_accent,
            ),
            Role::Destructive => (
                rgb(tinted(p.on_danger, 0.10, p.danger_fill)),
                rgb(tinted(p.on_danger, 0.20, p.danger_fill)),
                p.on_danger,
            ),
            Role::InsightPrimary => (
                rgb(tinted(p.on_insight, 0.08, p.insight_fill)),
                rgb(tinted(p.on_insight, 0.18, p.insight_fill)),
                p.on_insight,
            ),
            Role::DestructiveQuiet => (
                rgb(p.danger_soft),
                rgb(over(p.danger, 0.08, p.danger_soft)),
                p.danger,
            ),
            Role::Secondary | Role::Quiet | Role::Insight => (
                if self.raised {
                    theme.control_pressed_fill()
                } else {
                    theme.control_hover_fill()
                },
                theme.control_pressed_fill(),
                ink,
            ),
        };
        Paint {
            fill,
            strong: !self.disabled && self.role.filled(),
            ink,
            border,
            hover,
            pressed,
            hover_ink,
            focus_fill: match self.role {
                Role::DestructiveQuiet => p.danger_soft,
                _ => p.control_hover,
            },
        }
    }

    /// What keyboard focus adds: the ring, and the hover look under it when
    /// the role has no fill of its own.
    fn focus_look(&self, theme: Theme) -> FocusLook {
        let paint = self.paint(theme);
        // Every button fill is opaque. Only that matters here, not its colour.
        let resting = paint.fill.map(|_| rgb(theme.palette.control));
        focus_look(theme, resting, paint.focus_fill, paint.hover_ink)
    }

    pub fn build(self, theme: Theme) -> Stateful<Div> {
        let p = theme.palette;
        let icon_only = self.label.is_none();
        let Paint {
            fill,
            strong,
            ink,
            border,
            hover,
            pressed,
            hover_ink,
            ..
        } = self.paint(theme);
        let height = self.size.height();
        // An outline keeps to the column by itself.
        let hangs = self.hangs && fill.is_none() && border.is_none();
        let focus = self.focus_look(theme);
        let halo: Option<Vec<BoxShadow>> = match self.role {
            _ if !strong || self.size == Size::Small => None,
            Role::Primary => Some(theme.halo(p.accent_fill)),
            Role::InsightPrimary => Some(theme.halo(p.insight_fill)),
            _ => None,
        };
        let system = theme.system_colors;
        // An AI action keeps its sunrise icon beside plain words.
        let icon_ink = self
            .icon_ink
            .or((self.role == Role::Insight).then_some(p.insight))
            .filter(|_| !self.disabled && !system);
        let mut element = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(space::S))
            .min_h(height)
            .map(|button| {
                if self.role == Role::Insight {
                    button.rounded(height / 2.)
                } else {
                    button.rounded(self.size.corner())
                }
            })
            .text_size(self.size.text())
            .text_color(rgb(ink))
            .line_height(rems(1.25))
            // Before the states below take the style of the words with them.
            .text_center()
            .when(strong, |button| button.font_weight(FontWeight::SEMIBOLD))
            .when(!strong && !matches!(self.role, Role::Quiet), |button| {
                button.font_weight(weight::CONTROL)
            })
            .when_some(fill, |button, fill| button.bg(fill))
            .when_some(halo, |button, halo| button.shadow(halo))
            .when_some(border, |button, border| {
                button.border_1().border_tint(rgb(border))
            })
            .when(icon_only, |button| button.w(height).px_0())
            .when(!icon_only, |button| button.px(self.size.padding()))
            .when(hangs, |button| {
                button.px(rems(Size::HANG)).ml(rems(-Size::HANG))
            })
            .when(self.truncate, |button| button.flex_shrink().min_w_0())
            .when_some(self.leading, |button, glyph| {
                let glyph = icon_sized(glyph, self.size.icon());
                button.child(match icon_ink {
                    Some(color) => glyph.text_color(rgb(color)),
                    None => glyph,
                })
            })
            .when_some(self.label, |button, label| {
                let label = div().min_w_0().child(label);
                button.child(if self.truncate {
                    label.truncate()
                } else {
                    label.whitespace_normal()
                })
            })
            .when_some(self.shortcut, |button, keys| {
                button.child(keycap_on(theme, keys, strong.then_some(ink)))
            })
            .when_some(self.trailing, |button, glyph| {
                // Under system colours the chevron inherits the button's
                // text, which the hover turns into HighlightText.
                let glyph = icon_sized(glyph, self.size.icon());
                button.child(if system {
                    glyph
                } else {
                    glyph.text_color(rgb(if strong || self.disabled {
                        ink
                    } else {
                        p.muted
                    }))
                })
            });
        if self.disabled {
            element = element
                .cursor_default()
                .tab_stop(false)
                // The whole control dims, so it never reads as the muted
                // twin of an available one.
                .when(!theme.contrast && theme.fades(), |button| {
                    button.opacity(FADED)
                });
        } else {
            let words = element.words();
            element = element
                .tab_index(0)
                .cursor_pointer()
                // GPUI sets the words before it knows the pointer, so they
                // keep WindowText and may not lie on Highlight.
                .hover(|style| match system && !strong {
                    true => style.border_color(rgb(p.focus)),
                    false => words.on(style).bg(hover).text_color(rgb(hover_ink)),
                })
                .active(|style| words.on(style).bg(pressed).text_color(rgb(hover_ink)))
                .focused(&focus);
        }
        element
    }
}

/// A button's colours at rest, under the pointer and pressed.
struct Paint {
    /// Always opaque, because a button can lie on a card.
    fill: Option<Background>,
    /// Filled with the role's own colour.
    strong: bool,
    ink: u32,
    border: Option<u32>,
    hover: Rgba,
    pressed: Rgba,
    hover_ink: u32,
    /// The opaque fill under a focus ring when the button has none.
    focus_fill: u32,
}

/// The words of a control as they are at rest: their size, weight and line
/// height.
///
/// GPUI replaces the whole text style of an element as soon as its hover,
/// pressed or focus style says anything about text. A state that changes only
/// the colour would therefore set the words in the size of the page around
/// them, and the control would grow under the pointer. So a state begins with
/// [`Words::on`] and then changes what it means to.
#[derive(Clone)]
pub struct Words(Option<TextStyleRefinement>);

impl Words {
    pub fn on(&self, mut state: StyleRefinement) -> StyleRefinement {
        state.text.clone_from(&self.0);
        state
    }
}

/// The states of a control that keep its words. Call them after everything
/// that sets the size or the weight of the text.
pub trait States: InteractiveElement + Styled + Sized {
    fn words(&mut self) -> Words {
        Words(self.style().text.clone())
    }

    /// The words take another colour under the pointer.
    fn hovered_ink(mut self, ink: u32) -> Self {
        let words = self.words();
        self.hover(|style| words.on(style).text_color(rgb(ink)))
    }

    /// The control takes a fill and the ink for it under the pointer.
    fn hovered(mut self, fill: Rgba, ink: u32) -> Self {
        let words = self.words();
        self.hover(|style| words.on(style).bg(fill).text_color(rgb(ink)))
    }

    /// The control gains `look` while it has the keyboard.
    fn focused(mut self, look: &FocusLook) -> Self {
        let words = self.words();
        self.focus(|style| look.apply(words.on(style)))
    }
}

impl<T: InteractiveElement + Styled> States for T {}

/// How much of an unavailable control is left where the whole of it fades.
const FADED: f32 = crate::theme::FADED as f32;

/// What keyboard focus adds to a control: a 2 px ring outside it and, when
/// the control has no opaque fill of its own, an opaque fill under its
/// content.
///
/// GPUI paints a shadow as a filled shape under the element rather than as
/// a ring. The ring alone would therefore flood a fill-less or see-through
/// control with the focus colour and bury its words, as it did on quiet
/// buttons and unselected segments. Every focus style that draws the ring
/// takes it from [`focus_look`] and applies it with [`States::focused`].
#[derive(Clone, Debug, PartialEq)]
pub struct FocusLook {
    ring: Vec<gpui::BoxShadow>,
    fill: Option<u32>,
    ink: Option<u32>,
}

impl FocusLook {
    fn apply(&self, style: StyleRefinement) -> StyleRefinement {
        let style = style.shadow(self.ring.clone());
        let style = match self.fill {
            Some(fill) => style.bg(rgb(fill)),
            None => style,
        };
        match self.ink {
            Some(ink) => style.text_color(rgb(ink)),
            None => style,
        }
    }

    /// The opaque fill focus adds, if the control has none of its own.
    pub fn fill(&self) -> Option<u32> {
        self.fill
    }

    /// The text colour that goes with [`Self::fill`].
    pub fn ink(&self) -> Option<u32> {
        self.ink
    }
}

/// The focus look of a control whose resting fill is `resting`.
///
/// A control with an opaque fill keeps its look and gains only the ring. A
/// control without one, or with a see-through fill such as a card over the
/// translucent backdrop, takes `fill` and `ink` while focused: normally its
/// own hover look. Under system colours it takes Highlight with
/// HighlightText instead, the only pair those themes allow on a fill.
pub fn focus_look(theme: Theme, resting: Option<Rgba>, fill: u32, ink: u32) -> FocusLook {
    let ring = focus_ring(theme);
    if resting.is_some_and(|resting| resting.a >= 1.) {
        return FocusLook {
            ring,
            fill: None,
            ink: None,
        };
    }
    let p = theme.palette;
    let (fill, ink) = if theme.system_colors {
        (p.accent_fill, p.on_accent)
    } else {
        (fill, ink)
    };
    FocusLook {
        ring,
        fill: Some(fill),
        ink: Some(ink),
    }
}

/// The ring around a focused control.
///
/// Under system colours the theme's focus colour is Highlight. A primary or
/// confirmed destructive button is filled with Highlight already, and a
/// selected row or segment is outlined in it, so a Highlight ring would
/// hardly change them. WindowText always contrasts with the window around
/// the control, so it marks focus there, as on the Windows window controls.
fn focus_ring(theme: Theme) -> Vec<gpui::BoxShadow> {
    let mut ring = theme.focus_ring();
    if theme.system_colors {
        for shadow in &mut ring {
            shadow.color = rgb(theme.palette.ink).into();
        }
    }
    ring
}

/// Sets the border colour of an element that may have no fill.
///
/// GPUI blends a border into the element's fill at the border's inner edge.
/// With no fill that blend runs toward transparent black, which draws a dark
/// halo inside rounded corners on a see-through panel. A fill-less element
/// therefore gets a fully transparent fill in the border's own colour. Call
/// it after any `bg`, and never inside hover, active or focus styles.
pub trait BorderTint: Styled + Sized {
    fn border_tint(mut self, color: impl Into<Hsla>) -> Self {
        let color = color.into();
        if self.style().background.is_none() {
            self = self.bg(Hsla { a: 0.0, ..color });
        }
        self.border_color(color)
    }
}

impl<T: Styled> BorderTint for T {}

/// A small keycap such as "⌘K". Shortcuts are shown with the same glyphs
/// in every language.
pub fn keycap(theme: Theme, keys: impl Into<SharedString>) -> Div {
    keycap_on(theme, keys, None)
}

/// The same on a button. `on_fill` is the ink of the button's own fill.
pub fn keycap_on(theme: Theme, keys: impl Into<SharedString>, on_fill: Option<u32>) -> Div {
    let keycap = div()
        .flex_none()
        .rounded(px(radius::SMALL))
        .text_size(text::caption())
        .line_height(rems(1.125))
        .font_weight(weight::CONTROL);
    match keycap_colors(theme, on_fill) {
        Some((ink, border)) => keycap
            .px(px(space::XS + 1.))
            .border_1()
            .border_tint(border)
            .text_color(rgb(ink)),
        // The outline takes the place of the border.
        None => keycap
            .relative()
            .px(px(space::XS + 2.))
            .py(px(1.))
            .child(inherited_outline(px(radius::SMALL))),
    }
    .child(keys.into())
}

/// The ink and border of a keycap, or `None` under system colours. There
/// the keys and their outline both take the text colour of the control
/// around them, which its hover and its focus turn into HighlightText and
/// a disabled control into GrayText.
fn keycap_colors(theme: Theme, on_fill: Option<u32>) -> Option<(u32, Rgba)> {
    let p = theme.palette;
    (!theme.system_colors).then(|| match on_fill {
        Some(ink) => (ink, theme.alpha(ink, 0.45)),
        None if theme.contrast => (p.muted, rgb(p.outline_strong)),
        None => (p.muted, theme.alpha(p.muted, 0.35)),
    })
}

/// A one-point outline in the text colour of the parent, its hover, focus
/// and pressed colours included. A border cannot follow the focus of an
/// element around it, but text colour cascades, as it does for icons.
fn inherited_outline(radius: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let color = window.text_style().color;
            window.paint_quad(quad(
                bounds,
                radius,
                Hsla { a: 0.0, ..color },
                px(1.),
                color,
                BorderStyle::Solid,
            ));
        },
    )
    .absolute()
    .inset_0()
}

/// Tool buttons side by side. System colours outline each of them, so there
/// they stand further apart.
pub fn tools(theme: Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(if theme.system_colors {
            space::XS
        } else {
            space::XXS
        }))
}

/// The tone of what a switch sends and costs: a warning once it does. Until
/// then it only says what turning it on would mean.
pub fn switch_tone(on: bool) -> Tone {
    if on {
        Tone::Warning
    } else {
        Tone::Neutral
    }
}

/// The kind of mark a choice row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// One of several options.
    Radio,
    /// An independent option.
    Check,
    /// A navigation row that opens something. Draws a chevron.
    Disclosure,
}

/// A selectable row with a visible mark. Add the title and detail as
/// children with [`row_title`] and [`row_detail`].
pub fn choice_row(
    theme: Theme,
    id: impl Into<ElementId>,
    mark: Mark,
    selected: bool,
    disabled: bool,
) -> Stateful<Div> {
    let mark = row_mark(theme, mark, selected, disabled);
    unmarked_row(theme, id, selected, disabled).children(mark)
}

/// The same for a row that says more than its name and detail, such as how a
/// download is going: its mark stands beside the name and not half way down.
pub fn tall_choice_row(
    theme: Theme,
    id: impl Into<ElementId>,
    mark: Mark,
    selected: bool,
    disabled: bool,
) -> Stateful<Div> {
    let mark = row_mark(theme, mark, selected, disabled).map(|mark| {
        // As high as the line of the name.
        div().flex().items_center().h(rems(1.3125)).child(mark)
    });
    unmarked_row(theme, id, selected, disabled)
        .items_start()
        .children(mark)
}

fn row_mark(theme: Theme, mark: Mark, selected: bool, disabled: bool) -> Option<Div> {
    // A row that fades as a whole takes its mark along.
    (mark != Mark::Disclosure).then(|| match disabled && !theme.fades() {
        true => choice_mark_off(theme, mark, selected),
        false => choice_mark(theme, mark, selected),
    })
}

fn unmarked_row(
    theme: Theme,
    id: impl Into<ElementId>,
    selected: bool,
    disabled: bool,
) -> Stateful<Div> {
    let p = theme.palette;
    let focus = choice_row_focus(theme, selected);
    let row = div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(space::M + 2.))
        .min_h(Size::Regular.height())
        .px(px(space::M + 2.))
        .py(px(space::S))
        .rounded(px(radius::CONTROL))
        .text_size(text::body())
        .text_color(rgb(if disabled {
            theme.faint(p.disabled)
        } else {
            p.ink
        }))
        // Rows are plain lines of a list, and the selected one is lit. High
        // contrast outlines every row instead.
        .map(|row| match selected {
            true if disabled && !theme.fades() => row.bg(rgb(theme.faint(p.accent_soft))),
            true => row.bg(theme.soft_fill(Tone::Accent)),
            false if theme.contrast => row.bg(rgb(p.card)),
            false => row,
        })
        .when(theme.contrast, |row| {
            row.border_1()
                .border_color(rgb(if selected { p.accent_fill } else { p.outline }))
        })
        .when(disabled && theme.system_colors, |row| {
            row.border_color(rgb(p.disabled))
        });
    if disabled {
        // Row titles set their own ink, so the row's text colour alone would
        // leave a disabled row looking available. Dim the whole row; where
        // it cannot fade as a whole, titles inherit the dimmed colour.
        row.cursor_default()
            .tab_stop(false)
            .when(theme.fades(), |row| row.opacity(FADED))
    } else {
        let hover = theme.row_hover_fill();
        let system = theme.system_colors;
        let highlight = p.focus;
        row.tab_index(0)
            .cursor_pointer()
            // System colours pair Highlight only with HighlightText, while
            // the row's children keep WindowText, so a high-contrast hover
            // draws the Highlight outline instead of a fill.
            .hover(move |style| {
                if system {
                    style.border_color(rgb(highlight))
                } else if selected {
                    style
                } else {
                    style.bg(hover)
                }
            })
            .focused(&focus)
    }
}

/// The opaque colour under a row's words: none for a row that shows the
/// surface it lies on.
fn choice_row_fill(theme: Theme, selected: bool) -> Option<Rgba> {
    let p = theme.palette;
    if selected {
        Some(rgb(p.accent_soft))
    } else {
        theme.contrast.then(|| rgb(p.card))
    }
}

/// A focused row takes an opaque version of its own look under the ring.
fn choice_row_focus(theme: Theme, selected: bool) -> FocusLook {
    let p = theme.palette;
    focus_look(
        theme,
        choice_row_fill(theme, selected),
        p.control_hover,
        p.ink,
    )
}

/// Ends a disclosure row with its chevron. Call after adding the content.
pub fn disclosure(row: Stateful<Div>, theme: Theme) -> Stateful<Div> {
    // An automatic margin takes only the room the words leave.
    row.child(
        icon(Icon::ChevronRight)
            .ml_auto()
            .text_color(rgb(theme.palette.muted)),
    )
}

/// The radio dot or check box of a choice row.
pub fn choice_mark(theme: Theme, mark: Mark, selected: bool) -> Div {
    let p = theme.palette;
    let size = rems(1.);
    match mark {
        Mark::Radio => div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(size)
            .rounded_full()
            .border(px(1.5))
            .border_tint(rgb(if selected {
                p.accent_fill
            } else {
                p.outline_strong
            }))
            .when(selected, |mark| {
                mark.child(div().size(rems(0.5)).rounded_full().bg(rgb(p.accent_fill)))
            }),
        Mark::Check | Mark::Disclosure => div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(size)
            .rounded(px(radius::SMALL))
            .border(px(1.5))
            .border_tint(rgb(if selected {
                p.accent_fill
            } else {
                p.outline_strong
            }))
            .when(selected, |mark| {
                mark.bg(rgb(p.accent_fill))
                    .child(icon_sized(Icon::Check, rems(0.75)).text_color(rgb(p.on_accent)))
            }),
    }
}

/// Fades a control built by hand that cannot be used now, where it can fade as
/// a whole. Elsewhere its colours are mixed with the page by `Theme::faint`.
pub fn faded<E: Styled>(theme: Theme, control: E) -> E {
    if theme.fades() {
        control.opacity(FADED)
    } else {
        control
    }
}

/// The mark of a choice that cannot be made now.
pub fn choice_mark_off(theme: Theme, mark: Mark, selected: bool) -> Div {
    if theme.fades() {
        return choice_mark(theme, mark, selected).opacity(FADED);
    }
    choice_mark(unavailable(theme), mark, selected)
}

/// The theme for a part that cannot fade as a whole: GrayText under system
/// colours, and colours mixed with the page elsewhere.
fn unavailable(theme: Theme) -> Theme {
    let p = theme.palette;
    let mut dim = theme;
    let off = |color| match theme.system_colors {
        true => p.disabled,
        false => theme.faint(color),
    };
    dim.palette.accent_fill = off(p.accent_fill);
    dim.palette.accent_light = off(p.accent_light);
    dim.palette.outline_strong = off(p.outline_strong);
    if theme.system_colors {
        dim.palette.on_accent = p.canvas;
    }
    dim
}

/// The first line of a row.
pub fn row_title(theme: Theme, title: impl Into<SharedString>) -> Div {
    // Where a disabled row does not fade as a whole, the title inherits the
    // row's text: GrayText under system colours, a dimmed ink elsewhere.
    div()
        .min_w_0()
        .when(theme.fades(), |title| {
            title.text_color(rgb(theme.palette.ink))
        })
        .font_weight(weight::CONTROL)
        .child(name(title))
}

/// A muted line under a row title.
pub fn row_detail(theme: Theme, detail: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .text_size(text::caption())
        .text_color(rgb(theme.palette.muted))
        .child(detail.into())
}

/// A title with an optional detail line, stacked.
pub fn row_text(
    theme: Theme,
    title: impl Into<SharedString>,
    detail: Option<impl Into<SharedString>>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(row_title(theme, title))
        .when_some(detail, |column, detail| {
            column.child(row_detail(theme, detail))
        })
}

/// The rim of the track around its segments, in points.
const SEGMENT_INSET: f32 = 3.;

/// The track of a segmented control. Add segments with [`segment`].
pub fn segmented(theme: Theme) -> Div {
    let p = theme.palette;
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::XXS))
        .p(px(SEGMENT_INSET))
        .rounded(px(radius::CONTROL + 1.))
        .bg(rgb(segment_track(theme)))
        .when(theme.contrast, |track| {
            track.border_1().border_color(rgb(p.outline_strong))
        })
}

/// The trough the segments lie in. The usual track is as bright as a light
/// page, so there it is a shade deeper: the options then read as one control.
fn segment_track(theme: Theme) -> u32 {
    if theme.dark || theme.contrast {
        theme.track()
    } else {
        over(theme.palette.accent, 0.21, theme.palette.card)
    }
}

/// One option of a segmented control.
pub fn segment(
    theme: Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    segment_state(theme, id, label, selected, false)
}

/// One option of a segmented control that may be unavailable. A disabled
/// segment keeps its selected look, loses hover and leaves the tab order;
/// put the reason next to the control.
pub fn segment_state(
    theme: Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
) -> Stateful<Div> {
    let p = theme.palette;
    let focus = segment_focus(theme, selected);
    let segment = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(space::XS))
        .min_h(Size::Small.height())
        .px(px(space::L + 1.))
        .rounded(px(radius::CONTROL + 1. - SEGMENT_INSET))
        .text_size(text::body())
        .child(label.into())
        .when(selected, |segment| {
            segment
                .bg(theme.soft_fill(Tone::Accent))
                .text_color(rgb(if disabled { p.disabled } else { p.ink }))
                .font_weight(FontWeight::SEMIBOLD)
                .when(theme.contrast, |segment| {
                    segment.border_1().border_color(rgb(p.accent_fill))
                })
        })
        .when(!selected, |segment| segment.text_color(rgb(p.muted)));
    if disabled {
        // An unavailable option that is not selected is weaker than the
        // available ones: GrayText under system colours, dimmed otherwise.
        return segment
            .cursor_default()
            .tab_stop(false)
            .when(!selected && theme.system_colors, |segment| {
                segment.text_color(rgb(p.disabled))
            })
            .when(!selected && !theme.system_colors, |segment| {
                segment.opacity(FADED)
            });
    }
    segment
        .tab_index(0)
        .cursor_pointer()
        .when(!selected, |segment| segment.hovered_ink(p.ink))
        .focused(&focus)
}

/// The selected segment is lit from below, like every selected thing.
fn selected_segment_fill(theme: Theme) -> u32 {
    theme.palette.accent_soft
}

/// A focused segment that is not selected keeps the look of its track, as
/// an opaque fill, so focus never reads as a second selection.
fn segment_focus(theme: Theme, selected: bool) -> FocusLook {
    let p = theme.palette;
    focus_look(
        theme,
        selected.then(|| rgb(selected_segment_fill(theme))),
        p.control,
        p.ink,
    )
}

/// The track and knob of a switch. The place of the knob carries the state.
pub fn switch_track(theme: Theme, on: bool) -> Div {
    let p = theme.palette;
    div()
        .flex()
        .flex_none()
        .items_center()
        .w(rems(2.5))
        .h(rems(1.4375))
        .px(px(2.))
        .rounded_full()
        .border_1()
        .when(on, |track| {
            track
                .justify_end()
                .bg(theme.primary_fill())
                .border_color(rgb(p.accent_fill))
        })
        .when(!on, |track| {
            track
                .justify_start()
                .bg(theme.track_fill())
                .border_color(rgb(p.outline_strong))
        })
        .child(div().size(rems(1.0625)).rounded_full().bg(rgb(if on {
            p.on_accent
        } else {
            p.outline_strong
        })))
}

/// The track and knob of a switch that cannot be moved now. High contrast
/// draws it in GrayText.
pub fn switch_track_off(theme: Theme, on: bool) -> Div {
    let track = switch_track(theme, on);
    if theme.fades() {
        return track.opacity(FADED);
    }
    let dim = unavailable(theme);
    let track = switch_track(dim, on);
    if theme.system_colors {
        track
            .bg(rgb(theme.palette.canvas))
            .border_color(rgb(theme.palette.disabled))
    } else {
        track
    }
}

/// A coloured dot for a state. Pair it with a word.
pub fn dot(theme: Theme, tone: Tone) -> Div {
    div()
        .flex_none()
        .size(rems(0.5))
        .rounded_full()
        .bg(rgb(theme.palette.tone(tone)))
}

/// A small tinted badge, such as "Installed" or "In use".
pub fn chip(theme: Theme, tone: Tone, label: impl Into<SharedString>) -> Div {
    let p = theme.palette;
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::XS))
        .px(px(space::S + 1.))
        .min_h(rems(1.25))
        .rounded_full()
        .bg(theme.soft_fill(tone))
        .when(theme.contrast, |chip| {
            chip.border_1().border_color(rgb(p.tone(tone)))
        })
        .text_size(text::caption())
        .font_weight(weight::CONTROL)
        .text_color(rgb(if tone == Tone::Neutral {
            p.ink
        } else {
            p.tone(tone)
        }))
        .child(label.into())
}

/// A message attached to a surface. Use the tone for its meaning: Accent
/// for information, Success, Warning, Danger for failures, Insight for AI.
#[must_use]
pub struct Banner {
    tone: Tone,
    title: SharedString,
    body: Option<SharedString>,
    actions: Vec<AnyElement>,
    dismiss: Option<AnyElement>,
}

pub fn banner(tone: Tone, title: impl Into<SharedString>) -> Banner {
    Banner {
        tone,
        title: title.into(),
        body: None,
        actions: Vec::new(),
        dismiss: None,
    }
}

impl Banner {
    pub fn body(mut self, body: impl Into<SharedString>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn body_when(self, body: Option<impl Into<SharedString>>) -> Self {
        match body {
            Some(body) => self.body(body),
            None => self,
        }
    }

    /// A recovery action, drawn under the message.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    /// A dismiss control in the top-right corner.
    pub fn dismiss(mut self, control: impl IntoElement) -> Self {
        self.dismiss = Some(control.into_any_element());
        self
    }

    pub fn build(self, theme: Theme) -> Div {
        let p = theme.palette;
        let glyph = match self.tone {
            Tone::Neutral | Tone::Accent => Icon::Info,
            Tone::Success => Icon::Success,
            Tone::Warning => Icon::Warning,
            Tone::Danger => Icon::Error,
            Tone::Insight => Icon::Hint,
        };
        div()
            .flex()
            .items_start()
            .gap(px(space::M + 2.))
            .px(px(space::L))
            .py(px(space::M + 2.))
            .rounded(px(radius::CARD))
            // The surface stays neutral and the disc carries the tone, so a
            // warning never turns the page brown.
            .bg(theme.control_fill())
            .border_1()
            .border_color(rgb(if theme.contrast {
                p.tone(self.tone)
            } else {
                p.outline
            }))
            .text_size(text::body())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(rems(1.5))
                    .rounded_full()
                    .bg(rgb(p.tone(self.tone)))
                    .child(icon_sized(glyph, rems(1.)).text_color(rgb(p.canvas))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(space::XS))
                    .child(
                        div()
                            .text_color(rgb(p.ink))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title),
                    )
                    .when_some(self.body, |column, body| {
                        column.child(div().text_color(rgb(p.muted)).child(body))
                    })
                    .when(!self.actions.is_empty(), |column| {
                        column.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(space::M))
                                .pt(px(space::XS))
                                .children(self.actions),
                        )
                    }),
            )
            .when_some(self.dismiss, |banner, control| banner.child(control))
    }
}

/// A grouped surface: a paler pane in the panel's glass.
pub fn card(theme: Theme) -> Div {
    pane(theme)
        .flex()
        .flex_col()
        .gap(px(space::M))
        .p(px(space::L + 2.))
}

/// The bare material of a card, for layouts with their own spacing.
pub fn pane(theme: Theme) -> Div {
    div()
        .rounded(px(radius::CARD))
        .bg(theme.card_fill())
        .when(theme.contrast, |pane| {
            pane.border_1()
                .border_color(rgb(theme.palette.outline_strong))
        })
}

/// The body of a text field that lies on the page, such as the question
/// field. `focused` draws the accent edge.
pub fn field(theme: Theme, focused: bool) -> Div {
    div()
        .rounded(px(radius::SHEET))
        .bg(theme.field_fill())
        .border_1()
        .border_color(if focused {
            rgb(theme.palette.accent_fill)
        } else {
            theme.field_edge()
        })
}

/// An opaque floating surface: popovers, menus and sheets.
pub fn sheet(theme: Theme) -> Div {
    let p = theme.palette;
    div()
        .flex()
        .flex_col()
        .rounded(px(radius::SHEET))
        .bg(theme.sheet_fill())
        .border_1()
        .border_color(rgb(if theme.contrast {
            p.outline_strong
        } else {
            p.outline
        }))
        .shadow(theme.floating())
}

/// A page or sheet title.
pub fn title(theme: Theme, label: impl Into<SharedString>) -> Div {
    div()
        .text_size(text::title())
        .line_height(rems(1.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme.palette.ink))
        .child(prose(label))
}

/// A section heading inside a page or card.
pub fn heading(theme: Theme, label: impl Into<SharedString>) -> Div {
    div()
        .text_size(text::heading())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme.palette.ink))
        .child(label.into())
}

/// A small label above a group of controls.
pub fn eyebrow(theme: Theme, label: impl Into<SharedString>) -> Div {
    div()
        .text_size(text::caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme.palette.muted))
        .child(label.into())
}

/// Supporting copy under a title or control.
pub fn help(theme: Theme, copy: impl Into<SharedString>) -> Div {
    div()
        .text_size(text::body())
        .text_color(rgb(theme.palette.muted))
        .child(prose(copy))
}

/// Inline status text with a leading icon in the tone's colour, for
/// progress, success and failure next to the control that caused it.
pub fn status_line(theme: Theme, tone: Tone, copy: impl Into<SharedString>) -> Div {
    let p = theme.palette;
    let glyph = match tone {
        Tone::Neutral | Tone::Accent => Icon::Info,
        Tone::Success => Icon::Success,
        Tone::Warning => Icon::Warning,
        Tone::Danger => Icon::Error,
        Tone::Insight => Icon::Hint,
    };
    div()
        .flex()
        .items_start()
        .gap(px(space::S))
        .text_size(text::body())
        .text_color(rgb(if tone == Tone::Neutral {
            p.muted
        } else {
            p.tone(tone)
        }))
        .child(
            // The space is as tall as a line, so the icon stands in the
            // middle of the first one at every line height.
            div()
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .w(rems(0.875))
                .child(div().w_0().child("\u{a0}"))
                .child(icon_sized(glyph, rems(0.875))),
        )
        .child(div().flex_1().min_w_0().child(prose(copy)))
}

/// Work in progress next to the control that started it: a spinner and
/// muted words such as "Checking the connection…".
pub fn working_line(theme: Theme, id: impl Into<ElementId>, copy: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(space::S))
        .text_size(text::body())
        .text_color(rgb(theme.palette.muted))
        .child(spinner(theme, id))
        .child(div().flex_1().min_w_0().child(copy.into()))
}

/// A hairline divider.
pub fn divider(theme: Theme) -> Div {
    div().flex_none().h(px(1.)).w_full().bg(theme.hairline())
}

/// What is left of a progress bar. It lies on the page itself, dark or
/// light, and has to show there how far the work still goes.
fn progress_track(theme: Theme) -> u32 {
    let p = theme.palette;
    if theme.contrast {
        theme.track()
    } else {
        over(p.muted, 0.3, p.card)
    }
}

/// A determinate progress bar.
pub fn progress(theme: Theme, fraction: f32) -> Div {
    let p = theme.palette;
    let fraction = if fraction.is_finite() {
        fraction.clamp(0., 1.)
    } else {
        0.
    };
    div()
        .flex_none()
        .w_full()
        .h(rems(0.375))
        .rounded_full()
        .bg(rgb(progress_track(theme)))
        .when(theme.contrast, |track| {
            track.border_1().border_color(rgb(p.outline_strong))
        })
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded_full()
                .bg(theme.primary_fill()),
        )
}

/// An indeterminate activity indicator. It turns slowly, and holds still
/// under Reduce Motion; pair it with words that say what is happening.
pub fn spinner(theme: Theme, id: impl Into<ElementId>) -> AnyElement {
    let glyph = icon_sized(Icon::Spinner, rems(0.875)).text_color(rgb(theme.palette.accent));
    if theme.reduce_motion {
        return glyph.into_any_element();
    }
    glyph
        .with_animation(
            id,
            Animation::new(Duration::from_millis(900)).repeat(),
            |glyph, delta| glyph.with_transformation(Transformation::rotate(percentage(delta))),
        )
        .into_any_element()
}

/// An instructive empty state: what will appear here and how to get it.
pub fn empty_state(
    theme: Theme,
    glyph: Icon,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
) -> Div {
    let p = theme.palette;
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(space::S))
        .py(px(space::XXL))
        .px(px(space::XL))
        .text_center()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(rems(2.75))
                .rounded_full()
                .bg(theme.soft_fill(Tone::Accent))
                .child(icon_sized(glyph, rems(1.25)).text_color(rgb(p.accent))),
        )
        .child(heading(theme, title))
        .child(div().max_w(rems(24.)).child(help(theme, body)))
}

/// The one line a page says, such as "Ready when you are".
pub fn headline(theme: Theme, label: impl Into<SharedString>) -> Div {
    div()
        .text_size(text::headline())
        .line_height(rems(2.125))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme.palette.ink))
        .child(label.into())
}

/// One of the views of a page, such as Answer and Transcript. The selected
/// one is heavier and underlined with the light of its side of the call:
/// `Tone::Insight` for answers, `Tone::Accent` for the call itself.
pub fn tab(
    theme: Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    tone: Tone,
) -> Stateful<Div> {
    let p = theme.palette;
    let focus = focus_look(theme, None, p.control_hover, p.ink);
    let (from, to) = match tone {
        Tone::Insight => (p.insight_fill, p.insight_light),
        _ => (p.accent_fill, p.accent_light),
    };
    div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::S))
        .min_h(Size::Regular.height())
        .px(px(space::XS))
        .rounded(px(radius::SMALL))
        .text_size(text::heading())
        .text_color(rgb(if selected { p.ink } else { p.muted }))
        .when(selected, |tab| tab.font_weight(FontWeight::SEMIBOLD))
        .child(label.into())
        .when(selected, |tab| {
            tab.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(space::XS))
                    .right(px(space::XS))
                    .h(px(2.))
                    .rounded_full()
                    .bg(gpui::linear_gradient(
                        90.,
                        gpui::linear_color_stop(rgb(from), 0.),
                        gpui::linear_color_stop(rgb(to), 1.),
                    )),
            )
        })
        .tab_index(0)
        .cursor_pointer()
        .hovered_ink(p.ink)
        .focused(&focus)
}

/// How the mark stands: at rest, or following a live meeting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulse {
    /// The brand mark, and a meeting that is listening.
    Alive,
    /// Paused, starting or ending: the bars lie down to dots.
    Still,
}

/// Freely's mark: five voices around a middle one.
pub fn mark(theme: Theme, pulse: Pulse) -> Div {
    let p = theme.palette;
    let (heights, color) = match pulse {
        Pulse::Alive => ([0.3125, 0.625, 1., 0.625, 0.3125], p.accent),
        Pulse::Still => ([0.1875; 5], p.muted),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(rems(0.125))
        .h(rems(1.))
        .children(heights.map(|height| {
            div()
                .w(rems(0.15625))
                .h(rems(height))
                .rounded_full()
                .bg(rgb(color))
        }))
}

/// The row of controls that floats in the water, as the last row of a page
/// that draws a horizon. It is exactly as deep as the water, so a control in
/// it is centred between the waterline and the panel's edge. `inset` is the
/// page's bottom padding, which the row reaches through.
///
/// The gap a page leaves above this row is also the room above the waterline.
/// Pages with a voice trace keep `horizon::clearance` there instead.
pub fn footer(scale: f32, inset: f32) -> Div {
    div()
        .flex_none()
        .h(px(crate::horizon::footer_height(scale)))
        .mb(px(-inset))
        .flex()
        .items_center()
        .gap(px(space::S))
}

/// The names of the steps along a page's waterline. Place it so that its
/// foot is just above the line that [`crate::horizon::Horizon::progress`]
/// draws, across the whole width of the page.
pub fn waterline_steps(theme: Theme, labels: &[SharedString], current: usize) -> Div {
    let p = theme.palette;
    let count = labels.len();
    div()
        .flex()
        .w_full()
        .items_end()
        .children(labels.iter().enumerate().map(move |(index, label)| {
            let done = index < current;
            let active = index == current;
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(space::XXS))
                .w(relative(1. / count.max(1) as f32))
                .min_w_0()
                .text_size(text::caption())
                // The current name stands above the sun.
                .pb(px(if active { 16. } else { space::S }))
                .text_color(rgb(if active { p.ink } else { p.muted }))
                .when(active, |step| step.font_weight(FontWeight::SEMIBOLD))
                .when(done, |step| {
                    step.child(icon_sized(Icon::Check, rems(0.75)).text_color(rgb(p.accent)))
                })
                .child(div().min_w_0().truncate().child(label.clone()))
        }))
}

/// A hover tooltip in the panel's own style. Build it with
/// `.tooltip(kit::tooltip(theme, "Copy answer"))`.
pub fn tooltip(
    theme: Theme,
    copy: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let copy = copy.into();
    move |_, cx| {
        let copy = copy.clone();
        cx.new(|_| Tooltip { theme, copy }).into()
    }
}

struct Tooltip {
    theme: Theme,
    copy: SharedString,
}

/// The width of a tooltip whose longest line is `line` points wide in a
/// window that is `window` points wide.
fn tooltip_width(line: f32, rem: f32, window: f32) -> f32 {
    let edges = 2. * (space::M + 2. + 1.);
    (line.ceil() + edges)
        .min(22.5 * rem)
        .min(window - 2. * space::S)
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let line = self
            .copy
            .lines()
            .map(|line| words_width(line.to_owned().into(), text::body(), window))
            .fold(0., f32::max);
        let width = tooltip_width(
            line,
            window.rem_size().into(),
            window.viewport_size().width.into(),
        );
        // GPUI asks a tooltip for its least size. Without a width of its own
        // the text would wrap in a box that is one line high.
        sheet(self.theme)
            .w(px(width))
            .px(px(space::M + 2.))
            .py(px(space::S))
            .text_size(text::body())
            .text_color(rgb(p.ink))
            .child(self.copy.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::contrast;

    fn themes() -> [Theme; 4] {
        [
            Theme::new(true, false, 0.76, false, false),
            Theme::new(false, false, 0.85, false, true),
            Theme::new(true, true, 1., false, false),
            Theme::system_contrast(
                crate::theme::Palette::system(0x000000, 0xffffff, 0x1aebff, 0x000000),
                true,
            ),
        ]
    }

    #[test]
    fn a_tooltip_is_as_wide_as_its_line_and_wraps_a_long_one() {
        // A short one is no wider than its words.
        assert_eq!(tooltip_width(80.2, 16., 720.), 103.);
        // A long one takes two lines, also at twice the text size, and never
        // more than the window has.
        assert_eq!(tooltip_width(600., 16., 720.), 360.);
        assert_eq!(tooltip_width(600., 32., 720.), 622.);
        assert_eq!(tooltip_width(900., 32., 520.), 508.);
    }

    #[test]
    fn a_button_keeps_its_words_in_the_middle_in_every_state() {
        let theme = Theme::new(true, false, 0.76, false, false);
        let mut button = button("probe", "Start meeting").build(theme);
        let hovered = button.words().on(StyleRefinement::default());
        assert_eq!(
            hovered.text.and_then(|text| text.text_align),
            Some(gpui::TextAlign::Center)
        );
    }

    #[test]
    fn the_track_of_a_segmented_control_shows_on_a_light_page() {
        use crate::horizon::{lit, Phase};
        let theme = Theme::new(false, false, 0.85, false, false);
        let track = segment_track(theme);
        for height in [60., 120., 300.] {
            let page = lit(&theme, Phase::Calm, height, theme.palette.canvas);
            let shown = contrast(track, page);
            assert!(shown >= 1.15, "{shown} at {height}");
        }
        assert!(contrast(theme.palette.muted, track) >= 4.5);
    }

    #[test]
    fn a_progress_bar_shows_what_is_done_and_what_is_left() {
        use crate::horizon::{lit, Phase};
        for theme in [
            Theme::new(true, false, 0.76, false, false),
            Theme::new(false, false, 0.85, false, false),
        ] {
            let track = progress_track(theme);
            for height in [60., 120., 300.] {
                let page = lit(&theme, Phase::Calm, height, theme.palette.canvas);
                let shown = contrast(track, page);
                assert!(shown >= 1.35, "{shown} at {height}, dark {}", theme.dark);
            }
            let done = contrast(theme.palette.accent, track);
            assert!(done >= 3., "{done}, dark {}", theme.dark);
        }
    }

    #[test]
    fn a_state_that_changes_the_ink_keeps_the_size_of_the_words() {
        let theme = Theme::new(true, false, 0.76, false, false);
        let mut control = div().text_size(text::body()).font_weight(weight::CONTROL);
        let words = control.words();
        let rest = control.style().text.clone().unwrap();
        let hovered = words
            .on(StyleRefinement::default())
            .text_color(rgb(0xffffff));
        let focused = focus_look(theme, None, theme.palette.control_hover, 0xffffff)
            .apply(words.on(StyleRefinement::default()));
        for state in [hovered, focused] {
            let text = state.text.unwrap();
            assert_eq!(text.color, Some(rgb(0xffffff).into()));
            assert_eq!(text.font_size, rest.font_size);
            assert_eq!(text.font_weight, rest.font_weight);
        }
        // A state that says nothing about text leaves it alone.
        let plain = div().words().on(StyleRefinement::default());
        assert!(plain.text.is_none());
    }

    #[test]
    fn an_unavailable_button_is_opaque_where_the_page_is_painted() {
        let painted = Theme::new(false, false, 0.76, false, false);
        let p = painted.palette;
        for role in [Role::Primary, Role::Secondary, Role::Insight] {
            let paint = button("probe", "Start")
                .role(role)
                .disabled(true)
                .paint(painted);
            assert!(
                paint.fill == Some(rgb(painted.faint(p.control)).into()),
                "{role:?}"
            );
            assert_eq!(paint.ink, painted.faint(p.disabled), "{role:?}");
        }
        let quiet = icon_button("probe", Icon::Hide).disabled(true);
        assert!(quiet.paint(painted).fill.is_none());
        let glass = painted.on_native_glass();
        assert_eq!(quiet.paint(glass).ink, p.disabled);
    }

    #[test]
    fn border_tint_gives_fill_less_elements_a_clear_fill_in_the_border_colour() {
        let border: Hsla = rgb(0x2f6b5e).into();
        let mut outlined = div().border_1().border_tint(border);
        let Some(gpui::Fill::Color(fill)) = outlined.style().background.clone() else {
            panic!("a fill-less border needs a clear fill");
        };
        assert!(fill == gpui::Background::from(Hsla { a: 0.0, ..border }));
        assert_eq!(outlined.style().border_color, Some(border));

        let card: Hsla = rgb(0x12161c).into();
        let mut filled = div().bg(card).border_1().border_tint(border);
        let Some(gpui::Fill::Color(fill)) = filled.style().background.clone() else {
            panic!("an existing fill must stay");
        };
        assert!(fill == gpui::Background::from(card));
    }

    fn hex(color: Rgba) -> u32 {
        [color.r, color.g, color.b]
            .into_iter()
            .fold(0, |hex, channel| hex << 8 | (channel * 255.).round() as u32)
    }

    /// Every appearance a control can be focused in, including light high
    /// contrast and both translucent backdrops.
    fn focus_themes() -> Vec<Theme> {
        let mut themes = themes().to_vec();
        themes.push(Theme::new(false, true, 1., false, false));
        themes.push(Theme::new(false, false, 0.76, false, false));
        themes
    }

    #[test]
    fn focus_adds_an_opaque_fill_only_where_the_control_has_none() {
        for theme in focus_themes() {
            let p = theme.palette;
            let solid = focus_look(theme, Some(rgb(p.control)), p.control_hover, p.ink);
            assert_eq!((solid.fill(), solid.ink()), (None, None));
            for resting in [None, Some(theme.alpha(p.card, 0.48))] {
                let look = focus_look(theme, resting, p.control_hover, p.ink);
                let expected = if theme.system_colors {
                    (p.accent_fill, p.on_accent)
                } else {
                    (p.control_hover, p.ink)
                };
                assert_eq!(
                    (look.fill(), look.ink()),
                    (Some(expected.0), Some(expected.1))
                );
                let style = look.apply(StyleRefinement::default());
                assert_eq!(style.box_shadow, Some(focus_ring(theme)));
                assert!(
                    style.background == Some(gpui::Fill::from(rgb(expected.0))),
                    "the ring needs an opaque fill under it"
                );
            }
            let style = solid.apply(StyleRefinement::default());
            assert_eq!(style.box_shadow, Some(focus_ring(theme)));
            assert!(
                style.background.is_none(),
                "a filled control keeps its look"
            );
            // Only system colours recolour the theme's ring.
            assert_eq!(
                focus_ring(theme) == theme.focus_ring(),
                !theme.system_colors
            );
        }
    }

    #[test]
    fn focus_stays_visible_on_controls_already_drawn_in_highlight() {
        // Windows contrast themes: black, white, and one whose Highlight is
        // close to its text.
        for (background, text, highlight, highlight_text) in [
            (0x000000, 0xffffff, 0x1aebff, 0x000000),
            (0xffffff, 0x000000, 0x37006e, 0xffffff),
            (0x2d3236, 0xffffff, 0xabcfff, 0x212d3b),
        ] {
            let palette =
                crate::theme::Palette::system(background, text, highlight, highlight_text);
            let theme = Theme::system_contrast(palette, false);
            let ring = |look: &FocusLook| look.ring[0].color;
            // (control, a colour it shows at rest, its focus look)
            let mut controls = vec![
                (
                    "selected segment",
                    palette.accent_fill,
                    segment_focus(theme, true),
                ),
                (
                    "selected row",
                    palette.accent_fill,
                    choice_row_focus(theme, true),
                ),
            ];
            for (name, role) in [
                ("primary", Role::Primary),
                ("destructive", Role::Destructive),
            ] {
                let button = button("probe", "Start").role(role);
                let fill = button.paint(theme).fill.unwrap();
                assert!(fill == Background::from(rgb(highlight)), "{name}");
                controls.push((name, highlight, button.focus_look(theme)));
            }
            let pressed = icon_button("probe", Icon::Hide).pressed(true);
            let fill = palette.accent_soft;
            assert!(pressed.paint(theme).fill == Some(rgb(fill).into()));
            assert_eq!(pressed.paint(theme).border, Some(highlight));
            controls.push(("pressed", fill, pressed.focus_look(theme)));
            for (name, resting, look) in controls {
                assert_eq!(ring(&look), Hsla::from(rgb(text)), "{name}");
                assert_ne!(ring(&look), Hsla::from(rgb(resting)), "{name}");
                assert_eq!(look.ring[0].spread_radius, px(2.));
            }
            // The ring shows against the window around the control.
            assert!(crate::theme::contrast(text, background) >= 7.);
        }
    }

    #[test]
    fn a_keycap_outline_follows_the_focus_fill_under_system_colours() {
        for theme in focus_themes() {
            let p = theme.palette;
            if !theme.system_colors {
                assert_eq!(
                    keycap_colors(theme, None).map(|(ink, _)| ink),
                    Some(p.muted),
                    "a keycap keeps its own colours"
                );
                assert_eq!(
                    keycap_colors(theme, Some(p.on_accent)),
                    Some((p.on_accent, theme.alpha(p.on_accent, 0.45)))
                );
                continue;
            }
            // Keys and outline inherit one colour, so whatever a control
            // makes of its text on focus or hover reaches both.
            assert_eq!(keycap_colors(theme, None), None);
            assert_eq!(keycap_colors(theme, Some(p.on_accent)), None);
            for role in [Role::Quiet, Role::DestructiveQuiet] {
                let button = button("probe", "Hint").role(role);
                let paint = button.paint(theme);
                let look = button.focus_look(theme);
                assert_eq!(look.fill(), Some(p.accent_fill), "{role:?}");
                assert_eq!(look.ink(), Some(p.on_accent), "{role:?}");
                assert_eq!(paint.hover_ink, p.on_accent, "{role:?}");
            }
        }
    }

    #[test]
    fn every_focusable_kit_control_keeps_an_opaque_fill_and_readable_words_under_its_ring() {
        for theme in focus_themes() {
            let p = theme.palette;
            let minimum = if theme.contrast { 7. } else { 4.5 };
            // (control, resting fill, resting ink, focus look)
            let mut controls: Vec<(String, Option<Rgba>, u32, FocusLook)> = Vec::new();
            for role in [
                Role::Primary,
                Role::Secondary,
                Role::Quiet,
                Role::Destructive,
                Role::DestructiveQuiet,
                Role::Insight,
                Role::InsightPrimary,
            ] {
                for pressed in [false, true] {
                    let button = icon_button("probe", Icon::Hide).role(role).pressed(pressed);
                    let paint = button.paint(theme);
                    // A filled control keeps its gradient under the ring.
                    // This is the end with less contrast.
                    let end = match role {
                        Role::Primary => p.accent_fill,
                        Role::Destructive => p.danger_fill,
                        Role::InsightPrimary => p.insight_fill,
                        Role::Quiet => p.accent_soft,
                        _ => p.control,
                    };
                    controls.push((
                        format!("{role:?} pressed {pressed}"),
                        paint.fill.map(|_| rgb(end)),
                        paint.ink,
                        button.focus_look(theme),
                    ));
                }
            }
            for selected in [false, true] {
                // The words of an unselected segment turn to ink on focus.
                controls.push((
                    format!("segment selected {selected}"),
                    selected.then(|| rgb(selected_segment_fill(theme))),
                    if selected { p.ink } else { p.muted },
                    segment_focus(theme, selected),
                ));
                controls.push((
                    format!("choice row selected {selected}"),
                    choice_row_fill(theme, selected),
                    p.ink,
                    choice_row_focus(theme, selected),
                ));
            }
            for (name, resting, ink, look) in controls {
                let fill = match look.fill() {
                    Some(fill) => fill,
                    None => {
                        let resting = resting.unwrap_or_else(|| panic!("{name}: no fill"));
                        assert!(resting.a >= 1., "{name}: the ring shows through");
                        hex(resting)
                    }
                };
                let ink = look.ink().unwrap_or(ink);
                let ratio = crate::theme::contrast(ink, fill);
                assert!(ratio >= minimum, "{name}: focused words are {ratio:.2}:1");
                if look.fill().is_some() && !theme.system_colors {
                    // Details and chevrons stay muted on the focus fill.
                    let ratio = crate::theme::contrast(p.muted, fill);
                    assert!(ratio >= minimum, "{name}: focused detail is {ratio:.2}:1");
                }
            }
            // Focus never reads as a second selected segment.
            if !theme.system_colors {
                assert_ne!(
                    segment_focus(theme, false).fill(),
                    Some(selected_segment_fill(theme))
                );
            }
        }
    }

    #[test]
    fn every_role_and_state_builds_in_every_theme() {
        for theme in themes() {
            for role in [
                Role::Primary,
                Role::Secondary,
                Role::Quiet,
                Role::Destructive,
                Role::DestructiveQuiet,
                Role::Insight,
                Role::InsightPrimary,
            ] {
                for disabled in [false, true] {
                    let _ = button("probe", "Start meeting")
                        .role(role)
                        .size(Size::Large)
                        .icon(Icon::Play)
                        .shortcut("⌘↩")
                        .disabled(disabled)
                        .build(theme)
                        .relative()
                        .on_click(|_, _, _| {});
                }
            }
            let _ = icon_button("hide", Icon::Hide).pressed(true).build(theme);
            for mark in [Mark::Radio, Mark::Check, Mark::Disclosure] {
                let _ = disclosure(choice_row(theme, "row", mark, true, false), theme);
            }
            let _ = segmented(theme).child(segment(theme, "a", "Answer", true));
            for disabled in [false, true] {
                let _ = segment_state(theme, "b", "Transcript", false, disabled);
                let _ = choice_row(theme, "choice", Mark::Radio, false, disabled);
            }
            let _ = button("long", "Summary · last 5 minutes")
                .truncate()
                .build(theme);
            let _ = working_line(theme, "work", "Checking the connection…");
            let _ = banner(Tone::Danger, "Microphone unavailable")
                .body("Allow access in System Settings.")
                .action(button("retry", "Retry").build(theme))
                .build(theme);
            let _ = spinner(theme, "spin");
            let _ = mark(theme, Pulse::Still);
            let _ = tab(theme, "tab", "Answer", true, Tone::Insight);
            let _ = field(theme, true);
            let _ = waterline_steps(theme, &["Audio".into(), "Speech".into()], 1);
            let _ = progress(theme, f32::NAN);
            let _ = empty_state(theme, Icon::Hint, "No answer yet", "Press Hint.");
        }
    }
}
