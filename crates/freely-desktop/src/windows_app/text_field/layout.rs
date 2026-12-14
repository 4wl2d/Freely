//! GPUI text shaping, selection geometry, and visible-line painting. TSF
//! asks this layout for the same coordinates that the user sees.
use super::{tsf, FieldKind, Palette, TextField};
use gpui::{
    fill, point, prelude::*, px, relative, rgb, rgba, App, Bounds, ContentMask, ElementId,
    ElementInputHandler, Entity, GlobalElementId, Hsla, InspectorElementId, LayoutId, Pixels,
    Point, Rgba, Style, TextAlign, TextRun, UnderlineStyle, Window, WrappedLine,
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
    marked: Option<&Range<usize>>,
    selected: Option<(Range<usize>, Hsla)>,
) -> Vec<TextRun> {
    if marked.is_none() && selected.is_none() {
        return vec![base];
    }
    let mut boundaries = vec![0, base.len];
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
            FieldKind::Question => 4usize,
            FieldKind::MeetingNotes | FieldKind::PinnedFacts => 3,
            FieldKind::Instructions | FieldKind::Profile | FieldKind::Answer => 6,
            _ => 1,
        };
        style.size.height = (window.line_height() * rows).into();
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
        let caret = field.caret;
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
        let runs = field_runs(
            run,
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
        let cursor = layout.position(caret) - bounds.origin;
        if field.kind.multiline() {
            let scroll = if field.kind == FieldKind::Question || field.reveal_caret {
                field
                    .scroll
                    .max(cursor.y + line_height - bounds.size.height)
                    .min(cursor.y)
            } else {
                field.scroll
            };
            layout.origin.y -= scroll.clamp(px(0.), layout.max_scroll());
        } else {
            layout.origin.x -= (cursor.x - bounds.size.width + px(4.)).max(px(0.));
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
        let caret = field.caret;
        let color = window.text_style().color;
        let selection_color =
            Palette::current(cx).map_or_else(|| rgba(0x4585dc60), |colors| rgb(colors.highlight));
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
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
                let start = layout.position(caret);
                window.paint_quad(fill(
                    Bounds::from_corners(start, start + point(px(1.), layout.line_height)),
                    color,
                ));
            }
        });
        let visible = window.content_mask().bounds.intersect(&bounds);
        let scale = window.scale_factor();
        self.0.update(cx, |field, _| {
            field.scroll = bounds.top() - layout.origin.y;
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
        });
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
}
