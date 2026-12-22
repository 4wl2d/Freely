//! GPUI text shaping, selection geometry, and visible-line painting. TSF
//! asks this layout for the same coordinates that the user sees.
use super::{tsf, FieldKind, Palette, TextField};
use freely_core::AudioSource;
use freely_desktop::page::{self, Room};
use freely_desktop::theme::space;
use gpui::{
    fill, point, prelude::*, px, relative, rgb, App, AvailableSpace, Bounds, ContentMask,
    ElementId, ElementInputHandler, Entity, FontWeight, GlobalElementId, Hsla, InspectorElementId,
    LayoutId, Pixels, Point, Rgba, SharedString, Style, TextAlign, TextRun, UnderlineStyle, Window,
    WindowAppearance, WrappedLine,
};
use std::ops::Range;
use std::rc::Rc;

struct PaintedLine {
    top: Pixels,
    start: usize,
    text: WrappedLine,
}

pub(super) struct FieldLayout {
    pub(super) bounds: Bounds<Pixels>,
    origin: Point<Pixels>,
    lines: Vec<PaintedLine>,
    pub(super) line_height: Pixels,
    content_height: Pixels,
}

impl FieldLayout {
    pub(super) fn same_geometry(&self, other: &Self) -> bool {
        self.origin == other.origin
            && self.line_height == other.line_height
            && self.lines.len() == other.lines.len()
            && self.lines.iter().zip(&other.lines).all(|(left, right)| {
                left.start == right.start
                    && left.top == right.top
                    && left.text.len() == right.text.len()
                    && left.text.size(self.line_height) == right.text.size(other.line_height)
            })
    }

    pub(super) fn text_bounds(&self, range: Range<usize>) -> Bounds<Pixels> {
        let start = self.position(range.start);
        let end = self.position(range.end);
        let (left, right) = if start.y == end.y {
            (start.x.min(end.x), start.x.max(end.x) + px(1.))
        } else {
            (self.bounds.left(), self.bounds.right())
        };
        Bounds::from_corners(point(left, start.y), point(right, end.y + self.line_height))
    }

    pub(super) fn max_scroll(&self) -> Pixels {
        (self.content_height - self.bounds.size.height).max(px(0.))
    }

    pub(super) fn position(&self, index: usize) -> Point<Pixels> {
        // GPUI shapes one WrappedLine per newline-delimited paragraph.
        let end = self.lines.partition_point(|line| line.start <= index);
        let Some(line) = self.lines[..end].last() else {
            return self.origin;
        };
        line.text
            .position_for_index(index - line.start, self.line_height)
            .map_or(self.origin, |local| {
                self.origin + point(local.x, line.top + local.y)
            })
    }

    /// The same for the start of a line. Where the text wraps, that is also the
    /// end of the line above.
    pub(super) fn leading_position(&self, index: usize) -> Point<Pixels> {
        let ends = self.position(index);
        let next = point(self.origin.x, ends.y + self.line_height);
        let within = next.y + self.line_height * 0.5 < self.origin.y + self.content_height;
        let middle = next + point(px(0.), self.line_height * 0.5);
        if within && self.index_at(middle) == index {
            next
        } else {
            ends
        }
    }

    fn line_at_y(&self, y: Pixels) -> usize {
        self.lines
            .partition_point(|line| line.top + line.text.size(self.line_height).height <= y)
    }

    pub(super) fn index_at(&self, position: Point<Pixels>) -> usize {
        let relative = position - self.origin;
        if relative.y < px(0.) {
            return 0;
        }
        let line = self.lines.get(self.line_at_y(relative.y));
        if let Some(line) = line {
            let position = point(relative.x, relative.y - line.top);
            let index = line
                .text
                .closest_index_for_position(position, self.line_height)
                .unwrap_or_else(|index| index);
            return line.start + index;
        }
        self.lines
            .last()
            .map_or(0, |line| line.start + line.text.len())
    }

    /// The part of the field with lines that fit in it whole.
    fn whole_lines(&self) -> Bounds<Pixels> {
        // Half a pixel, since the lines were rounded on their way here.
        const SLACK: f32 = 0.5;
        let line = self.line_height;
        let row = |edge: Pixels| (edge - self.origin.y) / line;
        let slack = px(SLACK) / line;
        let top = self.origin.y + line * (row(self.bounds.top()) - slack).ceil();
        let bottom = self.origin.y + line * (row(self.bounds.bottom()) + slack).floor();
        Bounds::from_corners(
            point(self.bounds.left(), top),
            point(self.bounds.right(), bottom.max(top)),
        )
    }

    /// Tells the page around it where the lines in sight are, so that its edge
    /// cuts none of them.
    fn note_lines(&self) {
        let seen = self.whole_lines();
        let end = seen.bottom().min(self.origin.y + self.content_height);
        let mut top = seen.top();
        while top < end {
            let foot = top + self.line_height;
            page::text_line(Bounds::from_corners(
                point(seen.left(), top),
                point(seen.right(), foot),
            ));
            top = foot;
        }
    }

    fn paint_selection(&self, selection: Range<usize>, color: Rgba, window: &mut Window) {
        let start = self.position(selection.start);
        let end = self.position(selection.end);
        let mut paint = |left, right, top, bottom| {
            if left < right && top < bottom {
                window.paint_quad(fill(
                    Bounds::from_corners(point(left, top), point(right, bottom)),
                    color,
                ));
            }
        };
        if start.y == end.y {
            paint(
                start.x.min(end.x),
                start.x.max(end.x),
                start.y,
                end.y + self.line_height,
            );
        } else {
            paint(
                start.x,
                self.bounds.right(),
                start.y,
                start.y + self.line_height,
            );
            paint(
                self.bounds.left(),
                self.bounds.right(),
                start.y + self.line_height,
                end.y,
            );
            paint(self.bounds.left(), end.x, end.y, end.y + self.line_height);
        }
    }
}

fn field_runs(
    base: TextRun,
    names: &[(Range<usize>, Hsla)],
    marked: Option<&Range<usize>>,
    selected: Option<(Range<usize>, Hsla)>,
) -> Vec<TextRun> {
    if marked.is_none() && selected.is_none() && names.is_empty() {
        return vec![base];
    }
    let mut boundaries = vec![0, base.len];
    boundaries.extend(names.iter().flat_map(|(name, _)| [name.start, name.end]));
    if let Some(marked) = marked {
        boundaries.extend([marked.start, marked.end]);
    }
    if let Some((range, _)) = &selected {
        boundaries.extend([range.start, range.end]);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    boundaries
        .windows(2)
        .map(|span| {
            let mut run = base.clone();
            run.len = span[1] - span[0];
            // The names are in order, and so are the spans.
            let at = names.partition_point(|(name, _)| name.end <= span[0]);
            if let Some((_, color)) = names.get(at).filter(|(name, _)| name.start <= span[0]) {
                run.font.weight = FontWeight::SEMIBOLD;
                run.color = *color;
            }
            if let Some((_, color)) = selected
                .as_ref()
                .filter(|(range, _)| range.contains(&span[0]))
            {
                run.color = *color;
            }
            if marked.is_some_and(|range| range.contains(&span[0])) {
                run.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(run.color),
                    wavy: false,
                });
            }
            run
        })
        .collect()
}

pub(super) struct FieldText(pub(super) Entity<TextField>);

impl FieldText {
    /// What the page brings into sight when the keyboard comes here: the field,
    /// or the line with the caret where the page has no room for all of it.
    fn followed(&self, layout: &FieldLayout, window: &Window, cx: &App) -> Bounds<Pixels> {
        // To the edge of the field.
        let sheet = layout.bounds.dilate(px(space::S));
        if sheet.size.height < window.content_mask().bounds.size.height {
            return sheet;
        }
        let line = self.0.read(cx).caret_position(layout);
        Bounds::new(line, gpui::size(px(1.), layout.line_height))
    }

    /// A question is as tall as its lines, up to what the window can spare.
    /// Then it scrolls with the caret.
    fn question_layout(&self, style: Style, window: &mut Window, cx: &mut App) -> LayoutId {
        let field = self.0.read(cx);
        let words: SharedString = field.value.clone().into();
        let text = window.text_style();
        let run = text.to_run(words.len());
        let size = text.font_size.to_pixels(window.rem_size());
        let line = window.line_height();
        let most = question_rows(Room::of(window));
        window.request_measured_layout(style, move |known, room, window, _| {
            let width = known.width.or(match room.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let lines = window
                .text_system()
                .shape_text(
                    words.clone(),
                    size,
                    std::slice::from_ref(&run),
                    width.map(|width| width.max(px(1.))),
                    None,
                )
                .unwrap_or_default();
            let high: f32 = lines.iter().map(|text| text.size(line).height / line).sum();
            let rows = high.round().clamp(1., most);
            gpui::size(width.unwrap_or_default(), line * rows)
        })
    }
}

/// How many lines of a question show at once.
fn question_rows(room: Room) -> f32 {
    if room.low() {
        1.
    } else if room.tight() {
        2.
    } else {
        3.
    }
}

impl IntoElement for FieldText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for FieldText {
    type RequestLayoutState = ();
    type PrepaintState = Option<FieldLayout>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let rows = match self.0.read(cx).kind {
            FieldKind::Question => return (self.question_layout(style, window, cx), ()),
            // An excerpt takes the height its page gives it.
            FieldKind::Answer => {
                style.flex_grow = 1.;
                style.flex_basis = px(0.).into();
                style.min_size.height = window.line_height().into();
                return (window.request_layout(style, [], cx), ());
            }
            FieldKind::MeetingNotes | FieldKind::PinnedFacts => 3usize,
            FieldKind::Instructions | FieldKind::Profile => 6,
            _ => 1,
        };
        if self.0.read(cx).fills {
            style.flex_grow = 1.;
            style.flex_basis = px(0.).into();
            style.min_size.height = (window.line_height() * 2.).into();
        } else {
            style.size.height = (window.line_height() * rows).into();
        }
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<FieldLayout> {
        let field = self.0.read(cx);
        let style = window.text_style();
        let run = TextRun {
            len: field.value.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let selected = Palette::current(cx).and_then(|colors| {
            let selection = field.selection();
            (field.focus.is_focused(window) && !selection.is_empty())
                .then(|| (selection, rgb(colors.highlight_text).into()))
        });
        // The speakers as the transcript draws them, and in one ink where the
        // system chooses the colours.
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let own = freely_desktop::theme::Palette::for_appearance(dark, false);
        let voice = |source: AudioSource| match (Palette::current(cx), source) {
            (Some(_), _) => run.color,
            (None, AudioSource::LocalUser) => rgb(own.accent).into(),
            (None, AudioSource::SystemAudio) => rgb(own.voice).into(),
        };
        let names: Vec<_> = field
            .names
            .iter()
            .map(|(name, source)| (name.clone(), voice(*source)))
            .collect();
        let runs = field_runs(
            run,
            &names,
            field
                .tsf_underline
                .as_ref()
                .or_else(|| field.marked.as_ref().map(|marked| &marked.range)),
            selected,
        );
        let line_height = window.line_height();
        let wrap = field
            .kind
            .multiline()
            .then_some(bounds.size.width.max(px(1.)));
        let shaped = window
            .text_system()
            .shape_text(
                field.kind.displayed_text(&field.value).into(),
                style.font_size.to_pixels(window.rem_size()),
                &runs,
                wrap,
                None,
            )
            .ok()?;
        let mut start = 0;
        let mut top = px(0.);
        let lines = shaped
            .into_iter()
            .map(|text| {
                let line = PaintedLine { top, start, text };
                start += line.text.len() + 1;
                top += line.text.size(line_height).height;
                line
            })
            .collect();
        let mut layout = FieldLayout {
            bounds,
            origin: bounds.origin,
            line_height,
            lines,
            content_height: top,
        };
        let cursor = field.caret_position(&layout) - bounds.origin;
        if field.kind.multiline() {
            let scroll = if field.kind == FieldKind::Question || field.reveal_caret {
                field
                    .scroll
                    .max(cursor.y + line_height - bounds.size.height)
                    .min(cursor.y)
            } else if field.at_end {
                // It stays there in a window of another size.
                layout.max_scroll()
            } else {
                field.scroll
            };
            layout.origin.y -= scroll.clamp(px(0.), layout.max_scroll());
            layout.note_lines();
        } else {
            layout.origin.x -= (cursor.x - bounds.size.width + px(4.)).max(px(0.));
        }
        if !field.kind.bare() {
            page::note_control(self.followed(&layout, window, cx), window, cx);
        }
        Some(layout)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(layout) = prepaint.take().map(Rc::new) else {
            return;
        };
        let field = self.0.read(cx);
        let focus = field.focus.clone();
        let selection = field.selection();
        let caret = field.caret_position(&layout);
        let color = window.text_style().color;
        // The theme's selection token, as in every other text in the window.
        let selection_color = rgb(Palette::current(cx).map_or_else(
            || {
                let dark = matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                );
                freely_desktop::theme::Palette::for_appearance(dark, false).selection
            },
            |colors| colors.highlight,
        ));
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        // An excerpt ends at the water, which must not cut a line in two.
        let shown = match field.kind {
            FieldKind::Answer => layout.whole_lines(),
            _ => bounds,
        };
        window.with_content_mask(Some(ContentMask { bounds: shown }), |window| {
            if focus.is_focused(window) && !selection.is_empty() {
                layout.paint_selection(selection.clone(), selection_color, window);
            }
            let first = layout.line_at_y(bounds.top() - layout.origin.y);
            for line in &layout.lines[first..] {
                let origin = layout.origin + point(px(0.), line.top);
                if origin.y >= bounds.bottom() {
                    break;
                }
                let _ = line.text.paint(
                    origin,
                    layout.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            if focus.is_focused(window) && selection.is_empty() {
                window.paint_quad(fill(
                    Bounds::from_corners(caret, caret + point(px(1.), layout.line_height)),
                    color,
                ));
            }
        });
        let visible = window.content_mask().bounds.intersect(&bounds);
        let scale = window.scale_factor();
        let reveal = self.0.update(cx, |field, _| {
            field.scroll = bounds.top() - layout.origin.y;
            field.at_end = field.kind == FieldKind::Answer
                && layout.max_scroll() > px(0.)
                && field.scroll >= layout.max_scroll() - px(1.);
            field.reveal_caret = false;
            if let Some(document) = &field.tsf {
                document.sync_from_view(
                    field.native_snapshot(),
                    Some(tsf::Geometry {
                        layout: layout.clone(),
                        visible,
                        scale,
                    }),
                );
            }
            field.layout = Some(layout);
            std::mem::take(&mut field.reveal_field)
        });
        if reveal && focus.is_focused(window) {
            // The page knows where this field is once it has been drawn.
            window.on_next_frame(|window, cx| {
                page::show_keyboard(window, cx);
                window.refresh();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_selection_preserves_the_ime_underline_across_utf8_boundaries() {
        let text = "a🧪日z";
        let base_color = rgb(0xffffff).into();
        let selected_color = rgb(0x000000).into();
        let runs = field_runs(
            TextRun {
                len: text.len(),
                font: gpui::font("Segoe UI"),
                color: base_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            },
            &[],
            Some(&(1..8)),
            Some((5..8, selected_color)),
        );
        assert_eq!(
            runs.iter().map(|run| run.len).collect::<Vec<_>>(),
            [1, 4, 3, 1]
        );
        assert_eq!(runs[1].underline.unwrap().color, Some(base_color));
        assert_eq!(runs[2].color, selected_color);
        assert_eq!(runs[2].underline.unwrap().color, Some(selected_color));
    }

    #[test]
    fn a_selection_covers_the_colour_of_a_name() {
        let text = "You · 00:04\nSo\n\nOthers · 00:09\nYes";
        let [ink, you, others, selected] =
            [0xffffff, 0x00aaaa, 0xaaaa00, 0].map(|color| rgb(color).into());
        let base = TextRun {
            len: text.len(),
            font: gpui::font("Segoe UI"),
            color: ink,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let from = text.find("Others").unwrap();
        let names = [(0..3, you), (from..from + 6, others)];
        let runs = field_runs(base, &names, None, Some((from + 3..text.len(), selected)));
        let drawn: Vec<_> = runs.iter().map(|run| (run.len, run.color)).collect();
        let after = text.len() - from - 6;
        assert_eq!(
            drawn,
            [
                (3, you),
                (from - 3, ink),
                (3, others),
                (3, selected),
                (after, selected)
            ]
        );
        assert_eq!(runs[0].font.weight, FontWeight::SEMIBOLD);
        assert_eq!(runs[1].font.weight, FontWeight::NORMAL);
    }
}
