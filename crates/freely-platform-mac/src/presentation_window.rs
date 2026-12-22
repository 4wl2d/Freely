//! Passive meeting-share output for a validated source frame and approved text.
//!
//! Other people see this window, often small and through a compressed video.
//! So it is one flat colour, the picture is never covered, and an approved
//! answer stands beside or under it the way the panel sets it: the words to
//! say first and larger, then the support, then the points.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSFontAttributeName, NSFontWeight, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage,
    NSImageAlignment, NSImageCacheMode, NSImageScaling, NSImageView, NSLineBreakMode,
    NSLineBreakStrategy, NSMutableParagraphStyle, NSPanel, NSParagraphStyleAttributeName,
    NSTextAlignment, NSTextField, NSTextTab, NSView, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::CFData;
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSDictionary,
    NSMutableAttributedString, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString,
};
use objc2_quartz_core::CATransaction;
use std::cell::{Cell, RefCell};

const MAX_FRAME_EDGE: usize = 2048;
const MAX_FRAME_BYTES: usize = MAX_FRAME_EDGE * MAX_FRAME_EDGE * 4;
const WINDOW: [f64; 2] = [960.0, 540.0];

// Participants see this window, so it always uses the dark Daybreak
// palette (freely_desktop::theme::Palette::DARK) whatever the local
// appearance.
const CANVAS: u32 = 0x071d27;
const OUTLINE: u32 = 0x2f5a66;
const INK: u32 = 0xf1f8f7;
const MUTED: u32 = 0xc5d7db;
const ACCENT: u32 = 0x79ecd9;
const INSIGHT: u32 = 0xffc7a3;
const SUN: u32 = 0xff9568;

// Sizes in points in a window of the first size. They grow and shrink with
// the window.
const MARGIN: f64 = 24.0;
const LEAD: f64 = 27.0;
const BODY: f64 = 20.0;
const CODE: f64 = 16.0;
/// A long answer is set smaller, down to this share, before it is cut.
const SMALLEST: f64 = 0.76;
/// The share of the window an answer gets at least.
const ANSWER_SHARE: f64 = 0.34;
/// Longer lines are hard to follow on someone else's screen.
const MEASURE: f64 = 520.0;
const MARK: f64 = 14.0;
const PICTURE_CORNER: f64 = 10.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PresentationWindowError {
    #[error("The presentation window is hidden or closed.")]
    Inactive,
    #[error("The presentation source frame has invalid dimensions or stride.")]
    InvalidFrame,
    #[error("macOS could not render the presentation source frame.")]
    ImageCreation,
}

/// What a passage of an approved answer is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PassageKind {
    /// The words to say now.
    Lead,
    Body,
    /// A point of a list, with its number if it has one.
    Point(Option<String>),
    Code,
}

/// A paragraph of an approved answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Passage {
    pub kind: PassageKind,
    pub text: String,
    /// More room above it than between two lines of a list.
    pub apart: bool,
}

/// A rectangle from its lower left corner: x, y, width, height.
type Place = [f64; 4];

/// Where everything stands in a window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    picture: Place,
    /// The room for an answer, above the mark.
    answer: Option<Place>,
    scale: f64,
}

fn fitted(aspect: f64, room: [f64; 2]) -> [f64; 2] {
    let width = room[0].min(room[1] * aspect).max(1.0);
    [width, width / aspect]
}

/// Fits a picture of `aspect` into a window, with room for an answer beside
/// or under it, wherever the picture stays larger. Neither covers the other.
fn layout(window: [f64; 2], aspect: f64, answers: bool) -> Layout {
    let [width, height] = window;
    let scale = (width / WINDOW[0]).min(height / WINDOW[1]).clamp(0.6, 2.5);
    if !answers {
        let [wide, tall] = fitted(aspect, window);
        return Layout {
            picture: [(width - wide) / 2.0, (height - tall) / 2.0, wide, tall],
            answer: None,
            scale,
        };
    }
    let margin = MARGIN * scale;
    let least = (width * ANSWER_SHARE).max(200.0 * scale);
    let beside = fitted(
        aspect,
        [width - least - 3.0 * margin, height - 2.0 * margin],
    );
    // Under the picture, an answer has the whole width of the window.
    let under = (width / 640.0).min(height / WINDOW[1]).clamp(0.6, 2.5);
    let low = (height * 0.38).max(150.0 * under);
    let above = fitted(aspect, [width - 2.0 * margin, height - low - 3.0 * margin]);
    if beside[0] >= above[0] {
        // Both stand in the middle, with the room that is left around them.
        let words = (width - beside[0] - 3.0 * margin).min(MEASURE * scale);
        let left = (width - beside[0] - margin - words) / 2.0;
        let bottom = (height - beside[1]) / 2.0;
        return Layout {
            picture: [left, bottom, beside[0], beside[1]],
            answer: Some([
                left + beside[0] + margin,
                margin,
                words,
                height - 2.0 * margin,
            ]),
            scale,
        };
    }
    let left = (width - above[0]) / 2.0;
    Layout {
        picture: [left, height - margin - above[1], above[0], above[1]],
        answer: Some([
            left,
            margin,
            above[0].min(1.6 * MEASURE * under),
            height - above[1] - 3.0 * margin,
        ]),
        scale: under,
    }
}

fn rect([x, y, width, height]: Place) -> NSRect {
    NSRect::new(
        NSPoint::new(x.round(), y.round()),
        NSSize::new(width.round(), height.round()),
    )
}

/// A rounded, filled shape.
fn shape(mtm: MainThreadMarker, color: u32) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setBackgroundColor(Some(&srgb(color).CGColor()));
    }
    view
}

fn place(view: &NSView, at: Place, corner: f64) {
    view.setFrame(rect(at));
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(corner);
    }
}

/// Freely's mark: five bars of a voice.
struct MarkView {
    view: Retained<NSView>,
    bars: [Retained<NSView>; 5],
}

impl MarkView {
    fn new(mtm: MainThreadMarker) -> Self {
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        let bars = std::array::from_fn(|_| {
            let bar = shape(mtm, ACCENT);
            view.addSubview(&bar);
            bar
        });
        Self { view, bars }
    }

    fn place(&self, x: f64, y: f64, height: f64) {
        const HEIGHTS: [f64; 5] = [0.3125, 0.625, 1.0, 0.625, 0.3125];
        let (bar, step) = (0.15625 * height, 0.28125 * height);
        self.view.setFrame(NSRect::new(
            NSPoint::new(x, y),
            NSSize::new(4.0 * step + bar, height),
        ));
        for (index, view) in self.bars.iter().enumerate() {
            let tall = HEIGHTS[index] * height;
            view.setFrame(NSRect::new(
                NSPoint::new(index as f64 * step, (height - tall) / 2.0),
                NSSize::new(bar, tall),
            ));
            if let Some(layer) = view.layer() {
                layer.setCornerRadius(bar / 2.0);
            }
        }
    }
}

/// What stands in the window while there is nothing to show: a low sun on a
/// quiet horizon, and one line that says so.
struct Empty {
    view: Retained<NSView>,
    line: Retained<NSView>,
    sky: Retained<NSView>,
    sun: Retained<NSView>,
    words: Retained<NSTextField>,
}

impl Empty {
    fn new(mtm: MainThreadMarker) -> Self {
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        // The sky ends at the horizon, which leaves half of the sun.
        let sky = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        sky.setWantsLayer(true);
        if let Some(layer) = sky.layer() {
            layer.setMasksToBounds(true);
        }
        let sun = shape(mtm, SUN);
        sky.addSubview(&sun);
        let line = shape(mtm, OUTLINE);
        let words = label(mtm);
        words.setAlignment(NSTextAlignment::Center);
        words.setTextColor(Some(&srgb(MUTED)));
        for part in [&*sky, &*line] {
            view.addSubview(part);
        }
        view.addSubview(&words);
        Self {
            view,
            line,
            sky,
            sun,
            words,
        }
    }

    fn place(&self, [width, height]: [f64; 2], scale: f64) {
        self.view.setFrame(rect([0.0, 0.0, width, height]));
        let radius = 30.0 * scale;
        let horizon = (height * 0.5).round();
        let long = (width * 0.5).round();
        place(
            &self.sky,
            [width / 2.0 - radius, horizon, 2.0 * radius, radius],
            0.0,
        );
        place(
            &self.sun,
            [0.0, -radius, 2.0 * radius, 2.0 * radius],
            radius,
        );
        let thin = (1.5 * scale).max(1.0);
        self.line.setFrame(NSRect::new(
            NSPoint::new((width - long) / 2.0, horizon - thin),
            NSSize::new(long, thin),
        ));
        let size = 18.0 * scale;
        self.words
            .setFont(Some(&font(size, unsafe { NSFontWeightMedium })));
        place(
            &self.words,
            [
                MARGIN * scale,
                horizon - 28.0 * scale - 1.4 * size,
                width - 2.0 * MARGIN * scale,
                1.4 * size,
            ],
            0.0,
        );
    }
}

fn label(mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
    label.setEditable(false);
    label.setSelectable(false);
    label
}

fn font(size: f64, weight: NSFontWeight) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight)
}

/// One run of text in a paragraph.
fn run(
    text: &str,
    font: &NSFont,
    color: u32,
    style: &NSMutableParagraphStyle,
) -> Retained<NSAttributedString> {
    let color = srgb(color);
    // SAFETY: these are the framework's own constant attribute names.
    let keys: [&NSAttributedStringKey; 3] = unsafe {
        [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ]
    };
    let values: [&AnyObject; 3] = [font.as_ref(), color.as_ref(), style.as_ref()];
    let attributes = NSDictionary::from_slices(&keys, &values);
    // SAFETY: each value has the type its attribute name asks for.
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&attributes),
        )
    }
}

/// An answer as it is set at `scale`.
fn typeset(passages: &[Passage], scale: f64) -> Retained<NSAttributedString> {
    let text = NSMutableAttributedString::new();
    let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
    for (index, passage) in passages.iter().enumerate() {
        let (size, line, weight) = match passage.kind {
            PassageKind::Lead => (LEAD, 1.02, semibold),
            PassageKind::Code => (CODE, 1.1, regular),
            PassageKind::Body | PassageKind::Point(_) => (BODY, 1.08, regular),
        };
        let size = size * scale;
        let style = NSMutableParagraphStyle::new();
        style.setLineHeightMultiple(line);
        style.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        style.setLineBreakStrategy(NSLineBreakStrategy::PushOut);
        if index > 0 {
            style.setParagraphSpacingBefore(match (&passage.kind, passage.apart) {
                (_, true) => 0.6 * BODY * scale,
                (PassageKind::Point(_), false) => 0.35 * BODY * scale,
                _ => 0.0,
            });
            text.appendAttributedString(&run("\n", &font(size, regular), INK, &style));
        }
        let words = if passage.kind == PassageKind::Code {
            NSFont::userFixedPitchFontOfSize(size).unwrap_or_else(|| font(size, regular))
        } else {
            font(size, weight)
        };
        if let PassageKind::Point(number) = &passage.kind {
            let indent = if number.is_some() { 1.5 } else { 1.0 } * size;
            // SAFETY: the options of a tab without terminators are empty.
            let tab = unsafe {
                NSTextTab::initWithTextAlignment_location_options(
                    NSTextTab::alloc(),
                    NSTextAlignment::Left,
                    indent,
                    &NSDictionary::new(),
                )
            };
            style.setTabStops(Some(&NSArray::from_retained_slice(&[tab])));
            style.setHeadIndent(indent);
            let mark = number.as_deref().unwrap_or("•");
            text.appendAttributedString(&run(
                &format!("{mark}\t"),
                &font(size, semibold),
                INSIGHT,
                &style,
            ));
        }
        // Lines of one passage stay together.
        let lines = passage.text.replace('\n', "\u{2028}");
        text.appendAttributedString(&run(&lines, &words, INK, &style));
    }
    Retained::into_super(text)
}

/// How much of an answer there is to show.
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
    let goes_on = |text: &str| {
        let text = text.trim_end_matches(|last: char| {
            last.is_whitespace() || ['.', ',', ':', ';'].contains(&last)
        });
        format!("{text}…")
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
fn most(all: usize, fits: impl Fn(usize) -> bool) -> usize {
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

struct Surface {
    root: Retained<NSView>,
    image: Retained<NSImageView>,
    answer: Retained<NSTextField>,
    mark: MarkView,
    empty: Empty,
    passages: RefCell<Vec<Passage>>,
}

impl Surface {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Self {
        let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
        root.setWantsLayer(true);
        if let Some(layer) = root.layer() {
            layer.setBackgroundColor(Some(&srgb(CANVAS).CGColor()));
            layer.setOpaque(true);
        }

        let image = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
        image.setImageScaling(NSImageScaling::ScaleAxesIndependently);
        image.setImageAlignment(NSImageAlignment::AlignCenter);
        image.setEditable(false);
        image.setWantsLayer(true);
        if let Some(layer) = image.layer() {
            layer.setMasksToBounds(true);
        }

        let answer = label(mtm);
        let mark = MarkView::new(mtm);
        let empty = Empty::new(mtm);
        root.addSubview(&empty.view);
        root.addSubview(&image);
        root.addSubview(&answer);
        root.addSubview(&mark.view);
        let surface = Self {
            root,
            image,
            answer,
            mark,
            empty,
            passages: RefCell::default(),
        };
        surface.arrange();
        surface
    }

    /// Puts everything in its place for the window, the picture and the
    /// answer there are now.
    fn arrange(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let size = self.root.bounds().size;
        let window = [size.width.max(1.0), size.height.max(1.0)];
        let picture = self.image.image().map(|image| image.size());
        let passages = self.passages.borrow();
        let aspect = picture.map_or(16.0 / 9.0, |size| {
            size.width.max(1.0) / size.height.max(1.0)
        });
        let answers = picture.is_some() && !passages.is_empty();
        if !answers {
            // An answer that was taken away does not stay in a hidden view.
            self.answer.setStringValue(ns_string!(""));
        }
        let layout = layout(window, aspect, answers);
        self.empty.view.setHidden(picture.is_some());
        self.empty.place(window, layout.scale);
        let corner = if answers {
            PICTURE_CORNER * layout.scale
        } else {
            0.0
        };
        place(&self.image, layout.picture, corner);
        self.answer.setHidden(!answers);
        self.mark.view.setHidden(!answers);
        if let Some(room) = layout.answer {
            self.place_answer(&passages, layout, room, corner);
        }
        CATransaction::commit();
    }

    /// Sets the answer in the room there is: smaller if it is long, and then
    /// only its beginning. The mark stands under it.
    fn place_answer(&self, passages: &[Passage], layout: Layout, room: Place, corner: f64) {
        // No window has room for more, and measuring it all takes time.
        const MOST: usize = 8_000;
        let long = (length(passages) > MOST).then(|| cut(passages, MOST));
        let passages = long.as_deref().unwrap_or(passages);
        let [x, y, width, tall] = room;
        let [left, bottom, wide, high] = layout.picture;
        let mark = MARK * layout.scale;
        let foot = mark + 0.7 * MARGIN * layout.scale;
        // A label keeps two points beside its words on each side.
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(width + 4.0, f64::MAX));
        let height = |passages: &[Passage], share: f64| {
            let text = typeset(passages, layout.scale * share);
            self.answer.setAttributedStringValue(&text);
            let cell = self.answer.cell();
            cell.map_or(0.0, |cell| cell.cellSizeForBounds(bounds).height.ceil())
        };
        let mut share = 1.0;
        let mut words = height(passages, share);
        while words > tall - foot && share > SMALLEST {
            share = (share - 0.04_f64).max(SMALLEST);
            words = height(passages, share);
        }
        if words > tall - foot {
            let kept = most(length(passages), |kept| {
                height(&cut(passages, kept), share) <= tall - foot
            });
            words = height(&cut(passages, kept), share).min(tall - foot);
        }
        let spare = (tall - words - foot) / 2.0;
        let (top, end) = if left + wide > x {
            // Under the picture. Both stand in the middle.
            place(&self.image, [left, bottom - spare, wide, high], corner);
            (y + tall - spare, y + spare)
        } else if words + foot <= high {
            // The words start and the mark ends where the picture does.
            (bottom + high, bottom)
        } else {
            (y + tall - spare, y + spare)
        };
        self.answer.setFrame(NSRect::new(
            NSPoint::new((x - 2.0).round(), (top - words).round()),
            NSSize::new((width + 4.0).ceil(), words),
        ));
        self.mark.place(x.round(), end.round(), mark);
    }

    fn set_answer(&self, answer: Vec<Passage>) {
        if *self.passages.borrow() != answer {
            *self.passages.borrow_mut() = answer;
            self.arrange();
        }
    }

    fn set_image(&self, image: Option<&NSImage>) {
        let size = |image: &NSImage| image.size();
        let before = self.image.image().map(|image| size(&image));
        self.image.setImage(image);
        if before != image.map(size) {
            self.arrange();
        }
    }

    fn clear(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.passages.borrow_mut().clear();
        self.image.setImage(None);
        self.arrange();
        self.root.setNeedsDisplay(true);
        self.root.display();
        CATransaction::commit();
        CATransaction::flush();
    }
}

struct CloseState {
    closed: Cell<bool>,
    surface: Surface,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CloseState]
    struct FreelyPresentationDelegate;

    unsafe impl NSObjectProtocol for FreelyPresentationDelegate {}

    unsafe impl NSWindowDelegate for FreelyPresentationDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            self.ivars().closed.set(true);
            self.ivars().surface.clear();
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            self.ivars().surface.arrange();
        }
    }
);

/// The owner calls `neutral` before a source replacement, loss or revocation.
/// All AppKit mutation belongs to the constructing main thread.
pub struct PresentationWindow {
    window: Retained<NSPanel>,
    delegate: Retained<FreelyPresentationDelegate>,
}

impl PresentationWindow {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(WINDOW[0], WINDOW[1]));
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // The Rust wrapper retains the window until its owner stops the output.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Freely Presentation"));
        crate::capture_privacy::protect(&window);
        window.setFloatingPanel(false);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setHidesOnDeactivate(false);
        window.setOpaque(true);
        window.setBackgroundColor(Some(&srgb(CANVAS)));
        window.setContentMinSize(NSSize::new(440.0, 280.0));
        window.center();

        let delegate = FreelyPresentationDelegate::alloc(mtm).set_ivars(CloseState {
            closed: Cell::new(false),
            surface: Surface::new(mtm, frame),
        });
        let delegate: Retained<FreelyPresentationDelegate> =
            unsafe { msg_send![super(delegate), init] };
        window.setContentView(Some(&delegate.ivars().surface.root));
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        Self { window, delegate }
    }

    pub fn show(&self) {
        if !self.is_closed() {
            self.window.orderFrontRegardless();
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.is_closed() && self.window.isVisible()
    }

    pub fn is_closed(&self) -> bool {
        self.delegate.ivars().closed.get()
    }

    pub fn set_frame(
        &self,
        width: usize,
        height: usize,
        stride: usize,
        bgra: Vec<u8>,
    ) -> Result<(), PresentationWindowError> {
        if !self.is_visible() {
            return Err(PresentationWindowError::Inactive);
        }
        if !valid_bgra(width, height, stride, bgra.len()) {
            self.neutral();
            return Err(PresentationWindowError::InvalidFrame);
        }
        let Some(image) = presentation_image(width, height, stride, &bgra) else {
            self.neutral();
            return Err(PresentationWindowError::ImageCreation);
        };
        drop(bgra);
        self.delegate.ivars().surface.set_image(Some(&image));
        self.window.displayIfNeeded();
        Ok(())
    }

    /// Shows an approved answer with the picture, or none.
    pub fn set_approved_answer(&self, answer: Option<Vec<Passage>>) {
        let surface = &self.delegate.ivars().surface;
        let answer = answer.filter(|_| self.is_visible() && surface.image.image().is_some());
        surface.set_answer(answer.unwrap_or_default());
        self.window.displayIfNeeded();
    }

    /// The line that stands in the window while there is nothing to show.
    pub fn set_empty_words(&self, words: &str) {
        let label = &self.delegate.ivars().surface.empty.words;
        let words = NSString::from_str(words);
        if label.stringValue() != words {
            label.setStringValue(&words);
        }
    }

    pub fn neutral(&self) {
        self.delegate.ivars().surface.clear();
    }

    pub fn hide(&self) {
        self.neutral();
        self.window.orderOut(None);
        CATransaction::flush();
    }
}

impl Drop for PresentationWindow {
    fn drop(&mut self) {
        self.hide();
        self.window.setDelegate(None);
    }
}

fn srgb(hex: u32) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((hex >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), 1.0)
}

fn valid_bgra(width: usize, height: usize, stride: usize, length: usize) -> bool {
    (1..=MAX_FRAME_EDGE).contains(&width)
        && (1..=MAX_FRAME_EDGE).contains(&height)
        && stride >= width * 4
        && stride.is_multiple_of(4)
        && length <= MAX_FRAME_BYTES
        && stride.checked_mul(height) == Some(length)
}

fn presentation_image(
    width: usize,
    height: usize,
    stride: usize,
    bgra: &[u8],
) -> Option<Retained<NSImage>> {
    // CFData owns a copy, which remains valid for every Core Graphics draw
    // even after the original source frame has been released.
    let data = CFData::from_bytes(bgra);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    // Core Graphics exports its sRGB name as a framework-owned constant.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // Layout, stride and backing length have been checked by set_frame.
    // ScreenCaptureKit delivers BGRA in little-endian order.
    let image = unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            stride,
            Some(&space),
            CGBitmapInfo(CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0),
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }?;
    let image = NSImage::initWithCGImage_size(
        NSImage::alloc(),
        &image,
        NSSize::new(width as f64, height as f64),
    );
    image.setCacheMode(NSImageCacheMode::Never);
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::{cut, layout, length, most, valid_bgra, Layout, Passage, PassageKind, WINDOW};

    #[test]
    fn window_delegate_registers_the_native_close_selector() {
        use objc2::{sel, ClassType};
        let class = super::FreelyPresentationDelegate::class();
        assert!(class.instance_method(sel!(windowWillClose:)).is_some());
        assert!(class.instance_method(sel!(windowDidResize:)).is_some());
    }

    #[test]
    fn an_answer_never_covers_the_picture() {
        for window in [[440.0, 280.0], WINDOW, [1920.0, 1080.0], [700.0, 1200.0]] {
            for aspect in [0.4, 1.0, 1.6, 16.0 / 9.0, 3.2] {
                let Layout {
                    picture: [x, y, width, height],
                    answer,
                    ..
                } = layout(window, aspect, true);
                let [left, bottom, wide, tall] = answer.expect("room for the answer");
                let apart = left >= x + width || bottom + tall <= y;
                assert!(apart, "{window:?} {aspect}");
                for [x, y, width, height] in [[x, y, width, height], [left, bottom, wide, tall]] {
                    assert!(x >= 0.0 && y >= 0.0, "{window:?} {aspect}");
                    assert!(x + width <= window[0] + 0.01 && y + height <= window[1] + 0.01);
                }
                assert!((width / height - aspect).abs() < 0.01);
                assert!(
                    wide >= 140.0 && tall >= 90.0,
                    "{window:?} {aspect} {wide} {tall}"
                );
            }
        }
    }

    #[test]
    fn a_long_answer_ends_after_a_whole_word() {
        let passage = |kind, text: &str| Passage {
            kind,
            text: text.into(),
            apart: false,
        };
        let answer = [
            passage(PassageKind::Lead, "Ten minutes."),
            passage(PassageKind::Point(None), "Compare, then switch"),
            passage(PassageKind::Point(None), "Stay on the call"),
        ];
        let seen = |answer: &[Passage], letters| -> Vec<_> {
            let kept = cut(answer, letters).into_iter();
            kept.map(|passage| passage.text).collect()
        };
        assert_eq!(seen(&answer, 3), ["Ten…"]);
        assert_eq!(seen(&answer, 5), ["Ten…"]);
        // The mark of the next point needs a word after it.
        assert_eq!(seen(&answer, 12), ["Ten minutes…"]);
        assert_eq!(seen(&answer, 15), ["Ten minutes…"]);
        assert_eq!(seen(&answer, 21), ["Ten minutes.", "Compare…"]);
        assert_eq!(seen(&answer, 32), ["Ten minutes.", "Compare, then switch…"]);
        let all = length(&answer);
        assert_eq!(all, 48);
        assert_eq!(cut(&answer, all), answer);
        // Not every language puts spaces between its words.
        let answer = [passage(PassageKind::Body, &"ответ".repeat(20))];
        assert_eq!(seen(&answer, 42), [format!("{}от…", "ответ".repeat(8))]);
        for fitting in 1..=9 {
            assert_eq!(most(9, |words| words <= fitting), fitting);
        }
    }

    #[test]
    fn a_picture_alone_fills_the_window() {
        let Layout {
            picture, answer, ..
        } = layout(WINDOW, 16.0 / 9.0, false);
        assert_eq!(picture, [0.0, 0.0, WINDOW[0], WINDOW[1]]);
        assert!(answer.is_none());
    }

    #[test]
    fn validates_padded_rows_and_rejects_incomplete_or_oversized_frames() {
        assert!(valid_bgra(1920, 1080, 8192, 8192 * 1080));
        assert!(!valid_bgra(1920, 1080, 8192, 8192 * 1079));
        assert!(!valid_bgra(1920, 1080, 8192, 8192 * 1080 + 4));
        assert!(!valid_bgra(1920, 1080, 7676, 7676 * 1080));
        assert!(!valid_bgra(1, 2, 5, 10));
        assert!(!valid_bgra(2049, 1, 8196, 8196));
        assert!(!valid_bgra(1, 2, usize::MAX - 3, 8));
    }
}
