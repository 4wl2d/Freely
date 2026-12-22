//! Paragraphs that break where a typesetter would break them.
//!
//! GPUI may begin a line with "?" or ")" and may end one with a preposition
//! of one letter. Neither a no-break space nor a word joiner changes that.
//! Such a paragraph is set a little narrower, so that the word before the
//! break goes along. The text itself, and every offset into it, stays as it
//! was.
use gpui::{
    point, px, size, AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    HighlightStyle, InspectorElementId, IntoElement, LayoutId, Pixels, SharedString, Size,
    StyledText, TextAlign, TextLayout, TextRun, TextStyle, TextStyleRefinement, WhiteSpace, Window,
};
use std::cell::Cell;
use std::ops::Range;

/// How much of its width a paragraph may give up for a better break.
const NARROWEST: f32 = 0.6;
/// Each break that is mended can spoil another one further down.
const TRIES: usize = 8;

/// What must not begin a line.
fn closes(mark: char) -> bool {
    matches!(mark, '?' | '!' | ';' | ')' | ']' | '}' | '»' | '”' | '…')
}

/// Where a line that breaks before the byte `at` should have ended instead:
/// before the word that ends here. None when the break is a good one.
fn belongs_to_next(text: &str, at: usize) -> Option<usize> {
    let next = text[at..].chars().next()?;
    let before = text[..at].trim_end_matches(' ');
    if before.is_empty() {
        return None;
    }
    let joined = before.len() == at;
    // A dash or a dot between two parts stays with the part before it.
    if closes(next) || (!joined && matches!(next, '—' | '–' | '·')) {
        return Some(before.len());
    }
    if joined {
        return None;
    }
    let word = before.rsplit([' ', '\u{a0}']).next()?;
    // "(к" is a preposition as well.
    let word = word.trim_start_matches(['(', '«', '„', '“']);
    let preposition = (1..=2).contains(&word.chars().count())
        && word
            .chars()
            .all(|letter| matches!(letter, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'));
    let number = word.ends_with(|last: char| last.is_ascii_digit())
        && word
            .chars()
            .all(|digit| digit.is_ascii_digit() || matches!(digit, '.' | ','));
    let unit = text[at..]
        .split([' ', '\u{a0}'])
        .next()
        .is_some_and(|unit| unit.chars().count() <= 3 && unit.chars().all(char::is_alphabetic));
    (preposition || (number && unit)).then_some(before.len())
}

/// Whether a name such as "publisher/long-model-name" is in the text. GPUI
/// would end its first line before the slash and begin the next one with it.
pub fn holds_long_name(text: &str) -> bool {
    const LONG: usize = 20;
    text.split(' ')
        .any(|word| word.chars().count() > LONG && word.contains(joins))
}

/// What joins the parts of a name. A line may end after it.
fn joins(letter: char) -> bool {
    matches!(letter, '/' | '-' | '_' | ':')
}

/// The text in lines that are as full as the parts of its names allow. A
/// short suffix such as "q4_k_m" stays in one piece where the line is half
/// full without it. `x` is where a byte of the text stands on one long line.
fn filled(text: &str, room: f32, x: impl Fn(usize) -> f32) -> String {
    let mut lines = String::with_capacity(text.len() + 4);
    let (mut start, mut last, mut part) = (0, 0, 0);
    for (at, letter) in text.char_indices() {
        let end = at + letter.len_utf8();
        if letter != ' ' && last > start && x(end) - x(start) > room {
            let full = part > start && x(part) - x(start) >= room / 2.;
            let next = if full { part } else { last };
            lines.push_str(&text[start..next]);
            lines.push('\n');
            start = next;
        }
        if letter == ' ' || joins(letter) {
            last = end;
        }
        if matches!(letter, ' ' | '/' | '-') {
            part = end;
        }
    }
    lines + &text[start..]
}

/// How wide the longest word of a line is with the space after it, or the
/// longest part of a name that breaks between its parts. `x` is the same.
fn longest_word(line: &str, named: bool, x: impl Fn(usize) -> f32) -> f32 {
    let mut end = 0;
    line.split_inclusive(|letter| letter == ' ' || (named && joins(letter)))
        .map(|word| {
            let start = end;
            end += word.len();
            x(end) - x(start)
        })
        .fold(0., f32::max)
}

/// Text with highlights whose lines break well.
pub struct Prose {
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    layout: TextLayout,
    styled: Option<StyledText>,
    /// It holds a long name, which breaks between its parts.
    named: bool,
}

/// The name of a model or a window, which may be one long word.
pub fn name(text: impl Into<SharedString>) -> Prose {
    let mut name = prose(text);
    name.named = holds_long_name(&name.text);
    name
}

pub fn prose(text: impl Into<SharedString>) -> Prose {
    styled(text, [])
}

pub fn styled(
    text: impl Into<SharedString>,
    highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> Prose {
    let text = text.into();
    let highlights: Vec<_> = highlights.into_iter().collect();
    let styled = StyledText::new(text.clone()).with_highlights(highlights.iter().cloned());
    Prose {
        text,
        highlights,
        layout: styled.layout().clone(),
        styled: Some(styled),
        named: false,
    }
}

impl Prose {
    /// Where the words stand, once they are painted.
    pub fn layout(&self) -> &TextLayout {
        &self.layout
    }

    fn setting(&self, style: &TextStyle, rem: Pixels) -> Setting {
        let font_size = style.font_size.to_pixels(rem);
        let mut runs = Vec::new();
        let mut at = 0;
        for (range, highlight) in &self.highlights {
            if at < range.start {
                runs.push(style.to_run(range.start - at));
            }
            let style = style.clone().highlight(*highlight);
            runs.push(style.to_run(range.len()));
            at = range.end;
        }
        if at < self.text.len() {
            runs.push(style.to_run(self.text.len() - at));
        }
        Setting {
            text: self.text.clone(),
            runs,
            font_size,
            line_height: style.line_height.to_pixels(font_size.into(), rem),
            named: self.named,
        }
    }
}

/// The room that a paragraph takes.
#[derive(Clone, Copy, Default)]
struct Taken {
    size: Size<Pixels>,
    /// How far its longest line reaches.
    longest: Pixels,
}

/// All that decides where the lines of a paragraph break.
#[derive(Clone)]
struct Setting {
    text: SharedString,
    runs: Vec<TextRun>,
    font_size: Pixels,
    line_height: Pixels,
    named: bool,
}

impl Setting {
    /// The same with its long names in lines for `room`.
    fn filled(mut self, room: Option<Pixels>, window: &Window) -> Self {
        if let Some(room) = room.filter(|_| self.named) {
            let line = window.text_system().shape_line(
                self.text.clone(),
                self.font_size,
                &self.runs,
                None,
            );
            if line.width <= room {
                return self;
            }
            // Set by itself, a line can come out a little wider.
            let room = room - px(1.);
            let lines = filled(&self.text, room.into(), |at| line.x_for_index(at).into());
            // A name has one look from its beginning to its end.
            self.runs.truncate(1);
            self.runs[0].len = lines.len();
            self.text = lines.into();
            self.named = false;
        }
        self
    }

    /// The least width that breaks no word.
    fn narrowest(&self, window: &Window) -> Pixels {
        let lines = window
            .text_system()
            .shape_text(self.text.clone(), self.font_size, &self.runs, None, None)
            .unwrap_or_default();
        let widths = lines.iter().map(|line| {
            let x = |at| line.unwrapped_layout.x_for_index(at).into();
            longest_word(&line.text, self.named, x)
        });
        px(widths.fold(0., f32::max)).ceil()
    }

    /// The width at which every line of the paragraph breaks well, not wider
    /// than `room`, and the size of the text in it.
    fn fit(&self, room: Option<Pixels>, window: &Window) -> (Option<Pixels>, Taken) {
        let mut width = room;
        let mut natural = None;
        for _ in 0..TRIES {
            let Some((taken, better)) = self.set(width, window) else {
                break;
            };
            let first = *natural.get_or_insert(taken);
            // In a narrow room mending one break after another could halve the
            // paragraph. A good break is worth one more line, not two.
            if taken.size.height > first.size.height + self.line_height * 1.5 {
                break;
            }
            let Some(better) = better else {
                return (width, taken);
            };
            if room.is_none_or(|room| better < room * NARROWEST) {
                return (room, first);
            }
            width = Some(better);
        }
        (room, natural.unwrap_or_default())
    }

    /// The size of the paragraph in a width, and the width that mends its
    /// first bad break.
    fn set(&self, width: Option<Pixels>, window: &Window) -> Option<(Taken, Option<Pixels>)> {
        let lines = window
            .text_system()
            .shape_text(self.text.clone(), self.font_size, &self.runs, width, None)
            .ok()?;
        let mut taken = Taken::default();
        let mut better = None;
        for line in &lines {
            let size = line.size(self.line_height);
            taken.size.height += size.height;
            taken.size.width = taken.size.width.max(size.width).ceil();
            let mut start = px(0.);
            for boundary in line.wrap_boundaries() {
                let glyph = &line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix];
                let x = |end: usize| line.unwrapped_layout.x_for_index(end) - start;
                if better.is_none() {
                    better = belongs_to_next(&line.text, glyph.index).map(|end| x(end) - px(0.5));
                }
                let words = line.text[..glyph.index].trim_end().len();
                taken.longest = taken.longest.max(x(words));
                start = glyph.position.x;
            }
            taken.longest = taken.longest.max(line.unwrapped_layout.width - start);
        }
        Some((taken, better))
    }
}

pub enum Set {
    /// One line that may end with an ellipsis, as GPUI sets it.
    Plain(AnyElement),
    Paragraph,
}

/// A paragraph at the right keeps its lines starting under each other, and
/// its longest line reaches the edge. GPUI would count the space at the end of
/// a line, which leaves both edges ragged.
fn lined_up<T>(window: &mut Window, draw: impl FnOnce(&mut Window) -> T) -> T {
    let left = (window.text_style().text_align == TextAlign::Right).then(|| TextStyleRefinement {
        text_align: Some(TextAlign::Left),
        ..Default::default()
    });
    window.with_text_style(left, draw)
}

impl IntoElement for Prose {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Prose {
    type RequestLayoutState = Set;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Set) {
        let style = window.text_style();
        if style.white_space != WhiteSpace::Normal
            || style.text_overflow.is_some()
            || style.line_clamp.is_some()
        {
            let mut text = self.styled.take().expect("one layout").into_any_element();
            return (text.request_layout(window, cx), Set::Plain(text));
        }
        let setting = self.setting(&style, window.rem_size());
        let squeezed = Cell::new(false);
        let id = window.request_measured_layout(
            Default::default(),
            move |known: Size<Option<Pixels>>, room, window, _| {
                let room = match known.width {
                    Some(width) => AvailableSpace::Definite(width),
                    None => room.width,
                };
                let width = match room {
                    AvailableSpace::Definite(width) if width > px(0.) => Some(width),
                    // What holds the text may have no width at all. The layout
                    // engine keeps the answer and takes its height for every
                    // width that is the same, so both are those of whole
                    // words, not a letter a line in the width of all of them.
                    AvailableSpace::Definite(_) => {
                        squeezed.set(true);
                        Some(setting.narrowest(window))
                    }
                    AvailableSpace::MinContent if squeezed.get() => Some(setting.narrowest(window)),
                    _ => None,
                };
                let setting = setting.clone().filled(width, window);
                setting.fit(width, window).1.size
            },
        );
        (id, Set::Paragraph)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        set: &mut Set,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if let Set::Plain(text) = set {
            text.prepaint(window, cx);
            return None;
        }
        let style = window.text_style();
        let room = bounds.size.width;
        let setting = self
            .setting(&style, window.rem_size())
            .filled(Some(room), window);
        if self.named {
            self.styled = Some(StyledText::new(setting.text.clone()));
        }
        let (width, set) = setting.fit(Some(room), window);
        let width = width.unwrap_or(room);
        let mut text = self.styled.take().expect("one layout").into_any_element();
        let space = size(AvailableSpace::Definite(width), AvailableSpace::MinContent);
        let taken = lined_up(window, |window| text.layout_as_root(space, window, cx));
        // The text is aligned within its own box, so the box is as well.
        let aside = (room - taken.width).max(px(0.));
        let aside = match style.text_align {
            TextAlign::Left => px(0.),
            TextAlign::Center => aside / 2.,
            TextAlign::Right => (room - set.longest).max(px(0.)),
        };
        lined_up(window, |window| {
            text.prepaint_at(bounds.origin + point(aside, px(0.)), window, cx);
        });
        Some(text)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        set: &mut Set,
        text: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        match (set, text) {
            (Set::Plain(text), _) => text.paint(window, cx),
            (_, Some(text)) => lined_up(window, |window| text.paint(window, cx)),
            _ => {}
        }
    }
}

/// A stretch of text with one look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    pub range: Range<usize>,
    pub selected: bool,
    pub live: bool,
}

/// Splits a selection and the live words, which may overlap, into stretches
/// that do not, as a styled text needs them.
pub fn layers(selected: Option<Range<usize>>, live: Option<Range<usize>>) -> Vec<Layer> {
    let within = |range: &Option<Range<usize>>, at: usize| {
        range.as_ref().is_some_and(|range| range.contains(&at))
    };
    let mut edges: Vec<usize> = [&selected, &live]
        .into_iter()
        .flatten()
        .flat_map(|range| [range.start, range.end])
        .collect();
    edges.sort_unstable();
    edges.dedup();
    edges
        .windows(2)
        .map(|edge| Layer {
            range: edge[0]..edge[1],
            selected: within(&selected, edge[0]),
            live: within(&live, edge[0]),
        })
        .filter(|layer| layer.selected || layer.live)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line that ends where the break belongs, or None for a good break.
    fn mended<'a>(line: &'a str, next: &str) -> Option<&'a str> {
        let text = format!("{line}{next}");
        belongs_to_next(&text, line.len()).map(|end| line[..end].trim_end())
    }

    #[test]
    fn a_line_never_begins_with_what_closes_the_one_before() {
        for mark in ["?", "!", ")", "»", "”", "…", "; then"] {
            assert_eq!(
                mended("before customers do", mark),
                Some("before customers do")
            );
        }
        assert_eq!(mended("«Подсказать", "»?"), Some("«Подсказать"));
        assert_eq!(mended("before customers ", "do?"), None);
        assert_eq!(mended("before ", "(maybe)"), None);
        assert_eq!(mended("", "?"), None);
    }

    #[test]
    fn a_dash_and_a_dot_stay_with_the_words_before_them() {
        assert_eq!(mended("Вы ", "— рябь"), Some("Вы"));
        assert_eq!(mended("quickest ", "· 60 MB"), Some("quickest"));
        assert_eq!(mended("a well", "-known"), None);
    }

    #[test]
    fn a_russian_line_does_not_end_with_a_preposition() {
        assert_eq!(
            mended("за это плату. С ", "локальным ИИ"),
            Some("за это плату. С")
        );
        assert_eq!(mended("приложений к ", "микрофону"), Some("приложений к"));
        assert_eq!(mended("файлы (на ", "диске)"), Some("файлы (на"));
        assert_eq!(mended("спросите о чём ", "угодно"), None);
        // English does end lines with short words.
        assert_eq!(mended("listen to ", "it"), None);
    }

    #[test]
    fn a_long_name_fills_its_lines_and_breaks_after_a_joint() {
        assert!(holds_long_name("Use lmstudio-community/qwen3:235b"));
        assert!(!holds_long_name("gpt-5.4-mini · well-known"));
        assert!(!holds_long_name("Достопримечательности"));
        let lines = |name: &str, room: f32| filled(name, room, |at| at as f32);
        let name = "publisher/very-long-model-name:8b";
        assert_eq!(lines(name, 40.), name);
        assert_eq!(lines(name, 26.), "publisher/very-long-model-\nname:8b");
        assert_eq!(lines(name, 12.), "publisher/\nvery-long-\nmodel-\nname:8b");
        assert_eq!(
            lines("community-model-q4_k_m", 20.),
            "community-model-\nq4_k_m"
        );
        assert_eq!(
            lines("some_model_with_a_long_name", 12.),
            "some_model_\nwith_a_long_\nname"
        );
        // A part that is too long for a line breaks as it did.
        assert_eq!(
            lines("very/longwithoutajoint", 8.),
            "very/\nlongwithoutajoint"
        );
    }

    #[test]
    fn a_paragraph_can_be_as_narrow_as_its_longest_word() {
        let width = |line: &str, named| longest_word(line, named, |at| at as f32);
        assert_eq!(width("Save only the summary", false), 7.);
        assert_eq!(width("transcript and summary", false), 11.);
        assert_eq!(width("Shortcuts", false), 9.);
        assert_eq!(width("", false), 0.);
        // A long name is no wider than its longest part.
        let name = "On this PC · publisher/very-long-model:8b";
        assert_eq!(width(name, false), 28.);
        assert_eq!(width(name, true), 10.);
    }

    #[test]
    fn a_number_keeps_its_unit() {
        assert_eq!(mended("download of 487 ", "MB"), Some("download of 487"));
        assert_eq!(mended("около 1,2 ", "ГБ памяти"), Some("около 1,2"));
        assert_eq!(mended("in 2026 ", "people came"), None);
        assert_eq!(mended("Step 1 ", "/ 5"), None);
    }

    #[test]
    fn a_selection_across_live_words_keeps_both_looks() {
        let layer = |range, selected, live| Layer {
            range,
            selected,
            live,
        };
        assert_eq!(
            layers(Some(2..9), Some(6..12)),
            [
                layer(2..6, true, false),
                layer(6..9, true, true),
                layer(9..12, false, true),
            ]
        );
        // Words between the two stay plain.
        assert_eq!(
            layers(Some(0..2), Some(6..8)),
            [layer(0..2, true, false), layer(6..8, false, true)]
        );
        assert!(layers(None, None).is_empty());
    }
}
