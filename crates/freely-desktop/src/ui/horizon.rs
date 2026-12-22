//! The horizon: a waterline across the foot of every page, and the one place
//! where Freely shows what the call is doing.
//!
//! The two voices run along it, a second to a bar. The other side rises above
//! the water and you ripple below it, and the right edge is now. The sun
//! comes up while an answer is being written and stays up for as long as that
//! answer is on screen. When the meeting is paused the light leaves.
//!
//! The picture never carries a state alone: the header names it in words, and
//! notices say what went wrong. It has no accessibility node of its own.
//!
//! On the Mac AppKit draws the broad light behind GPUI's view, because GPUI
//! cannot stack see-through layers (see [`crate::backdrop`]). Elsewhere GPUI
//! paints the whole backdrop here in bands that never overlap, so a page
//! that draws a horizon must leave its root unfilled.
use crate::theme::{motion, Scene, Theme};
use gpui::{
    canvas, div, ease_out_quint, fill, linear_color_stop, linear_gradient, point, prelude::*, px,
    rgb, size, Animation, AnimationExt, AnyElement, Background, Bounds, BoxShadow, ContentMask,
    Corners, Pixels, Rgba, Window,
};
use std::collections::VecDeque;
use std::time::Duration;

/// How far the calm light and the violet reach above the water, in points.
pub const SKY: f32 = 220.;
/// How far the coral reaches above the water, in points.
pub const DAWN: f32 = 100.;
/// How far the apricot of first light reaches above the water, in points.
pub const FIRST_LIGHT: f32 = 28.;
/// The sun's distance from the panel's right edge, in points.
const SUN_RIGHT: f32 = 208.;
/// The sun's radius in a meeting and on the pages before one.
const SUN: f32 = 21.;
const SUN_LARGE: f32 = 46.;
const SUN_WELCOME: f32 = 58.;
/// One second of the call: the distance between bars and a bar's width.
const PITCH: f32 = 5.;
const BAR: f32 = 2.5;
/// The tallest bar above and below the waterline, in points at 100% text.
const RISE: f32 = 17.;
const RIPPLE: f32 = 11.;

/// The height of the water, and so of the footer that floats in it, for the
/// text scale `scale` (1 is 100%). The controls grow with the text and the
/// room around them does not.
pub fn footer_height(scale: f32) -> f32 {
    40. * scale + 26.
}

/// The water under the compact strip.
pub fn strip_height(scale: f32) -> f32 {
    14. * scale + 8.
}

/// How much deeper than its footer the water is on Welcome, so the picture
/// has a reflection above the controls.
pub const WELCOME_WATER: f32 = 64.;

/// The room a page keeps clear above the waterline for the other side's
/// voice, in points.
pub fn clearance(scale: f32) -> f32 {
    RISE * voice_scale(scale) + 5.
}

fn voice_scale(scale: f32) -> f32 {
    scale.clamp(1., 1.4)
}

/// What the landscape is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Calm mint light: setting up, or listening with no answer on screen.
    #[default]
    Calm,
    /// The sun waits at the waterline: everything is ready to start.
    Ready,
    /// An answer is being written.
    Rising,
    /// An answer is on screen.
    Up,
    /// Paused, ending or stopped: the light leaves.
    Dark,
}

/// How strongly each part of the light shows, from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Daylight {
    pub sky: f32,
    /// The violet, the coral and the apricot together.
    pub warm: f32,
    pub water: f32,
}

impl Phase {
    pub fn daylight(self) -> Daylight {
        let (sky, warm, water) = match self {
            Phase::Calm => (1., 0., 1.),
            // Mint light over coral turns grey, so the waiting sun has most
            // of the sky.
            Phase::Ready => (0.25, 0.6, 1.),
            Phase::Rising => (0.3, 0.72, 1.),
            Phase::Up => (0.12, 0.86, 1.),
            Phase::Dark => (0.4, 0., 0.6),
        };
        Daylight { sky, warm, water }
    }

    fn sun(self) -> bool {
        matches!(self, Phase::Ready | Phase::Rising | Phase::Up)
    }

    /// How far the sun's centre sits below the waterline, in radii.
    fn depth(self) -> f32 {
        match self {
            Phase::Up => 0.,
            Phase::Rising => 0.45,
            Phase::Ready => 0.72,
            Phase::Calm | Phase::Dark => 1.25,
        }
    }
}

/// One second of the call: how loud each side was, from 0 to 4, on the scale
/// of [`crate::kit::meter`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Second {
    pub you: u8,
    pub others: u8,
}

/// Who spoke when, for the waterline and for the picture of the whole call.
/// It keeps levels only, never sound or words, and a new meeting starts a
/// new trace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trace {
    seconds: VecDeque<Second>,
    latest: u64,
    answers: Vec<u64>,
}

/// One stretch of the call in [`Trace::shape`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stretch {
    /// How present each side was, from 0 to 1.
    pub you: f32,
    pub others: f32,
    /// An answer arrived during this stretch.
    pub answered: bool,
}

impl Trace {
    /// Six hours, at two bytes a second.
    pub const CAPACITY: usize = 6 * 60 * 60;
    /// The widest panel shows about this many seconds.
    const VISIBLE: usize = 480;

    /// Notes the levels heard during a second of the meeting clock. Several
    /// notes in one second keep the loudest. Returns whether the picture
    /// changed.
    pub fn record(&mut self, second: u64, heard: Second) -> bool {
        if second < self.latest {
            self.clear();
        }
        if self.seconds.is_empty() {
            self.latest = second;
            self.seconds.push_back(heard);
            return true;
        }
        let gap = second - self.latest;
        if gap > 0 {
            // A second nobody reported was silent.
            for _ in 1..gap.min(Self::CAPACITY as u64) {
                self.seconds.push_back(Second::default());
            }
            self.seconds.push_back(heard);
            while self.seconds.len() > Self::CAPACITY {
                self.seconds.pop_front();
            }
            self.latest = second;
            return true;
        }
        let Some(now) = self.seconds.back_mut() else {
            return false;
        };
        let louder = Second {
            you: now.you.max(heard.you),
            others: now.others.max(heard.others),
        };
        let changed = louder != *now;
        *now = louder;
        changed
    }

    /// Notes that an answer arrived at a second of the meeting clock.
    pub fn answered(&mut self, second: u64) {
        if self.answers.last() != Some(&second) {
            self.answers.push(second);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.seconds.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The whole call in at most `stretches` equal parts, oldest first. A
    /// short call has fewer parts, so no part is shorter than a second.
    pub fn shape(&self, stretches: usize) -> Vec<Stretch> {
        let heard = self.seconds.len();
        let parts = stretches.min(heard);
        let first = (self.latest + 1).saturating_sub(heard as u64);
        (0..parts)
            .map(|part| {
                let (from, to) = (part * heard / parts, (part + 1) * heard / parts);
                let mean = |side: fn(&Second) -> u8| {
                    let sum: u32 = self
                        .seconds
                        .range(from..to)
                        .map(|second| u32::from(side(second).min(4)))
                        .sum();
                    sum as f32 / (4 * (to - from)) as f32
                };
                let clock = first + from as u64..first + to as u64;
                Stretch {
                    you: mean(|second| second.you),
                    others: mean(|second| second.others),
                    answered: self.answers.iter().any(|second| clock.contains(second)),
                }
            })
            .collect()
    }

    /// The newest seconds first, each with its place on the meeting clock.
    fn newest(&self) -> Vec<(u64, Second)> {
        self.seconds
            .iter()
            .rev()
            .take(Self::VISIBLE)
            .enumerate()
            .map(|(age, second)| (self.latest.saturating_sub(age as u64), *second))
            .collect()
    }
}

/// The height of a voice bar as a share of the tallest one. Levels are
/// coarse, so each second gets a grain of its own that it keeps as it moves.
fn voice(level: u8, second: u64) -> f32 {
    let level = match level {
        0 => return 0.,
        1 => 0.12,
        2 => 0.44,
        3 => 0.72,
        _ => 0.96,
    };
    let grain = second.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56;
    level * (0.62 + 0.38 * grain as f32 / 255.)
}

/// A page's horizon. Draw it as the first child of the page's root, which
/// must be `relative` and as large as the window.
#[derive(Clone, Debug)]
#[must_use]
pub struct Horizon {
    phase: Phase,
    water: f32,
    scale: f32,
    /// The newest seconds first.
    trace: Vec<(u64, Second)>,
    large_sun: bool,
    /// The call is over, and its voices lie down.
    over: bool,
    welcome: bool,
    progress: Option<(usize, usize)>,
}

/// A horizon `water` points above the foot of the page: [`footer_height`] or
/// [`strip_height`].
pub fn horizon(phase: Phase, water: f32, scale: f32) -> Horizon {
    Horizon {
        phase,
        water,
        scale,
        trace: Vec::new(),
        large_sun: phase == Phase::Ready,
        over: false,
        welcome: false,
        progress: None,
    }
}

impl Horizon {
    /// Draws the voices of the call along the waterline.
    pub fn trace(mut self, trace: &Trace) -> Self {
        self.trace = trace.newest();
        self
    }

    /// The last voices of a call that has ended. They lie down as dots once,
    /// which is what silence looks like.
    pub fn over(mut self, trace: &Trace) -> Self {
        self.over = true;
        self.trace(trace)
    }

    /// Welcome: the picture of the app itself, a range of voices around the
    /// rising sun and its reflection. Give the page deep water, such as
    /// [`WELCOME_WATER`], and keep words and controls off the picture.
    pub fn welcome(mut self) -> Self {
        self.welcome = true;
        self
    }

    /// Setup: the sun travels along the waterline, one step at a time. Draw
    /// the names of the steps with [`steps`].
    pub fn progress(mut self, step: usize, count: usize) -> Self {
        self.progress = Some((step, count));
        self
    }

    pub fn build(self, theme: Theme) -> AnyElement {
        // The sun lifts once when an answer begins and settles when it is
        // done. Nothing moves in between, so the picture costs no frames.
        let moves = self.phase.sun() && self.progress.is_none() && !theme.reduce_motion;
        let from = match self.phase {
            Phase::Up => Phase::Rising.depth(),
            _ => 1.25,
        };
        let to = if self.welcome {
            0.2
        } else {
            self.phase.depth()
        };
        let (phase, over) = (self.phase, self.over);
        let layer = move |depth: f32, loud: f32| {
            let look = self.clone();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| look.paint(theme, depth, loud, bounds, window),
            )
            .size_full()
        };
        let page = div().absolute().inset_0();
        if over && !theme.reduce_motion {
            return page
                .with_animation(
                    "voices-lie-down",
                    Animation::new(Duration::from_millis(motion::DAWN))
                        .with_easing(ease_out_quint()),
                    move |page, delta| page.child(layer(to, 1. - delta)),
                )
                .into_any_element();
        }
        if !moves {
            let loud = if over { 0. } else { 1. };
            return page.child(layer(to, loud)).into_any_element();
        }
        page.with_animation(
            ("horizon", phase as usize),
            Animation::new(Duration::from_millis(motion::DAWN)).with_easing(ease_out_quint()),
            move |page, delta| page.child(layer(from + (to - from) * delta, 1.)),
        )
        .into_any_element()
    }

    /// `depth` is how far the sun is under the line, and `loud` how much of
    /// their height the voices have.
    fn paint(
        &self,
        theme: Theme,
        depth: f32,
        loud: f32,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let scene = theme.scene();
        let line = bounds.bottom() - px(self.water);
        if !theme.backdrop.native {
            for (band, background) in bands(theme, self.phase, bounds, line) {
                window.paint_quad(fill(band, background));
            }
        }
        let sun = self.sun(bounds, line, depth);
        if let Some(sun) = &sun {
            sun.paint(theme, scene, line, self.phase, bounds, window);
        }
        if let Some(sun) = sun.as_ref().filter(|_| self.welcome) {
            paint_range(theme, scene, line, self.water, sun, bounds, window);
        }
        self.paint_line(theme, scene, line, sun.as_ref(), bounds, window);
        self.paint_trace(theme, loud, line, sun.as_ref(), bounds, window);
    }

    fn sun(&self, bounds: Bounds<Pixels>, line: Pixels, depth: f32) -> Option<Sun> {
        if let Some((step, count)) = self.progress {
            let radius = px(11.);
            return Some(Sun {
                center: point(
                    bounds.left() + bounds.size.width * step_place(step, count),
                    line,
                ),
                radius,
                large: false,
            });
        }
        self.phase.sun().then(|| {
            let radius = px(if self.welcome {
                SUN_WELCOME
            } else if self.large_sun {
                SUN_LARGE
            } else {
                SUN
            });
            let right = if self.welcome {
                bounds.size.width * 0.32
            } else {
                px(SUN_RIGHT).min(bounds.size.width * 0.4)
            };
            Sun {
                center: point(bounds.right() - right, line + radius * depth),
                radius,
                large: self.large_sun,
            }
        })
    }

    fn paint_line(
        &self,
        theme: Theme,
        scene: &Scene,
        line: Pixels,
        sun: Option<&Sun>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let rule = |left: Pixels, right: Pixels, thickness: f32| {
            Bounds::from_corners(point(left, line), point(right, line + px(thickness)))
        };
        if theme.contrast {
            let color = rgb(theme.palette.outline);
            window.paint_quad(fill(rule(bounds.left(), bounds.right(), 1.), color));
            return;
        }
        let rest = if self.phase == Phase::Dark { 0.7 } else { 1. };
        let resting = scene.line.at(rest).rgba();
        if let (Some(sun), Some(_)) = (sun, self.progress) {
            let done = linear_gradient(
                90.,
                linear_color_stop(resting, 0.),
                linear_color_stop(rgb(scene.line_sun), 1.),
            );
            // The way so far ends where the sun begins, so that the sun sits
            // on one unbroken line.
            let shore = (sun.center.x - sun.radius).max(bounds.left());
            let under = linear_gradient(
                90.,
                linear_color_stop(rgb(scene.line_sun), 0.),
                linear_color_stop(resting, 1.),
            );
            let far = (sun.center.x + sun.radius).min(bounds.right());
            window.paint_quad(fill(rule(bounds.left(), shore, 2.), done));
            window.paint_quad(fill(rule(shore, far, 1.), under));
            window.paint_quad(fill(rule(far, bounds.right(), 1.), resting));
            return;
        }
        if self.phase == Phase::Dark {
            window.paint_quad(fill(rule(bounds.left(), bounds.right(), 1.), resting));
            return;
        }
        // Light gathers around the sun, or around the middle of a calm sea.
        let (center, reach, color) = match sun {
            Some(sun) => (sun.center.x, px(190.), scene.line_sun),
            None => (bounds.center().x, bounds.size.width * 0.42, scene.line_lit),
        };
        let left = (center - reach).max(bounds.left());
        let right = (center + reach).min(bounds.right());
        let bright = rgb(color);
        window.paint_quad(fill(rule(bounds.left(), left, 1.), resting));
        window.paint_quad(fill(rule(right, bounds.right(), 1.), resting));
        for (from, to, start, end) in [
            (left, center, resting, bright),
            (center, right, bright, resting),
        ] {
            let light = linear_gradient(
                90.,
                linear_color_stop(start, 0.),
                linear_color_stop(end, 1.),
            );
            window.paint_quad(fill(rule(from, to, 1.), light));
        }
    }

    fn paint_trace(
        &self,
        theme: Theme,
        loud: f32,
        line: Pixels,
        sun: Option<&Sun>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let grow = voice_scale(self.scale);
        let width = f32::from(bounds.size.width);
        let dim = if self.phase == Phase::Dark { 0.45 } else { 1. };
        let (you, others) = if theme.contrast {
            (theme.palette.accent, theme.palette.ink)
        } else {
            let scene = theme.scene();
            (scene.you, scene.others)
        };
        for (age, &(clock, second)) in self.trace.iter().enumerate() {
            let right = width - 6. - age as f32 * PITCH * grow;
            let left = right - BAR * grow;
            if left < 2. {
                break;
            }
            // Nothing crosses the sun or its light on the water.
            let middle = bounds.left() + px((left + right) / 2.);
            if sun.is_some_and(|sun| (middle - sun.center.x).abs() < sun.radius + px(3.)) {
                continue;
            }
            // Older seconds recede. High contrast keeps them all.
            let strength = if theme.contrast {
                1.
            } else {
                dim * (0.32 + 0.68 * right / width) * (left / 36.).min(1.)
            };
            for (level, tall, color, above) in [
                (second.others, RISE, others, true),
                (second.you, RIPPLE, you, false),
            ] {
                let height = voice(level, clock) * tall * grow;
                if height <= 0. {
                    continue;
                }
                let height = (height * loud).max(1.5);
                let top = if above {
                    line - px(1. + height)
                } else {
                    line + px(2.)
                };
                let bar = Bounds::new(
                    point(bounds.left() + px(left), top),
                    size(px(BAR * grow), px(height)),
                );
                let radius = px((BAR * grow / 2.).min(height / 2.));
                window.paint_quad(
                    fill(bar, theme.alpha(color, strength)).corner_radii(Corners::all(radius)),
                );
            }
        }
    }
}

/// The brand picture: voices like a mountain range on both sides of the sun,
/// with a shorter reflection.
fn paint_range(
    theme: Theme,
    scene: &Scene,
    line: Pixels,
    water: f32,
    sun: &Sun,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    const STEP: f32 = 9.;
    const WIDE: f32 = 4.5;
    let width = f32::from(bounds.size.width);
    let tall = (f32::from(line - bounds.top()) * 0.24).min(92.);
    let deep = (water - footer_height(1.)).clamp(0., WELCOME_WATER) * 0.62;
    let center = f32::from(sun.center.x - bounds.left());
    let clear = f32::from(sun.radius) + 12.;
    let count = (width / STEP) as usize;
    let start = (width - (count as f32 - 1.) * STEP) / 2.;
    for index in 0..count {
        let x = start + index as f32 * STEP;
        let away = (x - center).abs();
        if away < clear {
            continue;
        }
        let share = range(x / width, index as u64) * ((away - clear) / 90.).clamp(0.12, 1.);
        let bar = |top: Pixels, height: f32| {
            Bounds::new(
                point(bounds.left() + px(x - WIDE / 2.), top),
                size(px(WIDE), px(height)),
            )
        };
        let fade = |from: u32, a: f32, to: u32, b: f32| {
            linear_gradient(
                180.,
                linear_color_stop(theme.alpha(from, a), 0.),
                linear_color_stop(theme.alpha(to, b), 1.),
            )
        };
        let height = (tall * share).max(4.);
        let (rise, sink): (Background, Background) = if theme.contrast {
            let ink = rgb(theme.palette.accent);
            (ink.into(), ink.into())
        } else {
            (
                fade(scene.others, 0.92, scene.you, 0.72),
                fade(scene.you, 0.34, scene.you, 0.),
            )
        };
        let round = Corners::all(px(WIDE / 2.));
        window.paint_quad(fill(bar(line - px(1. + height), height), rise).corner_radii(round));
        if deep > 0. && !theme.contrast {
            let height = (deep * share).max(3.);
            window.paint_quad(fill(bar(line + px(3.), height), sink).corner_radii(round));
        }
    }
}

/// The outline of the brand's range: two peaks beside a valley, with a grain.
fn range(place: f32, index: u64) -> f32 {
    let peak = |at: f32, wide: f32| (-((place - at) / wide).powi(2)).exp();
    let outline = 0.16 + 0.78 * peak(0.2, 0.13) + 0.5 * peak(0.42, 0.09) + 0.62 * peak(0.93, 0.1);
    let grain = index.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56;
    (outline * (0.6 + 0.4 * grain as f32 / 255.)).min(1.)
}

/// The picture of a whole call, for the question that ends it: who spoke
/// when, from the start at the left to now at the right, with a sun for every
/// answer. It is `height` points tall and as wide as its parent. Say the same
/// in words next to it.
pub fn call(theme: Theme, trace: &Trace, height: f32) -> AnyElement {
    let trace = trace.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scene = theme.scene();
            let width = f32::from(bounds.size.width);
            let line = bounds.top() + px(height * 0.62);
            let rule = if theme.contrast {
                rgb(theme.palette.outline)
            } else {
                scene.line.rgba()
            };
            window.paint_quad(fill(
                Bounds::new(point(bounds.left(), line), size(bounds.size.width, px(1.))),
                rule,
            ));
            let stretches = trace.shape((width / PITCH) as usize);
            let count = stretches.len().max(1) as f32;
            let (you, others) = if theme.contrast {
                (theme.palette.accent, theme.palette.ink)
            } else {
                (scene.you, scene.others)
            };
            for (index, stretch) in stretches.iter().enumerate() {
                let x = bounds.left() + px((index as f32 + 0.5) * width / count);
                for (share, reach, color, above) in [
                    (stretch.others, height * 0.44, others, true),
                    (stretch.you, height * 0.3, you, false),
                ] {
                    if share <= 0. {
                        continue;
                    }
                    let tall = (share * reach).max(2.);
                    let top = if above {
                        line - px(1. + tall)
                    } else {
                        line + px(2.)
                    };
                    let bar = Bounds::new(point(x - px(BAR / 2.), top), size(px(BAR), px(tall)));
                    window
                        .paint_quad(fill(bar, theme.alpha(color, 0.9)).corner_radii(px(BAR / 2.)));
                }
                if stretch.answered {
                    let sun = Bounds::new(
                        point(x - px(3.5), line - px(height * 0.44 + 9.)),
                        size(px(7.), px(7.)),
                    );
                    window.paint_quad(
                        fill(sun, rgb(theme.palette.insight_fill)).corner_radii(px(3.5)),
                    );
                }
            }
        },
    )
    .w_full()
    .h(px(height))
    .into_any_element()
}

struct Sun {
    center: gpui::Point<Pixels>,
    radius: Pixels,
    large: bool,
}

impl Sun {
    fn paint(
        &self,
        theme: Theme,
        scene: &Scene,
        line: Pixels,
        phase: Phase,
        page: Bounds<Pixels>,
        window: &mut Window,
    ) {
        let disc = Bounds::new(
            point(self.center.x - self.radius, self.center.y - self.radius),
            size(self.radius * 2., self.radius * 2.),
        );
        let above = ContentMask {
            bounds: Bounds::from_corners(page.origin, point(page.right(), line)),
        };
        window.with_content_mask(Some(above), |window| {
            // On a see-through page every layer adds its opacity to the pane's
            // and so takes light from the desktop: a glow over a bright pane
            // would be a dull rim. The dawn in the sky is part of the pane.
            let dulls = !theme.dark && !theme.backdrop.native && theme.translucent();
            if !theme.contrast && !dulls {
                window.paint_shadows(
                    disc,
                    Corners::all(self.radius),
                    &[BoxShadow {
                        color: scene.glow.rgba().into(),
                        offset: point(px(0.), px(0.)),
                        blur_radius: self.radius * 1.5,
                        spread_radius: self.radius * 0.3,
                    }],
                );
            }
            let body: Background = if theme.contrast {
                rgb(theme.palette.insight_fill).into()
            } else {
                linear_gradient(
                    180.,
                    linear_color_stop(rgb(scene.sun[0]), 0.),
                    linear_color_stop(rgb(scene.sun[1]), 1.),
                )
            };
            window.paint_quad(fill(disc, body).corner_radii(Corners::all(self.radius)));
        });
        if self.large {
            return;
        }
        // Three short glints on the water.
        let color = if theme.contrast {
            theme.palette.insight_fill
        } else {
            scene.line_sun
        };
        let strength = if phase == Phase::Up { 1. } else { 0.6 };
        let reach = self.radius / px(SUN);
        for (index, (width, drop)) in [(30., 5.), (19., 9.), (9., 13.)].into_iter().enumerate() {
            let width = px(width * reach);
            let glint = Bounds::new(
                point(self.center.x - width / 2., line + px(drop * reach.max(0.7))),
                size(width, px(1.5)),
            );
            let alpha = strength * (0.75 - 0.2 * index as f32);
            window.paint_quad(fill(glint, theme.alpha(color, alpha)).corner_radii(px(0.75)));
        }
    }
}

/// Where a step sits along the waterline, as a share of the page's width.
pub fn step_place(step: usize, count: usize) -> f32 {
    (step as f32 + 0.5) / count.max(1) as f32
}

/// The painted backdrop as bands that never overlap, from the top of the
/// page to its foot. Each band has one opacity, so the desktop shows through
/// evenly. High contrast has one flat page, and nothing shows through it.
fn bands(
    theme: Theme,
    phase: Phase,
    page: Bounds<Pixels>,
    line: Pixels,
) -> Vec<(Bounds<Pixels>, Background)> {
    if theme.contrast {
        return vec![(page, rgb(theme.palette.canvas).into())];
    }
    let light = phase.daylight();
    let scene = theme.scene();
    let canvas = theme.palette.canvas;
    let alpha = theme.backdrop.fill.a;
    let sky = |height: f32| lit(&theme, phase, height, canvas);
    let shade = |color: u32| Rgba {
        a: alpha,
        ..rgb(color)
    };
    let water = scene.water.map(|shade| shade.at(light.water).over(canvas));
    let mut edges = vec![(page.top(), sky(f32::from(line - page.top())))];
    for height in [SKY, DAWN, FIRST_LIGHT] {
        let edge = line - px(height);
        if edge > page.top() {
            edges.push((edge, sky(height)));
        }
    }
    edges.push((line, sky(0.)));
    let mut bands: Vec<_> = edges
        .windows(2)
        .map(|pair| (pair[0].0, pair[1].0, pair[0].1, pair[1].1))
        .collect();
    bands.push((line, page.bottom(), water[0], water[1]));
    bands
        .into_iter()
        .filter(|(top, bottom, ..)| bottom > top)
        .map(|(top, bottom, from, to)| {
            let band = Bounds::from_corners(point(page.left(), top), point(page.right(), bottom));
            let light = linear_gradient(
                180.,
                linear_color_stop(shade(from), 0.),
                linear_color_stop(shade(to), 1.),
            );
            (band, light)
        })
        .collect()
}

/// The colour of the landscape at a height above the waterline, over the
/// opaque colour `pane`. A negative height is in the water.
pub(crate) fn lit(theme: &Theme, phase: Phase, height: f32, pane: u32) -> u32 {
    let light = phase.daylight();
    let scene = theme.scene();
    if height < 0. {
        return scene.water[0].at(light.water).over(pane);
    }
    let far = (1. - height / SKY).clamp(0., 1.);
    let near = (1. - height / DAWN).clamp(0., 1.);
    let last = (1. - height / FIRST_LIGHT).clamp(0., 1.);
    let color = scene.sky.at(light.sky * far).over(pane);
    let color = scene.dusk.at(light.warm * far).over(color);
    let color = scene.dawn.at(light.warm * near).over(color);
    scene.first_light.at(light.warm * last).over(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(you: u8, others: u8) -> Second {
        Second { you, others }
    }

    #[test]
    fn a_second_keeps_its_loudest_level_and_silence_fills_gaps() {
        let mut trace = Trace::default();
        assert!(trace.record(10, heard(1, 0)));
        assert!(trace.record(10, heard(0, 3)));
        assert!(!trace.record(10, heard(1, 2)));
        assert!(trace.record(13, heard(4, 0)));
        assert_eq!(
            trace.newest(),
            [
                (13, heard(4, 0)),
                (12, heard(0, 0)),
                (11, heard(0, 0)),
                (10, heard(1, 3)),
            ]
        );
    }

    #[test]
    fn a_new_meeting_starts_a_new_trace_and_a_long_one_stays_bounded() {
        let mut trace = Trace::default();
        for second in 0..2 * Trace::CAPACITY as u64 {
            trace.record(second, heard(2, 2));
        }
        assert_eq!(trace.seconds.len(), Trace::CAPACITY);
        // The clock was suspended for a day.
        trace.record(90_000, heard(1, 1));
        assert_eq!(trace.seconds.len(), Trace::CAPACITY);
        trace.record(0, heard(1, 0));
        assert_eq!(trace.newest(), [(0, heard(1, 0))]);
    }

    #[test]
    fn the_shape_of_a_call_covers_all_of_it_and_marks_its_answers() {
        let mut trace = Trace::default();
        assert!(trace.shape(10).is_empty());
        for second in 100..200 {
            trace.record(second, heard(if second < 150 { 4 } else { 0 }, 2));
        }
        trace.answered(199);
        trace.answered(199);
        let shape = trace.shape(4);
        assert_eq!(shape.len(), 4);
        assert_eq!((shape[0].you, shape[3].you), (1., 0.));
        assert!(shape.iter().all(|part| part.others == 0.5));
        let answered: Vec<_> = shape.iter().map(|part| part.answered).collect();
        assert_eq!(answered, [false, false, false, true]);
        // A call of three seconds has three parts.
        let mut short = Trace::default();
        for second in 0..3 {
            short.record(second, heard(1, 1));
        }
        assert_eq!(short.shape(40).len(), 3);
    }

    #[test]
    fn louder_seconds_are_taller_and_keep_their_shape_as_they_move() {
        for second in 0..200 {
            assert_eq!(voice(0, second), 0.);
            assert_eq!(voice(3, second), voice(3, second));
            for level in 1..4 {
                assert!(voice(level, second) < voice(level + 1, second));
            }
            assert!(voice(9, second) <= 1.);
        }
    }

    #[test]
    fn the_brand_range_stays_inside_its_picture() {
        for index in 0..400 {
            let share = range(index as f32 / 400., index);
            assert!((0.05..=1.).contains(&share), "{share}");
        }
        assert!(range(0.2, 255) > 2. * range(0.62, 255));
    }

    #[test]
    fn painted_bands_cover_the_page_once_at_one_opacity() {
        let theme = Theme::new(true, false, 0.76, false, false);
        for (width, height) in [(720., 520.), (520., 128.), (360., 900.)] {
            let page = Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
            let line = px(height - 66.);
            for phase in [Phase::Calm, Phase::Ready, Phase::Up, Phase::Dark] {
                let bands = bands(theme, phase, page, line);
                assert_eq!(bands.first().unwrap().0.top(), px(0.));
                assert_eq!(bands.last().unwrap().0.bottom(), px(height));
                for pair in bands.windows(2) {
                    assert_eq!(pair[0].0.bottom(), pair[1].0.top());
                }
            }
        }
    }

    #[test]
    fn nothing_shows_through_a_high_contrast_page() {
        use crate::theme::Palette;
        let page = Bounds::new(point(px(0.), px(0.)), size(px(640.), px(460.)));
        for theme in [
            Theme::system_contrast(
                Palette::system(0x000000, 0xffffff, 0x1aebff, 0x000000),
                true,
            ),
            Theme::new(false, true, 1., true, false),
        ] {
            let bands = bands(theme, Phase::Ready, page, px(394.));
            assert_eq!(bands, [(page, rgb(theme.palette.canvas).into())]);
        }
    }

    #[test]
    fn a_paused_call_has_no_warm_light_and_every_phase_stays_in_range() {
        assert_eq!(Phase::Dark.daylight().warm, 0.);
        assert!(!Phase::Dark.sun() && !Phase::Calm.sun());
        for phase in [
            Phase::Calm,
            Phase::Ready,
            Phase::Rising,
            Phase::Up,
            Phase::Dark,
        ] {
            let light = phase.daylight();
            for strength in [light.sky, light.warm, light.water] {
                assert!((0. ..=1.).contains(&strength));
            }
        }
    }

    #[test]
    fn steps_are_spread_evenly_across_the_waterline() {
        assert_eq!(step_place(0, 5), 0.1);
        assert_eq!(step_place(4, 5), 0.9);
        assert_eq!(step_place(0, 0), 0.5);
    }
}
