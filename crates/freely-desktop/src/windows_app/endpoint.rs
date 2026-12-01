use std::ops::Range;

use gpui::{
    div, fill, point, prelude::*, px, relative, rgb, rgba, App, Bounds, ClipboardItem, ContentMask,
    Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    GlobalElementId, InspectorElementId, KeyDownEvent, LayoutId, MouseButton, Pixels, Point,
    ShapedLine, Style, TextRun, UTF16Selection, UnderlineStyle, Window, WindowAppearance,
};

const MAX_ENDPOINT_BYTES: usize = 1024;

pub(super) struct EndpointField {
    value: String,
    focus: FocusHandle,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    layout: Option<(Bounds<Pixels>, Pixels, ShapedLine)>,
    dragging: bool,
}

impl EndpointField {
    pub(super) fn new(value: String, cx: &mut Context<Self>) -> Self {
        let value = if fits_field(&value, 0) {
            value
        } else {
            String::new()
        };
        Self {
            caret: value.len(),
            anchor: value.len(),
            value,
            focus: cx.focus_handle().tab_stop(true),
            marked: None,
            layout: None,
            dragging: false,
        }
    }

    pub(super) fn value(&self) -> &str {
        &self.value
    }

    pub(super) fn set(&mut self, value: String, cx: &mut Context<Self>) {
        if fits_field(&value, 0) {
            self.value = value;
            self.caret = self.value.len();
            self.anchor = self.caret;
            self.marked = None;
            self.layout = None;
            self.dragging = false;
            cx.notify();
        }
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn edit(&mut self, range: Range<usize>, text: &str) -> bool {
        if !fits_field(text, self.value.len() - range.len()) {
            return false;
        }
        self.value.replace_range(range.clone(), text);
        self.caret = range.start + text.len();
        self.anchor = self.caret;
        self.marked = None;
        self.layout = None;
        true
    }

    fn edit_range(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| utf8_range(&self.value, range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection())
    }

    fn index_at(&self, position: Point<Pixels>) -> usize {
        self.layout
            .as_ref()
            .map_or(self.caret, |(_, origin, line)| {
                self.value
                    .floor_char_boundary(line.closest_index_for_x(position.x - *origin))
            })
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        // Let the platform input handler own keys while it is composing text.
        if self.marked.is_some() || modifiers.alt {
            return;
        }
        let selected = self.selection();
        let previous = || {
            self.value[..self.caret]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index)
        };
        let next = || {
            self.caret
                + self.value[self.caret..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        };
        if modifiers.control || modifiers.platform {
            match key.key.as_str() {
                "a" => {
                    self.anchor = 0;
                    self.caret = self.value.len();
                }
                "c" | "x" if !selected.is_empty() => {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.value[selected.clone()].to_owned(),
                    ));
                    if key.key == "x" {
                        self.edit(selected, "");
                    }
                }
                "c" | "x" => {}
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.edit(selected, &text);
                    }
                }
                _ => return,
            }
        } else {
            match key.key.as_str() {
                "left" | "right" | "home" | "end" => {
                    self.caret = match key.key.as_str() {
                        "left" if !modifiers.shift && !selected.is_empty() => selected.start,
                        "right" if !modifiers.shift && !selected.is_empty() => selected.end,
                        "left" => previous(),
                        "right" => next(),
                        "home" => 0,
                        _ => self.value.len(),
                    };
                    if !modifiers.shift {
                        self.anchor = self.caret;
                    }
                }
                "backspace" | "delete" => {
                    let range = if !selected.is_empty() {
                        selected
                    } else if key.key == "backspace" {
                        previous()..self.caret
                    } else {
                        self.caret..next()
                    };
                    self.edit(range, "");
                }
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
}

fn fits_field(text: &str, retained_bytes: usize) -> bool {
    text.len() <= MAX_ENDPOINT_BYTES.saturating_sub(retained_bytes)
        && !text.chars().any(char::is_control)
}

fn utf8_offset(text: &str, offset: usize) -> usize {
    let mut consumed = 0;
    for (byte_index, character) in text.char_indices() {
        consumed += character.len_utf16();
        if consumed > offset {
            return byte_index;
        }
    }
    text.len()
}

fn utf8_range(text: &str, range: Range<usize>) -> Range<usize> {
    let start = utf8_offset(text, range.start);
    start..start.max(utf8_offset(text, range.end))
}

fn utf16_range(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

impl EntityInputHandler for EndpointField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = utf8_range(&self.value, range);
        *adjusted = Some(utf16_range(&self.value, range.clone()));
        Some(self.value[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: utf16_range(&self.value, self.selection()),
            reversed: self.caret < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .clone()
            .map(|range| utf16_range(&self.value, range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit(self.edit_range(range), text) {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.edit_range(range);
        let start = range.start;
        if self.edit(range, text) {
            self.marked = (!text.is_empty()).then_some(start..self.caret);
            if let Some(selection) = selection {
                let selection = utf8_range(text, selection);
                self.anchor = start + selection.start;
                self.caret = start + selection.end;
            }
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (bounds, origin, line) = self.layout.as_ref()?;
        let range = utf8_range(&self.value, range);
        let x = |index| (*origin + line.x_for_index(index)).clamp(bounds.left(), bounds.right());
        let left = x(range.start);
        let right = x(range.end);
        Some(Bounds::from_corners(
            point(left.min(right), bounds.top()),
            point(left.max(right) + px(1.), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (bounds, _, _) = self.layout.as_ref()?;
        bounds.localize(&position)?;
        Some(self.value[..self.index_at(position)].encode_utf16().count())
    }
}

impl Render for EndpointField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => 0x666d79,
            _ => 0x667386,
        };
        div()
            .id("local-answer-address")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .border_1()
            .border_color(rgb(border))
            .focus(|style| style.border_color(rgb(0x4585dc)))
            .rounded_md()
            .px_2()
            .py_1()
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|field, event: &gpui::MouseDownEvent, window, cx| {
                    field.focus.focus(window);
                    field.caret = field.index_at(event.position);
                    if !event.modifiers.shift {
                        field.anchor = field.caret;
                    }
                    field.dragging = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|field, event: &gpui::MouseMoveEvent, _, cx| {
                if field.dragging && event.pressed_button == Some(MouseButton::Left) {
                    field.caret = field.index_at(event.position);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|field, _, _, _| field.dragging = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|field, _, _, _| field.dragging = false),
            )
            .child(EndpointLine(cx.entity()))
    }
}

struct EndpointLine(Entity<EndpointField>);

impl IntoElement for EndpointLine {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for EndpointLine {
    type RequestLayoutState = ();
    type PrepaintState = ();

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
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let field = self.0.read(cx);
        let focus = field.focus.clone();
        let selection = field.selection();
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
        let runs = field.marked.as_ref().map_or_else(
            || vec![run.clone()],
            |marked| {
                vec![
                    TextRun {
                        len: marked.start,
                        ..run.clone()
                    },
                    TextRun {
                        len: marked.len(),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(run.color),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: run.len - marked.end,
                        ..run.clone()
                    },
                ]
            },
        );
        let line = window.text_system().shape_line(
            field.value.clone().into(),
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let caret_x = line.x_for_index(caret);
        let offset = (caret_x - bounds.size.width + px(4.)).max(px(0.));
        let origin = bounds.left() - offset;
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if focus.is_focused(window) && !selection.is_empty() {
                let x = origin + line.x_for_index(selection.start);
                let y = origin + line.x_for_index(selection.end);
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(x.min(y), bounds.top()),
                        point(x.max(y), bounds.bottom()),
                    ),
                    rgba(0x4585dc60),
                ));
            }
            let _ = line.paint(
                point(origin, bounds.top()),
                window.line_height(),
                window,
                cx,
            );
            if focus.is_focused(window) && selection.is_empty() {
                let x = origin + caret_x;
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(x, bounds.top()),
                        point(x + px(1.), bounds.bottom()),
                    ),
                    style.color,
                ));
            }
        });
        self.0
            .update(cx, |field, _| field.layout = Some((bounds, origin, line)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_rejects_multiline_and_overlong_replacements() {
        assert!(fits_field("http://[::1]:1234/v1/", 0));
        assert!(!fits_field("http://localhost:\n1234", 0));
        assert!(!fits_field("12", MAX_ENDPOINT_BYTES - 1));
    }

    #[test]
    fn native_ranges_are_clamped_to_character_boundaries() {
        let text = "a🧪д";
        assert_eq!(utf8_range(text, 1..3), 1..5);
        assert_eq!(utf8_range(text, 2..99), 1..7);
        assert_eq!(utf16_range(text, 1..5), 1..3);
    }
}
