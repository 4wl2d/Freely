//! How an approved answer stands in Freely Presentation. Other people see
//! that window, often small and through a compressed video. So the picture is
//! never covered, and the answer is set beside or under it the way the panel
//! reads it: the words to say first and larger, then the support, then the
//! points. The sizes are the Mac's.
use freely_desktop::answer_text::{blocks, without_marks, Part};
use freely_desktop::theme::Palette;
use gpui::{
    div, point, prelude::*, px, rgb, size, Bounds, Div, FontWeight, Pixels, SharedString, Size,
    TextRun, Window,
};

/// The size the window opens in, which the sizes below belong to. They grow
/// and shrink with it.
pub(super) const WINDOW: [f32; 2] = [960., 540.];
const MARGIN: f32 = 24.;
const LEAD: f32 = 27.;
const BODY: f32 = 20.;
const CODE: f32 = 16.;
/// A long answer is set smaller, down to this share, before it is cut.
const SMALLEST: f32 = 0.76;
/// The share of the window an answer gets at least.
const ANSWER_SHARE: f32 = 0.34;
/// Longer lines are hard to follow on someone else's screen.
const MEASURE: f32 = 520.;
const MARK: f32 = 14.;
/// Every Windows has this font.
const MONOSPACE: &str = "Consolas";
/// The corners of a picture with an answer beside it.
pub(super) const CORNER: f32 = 10.;

/// Where everything stands, in points from the window's upper left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layout {
    pub(super) picture: Bounds<Pixels>,
    /// The room for an answer with Freely's mark under it.
    pub(super) answer: Option<Bounds<Pixels>>,
    pub(super) scale: f32,
}

fn place(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
}

fn fitted(aspect: f32, width: f32, height: f32) -> [f32; 2] {
    let width = width.min(height * aspect).max(1.);
    [width, width / aspect]
}

/// Fits a picture of `aspect` into the window, with room for an answer beside
/// or under it, wherever the picture stays larger. Neither covers the other.
pub(super) fn layout(window: Size<Pixels>, aspect: f32, answers: bool) -> Layout {
    let [width, height] = [window.width, window.height].map(|edge| f32::from(edge).max(1.));
    let scale = (width / WINDOW[0]).min(height / WINDOW[1]).clamp(0.6, 2.5);
    if !answers {
        let [wide, tall] = fitted(aspect, width, height);
        return Layout {
            picture: place((width - wide) / 2., (height - tall) / 2., wide, tall),
            answer: None,
            scale,
        };
    }
    let margin = MARGIN * scale;
    let least = (width * ANSWER_SHARE).max(200. * scale);
    let beside = fitted(aspect, width - least - 3. * margin, height - 2. * margin);
    // Under the picture, an answer has the whole width of the window.
    let under = (width / 640.).min(height / WINDOW[1]).clamp(0.6, 2.5);
    let low = (height * 0.38).max(150. * under);
    let above = fitted(aspect, width - 2. * margin, height - low - 3. * margin);
    if beside[0] >= above[0] {
        // Both stand in the middle, with the room that is left around them.
        let words = (width - beside[0] - 3. * margin).min(MEASURE * scale);
        let left = (width - beside[0] - margin - words) / 2.;
        let top = (height - beside[1]) / 2.;
        return Layout {
            picture: place(left, top, beside[0], beside[1]),
            answer: Some(place(
                left + beside[0] + margin,
                margin,
                words,
                height - 2. * margin,
            )),
            scale,
        };
    }
    let left = (width - above[0]) / 2.;
    Layout {
        picture: place(left, margin, above[0], above[1]),
        answer: Some(place(
            left,
            above[1] + 2. * margin,
            above[0].min(1.6 * MEASURE * under),
            height - above[1] - 3. * margin,
        )),
        scale: under,
    }
}

/// What a passage of an answer is.
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    /// The words to say now.
    Lead,
    Body,
    /// A point of a list, with its number if it has one.
    Point(Option<SharedString>),
    Code,
}

/// A paragraph of an answer.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Passage {
    kind: Kind,
    text: SharedString,
    /// More room above it than between two lines of a list.
    apart: bool,
}

pub(super) fn passages(answer: &str) -> Vec<Passage> {
    let mut passages: Vec<Passage> = Vec::new();
    for block in blocks(answer) {
        let text = &answer[block.marker.end..block.range.end];
        let kind = match block.part {
            Part::Lead => Kind::Lead,
            Part::Body => Kind::Body,
            Part::Item => {
                let marker = answer[block.marker.clone()].trim_end();
                let numbered = marker.starts_with(|first: char| first.is_ascii_digit());
                Kind::Point(numbered.then(|| marker.to_owned().into()))
            }
            // The fences are marks for the panel, not words.
            Part::Code if text.trim_start().starts_with("```") => continue,
            Part::Code => Kind::Code,
        };
        let apart = block.apart
            || (kind == Kind::Code && passages.last().is_some_and(|last| last.kind != kind));
        let text = if kind == Kind::Code {
            text.to_owned()
        } else {
            without_marks(text)
        };
        // Nothing is left of a line that only drew a table.
        if kind != Kind::Code && text.trim().is_empty() {
            continue;
        }
        passages.push(Passage {
            kind,
            text: text.into(),
            apart,
        });
    }
    if passages.is_empty() {
        // Nothing but marks was approved, and others see what was approved.
        passages.push(Passage {
            kind: Kind::Body,
            text: answer.trim().to_owned().into(),
            apart: false,
        });
    }
    passages
}

fn length(passages: &[Passage]) -> usize {
    passages
        .iter()
        .map(|passage| passage.text.chars().count())
        .sum()
}

/// The first `letters` letters of an answer, with a sign that it goes on. It
/// ends after a whole word, unless that is a very long one, as in a text
/// that is written without spaces.
fn cut(passages: &[Passage], letters: usize) -> Vec<Passage> {
    const LONG_WORD: usize = 24;
    let goes_on = |text: &str| -> SharedString {
        let text = text.trim_end_matches(|last: char| {
            last.is_whitespace() || ['.', ',', ':', ';'].contains(&last)
        });
        format!("{text}…").into()
    };
    let mut left = letters;
    let mut kept: Vec<Passage> = Vec::new();
    for passage in passages {
        let end = passage.text.char_indices().nth(left).map(|(end, _)| end);
        let Some(end) = end else {
            left -= passage.text.chars().count();
            kept.push(passage.clone());
            continue;
        };
        let mut text = &passage.text[..end];
        if !passage.text[end..].starts_with(char::is_whitespace) {
            let space = text.rfind(char::is_whitespace).unwrap_or(0);
            if text[space..].chars().count() <= LONG_WORD {
                text = &text[..space];
            }
        }
        // The mark of a point never stands without words.
        match kept.last_mut() {
            Some(last) if text.is_empty() => last.text = goes_on(&last.text),
            _ => kept.push(Passage {
                text: goes_on(text),
                ..passage.clone()
            }),
        }
        break;
    }
    kept
}

/// The most of `all` that `fits`, if less of it always fits better.
fn most(all: usize, mut fits: impl FnMut(usize) -> bool) -> usize {
    let (mut fitting, mut too_much) = (1, all + 1);
    while too_much - fitting > 1 {
        let middle = usize::midpoint(fitting, too_much);
        if fits(middle) {
            fitting = middle;
        } else {
            too_much = middle;
        }
    }
    fitting
}

impl Passage {
    /// The type size and the height of a line at `scale`.
    fn sizes(&self, scale: f32) -> [f32; 2] {
        let (size, line) = match self.kind {
            Kind::Lead => (LEAD, 1.24),
            Kind::Code => (CODE, 1.35),
            Kind::Body | Kind::Point(_) => (BODY, 1.34),
        };
        [size * scale, (size * line * scale).round()]
    }

    /// The room before the words of a point.
    fn indent(&self, scale: f32) -> f32 {
        match &self.kind {
            Kind::Point(Some(_)) => 1.5 * BODY * scale,
            Kind::Point(None) => BODY * scale,
            _ => 0.,
        }
    }

    fn above(&self, scale: f32) -> f32 {
        match (&self.kind, self.apart) {
            (_, true) => 0.6 * BODY * scale,
            (Kind::Point(_), false) => 0.35 * BODY * scale,
            _ => 0.,
        }
    }

    fn height(&self, width: f32, scale: f32, window: &Window) -> f32 {
        let [size, line] = self.sizes(scale);
        let mut font = window.text_style().font();
        match self.kind {
            Kind::Lead => font.weight = FontWeight::SEMIBOLD,
            Kind::Code => font.family = MONOSPACE.into(),
            _ => {}
        }
        let run = TextRun {
            len: self.text.len(),
            font,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let room = (width - self.indent(scale)).max(1.);
        let shaped = window.text_system().shape_text(
            self.text.clone(),
            px(size),
            &[run],
            Some(px(room)),
            None,
        );
        let lines = shaped.map_or(1, |lines| {
            lines
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum()
        });
        lines as f32 * line
    }

    fn draw(&self, first: bool, scale: f32, palette: Palette) -> Div {
        let [size, line] = self.sizes(scale);
        let mark = match &self.kind {
            Kind::Point(number) => Some(number.clone().unwrap_or_else(|| "•".into())),
            _ => None,
        };
        div()
            .flex()
            .when(!first, |row| row.pt(px(self.above(scale))))
            .text_size(px(size))
            .line_height(px(line))
            .when(self.kind == Kind::Lead, |row| {
                row.font_weight(FontWeight::SEMIBOLD)
            })
            .when(self.kind == Kind::Code, |row| row.font_family(MONOSPACE))
            .children(mark.map(|mark| {
                div()
                    .flex_none()
                    .w(px(self.indent(scale)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.insight))
                    .child(mark)
            }))
            .child(div().flex_1().min_w_0().child(self.text.clone()))
    }
}

/// An answer set for the room it has.
#[derive(Clone, Debug)]
pub(super) struct Set {
    passages: Vec<Passage>,
    /// The size its words are drawn in, and of the mark under it.
    share: f32,
    scale: f32,
    height: f32,
    /// Others see only how it begins.
    pub(super) cut: bool,
}

/// Sets an answer in `room`: smaller if it is long, and then only its
/// beginning.
pub(super) fn set(all: &[Passage], room: Size<Pixels>, scale: f32, window: &Window) -> Set {
    // No window has room for more, and measuring it all takes time.
    const MOST: usize = 8_000;
    let long = (length(all) > MOST).then(|| cut(all, MOST));
    let mut passages = long.as_deref().unwrap_or(all).to_vec();
    let mut short = long.is_some();
    let width = f32::from(room.width);
    let tall = f32::from(room.height) - foot(scale);
    let height = |passages: &[Passage], share: f32| -> f32 {
        let scale = scale * share;
        let words = passages.iter().enumerate().map(|(index, passage)| {
            let above = if index == 0 { 0. } else { passage.above(scale) };
            above + passage.height(width, scale, window)
        });
        words.sum()
    };
    let mut share = 1.;
    let mut words = height(&passages, share);
    while words > tall && share > SMALLEST {
        share = (share - 0.04_f32).max(SMALLEST);
        words = height(&passages, share);
    }
    if words > tall {
        let kept = most(length(&passages), |kept| {
            height(&cut(&passages, kept), share) <= tall
        });
        passages = cut(&passages, kept);
        words = height(&passages, share).min(tall);
        short = true;
    }
    Set {
        passages,
        share: share * scale,
        scale,
        height: words,
        cut: short,
    }
}

/// The mark under an answer, with the room above it.
fn foot(scale: f32) -> f32 {
    (MARK + 0.7 * MARGIN) * scale
}

impl Set {
    /// Where the picture and the answer stand: beside each other they share
    /// their upper edge, or the middle when the words are the higher ones.
    pub(super) fn settle(&self, layout: Layout, room: Bounds<Pixels>) -> [Bounds<Pixels>; 2] {
        let mut picture = layout.picture;
        let mut answer = room;
        let all = px(self.height + foot(self.scale));
        let spare = (room.size.height - all) / 2.;
        if picture.right() > room.left() {
            picture.origin.y += spare;
            answer.origin.y += spare;
            answer.size.height = all;
        } else if all <= picture.size.height {
            answer.origin.y = picture.top();
            answer.size.height = picture.size.height;
        } else {
            answer.origin.y += spare;
            answer.size.height = all;
        }
        [picture, answer]
    }

    /// The words from the top of their place, and Freely's mark at its foot.
    pub(super) fn draw(&self, palette: Palette) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_between()
            .overflow_hidden()
            .text_color(rgb(palette.ink))
            .child(
                div().flex().flex_col().flex_none().children(
                    self.passages
                        .iter()
                        .enumerate()
                        .map(|(index, passage)| passage.draw(index == 0, self.share, palette)),
                ),
            )
            .child(mark(MARK * self.scale, palette.accent))
    }
}

/// Freely's mark: five bars of a voice.
fn mark(height: f32, color: u32) -> Div {
    let (bar, step) = (0.15625 * height, 0.28125 * height);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(step - bar))
        .h(px(height))
        .children([0.3125, 0.625, 1., 0.625, 0.3125].map(|tall| {
            div()
                .w(px(bar))
                .h(px(tall * height))
                .rounded(px(bar / 2.))
                .bg(rgb(color))
        }))
}

/// What stands in the window while there is nothing to show: a low sun on a
/// quiet horizon, and one line that says so.
pub(super) fn empty(words: &'static str, scale: f32, palette: Palette) -> Div {
    let radius = 30. * scale;
    div()
        .size_full()
        .relative()
        .child(
            // The sky ends at the horizon, which leaves half of the sun.
            div()
                .absolute()
                .inset_0()
                .bottom_1_2()
                .flex()
                .justify_center()
                .items_end()
                .child(
                    div().h(px(radius)).overflow_hidden().child(
                        div()
                            .size(px(2. * radius))
                            .rounded(px(radius))
                            .bg(rgb(palette.insight_fill)),
                    ),
                ),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .top_1_2()
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .w_1_2()
                        .h(px((1.5 * scale).max(1.)))
                        .bg(rgb(palette.outline)),
                )
                .child(
                    div()
                        .mt(px(28. * scale))
                        .px(px(MARGIN * scale))
                        .text_center()
                        .text_size(px(18. * scale))
                        .line_height(px(25. * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(palette.muted))
                        .child(words),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(width: f32, height: f32, aspect: f32) -> Layout {
        layout(size(px(width), px(height)), aspect, true)
    }

    fn apart(layout: Layout) -> bool {
        let answer = layout.answer.unwrap();
        layout.picture.right() <= answer.left() || layout.picture.bottom() <= answer.top()
    }

    #[test]
    fn the_answer_never_covers_the_picture() {
        for [width, height] in [[960., 540.], [360., 240.], [420., 900.], [2560., 1080.]] {
            for aspect in [16. / 9., 0.56, 3.2, 1.] {
                let layout = room(width, height, aspect);
                assert!(apart(layout), "{width} × {height}, {aspect}");
                assert!(layout.picture.size.width >= px(1.));
            }
        }
    }

    #[test]
    fn the_answer_stands_where_the_picture_stays_larger() {
        let wide = room(960., 540., 16. / 9.);
        assert!(wide.picture.right() < wide.answer.unwrap().left());
        let high = room(420., 900., 16. / 9.);
        assert!(high.picture.bottom() < high.answer.unwrap().top());
        // Alone the picture has the whole window.
        let alone = layout(size(px(960.), px(540.)), 16. / 9., false);
        assert_eq!(alone.picture, place(0., 0., 960., 540.));
    }

    #[test]
    fn an_answer_reads_as_words_and_points() {
        let set = passages("Say this.\n\nBecause:\n- first\n2. second\n```\nlet a = 1;\n```");
        let kinds: Vec<_> = set.iter().map(|passage| passage.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                Kind::Lead,
                Kind::Body,
                Kind::Point(None),
                Kind::Point(Some("2.".into())),
                Kind::Code
            ]
        );
        assert_eq!(set[2].text.as_ref(), "first");
        // The panel fades the marks of strong words. Others get the words
        // alone, and code as it was written.
        let set = passages("**Say** this.\n- a **strong** point\n```\nlet a = b ** c ** d;\n```");
        let words: Vec<_> = set.iter().map(|passage| passage.text.as_ref()).collect();
        assert_eq!(
            words,
            ["Say this.", "a strong point", "let a = b ** c ** d;"]
        );
        let set = passages("### Costs\n\n| Part | Cost |\n|---|---|\n| Queue | *none* |");
        let words: Vec<_> = set.iter().map(|passage| passage.text.as_ref()).collect();
        assert_eq!(words, ["Costs", "Part · Cost", "Queue · none"]);
        let set = passages("```\n**kwargs**\n\n| a |\n```");
        assert_eq!(set.len(), 3);
        assert_eq!(set[0].text.as_ref(), "**kwargs**");
        // What was approved is shown, whatever it is.
        assert_eq!(passages("```\n```")[0].text.as_ref(), "```\n```");
    }

    #[test]
    fn a_long_answer_ends_after_a_whole_word() {
        let all = passages("One two three four.\n- point");
        assert_eq!(cut(&all, 9).last().unwrap().text.as_ref(), "One two…");
        assert_eq!(
            cut(&all, 13).last().unwrap().text.as_ref(),
            "One two three…"
        );
        // The mark of a point never stands without words.
        assert_eq!(cut(&all, 20).len(), 1);
        assert_eq!(most(10, |kept| kept <= 7), 7);
    }
}
